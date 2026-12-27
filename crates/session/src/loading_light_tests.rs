use std::cell::{Cell, RefCell};

use super::*;
use native_world::generation_light::{
    ChunkDispatchStep, DeferredLightId, DisabledLightChannels, DispatchedLightTask, LightChannel,
    LightCheckInputs, LightQueueTask, LightQueueView, LightScheduleReceipt, QueuedLightEvent,
    QueuedSectionLightTracker, THREADED_LIGHT_BATCH_SIZE,
};
use native_world::{
    block_light::LightBounds,
    loaded::{BLOCK_COUNT, BlockState, Chunk, Section, World},
};

fn setup() -> Result<(
    LoadingHolders,
    HolderTaskDispatchers<()>,
    HolderLightExecutor,
)> {
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::attach(&mut holders)?;
    let tracker = QueuedSectionLightTracker::fresh(true, true, []).context("light tracker")?;
    let light = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    Ok((holders, dispatchers, light))
}

fn dispatched(
    holders: &LoadingHolders,
    dispatchers: &mut HolderTaskDispatchers<()>,
) -> Result<(Vec<DispatchedLightTask>, LightScheduleReceipt)> {
    loop {
        match dispatchers.step_light(holders)? {
            Some(ChunkDispatchStep::Dispatched {
                tasks, schedule, ..
            }) => return Ok((tasks, schedule)),
            Some(ChunkDispatchStep::Released { .. }) => anyhow::bail!("unexpected release"),
            Some(_) => {}
            None => anyhow::bail!("light task was not dispatched"),
        }
    }
}

#[test]
fn holder_light_patch_rejects_a_different_coordinator_or_later_update() -> Result<()> {
    let (mut holders, dispatchers, mut light) = setup()?;
    let (other_holders, _, _) = setup()?;
    let position = ChunkPos { x: 0, z: 0 };
    let bounds = LightBounds::new(0, 16).context("light bounds")?;
    let mut world = World::new("minecraft:overworld");
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::new(),
        }),
    );
    light.cover_chunk_halo(&holders, &dispatchers, position)?;
    let capture = light.capture_columns(&holders, &dispatchers, [position])?;
    let prepare = |world: &World| {
        capture
            .prepare_world_patch(world, None, bounds, DisabledLightChannels::Preserve)
            .context("prepare light patch")
    };
    let original = Arc::clone(&world.chunks[&position]);
    assert!(
        light
            .apply_world_patch(&other_holders, &dispatchers, prepare(&world)?, &mut world)
            .is_err()
    );
    assert!(Arc::ptr_eq(&original, &world.chunks[&position]));

    let stale = prepare(&world)?;
    light.run_update(&mut holders, &dispatchers, &mut |_, _, _| Ok(()))?;
    assert!(
        light
            .apply_world_patch(&holders, &dispatchers, stale, &mut world)
            .is_err()
    );
    assert!(Arc::ptr_eq(&original, &world.chunks[&position]));
    let fresh = light
        .capture_columns(&holders, &dispatchers, [position])?
        .prepare_world_patch(&world, None, bounds, DisabledLightChannels::Preserve)
        .context("prepare current light patch")?;
    assert_eq!(
        light.apply_world_patch(&holders, &dispatchers, fresh, &mut world)?,
        BTreeSet::from([position])
    );
    assert!(!Arc::ptr_eq(&original, &world.chunks[&position]));
    Ok(())
}

#[test]
fn holder_light_resolves_block_checks_only_during_the_observed_update() -> Result<()> {
    struct Checks {
        world: World,
        sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        checks: Vec<Vec<[i32; 3]>>,
        completed: Vec<u64>,
    }

    impl HolderLightHooks for Checks {
        fn block_checks(
            &mut self,
            _: &mut LoadingHolders,
            positions: &[[i32; 3]],
        ) -> Result<LightCheckInputs<'_>> {
            self.checks.push(positions.to_vec());
            Ok(LightCheckInputs {
                world: &self.world,
                bounds: LightBounds::new(0, 32).context("light bounds")?,
                sky_sources: &self.sources,
            })
        }

        fn completed(
            &mut self,
            _: &mut LoadingHolders,
            completion: u64,
            _: LightQueueView<'_>,
        ) -> Result<()> {
            self.completed.push(completion);
            Ok(())
        }
    }

    let position = ChunkPos { x: 0, z: 0 };
    let block = [8, 8, 8];
    let (mut holders, mut dispatchers, mut light) = setup()?;
    light.cover_chunk_halo(&holders, &dispatchers, position)?;
    for task in [
        LightQueueTask::PostNotify { completion: 5 },
        LightQueueTask::PreCheckBlock { position: block },
        LightQueueTask::PreCheckBlock { position: block },
    ] {
        dispatchers.submit_light_fixed(&holders, position, 0, task)?;
    }
    let mut hooks = Checks {
        world: World::new("minecraft:overworld"),
        sources: BTreeMap::new(),
        checks: Vec::new(),
        completed: Vec::new(),
    };
    let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    for task in tasks {
        light.run_task_with_hooks(&mut holders, &mut dispatchers, task, &mut hooks)?;
    }
    dispatchers.finish_light_scheduling(schedule)?;
    assert!(hooks.checks.is_empty());
    assert!(hooks.completed.is_empty());
    assert_eq!(
        light.run_update_with_hooks(&mut holders, &dispatchers, &mut hooks)?,
        3
    );
    assert_eq!(hooks.checks, [vec![block, block]]);
    assert_eq!(hooks.completed, [5]);
    assert!(light.view().is_some());
    Ok(())
}

