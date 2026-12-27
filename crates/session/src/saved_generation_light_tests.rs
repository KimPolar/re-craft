use super::*;
use native_persistence::world::ChunkArea;
use native_world::generation_light::{
    ChunkDispatchStep, DisabledLightChannels, LightChannel, LightQueueTask, LightQueueView,
    QueuedLightEvent, QueuedSectionLightTracker, THREADED_LIGHT_BATCH_SIZE,
};

struct LightFixture {
    fixture: Fixture,
    holders: LoadingHolders,
    dispatchers: HolderTaskDispatchers<GenerationRequest>,
    executor: HolderLightExecutor,
    task: GenerationTaskRunner,
    worker: SavedGenerationWorker,
}

fn saved_sections(outside: bool) -> Tag {
    let first = if outside { 3 } else { 1 };
    Tag::List {
        element_type: nbt::TagType::Compound,
        values: vec![
            Tag::Compound(vec![
                ("Y".into(), Tag::Byte(first)),
                ("BlockLight".into(), Tag::ByteArray(vec![0x33; 2048])),
                ("SkyLight".into(), Tag::ByteArray(vec![0x55; 2048])),
            ]),
            Tag::Compound(vec![
                ("Y".into(), Tag::Byte(-1)),
                ("SkyLight".into(), Tag::ByteArray(vec![0x11; 2048])),
            ]),
            Tag::Compound(vec![
                ("Y".into(), Tag::Byte(2)),
                ("BlockLight".into(), Tag::ByteArray(vec![0x77; 2048])),
            ]),
        ],
    }
}

fn initialized_sections() -> Tag {
    let section = |y, name: &str| {
        Tag::Compound(vec![
            ("Y".into(), Tag::Byte(y)),
            (
                "block_states".into(),
                Tag::Compound(vec![(
                    "palette".into(),
                    Tag::List {
                        element_type: nbt::TagType::String,
                        values: vec![Tag::String(name.into())],
                    },
                )]),
            ),
            ("BlockLight".into(), Tag::ByteArray(vec![0x33; 2048])),
            ("SkyLight".into(), Tag::ByteArray(vec![0x55; 2048])),
        ])
    };
    Tag::List {
        element_type: nbt::TagType::Compound,
        values: vec![section(0, "minecraft:stone"), section(1, "minecraft:air")],
    }
}

fn bound_reader(has_sky: bool, outside: bool) -> Result<LightFixture> {
    let fixture = fixture_with_sections(
        Some("minecraft:full"),
        false,
        None,
        Some(saved_sections(outside)),
    )?;
    bind_fixture(fixture, has_sky)
}

fn bind_fixture(fixture: Fixture, has_sky: bool) -> Result<LightFixture> {
    bind_fixture_at(fixture, has_sky, CENTER)
}

fn bind_fixture_at(
    mut fixture: Fixture,
    has_sky: bool,
    position: ChunkPos,
) -> Result<LightFixture> {
    fixture
        .session
        .set_has_skylight(has_sky)
        .map_err(anyhow::Error::msg)?;
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::attach(&mut holders)?;
    let tracker = QueuedSectionLightTracker::fresh(true, has_sky, []).unwrap();
    let mut executor = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    let mut worker = start(&fixture, &holders)?;
    worker.bind_saved_light(&holders, &fixture.session, &mut dispatchers, &mut executor)?;
    let task = request_empty(&mut holders, &mut dispatchers, position)?;
    Ok(LightFixture {
        fixture,
        holders,
        dispatchers,
        executor,
        task,
        worker,
    })
}

fn prepare_light_initialization(has_sky: bool, is_lighted: bool) -> Result<LightFixture> {
    let fixture = fixture_with_sections_and_lighting(
        Some("minecraft:full"),
        false,
        None,
        Some(initialized_sections()),
        is_lighted,
    )?;
    prepare_light_initialization_from_fixture(fixture, has_sky)
}

fn prepare_light_initialization_from_fixture(
    fixture: Fixture,
    has_sky: bool,
) -> Result<LightFixture> {
    let mut test = bind_fixture(fixture, has_sky)?;
    test.fixture.session.isolate_spawning_for_test();
    test.fixture
        .session
        .set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".to_owned(),
            "minecraft:stone".to_owned(),
        ])));
    let watch = begin_read(&mut test)?;
    let chunk = service_until_ready(&mut test)?;
    let area = ChunkArea {
        center: chunk.position,
        radius: 0,
        chunks: BTreeMap::from([(chunk.position, chunk)]),
        missing: Vec::new(),
    };
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(area.materialize(&test.fixture.dimension)?),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    test.fixture.session.update(Duration::from_millis(50));
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_empty(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    request_light_target(&mut test, CENTER)?;
    Ok(test)
}

fn request_light_target(test: &mut LightFixture, center: ChunkPos) -> Result<()> {
    test.worker.structures_enabled = true;
    test.worker
        .completed
        .get_mut(&center)
        .context("saved source missing")?
        .source
        .structures = Some(Arc::new(LoadedStructureStarts::new(
        center,
        BTreeMap::new(),
    )));
    let target = GenerationStage::InitializeLight;
    let radius = target.accumulated().len().saturating_sub(1) as i32;
    {
        let mut notify = |_, _| Ok(());
        let mut driver = test
            .holders
            .status_driver_with_priorities(&mut notify, &mut test.dispatchers)?;
        for x in -radius..=radius {
            for z in -radius..=radius {
                let position = ChunkPos {
                    x: center.x.checked_add(x).context("holder x overflow")?,
                    z: center.z.checked_add(z).context("holder z overflow")?,
                };
                let previous = if position == center {
                    unloaded_level() - 1
                } else {
                    unloaded_level()
                };
                let identity = driver
                    .schedule(LoadingLevelChange {
                        position,
                        previous,
                        level: 33,
                    })?
                    .context("holder missing")?;
                driver.update_highest_allowed_status(identity)?;
            }
        }
    }
    test.holders.promote_visible();
    test.holders.request_generation_stage(center, target)?;
    assert!(test.dispatchers.submit_next_generation(&mut test.holders)?);
    let request = loop {
        match test.dispatchers.step_generation(&test.holders)? {
            Some(ChunkDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) => {
                assert_eq!(tasks.len(), 1);
                let task = tasks.pop().unwrap();
                test.dispatchers.finish_generation_scheduling(schedule)?;
                test.dispatchers.complete_generation(task.receipt)?;
                let GenerationRequest::Stage(request) = task.task else {
                    anyhow::bail!("expected a stage request")
                };
                break request;
            }
            Some(_) => {}
            None => anyhow::bail!("generation request did not dispatch"),
        }
    };
    test.task = GenerationTaskRunner::new(request);
    Ok(())
}

fn start_initialization_stage(
    test: &mut LightFixture,
) -> Result<crate::loading_holders::GenerationStepWatch> {
    for _ in 0..100 {
        let outcome = test.worker.poll_through_saved_light(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            64,
        )?;
        if let GenerationTaskPoll::Waiting {
            stage: GenerationStage::InitializeLight,
            watch,
            ..
        } = outcome
        {
            return Ok(watch);
        }
        ensure!(
            matches!(
                outcome,
                GenerationTaskPoll::Waiting { .. } | GenerationTaskPoll::Yielded
            ),
            "unexpected initialization task result: {outcome:?}"
        );
        test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            64,
        )?;
    }
    anyhow::bail!("saved light initialization did not start")
}

fn begin_initialization(
    test: &mut LightFixture,
) -> Result<crate::loading_holders::GenerationStepWatch> {
    let watch = start_initialization_stage(test)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            64,
        )?;
        if test.worker.pending.values().any(|pending| {
            matches!(
                &pending.state,
                PendingState::InitializeLight(initialization) if initialization.submitted
            )
        }) {
            return Ok(watch);
        }
        ensure!(
            Instant::now() < deadline,
            "saved light preparation timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn deliver_initialization_tasks(test: &mut LightFixture) -> Result<Vec<&'static str>> {
    let mut labels = Vec::new();
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                labels.push(match &task.task {
                    LightQueueTask::PreEvent(_) => "saved",
                    LightQueueTask::PreInitialize { .. } => "pre",
                    LightQueueTask::PostInitializeDeferred { .. } => "post",
                    _ => anyhow::bail!("unexpected initialization light task"),
                });
                test.worker.run_saved_light_task(
                    &mut test.holders,
                    &test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    Ok(labels)
}

fn request_empty(
    holders: &mut LoadingHolders,
    dispatchers: &mut HolderTaskDispatchers<GenerationRequest>,
    position: ChunkPos,
) -> Result<GenerationTaskRunner> {
    {
        let mut notify = |_, _| Ok(());
        let mut driver = holders.status_driver_with_priorities(&mut notify, dispatchers)?;
        let identity = driver
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level: unloaded_level() - 1,
            })?
            .context("holder missing")?;
        driver.update_highest_allowed_status(identity)?;
        driver.update_futures(identity)?;
    }
    holders.request_generation_stage(position, GenerationStage::Empty)?;
    assert!(dispatchers.submit_next_generation(holders)?);
    let request = loop {
        match dispatchers.step_generation(holders)? {
            Some(ChunkDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) => {
                assert_eq!(tasks.len(), 1);
                let task = tasks.pop().unwrap();
                dispatchers.finish_generation_scheduling(schedule)?;
                dispatchers.complete_generation(task.receipt)?;
                let GenerationRequest::Stage(request) = task.task else {
                    anyhow::bail!("expected a stage request")
                };
                break request;
            }
            Some(_) => {}
            None => anyhow::bail!("generation request did not dispatch"),
        }
    };
    Ok(GenerationTaskRunner::new(request))
}

fn begin_read(test: &mut LightFixture) -> Result<crate::loading_holders::GenerationStepWatch> {
    let GenerationTaskPoll::Waiting { watch, .. } = test.worker.poll_through_empty(
        &mut test.task,
        &mut test.holders,
        &test.fixture.session,
        8,
    )?
    else {
        anyhow::bail!("saved read did not start")
    };
    assert!(
        test.worker
            .service(&mut test.holders, &test.fixture.session, 8)
            .is_err()
    );
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        8,
    )?;
    Ok(watch)
}

fn service_until_ready(test: &mut LightFixture) -> Result<Arc<LoadedChunk>> {
    service_until_ready_at(test, CENTER)
}

fn service_until_ready_at(test: &mut LightFixture, position: ChunkPos) -> Result<Arc<LoadedChunk>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            1,
        )?;
        if let Some(chunk) = test.worker.with_ready_saved_chunk(
            &test.holders,
            &test.fixture.session,
            position,
            |chunk, _| Arc::clone(chunk),
        )? {
            return Ok(chunk);
        }
        ensure!(Instant::now() < deadline, "saved light read timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn add_neighbor_region_chunk(fixture: &Fixture) -> Result<()> {
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("xPos".into(), Tag::Int(1)),
            ("zPos".into(), Tag::Int(0)),
            ("Status".into(), Tag::String("minecraft:full".into())),
            ("isLightOn".into(), Tag::Byte(1)),
            (
                "sections".into(),
                Tag::List {
                    element_type: nbt::TagType::Compound,
                    values: vec![Tag::Compound(vec![
                        ("Y".into(), Tag::Byte(0)),
                        ("BlockLight".into(), Tag::ByteArray(vec![0x99; 2048])),
                        ("SkyLight".into(), Tag::ByteArray(vec![0xaa; 2048])),
                    ])],
                },
            ),
        ]),
    };
    let bytes = nbt::write(&document)?;
    let path = fixture
        .directory
        .path()
        .join("dimensions/minecraft/overworld/region/r.0.0.mca");
    let mut file = std::fs::read(&path)?;
    let offset = file.len() / 4096;
    let sectors = (bytes.len() + 5).div_ceil(4096);
    ensure!(
        offset < 1 << 24 && sectors <= 255,
        "fixture region is too large"
    );
    file.resize((offset + sectors) * 4096, 0);
    file[4..8].copy_from_slice(&(((offset as u32) << 8) | sectors as u32).to_be_bytes());
    let start = offset * 4096;
    file[start..start + 4].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
    file[start + 4] = 3;
    file[start + 5..start + 5 + bytes.len()].copy_from_slice(&bytes);
    std::fs::write(path, file)?;
    Ok(())
}

