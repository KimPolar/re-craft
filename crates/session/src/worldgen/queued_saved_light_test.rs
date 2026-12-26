use super::{
    CarvedTerrainWorld, MaterializedTerrain, ObservedLightEdit, QueuedGenerationLightEngine,
    SavedLightLoadOrder,
};
use native_world::{
    block_light::LightBounds,
    generation_light::{LightChannel, QueuedLightEvent, QueuedSectionLightTracker},
    loaded::{BLOCK_COUNT, BlockState, Chunk, ChunkPos, LIGHT_BYTES, Section, World},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    path::PathBuf,
    process::Command,
    sync::Arc,
};

fn fixture(has_sky: bool) -> CarvedTerrainWorld {
    let position = ChunkPos { x: 0, z: 0 };
    let mut world = World::new("minecraft:overworld");
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    let air = world.intern_state(state("air"));
    let torch = world.intern_state(state("torch"));
    let mut sections = BTreeMap::new();
    for y in 0..5 {
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        if y == 2 {
            blocks[0] = torch;
        }
        let block_light = match y {
            2 => Some(Box::new(std::array::from_fn(|i| {
                (i as u8).wrapping_mul(37).wrapping_add(11)
            }))),
            4 => Some(Box::new(std::array::from_fn(|i| {
                (i as u8).wrapping_mul(19).wrapping_add(7)
            }))),
            _ => None,
        };
        sections.insert(
            y,
            Arc::new(Section {
                blocks: Some(blocks),
                biomes: None,
                block_light,
                sky_light: (has_sky && y == 2).then(|| Box::new([0xff; LIGHT_BYTES])),
            }),
        );
    }
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: true,
            sections,
        }),
    );
    CarvedTerrainWorld::new(MaterializedTerrain {
        world,
        position,
        seed: 42,
        min_y: 0,
        height: 80,
        postprocessing: Arc::from([]),
        noise_postprocessing: None,
        surface_postprocessing: None,
        carver_postprocessing: None,
    })
}

fn is_air(state: &BlockState) -> Option<bool> {
    match state.name.as_str() {
        "minecraft:air" => Some(true),
        "minecraft:torch" | "minecraft:stone" => Some(false),
        _ => None,
    }
}

fn saved_batch_fixture(has_sky: bool) -> (Arc<World>, Arc<World>, [ChunkPos; 2]) {
    let terrain = fixture(has_sky);
    let positions = [ChunkPos { x: 0, z: 0 }, ChunkPos { x: 1, z: 0 }];
    let mut full = terrain.world.as_ref().clone();
    let mut neighbor = full.chunks[&positions[0]].as_ref().clone();
    neighbor.position = positions[1];
    let center = Arc::make_mut(full.chunks.get_mut(&positions[0]).unwrap());
    let center_blocks = center.sections[&2].blocks.as_ref().unwrap();
    let torch = center_blocks[0];
    let air = center_blocks[1];
    Arc::make_mut(center.sections.get_mut(&2).unwrap())
        .blocks
        .as_mut()
        .unwrap()[0] = air;
    Arc::make_mut(center.sections.get_mut(&3).unwrap())
        .blocks
        .as_mut()
        .unwrap()[0] = torch;
    let section = Arc::make_mut(neighbor.sections.get_mut(&2).unwrap());
    section.block_light = Some(Box::new(std::array::from_fn(|i| {
        (i as u8).wrapping_mul(19).wrapping_add(7)
    })));
    if has_sky {
        section.sky_light = Some(Box::new(std::array::from_fn(|i| {
            (i as u8).wrapping_mul(37).wrapping_add(11)
        })));
    }
    full.chunks.insert(positions[1], Arc::new(neighbor));
    let mut empty = full.clone();
    empty.chunks.clear();
    (Arc::new(empty), Arc::new(full), positions)
}

fn saved_batch_engine(world: Arc<World>, has_sky: bool) -> QueuedGenerationLightEngine {
    saved_batch_engine_with_height(world, has_sky, 80)
}

fn saved_batch_engine_with_height(
    world: Arc<World>,
    has_sky: bool,
    max_y: i32,
) -> QueuedGenerationLightEngine {
    let tracker = QueuedSectionLightTracker::fresh(
        true,
        has_sky,
        (-2..=2).flat_map(|x| (-2..=2).map(move |z| ChunkPos { x, z })),
    )
    .unwrap();
    QueuedGenerationLightEngine::new_from_world(
        world,
        42,
        crate::loaded::BuildBounds { min_y: 0, max_y },
        tracker,
        [],
        BTreeMap::new(),
        has_sky,
        is_air,
    )
    .unwrap()
}

