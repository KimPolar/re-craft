use super::*;
use native_core::postprocessing::PostProcessing;
use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};

struct Tags;
impl ResourceProvider for Tags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            Ok(Some(br#"{"values":["minecraft:stone","minecraft:oak_planks","minecraft:stone_slab","minecraft:stone_brick_wall","minecraft:oak_fence"]}"#.to_vec()))
        } else {
            Ok(None)
        }
    }
}

fn support(index: usize) -> BlockState {
    let (name, properties) = match index {
        0 => ("stone", BTreeMap::new()),
        1 => ("air", BTreeMap::new()),
        2 => ("oak_planks", BTreeMap::new()),
        3 | 4 => (
            "stone_slab",
            BTreeMap::from([
                (
                    "type".into(),
                    if index == 3 { "bottom" } else { "double" }.into(),
                ),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        5 => (
            "stone_brick_wall",
            BTreeMap::from([
                ("north".into(), "none".into()),
                ("east".into(), "none".into()),
                ("south".into(), "none".into()),
                ("west".into(), "none".into()),
                ("up".into(), "true".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        6 => (
            "oak_fence",
            BTreeMap::from([
                ("north".into(), "false".into()),
                ("east".into(), "false".into()),
                ("south".into(), "false".into()),
                ("west".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        7 => (
            "stone_slab",
            BTreeMap::from([
                ("type".into(), "top".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        8 | 22 => (
            if index == 8 {
                "glass_pane"
            } else {
                "iron_bars"
            },
            ["north", "east", "south", "west", "waterlogged"]
                .into_iter()
                .map(|key| (key.into(), "false".into()))
                .collect(),
        ),
        9 | 10 => (
            "oak_stairs",
            BTreeMap::from([
                ("facing".into(), "north".into()),
                (
                    "half".into(),
                    if index == 9 { "bottom" } else { "top" }.into(),
                ),
                ("shape".into(), "straight".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        11 => (
            "oak_leaves",
            BTreeMap::from([
                ("distance".into(), "7".into()),
                ("persistent".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        12 => ("soul_sand", BTreeMap::new()),
        13 => (
            "farmland",
            BTreeMap::from([("moisture".into(), "0".into())]),
        ),
        14 => ("dirt_path", BTreeMap::new()),
        15 => (
            "oak_trapdoor",
            BTreeMap::from([
                ("facing".into(), "north".into()),
                ("half".into(), "bottom".into()),
                ("open".into(), "false".into()),
                ("powered".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        16 | 17 => (
            "iron_chain",
            BTreeMap::from([
                ("axis".into(), if index == 16 { "y" } else { "x" }.into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        18 | 19 => (
            if index == 18 {
                "lantern"
            } else {
                "soul_lantern"
            },
            BTreeMap::from([
                (
                    "hanging".into(),
                    if index == 18 { "false" } else { "true" }.into(),
                ),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        20 => ("water", BTreeMap::from([("level".into(), "0".into())])),
        21 => (
            "stone_brick_wall",
            BTreeMap::from([
                ("north".into(), "none".into()),
                ("east".into(), "none".into()),
                ("south".into(), "none".into()),
                ("west".into(), "none".into()),
                ("up".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        23 => ("unknown_support", BTreeMap::new()),
        _ => panic!("invalid support"),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn torch_case(name: &str, facing: &str, support_index: usize) -> Result<String> {
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let floor = matches!(name, "torch" | "soul_torch");
    let torch = BlockState {
        name: format!("minecraft:{name}"),
        properties: if floor {
            BTreeMap::new()
        } else {
            BTreeMap::from([("facing".into(), facing.into())])
        },
    };
    let direction = if floor {
        ensure!(facing == "up", "invalid floor torch fixture");
        [0, -1, 0]
    } else {
        let facing = wall_torch_facing(&torch).context("invalid fixture facing")?;
        [-facing[0], -facing[1], -facing[2]]
    };
    let support = support(support_index);
    let world = Arc::make_mut(&mut stage.world);
    let stone = world.block_id(0, 0, 0).context("stone missing")?;
    Arc::make_mut(
        Arc::make_mut(world.chunks.get_mut(&chunk).context("chunk missing")?)
            .sections
            .get_mut(&0)
            .context("section missing")?,
    )
    .blocks
    .as_mut()
    .context("block states missing")?
    .fill(stone);
    let torch_id = world.intern_state(torch.clone());
    let support_id = world.intern_state(support);
    world.set_block_id(8, 8, 8, torch_id).unwrap();
    world
        .set_block_id(
            8 + direction[0],
            8 + direction[1],
            8 + direction[2],
            support_id,
        )
        .unwrap();
    stage.source = Arc::clone(&stage.world);
    let source = Arc::clone(&stage.source);
    stage
        .heightmaps
        .insert(chunk, super::tests::fixture_maps(16));
    let registry = [
        "air",
        "void_air",
        "stone",
        "oak_planks",
        "stone_slab",
        "stone_brick_wall",
        "oak_fence",
        "wall_torch",
        "soul_wall_torch",
        "torch",
        "soul_torch",
        "glass_pane",
        "iron_bars",
        "oak_stairs",
        "oak_leaves",
        "soul_sand",
        "farmland",
        "dirt_path",
        "oak_trapdoor",
        "iron_chain",
        "lantern",
        "soul_lantern",
        "water",
        "unknown_support",
    ]
    .into_iter()
    .map(|id| format!("minecraft:{id}"))
    .collect();
    stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Tags, &registry)?));
    let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
    marks.mark(8, 8, 8);
    stage.region.tasks.insert(
        chunk,
        crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), chunk),
    );
    while !stage.poll(chunk, 1)? {}
    let result = stage.finish()?;
    let actual = result
        .world
        .block(8, 8, 8)
        .context("torch result missing")?;
    let removed = actual.name == "minecraft:air";
    ensure!(
        *source.block(8, 8, 8).context("source torch missing")? == torch,
        "source changed"
    );
    ensure!(
        result.edits.len() == usize::from(removed),
        "unexpected edit count"
    );
    ensure!(
        result.light_checks.len() == usize::from(removed),
        "torch light change was not queued"
    );
    Ok(format!(
        "minecraft:{name} {facing} {support_index} {} {} {}",
        actual.name,
        usize::from(removed),
        if removed { 276 } else { -1 }
    ))
}

#[test]
fn marked_wall_torch_removes_only_unsupported_states() -> Result<()> {
    assert_eq!(
        torch_case("wall_torch", "west", 2)?,
        "minecraft:wall_torch west 2 minecraft:wall_torch 0 -1"
    );
    assert_eq!(
        torch_case("wall_torch", "west", 1)?,
        "minecraft:wall_torch west 1 minecraft:air 1 276"
    );
    assert!(torch_case("wall_torch", "west", 23).is_err());
    let invalid = BlockState {
        name: "minecraft:wall_torch".into(),
        properties: BTreeMap::from([("facing".into(), "up".into())]),
    };
    assert!(supported_postprocessing_block(&invalid).is_err());
    Ok(())
}

#[test]
fn marked_floor_torch_checks_center_support_and_light() -> Result<()> {
    for name in ["torch", "soul_torch"] {
        for (support, removed) in [
            (0, false),
            (1, true),
            (3, true),
            (5, false),
            (6, false),
            (21, true),
        ] {
            let result = torch_case(name, "up", support)?;
            let expected_name = if removed { "air" } else { name };
            assert_eq!(
                result,
                format!(
                    "minecraft:{name} up {support} minecraft:{expected_name} {} {}",
                    usize::from(removed),
                    if removed { 276 } else { -1 }
                )
            );
        }
        assert!(torch_case(name, "up", 23).is_err());
    }
    let invalid = BlockState {
        name: "minecraft:torch".into(),
        properties: BTreeMap::from([("facing".into(), "up".into())]),
    };
    assert!(supported_postprocessing_block(&invalid).is_err());
    Ok(())
}

#[test]
fn floor_torch_rejects_invalid_or_unregistered_support() -> Result<()> {
    let registry = [
        "stone",
        "air",
        "oak_planks",
        "stone_slab",
        "stone_brick_wall",
        "oak_fence",
    ]
    .into_iter()
    .map(|name| format!("minecraft:{name}"))
    .collect();
    let tags = HeightmapTags::load(&mut Tags, &registry)?;
    let mut malformed = support(0);
    malformed
        .properties
        .insert("unexpected".into(), "true".into());
    assert!(floor_torch_support(&malformed, Some(&tags)).is_err());
    let mut unknown = support(7);
    unknown.name = "minecraft:future_slab".into();
    assert!(floor_torch_support(&unknown, Some(&tags)).is_err());
    unknown.name = "minecraft:future_log".into();
    unknown.properties = BTreeMap::from([("axis".into(), "y".into())]);
    assert!(floor_torch_support(&unknown, Some(&tags)).is_err());
    assert!(floor_torch_support(&support(7), None).is_err());
    let mut farmland = support(13);
    farmland.properties.insert("moisture".into(), "8".into());
    assert!(floor_torch_support(&farmland, Some(&tags)).is_err());
    Ok(())
}

#[test]
fn last_torch_removal_records_section_and_light_changes() -> Result<()> {
    for name in ["torch", "soul_torch", "wall_torch", "soul_wall_torch"] {
        let (mut stage, _, chunk) = super::tests::fixture(false);
        let registry = [
            "stone",
            "air",
            "oak_planks",
            "stone_slab",
            "stone_brick_wall",
            "oak_fence",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Tags, &registry)?));
        let world = Arc::make_mut(&mut stage.world);
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).context("chunk missing")?)
                .sections
                .get_mut(&0)
                .context("section missing")?,
        )
        .blocks
        .as_mut()
        .context("block states missing")?
        .fill(air);
        let torch = world.intern_state(BlockState {
            name: format!("minecraft:{name}"),
            properties: if name.contains("wall") {
                BTreeMap::from([("facing".into(), "east".into())])
            } else {
                BTreeMap::new()
            },
        });
        world.set_block_id(8, 8, 8, torch)?;
        stage.source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
        marks.mark(8, 8, 8);
        stage.region.tasks.insert(
            chunk,
            crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), chunk),
        );
        let before = Arc::clone(&stage.world);
        stage.try_poll(chunk, 1)?;
        assert_eq!(
            stage.world.block(8, 8, 8).unwrap().name,
            "minecraft:air",
            "{name}"
        );
        assert_eq!(
            before.block(8, 8, 8).unwrap().name,
            format!("minecraft:{name}")
        );
        assert_eq!(stage.light_section_statuses, [(chunk, 0, false)], "{name}");
        assert_eq!(
            stage.light_checks,
            [BlockPosition { x: 8, y: 8, z: 8 }],
            "{name}"
        );
        assert!(
            stage
                .drain_recorded_light(
                    VisibleLightSnapshot::new(true, false),
                    &BTreeSet::new(),
                    &BTreeMap::new(),
                )
                .is_err(),
            "{name}"
        );
        assert!(stage.light_checkpoint.is_none(), "{name}");
    }
    Ok(())
}

pub(super) fn visible_light_rows(
    light: &VisibleLightSnapshot,
    queued: Option<&native_world::generation_light::QueuedSectionLightTracker>,
    stage: &str,
    sky: bool,
) -> Vec<String> {
    use std::fmt::Write;
    let mut rows = vec![format!("H {stage}")];
    for channel in if sky { &['B', 'S'][..] } else { &['B'][..] } {
        for x in -2..=2 {
            for z in -2..=2 {
                let column = light.complete_column(ChunkPos { x, z }).unwrap();
                let layers = if *channel == 'B' {
                    column.block_layers()
                } else {
                    column.sky_layers()
                };
                for y in -1..=1 {
                    for source in ['V', 'D'] {
                        let bytes = if source == 'D' {
                            if let Some(queued) = queued {
                                let channel = if *channel == 'B' {
                                    native_world::generation_light::LightChannel::Block
                                } else {
                                    native_world::generation_light::LightChannel::Sky
                                };
                                queued
                                    .data_layer(channel, ChunkPos { x, z }, y)
                                    .unwrap()
                                    .map(|layer| Arc::clone(layer.bytes()))
                            } else {
                                layers.get(&y).cloned()
                            }
                        } else {
                            layers.get(&y).cloned()
                        };
                        let mut row = format!("L {source} {channel} {x} {y} {z} ");
                        if let Some(bytes) = bytes {
                            for byte in bytes.iter() {
                                write!(row, "{byte:02x}").unwrap();
                            }
                        } else {
                            row.push('-');
                        }
                        rows.push(row);
                    }
                }
            }
        }
    }
    rows
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn last_torch_section_light_and_saved_queue_match_java() -> Result<()> {
    use super::super::{CarvedTerrainWorld, MaterializedTerrain, QueuedGenerationLightEngine};
    use native_world::{
        block_light::LightBounds,
        generation_light::{LightChannel, QueuedLightEvent, QueuedSectionLightTracker},
        loaded::{BLOCK_COUNT, Chunk, LIGHT_BYTES, Section},
    };
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let block_registry = resources.vanilla_generated_block_registry()?;
    let center = ChunkPos { x: 0, z: 0 };
    let position = BlockPosition { x: 8, y: 8, z: 8 };
    for sky in [false, true] {
        for saved in [false, true] {
            let mut args = Vec::new();
            if !sky {
                args.push("no-sky");
            }
            if saved {
                args.push("saved");
            }
            let java = super::tests::java_results_with_args(
                "GeneratedTorchSectionLightOracle",
                include_str!("../../tests/java/GeneratedTorchSectionLightOracle.java"),
                &args,
            );
            let (mut original, _, _) = super::tests::fixture(false);
            let mut world = World::new("minecraft:overworld");
            let air = world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            });
            let torch = world.intern_state(BlockState {
                name: "minecraft:torch".into(),
                properties: BTreeMap::new(),
            });
            for x in -3..=3 {
                for z in -3..=3 {
                    let chunk = ChunkPos { x, z };
                    world.chunks.insert(
                        chunk,
                        Arc::new(Chunk {
                            position: chunk,
                            status: Some("minecraft:full".into()),
                            block_light_correct: true,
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
                }
            }
            world.set_block_id(8, 8, 8, torch)?;
            original.world = Arc::new(world);
            original.source = Arc::clone(&original.world);
            let registry = [
                "stone",
                "air",
                "oak_planks",
                "stone_slab",
                "stone_brick_wall",
                "oak_fence",
            ]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
            original.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Tags, &registry)?));
            let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
            marks.mark(8, 8, 8);
            original.region.tasks.insert(
                center,
                crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), center),
            );
            let bounds = LightBounds::new(0, 16).unwrap();
            let mut sources = BTreeMap::new();
            if sky {
                for &chunk in original.world.chunks.keys() {
                    let heights = native_world::sky_light::generated_chunk_sky_sources(
                        &original.world,
                        bounds,
                        chunk,
                    )
                    .context("initial sky sources unavailable")?;
                    sources.insert(chunk, Arc::from(heights));
                }
            }
            let covered = (-3..=3).flat_map(|x| (-3..=3).map(move |z| ChunkPos { x, z }));
            let mut tracker = QueuedSectionLightTracker::fresh(true, sky, covered).unwrap();
            let mut events = Vec::new();
            if saved {
                events.push(QueuedLightEvent::Retain {
                    position: center,
                    retain: true,
                });
                let mut block = [0; LIGHT_BYTES];
                let mut sky_data = [0; LIGHT_BYTES];
                for index in 0..LIGHT_BYTES {
                    block[index] = (index as u8).wrapping_mul(17).wrapping_add(41);
                    sky_data[index] = (index as u8).wrapping_mul(29).wrapping_add(7);
                }
                events.push(QueuedLightEvent::Queue {
                    channel: LightChannel::Block,
                    position: center,
                    section_y: 0,
                    bytes: Some(Arc::new(block)),
                });
                if sky {
                    events.push(QueuedLightEvent::Queue {
                        channel: LightChannel::Sky,
                        position: center,
                        section_y: 0,
                        bytes: Some(Arc::new(sky_data)),
                    });
                }
            }
            events.push(QueuedLightEvent::SectionStatus {
                position: center,
                section_y: 0,
                nonempty: true,
            });
            tracker
                .apply_events(&events)
                .context("initial section registration failed")?;
            tracker
                .propagate_chunk(&original.world, bounds, center, &sources)
                .context("initial torch light propagation failed")?;
            let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
                world: (*original.world).clone(),
                position: center,
                seed: 42,
                min_y: 0,
                height: 16,
                postprocessing: vec![false; BLOCK_COUNT].into(),
                noise_postprocessing: None,
                surface_postprocessing: None,
                carver_postprocessing: None,
            });
            original.source = terrain.snapshot();
            original.world = terrain.snapshot();
            let registered = original.world.chunks.clone();
            let engine = QueuedGenerationLightEngine::new_with_registry(
                &terrain,
                tracker.clone(),
                registered.keys().copied(),
                sources.clone(),
                sky,
                &block_registry,
            )?;
            for &queue in if saved {
                &[true][..]
            } else {
                &[false, true][..]
            } {
                let context = super::super::PostprocessingSectionLightContext {
                    registered: &registered,
                    data_sections: tracker.data_sections(),
                    queued: queue.then_some(&tracker),
                };
                let mut stage = original.clone();
                let mut rows =
                    visible_light_rows(tracker.snapshot(), Some(&tracker), "before", sky);
                stage.try_poll(center, 1)?;
                assert_eq!(stage.light_section_statuses, [(center, 0, false)]);
                if queue {
                    assert!(terrain.drain_captured_postprocessing_light(
                        &mut stage,
                        &engine,
                        &block_registry,
                    )?);
                    let mut completed_stage = stage.clone();
                    while !completed_stage.completed.contains(&center) {
                        completed_stage.poll(center, 64)?;
                    }
                    let completed = completed_stage.finish()?;
                    let continued = terrain.captured_postprocessed_observed_light_engine(
                        &completed,
                        &engine,
                        &block_registry,
                    )?;
                    let checkpoint = stage.light_checkpoint.as_ref().unwrap();
                    assert!(continued.tracker() == checkpoint.queued.as_deref().unwrap());
                    assert_eq!(continued.sky_sources(), &checkpoint.sky_sources);
                    continued.verify_world(&completed.world)?;
                    let preview = terrain.captured_postprocessed_light_snapshot(
                        &completed,
                        &engine,
                        &block_registry,
                        [center],
                    )?;
                    assert_eq!(
                        preview.same_complete_column(
                            &stage.light_checkpoint.as_ref().unwrap().visible,
                            center,
                        ),
                        Some(true),
                    );
                } else {
                    assert!(stage.drain_recorded_light_with_sections(
                        tracker.snapshot().clone(),
                        tracker.active_chunks(),
                        &sources,
                        Some(context),
                    )?);
                }
                rows.extend(visible_light_rows(
                    &stage.light_checkpoint.as_ref().unwrap().visible,
                    stage.light_checkpoint.as_ref().unwrap().queued.as_deref(),
                    "after",
                    sky,
                ));
                for (name, nonempty, check, label) in [
                    ("glass", true, false, "glass"),
                    ("air", false, false, "empty"),
                    ("torch", true, true, "torch"),
                ] {
                    let before = stage.light_checkpoint.as_ref().unwrap().visible.clone();
                    let world = Arc::make_mut(&mut stage.world);
                    let next = world.intern_state(BlockState {
                        name: format!("minecraft:{name}"),
                        properties: BTreeMap::new(),
                    });
                    world.set_block_id(position.x, position.y, position.z, next)?;
                    stage.light_section_statuses.push((center, 0, nonempty));
                    if check {
                        stage.light_checks.push(position);
                    }
                    if queue {
                        assert!(terrain.drain_captured_postprocessing_light(
                            &mut stage,
                            &engine,
                            &block_registry,
                        )?);
                    } else {
                        assert!(stage.drain_recorded_light_with_sections(
                            before,
                            tracker.active_chunks(),
                            &sources,
                            Some(context),
                        )?);
                    }
                    rows.extend(visible_light_rows(
                        &stage.light_checkpoint.as_ref().unwrap().visible,
                        stage.light_checkpoint.as_ref().unwrap().queued.as_deref(),
                        label,
                        sky,
                    ));
                }
                for (label, edits) in [
                    ("water", vec![("water", None, true)]),
                    ("dry", vec![("air", Some(false), true)]),
                    ("lava", vec![("lava", Some(true), true)]),
                    (
                        "batched_water",
                        vec![("air", Some(false), true), ("water", Some(true), true)],
                    ),
                    (
                        "batched_glass",
                        vec![("air", Some(false), true), ("glass", Some(true), false)],
                    ),
                ] {
                    let before = stage.light_checkpoint.as_ref().unwrap().visible.clone();
                    for (name, status, check) in edits {
                        let world = Arc::make_mut(&mut stage.world);
                        let next = world.intern_state(BlockState {
                            name: format!("minecraft:{name}"),
                            properties: match name {
                                "water" => BTreeMap::from([("level".into(), "1".into())]),
                                "lava" => BTreeMap::from([("level".into(), "0".into())]),
                                _ => BTreeMap::new(),
                            },
                        });
                        world.set_block_id(position.x, position.y, position.z, next)?;
                        if let Some(nonempty) = status {
                            stage.light_section_statuses.push((center, 0, nonempty));
                        }
                        if check {
                            stage.light_checks.push(position);
                        }
                    }
                    if queue {
                        assert!(terrain.drain_captured_postprocessing_light(
                            &mut stage,
                            &engine,
                            &block_registry,
                        )?);
                    } else {
                        assert!(stage.drain_recorded_light_with_sections(
                            before,
                            tracker.active_chunks(),
                            &sources,
                            Some(context),
                        )?);
                    }
                    rows.extend(visible_light_rows(
                        &stage.light_checkpoint.as_ref().unwrap().visible,
                        stage.light_checkpoint.as_ref().unwrap().queued.as_deref(),
                        label,
                        sky,
                    ));
                }
                assert_eq!(rows.len(), java.len());
                for (index, (actual, expected)) in rows.iter().zip(&java).enumerate() {
                    assert!(
                        actual == expected,
                        "sky={sky} saved={saved} queue={queue} row={index}: {} != {}",
                        &actual[..actual.len().min(80)],
                        &expected[..expected.len().min(80)],
                    );
                }
                if queue {
                    let checkpoint = stage.light_checkpoint.as_ref().unwrap().clone();
                    let mut changed = tracker.clone();
                    changed
                        .apply_events(&[QueuedLightEvent::Queue {
                            channel: LightChannel::Block,
                            position: center,
                            section_y: 3,
                            bytes: Some(Arc::new([0x42; LIGHT_BYTES])),
                        }])
                        .context("cannot update saved queue")?;
                    let stale = super::super::PostprocessingSectionLightContext {
                        registered: &registered,
                        data_sections: changed.data_sections(),
                        queued: Some(&changed),
                    };
                    stage.light_checks.push(position);
                    let error = stage
                        .drain_recorded_light_with_sections(
                            checkpoint.visible.clone(),
                            tracker.active_chunks(),
                            &sources,
                            Some(stale),
                        )
                        .unwrap_err();
                    assert!(format!("{error:#}").contains("light history changed"));
                    assert_eq!(
                        stage.light_checkpoint.as_ref().unwrap().drained_checks,
                        checkpoint.drained_checks
                    );
                    assert!(stage.light_checkpoint.as_ref().unwrap().visible == checkpoint.visible);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_floor_torch_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
        &["floor"],
    );
    let mut expected = Vec::new();
    for name in ["torch", "soul_torch"] {
        for support in 0..23 {
            expected.push(torch_case(name, "up", support)?);
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn floor_torch_center_support_matches_java_states() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
        &["center"],
    );
    let registry = actual
        .iter()
        .map(|line| {
            line.split('\t')
                .nth(1)
                .context("support block missing")
                .map(str::to_owned)
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let tags = HeightmapTags::load(&mut Tags, &registry)?;
    for line in &actual {
        let fields: Vec<_> = line.split('\t').collect();
        ensure!(
            fields.len() == 4 && fields[0] == "SUPPORT",
            "invalid support result"
        );
        let state = BlockState {
            name: fields[1].into(),
            properties: serde_json::from_str(fields[2])?,
        };
        assert_eq!(
            floor_torch_support(&state, Some(&tags))?,
            fields[3].parse::<bool>()?,
            "{state:?}"
        );
    }
    assert!(actual.len() >= 20_000, "missing Java support states");
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_wall_torch_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
    );
    let mut expected = Vec::new();
    for name in ["wall_torch", "soul_wall_torch"] {
        for facing in ["north", "south", "west", "east"] {
            for support in 0..7 {
                expected.push(torch_case(name, facing, support)?);
            }
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