#[test]
fn saved_reads_submit_chunks_in_reader_reply_order() -> Result<()> {
    let fixture = fixture_with_sections(
        Some("minecraft:full"),
        false,
        None,
        Some(saved_sections(false)),
    )?;
    add_neighbor_region_chunk(&fixture)?;
    let mut test = bind_fixture(fixture, true)?;
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut neighbor_task = request_empty(&mut test.holders, &mut test.dispatchers, neighbor)?;
    let first = begin_read(&mut test)?;
    let GenerationTaskPoll::Waiting { watch: second, .. } = test.worker.poll_through_empty(
        &mut neighbor_task,
        &mut test.holders,
        &test.fixture.session,
        8,
    )?
    else {
        anyhow::bail!("second saved read did not start")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            16,
        )?;
        let ready = [CENTER, neighbor].into_iter().all(|position| {
            test.worker
                .with_ready_saved_chunk(&test.holders, &test.fixture.session, position, |_, _| ())
                .unwrap()
                .is_some()
        });
        if ready {
            break;
        }
        ensure!(Instant::now() < deadline, "saved light reads timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(first.state(), GenerationStepState::Pending);
    assert_eq!(second.state(), GenerationStepState::Pending);
    let mut order = Vec::new();
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            position,
            tasks,
            schedule,
        } = step
        {
            for task in tasks {
                order.push(position);
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert_eq!(order, [vec![CENTER; 5], vec![neighbor; 3]].concat());
    assert_eq!(
        test.executor
            .run_update(&mut test.holders, &test.dispatchers, &mut complete)?,
        8
    );
    let view = test.executor.view().context("light view missing")?;
    assert_eq!(
        view.data_layer(LightChannel::Block, neighbor, 0)
            .unwrap()
            .unwrap()
            .bytes()[0],
        0x99
    );
    assert_eq!(
        view.data_layer(LightChannel::Sky, neighbor, 0)
            .unwrap()
            .unwrap()
            .bytes()[0],
        0xaa
    );
    Ok(())
}

#[test]
fn saved_read_submits_light_before_exposing_chunk_or_finishing_empty() -> Result<()> {
    for has_sky in [false, true] {
        let mut test = bound_reader(has_sky, false)?;
        let watch = begin_read(&mut test)?;
        let chunk = service_until_ready(&mut test)?;
        assert_eq!(watch.state(), GenerationStepState::Pending);
        assert_eq!(test.executor.pending_tasks(), Some(0));

        let area = ChunkArea {
            center: chunk.position,
            radius: 0,
            chunks: BTreeMap::from([(chunk.position, Arc::clone(&chunk))]),
            missing: Vec::new(),
        };
        let world = area.materialize(&test.fixture.dimension)?;
        test.fixture.session.queue_streamed_chunk(
            CENTER,
            Some(world),
            None,
            Some(SavedPoiData::Missing),
            None,
            Some(test.fixture.guard.read_stamp()?),
        );
        test.fixture.session.update(Duration::from_millis(50));
        assert_eq!(
            test.worker.service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                8,
            )?,
            1
        );
        assert_eq!(watch.state(), GenerationStepState::Success);
        // Java may complete the disk read before the light worker runs.
        assert_eq!(test.executor.pending_tasks(), Some(0));

        let mut labels = Vec::new();
        let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
            anyhow::bail!("unexpected light callback")
        };
        while let Some(step) = test.dispatchers.step_light(&test.holders)? {
            if let ChunkDispatchStep::Dispatched {
                tasks, schedule, ..
            } = step
            {
                for task in tasks {
                    let label = match &task.task {
                        LightQueueTask::PreEvent(QueuedLightEvent::Retain {
                            retain: true, ..
                        }) => "R".into(),
                        LightQueueTask::PreEvent(QueuedLightEvent::Queue {
                            channel,
                            section_y,
                            bytes: Some(bytes),
                            ..
                        }) => format!(
                            "{}:{section_y}:{}",
                            match channel {
                                LightChannel::Block => "B",
                                LightChannel::Sky => "S",
                            },
                            bytes[0]
                        ),
                        _ => anyhow::bail!("unexpected saved light task"),
                    };
                    labels.push(label);
                    test.executor.run_task(
                        &mut test.holders,
                        &mut test.dispatchers,
                        task,
                        &mut complete,
                    )?;
                }
                test.dispatchers.finish_light_scheduling(schedule)?;
            }
        }
        assert_eq!(
            labels,
            if has_sky {
                vec!["R", "B:1:51", "S:1:85", "S:-1:17", "B:2:119"]
            } else {
                vec!["R", "B:1:51", "B:2:119"]
            }
        );
        assert_eq!(
            test.executor
                .run_update(&mut test.holders, &test.dispatchers, &mut complete)?,
            labels.len()
        );
        let view = test.executor.view().context("light view missing")?;
        assert_eq!(
            view.data_layer(LightChannel::Block, CENTER, 1)
                .unwrap()
                .unwrap()
                .bytes()[0],
            0x33
        );
        if has_sky {
            assert_eq!(
                view.data_layer(LightChannel::Sky, CENTER, -1)
                    .unwrap()
                    .unwrap()
                    .bytes()[0],
                0x11
            );
        }
    }
    Ok(())
}

#[test]
fn saved_initialization_completes_only_in_the_light_post_update() -> Result<()> {
    for has_sky in [false, true] {
        for is_lighted in [false, true] {
            let mut test = prepare_light_initialization(has_sky, is_lighted)?;
            let watch = begin_initialization(&mut test)?;
            assert_eq!(watch.state(), GenerationStepState::Pending);
            assert!(
                !test
                    .holders
                    .generation_stage_succeeded(CENTER, GenerationStage::InitializeLight)
            );
            let labels = deliver_initialization_tasks(&mut test)?;
            let saved_tasks = if has_sky { 5 } else { 3 };
            let mut expected = vec!["saved"; saved_tasks];
            expected.extend(["pre", "post"]);
            assert_eq!(labels, expected);
            assert_eq!(watch.state(), GenerationStepState::Pending);
            let mut complete =
                |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
                    anyhow::bail!("unexpected external light callback")
                };
            assert_eq!(
                test.worker.run_saved_light_update(
                    &mut test.holders,
                    &test.fixture.session,
                    &test.dispatchers,
                    &mut test.executor,
                    &mut complete,
                )?,
                expected.len()
            );
            assert_eq!(watch.state(), GenerationStepState::Success);
            assert!(
                test.holders
                    .generation_stage_succeeded(CENTER, GenerationStage::InitializeLight)
            );
            assert!(
                test.worker
                    .with_completed_saved_light(
                        &test.holders,
                        &test.fixture.session,
                        CENTER,
                        |_, _| ()
                    )?
                    .is_none()
            );
            assert_eq!(
                test.worker.service_with_light(
                    &mut test.holders,
                    &test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    16,
                )?,
                1
            );
            let (actual_lighted, heights) = test
                .worker
                .with_completed_saved_light(
                    &test.holders,
                    &test.fixture.session,
                    CENTER,
                    |lighted, sources| (lighted, sources.copied()),
                )?
                .context("completed saved light missing")?;
            assert_eq!(actual_lighted, is_lighted);
            assert_eq!(heights, has_sky.then_some([16; 256]));
            assert!(matches!(
                test.worker.poll_through_saved_light(
                    &mut test.task,
                    &mut test.holders,
                    &test.fixture.session,
                    16,
                )?,
                GenerationTaskPoll::Finished { cancelled: false }
            ));
        }
    }
    Ok(())
}

fn completed_initialization_for_chunk_light(
    has_sky: bool,
    is_lighted: bool,
) -> Result<LightFixture> {
    complete_prepared_light_initialization(prepare_light_initialization(has_sky, is_lighted)?)
}

fn complete_prepared_light_initialization(mut test: LightFixture) -> Result<LightFixture> {
    let watch = begin_initialization(&mut test)?;
    deliver_initialization_tasks(&mut test)?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    assert!(matches!(
        test.worker.poll_through_saved_light(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    Ok(test)
}

fn begin_saved_chunk_light_for_test(
    test: &mut LightFixture,
) -> Result<crate::loading_holders::GenerationStepWatch> {
    begin_saved_chunk_light_at(test, CENTER)
}

fn begin_saved_chunk_light_at(
    test: &mut LightFixture,
    position: ChunkPos,
) -> Result<crate::loading_holders::GenerationStepWatch> {
    let started = test
        .holders
        .begin_stage_for_test(position, GenerationStage::Light)?;
    let watch = started.watch();
    let stamp = test.fixture.guard.read_stamp()?;
    let _lease = stamp.lock_current()?;
    let view = test
        .executor
        .view()
        .context("saved light engine unavailable")?;
    let result = MutableWorkerView {
        worker: &mut test.worker,
        session: &mut test.fixture.session,
        visible: view.snapshot(),
    }
    .start(started, GenerationStepMode::Loading);
    match result {
        Ok(GenerationDispatch::Pending) => {}
        Ok(_) => anyhow::bail!("chunk light unexpectedly completed at start"),
        Err(error) => return Err(error.error),
    }
    Ok(watch)
}

#[test]
fn saved_chunk_light_publishes_arrays_and_completes_at_the_actual_post() -> Result<()> {
    for (has_sky, initially_lighted) in [(false, false), (false, true), (true, true)] {
        for post_first in [false, true] {
            let mut test = completed_initialization_for_chunk_light(has_sky, initially_lighted)?;
            let old = test.fixture.session.snapshot();
            let watch = begin_saved_chunk_light_for_test(&mut test)?;
            assert!(
                test.worker
                    .with_completed_saved_chunk_light(
                        &test.holders,
                        &test.fixture.session,
                        CENTER,
                        |lighted| lighted,
                    )?
                    .is_none()
            );
            let original_world = match &old.world {
                crate::SessionWorld::Loaded(world) => world,
                _ => anyhow::bail!("saved snapshot is not loaded"),
            };
            assert_eq!(
                original_world.chunks[&CENTER].block_light_correct,
                initially_lighted
            );
            assert!(
                !test.fixture.session.world_for_postprocessing_test().chunks[&CENTER]
                    .block_light_correct
            );
            let started_world = test.fixture.session.world_for_postprocessing_test();
            let initial_view = test.executor.view().context("light engine unavailable")?;
            for y in [-16, 0, 16, 32] {
                let p = [8, y, 8];
                assert_eq!(
                    started_world.light(p[0], y, p[2], false),
                    initial_view.snapshot().block_light(p)
                );
                assert_eq!(
                    started_world.light(p[0], y, p[2], true),
                    initial_view.snapshot().sky_light(p)
                );
            }
            assert!(
                test.fixture
                    .session
                    .validate_holder_light_for_save()
                    .is_err()
            );
            assert_eq!(watch.state(), GenerationStepState::Pending);
            test.worker.service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                16,
            )?;
            let mut pre = None;
            let mut post = None;
            while let Some(step) = test.dispatchers.step_light(&test.holders)? {
                if let ChunkDispatchStep::Dispatched {
                    tasks, schedule, ..
                } = step
                {
                    for task in tasks {
                        match &task.task {
                            LightQueueTask::PreLightChunk { .. } => {
                                assert!(pre.replace(task).is_none())
                            }
                            LightQueueTask::PostLightChunk { .. } => {
                                assert!(post.replace(task).is_none())
                            }
                            _ => anyhow::bail!("unexpected chunk light task"),
                        }
                    }
                    test.dispatchers.finish_light_scheduling(schedule)?;
                }
            }
            let pre = pre.context("chunk pre task missing")?;
            let post = post.context("chunk post task missing")?;
            let mut complete =
                |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
                    anyhow::bail!("unexpected external light callback")
                };
            let (first, second) = if post_first { (post, pre) } else { (pre, post) };
            test.worker.run_saved_light_task_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                first,
                &mut complete,
            )?;
            test.worker.run_saved_light_update_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )?;
            assert_eq!(
                watch.state(),
                if post_first {
                    GenerationStepState::Success
                } else {
                    GenerationStepState::Pending
                }
            );
            assert_eq!(
                test.fixture.session.world_for_postprocessing_test().chunks[&CENTER]
                    .block_light_correct,
                post_first
            );
            test.worker.run_saved_light_task_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                second,
                &mut complete,
            )?;
            test.worker.run_saved_light_update_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )?;
            assert_eq!(watch.state(), GenerationStepState::Success);
            let world = test.fixture.session.world_for_postprocessing_test();
            assert!(world.chunks[&CENTER].block_light_correct);
            assert!(
                test.fixture
                    .session
                    .validate_holder_light_for_save()
                    .is_err()
            );
            let view = test.executor.view().context("light engine unavailable")?;
            for y in [-16, -1, 0, 15, 16, 31, 32, 47] {
                for (x, z) in [(0, 0), (8, 8), (15, 15)] {
                    assert_eq!(
                        world.light(x, y, z, false),
                        view.snapshot().block_light([x, y, z])
                    );
                    assert_eq!(
                        world.light(x, y, z, true),
                        view.snapshot().sky_light([x, y, z])
                    );
                }
            }
            assert_eq!(
                original_world.chunks[&CENTER].block_light_correct,
                initially_lighted
            );
            assert_eq!(
                test.worker.with_completed_saved_light(
                    &test.holders,
                    &test.fixture.session,
                    CENTER,
                    |lighted, _| lighted,
                )?,
                Some(initially_lighted)
            );
            let unchanged = Arc::clone(&world.chunks[&CENTER]);
            test.worker.run_saved_light_update_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )?;
            assert!(Arc::ptr_eq(
                &unchanged,
                &test.fixture.session.world_for_postprocessing_test().chunks[&CENTER],
            ));
            test.worker.service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                16,
            )?;
            assert!(
                !test
                    .worker
                    .pending
                    .values()
                    .any(|entry| matches!(&entry.state, PendingState::Light(_)))
            );
            while let Some(step) = test.dispatchers.step_light(&test.holders)? {
                ensure!(
                    !matches!(step, ChunkDispatchStep::Dispatched { .. }),
                    "unexpected light work after completion"
                );
            }
            assert_eq!(
                test.worker.with_completed_saved_chunk_light(
                    &test.holders,
                    &test.fixture.session,
                    CENTER,
                    |lighted| lighted,
                )?,
                Some(initially_lighted)
            );
            let draft = test
                .worker
                .draft_completed_saved_chunk_light(
                    &test.holders,
                    &test.fixture.session,
                    &test.dispatchers,
                    &test.executor,
                    CENTER,
                )?
                .context("completed saved light draft is missing")?;
            assert_eq!(draft.document().value.get("isLightOn"), Some(&Tag::Byte(1)));
            let capture = test.executor.capture_saved_chunk_light(
                &test.holders,
                &test.dispatchers,
                CENTER,
                LightBounds::new(0, 32).unwrap(),
            )?;
            test.executor.with_saved_chunk_light(
                &test.holders,
                &test.dispatchers,
                &capture,
                |capture| {
                    let sections =
                        native_persistence::palette::decode_sections(&draft.document().value)?;
                    for expected in capture.sections() {
                        let actual = sections.iter().find(|section| section.y == expected.y);
                        assert_eq!(
                            actual.and_then(|section| section.block_light.as_deref()),
                            expected.block.as_ref().map(|bytes| bytes.as_slice())
                        );
                        assert_eq!(
                            actual.and_then(|section| section.sky_light.as_deref()),
                            expected.sky.as_ref().map(|bytes| bytes.as_slice())
                        );
                    }
                    Ok(())
                },
            )?;
        }
    }
    Ok(())
}