#[test]
fn saved_light_batch_replays_arrivals_and_rolls_back_invalid_work() {
    use crate::{
        loaded::{LoadedSession, SavedEntityData, SavedPoiData},
        observed_terrain::{SessionLightReplay, SessionLightStep},
    };

    for has_sky in [false, true] {
        let (empty, mut full, positions) = saved_batch_fixture(has_sky);
        for position in positions {
            let world = Arc::make_mut(&mut full);
            world.remember_saved_chunk_source(position, [position.x as u8; 32]);
            assert!(world.remember_saved_section_order(position, Arc::from([4, 2, 0, 3, 1])));
        }
        let mut engine = saved_batch_engine(Arc::clone(&empty), has_sky);
        let before = engine.clone();
        assert!(engine.load_saved_world_batch(&full, &[], is_air).is_err());
        assert!(
            engine
                .load_saved_world_batch(&full, &[positions[0], positions[0]], is_air)
                .is_err()
        );
        assert!(
            engine
                .load_saved_world_batch(&full, &positions, |_| None)
                .is_err()
        );
        let mut wrong_registry = World::new("minecraft:overworld");
        for name in ["torch", "air"] {
            wrong_registry.intern_state(BlockState {
                name: format!("minecraft:{name}"),
                properties: BTreeMap::new(),
            });
        }
        wrong_registry.chunks = full.chunks.clone();
        assert!(
            engine
                .load_saved_world_batch(&Arc::new(wrong_registry), &positions, is_air)
                .is_err()
        );
        let too_many: Vec<_> = (0..501).map(|x| ChunkPos { x, z: 8 }).collect();
        assert!(
            engine
                .load_saved_world_batch(&full, &too_many, is_air)
                .is_err()
        );
        assert!(engine.tracker() == before.tracker());
        assert_eq!(engine.registered_positions().count(), 0);
        engine.verify_world(&empty).unwrap();

        let mut first = full.as_ref().clone();
        first.chunks.remove(&positions[1]);
        let first = Arc::new(first);
        let mut single = saved_batch_engine(Arc::clone(&empty), has_sky);
        single
            .load_saved_world_batch(&first, &positions[..1], is_air)
            .unwrap();
        let mut serial = saved_batch_engine(Arc::clone(&empty), has_sky);
        serial
            .load_saved_world_chunk(&first, positions[0], SavedLightLoadOrder::SameDrain, is_air)
            .unwrap();
        assert!(single.tracker() == serial.tracker());
        let mut stale = full.as_ref().clone();
        let replaced = Arc::new(stale.chunks[&positions[0]].as_ref().clone());
        stale.chunks.insert(positions[0], replaced);
        let before_stale = single.clone();
        assert!(
            single
                .load_saved_world_batch(&Arc::new(stale), &positions[1..], is_air)
                .is_err()
        );
        assert!(single.tracker() == before_stale.tracker());
        single.verify_world(&first).unwrap();

        let south = ChunkPos { x: 0, z: 1 };
        let mut three = full.as_ref().clone();
        let mut added = three.chunks[&positions[1]].as_ref().clone();
        added.position = south;
        three.chunks.insert(south, Arc::new(added));
        let three = Arc::new(three);
        assert!(
            single
                .load_saved_world_batch(&three, &positions[1..], is_air)
                .is_err()
        );
        assert!(single.tracker() == before_stale.tracker());
        single
            .load_saved_world_batch(&three, &[positions[1], south], is_air)
            .unwrap();
        single.verify_complete_saved_world(&three).unwrap();

        let player = crate::PlayerState {
            position: glam::Vec3::new(8.5, 10.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: crate::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            empty.as_ref().clone(),
            glam::IVec3::ZERO,
            crate::loaded::BuildBounds {
                min_y: 0,
                max_y: 80,
            },
            player,
        )
        .unwrap();
        let (mut observation, shadow) = session.begin_terrain_observation().unwrap();
        let replay_engine = saved_batch_engine(Arc::clone(&shadow), has_sky);
        let mut replay = SessionLightReplay::new(&observation, shadow, replay_engine).unwrap();
        for position in positions {
            session
                .import_initial_spawn_chunk(
                    position,
                    full.as_ref().clone(),
                    SavedEntityData::Empty,
                    SavedPoiData::Missing,
                    None,
                )
                .unwrap();
        }
        let batch = session.take_terrain_events(&mut observation).unwrap();
        assert_eq!(batch.events().len(), 2);
        for (event, position) in batch.events().iter().zip(positions) {
            let crate::observed_terrain::TerrainChange::Loaded {
                saved_source: Some((fingerprint, Some(order))),
                ..
            } = &event.change
            else {
                panic!("saved section order was not recorded");
            };
            assert_eq!(*fingerprint, [position.x as u8; 32]);
            assert!(Arc::ptr_eq(
                order,
                full.saved_section_order(position).unwrap()
            ));
        }
        let mut missing_order = batch.clone();
        assert!(missing_order.omit_saved_section_order_for_test(positions[0]));
        assert!(
            replay
                .apply_batch(
                    &observation,
                    &missing_order,
                    &[SessionLightStep::LoadSavedBatch { chunks: 2 }],
                    is_air,
                )
                .is_err()
        );
        assert_eq!(replay.sequence(), 0);
        assert!(
            replay
                .apply_batch(
                    &observation,
                    &batch,
                    &[SessionLightStep::LoadSavedBatch { chunks: 1 }],
                    is_air,
                )
                .is_err()
        );
        assert_eq!(replay.sequence(), 0);
        assert!(
            replay
                .apply_batch(
                    &observation,
                    &batch,
                    &[SessionLightStep::LoadSavedBatch { chunks: 2 }],
                    |_| None,
                )
                .is_err()
        );
        assert_eq!(replay.sequence(), 0);
        assert!(replay.world().chunks.is_empty());
        assert!(replay.engine().tracker() == before.tracker());
        replay
            .apply_batch(
                &observation,
                &batch,
                &[SessionLightStep::LoadSavedBatch { chunks: 2 }],
                is_air,
            )
            .unwrap();
        session
            .verify_terrain_light_replay(&observation, &replay)
            .unwrap();
        for position in positions {
            assert!(Arc::ptr_eq(
                replay.world().saved_section_order(position).unwrap(),
                full.saved_section_order(position).unwrap(),
            ));
        }
        engine
            .load_saved_world_batch(&full, &positions, is_air)
            .unwrap();
        engine.verify_complete_saved_world(&full).unwrap();
        assert!(engine.tracker() == replay.engine().tracker());
        session.end_terrain_observation(&observation).unwrap();
    }
}

#[test]
fn saved_light_batch_finishes_when_the_thousandth_task_runs_automatically() {
    let mut world = World::new("minecraft:overworld");
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    let section = Arc::new(Section {
        blocks: Some(Box::new([air; BLOCK_COUNT])),
        biomes: None,
        block_light: None,
        sky_light: None,
    });
    let mut positions = Vec::new();
    for z in 0..20 {
        for x in 0..25 {
            let position = ChunkPos { x, z };
            positions.push(position);
            world.chunks.insert(
                position,
                Arc::new(Chunk {
                    position,
                    status: Some("minecraft:full".into()),
                    block_light_correct: true,
                    sections: BTreeMap::from([(0, Arc::clone(&section))]),
                }),
            );
        }
    }
    let mut empty = world.clone();
    empty.chunks.clear();
    let world = Arc::new(world);
    let tracker = QueuedSectionLightTracker::fresh(true, false, []).unwrap();
    let mut engine = QueuedGenerationLightEngine::new_from_world(
        Arc::new(empty),
        42,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 16,
        },
        tracker,
        [],
        BTreeMap::new(),
        false,
        is_air,
    )
    .unwrap();
    engine
        .load_saved_world_batch(&world, &positions, is_air)
        .unwrap();
    engine.verify_complete_saved_world(&world).unwrap();
    assert_eq!(engine.registered_positions().count(), 500);
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn saved_light_batch_matches_java_shared_update() {
    let mut script = String::new();
    let append_saved = |script: &mut String, x: i32, pattern: i32, has_sky: bool| {
        writeln!(script, "R {x} 0 1\nQ B {x} 2 0 {pattern}").unwrap();
        if has_sky {
            let sky_pattern = if x == 0 { 2 } else { 1 };
            writeln!(script, "Q S {x} 2 0 {sky_pattern}").unwrap();
        }
        writeln!(script, "Q B {x} 4 0 3").unwrap();
    };
    for (index, has_sky) in [false, true].into_iter().enumerate() {
        writeln!(script, "N 1 {}", u8::from(has_sky)).unwrap();
        for (x, pattern) in [(0, 1), (1, 3)] {
            append_saved(&mut script, x, pattern, has_sky);
        }
        script.push_str("T 0 3 0 1\nT 1 2 0 1\nD\n");
        script.push_str("E 0 0 1\nR 0 0 0\nE 1 0 1\nR 1 0 0\nD\n");
        writeln!(script, "C batch_{index}").unwrap();
        writeln!(script, "N 1 {}", u8::from(has_sky)).unwrap();
        for (x, pattern, y) in [(0, 1, 3), (1, 3, 2)] {
            append_saved(&mut script, x, pattern, has_sky);
            writeln!(script, "T {x} {y} 0 1\nD\nE {x} 0 1\nR {x} 0 0\nD").unwrap();
        }
        writeln!(script, "C serialized_{index}").unwrap();
    }
    let output = run_java_oracle(
        "QueuedSectionLightOracle",
        &[(
            "QueuedSectionLightOracle.java",
            include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
        )],
        Some(&script),
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    for (index, has_sky) in [false, true].into_iter().enumerate() {
        let (empty, full, positions) = saved_batch_fixture(has_sky);
        let mut engine = saved_batch_engine(Arc::clone(&empty), has_sky);
        engine
            .load_saved_world_batch(&full, &positions, is_air)
            .unwrap();
        compare_capture(&mut lines, &format!("batch_{index}"), engine.tracker());

        let mut first = full.as_ref().clone();
        first.chunks.remove(&positions[1]);
        let mut serial = saved_batch_engine(empty, has_sky);
        serial
            .load_saved_world_chunk(
                &Arc::new(first),
                positions[0],
                SavedLightLoadOrder::SameDrain,
                is_air,
            )
            .unwrap();
        serial
            .load_saved_world_chunk(&full, positions[1], SavedLightLoadOrder::SameDrain, is_air)
            .unwrap();
        compare_capture(&mut lines, &format!("serialized_{index}"), serial.tracker());
        if has_sky {
            let grouped = engine
                .tracker()
                .visible_layer(LightChannel::Sky, positions[1], 1)
                .unwrap()
                .unwrap();
            let separated = serial
                .tracker()
                .visible_layer(LightChannel::Sky, positions[1], 1)
                .unwrap()
                .unwrap();
            assert_ne!(grouped.bytes(), separated.bytes());
        }
    }
    assert!(lines.next().is_none());
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn saved_light_batch_matches_java_with_active_neighbor() {
    let output = run_java_oracle(
        "SharedSavedLightBatchOracle",
        &[
            (
                "QueuedSectionLightOracle.java",
                include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
            ),
            (
                "SavedLiveLightOracle.java",
                include_str!("../../../world/tests/java/SavedLiveLightOracle.java"),
            ),
            (
                "StreamedSavedLightOracle.java",
                include_str!("../../tests/java/StreamedSavedLightOracle.java"),
            ),
            (
                "SharedSavedLightBatchOracle.java",
                include_str!("../../tests/java/SharedSavedLightBatchOracle.java"),
            ),
        ],
        None,
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    let west = ChunkPos { x: -1, z: 0 };
    let positions = [ChunkPos { x: 0, z: 0 }, ChunkPos { x: 1, z: 0 }];
    for (index, has_sky) in [false, true].into_iter().enumerate() {
        let mut full = World::new("minecraft:overworld");
        let state = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let air = full.intern_state(state("air"));
        let stone = full.intern_state(state("stone"));
        for position in [west, positions[0], positions[1]] {
            let mut sections = BTreeMap::new();
            for y in 0..2 {
                let mut blocks = Box::new([air; BLOCK_COUNT]);
                if y == 0 {
                    blocks[256] = stone;
                }
                let block_light = (y == 0).then(|| {
                    Box::new(std::array::from_fn(|i| {
                        if position == positions[1] {
                            (i as u8).wrapping_mul(19).wrapping_add(7)
                        } else {
                            (i as u8).wrapping_mul(37).wrapping_add(11)
                        }
                    }))
                });
                sections.insert(
                    y,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light,
                        sky_light: (has_sky && y == 0).then(|| Box::new([0xff; LIGHT_BYTES])),
                    }),
                );
            }
            sections.insert(
                2,
                Arc::new(Section {
                    blocks: None,
                    biomes: None,
                    block_light: Some(Box::new(std::array::from_fn(|i| {
                        (i as u8).wrapping_mul(19).wrapping_add(7)
                    }))),
                    sky_light: None,
                }),
            );
            full.chunks.insert(
                position,
                Arc::new(Chunk {
                    position,
                    status: Some("minecraft:full".into()),
                    block_light_correct: true,
                    sections,
                }),
            );
        }
        let mut previous = full.clone();
        previous.chunks.retain(|position, _| *position == west);
        let mut empty = full.clone();
        empty.chunks.clear();
        let full = Arc::new(full);
        let mut engine = saved_batch_engine_with_height(Arc::new(empty), has_sky, 32);
        engine
            .load_saved_world_chunk(
                &Arc::new(previous),
                west,
                SavedLightLoadOrder::SameDrain,
                is_air,
            )
            .unwrap();
        engine
            .load_saved_world_batch(&full, &positions, is_air)
            .unwrap();
        engine.verify_complete_saved_world(&full).unwrap();
        compare_capture(&mut lines, &format!("active_{index}"), engine.tracker());
    }
    assert!(lines.next().is_none());
}

fn compare_capture<'a>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    name: &str,
    tracker: &QueuedSectionLightTracker,
) {
    assert_eq!(lines.next(), Some(format!("H {name}").as_str()));
    let mut seen = BTreeSet::new();
    while lines.peek().is_some_and(|line| line.starts_with("L ")) {
        let parts: Vec<_> = lines.next().unwrap().split(' ').collect();
        let channel = match parts[2] {
            "B" => LightChannel::Block,
            "S" => LightChannel::Sky,
            _ => panic!("unknown channel"),
        };
        let position = ChunkPos {
            x: parts[3].parse().unwrap(),
            z: parts[5].parse().unwrap(),
        };
        let y = parts[4].parse().unwrap();
        assert!(seen.insert((parts[1], channel, position, y)));
        let layer = match parts[1] {
            "V" => tracker.visible_layer(channel, position, y),
            "D" => tracker.data_layer(channel, position, y),
            _ => panic!("unknown layer source"),
        }
        .unwrap()
        .unwrap_or_else(|| panic!("missing Java layer: {name} {} {position:?} {y}", parts[1]));
        let form = layer
            .homogeneous_value()
            .map_or_else(|| "M".to_owned(), |value| format!("H{value}"));
        assert_eq!(
            form, parts[6],
            "{name} {} {channel:?} {position:?} {y}",
            parts[1]
        );
        assert_eq!(parts[7].len(), LIGHT_BYTES * 2);
        let expected: Vec<_> = parts[7]
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        assert_eq!(
            layer.bytes().as_slice(),
            expected,
            "{name} {} {channel:?} {position:?} {y}",
            parts[1]
        );
    }
    let mut expected_count = 0;
    for channel in [LightChannel::Block, LightChannel::Sky] {
        for x in -2..=2 {
            for z in -2..=2 {
                for y in -1..=5 {
                    let position = ChunkPos { x, z };
                    expected_count += usize::from(
                        tracker
                            .visible_layer(channel, position, y)
                            .unwrap()
                            .is_some(),
                    );
                    expected_count +=
                        usize::from(tracker.data_layer(channel, position, y).unwrap().is_some());
                }
            }
        }
    }
    assert_eq!(seen.len(), expected_count, "{name}: extra Rust layer");
}

fn run_java_oracle(main: &str, sources: &[(&str, &str)], input: Option<&str>) -> String {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft"));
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
    for (name, source) in sources {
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
    let mut command = Command::new(java.join("java.exe"));
    command.arg("-cp").arg(&classpath).arg(main);
    if let Some(input) = input {
        let path = temp.path().join("events.txt");
        std::fs::write(&path, input).unwrap();
        command.arg(path);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn saved_light_streaming_matches_java_for_observed_drains() {
    let cases = [
        (true, SavedLightLoadOrder::SeparateDrains),
        (true, SavedLightLoadOrder::SameDrain),
        (false, SavedLightLoadOrder::SeparateDrains),
        (false, SavedLightLoadOrder::SameDrain),
    ];
    let mut script = String::new();
    for (index, &(has_sky, order)) in cases.iter().enumerate() {
        writeln!(script, "N 1 {}", u8::from(has_sky)).unwrap();
        for phase in ["loaded", "reloaded"] {
            if phase == "reloaded" {
                writeln!(script, "U 0 0\nD\nC {index}_unloaded").unwrap();
            }
            script.push_str("R 0 0 1\nQ B 0 2 0 1\n");
            if has_sky {
                script.push_str("Q S 0 2 0 2\n");
            }
            script.push_str("Q B 0 4 0 3\n");
            if order == SavedLightLoadOrder::SeparateDrains {
                script.push_str("D\n");
            }
            writeln!(
                script,
                "T 0 2 0 1\nD\nE 0 0 1\nR 0 0 0\nD\nC {index}_{phase}"
            )
            .unwrap();
        }
    }
    let output = run_java_oracle(
        "QueuedSectionLightOracle",
        &[(
            "QueuedSectionLightOracle.java",
            include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
        )],
        Some(&script),
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    let position = ChunkPos { x: 0, z: 0 };
    for (index, (has_sky, order)) in cases.into_iter().enumerate() {
        let terrain = fixture(has_sky);
        let covered = (-2..=2).flat_map(|x| (-2..=2).map(move |z| ChunkPos { x, z }));
        let tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
        let mut engine = QueuedGenerationLightEngine::new(
            &terrain,
            tracker,
            [],
            BTreeMap::new(),
            has_sky,
            is_air,
        )
        .unwrap();
        engine
            .load_saved_chunk(&terrain, position, order, is_air)
            .unwrap();
        compare_capture(&mut lines, &format!("{index}_loaded"), engine.tracker());
        engine.unload_chunk(&terrain, position).unwrap();
        compare_capture(&mut lines, &format!("{index}_unloaded"), engine.tracker());
        engine
            .load_saved_chunk(&terrain, position, order, is_air)
            .unwrap();
        compare_capture(&mut lines, &format!("{index}_reloaded"), engine.tracker());
    }
    assert!(lines.next().is_none());
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn saved_neighbor_arrival_matches_java_with_active_sky_sources() {
    use crate::{
        GameSession,
        loaded::{LoadedSession, SavedEntityData, SavedPoiData},
        observed_terrain::{
            SessionLightReplay, SessionLightStep, TerrainChange, TerrainObservation,
        },
    };

    fn accept_load(
        session: &mut LoadedSession,
        observation: &mut TerrainObservation,
        replay: &mut SessionLightReplay,
        expected: ChunkPos,
        order: SavedLightLoadOrder,
    ) {
        let batch = session.take_terrain_events(observation).unwrap();
        assert_eq!(batch.events().len(), 1);
        let TerrainChange::Loaded { position, .. } = &batch.events()[0].change else {
            panic!("expected a session chunk load");
        };
        assert_eq!(*position, expected);
        replay
            .apply_batch(
                observation,
                &batch,
                &[SessionLightStep::LoadSaved { order }],
                is_air,
            )
            .unwrap();
        session
            .verify_terrain_light_replay(observation, replay)
            .unwrap();
    }

    let output = run_java_oracle(
        "StreamedSavedLightOracle",
        &[
            (
                "QueuedSectionLightOracle.java",
                include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
            ),
            (
                "SavedLiveLightOracle.java",
                include_str!("../../../world/tests/java/SavedLiveLightOracle.java"),
            ),
            (
                "StreamedSavedLightOracle.java",
                include_str!("../../tests/java/StreamedSavedLightOracle.java"),
            ),
        ],
        None,
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    let cases = [
        (true, SavedLightLoadOrder::SeparateDrains),
        (true, SavedLightLoadOrder::SameDrain),
        (false, SavedLightLoadOrder::SeparateDrains),
        (false, SavedLightLoadOrder::SameDrain),
    ];
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    for (index, (has_sky, order)) in cases.into_iter().enumerate() {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        for position in [center, east] {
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
                        block_light: (y == 0).then(|| {
                            Box::new(std::array::from_fn(|i| {
                                if position == center {
                                    (i as u8).wrapping_mul(37).wrapping_add(11)
                                } else {
                                    (i as u8).wrapping_mul(19).wrapping_add(7)
                                }
                            }))
                        }),
                        sky_light: (has_sky && y == 0).then(|| Box::new([0xff; LIGHT_BYTES])),
                    }),
                );
            }
            sections.insert(
                2,
                Arc::new(Section {
                    blocks: None,
                    biomes: None,
                    block_light: Some(Box::new(std::array::from_fn(|i| {
                        (i as u8).wrapping_mul(19).wrapping_add(7)
                    }))),
                    sky_light: None,
                }),
            );
            world.chunks.insert(
                position,
                Arc::new(Chunk {
                    position,
                    status: Some("minecraft:full".into()),
                    block_light_correct: true,
                    sections,
                }),
            );
        }
        let full = CarvedTerrainWorld::new(MaterializedTerrain {
            world,
            position: center,
            seed: 42,
            min_y: 0,
            height: 32,
            postprocessing: Arc::from([]),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        });
        let mut empty = full.world.as_ref().clone();
        empty.chunks.clear();
        let bounds = crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        };
        let player = crate::PlayerState {
            position: glam::Vec3::new(8.5, 10.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: crate::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(empty, glam::IVec3::ZERO, bounds, player).unwrap();
        let (mut observation, shadow) = session.begin_terrain_observation().unwrap();
        let covered = (-2..=2).flat_map(|x| (-2..=2).map(move |z| ChunkPos { x, z }));
        let tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
        let engine = QueuedGenerationLightEngine::new_from_world(
            Arc::clone(&shadow),
            42,
            bounds,
            tracker,
            [],
            BTreeMap::new(),
            has_sky,
            is_air,
        )
        .unwrap();
        let mut replay = SessionLightReplay::new(&observation, shadow, engine).unwrap();
        session
            .import_initial_spawn_chunk(
                center,
                full.world.as_ref().clone(),
                SavedEntityData::Empty,
                SavedPoiData::Missing,
                None,
            )
            .unwrap();
        accept_load(&mut session, &mut observation, &mut replay, center, order);
        compare_capture(
            &mut lines,
            &format!("{index}_before"),
            replay.engine().tracker(),
        );
        session
            .import_initial_spawn_chunk(
                east,
                full.world.as_ref().clone(),
                SavedEntityData::Empty,
                SavedPoiData::Missing,
                None,
            )
            .unwrap();
        accept_load(&mut session, &mut observation, &mut replay, east, order);
        let rebuilt = QueuedGenerationLightEngine::from_saved_load_sequence(
            Arc::clone(&full.world),
            42,
            bounds,
            has_sky,
            &[(center, order), (east, order)],
            is_air,
            || Ok(()),
        )
        .unwrap();
        assert_same_light_engine(replay.engine(), &rebuilt, -1..=2, -1..=1, -1..=2);
        compare_capture(
            &mut lines,
            &format!("{index}_after"),
            replay.engine().tracker(),
        );

        session.queue_chunk_window(center, 0);
        session.update(crate::TICK);
        let batch = session.take_terrain_events(&mut observation).unwrap();
        assert_eq!(batch.events().len(), 1);
        replay
            .apply_batch(&observation, &batch, &[SessionLightStep::Unload], is_air)
            .unwrap();
        session
            .verify_terrain_light_replay(&observation, &replay)
            .unwrap();
        compare_capture(
            &mut lines,
            &format!("{index}_unloaded"),
            replay.engine().tracker(),
        );

        session.queue_chunk_window(center, 1);
        session.queue_loaded_chunk(east, full.world.as_ref().clone());
        session.update(crate::TICK);
        accept_load(&mut session, &mut observation, &mut replay, east, order);
        compare_capture(
            &mut lines,
            &format!("{index}_reloaded"),
            replay.engine().tracker(),
        );
        session.end_terrain_observation(&observation).unwrap();
    }
    assert!(lines.next().is_none());
}

#[test]
fn saved_light_bootstrap_preserves_explicit_load_order() {
    use anyhow::bail;

    let terrain = fixture(true);
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    let mut world = terrain.world.as_ref().clone();
    let mut neighbor = world.chunks[&center].as_ref().clone();
    neighbor.position = east;
    world.chunks.insert(east, Arc::new(neighbor));
    let world = Arc::new(world);
    let bounds = crate::loaded::BuildBounds {
        min_y: 0,
        max_y: 80,
    };
    let loads = [
        (center, SavedLightLoadOrder::SameDrain),
        (east, SavedLightLoadOrder::SeparateDrains),
    ];
    let rebuilt = QueuedGenerationLightEngine::from_saved_load_sequence(
        Arc::clone(&world),
        42,
        bounds,
        true,
        &loads,
        is_air,
        || Ok(()),
    )
    .unwrap();
    let mut initial = world.as_ref().clone();
    initial.chunks.clear();
    let mut current = Arc::new(initial);
    let mut manual =
        QueuedGenerationLightEngine::fresh_from_world(Arc::clone(&current), 42, bounds, true)
            .unwrap();
    for &(position, order) in &loads {
        Arc::make_mut(&mut current)
            .chunks
            .insert(position, Arc::clone(&world.chunks[&position]));
        manual
            .load_saved_world_chunk(&current, position, order, is_air)
            .unwrap();
    }
    assert_same_light_engine(&rebuilt, &manual, -1..=2, -1..=1, -1..=5);
    assert_eq!(rebuilt.sky_sources(), manual.sky_sources());
    assert_eq!(
        rebuilt.registered_positions().collect::<Vec<_>>(),
        vec![center, east]
    );
    rebuilt.verify_complete_saved_world(&world).unwrap();
    let empty_tracker = QueuedSectionLightTracker::fresh(true, true, []).unwrap();
    let incomplete = QueuedGenerationLightEngine::new_from_world(
        Arc::clone(&world),
        42,
        bounds,
        empty_tracker,
        [],
        BTreeMap::new(),
        true,
        is_air,
    )
    .unwrap();
    incomplete.verify_world(&world).unwrap();
    assert!(incomplete.verify_complete_saved_world(&world).is_err());

    for invalid in [
        vec![loads[0]],
        vec![loads[0], loads[0]],
        vec![loads[0], (ChunkPos { x: 8, z: 8 }, loads[1].1)],
    ] {
        assert!(
            QueuedGenerationLightEngine::from_saved_load_sequence(
                Arc::clone(&world),
                42,
                bounds,
                true,
                &invalid,
                is_air,
                || Ok(())
            )
            .is_err()
        );
    }
    let mut inconsistent = world.as_ref().clone();
    inconsistent.missing_chunks.insert(center);
    assert!(
        QueuedGenerationLightEngine::from_saved_load_sequence(
            Arc::new(inconsistent),
            42,
            bounds,
            true,
            &loads,
            is_air,
            || Ok(())
        )
        .is_err()
    );
    let mut checkpoints = 0;
    let error = QueuedGenerationLightEngine::from_saved_load_sequence(
        Arc::clone(&world),
        42,
        bounds,
        true,
        &loads,
        is_air,
        || {
            checkpoints += 1;
            if checkpoints == 3 {
                bail!("cancelled");
            }
            Ok(())
        },
    )
    .err()
    .expect("cancelled bootstrap succeeded");
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(world.chunks.len(), 2);
    assert!(Arc::ptr_eq(
        &world.chunks[&center],
        &terrain.world.chunks[&center]
    ));
}

fn assert_same_light_engine(
    left: &QueuedGenerationLightEngine,
    right: &QueuedGenerationLightEngine,
    xs: std::ops::RangeInclusive<i32>,
    zs: std::ops::RangeInclusive<i32>,
    ys: std::ops::RangeInclusive<i32>,
) {
    let (left, right) = (left.tracker(), right.tracker());
    assert_eq!(left.data_sections(), right.data_sections());
    assert_eq!(left.active_chunks(), right.active_chunks());
    for x in xs {
        for z in zs.clone() {
            let pos = ChunkPos { x, z };
            assert_eq!(
                left.snapshot().same_complete_column(right.snapshot(), pos),
                Some(true)
            );
            for y in ys.clone() {
                for channel in [LightChannel::Block, LightChannel::Sky] {
                    for (a, b) in [
                        (
                            left.visible_layer(channel, pos, y),
                            right.visible_layer(channel, pos, y),
                        ),
                        (
                            left.data_layer(channel, pos, y),
                            right.data_layer(channel, pos, y),
                        ),
                    ] {
                        let summarize = |layer: Option<_>| {
                            layer.map(|layer: native_world::generation_light::StoredLightLayer| {
                                (layer.homogeneous_value(), Arc::clone(layer.bytes()))
                            })
                        };
                        assert_eq!(
                            summarize(a.unwrap()),
                            summarize(b.unwrap()),
                            "{pos:?} {y} {channel:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn java_proto_chunk_defers_light_checks_until_initialization() {
    let output = run_java_oracle(
        "ProtoLightStatusOracle",
        &[(
            "ProtoLightStatusOracle.java",
            include_str!("../../tests/java/ProtoLightStatusOracle.java"),
        )],
        None,
    );
    let results: Vec<_> = output
        .lines()
        .filter(|line| line.starts_with("PROTO "))
        .collect();
    assert_eq!(
        results,
        [
            "PROTO minecraft:terrain 0 0",
            "PROTO minecraft:features 0 0",
            "PROTO minecraft:initialize_light 2 2",
            "PROTO minecraft:light 2 2",
        ],
        "{output}"
    );
}

#[test]
fn live_snapshot_streaming_checks_history_and_accepts_observed_removal() {
    let terrain = fixture(true);
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    let bounds = crate::loaded::BuildBounds {
        min_y: 0,
        max_y: 80,
    };
    let mut full = terrain.world.clone();
    let mut east_chunk = full.chunks[&center].as_ref().clone();
    east_chunk.position = east;
    Arc::make_mut(&mut full)
        .chunks
        .insert(east, Arc::new(east_chunk));
    let mut before = full.clone();
    Arc::make_mut(&mut before).chunks.remove(&east);
    let mut empty = before.clone();
    Arc::make_mut(&mut empty).chunks.clear();

    assert!(QueuedGenerationLightEngine::fresh_from_world(full.clone(), 42, bounds, true).is_err());
    assert!(
        QueuedGenerationLightEngine::fresh_from_world(
            empty.clone(),
            42,
            crate::loaded::BuildBounds {
                min_y: 1,
                max_y: 80
            },
            true
        )
        .is_err()
    );
    let mut engine =
        QueuedGenerationLightEngine::fresh_from_world(empty, 42, bounds, true).unwrap();
    let order = SavedLightLoadOrder::SeparateDrains;
    engine
        .load_saved_world_chunk(&before, center, order, is_air)
        .unwrap();
    engine
        .load_saved_world_chunk(&full, east, order, is_air)
        .unwrap();
    assert_eq!(
        engine.registered_positions().collect::<Vec<_>>(),
        vec![center, east]
    );
    assert_eq!(engine.sky_sources().len(), 2);

    // A light unload cannot absorb a simultaneous unobserved block change.
    let mut invalid_after = before.clone();
    let changed = Arc::make_mut(&mut invalid_after);
    let air = changed.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    assert!(changed.set_block_id(0, 32, 0, air).unwrap());
    assert!(
        engine
            .unload_world_chunk(&full, &invalid_after, east)
            .is_err()
    );
    engine.verify_world(&full).unwrap();
    assert!(engine.is_registered(east));
    assert_eq!(engine.sky_sources().len(), 2);

    // Shared sections must not be interpreted through a reordered registry.
    let mut reordered = World::new("minecraft:overworld");
    reordered.intern_state(BlockState {
        name: "minecraft:torch".into(),
        properties: BTreeMap::new(),
    });
    reordered.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    reordered.chunks = full.chunks.clone();
    assert!(engine.verify_world(&Arc::new(reordered)).is_err());

    // The removed chunk was in the active center's input halo; the explicitly
    // observed removal is valid and a later load can restore it.
    engine.unload_world_chunk(&full, &before, east).unwrap();
    engine.verify_world(&before).unwrap();
    assert!(!engine.is_registered(east));
    assert_eq!(engine.sky_sources().len(), 1);
    engine
        .load_saved_world_chunk(&full, east, order, is_air)
        .unwrap();

    // A separately retained render copy may remain after a real light unload.
    engine.unload_world_chunk(&full, &full, east).unwrap();
    engine.verify_world(&full).unwrap();
    assert!(!engine.is_registered(east));
    engine
        .load_saved_world_chunk(&full, east, order, is_air)
        .unwrap();
    engine.verify_world(&full).unwrap();
}

fn live_edit_fixture(has_sky: bool) -> (CarvedTerrainWorld, QueuedGenerationLightEngine) {
    let center = ChunkPos { x: 0, z: 0 };
    let mut world = World::new("minecraft:overworld");
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    let air = world.intern_state(state("air"));
    let stone = world.intern_state(state("stone"));
    world.intern_state(state("glass"));
    world.intern_state(BlockState {
        name: "minecraft:cave_vines_plant".into(),
        properties: BTreeMap::from([("berries".into(), "true".into())]),
    });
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
                    block_light_correct: true,
                    sections,
                }),
            );
        }
    }
    let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
        world,
        position: center,
        seed: 42,
        min_y: 0,
        height: 32,
        postprocessing: Arc::from([]),
        noise_postprocessing: None,
        surface_postprocessing: None,
        carver_postprocessing: None,
    });
    let covered = (-3..=3).flat_map(|x| (-3..=3).map(move |z| ChunkPos { x, z }));
    let mut tracker = QueuedSectionLightTracker::fresh(true, has_sky, covered).unwrap();
    let queue = |channel, section_y, bytes| QueuedLightEvent::Queue {
        channel,
        position: center,
        section_y,
        bytes: Some(Arc::new(bytes)),
    };
    let mut events = vec![
        QueuedLightEvent::Retain {
            position: center,
            retain: true,
        },
        QueuedLightEvent::Retain {
            position: ChunkPos { x: -1, z: 0 },
            retain: true,
        },
        queue(LightChannel::Block, 0, [0; LIGHT_BYTES]),
    ];
    if has_sky {
        events.push(queue(LightChannel::Sky, 0, [0xff; LIGHT_BYTES]));
        events.push(queue(
            LightChannel::Sky,
            2,
            std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11)),
        ));
    }
    let registered: Vec<_> = (-2..=2)
        .flat_map(|x| (-2..=2).map(move |z| ChunkPos { x, z }))
        .collect();
    for &position in &registered {
        events.push(QueuedLightEvent::SectionStatus {
            position,
            section_y: 0,
            nonempty: true,
        });
    }
    tracker.apply_events(&events).unwrap();
    tracker
        .apply_events(&[QueuedLightEvent::Enable {
            position: center,
            enabled: true,
            highest_source_y: has_sky.then_some(2),
        }])
        .unwrap();
    let mut sources = BTreeMap::new();
    if has_sky {
        for &position in &registered {
            sources.insert(
                position,
                Arc::from(
                    native_world::sky_light::generated_chunk_sky_sources(
                        &terrain.world,
                        LightBounds::new(0, 32).unwrap(),
                        position,
                    )
                    .unwrap(),
                ),
            );
        }
    }
    let engine = QueuedGenerationLightEngine::new(
        &terrain,
        tracker,
        registered,
        sources,
        has_sky,
        live_is_air,
    )
    .unwrap();
    (terrain, engine)
}

fn live_is_air(state: &BlockState) -> Option<bool> {
    match state.name.as_str() {
        "minecraft:air" => Some(true),
        "minecraft:stone"
        | "minecraft:glass"
        | "minecraft:cave_vines_plant"
        | "minecraft:torch"
        | "minecraft:wall_torch"
        | "minecraft:soul_torch"
        | "minecraft:redstone_torch"
        | "minecraft:redstone_lamp" => Some(false),
        _ => None,
    }
}

#[test]
fn light_replay_rejects_the_wrong_dimension_sky_capability() {
    use crate::observed_terrain::SessionLightReplay;

    let (terrain, engine) = live_edit_fixture(false);
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    session.set_has_skylight(true).unwrap();
    let (observation, initial) = session.begin_terrain_observation().unwrap();
    let replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let stamp = replay.stamp(&observation).unwrap();
    assert!(
        session
            .verify_terrain_light_replay(&observation, &replay)
            .is_err()
    );
    assert!(session.verify_terrain_light_stamp(&stamp).is_err());
    session.set_has_skylight(false).unwrap();
    // Changing the capability does not revive a stamp from before the change.
    assert!(session.verify_terrain_light_stamp(&stamp).is_err());
}

#[test]
fn session_light_replay_tracks_live_light_publication() {
    for (lamp, emitted) in [
        (
            BlockState {
                name: "minecraft:torch".into(),
                properties: BTreeMap::new(),
            },
            14,
        ),
        (
            BlockState {
                name: "minecraft:redstone_lamp".into(),
                properties: BTreeMap::from([("lit".into(), "true".into())]),
            },
            15,
        ),
    ] {
        verify_live_light_publication(lamp, emitted);
    }
}

fn verify_live_light_publication(lamp: BlockState, emitted: u8) {
    use crate::observed_terrain::{SessionLightReplay, SessionLightStep, TerrainChange};

    let (mut terrain, initial_engine) = live_edit_fixture(false);
    for chunk in Arc::make_mut(&mut terrain.world).chunks.values_mut() {
        for section in Arc::make_mut(chunk).sections.values_mut() {
            Arc::make_mut(section).block_light = Some(Box::new([0; LIGHT_BYTES]));
        }
    }
    let engine = QueuedGenerationLightEngine::new(
        &terrain,
        initial_engine.tracker().clone(),
        initial_engine.registered_positions(),
        BTreeMap::new(),
        false,
        live_is_air,
    )
    .unwrap();
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, initial) = session.begin_terrain_observation().unwrap();
    let mut incomplete =
        SessionLightReplay::new(&observation, Arc::clone(&initial), engine.clone()).unwrap();
    let mut replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let shared_engine = replay.engine_snapshot();
    assert!(Arc::ptr_eq(&shared_engine, &replay.engine_snapshot()));
    let initial_stamp = replay.stamp(&observation).unwrap();
    session.verify_terrain_light_stamp(&initial_stamp).unwrap();
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 15, 8), lamp));
    let world = session.world_for_postprocessing_test();
    let light = &world.chunks[&ChunkPos { x: 0, z: 0 }].sections[&0]
        .block_light
        .as_ref()
        .unwrap();
    let index = 8 + 8 * 16 + 15 * 256;
    assert_eq!(
        light[index / 2] & 15,
        emitted,
        "session block light did not update"
    );
    let batch = session.take_terrain_events(&mut observation).unwrap();
    assert!(matches!(
        batch.events()[0].change,
        TerrainChange::Block { .. }
    ));
    assert!(matches!(
        &batch.events()[1].change,
        TerrainChange::LightPublished { channel: LightChannel::Block, chunks } if !chunks.is_empty()
    ));
    assert_eq!(batch.events().len(), 2);
    let before = Arc::clone(replay.world());
    assert!(
        replay
            .apply_batch(
                &observation,
                &batch,
                &[SessionLightStep::BlockDrain { edits: 1 }],
                live_is_air,
            )
            .is_err()
    );
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &before));
    assert!(Arc::ptr_eq(&shared_engine, &replay.engine_snapshot()));
    assert!(
        session
            .verify_terrain_light_replay(&observation, &replay)
            .is_err()
    );
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut omitted = batch.clone();
    assert!(omitted.omit_light_chunk_for_test(neighbor));
    incomplete
        .apply_batch(
            &observation,
            &omitted,
            &[
                SessionLightStep::BlockDrain { edits: 1 },
                SessionLightStep::LightPublished,
            ],
            live_is_air,
        )
        .unwrap();
    assert!(incomplete.stamp(&observation).is_err());
    assert!(
        session
            .verify_terrain_light_replay(&observation, &incomplete)
            .is_err()
    );
    replay
        .apply_batch(
            &observation,
            &batch,
            &[
                SessionLightStep::BlockDrain { edits: 1 },
                SessionLightStep::LightPublished,
            ],
            live_is_air,
        )
        .unwrap();
    assert!(!Arc::ptr_eq(&shared_engine, &replay.engine_snapshot()));
    assert_eq!(
        shared_engine.tracker().snapshot().block_light([8, 15, 8]),
        Some(0)
    );
    assert_eq!(
        replay.engine().tracker().snapshot().block_light([8, 15, 8]),
        Some(emitted)
    );
    let stamp = replay.stamp(&observation).unwrap();
    session
        .verify_terrain_light_replay(&observation, &replay)
        .unwrap();
    session.verify_terrain_light_stamp(&stamp).unwrap();
    assert!(session.verify_terrain_light_stamp(&initial_stamp).is_err());

    // The replay has observed the corresponding cross-chunk light update.
    assert!(
        replay
            .engine()
            .tracker()
            .snapshot()
            .block_light([16, 15, 8])
            .is_some_and(|light| light > 0)
    );
    assert!(session.set_block_for_postprocessing_test(
        glam::IVec3::new(10, 15, 8),
        BlockState {
            name: "minecraft:torch".into(),
            properties: BTreeMap::new()
        },
    ));
    assert!(session.verify_terrain_light_stamp(&stamp).is_err());
}