#[test]
fn holder_light_resolves_source_tasks_in_the_same_observed_update() -> Result<()> {
    struct Sources {
        world: World,
        sky: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        observed: Vec<Vec<ChunkPos>>,
        completed: Vec<u64>,
    }

    impl HolderLightHooks for Sources {
        fn source_propagations(
            &mut self,
            _: &mut LoadingHolders,
            chunks: &[ChunkPos],
            positions: &[[i32; 3]],
        ) -> Result<LightCheckInputs<'_>> {
            ensure!(positions.is_empty(), "unexpected block checks");
            self.observed.push(chunks.to_vec());
            Ok(LightCheckInputs {
                world: &self.world,
                bounds: LightBounds::new(0, 16).context("light bounds")?,
                sky_sources: &self.sky,
            })
        }

        fn completed(
            &mut self,
            _: &mut LoadingHolders,
            completion: u64,
            view: LightQueueView<'_>,
        ) -> Result<()> {
            ensure!(
                view.visible_layer(LightChannel::Block, ChunkPos { x: 0, z: 0 }, 0)
                    .flatten()
                    .is_some(),
                "source section is missing"
            );
            self.completed.push(completion);
            Ok(())
        }
    }

    let position = ChunkPos { x: 0, z: 0 };
    let mut world = World::new("minecraft:the_nether");
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::from([(
                0,
                Arc::new(Section {
                    blocks: Some(Box::new([air; BLOCK_COUNT])),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                }),
            )]),
        }),
    );
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<()>::attach(&mut holders)?;
    let tracker = QueuedSectionLightTracker::fresh(true, false, []).context("light tracker")?;
    let mut light = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
    light.cover_chunk_halo(&holders, &dispatchers, position)?;
    for task in [
        LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
            position,
            section_y: 0,
            nonempty: true,
        }),
        LightQueueTask::PrePropagateSources { position },
        LightQueueTask::PostNotify { completion: 6 },
    ] {
        dispatchers.submit_light_fixed(&holders, position, 0, task)?;
    }
    let mut hooks = Sources {
        world,
        sky: BTreeMap::new(),
        observed: Vec::new(),
        completed: Vec::new(),
    };
    let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    for task in tasks {
        light.run_task_with_hooks(&mut holders, &mut dispatchers, task, &mut hooks)?;
    }
    dispatchers.finish_light_scheduling(schedule)?;
    assert!(hooks.observed.is_empty());
    assert_eq!(
        light.run_update_with_hooks(&mut holders, &dispatchers, &mut hooks)?,
        3
    );
    assert_eq!(hooks.observed, [vec![position]]);
    assert_eq!(hooks.completed, [6]);
    assert!(light.view().is_some());
    Ok(())
}

