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
                        element_type: nbt::TagType::Compound,
                        values: vec![Tag::Compound(vec![(
                            "Name".into(),
                            Tag::String(name.into()),
                        )])],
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
    worker.bind_saved_light(&holders, &fixture.session, &dispatchers, &mut executor)?;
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
    let mut test = bind_fixture(fixture, has_sky)?;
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
                &test.dispatchers,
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
            .bind_saved_light(&holders, &fixture.session, &dispatchers, &mut executor,)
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
            .bind_saved_light(&holders, &fixture.session, &dispatchers, &mut executor)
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
    worker.bind_saved_light(&holders, &fixture.session, &dispatchers, &mut executor)?;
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
    std::fs::copy(source.join(region), destination)?;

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
    Ok(())
}