#[test]
fn observed_light_publication_rejects_forgery_without_changing_engine() {
    let (terrain, mut engine) = live_edit_fixture(false);
    let before = Arc::clone(&terrain.world);
    let center = ChunkPos { x: 0, z: 0 };
    let positions = BTreeSet::from([center]);
    let mut forged = before.as_ref().clone();
    let chunk = Arc::make_mut(forged.chunks.get_mut(&center).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([1; LIGHT_BYTES]));
    let forged = Arc::new(forged);
    assert!(
        engine
            .adopt_observed_light_storage(&before, &forged, LightChannel::Block, &positions)
            .is_err()
    );
    engine.verify_world(&before).unwrap();

    let mut extra = before.as_ref().clone();
    let other = ChunkPos { x: 1, z: 0 };
    let chunk = Arc::make_mut(extra.chunks.get_mut(&other).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([1; LIGHT_BYTES]));
    assert!(
        engine
            .adopt_observed_light_storage(
                &before,
                &Arc::new(extra),
                LightChannel::Block,
                &positions
            )
            .is_err()
    );
    engine.verify_world(&before).unwrap();

    // An omitted block-light layer and an explicitly stored all-zero layer
    // represent the same light values while the engine retains its allocation.
    let mut zero = before.as_ref().clone();
    let chunk = Arc::make_mut(zero.chunks.get_mut(&center).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([0; LIGHT_BYTES]));
    let zero = Arc::new(zero);
    engine
        .adopt_observed_light_storage(&before, &zero, LightChannel::Block, &positions)
        .unwrap();
    engine.verify_world(&zero).unwrap();
}