fn settled_saved_chunk_light_for_test() -> Result<LightFixture> {
    settle_saved_chunk_light(completed_initialization_for_chunk_light(false, true)?)
}

fn settle_saved_chunk_light(mut test: LightFixture) -> Result<LightFixture> {
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    Ok(test)
}

fn assert_saved_light_routing(test: &LightFixture, trusted: bool) {
    assert_eq!(
        test.worker
            .validate_saved_light_routing(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
            )
            .is_ok(),
        trusted,
    );
}

#[test]
fn saved_light_routing_tracks_completed_reader_tasks() -> Result<()> {
    let test = settled_saved_chunk_light_for_test()?;
    assert_saved_light_routing(&test, true);
    assert!(
        test.executor
            .validate_saved_light_routing(&test.holders, &test.dispatchers, &Arc::new(()))
            .is_err()
    );
    Ok(())
}

#[test]
fn saved_light_routing_compares_deferred_reader_identity() -> Result<()> {
    let reader = Arc::new(());
    let same = LightQueueTask::PreLightChunk {
        request: DeferredLightId::new(Arc::clone(&reader), 7),
    };
    let copy = LightQueueTask::PreLightChunk {
        request: DeferredLightId::new(reader, 7),
    };
    let other = LightQueueTask::PreLightChunk {
        request: DeferredLightId::new(Arc::new(()), 7),
    };
    assert!(same == copy);
    assert!(same != other);
    Ok(())
}

#[test]
fn saved_light_routing_rejects_external_submission_after_it_settles() -> Result<()> {
    let mut test = settled_saved_chunk_light_for_test()?;
    assert_saved_light_routing(&test, true);
    test.dispatchers.submit_light_fixed(
        &test.holders,
        CENTER,
        0,
        LightQueueTask::PreEvent(QueuedLightEvent::Queue {
            channel: LightChannel::Block,
            position: CENTER,
            section_y: 0,
            bytes: Some(Arc::new([0x6a; 2048])),
        }),
    )?;
    assert_saved_light_routing(&test, false);
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_saved_light_routing(&test, false);
    let capture = test.executor.capture_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        CENTER,
        LightBounds::new(0, 32).unwrap(),
    )?;
    test.executor.with_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        &capture,
        |capture| {
            let section = capture
                .sections()
                .iter()
                .find(|section| section.y == 0)
                .context("captured section missing")?;
            assert_eq!(section.block.as_ref().map(|bytes| bytes[0]), Some(0x6a));
            Ok(())
        },
    )?;
    Ok(())
}

#[test]
fn saved_light_routing_rejects_a_replaced_dispatched_task() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(false, true)?;
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let mut tasks = Vec::new();
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks: dispatched,
            schedule,
            ..
        } = step
        {
            tasks.extend(dispatched);
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert_saved_light_routing(&test, true);
    let replaced = tasks
        .iter_mut()
        .find(|task| matches!(task.task, LightQueueTask::PreLightChunk { .. }))
        .context("chunk pre task missing")?;
    replaced.task = LightQueueTask::PreUpdate(Vec::new());
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    for task in tasks {
        test.worker.run_saved_light_task_mut(
            &mut test.holders,
            &mut test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            task,
            &mut complete,
        )?;
    }
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert_saved_light_routing(&test, false);
    Ok(())
}

#[test]
fn saved_light_routing_rejects_direct_execution_of_a_reader_task() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(false, true)?;
    let _watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let task = loop {
        match test.dispatchers.step_light(&test.holders)? {
            Some(ChunkDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) => {
                test.dispatchers.finish_light_scheduling(schedule)?;
                break tasks.remove(0);
            }
            Some(_) => {}
            None => anyhow::bail!("saved light task was not dispatched"),
        }
    };
    assert_saved_light_routing(&test, true);
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| Ok(());
    test.executor.run_task(
        &mut test.holders,
        &mut test.dispatchers,
        task,
        &mut complete,
    )?;
    assert_saved_light_routing(&test, false);
    Ok(())
}

#[test]
fn saved_light_routing_rejects_direct_engine_updates_and_coverage() -> Result<()> {
    for update in [false, true] {
        let mut test = settled_saved_chunk_light_for_test()?;
        assert_saved_light_routing(&test, true);
        if update {
            let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| Ok(());
            test.executor
                .run_update(&mut test.holders, &test.dispatchers, &mut complete)?;
        } else {
            test.executor
                .cover_chunk_halo(&test.holders, &test.dispatchers, CENTER)?;
        }
        assert_saved_light_routing(&test, false);
    }
    Ok(())
}

/// Feed the observed saved arrays back as the next fixture until loading and
/// completing LIGHT no longer changes any serialized chunk data.
fn unchanged_saved_chunk_light_for_test() -> Result<LightFixture> {
    let mut test = settled_saved_chunk_light_for_test()?;
    for _ in 0..3 {
        let source = Arc::clone(&test.worker.completed[&CENTER].source.document);
        let draft = test
            .worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )?
            .context("saved light draft missing")?;
        if nbt::write(draft.document())? == nbt::write(&source)? {
            return Ok(test);
        }
        let sections = draft
            .document()
            .value
            .get("sections")
            .context("saved sections missing")?
            .clone();
        let fixture = fixture_with_sections_and_lighting(
            Some("minecraft:full"),
            false,
            None,
            Some(sections),
            true,
        )?;
        test = settle_saved_chunk_light(complete_prepared_light_initialization(
            prepare_light_initialization_from_fixture(fixture, false)?,
        )?)?;
    }
    anyhow::bail!("saved light did not reach an unchanged fixture")
}

fn holder_light_save_inputs(
    mut test: LightFixture,
) -> Result<(
    Fixture,
    crate::holder_light_save::HolderLightSaveInputs<GenerationRequest>,
)> {
    let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
    let session = std::mem::replace(&mut test.fixture.session, replacement);
    Ok((
        test.fixture,
        crate::holder_light_save::HolderLightSaveInputs::new(
            session,
            test.worker,
            test.holders,
            test.dispatchers,
            test.executor,
        ),
    ))
}

fn wait_holder_light_save(
    mut worker: crate::holder_light_save::HolderLightSaveWorker<GenerationRequest>,
) -> Result<crate::holder_light_save::HolderLightSavePoll<GenerationRequest>> {
    use crate::holder_light_save::HolderLightSavePoll;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match worker.poll() {
            HolderLightSavePoll::Pending(next) => {
                ensure!(Instant::now() < deadline, "holder light save timed out");
                worker = next;
                std::thread::sleep(Duration::from_millis(2));
            }
            ready => return Ok(ready),
        }
    }
}

#[test]
fn holder_light_save_prepares_off_thread_and_freezes_the_same_session() -> Result<()> {
    use crate::holder_light_save::{HolderLightSavePoll, HolderLightSaveWorker};
    let test = unchanged_saved_chunk_light_for_test()?;
    let identity = Arc::clone(test.fixture.session.generation_session_identity());
    let (_fixture, inputs) = holder_light_save_inputs(test)?;
    let worker = HolderLightSaveWorker::start(inputs).map_err(|error| error.into_parts().1)?;
    let prepared = match wait_holder_light_save(worker)? {
        HolderLightSavePoll::Prepared(prepared) => prepared,
        HolderLightSavePoll::Failed(error) => return Err(error.into_parts().1),
        _ => anyhow::bail!("holder light save was not prepared"),
    };
    let (frozen, resources) = prepared.freeze().map_err(|error| error.into_parts().1)?;
    assert!(Arc::ptr_eq(
        frozen.session().generation_session_identity(),
        &identity
    ));
    frozen.session().validate_holder_light_for_save()?;
    let session = frozen.resume();
    assert!(session.validate_holder_light_for_save().is_err());
    let (worker, holders, dispatchers, executor) = resources.into_parts();
    worker.validate_saved_light_routing(&holders, &session, &dispatchers, &executor)?;
    Ok(())
}

#[test]
fn holder_light_save_cancel_waits_for_proof_and_restores_inputs() -> Result<()> {
    use crate::holder_light_save::{HolderLightSavePoll, HolderLightSaveWorker};
    let test = unchanged_saved_chunk_light_for_test()?;
    let identity = Arc::clone(test.fixture.session.generation_session_identity());
    let (_fixture, inputs) = holder_light_save_inputs(test)?;
    let (entered_send, entered) = std::sync::mpsc::sync_channel(1);
    let (release, released) = std::sync::mpsc::sync_channel(1);
    let worker = HolderLightSaveWorker::start_with_test_hook(inputs, move || {
        entered_send.send(()).unwrap();
        released.recv().unwrap();
    })
    .map_err(|error| error.into_parts().1)?;
    entered.recv_timeout(Duration::from_secs(20))?;
    worker.cancel();
    let (poll_send, polled) = std::sync::mpsc::sync_channel(1);
    let poll_thread = std::thread::spawn(move || poll_send.send(worker.poll()));
    let pending = polled.recv_timeout(Duration::from_secs(2));
    release.send(())?;
    poll_thread
        .join()
        .map_err(|_| anyhow::anyhow!("poll panicked"))?
        .map_err(|_| anyhow::anyhow!("poll receiver stopped"))?;
    let worker = match pending.context("poll waited for the proof worker")? {
        HolderLightSavePoll::Pending(worker) => worker,
        _ => anyhow::bail!("worker finished before release"),
    };
    let inputs = match wait_holder_light_save(worker)? {
        HolderLightSavePoll::Cancelled(inputs) => inputs,
        HolderLightSavePoll::Failed(error) => return Err(error.into_parts().1),
        _ => anyhow::bail!("holder light save was not cancelled"),
    };
    let (session, worker, holders, dispatchers, executor) = inputs.into_parts();
    assert!(Arc::ptr_eq(
        session.generation_session_identity(),
        &identity
    ));
    assert!(session.validate_holder_light_for_save().is_err());
    worker.validate_saved_light_routing(&holders, &session, &dispatchers, &executor)?;
    Ok(())
}

#[test]
fn holder_light_save_recovers_after_worker_panic() -> Result<()> {
    use crate::holder_light_save::{HolderLightSavePoll, HolderLightSaveWorker};
    let test = unchanged_saved_chunk_light_for_test()?;
    let identity = Arc::clone(test.fixture.session.generation_session_identity());
    let (_fixture, inputs) = holder_light_save_inputs(test)?;
    let worker = HolderLightSaveWorker::start_with_test_hook(inputs, || panic!("test panic"))
        .map_err(|error| error.into_parts().1)?;
    let error = match wait_holder_light_save(worker)? {
        HolderLightSavePoll::Failed(error) => error,
        _ => anyhow::bail!("worker panic was not reported"),
    };
    let (inputs, error) = error.into_parts();
    assert!(format!("{error:#}").contains("stopped unexpectedly"));
    let (session, worker, holders, dispatchers, executor) = inputs.into_parts();
    assert!(Arc::ptr_eq(
        session.generation_session_identity(),
        &identity
    ));
    assert!(session.validate_holder_light_for_save().is_err());
    worker.validate_saved_light_routing(&holders, &session, &dispatchers, &executor)?;
    Ok(())
}

#[test]
fn holder_light_save_rejects_world_changes_before_freezing() -> Result<()> {
    use crate::holder_light_save::{HolderLightSavePoll, HolderLightSaveWorker};
    let test = unchanged_saved_chunk_light_for_test()?;
    let identity = Arc::clone(test.fixture.session.generation_session_identity());
    let (fixture, inputs) = holder_light_save_inputs(test)?;
    let worker = HolderLightSaveWorker::start(inputs).map_err(|error| error.into_parts().1)?;
    let prepared = match wait_holder_light_save(worker)? {
        HolderLightSavePoll::Prepared(prepared) => prepared,
        HolderLightSavePoll::Failed(error) => return Err(error.into_parts().1),
        _ => anyhow::bail!("holder light save was not prepared"),
    };
    drop(fixture.guard.acquire_write()?);
    let error = match prepared.freeze() {
        Ok(_) => anyhow::bail!("stale holder light was frozen"),
        Err(error) => error,
    };
    let (inputs, _) = error.into_parts();
    let (session, _, _, _, _) = inputs.into_parts();
    assert!(Arc::ptr_eq(
        session.generation_session_identity(),
        &identity
    ));
    assert!(session.validate_holder_light_for_save().is_err());
    Ok(())
}

#[test]
fn holder_light_save_returns_inputs_when_the_proof_fails() -> Result<()> {
    use crate::holder_light_save::{HolderLightSavePoll, HolderLightSaveWorker};
    let test = unchanged_saved_chunk_light_for_test()?;
    let identity = Arc::clone(test.fixture.session.generation_session_identity());
    let (fixture, inputs) = holder_light_save_inputs(test)?;
    drop(fixture.guard.acquire_write()?);
    let worker = HolderLightSaveWorker::start(inputs).map_err(|error| error.into_parts().1)?;
    let failure = match wait_holder_light_save(worker)? {
        HolderLightSavePoll::Failed(error) => error,
        _ => anyhow::bail!("stale world unexpectedly passed the proof"),
    };
    let (inputs, error) = failure.into_parts();
    assert!(format!("{error:#}").contains("changed"));
    let (session, _, _, _, _) = inputs.into_parts();
    assert!(Arc::ptr_eq(
        session.generation_session_identity(),
        &identity
    ));
    assert!(session.validate_holder_light_for_save().is_err());
    Ok(())
}

