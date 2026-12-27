use crate::{
    generation_light::{
        DisabledLightChannels, LightCheckInputs, LightQueueHooks, LightQueueTask, LightQueueView,
        ThreadedSectionLightQueue, WorldLightPatch,
    },
    loaded::{BLOCK_COUNT, BlockStateId, Chunk, Section},
};

struct ThreadedLiveHooks<'a> {
    world: &'a World,
    bounds: LightBounds,
    sources: &'a BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    checks: &'a mut Vec<Vec<[i32; 3]>>,
    complete: &'a mut dyn for<'b> FnMut(u64, LightQueueView<'b>) -> Option<()>,
}

struct ThreadedSourceHooks<'a> {
    world: &'a World,
    bounds: LightBounds,
    sources: &'a BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    observed: &'a mut Vec<(Vec<ChunkPos>, Vec<[i32; 3]>)>,
    complete: &'a mut dyn for<'b> FnMut(u64, LightQueueView<'b>) -> Option<()>,
}

struct DeferredChunkHooks<'a> {
    owner: Arc<()>,
    world: &'a World,
    bounds: LightBounds,
    sources: &'a BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    captured_lit: bool,
    correct: bool,
    pre_done: bool,
    post_done: bool,
}

impl LightQueueHooks for DeferredChunkHooks<'_> {
    fn light_chunk(
        &mut self,
        request: &crate::generation_light::DeferredLightId,
    ) -> Option<Option<ChunkPos>> {
        if !request.belongs_to(&self.owner) || self.pre_done {
            return None;
        }
        self.pre_done = true;
        Some((!self.captured_lit).then_some(center()))
    }

    fn light_chunk_completed(
        &mut self,
        request: &crate::generation_light::DeferredLightId,
        _: LightQueueView<'_>,
    ) -> Option<()> {
        if !request.belongs_to(&self.owner) || self.post_done {
            return None;
        }
        self.correct = true;
        self.post_done = true;
        Some(())
    }

    fn source_propagations(
        &mut self,
        chunks: &[ChunkPos],
        checks: &[[i32; 3]],
    ) -> Option<LightCheckInputs<'_>> {
        if chunks != [center()] || !checks.is_empty() {
            return None;
        }
        Some(LightCheckInputs {
            world: self.world,
            bounds: self.bounds,
            sky_sources: self.sources,
        })
    }

    fn completed(&mut self, _: u64, _: LightQueueView<'_>) -> Option<()> {
        None
    }
}

impl LightQueueHooks for ThreadedSourceHooks<'_> {
    fn source_propagations(
        &mut self,
        chunks: &[ChunkPos],
        positions: &[[i32; 3]],
    ) -> Option<LightCheckInputs<'_>> {
        self.observed.push((chunks.to_vec(), positions.to_vec()));
        Some(LightCheckInputs {
            world: self.world,
            bounds: self.bounds,
            sky_sources: self.sources,
        })
    }

    fn completed(&mut self, completion: u64, view: LightQueueView<'_>) -> Option<()> {
        (self.complete)(completion, view)
    }
}

impl LightQueueHooks for ThreadedLiveHooks<'_> {
    fn block_checks(&mut self, positions: &[[i32; 3]]) -> Option<LightCheckInputs<'_>> {
        self.checks.push(positions.to_vec());
        Some(LightCheckInputs {
            world: self.world,
            bounds: self.bounds,
            sky_sources: self.sources,
        })
    }

    fn completed(&mut self, completion: u64, view: LightQueueView<'_>) -> Option<()> {
        (self.complete)(completion, view)
    }
}

fn edit_threaded_world(
    world: &mut World,
    sources: &mut BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    bounds: LightBounds,
    position: [i32; 3],
    id: BlockStateId,
) {
    world
        .set_block_id(position[0], position[1], position[2], id)
        .unwrap();
    if !sources.is_empty() {
        let chunk = ChunkPos {
            x: position[0].div_euclid(16),
            z: position[2].div_euclid(16),
        };
        let index = (position[0].rem_euclid(16) + 16 * position[2].rem_euclid(16)) as usize;
        let height = sources[&chunk][index];
        let mut column = crate::sky_light::SkyColumn::from_lowest_source(
            bounds,
            position[0],
            position[2],
            height,
        )
        .unwrap();
        column.update(world, position[1]).unwrap();
        Arc::make_mut(sources.get_mut(&chunk).unwrap())[index] = column.lowest_source_y();
    }
}