#[test]
fn observed_sky_publication_requires_matching_engine_storage() {
    let (terrain, mut engine) = live_edit_fixture(true);
    let before = Arc::clone(&terrain.world);
    let center = ChunkPos { x: 0, z: 0 };
    let positions = BTreeSet::from([center]);
    let layer = engine
        .tracker()
        .snapshot()
        .column(center)
        .unwrap()
        .sky_layers()
        .get(&0)
        .unwrap()
        .clone();
    let mut matching = before.as_ref().clone();
    let chunk = Arc::make_mut(matching.chunks.get_mut(&center).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).sky_light = Some(Box::new(*layer));
    let matching = Arc::new(matching);
    engine
        .adopt_observed_light_storage(&before, &matching, LightChannel::Sky, &positions)
        .unwrap();
    engine.verify_world(&matching).unwrap();

    let mut forged = matching.as_ref().clone();
    let chunk = Arc::make_mut(forged.chunks.get_mut(&center).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).sky_light = Some(Box::new([0; LIGHT_BYTES]));
    assert!(
        engine
            .adopt_observed_light_storage(
                &matching,
                &Arc::new(forged),
                LightChannel::Sky,
                &positions
            )
            .is_err()
    );
    engine.verify_world(&matching).unwrap();

    // A missing top sky layer has the engine's implicit full-sky value.
    let neighbor = ChunkPos { x: 1, z: 0 };
    assert!(
        !engine
            .tracker()
            .snapshot()
            .column(neighbor)
            .unwrap()
            .sky_layers()
            .contains_key(&2)
    );
    let mut with_padding = matching.as_ref().clone();
    let chunk = Arc::make_mut(with_padding.chunks.get_mut(&neighbor).unwrap());
    chunk.sections.insert(
        2,
        Arc::new(Section {
            blocks: None,
            biomes: None,
            block_light: None,
            sky_light: Some(Box::new([0xff; LIGHT_BYTES])),
        }),
    );
    let with_padding = Arc::new(with_padding);
    engine
        .adopt_observed_light_storage(
            &matching,
            &with_padding,
            LightChannel::Sky,
            &BTreeSet::from([neighbor]),
        )
        .unwrap();
    engine.verify_world(&with_padding).unwrap();
}