#[test]
fn unchanged_holder_light_can_freeze_and_resume_without_reusing_proof() -> Result<()> {
    let mut test = unchanged_saved_chunk_light_for_test()?;
    let original = std::fs::read(
        test.fixture
            .directory
            .path()
            .join("dimensions/minecraft/overworld/region/r.0.0.mca"),
    )?;
    let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
    let session = std::mem::replace(&mut test.fixture.session, replacement);
    let frozen = session
        .freeze_with_unchanged_saved_holder_light(
            &test.worker,
            &test.holders,
            &test.dispatchers,
            &test.executor,
        )
        .map_err(|failure| failure.into_parts().1)?;
    assert!(frozen.session().validate_holder_light_for_save().is_ok());
    let resumed = frozen.resume();
    assert!(resumed.validate_holder_light_for_save().is_err());
    let (resumed, error) = resumed
        .freeze_partial_save()
        .err()
        .context("resumed session unexpectedly reused saved light proof")?
        .into_parts();
    assert!(format!("{error:#}").contains("holder light changes have not been verified"));
    assert!(resumed.validate_holder_light_for_save().is_err());
    assert_eq!(
        std::fs::read(
            test.fixture
                .directory
                .path()
                .join("dimensions/minecraft/overworld/region/r.0.0.mca")
        )?,
        original
    );
    Ok(())
}

#[test]
fn changed_or_pending_holder_light_cannot_freeze_as_unchanged() -> Result<()> {
    for pending in [false, true] {
        let mut test = if pending {
            unchanged_saved_chunk_light_for_test()?
        } else {
            settled_saved_chunk_light_for_test()?
        };
        if pending {
            test.dispatchers.submit_light_fixed(
                &test.holders,
                CENTER,
                0,
                LightQueueTask::PreUpdate(Vec::new()),
            )?;
        }
        let region = test
            .fixture
            .directory
            .path()
            .join("dimensions/minecraft/overworld/region/r.0.0.mca");
        let original = std::fs::read(&region)?;
        let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
        let session = std::mem::replace(&mut test.fixture.session, replacement);
        let (session, error) = session
            .freeze_with_unchanged_saved_holder_light(
                &test.worker,
                &test.holders,
                &test.dispatchers,
                &test.executor,
            )
            .err()
            .context("unverified lighting unexpectedly froze")?
            .into_parts();
        let message = format!("{error:#}");
        assert!(
            message.contains(if pending { "not settled" } else { "differs" }),
            "{message}"
        );
        assert!(session.validate_holder_light_for_save().is_err());
        assert_eq!(std::fs::read(region)?, original);
    }
    Ok(())
}

#[test]
fn unchanged_holder_light_is_preserved_in_a_transactional_chunk_save() -> Result<()> {
    struct Tags;
    impl native_resources::packs::ResourceProvider for Tags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data_stack(&mut self, _: &str) -> Result<Vec<Vec<u8>>> {
            Ok(vec![br#"{"values":["minecraft:stone"]}"#.to_vec()])
        }
    }
    let tags = native_resources::heightmap_tags::HeightmapTags::load(
        &mut Tags,
        &BTreeSet::from(["minecraft:air".into(), "minecraft:stone".into()]),
    )?;
    let mut test = unchanged_saved_chunk_light_for_test()?;
    let original = Arc::clone(&test.worker.completed[&CENTER].source.document);
    let region = test
        .fixture
        .directory
        .path()
        .join("dimensions/minecraft/overworld/region/r.0.0.mca");
    let original_region = std::fs::read(&region)?;
    let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
    let session = std::mem::replace(&mut test.fixture.session, replacement);
    let frozen = session
        .freeze_with_unchanged_saved_holder_light(
            &test.worker,
            &test.holders,
            &test.dispatchers,
            &test.executor,
        )
        .map_err(|failure| failure.into_parts().1)?;
    let draft =
        frozen
            .session()
            .draft_dirty_chunk_with_lighting(CENTER, &original, &tags, |_| Ok((false, false)))?;
    let source_sections = native_persistence::palette::decode_sections(&original.value)?;
    let draft_sections = native_persistence::palette::decode_sections(&draft.document().value)?;
    for source in &source_sections {
        let actual = draft_sections
            .iter()
            .find(|section| section.y == source.y)
            .context("saved section missing")?;
        assert_eq!(actual.block_light, source.block_light);
        assert_eq!(actual.sky_light, source.sky_light);
    }
    assert_eq!(
        draft.document().value.get("isLightOn"),
        original.value.get("isLightOn")
    );
    let mut plan = native_persistence::save::WorldSavePlan::new();
    plan.add_chunk(test.fixture.dimension.clone(), draft, 123)?;
    let result = test
        .fixture
        .guard
        .acquire_write()?
        .write_plan(plan, |_, _| Ok(()))?;
    assert_eq!(
        std::fs::read(result.backup_directory.join("region-0/r.0.0.mca"))?,
        original_region
    );
    let mut reader = WorldReader::open_with_session(
        test.fixture.directory.path(),
        test.fixture.dimension.clone(),
        test.fixture.guard.clone(),
    )?;
    let saved = reader
        .read_chunk(CENTER.x, CENTER.z)?
        .context("saved chunk missing")?;
    let saved_sections = native_persistence::palette::decode_sections(&saved.document.value)?;
    for source in &source_sections {
        let actual = saved_sections
            .iter()
            .find(|section| section.y == source.y)
            .context("saved section missing")?;
        assert_eq!(actual.block_light, source.block_light);
        assert_eq!(actual.sky_light, source.sky_light);
    }
    Ok(())
}

#[test]
fn unchanged_holder_light_proof_rejects_a_new_world_revision() -> Result<()> {
    let mut test = unchanged_saved_chunk_light_for_test()?;
    let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
    let session = std::mem::replace(&mut test.fixture.session, replacement);
    let frozen = session
        .freeze_with_unchanged_saved_holder_light(
            &test.worker,
            &test.holders,
            &test.dispatchers,
            &test.executor,
        )
        .map_err(|failure| failure.into_parts().1)?;
    assert!(frozen.session().validate_holder_light_for_save().is_ok());
    drop(test.fixture.guard.acquire_write()?);
    assert!(frozen.session().validate_holder_light_for_save().is_err());
    let resumed = frozen.resume();
    assert!(resumed.validate_holder_light_for_save().is_err());
    Ok(())
}

#[test]
fn unchanged_holder_light_rejects_unobserved_neighbor_block_edits() -> Result<()> {
    let mut test = unchanged_saved_chunk_light_for_test()?;
    let original_world = test.fixture.session.world_for_postprocessing_test();
    let original_center = Arc::clone(&original_world.chunks[&CENTER]);
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut streamed = World::new("minecraft:overworld");
    assert!(streamed.adopt_registries_snapshot(&original_world.registries_snapshot()));
    let mut chunk = (*original_center).clone();
    chunk.position = neighbor;
    streamed.chunks.insert(neighbor, Arc::new(chunk));
    streamed.remember_saved_chunk_source(neighbor, [17; 32]);
    test.fixture.session.queue_chunk_window(CENTER, 1);
    test.fixture.session.queue_streamed_chunk(
        neighbor,
        Some(streamed),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    test.fixture.session.update(Duration::from_millis(50));
    assert!(test.fixture.session.set_block_for_postprocessing_test(
        IVec3::new(16, 0, 0),
        native_world::loaded::BlockState {
            name: "minecraft:dirt".into(),
            properties: BTreeMap::new(),
        },
    ));
    let current = test.fixture.session.world_for_postprocessing_test();
    assert!(Arc::ptr_eq(&original_center, &current.chunks[&CENTER]));
    assert!(current.block_edits_in_chunk(neighbor).next().is_some());
    let region = test
        .fixture
        .directory
        .path()
        .join("dimensions/minecraft/overworld/region/r.0.0.mca");
    let original = std::fs::read(&region)?;
    let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
    let session = std::mem::replace(&mut test.fixture.session, replacement);
    let (session, _) = session
        .freeze_with_unchanged_saved_holder_light(
            &test.worker,
            &test.holders,
            &test.dispatchers,
            &test.executor,
        )
        .err()
        .context("unobserved neighbor edit unexpectedly froze")?
        .into_parts();
    assert!(session.validate_holder_light_for_save().is_err());
    assert_eq!(std::fs::read(region)?, original);
    Ok(())
}

#[test]
fn completed_saved_chunk_light_draft_waits_for_dispatched_and_queued_work() -> Result<()> {
    let mut test = settled_saved_chunk_light_for_test()?;
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )?
            .is_some()
    );

    test.dispatchers.submit_light_fixed(
        &test.holders,
        CENTER,
        0,
        LightQueueTask::PreUpdate(Vec::new()),
    )?;
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )
            .is_err()
    );
    let mut delivered = None;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            mut tasks,
            schedule,
            ..
        } = step
        {
            ensure!(
                tasks.len() == 1 && delivered.is_none(),
                "unexpected light tasks"
            );
            delivered = tasks.pop();
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )
            .is_err()
    );
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_task_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        delivered.context("light task missing")?,
        &mut complete,
    )?;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        ensure!(
            !matches!(step, ChunkDispatchStep::Dispatched { .. }),
            "unexpected light work after completion"
        );
    }
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )
            .is_err()
    );
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )?
            .is_some()
    );

    drop(test.fixture.guard.acquire_write()?);
    assert!(
        test.worker
            .draft_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &test.executor,
                CENTER,
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn completed_saved_chunk_light_rebases_after_later_session_publication() -> Result<()> {
    let mut test = settled_saved_chunk_light_for_test()?;
    let stamp = test.fixture.guard.read_stamp()?;
    for correct in [false, true] {
        let input = Arc::clone(
            &test.worker.completed[&CENTER]
                .source
                .chunk_light
                .as_ref()
                .context("completed light missing")?
                .input,
        );
        {
            let _lease = stamp.lock_current()?;
            let publication = test.fixture.session.prepare_saved_holder_light_correct(
                &stamp,
                &test.fixture.dimension,
                &input,
                correct,
            )?;
            let rebases = test.worker.prepare_light_rebases(publication.changes())?;
            test.fixture.session.apply_saved_holder_light_publication(
                &stamp,
                &test.fixture.dimension,
                publication,
            )?;
            test.worker.apply_light_rebases(rebases);
        }
        assert_eq!(
            test.worker.with_completed_saved_chunk_light(
                &test.holders,
                &test.fixture.session,
                CENTER,
                |was_lighted| was_lighted,
            )?,
            Some(true)
        );
        let draft = test.worker.draft_completed_saved_chunk_light(
            &test.holders,
            &test.fixture.session,
            &test.dispatchers,
            &test.executor,
            CENTER,
        );
        if correct {
            assert!(draft?.is_some());
        } else {
            assert!(draft.is_err());
        }
    }
    Ok(())
}

fn saved_chunk_light_trace(
    has_sky: bool,
    initially_lighted: bool,
    post_first: bool,
) -> Result<String> {
    let mut test = completed_initialization_for_chunk_light(has_sky, initially_lighted)?;
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    let captured = test
        .worker
        .pending
        .values()
        .find_map(|entry| match &entry.state {
            PendingState::Light(light) => Some(light.initially_lighted),
            _ => None,
        })
        .context("chunk light decision missing")?;
    let start_correct =
        test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let mut pre = None;
    let mut post = None;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                match &task.task {
                    LightQueueTask::PreLightChunk { .. } => assert!(pre.replace(task).is_none()),
                    LightQueueTask::PostLightChunk { .. } => assert!(post.replace(task).is_none()),
                    _ => anyhow::bail!("unexpected chunk light task"),
                }
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    let pre = pre.context("chunk pre task missing")?;
    let post = post.context("chunk post task missing")?;
    let (first, second) = if post_first { (post, pre) } else { (pre, post) };
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_task_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        first,
        &mut complete,
    )?;
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    let first_correct =
        test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct;
    let first_done = watch.state() == GenerationStepState::Success;
    test.worker.run_saved_light_task_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        second,
        &mut complete,
    )?;
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    let world = test.fixture.session.world_for_postprocessing_test();
    ensure!(
        watch.state() == GenerationStepState::Success,
        "chunk light did not complete"
    );
    let sky = |y| world.light(8, y, 8, true).map(i32::from).unwrap_or(-1);
    Ok(format!(
        "{has_sky}|{initially_lighted}|{post_first}|{captured}|{start_correct}|{first_correct}|{first_done}|{}|{}|{}|{}|{}",
        world.chunks[&CENTER].block_light_correct,
        world.light(8, 0, 8, false).map(i32::from).unwrap_or(-1),
        world.light(8, 16, 8, false).map(i32::from).unwrap_or(-1),
        sky(0),
        sky(16),
    ))
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn saved_chunk_light_stage_matches_java_saved_chunk() -> Result<()> {
    for post_first in [false, true] {
        let expected = [(false, false), (false, true), (true, true)]
            .into_iter()
            .map(|(has_sky, lighted)| saved_chunk_light_trace(has_sky, lighted, post_first))
            .collect::<Result<Vec<_>>>()?;
        let args: &[&str] = if post_first {
            &["--light-stage", "post-first"]
        } else {
            &["--light-stage"]
        };
        let actual = crate::worldgen::postprocessing_java_results(
            "DeferredSavedLightOracle",
            include_str!("../tests/java/DeferredSavedLightOracle.java"),
            args,
        );
        assert_eq!(actual, expected);
    }
    Ok(())
}