struct ThreadedOracle {
    _temp: tempfile::TempDir,
    java: std::path::PathBuf,
    classpath: std::ffi::OsString,
}

impl ThreadedOracle {
    fn compile() -> Self {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let mut compiler = Command::new(java.join("javac.exe"));
        compiler.arg("-cp").arg(&classpath);
        for (name, source) in [
            (
                "QueuedSectionLightOracle.java",
                include_str!("../../tests/java/QueuedSectionLightOracle.java"),
            ),
            (
                "SavedLiveLightOracle.java",
                include_str!("../../tests/java/SavedLiveLightOracle.java"),
            ),
            (
                "ThreadedLiveLightOracle.java",
                include_str!("../../tests/java/ThreadedLiveLightOracle.java"),
            ),
            (
                "ThreadedPropagationOracle.java",
                include_str!("../../tests/java/ThreadedPropagationOracle.java"),
            ),
            (
                "DeferredChunkLightOracle.java",
                include_str!("../../tests/java/DeferredChunkLightOracle.java"),
            ),
        ] {
            let path = temp.path().join(name);
            std::fs::write(&path, source).unwrap();
            compiler.arg(path);
        }
        let compiled = compiler.output().unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        Self {
            _temp: temp,
            java,
            classpath,
        }
    }

    fn run(&self, class: &str, sky: bool, saved: bool) -> String {
        self.run_with(class, |command| {
            if !sky {
                command.arg("no-sky");
            }
            if !saved {
                command.arg("no-saved");
            }
        })
    }