fn mutate_live(
    terrain: &mut CarvedTerrainWorld,
    position: [i32; 3],
    after: BlockState,
) -> ObservedLightEdit {
    let [x, y, z] = position;
    let world = Arc::make_mut(&mut terrain.world);
    let before = world.block(x, y, z).unwrap().clone();
    let id = world.intern_state(after.clone());
    assert!(world.set_block_id(x, y, z, id).unwrap());
    ObservedLightEdit {
        position,
        before,
        after,
    }
}

#[test]
fn observed_snapshot_preserves_saved_history_and_rejects_stale_terrain() {
    for has_sky in [false, true] {
        let (terrain, engine) = live_edit_fixture(has_sky);
        let center = ChunkPos { x: 0, z: 0 };
        let west = ChunkPos { x: -1, z: 0 };
        let before = engine.tracker().snapshot().clone();
        let history: BTreeSet<_> = engine.tracker().saved_history_chunks().collect();
        assert!(engine.tracker().has_pending_saved_data(center));
        let view = engine.snapshot(&terrain, [center, west]).unwrap();
        assert_eq!(view.same_complete_column(&before, center), Some(true));
        assert_eq!(view.same_complete_column(&before, west), Some(true));
        assert!(
            engine
                .snapshot(&terrain, [ChunkPos { x: 8, z: 8 }])
                .is_err()
        );

        let mut changed = terrain.clone();
        mutate_live(
            &mut changed,
            [8, 20, 8],
            BlockState {
                name: "minecraft:glass".into(),
                properties: BTreeMap::new(),
            },
        );
        assert!(engine.snapshot(&changed, [center]).is_err());
        assert_eq!(
            engine
                .tracker()
                .saved_history_chunks()
                .collect::<BTreeSet<_>>(),
            history
        );
        assert_eq!(
            engine
                .tracker()
                .snapshot()
                .same_complete_column(&before, center),
            Some(true)
        );
    }
}