#[test]
fn holder_light_chunk_finishes_only_in_the_deferred_post_update() -> Result<()> {
    struct ChunkHooks {
        owner: Arc<()>,
        started: StartedGenerationStage,
        world: World,
        sky: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        initially_lit: bool,
        pre_done: bool,
        post_done: bool,
        sources: usize,
    }

    impl HolderLightHooks for ChunkHooks {
        fn light_chunk(
            &mut self,
            holders: &mut LoadingHolders,
            request: &DeferredLightId,
        ) -> Result<Option<ChunkPos>> {
            ensure!(
                request.belongs_to(&self.owner)
                    && !self.pre_done
                    && holders.owns_running_generation_stage(&self.started),
                "chunk light pre-update is stale"
            );
            self.pre_done = true;
            Ok((!self.initially_lit).then_some(self.started.position()))
        }

        fn light_chunk_completed(
            &mut self,
            holders: &mut LoadingHolders,
            request: &DeferredLightId,
            _: LightQueueView<'_>,
        ) -> Result<()> {
            ensure!(
                request.belongs_to(&self.owner)
                    && !self.post_done
                    && holders.owns_running_generation_stage(&self.started),
                "chunk light post-update is stale"
            );
            self.post_done = true;
            holders
                .finish_generation_stage(&self.started, GenerationFutureResult::ImposterProtoChunk)
        }

        fn source_propagations(
            &mut self,
            _: &mut LoadingHolders,
            chunks: &[ChunkPos],
            checks: &[[i32; 3]],
        ) -> Result<LightCheckInputs<'_>> {
            ensure!(
                chunks == [self.started.position()] && checks.is_empty(),
                "unexpected sources"
            );
            self.sources += 1;
            Ok(LightCheckInputs {
                world: &self.world,
                bounds: LightBounds::new(0, 16).context("light bounds")?,
                sky_sources: &self.sky,
            })
        }

        fn completed(
            &mut self,
            _: &mut LoadingHolders,
            _: u64,
            _: LightQueueView<'_>,
        ) -> Result<()> {
            anyhow::bail!("unexpected external callback")
        }
    }

    for initially_lit in [false, true] {
        let position = ChunkPos { x: 0, z: 0 };
        let mut holders = LoadingHolders::new_with_status_tracking()?;
        let mut dispatchers = HolderTaskDispatchers::<()>::attach(&mut holders)?;
        let tracker = QueuedSectionLightTracker::fresh(true, false, []).context("light tracker")?;
        let mut light = HolderLightExecutor::attach(&holders, &mut dispatchers, tracker)?;
        light.cover_chunk_halo(&holders, &dispatchers, position)?;
        let identity = holders
            .schedule(LoadingLevelChange {
                position,
                previous: unloaded_level(),
                level: 33,
            })?
            .context("holder missing")?;
        holders.update_highest_allowed_status(identity)?;
        let mut light_stage = None;
        for stage in GenerationStage::ALL {
            let GenerationStep::Started(started) = holders
                .begin_generation_stage(position, stage)?
                .context("holder missing")?
            else {
                anyhow::bail!("stage did not start")
            };
            if stage == GenerationStage::Light {
                light_stage = Some(started);
                break;
            }
            holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
        }
        let started = light_stage.context("LIGHT stage did not start")?;
        let watch = started.watch();
        let owner = Arc::new(());
        let request = DeferredLightId::new(Arc::clone(&owner), 1);
        let mut world = World::new("minecraft:the_nether");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        blocks[0] = stone;
        world.chunks.insert(
            position,
            Arc::new(Chunk {
                position,
                status: Some("minecraft:full".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let mut hooks = ChunkHooks {
            owner,
            started,
            world,
            sky: BTreeMap::new(),
            initially_lit,
            pre_done: false,
            post_done: false,
            sources: 0,
        };
        for task in [
            LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                position,
                section_y: 0,
                nonempty: true,
            }),
            LightQueueTask::PreLightChunk {
                request: request.clone(),
            },
            LightQueueTask::PostLightChunk { request },
        ] {
            dispatchers.submit_light_fixed(&holders, position, 0, task)?;
        }
        let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
        for task in tasks {
            light.run_task_with_hooks(&mut holders, &mut dispatchers, task, &mut hooks)?;
        }
        dispatchers.finish_light_scheduling(schedule)?;
        assert_eq!(watch.state(), GenerationStepState::Pending);
        assert!(!hooks.pre_done && !hooks.post_done);
        assert_eq!(
            light.run_update_with_hooks(&mut holders, &dispatchers, &mut hooks)?,
            3
        );
        assert_eq!(watch.state(), GenerationStepState::Success);
        assert!(hooks.pre_done && hooks.post_done);
        assert_eq!(hooks.sources, usize::from(!initially_lit));
    }
    Ok(())
}

#[test]
fn holder_light_completes_stage_only_after_the_observed_update() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let (mut holders, mut dispatchers, mut light) = setup()?;
    light.cover_chunk_halo(&holders, &dispatchers, position)?;
    let identity = holders
        .schedule(LoadingLevelChange {
            position,
            previous: unloaded_level(),
            level: 33,
        })?
        .context("holder missing")?;
    holders.update_highest_allowed_status(identity)?;
    let mut started_light = None;
    for stage in GenerationStage::ALL {
        let GenerationStep::Started(started) = holders
            .begin_generation_stage(position, stage)?
            .context("holder missing")?
        else {
            anyhow::bail!("stage did not start")
        };
        if stage == GenerationStage::InitializeLight {
            started_light = Some(started);
            break;
        }
        holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
    }
    let started = started_light.context("light stage did not start")?;
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PostNotify { completion: 10 },
    )?;
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
            position,
            section_y: 0,
            nonempty: true,
        }),
    )?;
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PostInitialize {
            position,
            is_lighted: true,
            highest_source_y: Some(2),
            completion: 11,
        },
    )?;
    let callbacks = RefCell::new(Vec::new());
    let mut complete = |holders: &mut LoadingHolders, id, view: LightQueueView<'_>| {
        let sky = view
            .visible_layer(LightChannel::Sky, position, 1)
            .context("sky column missing")?
            .context("sky section missing")?;
        callbacks.borrow_mut().push((id, sky.homogeneous_value()));
        if id == 11 {
            holders.finish_generation_stage(&started, GenerationFutureResult::ProtoChunk)?;
        }
        Ok(())
    };
    let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    let mut tasks = tasks.into_iter();
    light.run_task(
        &mut holders,
        &mut dispatchers,
        tasks.next().unwrap(),
        &mut complete,
    )?;
    dispatchers.finish_light_scheduling(schedule)?;
    assert!(dispatchers.step_light(&holders)?.is_none());
    for task in tasks {
        light.run_task(&mut holders, &mut dispatchers, task, &mut complete)?;
    }
    assert_eq!(light.pending_tasks(), Some(3));
    assert!(callbacks.borrow().is_empty());
    assert!(!holders.generation_stage_succeeded(position, GenerationStage::InitializeLight));
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Sleeping)
    ));
    assert_eq!(
        light.run_update(&mut holders, &dispatchers, &mut complete)?,
        3
    );
    assert!(holders.generation_stage_succeeded(position, GenerationStage::InitializeLight));
    assert_eq!(*callbacks.borrow(), [(10, Some(0)), (11, Some(0))]);
    assert_eq!(
        light.run_update(&mut holders, &dispatchers, &mut complete)?,
        0
    );
    assert_eq!(
        light
            .view()
            .unwrap()
            .visible_layer(LightChannel::Sky, position, 1)
            .unwrap()
            .unwrap()
            .homogeneous_value(),
        Some(15)
    );
    Ok(())
}