#[test]
fn saved_chunk_light_finishes_during_the_automatic_update() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(false, false)?;
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    for _ in 0..THREADED_LIGHT_BATCH_SIZE - 2 {
        test.dispatchers.submit_light_fixed(
            &test.holders,
            CENTER,
            0,
            LightQueueTask::PreUpdate(Vec::new()),
        )?;
    }
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    let mut delivered = 0;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                assert_eq!(watch.state(), GenerationStepState::Pending);
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
                delivered += 1;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert_eq!(delivered, THREADED_LIGHT_BATCH_SIZE);
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(
        test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct
    );
    assert!(
        test.fixture
            .session
            .validate_holder_light_for_save()
            .is_err()
    );
    Ok(())
}

#[test]
fn saved_chunk_light_rejects_a_changed_source_and_missing_sky_neighbors() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(false, true)?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert!(test.worker.light.as_ref().unwrap().published.is_some());
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    assert!(
        test.worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                16,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    assert!(test.worker.light.as_ref().unwrap().published.is_none());
    assert!(
        test.fixture
            .session
            .validate_holder_light_for_save()
            .is_err()
    );

    let mut test = completed_initialization_for_chunk_light(true, false)?;
    let watch = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert!(
        test.worker
            .run_saved_light_update_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    assert!(
        !test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct
    );
    assert!(
        test.fixture
            .session
            .validate_holder_light_for_save()
            .is_err()
    );
    Ok(())
}

#[test]
fn saved_chunk_light_rejects_a_source_from_another_holder_before_mutating() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(false, true)?;
    let mut other = completed_initialization_for_chunk_light(false, true)?;
    std::mem::swap(
        &mut test.worker.completed.get_mut(&CENTER).unwrap().started,
        &mut other.worker.completed.get_mut(&CENTER).unwrap().started,
    );
    assert!(begin_saved_chunk_light_for_test(&mut test).is_err());
    assert!(
        test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct
    );
    assert!(
        test.fixture
            .session
            .validate_holder_light_for_save()
            .is_ok()
    );
    Ok(())
}

#[test]
fn saved_chunk_light_blocks_the_public_save_until_nbt_is_verified() -> Result<()> {
    for completed in [false, true] {
        let mut test = completed_initialization_for_chunk_light(false, true)?;
        let region = test
            .fixture
            .directory
            .path()
            .join("dimensions/minecraft/overworld/region/r.0.0.mca");
        let original = std::fs::read(&region)?;
        let watch = begin_saved_chunk_light_for_test(&mut test)?;
        if completed {
            test.worker.service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                16,
            )?;
            let mut complete =
                |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
                    anyhow::bail!("unexpected external light callback")
                };
            while let Some(step) = test.dispatchers.step_light(&test.holders)? {
                if let ChunkDispatchStep::Dispatched {
                    tasks, schedule, ..
                } = step
                {
                    for task in tasks {
                        test.worker.run_saved_light_task_mut(
                            &mut test.holders,
                            &mut test.fixture.session,
                            &mut test.dispatchers,
                            &mut test.executor,
                            task,
                            &mut complete,
                        )?;
                    }
                    test.dispatchers.finish_light_scheduling(schedule)?;
                }
            }
            test.worker.run_saved_light_update_mut(
                &mut test.holders,
                &mut test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )?;
            assert_eq!(watch.state(), GenerationStepState::Success);
        }
        let replacement = make_session(World::new("minecraft:overworld"), &test.fixture.guard)?;
        let session = std::mem::replace(&mut test.fixture.session, replacement);
        let (session, error) = session
            .freeze_partial_save()
            .err()
            .context("unverified holder light unexpectedly allowed a save")?
            .into_parts();
        assert!(
            error
                .to_string()
                .contains("holder light changes have not been verified")
        );
        assert_eq!(
            session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct,
            completed
        );
        assert_eq!(std::fs::read(region)?, original);
    }
    Ok(())
}