#[test]
fn observed_light_edits_reject_missing_history_without_mutating_engine() {
    let (original, mut engine) = live_edit_fixture(true);
    let mut changed = original.clone();
    let glass = BlockState {
        name: "minecraft:glass".into(),
        properties: BTreeMap::new(),
    };
    let edit = mutate_live(&mut changed, [8, 20, 8], glass.clone());
    let second = mutate_live(&mut changed, [9, 20, 8], glass);
    assert!(
        engine
            .apply_observed_world_edits(&changed.world, std::slice::from_ref(&edit), live_is_air)
            .is_err()
    );
    engine.verify_terrain(&original).unwrap();
    assert!(
        !engine
            .tracker()
            .data_sections()
            .contains(&(ChunkPos { x: 0, z: 0 }, 1))
    );

    // The same engine can accept the complete drain after the failed attempt.
    engine
        .apply_observed_edits(&changed, &[edit, second], live_is_air)
        .unwrap();
    engine.verify_terrain(&changed).unwrap();
    assert!(
        engine
            .tracker()
            .data_sections()
            .contains(&(ChunkPos { x: 0, z: 0 }, 1))
    );

    let (original, mut engine) = live_edit_fixture(true);
    let mut changed = original.clone();
    let unsupported = BlockState {
        name: "minecraft:lantern".into(),
        properties: BTreeMap::new(),
    };
    let edit = mutate_live(&mut changed, [8, 20, 8], unsupported);
    assert!(
        engine
            .apply_observed_edits(&changed, &[edit], live_is_air)
            .is_err()
    );
    engine.verify_terrain(&original).unwrap();

    // A separate light-layer update cannot be inferred from block edits.
    let mut changed = original.clone();
    let glass = BlockState {
        name: "minecraft:glass".into(),
        properties: BTreeMap::new(),
    };
    let edit = mutate_live(&mut changed, [8, 20, 8], glass);
    let world = Arc::make_mut(&mut changed.world);
    let chunk = Arc::make_mut(world.chunks.get_mut(&ChunkPos { x: 0, z: 0 }).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([1; LIGHT_BYTES]));
    assert!(
        engine
            .apply_observed_edits(&changed, &[edit], live_is_air)
            .is_err()
    );
    engine.verify_terrain(&original).unwrap();
}

#[test]
fn session_light_replay_rejects_gaps_and_rolls_back_failed_drains() {
    use crate::observed_terrain::{SessionLightReplay, SessionLightStep};

    let (terrain, engine) = live_edit_fixture(true);
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, initial) = session.begin_terrain_observation().unwrap();
    assert!(
        SessionLightReplay::new(
            &observation,
            Arc::new(initial.as_ref().clone()),
            engine.clone(),
        )
        .is_err()
    );
    let mut replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let stamp = replay.stamp(&observation).unwrap();
    session.verify_terrain_light_stamp(&stamp).unwrap();
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("glass")));
    assert!(
        session
            .verify_terrain_light_replay(&observation, &replay)
            .is_err()
    );
    assert!(session.verify_terrain_light_stamp(&stamp).is_err());
    let first = session.take_terrain_events(&mut observation).unwrap();
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("air")));
    let second = session.take_terrain_events(&mut observation).unwrap();
    let drain = [SessionLightStep::BlockDrain { edits: 1 }];
    let original = Arc::clone(replay.world());
    assert!(
        replay
            .apply_batch(&observation, &second, &drain, live_is_air)
            .is_err()
    );
    assert!(
        replay
            .apply_batch(&observation, &first, &[], live_is_air)
            .is_err()
    );
    assert!(
        replay
            .apply_batch(&observation, &first, &drain, |_| None)
            .is_err()
    );
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &original));
    replay
        .apply_batch(&observation, &first, &drain, live_is_air)
        .unwrap();
    assert!(
        session
            .verify_terrain_light_replay(&observation, &replay)
            .is_err()
    );
    replay
        .apply_batch(&observation, &second, &drain, live_is_air)
        .unwrap();
    session
        .verify_terrain_light_replay(&observation, &replay)
        .unwrap();
    let stamp = replay.stamp(&observation).unwrap();
    session.verify_terrain_light_stamp(&stamp).unwrap();
    assert!(
        replay
            .apply_batch(&observation, &second, &drain, live_is_air)
            .is_err()
    );
    session.end_terrain_observation(&observation).unwrap();
    assert!(session.verify_terrain_light_stamp(&stamp).is_err());

    // The first drain succeeds internally; an unsupported second drain must
    // still roll back the complete batch and its sequence.
    let (terrain, engine) = live_edit_fixture(true);
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, initial) = session.begin_terrain_observation().unwrap();
    let mut replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let before = Arc::clone(replay.world());
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("glass")));
    assert!(
        session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("lantern"))
    );
    let batch = session.take_terrain_events(&mut observation).unwrap();
    assert_eq!(batch.events().len(), 2);
    assert!(
        replay
            .apply_batch(
                &observation,
                &batch,
                &[
                    SessionLightStep::BlockDrain { edits: 1 },
                    SessionLightStep::BlockDrain { edits: 1 },
                ],
                live_is_air
            )
            .is_err()
    );
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &before));
}