#[test]
fn automatic_update_runs_before_the_final_worker_receipt() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let (mut holders, mut dispatchers, mut light) = setup()?;
    for id in 0..=THREADED_LIGHT_BATCH_SIZE {
        dispatchers.submit_light_fixed(
            &holders,
            position,
            0,
            LightQueueTask::PostNotify {
                completion: id as u64,
            },
        )?;
    }
    let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    assert_eq!(tasks.len(), THREADED_LIGHT_BATCH_SIZE + 1);
    let completed = Cell::new(0);
    let mut complete = |_: &mut LoadingHolders, id, _: LightQueueView<'_>| {
        assert_eq!(id as usize, completed.get());
        completed.set(completed.get() + 1);
        Ok(())
    };
    let mut tasks = tasks.into_iter();
    for _ in 0..THREADED_LIGHT_BATCH_SIZE - 1 {
        light.run_task(
            &mut holders,
            &mut dispatchers,
            tasks.next().unwrap(),
            &mut complete,
        )?;
    }
    assert_eq!(completed.get(), 0);
    light.run_task(
        &mut holders,
        &mut dispatchers,
        tasks.next().unwrap(),
        &mut complete,
    )?;
    assert_eq!(completed.get(), THREADED_LIGHT_BATCH_SIZE);
    assert!(dispatchers.step_light(&holders).is_err());
    dispatchers.finish_light_scheduling(schedule)?;
    assert!(dispatchers.step_light(&holders)?.is_none());
    light.run_task(
        &mut holders,
        &mut dispatchers,
        tasks.next().unwrap(),
        &mut complete,
    )?;
    assert_eq!(light.pending_tasks(), Some(1));
    assert!(matches!(
        dispatchers.step_light(&holders)?,
        Some(ChunkDispatchStep::Sleeping)
    ));
    assert_eq!(
        light.run_update(&mut holders, &dispatchers, &mut complete)?,
        1
    );
    assert_eq!(completed.get(), THREADED_LIGHT_BATCH_SIZE + 1);
    Ok(())
}