    fn run_with(&self, class: &str, configure: impl FnOnce(&mut std::process::Command)) -> String {
        let mut command = std::process::Command::new(self.java.join("java.exe"));
        command.arg("-cp").arg(&self.classpath).arg(class);
        configure(&mut command);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}

struct ThreadedWorld {
    world: World,
    bounds: LightBounds,
    sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    air: BlockStateId,
    stone: BlockStateId,
    torch: BlockStateId,
}

fn threaded_world(has_sky: bool, light_correct: bool) -> ThreadedWorld {
    let mut world = World::new(if has_sky {
        "minecraft:overworld"
    } else {
        "minecraft:the_nether"
    });
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    let air = world.intern_state(state("air"));
    let stone = world.intern_state(state("stone"));
    let torch = world.intern_state(state("torch"));
    for x in -3..=3 {
        for z in -3..=3 {
            let position = ChunkPos { x, z };
            let mut sections = BTreeMap::new();
            for y in 0..2 {
                let mut blocks = Box::new([air; BLOCK_COUNT]);
                if y == 0 {
                    blocks[256] = stone;
                }
                sections.insert(
                    y,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                );
            }
            world.chunks.insert(
                position,
                Arc::new(Chunk {
                    position,
                    status: Some("minecraft:full".into()),
                    block_light_correct: light_correct,
                    sections,
                }),
            );
        }
    }
    let bounds = LightBounds::new(0, 32).unwrap();
    let mut sources = BTreeMap::new();
    if has_sky {
        let mut scanner = crate::sky_light::SkySourceScanner::new(&world, bounds);
        for x in -3..=3 {
            for z in -3..=3 {
                let mut heights = [0; 256];
                for dz in 0..16 {
                    for dx in 0..16 {
                        heights[(dx + 16 * dz) as usize] = scanner
                            .load(x * 16 + dx, z * 16 + dz)
                            .unwrap()
                            .lowest_source_y();
                    }
                }
                sources.insert(ChunkPos { x, z }, Arc::new(heights));
            }
        }
    }
    ThreadedWorld {
        world,
        bounds,
        sources,
        air,
        stone,
        torch,
    }
}

fn assert_world_patch_matches_visible(
    world: &World,
    snapshot: &VisibleLightSnapshot,
    bounds: LightBounds,
) {
    let mut projected = world.clone();
    WorldLightPatch::prepare(
        &projected,
        None,
        snapshot,
        bounds,
        DisabledLightChannels::Zero,
    )
    .unwrap()
    .apply(&mut projected)
    .unwrap();
    for x in [-1, 0, 8, 15, 16] {
        for z in [0, 8, 15] {
            for y in [-1, 0, 15, 16, 31, 32] {
                assert_eq!(
                    projected.light(x, y, z, false),
                    snapshot.block_light([x, y, z])
                );
                assert_eq!(
                    projected.light(x, y, z, true),
                    snapshot.sky_light([x, y, z])
                );
            }
        }
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn deferred_chunk_lighting_matches_installed_java() {
    use crate::generation_light::DeferredLightId;

    let oracle = ThreadedOracle::compile();
    for has_sky in [false, true] {
        for initially_lit in [false, true] {
            for post_first in [false, true] {
                let output = oracle.run_with("DeferredChunkLightOracle", |command| {
                    if !has_sky {
                        command.arg("no-sky");
                    }
                    if !initially_lit {
                        command.arg("unlit");
                    }
                    if post_first {
                        command.arg("post-first");
                    }
                });
                let states: Vec<_> = output
                    .lines()
                    .filter(|line| line.starts_with("S|"))
                    .collect();
                let mut lines = output
                    .lines()
                    .filter(|line| line.starts_with("H ") || line.starts_with("L "))
                    .peekable();
                let ThreadedWorld {
                    mut world,
                    bounds,
                    mut sources,
                    torch,
                    ..
                } = threaded_world(has_sky, initially_lit);
                edit_threaded_world(&mut world, &mut sources, bounds, [8, 20, 8], torch);
                let covered = (-3..=3).flat_map(|x| (-3..=3).map(move |z| ChunkPos { x, z }));
                let tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
                let mut queue = ThreadedSectionLightQueue::new(tracker);
                let mut noop = |_, _: LightQueueView<'_>| Some(());
                for x in -2..=2 {
                    for z in -2..=2 {
                        queue
                            .submit(
                                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                                    position: ChunkPos { x, z },
                                    section_y: 0,
                                    nonempty: true,
                                }),
                                &mut noop,
                            )
                            .unwrap();
                    }
                }
                queue
                    .submit(LightQueueTask::PreEvent(status(1, true)), &mut noop)
                    .unwrap();
                queue
                    .submit(
                        LightQueueTask::PostInitialize {
                            position: center(),
                            is_lighted: initially_lit,
                            highest_source_y: Some(2),
                            completion: 0,
                        },
                        &mut noop,
                    )
                    .unwrap();
                queue.run_update(&mut noop).unwrap();
                queue.run_update(&mut noop).unwrap();
                compare_capture(&mut lines, "initial", queue.view().unwrap().tracker());

                let owner = Arc::new(());
                let request = DeferredLightId::new(Arc::clone(&owner), 7);
                let mut hooks = DeferredChunkHooks {
                    owner,
                    world: &world,
                    bounds,
                    sources: &sources,
                    captured_lit: initially_lit,
                    correct: false,
                    pre_done: false,
                    post_done: false,
                };
                if !post_first {
                    queue
                        .submit_with_hooks(
                            LightQueueTask::PreLightChunk {
                                request: request.clone(),
                            },
                            &mut hooks,
                        )
                        .unwrap();
                }
                queue
                    .submit_with_hooks(
                        LightQueueTask::PostLightChunk {
                            request: request.clone(),
                        },
                        &mut hooks,
                    )
                    .unwrap();
                assert_eq!(
                    states.first().copied(),
                    Some(
                        format!(
                            "S|start|{}|{}|{}",
                            hooks.captured_lit, hooks.correct, hooks.post_done
                        )
                        .as_str()
                    )
                );
                queue.run_update_with_hooks(&mut hooks).unwrap();
                assert_eq!(
                    states.get(1).copied(),
                    Some(format!("S|post|{}|{}", hooks.correct, hooks.post_done).as_str())
                );
                compare_capture(&mut lines, "post", queue.view().unwrap().tracker());
                assert_world_patch_matches_visible(
                    &world,
                    queue.view().unwrap().snapshot(),
                    bounds,
                );
                if post_first {
                    assert!(!hooks.pre_done);
                    queue
                        .submit_with_hooks(LightQueueTask::PreLightChunk { request }, &mut hooks)
                        .unwrap();
                    queue.run_update_with_hooks(&mut hooks).unwrap();
                    assert_eq!(
                        states.get(2).copied(),
                        Some(format!("S|pre|{}|{}", hooks.correct, hooks.post_done).as_str())
                    );
                    compare_capture(&mut lines, "late-pre", queue.view().unwrap().tracker());
                    assert_world_patch_matches_visible(
                        &world,
                        queue.view().unwrap().snapshot(),
                        bounds,
                    );
                }
                assert!(hooks.pre_done && hooks.post_done && hooks.correct);
                assert_eq!(states.len(), if post_first { 3 } else { 2 });
                assert!(lines.next().is_none());
            }
        }
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn threaded_mixed_source_propagation_matches_installed_java() {
    let oracle = ThreadedOracle::compile();
    for (has_sky, has_saved) in [(true, true), (false, true), (true, false), (false, false)] {
        let output = oracle.run("ThreadedPropagationOracle", has_sky, has_saved);
        let mut lines = output
            .lines()
            .filter(|line| line.starts_with("H ") || line.starts_with("L "))
            .peekable();
        let ThreadedWorld {
            mut world,
            bounds,
            mut sources,
            air,
            stone,
            torch,
        } = threaded_world(has_sky, false);
        let a = [8, 20, 8];
        let b = [16, 20, 8];
        let c = [15, 20, 8];
        let d = [4, 5, 8];
        for (position, id) in [(a, torch), (b, torch), (c, stone), (d, torch)] {
            edit_threaded_world(&mut world, &mut sources, bounds, position, id);
        }
        let covered = (-3..=3).flat_map(|x| (-3..=3).map(move |z| ChunkPos { x, z }));
        let tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
        let mut executor = ThreadedSectionLightQueue::new(tracker);
        let mut noop = |_, _: LightQueueView<'_>| Some(());
        if has_saved {
            for event in [
                QueuedLightEvent::Retain {
                    position: center(),
                    retain: true,
                },
                queue(LightChannel::Block, 0, 0),
            ] {
                executor
                    .submit(LightQueueTask::PreEvent(event), &mut noop)
                    .unwrap();
            }
            if has_sky {
                executor
                    .submit(
                        LightQueueTask::PreEvent(queue(LightChannel::Sky, 0, 2)),
                        &mut noop,
                    )
                    .unwrap();
            }
        }
        for x in -2..=2 {
            for z in -2..=2 {
                executor
                    .submit(
                        LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                            position: ChunkPos { x, z },
                            section_y: 0,
                            nonempty: true,
                        }),
                        &mut noop,
                    )
                    .unwrap();
            }
        }
        executor.run_update(&mut noop).unwrap();
        compare_capture(&mut lines, "initial", executor.view().unwrap().tracker());
        let east = ChunkPos { x: 1, z: 0 };
        let mut observed = Vec::new();
        let mut completed = Vec::new();
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(
                    &mut lines,
                    match id {
                        1 => "first-before",
                        2 => "first-after",
                        _ => unreachable!(),
                    },
                    view.tracker(),
                );
                Some(())
            };
            let mut hooks = ThreadedSourceHooks {
                world: &world,
                bounds,
                sources: &sources,
                observed: &mut observed,
                complete: &mut complete,
            };
            executor
                .submit_with_hooks(LightQueueTask::PostNotify { completion: 1 }, &mut hooks)
                .unwrap();
            executor
                .submit_with_hooks(
                    LightQueueTask::PrePropagateSources { position: center() },
                    &mut hooks,
                )
                .unwrap();
            if has_saved && has_sky {
                executor
                    .submit_with_hooks(
                        LightQueueTask::PreEvent(queue(LightChannel::Sky, 2, 1)),
                        &mut hooks,
                    )
                    .unwrap();
            }
            for task in [
                LightQueueTask::PreEvent(status(1, true)),
                LightQueueTask::PrePropagateSources { position: center() },
                LightQueueTask::PreCheckBlock { position: a },
                LightQueueTask::PrePropagateSources { position: east },
                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                    position: east,
                    section_y: 1,
                    nonempty: true,
                }),
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreCheckBlock { position: c },
                LightQueueTask::PreCheckBlock { position: a },
                LightQueueTask::PostNotify { completion: 2 },
            ] {
                executor.submit_with_hooks(task, &mut hooks).unwrap();
            }
            assert!(hooks.observed.is_empty());
            executor.run_update_with_hooks(&mut hooks).unwrap();
        }
        for (position, id) in [(a, stone), (b, air)] {
            edit_threaded_world(&mut world, &mut sources, bounds, position, id);
        }
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(&mut lines, "second", view.tracker());
                Some(())
            };
            let mut hooks = ThreadedSourceHooks {
                world: &world,
                bounds,
                sources: &sources,
                observed: &mut observed,
                complete: &mut complete,
            };
            for task in [
                LightQueueTask::PreCheckBlock { position: a },
                LightQueueTask::PrePropagateSources { position: east },
                LightQueueTask::PostNotify { completion: 3 },
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                    position: east,
                    section_y: 1,
                    nonempty: false,
                }),
                LightQueueTask::PrePropagateSources { position: center() },
                LightQueueTask::PreCheckBlock { position: a },
            ] {
                executor.submit_with_hooks(task, &mut hooks).unwrap();
            }
            executor.run_update_with_hooks(&mut hooks).unwrap();
        }
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(&mut lines, "automatic", view.tracker());
                Some(())
            };
            let mut hooks = ThreadedSourceHooks {
                world: &world,
                bounds,
                sources: &sources,
                observed: &mut observed,
                complete: &mut complete,
            };
            for _ in 0..2 {
                executor
                    .submit_with_hooks(
                        LightQueueTask::PrePropagateSources { position: center() },
                        &mut hooks,
                    )
                    .unwrap();
            }
            for _ in 0..997 {
                executor
                    .submit_with_hooks(LightQueueTask::PreUpdate(Vec::new()), &mut hooks)
                    .unwrap();
            }
            assert_eq!(executor.pending_tasks(), 999);
            executor
                .submit_with_hooks(LightQueueTask::PostNotify { completion: 4 }, &mut hooks)
                .unwrap();
            assert_eq!(executor.pending_tasks(), 0);
        }
        assert_eq!(
            observed,
            [
                (vec![center(), center(), east], vec![a, b, c, a]),
                (vec![east, center()], vec![a, b, a]),
                (vec![center(), center()], vec![]),
            ]
        );
        assert_eq!(completed, [1, 2, 3, 4]);
        assert!(lines.next().is_none());
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn threaded_block_checks_match_installed_java() {
    let oracle = ThreadedOracle::compile();
    for (has_sky, has_saved) in [(true, true), (false, true), (true, false), (false, false)] {
        let output = oracle.run("ThreadedLiveLightOracle", has_sky, has_saved);
        let mut lines = output
            .lines()
            .filter(|line| line.starts_with("H ") || line.starts_with("L "))
            .peekable();

        let ThreadedWorld {
            mut world,
            bounds,
            mut sources,
            air,
            stone,
            torch,
        } = threaded_world(has_sky, true);
        let covered = (-3..=3).flat_map(|x| (-3..=3).map(move |z| ChunkPos { x, z }));
        let tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
        let mut executor = ThreadedSectionLightQueue::new(tracker);
        let mut noop = |_, _: LightQueueView<'_>| Some(());
        if has_saved {
            for event in [
                QueuedLightEvent::Retain {
                    position: center(),
                    retain: true,
                },
                QueuedLightEvent::Retain {
                    position: ChunkPos { x: -1, z: 0 },
                    retain: true,
                },
                queue(LightChannel::Block, 0, 0),
            ] {
                executor
                    .submit(LightQueueTask::PreEvent(event), &mut noop)
                    .unwrap();
            }
            if has_sky {
                for event in [
                    queue(LightChannel::Sky, 0, 2),
                    queue(LightChannel::Sky, 2, 1),
                ] {
                    executor
                        .submit(LightQueueTask::PreEvent(event), &mut noop)
                        .unwrap();
                }
            }
        }
        for x in -2..=2 {
            for z in -2..=2 {
                executor
                    .submit(
                        LightQueueTask::PreEvent(QueuedLightEvent::SectionStatus {
                            position: ChunkPos { x, z },
                            section_y: 0,
                            nonempty: true,
                        }),
                        &mut noop,
                    )
                    .unwrap();
            }
        }
        executor
            .submit(
                LightQueueTask::PostInitialize {
                    position: center(),
                    is_lighted: true,
                    highest_source_y: Some(2),
                    completion: 0,
                },
                &mut noop,
            )
            .unwrap();
        executor.run_update(&mut noop).unwrap();
        executor.run_update(&mut noop).unwrap();
        compare_capture(&mut lines, "initial", executor.view().unwrap().tracker());

        let a = [8, 20, 8];
        let b = [9, 20, 8];
        let c = [15, 20, 8];
        let mut observed_checks = Vec::new();
        let mut completed = Vec::new();
        for (position, id) in [(a, torch), (b, torch), (c, stone)] {
            edit_threaded_world(&mut world, &mut sources, bounds, position, id);
        }
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                let name = match id {
                    1 => "first-before",
                    2 => "first-after",
                    _ => unreachable!(),
                };
                compare_capture(&mut lines, name, view.tracker());
                Some(())
            };
            let mut hooks = ThreadedLiveHooks {
                world: &world,
                bounds,
                sources: &sources,
                checks: &mut observed_checks,
                complete: &mut complete,
            };
            executor
                .submit_with_hooks(LightQueueTask::PostNotify { completion: 1 }, &mut hooks)
                .unwrap();
            executor
                .submit_with_hooks(LightQueueTask::PreCheckBlock { position: a }, &mut hooks)
                .unwrap();
            if has_saved {
                executor
                    .submit_with_hooks(
                        LightQueueTask::PreEvent(queue(LightChannel::Block, 0, 0)),
                        &mut hooks,
                    )
                    .unwrap();
            }
            for task in [
                LightQueueTask::PreEvent(status(1, true)),
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreCheckBlock { position: c },
                LightQueueTask::PreCheckBlock { position: a },
                LightQueueTask::PostNotify { completion: 2 },
            ] {
                executor.submit_with_hooks(task, &mut hooks).unwrap();
            }
            assert!(hooks.checks.is_empty());
            executor.run_update_with_hooks(&mut hooks).unwrap();
        }
        for (position, id) in [(a, air), (b, stone), (c, air)] {
            edit_threaded_world(&mut world, &mut sources, bounds, position, id);
        }
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(&mut lines, "second", view.tracker());
                Some(())
            };
            let mut hooks = ThreadedLiveHooks {
                world: &world,
                bounds,
                sources: &sources,
                checks: &mut observed_checks,
                complete: &mut complete,
            };
            for task in [
                LightQueueTask::PreCheckBlock { position: c },
                LightQueueTask::PostNotify { completion: 3 },
                LightQueueTask::PreCheckBlock { position: a },
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreCheckBlock { position: a },
            ] {
                executor.submit_with_hooks(task, &mut hooks).unwrap();
            }
            executor.run_update_with_hooks(&mut hooks).unwrap();
        }
        for id in [air, torch, air] {
            edit_threaded_world(&mut world, &mut sources, bounds, b, id);
        }
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(&mut lines, "third", view.tracker());
                Some(())
            };
            let mut hooks = ThreadedLiveHooks {
                world: &world,
                bounds,
                sources: &sources,
                checks: &mut observed_checks,
                complete: &mut complete,
            };
            for task in [
                LightQueueTask::PreEvent(status(1, false)),
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreEvent(status(1, true)),
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PreEvent(status(1, false)),
                LightQueueTask::PreCheckBlock { position: b },
                LightQueueTask::PostNotify { completion: 4 },
            ] {
                executor.submit_with_hooks(task, &mut hooks).unwrap();
            }
            executor.run_update_with_hooks(&mut hooks).unwrap();
        }
        edit_threaded_world(&mut world, &mut sources, bounds, a, torch);
        {
            let mut complete = |id, view: LightQueueView<'_>| {
                completed.push(id);
                compare_capture(&mut lines, "automatic", view.tracker());
                Some(())
            };
            let mut hooks = ThreadedLiveHooks {
                world: &world,
                bounds,
                sources: &sources,
                checks: &mut observed_checks,
                complete: &mut complete,
            };
            executor
                .submit_with_hooks(LightQueueTask::PreCheckBlock { position: a }, &mut hooks)
                .unwrap();
            executor
                .submit_with_hooks(LightQueueTask::PreEvent(status(1, true)), &mut hooks)
                .unwrap();
            for _ in 0..997 {
                executor
                    .submit_with_hooks(LightQueueTask::PreUpdate(Vec::new()), &mut hooks)
                    .unwrap();
            }
            assert_eq!(executor.pending_tasks(), 999);
            executor
                .submit_with_hooks(LightQueueTask::PostNotify { completion: 5 }, &mut hooks)
                .unwrap();
            assert_eq!(executor.pending_tasks(), 0);
        }
        assert_eq!(
            observed_checks,
            [vec![a, b, c, a], vec![c, a, b, a], vec![b, b, b], vec![a]]
        );
        assert_eq!(completed, [1, 2, 3, 4, 5]);
        assert!(lines.next().is_none());
    }
}