#[test]
fn saved_chunk_light_rebases_initialization_when_its_pre_arrives_late() -> Result<()> {
    let mut test = prepare_light_initialization(false, true)?;
    let initialized = begin_initialization(&mut test)?;
    let mut initialization_pre = None;
    let mut initialization_post = None;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                match &task.task {
                    LightQueueTask::PreInitialize { .. } => initialization_pre = Some(task),
                    LightQueueTask::PostInitializeDeferred { .. } => {
                        initialization_post = Some(task)
                    }
                    LightQueueTask::PreEvent(_) => test.worker.run_saved_light_task(
                        &mut test.holders,
                        &test.fixture.session,
                        &mut test.dispatchers,
                        &mut test.executor,
                        task,
                        &mut complete,
                    )?,
                    _ => anyhow::bail!("unexpected initialization task"),
                }
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_task(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        initialization_post.context("initialization post missing")?,
        &mut complete,
    )?;
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(initialized.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_saved_light(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    let light = begin_saved_chunk_light_for_test(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    test.worker.run_saved_light_task_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        initialization_pre.context("initialization pre missing")?,
        &mut complete,
    )?;
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(light.state(), GenerationStepState::Pending);
    let mut light_pre = None;
    let mut light_post = None;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                match &task.task {
                    LightQueueTask::PreLightChunk { .. } => light_pre = Some(task),
                    LightQueueTask::PostLightChunk { .. } => light_post = Some(task),
                    _ => anyhow::bail!("unexpected chunk light task"),
                }
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    for task in [
        light_post.context("chunk post missing")?,
        light_pre.context("chunk pre missing")?,
    ] {
        test.worker.run_saved_light_task_mut(
            &mut test.holders,
            &mut test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            task,
            &mut complete,
        )?;
        test.worker.run_saved_light_update_mut(
            &mut test.holders,
            &mut test.fixture.session,
            &test.dispatchers,
            &mut test.executor,
            &mut complete,
        )?;
    }
    assert_eq!(light.state(), GenerationStepState::Success);
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    assert_eq!(
        test.worker.with_completed_saved_light(
            &test.holders,
            &test.fixture.session,
            CENTER,
            |was_lighted, _| was_lighted,
        )?,
        Some(true),
    );
    assert!(
        test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct
    );
    Ok(())
}

/// Prepare complete synthetic neighboring FULL holders and their observed
/// saved-light operations, so the real loading pyramid can run LIGHT.
fn attach_initialized_light_neighbors(test: &mut LightFixture, has_sky: bool) -> Result<()> {
    let template = test.fixture.session.world_for_postprocessing_test();
    let center = Arc::clone(&template.chunks[&CENTER]);
    let document = Arc::clone(&test.worker.completed[&CENTER].source.document);
    let stamp = test.fixture.guard.read_stamp()?;
    let mut sources = Vec::new();
    for x in -1..=1 {
        for z in -1..=1 {
            let position = ChunkPos { x, z };
            if position == CENTER {
                continue;
            }
            let mut chunk = (*center).clone();
            chunk.position = position;
            chunk.block_light_correct = true;
            let mut world = template.selected_chunk_view(&BTreeSet::new());
            world.chunks.insert(position, Arc::new(chunk));
            let mut neighbor_document = (*document).clone();
            let Tag::Compound(fields) = &mut neighbor_document.value else {
                anyhow::bail!("neighbor document is not a compound")
            };
            for (name, value) in fields {
                if name.matches("xPos") {
                    *value = Tag::Int(x);
                } else if name.matches("zPos") {
                    *value = Tag::Int(z);
                } else if name.matches("isLightOn") {
                    *value = Tag::Byte(1);
                }
            }
            let source = nbt::fingerprint(&neighbor_document)?;
            world.remember_saved_chunk_source(position, source);
            test.fixture.session.queue_streamed_chunk(
                position,
                Some(world),
                None,
                Some(SavedPoiData::Missing),
                None,
                Some(stamp.clone()),
            );
            sources.push((position, source, Arc::new(neighbor_document)));
        }
    }
    test.fixture.session.update(Duration::from_millis(50));
    let world = test.fixture.session.world_for_postprocessing_test();
    let bounds = LightBounds::new(0, 32).context("light bounds")?;
    let _lease = stamp.lock_current()?;
    for (position, source, document) in sources {
        ensure!(
            world.chunks.contains_key(&position),
            "neighbor was not attached"
        );
        let input = Arc::new(test.fixture.session.capture_saved_holder_light_input(
            &stamp,
            &test.fixture.dimension,
            position,
            source,
        )?);
        let heights = input.sky_sources()?;
        let mut empty = None;
        let mut initialized = None;
        for stage in GenerationStage::ALL {
            let started = test.holders.begin_stage_for_test(position, stage)?;
            test.holders
                .finish_generation_stage(&started, GenerationFutureResult::ImposterProtoChunk)?;
            if stage == GenerationStage::Empty {
                empty = Some(started);
            } else if stage == GenerationStage::InitializeLight {
                initialized = Some(started);
                break;
            }
        }
        let events = QueuedSectionLightTracker::saved_chunk_events_in_order(
            &world,
            position,
            bounds,
            has_sky,
            [0, 1],
        )
        .context("saved neighbor light events")?;
        test.executor
            .cover_chunk_halo(&test.holders, &test.dispatchers, position)?;
        for event in events.into_iter().chain(input.initialization_events()?) {
            test.dispatchers.submit_light_fixed(
                &test.holders,
                position,
                0,
                LightQueueTask::PreEvent(event),
            )?;
        }
        test.dispatchers.submit_light_fixed(
            &test.holders,
            position,
            0,
            LightQueueTask::PostInitialize {
                position,
                is_lighted: true,
                highest_source_y: heights.as_ref().map(|values| *values.iter().max().unwrap()),
                completion: 1,
            },
        )?;
        test.worker
            .light
            .as_mut()
            .context("light binding")?
            .submitted
            .insert(position);
        test.worker.completed.insert(
            position,
            CompletedRead {
                started: empty.context("neighbor EMPTY missing")?,
                source: SavedFullSource {
                    fingerprint: source,
                    document,
                    structures: Some(Arc::new(LoadedStructureStarts::new(
                        position,
                        BTreeMap::new(),
                    ))),
                    light_initialization: Some(CompletedSavedLight {
                        started: initialized.context("neighbor initialization missing")?,
                        input,
                        sky_sources: heights,
                    }),
                    chunk_light: None,
                },
            },
        );
        test.worker.completed_order.push_back(position);
    }
    drop(_lease);
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| Ok(());
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.executor
        .run_update(&mut test.holders, &test.dispatchers, &mut complete)?;
    test.executor
        .run_update(&mut test.holders, &test.dispatchers, &mut complete)?;
    Ok(())
}

#[test]
fn saved_loading_pyramid_runs_unlit_sky_chunk_light_with_initialized_neighbors() -> Result<()> {
    let mut test = completed_initialization_for_chunk_light(true, false)?;
    attach_initialized_light_neighbors(&mut test, true)?;
    let radius = GenerationStage::Light.accumulated().len().saturating_sub(1) as i32;
    {
        let mut notify = |_, _| Ok(());
        let mut driver = test
            .holders
            .status_driver_with_priorities(&mut notify, &mut test.dispatchers)?;
        for x in -radius..=radius {
            for z in -radius..=radius {
                if x.abs().max(z.abs()) != radius {
                    continue;
                }
                let identity = driver
                    .schedule(LoadingLevelChange {
                        position: ChunkPos { x, z },
                        previous: unloaded_level(),
                        level: 33,
                    })?
                    .context("LIGHT neighborhood holder missing")?;
                driver.update_highest_allowed_status(identity)?;
            }
        }
    }
    test.holders.promote_visible();
    test.holders
        .request_generation_stage(CENTER, GenerationStage::Light)?;
    ensure!(
        test.dispatchers.submit_next_generation(&mut test.holders)?,
        "LIGHT request missing"
    );
    let request = loop {
        match test.dispatchers.step_generation(&test.holders)? {
            Some(ChunkDispatchStep::Dispatched {
                mut tasks,
                schedule,
                ..
            }) => {
                ensure!(tasks.len() == 1, "unexpected generation task count");
                let task = tasks.pop().unwrap();
                test.dispatchers.finish_generation_scheduling(schedule)?;
                test.dispatchers.complete_generation(task.receipt)?;
                let GenerationRequest::Stage(request) = task.task else {
                    anyhow::bail!("expected a stage request")
                };
                break request;
            }
            Some(_) => {}
            None => anyhow::bail!("LIGHT request did not dispatch"),
        }
    };
    let mut task = GenerationTaskRunner::new(request);
    let watch = loop {
        match test.worker.poll_through_saved_chunk_light(
            &mut task,
            &mut test.holders,
            &mut test.fixture.session,
            &test.dispatchers,
            &mut test.executor,
            128,
        )? {
            GenerationTaskPoll::Waiting {
                stage: GenerationStage::Light,
                watch,
                ..
            } => break watch,
            GenerationTaskPoll::Yielded => {}
            other => anyhow::bail!("unexpected LIGHT task result: {other:?}"),
        }
    };
    assert!(
        !test.fixture.session.world_for_postprocessing_test().chunks[&CENTER].block_light_correct
    );
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        128,
    )?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for runnable in tasks {
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    runnable,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert_eq!(watch.state(), GenerationStepState::Pending);
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    let world = test.fixture.session.world_for_postprocessing_test();
    assert!(world.chunks[&CENTER].block_light_correct);
    let view = test.executor.view().context("light view missing")?;
    for position in [CENTER, ChunkPos { x: -1, z: 0 }, ChunkPos { x: 1, z: 0 }] {
        for y in [0, 15, 16, 31] {
            let p = [position.x * 16 + 8, y, position.z * 16 + 8];
            assert_eq!(
                world.light(p[0], p[1], p[2], false),
                view.snapshot().block_light(p)
            );
            assert_eq!(
                world.light(p[0], p[1], p[2], true),
                view.snapshot().sky_light(p)
            );
        }
    }
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        128,
    )?;
    assert!(matches!(
        test.worker.poll_through_saved_chunk_light(
            &mut task,
            &mut test.holders,
            &mut test.fixture.session,
            &test.dispatchers,
            &mut test.executor,
            128,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    assert!(
        test.fixture
            .session
            .validate_holder_light_for_save()
            .is_err()
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn saved_initialization_matches_java_light_tasks() -> Result<()> {
    let mut rows = Vec::new();
    for has_sky in [false, true] {
        for is_lighted in [false, true] {
            let mut test = prepare_light_initialization(has_sky, is_lighted)?;
            let watch = begin_initialization(&mut test)?;
            let _ = deliver_initialization_tasks(&mut test)?;
            let before = watch.state() == GenerationStepState::Success;
            let mut complete =
                |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
                    anyhow::bail!("unexpected external light callback")
                };
            test.worker.run_saved_light_update(
                &mut test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )?;
            let after = watch.state() == GenerationStepState::Success;
            assert_eq!(
                test.holders
                    .request_generation_stage(CENTER, GenerationStage::InitializeLight)?
                    .context("initialized future missing")?
                    .result,
                Some(GenerationFutureResult::ImposterProtoChunk)
            );
            test.worker.service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                16,
            )?;
            let (lighted, highest) = test
                .worker
                .with_completed_saved_light(
                    &test.holders,
                    &test.fixture.session,
                    CENTER,
                    |lighted, sources| {
                        (
                            lighted,
                            sources.map_or(0, |values| *values.iter().max().unwrap()),
                        )
                    },
                )?
                .context("completed saved light missing")?;
            let view = test.executor.view().context("light view missing")?;
            let byte = |channel, y| -> i32 {
                view.data_layer(channel, CENTER, y)
                    .flatten()
                    .map_or(-1, |layer| i32::from(layer.bytes()[0]))
            };
            rows.push(format!(
                "{has_sky}|{lighted}|{before}|{after}|{highest}|{}|{}|{}|{}",
                byte(LightChannel::Block, 0),
                byte(LightChannel::Block, 1),
                byte(LightChannel::Sky, 0),
                byte(LightChannel::Sky, 1),
            ));
        }
    }
    let java = crate::worldgen::postprocessing_java_results(
        "DeferredSavedLightOracle",
        include_str!("../tests/java/DeferredSavedLightOracle.java"),
        &[],
    );
    assert_eq!(rows, java);
    Ok(())
}

#[test]
fn saved_initialization_rejects_a_changed_chunk_at_the_actual_drain() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    let _ = deliver_initialization_tasks(&mut test)?;
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        None,
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    assert!(
        test.worker
            .run_saved_light_update(
                &mut test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn saved_initialization_rejects_a_live_block_edit_at_the_actual_drain() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    let _ = deliver_initialization_tasks(&mut test)?;
    assert!(test.fixture.session.set_block_for_postprocessing_test(
        IVec3::ZERO,
        native_world::loaded::BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        },
    ));
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    let error = test
        .worker
        .run_saved_light_update(
            &mut test.holders,
            &test.fixture.session,
            &test.dispatchers,
            &mut test.executor,
            &mut complete,
        )
        .unwrap_err();
    assert!(error.to_string().contains("initialization input changed"));
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn saved_initialization_discards_background_work_after_the_chunk_changes() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = start_initialization_stage(&mut test)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        64,
    )?;
    assert!(test.worker.pending.values().any(|pending| matches!(
        &pending.state,
        PendingState::InitializeLight(initialization) if initialization.preparing
    )));
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        None,
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if test
            .worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                64,
            )
            .is_err()
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "stale light preparation did not finish"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn saved_initialization_rejects_unknown_blocks_from_the_preparation_worker() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    test.fixture
        .session
        .set_vanilla_block_ids(Arc::new(BTreeSet::from(["minecraft:air".to_owned()])));
    let watch = start_initialization_stage(&mut test)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let error = loop {
        match test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            64,
        ) {
            Ok(_) => {
                ensure!(
                    Instant::now() < deadline,
                    "invalid light preparation did not finish"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => break error,
        }
    };
    assert!(format!("{error:#}").contains("saved light preparation failed"));
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn saved_light_fails_pending_stages_if_a_background_worker_stops() -> Result<()> {
    for preparation_worker in [false, true] {
        let mut test = bound_reader(true, false)?;
        let watch = begin_read(&mut test)?;
        let (lifetime, stopped) = mpsc::channel();
        drop(lifetime);
        if preparation_worker {
            test.worker.light_alive[0] = stopped;
        } else {
            test.worker.reader_alive = stopped;
        }
        let error = test
            .worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                8,
            )
            .unwrap_err();
        let expected = if preparation_worker {
            "saved light preparation worker stopped"
        } else {
            "saved generation reader stopped"
        };
        assert!(error.to_string().contains(expected));
        assert_eq!(watch.state(), GenerationStepState::Exceptional);
        assert!(test.executor.view().is_none());
    }
    Ok(())
}

#[test]
fn saved_initialization_invalidates_when_an_earlier_callback_starts_a_save() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    test.dispatchers.submit_light_fixed(
        &test.holders,
        CENTER,
        0,
        LightQueueTask::PostNotify { completion: 42 },
    )?;
    let guard = test.fixture.guard.clone();
    let mut complete = |_: &mut LoadingHolders, id, _: LightQueueView<'_>| -> Result<()> {
        ensure!(id == 42, "unexpected external light callback");
        drop(guard.acquire_write()?);
        Ok(())
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task(
                    &mut test.holders,
                    &test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert!(
        test.worker
            .run_saved_light_update(
                &mut test.holders,
                &test.fixture.session,
                &test.dispatchers,
                &mut test.executor,
                &mut complete,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn external_light_callback_id_does_not_complete_a_saved_stage() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    let id = *test
        .worker
        .pending
        .iter()
        .find_map(|(id, pending)| {
            matches!(&pending.state, PendingState::InitializeLight(_)).then_some(id)
        })
        .context("saved light request missing")?;
    test.dispatchers.submit_light_fixed(
        &test.holders,
        CENTER,
        0,
        LightQueueTask::PostNotify { completion: id },
    )?;
    let mut callbacks = 0;
    let mut complete =
        |holders: &mut LoadingHolders, received, _: LightQueueView<'_>| -> Result<()> {
            assert_eq!(received, id);
            assert!(!holders.generation_stage_succeeded(CENTER, GenerationStage::InitializeLight));
            callbacks += 1;
            Ok(())
        };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task(
                    &mut test.holders,
                    &test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    drop(complete);
    assert_eq!(callbacks, 1);
    assert_eq!(watch.state(), GenerationStepState::Success);
    Ok(())
}

#[test]
fn saved_initialization_completes_in_the_automatic_thousand_task_update() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    for _ in 0..THREADED_LIGHT_BATCH_SIZE - 7 {
        test.dispatchers.submit_light_fixed(
            &test.holders,
            CENTER,
            0,
            LightQueueTask::PreUpdate(Vec::new()),
        )?;
    }
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    let mut delivered = 0;
    let mut saw_post = false;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                let post = matches!(&task.task, LightQueueTask::PostInitializeDeferred { .. });
                if post {
                    assert_eq!(watch.state(), GenerationStepState::Pending);
                }
                test.worker.run_saved_light_task(
                    &mut test.holders,
                    &test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
                delivered += 1;
                if post {
                    saw_post = true;
                    assert_eq!(watch.state(), GenerationStepState::Success);
                }
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert!(saw_post);
    assert_eq!(delivered, THREADED_LIGHT_BATCH_SIZE);
    assert_eq!(test.executor.pending_tasks(), Some(0));
    Ok(())
}

#[test]
fn cancelled_saved_initialization_still_finishes_its_started_stage() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    test.task.cancel()?;
    let _ = deliver_initialization_tasks(&mut test)?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    assert!(matches!(
        test.worker.poll_through_saved_light(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: true }
    ));
    Ok(())
}

#[test]
fn saved_initialization_keeps_pre_input_when_post_task_runs_first() -> Result<()> {
    let mut test = prepare_light_initialization(true, true)?;
    let watch = begin_initialization(&mut test)?;
    let mut pre = None;
    let mut post = None;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                match &task.task {
                    LightQueueTask::PreInitialize { .. } => assert!(pre.replace(task).is_none()),
                    LightQueueTask::PostInitializeDeferred { .. } => {
                        assert!(post.replace(task).is_none())
                    }
                    LightQueueTask::PreEvent(_) => test.worker.run_saved_light_task(
                        &mut test.holders,
                        &test.fixture.session,
                        &mut test.dispatchers,
                        &mut test.executor,
                        task,
                        &mut complete,
                    )?,
                    _ => anyhow::bail!("unexpected light task"),
                }
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_task(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        post.context("post task missing")?,
        &mut complete,
    )?;
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    test.worker.run_saved_light_task(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        pre.context("pre task missing")?,
        &mut complete,
    )?;
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(
        test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            16,
        )?,
        1
    );
    assert!(
        test.worker
            .with_completed_saved_light(&test.holders, &test.fixture.session, CENTER, |_, _| (),)?
            .is_some()
    );
    Ok(())
}

#[test]
fn attachment_before_saved_light_submission_fails_the_holder() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let watch = begin_read(&mut test)?;
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        None,
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    test.fixture.session.update(Duration::from_millis(50));
    assert!(test.fixture.session.has_resident_or_parked_chunk(CENTER));
    // An additional incoming copy must not hide the already attached chunk.
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        None,
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let error = loop {
        match test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            8,
        ) {
            Ok(_) => {
                ensure!(Instant::now() < deadline, "saved light read timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => break error,
        }
    };
    assert!(
        error
            .to_string()
            .contains("attached before its light calls")
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.dispatchers.step_light(&test.holders).is_err());
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn saved_reread_rejects_missing_light_unload_history() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let first = begin_read(&mut test)?;
    let chunk = service_until_ready(&mut test)?;
    let area = ChunkArea {
        center: chunk.position,
        radius: 0,
        chunks: BTreeMap::from([(chunk.position, chunk)]),
        missing: Vec::new(),
    };
    let world = area.materialize(&test.fixture.dimension)?;
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(world),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    test.fixture.session.update(Duration::from_millis(50));
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        8,
    )?;
    assert_eq!(first.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_empty(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            8,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    test.fixture
        .session
        .queue_chunk_window(ChunkPos { x: 2, z: 0 }, 0);
    test.fixture.session.update(Duration::from_millis(50));
    assert!(!test.fixture.session.has_resident_or_parked_chunk(CENTER));
    {
        let mut notify = |_, _| Ok(());
        let mut driver = test
            .holders
            .status_driver_with_priorities(&mut notify, &mut test.dispatchers)?;
        let identity = driver
            .schedule(LoadingLevelChange {
                position: CENTER,
                previous: unloaded_level() - 1,
                level: unloaded_level(),
            })?
            .context("old holder missing")?;
        driver.update_highest_allowed_status(identity)?;
        driver.update_futures(identity)?;
    }
    assert!(test.holders.retire_unloaded_holder(CENTER)?);
    let mut again = request_empty(&mut test.holders, &mut test.dispatchers, CENTER)?;
    let GenerationTaskPoll::Waiting { watch, .. } =
        test.worker
            .poll_through_empty(&mut again, &mut test.holders, &test.fixture.session, 8)?
    else {
        anyhow::bail!("saved re-read did not start")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let error = loop {
        match test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            8,
        ) {
            Ok(_) => {
                ensure!(Instant::now() < deadline, "saved light re-read timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => break error,
        }
    };
    assert!(
        error
            .to_string()
            .contains("requires an observed chunk unload")
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

fn attach_saved_chunk_and_retire(test: &mut LightFixture) -> Result<()> {
    let first = begin_read(test)?;
    let chunk = service_until_ready(test)?;
    assert!(
        test.worker
            .submit_saved_light_unload(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                CENTER,
            )
            .is_err()
    );
    let area = ChunkArea {
        center: chunk.position,
        radius: 0,
        chunks: BTreeMap::from([(chunk.position, chunk)]),
        missing: Vec::new(),
    };
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(area.materialize(&test.fixture.dimension)?),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    test.fixture.session.update(Duration::from_millis(50));
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        8,
    )?;
    assert_eq!(first.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_empty(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            8,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    assert!(
        test.worker
            .submit_saved_light_unload(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                CENTER,
            )
            .is_err()
    );
    test.fixture
        .session
        .queue_chunk_window(ChunkPos { x: 2, z: 0 }, 0);
    test.fixture.session.update(Duration::from_millis(50));
    assert!(!test.fixture.session.has_resident_or_parked_chunk(CENTER));
    {
        let mut notify = |_, _| Ok(());
        let mut driver = test
            .holders
            .status_driver_with_priorities(&mut notify, &mut test.dispatchers)?;
        let identity = driver
            .schedule(LoadingLevelChange {
                position: CENTER,
                previous: unloaded_level() - 1,
                level: unloaded_level(),
            })?
            .context("old holder missing")?;
        driver.update_highest_allowed_status(identity)?;
        driver.update_futures(identity)?;
    }
    assert!(test.holders.retire_unloaded_holder(CENTER)?);
    Ok(())
}

fn dispatch_saved_light(test: &mut LightFixture) -> Result<Vec<&'static str>> {
    let mut labels = Vec::new();
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                labels.push(match &task.task {
                    LightQueueTask::PreEvent(_) => "saved",
                    LightQueueTask::PreUpdate(_) => "unload",
                    _ => anyhow::bail!("unexpected light task"),
                });
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    Ok(labels)
}

fn drain_saved_light(test: &mut LightFixture) -> Result<usize> {
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected light callback")
    };
    test.executor
        .run_update(&mut test.holders, &test.dispatchers, &mut complete)
}

#[test]
fn saved_light_unload_allows_a_later_read_with_observed_drains() -> Result<()> {
    for has_sky in [false, true] {
        for separate_drains in [false, true] {
            let mut test = bound_reader(has_sky, false)?;
            attach_saved_chunk_and_retire(&mut test)?;
            let saved_tasks = if has_sky { 5 } else { 3 };
            if separate_drains {
                assert_eq!(dispatch_saved_light(&mut test)?, vec!["saved"; saved_tasks]);
                assert_eq!(drain_saved_light(&mut test)?, saved_tasks);
                assert_eq!(
                    test.executor
                        .view()
                        .unwrap()
                        .data_layer(LightChannel::Block, CENTER, 1)
                        .unwrap()
                        .unwrap()
                        .bytes()[0],
                    0x33
                );
            }
            test.worker.submit_saved_light_unload(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                CENTER,
            )?;
            assert!(
                test.worker
                    .submit_saved_light_unload(
                        &mut test.holders,
                        &test.fixture.session,
                        &mut test.dispatchers,
                        &mut test.executor,
                        CENTER,
                    )
                    .is_err()
            );
            if separate_drains {
                assert_eq!(dispatch_saved_light(&mut test)?, ["unload"]);
                assert_eq!(drain_saved_light(&mut test)?, 1);
                assert!(
                    test.executor
                        .view()
                        .unwrap()
                        .data_layer(LightChannel::Block, CENTER, 1)
                        .unwrap()
                        .is_none()
                );
            }
            test.task = request_empty(&mut test.holders, &mut test.dispatchers, CENTER)?;
            let second = begin_read(&mut test)?;
            let _chunk = service_until_ready(&mut test)?;
            assert_eq!(second.state(), GenerationStepState::Pending);
            let mut expected = Vec::new();
            if !separate_drains {
                expected.extend(vec!["saved"; saved_tasks]);
                expected.push("unload");
            }
            expected.extend(vec!["saved"; saved_tasks]);
            assert_eq!(dispatch_saved_light(&mut test)?, expected);
            assert_eq!(drain_saved_light(&mut test)?, expected.len());
            let view = test.executor.view().context("light view missing")?;
            assert_eq!(
                view.data_layer(LightChannel::Block, CENTER, 1)
                    .unwrap()
                    .unwrap()
                    .bytes()[0],
                0x33
            );
            if has_sky {
                assert_eq!(
                    view.data_layer(LightChannel::Sky, CENTER, -1)
                        .unwrap()
                        .unwrap()
                        .bytes()[0],
                    0x11
                );
            }
        }
    }
    Ok(())
}

#[test]
fn saved_light_unload_rejects_a_pending_session_copy() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    attach_saved_chunk_and_retire(&mut test)?;
    test.fixture.session.queue_streamed_chunk(
        CENTER,
        Some(chunk_world(test.fixture.source)),
        None,
        None,
        None,
        Some(test.fixture.guard.read_stamp()?),
    );
    assert!(
        test.worker
            .submit_saved_light_unload(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                CENTER,
            )
            .is_err()
    );
    assert!(test.executor.view().is_some());
    Ok(())
}

#[test]
fn saved_light_unload_invalidates_a_stale_world() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    attach_saved_chunk_and_retire(&mut test)?;
    drop(test.fixture.guard.acquire_write()?);
    assert!(
        test.worker
            .submit_saved_light_unload(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                CENTER,
            )
            .is_err()
    );
    assert!(test.executor.view().is_none());
    assert!(test.dispatchers.step_light(&test.holders).is_err());
    Ok(())
}

#[test]
fn stale_reader_does_not_invalidate_an_unrelated_light_engine() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let watch = begin_read(&mut test)?;
    let mut other = bound_reader(true, false)?;
    drop(test.fixture.guard.acquire_write()?);
    assert!(
        test.worker
            .submit_saved_light_unload(
                &mut other.holders,
                &test.fixture.session,
                &mut other.dispatchers,
                &mut other.executor,
                CENTER,
            )
            .is_err()
    );
    assert!(other.executor.view().is_some());
    assert!(other.dispatchers.step_light(&other.holders).is_ok());
    assert!(
        test.worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                8,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.executor.view().is_none());
    Ok(())
}

#[test]
fn unsupported_saved_light_fails_before_publishing_the_read() -> Result<()> {
    let mut test = bound_reader(true, true)?;
    let watch = begin_read(&mut test)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let error = loop {
        match test.worker.service_with_light(
            &mut test.holders,
            &test.fixture.session,
            &mut test.dispatchers,
            &mut test.executor,
            8,
        ) {
            Ok(_) => {
                ensure!(Instant::now() < deadline, "saved light read timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => break error,
        }
    };
    assert!(format!("{error:#}").contains("outside the light range"));
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.dispatchers.step_light(&test.holders).is_err());
    assert_eq!(test.executor.pending_tasks(), None);
    Ok(())
}

#[test]
fn saved_reader_rejects_wrong_engine_or_changed_dimension_light() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let mut other_worker = start(&test.fixture, &test.holders)?;
    assert!(
        other_worker
            .bind_saved_light(
                &test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
            )
            .is_err()
    );

    let mut other_holders = LoadingHolders::new_with_status_tracking()?;
    let mut other_dispatchers =
        HolderTaskDispatchers::<GenerationRequest>::attach(&mut other_holders)?;
    let tracker = QueuedSectionLightTracker::fresh(true, true, []).unwrap();
    let mut other_executor =
        HolderLightExecutor::attach(&other_holders, &mut other_dispatchers, tracker)?;
    assert!(
        test.worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut other_dispatchers,
                &mut other_executor,
                8,
            )
            .is_err()
    );
    test.fixture
        .session
        .set_has_skylight(false)
        .map_err(anyhow::Error::msg)?;
    assert!(
        test.worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                8,
            )
            .is_err()
    );
    test.fixture
        .session
        .set_has_skylight(true)
        .map_err(anyhow::Error::msg)?;
    let watch = begin_read(&mut test)?;
    let _ = service_until_ready(&mut test)?;
    assert_eq!(watch.state(), GenerationStepState::Pending);
    Ok(())
}

#[test]
fn saved_reader_cannot_bind_after_terrain_was_attached() -> Result<()> {
    let mut fixture = fixture(Some("minecraft:full"), true)?;
    fixture
        .session
        .set_has_skylight(true)
        .map_err(anyhow::Error::msg)?;
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<GenerationRequest>::attach(&mut holders)?;
    let tracker = QueuedSectionLightTracker::fresh(true, true, []).unwrap();
    let mut executor = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    let mut worker = start(&fixture, &holders)?;
    assert!(
        worker
            .bind_saved_light(&holders, &fixture.session, &mut dispatchers, &mut executor,)
            .is_err()
    );
    assert_eq!(worker.service(&mut holders, &fixture.session, 8)?, 0);
    Ok(())
}

#[test]
fn saved_reader_rejects_an_engine_with_prior_light_history() -> Result<()> {
    let mut fixture = fixture(Some("minecraft:full"), false)?;
    fixture
        .session
        .set_has_skylight(true)
        .map_err(anyhow::Error::msg)?;
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<GenerationRequest>::attach(&mut holders)?;
    let mut tracker = QueuedSectionLightTracker::fresh(true, true, [CENTER]).unwrap();
    tracker
        .apply_events(&[QueuedLightEvent::Retain {
            position: CENTER,
            retain: true,
        }])
        .context("could not prepare prior light history")?;
    let mut executor = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    let mut worker = start(&fixture, &holders)?;
    assert!(
        worker
            .bind_saved_light(&holders, &fixture.session, &mut dispatchers, &mut executor)
            .is_err()
    );
    assert_eq!(worker.service(&mut holders, &fixture.session, 8)?, 0);
    Ok(())
}

#[test]
fn saved_world_revision_change_invalidates_light_and_pending_reads() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let watch = begin_read(&mut test)?;
    let _ = service_until_ready(&mut test)?;
    assert!(test.executor.view().is_some());
    drop(test.fixture.guard.acquire_write()?);
    assert!(test.executor.view().is_none());
    assert_eq!(test.executor.pending_tasks(), None);
    assert!(
        test.worker
            .service_with_light(
                &mut test.holders,
                &test.fixture.session,
                &mut test.dispatchers,
                &mut test.executor,
                8,
            )
            .is_err()
    );
    assert_eq!(watch.state(), GenerationStepState::Exceptional);
    assert!(test.dispatchers.step_light(&test.holders).is_err());
    Ok(())
}

#[test]
fn saved_light_patch_rejects_a_changed_world_epoch() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    test.executor
        .cover_chunk_halo(&test.holders, &test.dispatchers, CENTER)?;
    let capture = test
        .executor
        .capture_columns(&test.holders, &test.dispatchers, [CENTER])?;
    let mut world = chunk_world(None);
    let original = Arc::clone(&world.chunks[&CENTER]);
    let patch = capture
        .prepare_world_patch(
            &world,
            None,
            LightBounds::new(0, 16).context("light bounds")?,
            DisabledLightChannels::Preserve,
        )
        .context("prepare saved light patch")?;
    drop(test.fixture.guard.acquire_write()?);
    assert!(
        test.executor
            .apply_world_patch(&test.holders, &test.dispatchers, patch, &mut world)
            .is_err()
    );
    assert!(Arc::ptr_eq(&original, &world.chunks[&CENTER]));
    assert!(
        test.executor
            .capture_columns(&test.holders, &test.dispatchers, [CENTER])
            .is_err()
    );
    Ok(())
}