#[test]
fn wrong_and_duplicate_receipts_cannot_change_the_light_queue() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let (mut holders, mut dispatchers, mut light) = setup()?;
    let (other_holders, mut other_dispatchers, _other_light) = setup()?;
    let tracker = QueuedSectionLightTracker::fresh(true, true, []).unwrap();
    assert!(HolderLightExecutor::attach(&holders, &mut dispatchers, tracker).is_err());
    assert!(
        light
            .cover_chunk_halo(&other_holders, &other_dispatchers, position)
            .is_err()
    );
    for (holder, dispatcher) in [
        (&holders, &mut dispatchers),
        (&other_holders, &mut other_dispatchers),
    ] {
        dispatcher.submit_light_fixed(
            holder,
            position,
            0,
            LightQueueTask::PostNotify { completion: 7 },
        )?;
    }
    let (mut own, own_schedule) = dispatched(&holders, &mut dispatchers)?;
    let (other, _) = dispatched(&other_holders, &mut other_dispatchers)?;
    let own = own.pop().unwrap();
    let own_receipt = own.receipt;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| Ok(());
    assert!(dispatchers.complete_light(own_receipt).is_err());
    assert!(
        light
            .run_task(
                &mut holders,
                &mut dispatchers,
                DispatchedLightTask {
                    task: LightQueueTask::PostNotify { completion: 9 },
                    receipt: other[0].receipt
                },
                &mut complete,
            )
            .is_err()
    );
    assert_eq!(light.pending_tasks(), Some(0));
    light.run_task(&mut holders, &mut dispatchers, own, &mut complete)?;
    assert!(
        light
            .run_task(
                &mut holders,
                &mut dispatchers,
                DispatchedLightTask {
                    task: LightQueueTask::PostNotify { completion: 9 },
                    receipt: own_receipt
                },
                &mut complete,
            )
            .is_err()
    );
    assert_eq!(light.pending_tasks(), Some(1));
    dispatchers.finish_light_scheduling(own_schedule)?;
    assert_eq!(
        light.run_update(&mut holders, &dispatchers, &mut complete)?,
        1
    );
    Ok(())
}

#[test]
fn executor_cannot_attach_after_a_light_submission() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let mut holders = LoadingHolders::new_with_status_tracking()?;
    let mut dispatchers = HolderTaskDispatchers::<()>::attach(&mut holders)?;
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PostNotify { completion: 1 },
    )?;
    let tracker = QueuedSectionLightTracker::fresh(true, true, []).unwrap();
    assert!(HolderLightExecutor::attach(&holders, &mut dispatchers, tracker).is_err());
    Ok(())
}

#[test]
fn callback_failure_poisoning_does_not_complete_the_last_worker() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let (mut holders, mut dispatchers, mut light) = setup()?;
    for _ in 0..THREADED_LIGHT_BATCH_SIZE - 1 {
        dispatchers.submit_light_fixed(&holders, position, 0, LightQueueTask::PreUpdate(vec![]))?;
    }
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PostNotify { completion: 1 },
    )?;
    let (tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    let mut tasks = tasks.into_iter();
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        anyhow::bail!("callback failed")
    };
    for _ in 0..THREADED_LIGHT_BATCH_SIZE - 1 {
        light.run_task(
            &mut holders,
            &mut dispatchers,
            tasks.next().unwrap(),
            &mut complete,
        )?;
    }
    let last = tasks.next().unwrap();
    let error = light
        .run_task(&mut holders, &mut dispatchers, last, &mut complete)
        .err()
        .context("failure should propagate")?;
    assert_eq!(error.to_string(), "callback failed");
    assert!(light.view().is_none());
    assert!(light.pending_tasks().is_none());
    assert!(
        light
            .run_update(&mut holders, &dispatchers, &mut complete)
            .is_err()
    );
    dispatchers.finish_light_scheduling(schedule)?;
    assert!(dispatchers.step_light(&holders).is_err());
    Ok(())
}

#[test]
fn panicking_callback_invalidates_the_holder_coordinator() -> Result<()> {
    let position = ChunkPos { x: 0, z: 0 };
    let (mut holders, mut dispatchers, mut light) = setup()?;
    dispatchers.submit_light_fixed(
        &holders,
        position,
        0,
        LightQueueTask::PostNotify { completion: 1 },
    )?;
    let (mut tasks, schedule) = dispatched(&holders, &mut dispatchers)?;
    let mut complete = |_: &mut LoadingHolders, _: u64, _: LightQueueView<'_>| -> Result<()> {
        panic!("callback panic")
    };
    light.run_task(
        &mut holders,
        &mut dispatchers,
        tasks.pop().unwrap(),
        &mut complete,
    )?;
    dispatchers.finish_light_scheduling(schedule)?;
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = light.run_update(&mut holders, &dispatchers, &mut complete);
    }));
    assert!(failure.is_err());
    assert!(light.view().is_none());
    assert!(dispatchers.step_light(&holders).is_err());
    Ok(())
}