fn wait_for_light_replay(
    worker: &mut crate::observed_terrain::SessionLightReplayWorker,
) -> crate::observed_terrain::SessionLightReplayResult {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(result) = worker.try_result().unwrap() {
            return result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "light replay timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn background_light_replay_catches_up_without_blocking_session_events() {
    use crate::observed_terrain::{
        SessionLightReplay, SessionLightReplayResult, SessionLightReplayWorker, SessionLightStep,
    };

    let (terrain, engine) = live_edit_fixture(true);
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, initial) = session.begin_terrain_observation().unwrap();
    let replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let starting = replay.clone();
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("glass")));
    let first = session.take_terrain_events(&mut observation).unwrap();
    let (started, waiting) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let mut first_call = true;
    let mut worker = SessionLightReplayWorker::start(
        &observation,
        replay,
        first,
        vec![SessionLightStep::BlockDrain { edits: 1 }],
        move |state| {
            if first_call {
                first_call = false;
                started.send(()).unwrap();
                proceed
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap();
            }
            live_is_air(state)
        },
    )
    .unwrap_or_else(|failure| panic!("failed to start replay: {:#}", failure.error));
    waiting
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    assert!(worker.try_result().unwrap().is_none());

    // The session continues recording while the first replay is in progress.
    assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state("air")));
    let second = session.take_terrain_events(&mut observation).unwrap();
    let rejected = match SessionLightReplayWorker::start(
        &observation,
        starting,
        second,
        vec![SessionLightStep::BlockDrain { edits: 1 }],
        live_is_air,
    ) {
        Ok(_) => panic!("out-of-order event batch was accepted"),
        Err(rejected) => rejected,
    };
    assert_eq!(rejected.replay.sequence(), 0);
    release.send(()).unwrap();
    let replay = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Completed(replay) => replay,
        SessionLightReplayResult::Failed { error, .. } => panic!("replay failed: {error:#}"),
    };
    assert!(
        session
            .verify_terrain_light_replay(&observation, &replay)
            .is_err()
    );
    let mut worker = SessionLightReplayWorker::start(
        &observation,
        replay,
        rejected.batch,
        rejected.steps,
        live_is_air,
    )
    .unwrap_or_else(|failure| panic!("failed to continue replay: {:#}", failure.error));
    let replay = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Completed(replay) => replay,
        SessionLightReplayResult::Failed { error, .. } => panic!("replay failed: {error:#}"),
    };
    session
        .verify_terrain_light_replay(&observation, &replay)
        .unwrap();
    session
        .verify_terrain_light_stamp(&replay.stamp(&observation).unwrap())
        .unwrap();
}

#[test]
fn cancelled_or_failed_light_replay_returns_the_previous_revision_for_retry() {
    use crate::observed_terrain::{
        SessionLightReplay, SessionLightReplayResult, SessionLightReplayWorker, SessionLightStep,
    };

    let (terrain, engine) = live_edit_fixture(true);
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, initial) = session.begin_terrain_observation().unwrap();
    let replay = SessionLightReplay::new(&observation, initial, engine).unwrap();
    let original = Arc::clone(replay.world());
    assert!(session.set_block_for_postprocessing_test(
        glam::IVec3::new(8, 20, 8),
        BlockState {
            name: "minecraft:glass".into(),
            properties: BTreeMap::new()
        },
    ));
    let batch = session.take_terrain_events(&mut observation).unwrap();
    let (started, waiting) = std::sync::mpsc::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    let mut first_call = true;
    let mut worker = SessionLightReplayWorker::start(
        &observation,
        replay,
        batch,
        vec![SessionLightStep::BlockDrain { edits: 1 }],
        move |state| {
            if first_call {
                first_call = false;
                started.send(()).unwrap();
                proceed
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap();
            }
            live_is_air(state)
        },
    )
    .unwrap_or_else(|failure| panic!("failed to start replay: {:#}", failure.error));
    waiting
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    worker.cancel();
    release.send(()).unwrap();
    let (replay, batch, steps) = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Failed {
            replay,
            batch,
            steps,
            error,
        } => {
            assert!(error.to_string().contains("cancelled"));
            (replay, batch, steps)
        }
        SessionLightReplayResult::Completed(_) => panic!("cancelled replay was accepted"),
    };
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &original));
    let mut worker = SessionLightReplayWorker::start(&observation, replay, batch, steps, |_| None)
        .unwrap_or_else(|failure| panic!("failed to retry replay: {:#}", failure.error));
    let (replay, batch, steps) = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Failed {
            replay,
            batch,
            steps,
            ..
        } => (replay, batch, steps),
        SessionLightReplayResult::Completed(_) => panic!("unsupported replay was accepted"),
    };
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &original));
    let mut worker = SessionLightReplayWorker::start(&observation, replay, batch, steps, |_| {
        panic!("test light callback panic")
    })
    .unwrap_or_else(|failure| panic!("failed to retry replay: {:#}", failure.error));
    let (replay, batch, steps) = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Failed {
            replay,
            batch,
            steps,
            error,
        } => {
            assert!(error.to_string().contains("panicked"));
            (replay, batch, steps)
        }
        SessionLightReplayResult::Completed(_) => panic!("panicking replay was accepted"),
    };
    assert_eq!(replay.sequence(), 0);
    assert!(Arc::ptr_eq(replay.world(), &original));
    let mut worker =
        SessionLightReplayWorker::start(&observation, replay, batch, steps, live_is_air)
            .unwrap_or_else(|failure| panic!("failed to retry replay: {:#}", failure.error));
    let replay = match wait_for_light_replay(&mut worker) {
        SessionLightReplayResult::Completed(replay) => replay,
        SessionLightReplayResult::Failed { error, .. } => panic!("replay failed: {error:#}"),
    };
    session
        .verify_terrain_light_replay(&observation, &replay)
        .unwrap();
}

#[test]
fn saved_light_context_keeps_new_unlit_arrivals_and_rejects_unsafe_history() {
    let source = fixture(true);
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    let bounds = crate::loaded::BuildBounds {
        min_y: 0,
        max_y: 80,
    };
    let engine = QueuedGenerationLightEngine::from_saved_load_sequence(
        Arc::clone(&source.world),
        42,
        bounds,
        true,
        &[(center, SavedLightLoadOrder::SeparateDrains)],
        is_air,
        || Ok(()),
    )
    .unwrap();
    let mut terrain = source.clone();
    let world = Arc::make_mut(&mut terrain.world);
    let mut generated = world.chunks.remove(&center).unwrap().as_ref().clone();
    generated.position = east;
    generated.status = Some("minecraft:terrain".into());
    generated.block_light_correct = false;
    for section in generated.sections.values_mut() {
        let section = Arc::make_mut(section);
        section.block_light = None;
        section.sky_light = None;
    }
    world.chunks.insert(east, Arc::new(generated));
    let original = terrain.snapshot();
    let arrivals = BTreeSet::from([east]);
    assert!(engine.rebase_generation_terrain(&terrain).is_err());
    let (combined, rebound, context) = engine
        .rebase_with_saved_light_context(&terrain, &arrivals, || Ok(()))
        .unwrap();
    assert_eq!(context, BTreeSet::from([center]));
    assert!(Arc::ptr_eq(&terrain.world, &original));
    assert!(!terrain.world.chunks.contains_key(&center));
    assert!(combined.world.chunks.contains_key(&center));
    assert!(combined.world.chunks.contains_key(&east));
    assert!(rebound.is_feature_light_auxiliary(center));
    assert!(!rebound.is_feature_light_auxiliary(east));
    assert!(rebound.has_feature_light_context(context.iter().copied()));
    assert!(!rebound.has_feature_light_context([east]));
    assert!(!rebound.has_feature_light_context([center, center]));
    rebound.verify_terrain(&combined).unwrap();
    assert_same_light_engine(&engine, &rebound, -1..=1, -1..=1, -1..=5);
    assert!(
        engine
            .rebase_with_saved_light_context(&terrain, &BTreeSet::new(), || Ok(()))
            .is_err()
    );
    assert!(
        engine
            .rebase_with_saved_light_context(&terrain, &BTreeSet::from([center]), || Ok(()))
            .is_err()
    );
    let mut invalid = terrain.clone();
    let chunk = Arc::make_mut(
        Arc::make_mut(&mut invalid.world)
            .chunks
            .get_mut(&east)
            .unwrap(),
    );
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([1; LIGHT_BYTES]));
    assert!(
        engine
            .rebase_with_saved_light_context(&invalid, &arrivals, || Ok(()))
            .is_err()
    );
    let mut changed = combined.clone();
    let world = Arc::make_mut(&mut changed.world);
    let stone = world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: BTreeMap::new(),
    });
    assert!(world.set_block_id(8, 20, 8, stone).unwrap());
    assert!(
        engine
            .rebase_with_saved_light_context(&changed, &arrivals, || Ok(()))
            .is_err()
    );
    let mut tracker = engine.tracker().clone();
    tracker
        .apply_events(&[QueuedLightEvent::Retain {
            position: east,
            retain: true,
        }])
        .unwrap();
    let historical = QueuedGenerationLightEngine::new(
        &source,
        tracker,
        engine.registered_positions(),
        engine.sky_sources().clone(),
        true,
        is_air,
    )
    .unwrap();
    assert!(
        historical
            .rebase_with_saved_light_context(&terrain, &arrivals, || Ok(()))
            .is_err()
    );
    let mut checkpoints = 0;
    assert!(
        engine
            .rebase_with_saved_light_context(&terrain, &arrivals, || {
                checkpoints += 1;
                anyhow::ensure!(checkpoints < 2, "cancelled");
                Ok(())
            })
            .is_err()
    );
    assert!(Arc::ptr_eq(&terrain.world, &original));
}