#[test]
fn copied_saved_chunk_light_is_bound_to_the_reader_and_engine() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    let _watch = begin_read(&mut test)?;
    let chunk = service_until_ready(&mut test)?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected saved light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.executor
        .run_update(&mut test.holders, &test.dispatchers, &mut complete)?;
    let bounds = LightBounds::new(0, 32).context("light bounds")?;
    let capture = test.executor.capture_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        CENTER,
        bounds,
    )?;
    let draft = test.executor.with_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        &capture,
        |raw| {
            let mut draft = native_persistence::edit::draft_chunk_blocks(
                &chunk.document,
                native_persistence::world::ChunkPos {
                    x: CENTER.x,
                    z: CENTER.z,
                },
                &[],
            )?;
            draft.stage_copied_chunk_light(raw, true)?;
            Ok(draft)
        },
    )?;
    assert_eq!(draft.document(), chunk.document.as_ref());
    let mut other = bound_reader(true, false)?;
    other
        .executor
        .cover_chunk_halo(&other.holders, &other.dispatchers, CENTER)?;
    assert!(
        other
            .executor
            .with_saved_chunk_light(&other.holders, &other.dispatchers, &capture, |_| Ok(()),)
            .is_err()
    );

    test.executor
        .cover_chunk_halo(&test.holders, &test.dispatchers, CENTER)?;
    let called = std::cell::Cell::new(false);
    assert!(
        test.executor
            .with_saved_chunk_light(&test.holders, &test.dispatchers, &capture, |_| {
                called.set(true);
                Ok(())
            },)
            .is_err()
    );
    assert!(!called.get());
    let capture = test.executor.capture_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        CENTER,
        bounds,
    )?;
    drop(test.fixture.guard.acquire_write()?);
    assert!(
        test.executor
            .with_saved_chunk_light(&test.holders, &test.dispatchers, &capture, |_| {
                called.set(true);
                Ok(())
            },)
            .is_err()
    );
    assert!(!called.get());
    Ok(())
}

#[test]
fn copied_saved_chunk_light_detects_a_waiting_writer() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    test.executor
        .cover_chunk_halo(&test.holders, &test.dispatchers, CENTER)?;
    let capture = test.executor.capture_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        CENTER,
        LightBounds::new(0, 32).unwrap(),
    )?;
    let stamp = test.fixture.guard.read_stamp()?;
    let guard = test.fixture.guard.clone();
    let mut writer = None;
    let result =
        test.executor
            .with_saved_chunk_light(&test.holders, &test.dispatchers, &capture, |_| {
                writer = Some(std::thread::spawn(move || {
                    drop(guard.acquire_write().unwrap())
                }));
                let deadline = Instant::now() + Duration::from_secs(10);
                while stamp.is_current() {
                    ensure!(
                        Instant::now() < deadline,
                        "writer did not invalidate the captured epoch"
                    );
                    std::thread::yield_now();
                }
                Ok(())
            });
    writer.unwrap().join().unwrap();
    assert!(result.is_err());
    Ok(())
}

#[test]
fn light_patch_captured_before_saved_reader_binding_is_rejected() -> Result<()> {
    let mut fixture = fixture_with_sections(
        Some("minecraft:full"),
        false,
        None,
        Some(saved_sections(false)),
    )?;
    fixture
        .session
        .set_has_skylight(true)
        .map_err(anyhow::Error::msg)?;
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<GenerationRequest>::attach(&mut holders)?;
    let tracker =
        QueuedSectionLightTracker::fresh(true, true, [CENTER]).context("fresh light tracker")?;
    let mut executor = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    let capture = executor.capture_columns(&holders, &dispatchers, [CENTER])?;
    let mut world = chunk_world(None);
    let original = Arc::clone(&world.chunks[&CENTER]);
    let patch = capture
        .prepare_world_patch(
            &world,
            None,
            LightBounds::new(0, 16).context("light bounds")?,
            DisabledLightChannels::Preserve,
        )
        .context("prepare unbound light patch")?;
    let mut worker = start(&fixture, &holders)?;
    worker.bind_saved_light(&holders, &fixture.session, &mut dispatchers, &mut executor)?;
    assert!(
        executor
            .apply_world_patch(&holders, &dispatchers, patch, &mut world)
            .is_err()
    );
    assert!(Arc::ptr_eq(&original, &world.chunks[&CENTER]));
    Ok(())
}