#[test]
fn observed_light_rebind_checks_blocks_registries_and_pending_saved_layers() {
    let (terrain, engine) = live_edit_fixture(true);
    let source = terrain.world.as_ref();
    let mut reconstructed = World::new(&source.dimension);
    let states: Vec<_> = source.states().map(|(_, state)| state.clone()).collect();
    for state in states.into_iter().rev() {
        reconstructed.intern_state(state);
    }
    for &position in source.chunks.keys() {
        assert!(reconstructed.import_chunk(source, position).unwrap());
        let chunk = Arc::make_mut(reconstructed.chunks.get_mut(&position).unwrap());
        chunk.block_light_correct = false;
        for section in chunk.sections.values_mut() {
            let section = Arc::make_mut(section);
            section.block_light = None;
            section.sky_light = None;
        }
    }
    let mut rebuilt = terrain.clone();
    rebuilt.world = Arc::new(reconstructed);
    let rebound = engine.rebase_generation_terrain(&rebuilt).unwrap();
    rebound.verify_terrain(&rebuilt).unwrap();
    assert_eq!(
        rebound.tracker().active_chunks(),
        engine.tracker().active_chunks()
    );

    let mut changed = rebuilt.clone();
    let glass = Arc::make_mut(&mut changed.world).intern_state(BlockState {
        name: "minecraft:glass".into(),
        properties: BTreeMap::new(),
    });
    assert!(
        Arc::make_mut(&mut changed.world)
            .set_block_id(8, 20, 8, glass)
            .unwrap()
    );
    assert!(engine.rebase_generation_terrain(&changed).is_err());

    let mut changed_light = rebuilt.clone();
    let world = Arc::make_mut(&mut changed_light.world);
    let chunk = Arc::make_mut(world.chunks.get_mut(&ChunkPos { x: 0, z: 0 }).unwrap());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
        Some(Box::new([7; LIGHT_BYTES]));
    assert!(engine.rebase_generation_terrain(&changed_light).is_err());

    // Sharing section pointers must not hide a different block-ID registry.
    let mut reordered = World::new(&source.dimension);
    let states: Vec<_> = source.states().map(|(_, state)| state.clone()).collect();
    for state in states.into_iter().rev() {
        reordered.intern_state(state);
    }
    reordered.chunks = source.chunks.clone();
    let mut invalid = terrain.clone();
    invalid.world = Arc::new(reordered);
    assert!(engine.rebase_generation_terrain(&invalid).is_err());

    // Unobserved distant terrain is allowed only if no saved light is waiting there.
    let far = ChunkPos { x: 20, z: 20 };
    let mut expanded = rebuilt.clone();
    let world = Arc::make_mut(&mut expanded.world);
    let mut far_chunk = world.chunks[&ChunkPos { x: 0, z: 0 }].as_ref().clone();
    far_chunk.position = far;
    world.chunks.insert(far, Arc::new(far_chunk));
    engine.rebase_generation_terrain(&expanded).unwrap();
    let mut tracker = engine.tracker().clone();
    tracker.cover_chunk_halo(far).unwrap();
    tracker
        .apply_events(&[
            QueuedLightEvent::Retain {
                position: far,
                retain: true,
            },
            QueuedLightEvent::Queue {
                channel: LightChannel::Block,
                position: far,
                section_y: 0,
                bytes: Some(Arc::new([3; LIGHT_BYTES])),
            },
        ])
        .unwrap();
    let tracked = QueuedGenerationLightEngine::new(
        &terrain,
        tracker,
        engine.registered_positions(),
        engine.sky_sources().clone(),
        true,
        live_is_air,
    )
    .unwrap();
    assert!(tracked.rebase_generation_terrain(&expanded).is_err());
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn observed_live_edits_match_java_for_ordered_drains() {
    let output = run_java_oracle(
        "ObservedLiveLightOracle",
        &[
            (
                "QueuedSectionLightOracle.java",
                include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
            ),
            (
                "SavedLiveLightOracle.java",
                include_str!("../../../world/tests/java/SavedLiveLightOracle.java"),
            ),
            (
                "ObservedLiveLightOracle.java",
                include_str!("../../tests/java/ObservedLiveLightOracle.java"),
            ),
        ],
        None,
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    for has_sky in [true, false] {
        let (mut terrain, mut engine) = live_edit_fixture(has_sky);
        let name = if has_sky { "sky_" } else { "block_" };
        compare_capture(&mut lines, &format!("{name}0"), engine.tracker());
        let state = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let air = state("air");
        let glass = state("glass");
        let stone = state("stone");
        let torch = state("torch");
        let wall_torch = BlockState {
            name: "minecraft:wall_torch".into(),
            properties: BTreeMap::from([("facing".into(), "east".into())]),
        };
        let soul_torch = state("soul_torch");
        let unlit_redstone_torch = BlockState {
            name: "minecraft:redstone_torch".into(),
            properties: BTreeMap::from([("lit".into(), "false".into())]),
        };
        let unlit_lamp = BlockState {
            name: "minecraft:redstone_lamp".into(),
            properties: BTreeMap::from([("lit".into(), "false".into())]),
        };
        let lit_lamp = BlockState {
            name: "minecraft:redstone_lamp".into(),
            properties: BTreeMap::from([("lit".into(), "true".into())]),
        };
        let berries = BlockState {
            name: "minecraft:cave_vines_plant".into(),
            properties: BTreeMap::from([("berries".into(), "true".into())]),
        };
        let batches = [
            vec![glass.clone()],
            vec![air.clone()],
            vec![berries.clone()],
            vec![air.clone()],
            vec![stone.clone()],
            vec![air.clone()],
            vec![
                glass.clone(),
                air.clone(),
                stone,
                berries,
                air.clone(),
                glass,
            ],
            vec![air.clone()],
            vec![torch],
            vec![wall_torch],
            vec![soul_torch],
            vec![unlit_redstone_torch],
            vec![air.clone()],
            vec![unlit_lamp.clone()],
            vec![lit_lamp],
            vec![unlit_lamp],
            vec![air],
        ];
        for (index, batch) in batches.into_iter().enumerate() {
            let edits: Vec<_> = batch
                .into_iter()
                .map(|state| mutate_live(&mut terrain, [8, 20, 8], state))
                .collect();
            if has_sky {
                engine
                    .apply_observed_world_edits(&terrain.world, &edits, live_is_air)
                    .unwrap();
            } else {
                engine
                    .apply_observed_edits(&terrain, &edits, live_is_air)
                    .unwrap();
            }
            engine.verify_terrain(&terrain).unwrap();
            compare_capture(
                &mut lines,
                &format!("{name}{}", index + 1),
                engine.tracker(),
            );
        }
    }
    assert!(lines.next().is_none());
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25"]
fn session_recorded_edits_replay_into_java_compared_light_engine() {
    let output = run_java_oracle(
        "ObservedLiveLightOracle",
        &[
            (
                "QueuedSectionLightOracle.java",
                include_str!("../../../world/tests/java/QueuedSectionLightOracle.java"),
            ),
            (
                "SavedLiveLightOracle.java",
                include_str!("../../../world/tests/java/SavedLiveLightOracle.java"),
            ),
            (
                "ObservedLiveLightOracle.java",
                include_str!("../../tests/java/ObservedLiveLightOracle.java"),
            ),
        ],
        None,
    );
    let mut lines = output
        .lines()
        .filter(|line| line.starts_with("H ") || line.starts_with("L "))
        .peekable();
    let (terrain, engine) = live_edit_fixture(true);
    let player = crate::PlayerState {
        position: glam::Vec3::new(8.5, 2.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: crate::PlayerPose::Standing,
    };
    let mut session = crate::loaded::LoadedSession::new(
        terrain.world.as_ref().clone(),
        glam::IVec3::ZERO,
        crate::loaded::BuildBounds {
            min_y: 0,
            max_y: 32,
        },
        player,
    )
    .unwrap();
    let (mut observation, shadow) = session.begin_terrain_observation().unwrap();
    let mut replay =
        crate::observed_terrain::SessionLightReplay::new(&observation, shadow, engine).unwrap();
    compare_capture(&mut lines, "sky_0", replay.engine().tracker());
    for (index, name) in ["glass", "air"].into_iter().enumerate() {
        let state = BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        assert!(session.set_block_for_postprocessing_test(glam::IVec3::new(8, 20, 8), state));
        let batch = session.take_terrain_events(&mut observation).unwrap();
        assert_eq!(batch.events().len(), 1);
        // This test explicitly chooses the same one-write drain boundaries as
        // the Java oracle; the session event log does not infer those boundaries.
        let mut worker = crate::observed_terrain::SessionLightReplayWorker::start(
            &observation,
            replay,
            batch,
            vec![crate::observed_terrain::SessionLightStep::BlockDrain { edits: 1 }],
            live_is_air,
        )
        .unwrap_or_else(|failure| panic!("failed to start replay: {:#}", failure.error));
        replay = match wait_for_light_replay(&mut worker) {
            crate::observed_terrain::SessionLightReplayResult::Completed(replay) => replay,
            crate::observed_terrain::SessionLightReplayResult::Failed { error, .. } => {
                panic!("replay failed: {error:#}")
            }
        };
        session
            .verify_terrain_light_replay(&observation, &replay)
            .unwrap();
        compare_capture(
            &mut lines,
            &format!("sky_{}", index + 1),
            replay.engine().tracker(),
        );
    }
    session.end_terrain_observation(&observation).unwrap();
}