#[test]
fn saved_world_change_during_light_callback_invalidates_the_executor() -> Result<()> {
    let mut test = bound_reader(true, false)?;
    test.dispatchers.submit_light_fixed(
        &test.holders,
        CENTER,
        0,
        LightQueueTask::PostNotify { completion: 7 },
    )?;
    let guard = test.fixture.guard.clone();
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| {
        drop(guard.acquire_write()?);
        Ok(())
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    let error = test
        .executor
        .run_update(&mut test.holders, &test.dispatchers, &mut complete)
        .unwrap_err();
    assert!(error.to_string().contains("saved light world changed"));
    assert!(test.executor.view().is_none());
    assert!(test.dispatchers.step_light(&test.holders).is_err());
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires a private 26.3 world fixture under target/region-test-temp"]
fn saved_light_reads_a_real_world_copy() -> Result<()> {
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
    let directory = tempfile::Builder::new()
        .prefix("saved-light-")
        .tempdir_in(&root)?;
    std::fs::copy(source.join("level.dat"), directory.path().join("level.dat"))?;
    let region = std::path::Path::new("dimensions/minecraft/overworld/region/r.0.0.mca");
    let destination = directory.path().join(region);
    std::fs::create_dir_all(destination.parent().context("region parent missing")?)?;
    std::fs::copy(source.join(region), &destination)?;
    let original_region = std::fs::read(&destination)?;

    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(directory.path(), dimension.clone())?;
    let guard = reader.session_guard().context("test world is not locked")?;
    let saved = native_persistence::world::ChunkPos { x: 20, z: 20 };
    let position = ChunkPos {
        x: saved.x,
        z: saved.z,
    };
    let area = reader.read_area(saved, 0)?;
    let source_chunk = area.chunks.get(&saved).context("saved chunk missing")?;
    ensure!(source_chunk.is_full(), "saved chunk is not FULL");
    let fingerprint = nbt::fingerprint(&source_chunk.document)?;
    let world = area.materialize(&dimension)?;
    let bounds = LightBounds::new(-64, 320).context("overworld light bounds invalid")?;
    let expected = QueuedSectionLightTracker::saved_chunk_events(&world, position, bounds, true)
        .context("saved light data is incomplete")?;
    ensure!(!expected.is_empty(), "fixture has no saved light calls");
    drop(reader);
    let player = PlayerState {
        position: Vec3::new(328.5, 80.0, 328.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: PlayerPose::Standing,
    };
    let mut session = LoadedSession::new(
        World::new("minecraft:overworld"),
        IVec3::ZERO,
        BuildBounds {
            min_y: -64,
            max_y: 320,
        },
        player,
    )
    .map_err(anyhow::Error::msg)?;
    session.bind_saved_world_session(guard.clone())?;
    let fixture = Fixture {
        directory,
        dimension,
        guard,
        session,
        source: Some(fingerprint),
    };
    let mut test = bind_fixture_at(fixture, true, position)?;
    let watch = begin_read(&mut test)?;
    let chunk = service_until_ready_at(&mut test, position)?;
    assert_eq!(nbt::fingerprint(&chunk.document)?, fingerprint);
    assert_eq!(watch.state(), GenerationStepState::Pending);

    let mut index = 0;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected saved light callback")
    };
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            position: dispatched,
            tasks,
            schedule,
        } = step
        {
            assert_eq!(dispatched, position);
            for task in tasks {
                let LightQueueTask::PreEvent(actual) = &task.task else {
                    anyhow::bail!("unexpected saved light task")
                };
                let equal = match (expected.get(index), actual) {
                    (
                        Some(QueuedLightEvent::Retain {
                            position: a,
                            retain: x,
                        }),
                        QueuedLightEvent::Retain {
                            position: b,
                            retain: y,
                        },
                    ) => a == b && x == y,
                    (
                        Some(QueuedLightEvent::Queue {
                            channel: a,
                            position: p,
                            section_y: y,
                            bytes: x,
                        }),
                        QueuedLightEvent::Queue {
                            channel: b,
                            position: q,
                            section_y: z,
                            bytes: v,
                        },
                    ) => a == b && p == q && y == z && x == v,
                    _ => false,
                };
                ensure!(equal, "saved light event {index} differs");
                index += 1;
                test.executor.run_task(
                    &mut test.holders,
                    &mut test.dispatchers,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    assert_eq!(index, expected.len());
    assert_eq!(
        test.executor
            .run_update(&mut test.holders, &test.dispatchers, &mut complete)?,
        expected.len()
    );
    let stamp = test.fixture.guard.read_stamp()?;
    {
        let _lease = stamp.lock_current()?;
        let view = test.executor.view().context("saved light view missing")?;
        for event in &expected {
            if let QueuedLightEvent::Queue {
                channel,
                position,
                section_y,
                bytes: Some(bytes),
            } = event
            {
                let layer = view
                    .data_layer(*channel, *position, *section_y)
                    .context("light column missing")?
                    .context("saved light layer missing")?;
                assert_eq!(layer.bytes().as_ref(), bytes.as_ref());
            }
        }
    }
    test.fixture.session.queue_chunk_window(position, 0);
    test.fixture.session.queue_streamed_chunk(
        position,
        Some(world),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(stamp),
    );
    test.fixture.session.update(Duration::from_millis(50));
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        8,
    )?;
    assert_eq!(watch.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_empty(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            8,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    test.fixture.session.queue_chunk_window(
        ChunkPos {
            x: position.x + 2,
            z: position.z,
        },
        0,
    );
    test.fixture.session.update(Duration::from_millis(50));
    assert!(!test.fixture.session.has_resident_or_parked_chunk(position));
    {
        let mut notify = |_, _| Ok(());
        let mut driver = test
            .holders
            .status_driver_with_priorities(&mut notify, &mut test.dispatchers)?;
        let identity = driver
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level() - 1,
                level: unloaded_level(),
            })?
            .context("old holder missing")?;
        driver.update_highest_allowed_status(identity)?;
        driver.update_futures(identity)?;
    }
    assert!(test.holders.retire_unloaded_holder(position)?);
    test.worker.submit_saved_light_unload(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        position,
    )?;
    assert_eq!(dispatch_saved_light(&mut test)?, ["unload"]);
    assert_eq!(drain_saved_light(&mut test)?, 1);

    test.task = request_empty(&mut test.holders, &mut test.dispatchers, position)?;
    let second = begin_read(&mut test)?;
    let chunk = service_until_ready_at(&mut test, position)?;
    assert_eq!(nbt::fingerprint(&chunk.document)?, fingerprint);
    assert_eq!(second.state(), GenerationStepState::Pending);
    assert_eq!(
        dispatch_saved_light(&mut test)?,
        vec!["saved"; expected.len()]
    );
    assert_eq!(drain_saved_light(&mut test)?, expected.len());
    let stamp = test.fixture.guard.read_stamp()?;
    {
        let _lease = stamp.lock_current()?;
        let view = test.executor.view().context("saved light view missing")?;
        for event in &expected {
            if let QueuedLightEvent::Queue {
                channel,
                position,
                section_y,
                bytes: Some(bytes),
            } = event
            {
                let layer = view
                    .data_layer(*channel, *position, *section_y)
                    .context("light column missing")?
                    .context("saved light layer missing after re-read")?;
                assert_eq!(layer.bytes().as_ref(), bytes.as_ref());
            }
        }
    }
    let minecraft =
        native_resources::default_minecraft_dir().context("Minecraft directory missing")?;
    let resources = native_resources::packs::ResourceStack::open(&minecraft)?;
    test.fixture
        .session
        .set_vanilla_block_ids(resources.vanilla_block_ids_shared()?);
    let area = ChunkArea {
        center: chunk.position,
        radius: 0,
        chunks: BTreeMap::from([(chunk.position, chunk)]),
        missing: Vec::new(),
    };
    let world = area.materialize(&test.fixture.dimension)?;
    let expected_sources =
        native_world::sky_light::generated_chunk_sky_sources(&world, bounds, position)
            .context("real saved sky sources are incomplete")?;
    test.fixture.session.queue_chunk_window(position, 0);
    test.fixture.session.queue_streamed_chunk(
        position,
        Some(world),
        None,
        Some(SavedPoiData::Missing),
        None,
        Some(stamp),
    );
    test.fixture.session.update(Duration::from_millis(50));
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    assert_eq!(second.state(), GenerationStepState::Success);
    assert!(matches!(
        test.worker.poll_through_empty(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    request_light_target(&mut test, position)?;
    let initialization = begin_initialization(&mut test)?;
    assert_eq!(deliver_initialization_tasks(&mut test)?, ["pre", "post"]);
    assert_eq!(initialization.state(), GenerationStepState::Pending);
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("unexpected external light callback")
    };
    test.worker.run_saved_light_update(
        &mut test.holders,
        &test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(initialization.state(), GenerationStepState::Success);
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let same_sources = test.worker.with_completed_saved_light(
        &test.holders,
        &test.fixture.session,
        position,
        |_, sources| sources == Some(expected_sources.as_ref()),
    )?;
    assert_eq!(same_sources, Some(true));
    let initialized = test
        .worker
        .completed
        .get(&position)
        .and_then(|entry| entry.source.light_initialization.as_ref())
        .context("real saved light initialization missing")?;
    let sections = initialized
        .input
        .initialization_events()?
        .into_iter()
        .map(|event| match event {
            QueuedLightEvent::SectionStatus {
                section_y,
                nonempty: true,
                ..
            } => Ok(section_y.to_string()),
            _ => anyhow::bail!("unexpected initialization event"),
        })
        .collect::<Result<Vec<_>>>()?
        .join(",");
    let heights = expected_sources
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let bytes = test
        .worker
        .with_completed_saved_source(&test.holders, &test.fixture.session, position, nbt::write)?
        .context("real saved source missing")??;
    let input = test
        .fixture
        .directory
        .path()
        .join("light-initialization-source.nbt");
    std::fs::write(&input, bytes)?;
    let input = input.to_str().context("source path is not Unicode")?;
    let java = crate::worldgen::postprocessing_java_results(
        "DeferredSavedLightOracle",
        include_str!("../tests/java/DeferredSavedLightOracle.java"),
        &[input],
    );
    assert_eq!(java, [format!("H|{heights}"), format!("S|{sections}")]);

    assert!(matches!(
        test.worker.poll_through_saved_light(
            &mut test.task,
            &mut test.holders,
            &test.fixture.session,
            16,
        )?,
        GenerationTaskPoll::Finished { cancelled: false }
    ));
    ensure!(
        test.worker.with_completed_saved_light(
            &test.holders,
            &test.fixture.session,
            position,
            |lighted, _| lighted,
        )? == Some(true),
        "real fixture is not already lighted"
    );
    let light = begin_saved_chunk_light_at(&mut test, position)?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    while let Some(step) = test.dispatchers.step_light(&test.holders)? {
        if let ChunkDispatchStep::Dispatched {
            tasks, schedule, ..
        } = step
        {
            for task in tasks {
                test.worker.run_saved_light_task_mut(
                    &mut test.holders,
                    &mut test.fixture.session,
                    &mut test.dispatchers,
                    &mut test.executor,
                    task,
                    &mut complete,
                )?;
            }
            test.dispatchers.finish_light_scheduling(schedule)?;
        }
    }
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    assert_eq!(light.state(), GenerationStepState::Success);
    test.worker.run_saved_light_update_mut(
        &mut test.holders,
        &mut test.fixture.session,
        &test.dispatchers,
        &mut test.executor,
        &mut complete,
    )?;
    test.worker.service_with_light(
        &mut test.holders,
        &test.fixture.session,
        &mut test.dispatchers,
        &mut test.executor,
        16,
    )?;
    let draft = test
        .worker
        .draft_completed_saved_chunk_light(
            &test.holders,
            &test.fixture.session,
            &test.dispatchers,
            &test.executor,
            position,
        )?
        .context("real saved light draft is missing")?;
    let capture = test.executor.capture_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        position,
        bounds,
    )?;
    let expected = test.executor.with_saved_chunk_light(
        &test.holders,
        &test.dispatchers,
        &capture,
        |capture| {
            use std::fmt::Write as _;
            let hex = |bytes: Option<&Arc<[u8; 2048]>>| {
                let Some(bytes) = bytes else {
                    return "-".to_owned();
                };
                let mut output = String::with_capacity(bytes.len() * 2);
                for byte in bytes.iter() {
                    write!(&mut output, "{byte:02x}").unwrap();
                }
                output
            };
            Ok(capture
                .sections()
                .iter()
                .filter(|section| section.block.is_some() || section.sky.is_some())
                .map(|section| {
                    format!(
                        "Y|{}|{}|{}",
                        section.y,
                        hex(section.block.as_ref()),
                        hex(section.sky.as_ref())
                    )
                })
                .collect::<Vec<_>>())
        },
    )?;
    let output = test
        .fixture
        .directory
        .path()
        .join("completed-saved-light.nbt");
    std::fs::write(&output, nbt::write(draft.document())?)?;
    let output = output.to_str().context("draft path is not Unicode")?;
    let java = crate::worldgen::postprocessing_java_results(
        "CopiedSavedLightNbtOracle",
        include_str!("../tests/java/CopiedSavedLightNbtOracle.java"),
        &[output],
    );
    ensure!(
        java.len() == expected.len(),
        "Java light section count differs"
    );
    for (actual, expected) in java.iter().zip(&expected) {
        let y = expected
            .split('|')
            .nth(1)
            .context("expected section Y missing")?;
        ensure!(
            actual == expected,
            "Java round-trip light differs in section {y}"
        );
    }
    assert_eq!(std::fs::read(destination)?, original_region);
    Ok(())
}
