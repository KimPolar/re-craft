use super::*;

use native_core::{postprocessing::PostProcessing, random::DecorationRandom};
use native_resources::{
    feature_order::FeatureSchedule,
    heightmap_tags::HeightmapTags,
    ore_feature::{OreBlockTags, OreVeinWorld},
    packs::{ResourceId, ResourceProvider},
};
use native_world::{
    block_light::LightBounds,
    generation_light::{LightChannel, QueuedLightEvent, QueuedSectionLightTracker},
    loaded::{BLOCK_COUNT, Chunk, LIGHT_BYTES, Section},
};

use super::super::{CarvedTerrainWorld, MaterializedTerrain, QueuedGenerationLightEngine};
use super::super::{
    chunk_ticks::{ChunkTicks, ConvertedChunkTicks},
    postprocessing::{ConvertedChunkPostprocessing, PostprocessingTask},
};

const TARGET: [i32; 3] = [16, 8, 8];

#[cfg(target_os = "windows")]
fn assert_trace_matches(rust: &[String], java: &[String], case: &str) {
    assert_eq!(rust.len(), java.len(), "{case}: row count differs");
    if let Some(index) = rust.iter().zip(java).position(|(a, b)| a != b) {
        assert_eq!(rust[index], java[index], "{case}: row {index}");
    }
}

struct FeatureData;

impl ResourceProvider for FeatureData {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path == "data/minecraft/worldgen/biome/plains.json" {
            return Ok(Some(serde_json::to_vec(&serde_json::json!({
                "features": [[{
                    "feature": {
                        "type": "minecraft:simple_block",
                        "to_place": {"id": "minecraft:brown_mushroom"}
                    },
                    "placement": [{"type": "minecraft:offset", "x": 16, "y": 8, "z": 8}]
                }]]
            }))?));
        }
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            return Ok(Some(
                br#"{"values":["minecraft:stone","minecraft:diamond_ore","minecraft:glass"]}"#
                    .to_vec(),
            ));
        }
        if matches!(
            path,
            "data/minecraft/tags/block/overrides_mushroom_light_requirement.json"
                | "data/minecraft/tags/block/unstable_bottom_center.json"
        ) {
            return Ok(Some(br#"{"values":[]}"#.to_vec()));
        }
        Ok(None)
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        ensure!(folder == "worldgen/biome", "unexpected registry");
        Ok(vec![ResourceId::parse("minecraft:plains")?])
    }
}

fn registry() -> BTreeSet<String> {
    [
        "air",
        "cave_air",
        "void_air",
        "stone",
        "diamond_ore",
        "torch",
        "glass",
        "brown_mushroom",
        "red_mushroom",
    ]
    .into_iter()
    .map(|name| format!("minecraft:{name}"))
    .collect()
}

fn classify(state: &BlockState) -> Option<(bool, bool)> {
    if !state.properties.is_empty() {
        return None;
    }
    match state.name.as_str() {
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" => Some((true, false)),
        "minecraft:stone"
        | "minecraft:diamond_ore"
        | "minecraft:torch"
        | "minecraft:glass"
        | "minecraft:brown_mushroom"
        | "minecraft:red_mushroom" => Some((false, false)),
        _ => None,
    }
}

fn fixture(
    sky: bool,
    saved: bool,
    keep_center_nonempty: bool,
    east_support: bool,
) -> Result<(
    CarvedTerrainWorld,
    GeneratedPostprocessing,
    QueuedGenerationLightEngine,
)> {
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    let mut world = World::new("minecraft:overworld");
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    let torch = world.intern_state(BlockState {
        name: "minecraft:torch".into(),
        properties: BTreeMap::new(),
    });
    let stone = world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: BTreeMap::new(),
    });
    for x in -3..=3 {
        for z in -3..=3 {
            let pos = ChunkPos { x, z };
            world.chunks.insert(
                pos,
                Arc::new(Chunk {
                    position: pos,
                    status: Some(
                        if pos == center || pos == east {
                            "minecraft:full"
                        } else {
                            "minecraft:features"
                        }
                        .into(),
                    ),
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
    world.set_block_id(15, 8, 8, torch)?;
    if east_support {
        world.set_block_id(16, 7, 8, stone)?;
    }
    if keep_center_nonempty {
        world.set_block_id(0, 0, 0, stone)?;
    }
    let terrain = CarvedTerrainWorld::new(MaterializedTerrain {
        world,
        position: center,
        seed: 42,
        min_y: 0,
        height: 16,
        postprocessing: vec![false; BLOCK_COUNT].into(),
        noise_postprocessing: None,
        surface_postprocessing: None,
        carver_postprocessing: None,
    });
    let (mut stage, _, _) = super::tests::fixture(false);
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(
        &mut FeatureData,
        &registry(),
    )?));
    let mut maps = super::tests::fixture_maps(0);
    let mut heights = [[0; 256]; 4];
    heights[0][15 + 8 * 16] = 9;
    if keep_center_nonempty {
        for map in &mut heights {
            map[0] = 1;
        }
    }
    maps.replace_first_available(&heights)?;
    stage.heightmaps.insert(center, maps);
    let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
    marks.mark(15, 8, 8);
    stage.region.tasks.insert(
        center,
        super::super::postprocessing::PostprocessingTask::new(Arc::new(marks), center),
    );
    let mut east_maps = super::tests::fixture_maps(0);
    let mut east_heights = [[0; 256]; 4];
    if east_support {
        for map in &mut east_heights {
            map[8 * 16] = 8;
        }
    }
    east_maps.replace_first_available(&east_heights)?;
    stage.register_retry_neighbor(
        east,
        ConvertedChunkPostprocessing {
            task: PostprocessingTask::new(
                Arc::new(PostProcessing::new(0, 16).context("invalid postprocessing bounds")?),
                east,
            ),
            ticks: ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(east, vec![])?,
                fluids: ChunkTicks::from_saved(east, vec![])?,
            },
        },
        ConvertedBlockEntities::default(),
        east_maps,
        None,
    )?;

    let bounds = LightBounds::new(0, 16).unwrap();
    let mut sources = BTreeMap::new();
    if sky {
        for &pos in terrain.world.chunks.keys() {
            let heights =
                native_world::sky_light::generated_chunk_sky_sources(&terrain.world, bounds, pos)
                    .context("initial sky sources missing")?;
            sources.insert(pos, Arc::from(heights));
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
    for position in [center, east]
        .into_iter()
        .filter(|pos| *pos != east || east_support)
    {
        events.push(QueuedLightEvent::SectionStatus {
            position,
            section_y: 0,
            nonempty: true,
        });
    }
    tracker
        .apply_events(&events)
        .context("initial sections failed")?;
    for position in [center, east] {
        tracker
            .propagate_chunk(&terrain.world, bounds, position, &sources)
            .context("initial light propagation failed")?;
    }
    let engine = QueuedGenerationLightEngine::new(
        &terrain,
        tracker,
        terrain.world.chunks.keys().copied(),
        sources,
        sky,
        |state| classify(state).map(|(air, _)| air),
    )?;
    Ok((terrain, stage, engine))
}

fn drain(
    terrain: &CarvedTerrainWorld,
    stage: &mut GeneratedPostprocessing,
    engine: &QueuedGenerationLightEngine,
    registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
) -> Result<bool> {
    if let Some(registry) = registry {
        return terrain.drain_captured_postprocessing_light(stage, engine, registry);
    }
    let before = stage.light_checkpoint.as_ref().map_or_else(
        || engine.tracker().snapshot().clone(),
        |checkpoint| checkpoint.visible.clone(),
    );
    let context = super::super::PostprocessingSectionLightContext {
        registered: &engine.registered,
        data_sections: engine.tracker().data_sections(),
        queued: Some(engine.tracker()),
    };
    stage.drain_recorded_light_with_sections(
        before,
        engine.tracker().active_chunks(),
        engine.sky_sources(),
        Some(context),
    )
}

fn sample(
    input: &mut CapturedPostprocessingFeatureInput,
    prepared: &super::super::PreparedDecoration<'_, '_>,
    light: &VisibleLightSnapshot,
    label: &str,
) -> Result<(String, bool)> {
    let reads = std::cell::Cell::new(0);
    let placements = input.execute_with_tracked_visible_light(light, |terrain, block, raw| {
        let counted = |world: &World, pos: [i32; 3]| {
            reads.set(reads.get() + 1);
            raw(world, pos)
        };
        prepared.execute_with_lighting(terrain, false, block, &counted)
    })?;
    let [placed] = placements.as_slice() else {
        bail!("unexpected feature count")
    };
    let writes = input.block_writes()?.len();
    assert_eq!(
        input.feature_light_reads,
        BTreeSet::from([ChunkPos { x: 1, z: 0 }])
    );
    assert_eq!(writes, usize::from(*placed));
    Ok((
        format!(
            "F {label} {} {} {} {placed} {} {writes}",
            light.block_light(TARGET).context("block light missing")?,
            light.sky_light(TARGET).unwrap_or(0),
            light
                .raw_brightness(TARGET, 0)
                .context("brightness missing")?,
            reads.get(),
        ),
        *placed,
    ))
}

fn with_prepared<T>(
    run: impl FnOnce(&super::super::PreparedDecoration<'_, '_>) -> Result<T>,
) -> Result<T> {
    let plains = ResourceId::parse("minecraft:plains")?;
    let schedule = FeatureSchedule::load(&mut FeatureData, &[plains.clone()], &BTreeSet::new())?;
    let mut biomes = super::super::BiomeNeighborhood::new(42, 0, 16)?;
    for z in -1..=1 {
        for x in -1..=1 {
            biomes.insert(Arc::new(super::super::QuartBiomeChunk::from_values(
                [x, z],
                42,
                0,
                16,
                vec![plains.clone(); 64],
            )?))?;
        }
    }
    let mut random = DecorationRandom::new(0);
    let plan = super::super::DecorationPlan {
        origin: [0, 0, 0],
        decoration_seed: random.set_decoration_seed(42, 0, 0),
        features: schedule.select([&plains]),
        schedule: &schedule,
        biomes: &biomes,
        generator_min_y: 0,
        generator_height: 16,
        sea_level: 8,
    };
    let prepared = super::super::PreparedDecoration::load(
        &mut FeatureData,
        &plan,
        &registry(),
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .context("feature state id missing")?
                    .into(),
                properties: BTreeMap::new(),
            })
        },
    )?;
    run(&prepared)
}

fn section_feature_trace(
    sky: bool,
    saved: bool,
    game_registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
) -> Result<Vec<String>> {
    with_prepared(|prepared| section_feature_trace_with(sky, saved, game_registry, prepared))
}

fn section_feature_trace_with(
    sky: bool,
    saved: bool,
    game_registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
    prepared: &super::super::PreparedDecoration<'_, '_>,
) -> Result<Vec<String>> {
    let (terrain, original, engine) = fixture(sky, saved, false, true)?;
    let center = ChunkPos { x: 0, z: 0 };
    let before_world = Arc::clone(&terrain.world);
    let mut lines = Vec::new();
    let mut before = terrain.captured_postprocessing_feature_input(&original)?;
    lines.push(sample(&mut before, prepared, engine.tracker().snapshot(), "before")?.0);

    let mut pending = original.clone();
    assert!(matches!(
        pending.try_poll(center, 1)?,
        PostprocessingAttempt::Progress { .. }
    ));
    assert_eq!(pending.light_section_statuses, [(center, 0, false)]);
    assert_eq!(pending.world.block(15, 8, 8).unwrap().name, "minecraft:air");
    let mut pending_input = terrain.captured_postprocessing_feature_input(&pending)?;
    let (pending_line, pending_placed) = sample(
        &mut pending_input,
        prepared,
        engine.tracker().snapshot(),
        "pending",
    )?;
    assert!(!pending_placed);
    lines.push(pending_line);
    let (after, mut processed, rebound, placements) = terrain
        .execute_postprocessing_features_with_observed_light_using(
            &pending,
            prepared,
            false,
            &engine,
            &mut classify,
        )?;
    assert_eq!(placements, [false]);
    assert_eq!(
        processed.light_section_statuses,
        pending.light_section_statuses
    );
    assert!(rebound.tracker() == engine.tracker());
    let baseline = processed.light_checkpoint.as_ref().unwrap().clone();
    assert_eq!((baseline.drained_checks, baseline.drained_statuses), (0, 0));
    assert!(processed.creature_spawn_terrain_guard().is_some());
    let mut corrupt = processed.clone();
    Arc::make_mut(
        corrupt
            .light_checkpoint
            .as_mut()
            .unwrap()
            .queued
            .as_mut()
            .unwrap(),
    )
    .apply_events(&[QueuedLightEvent::Queue {
        channel: LightChannel::Block,
        position: center,
        section_y: 3,
        bytes: Some(Arc::new([0x43; LIGHT_BYTES])),
    }])
    .context("cannot change checkpoint queue")?;
    assert!(corrupt.creature_spawn_terrain_guard().is_none());
    let mut stale = rebound.clone();
    stale
        .tracker
        .apply_events(&[QueuedLightEvent::Queue {
            channel: LightChannel::Block,
            position: center,
            section_y: 3,
            bytes: Some(Arc::new([0x42; LIGHT_BYTES])),
        }])
        .context("cannot change saved light queue")?;
    let mut rejected = processed.clone();
    let error = drain(&after, &mut rejected, &stale, game_registry).unwrap_err();
    assert!(format!("{error:#}").contains("postprocessing light history changed"));
    assert!(same_light_checkpoint(
        &rejected.light_checkpoint,
        &processed.light_checkpoint
    ));
    assert!(Arc::ptr_eq(&rejected.world, &processed.world));
    assert!(drain(&after, &mut processed, &rebound, game_registry)?);
    let mut immediate = pending.clone();
    assert!(drain(&terrain, &mut immediate, &engine, game_registry)?);
    assert!(immediate.creature_spawn_terrain_guard().is_none());
    let a = processed.light_checkpoint.as_ref().unwrap();
    let b = immediate.light_checkpoint.as_ref().unwrap();
    assert!(a.queued == b.queued && a.sky_sources == b.sky_sources);
    let observed = a.queued.as_ref().unwrap().snapshot();
    assert!(observed.contains_visible_snapshot(&a.visible));
    assert!(observed.contains_visible_snapshot(&b.visible));

    let mut drained_input = terrain.captured_postprocessing_feature_input(&immediate)?;
    let drained_light = immediate.observed_feature_light(&engine)?;
    let (drained_line, drained_placed) =
        sample(&mut drained_input, prepared, drained_light, "drained")?;
    lines.push(drained_line);
    let outcome = terrain.execute_postprocessing_features_with_observed_light_using(
        &immediate,
        prepared,
        false,
        &engine,
        &mut classify,
    );
    let (mushroom_terrain, mut mushroom_stage, mushroom_engine, placements) = outcome?;
    assert_eq!(placements, [drained_placed]);
    assert_eq!(
        mushroom_stage
            .world
            .block(TARGET[0], TARGET[1], TARGET[2])
            .unwrap()
            .name,
        if drained_placed {
            "minecraft:brown_mushroom"
        } else {
            "minecraft:air"
        }
    );
    assert_eq!(
        mushroom_stage.light_checks.len(),
        immediate.light_checks.len() + usize::from(drained_placed)
    );
    assert_eq!(
        mushroom_stage.light_section_statuses,
        immediate.light_section_statuses
    );
    assert_eq!(
        mushroom_stage
            .light_checkpoint
            .as_ref()
            .unwrap()
            .drained_checks,
        immediate.light_checks.len()
    );
    assert!(mushroom_stage.observed_feature_light(&mushroom_engine)? == drained_light);
    assert_eq!(
        drain(
            &mushroom_terrain,
            &mut mushroom_stage,
            &mushroom_engine,
            game_registry
        )?,
        drained_placed
    );
    let final_light = mushroom_stage.light_checkpoint.as_ref().unwrap();
    lines.push(format!(
        "P {drained_placed} {} {} {}",
        if drained_placed {
            "minecraft:brown_mushroom"
        } else {
            "minecraft:air"
        },
        usize::from(drained_placed),
        0,
    ));
    lines.extend(super::torch_shape_tests::visible_light_rows(
        &final_light.visible,
        final_light.queued.as_deref(),
        "mushroom",
        sky,
    ));

    let mut changed = engine.clone();
    changed
        .tracker
        .apply_events(&[QueuedLightEvent::Queue {
            channel: LightChannel::Block,
            position: center,
            section_y: 3,
            bytes: Some(Arc::new([0x42; LIGHT_BYTES])),
        }])
        .context("cannot change saved light queue")?;
    let error = terrain
        .execute_postprocessing_features_with_observed_light_using(
            &immediate,
            prepared,
            false,
            &changed,
            &mut classify,
        )
        .err()
        .context("changed queue was accepted")?;
    assert!(format!("{error:#}").contains("postprocessing light history changed"));
    let mut invalid = immediate.clone();
    invalid.light_checkpoint.as_mut().unwrap().drained_statuses += 1;
    assert!(
        terrain
            .execute_postprocessing_features_with_observed_light_using(
                &invalid,
                prepared,
                false,
                &engine,
                &mut classify,
            )
            .is_err()
    );
    let mut wrong_section = immediate.clone();
    Arc::make_mut(
        wrong_section
            .light_checkpoint
            .as_mut()
            .unwrap()
            .queued
            .as_mut()
            .unwrap(),
    )
    .apply_events(&[QueuedLightEvent::SectionStatus {
        position: center,
        section_y: 0,
        nonempty: true,
    }])
    .context("cannot alter checkpoint section")?;
    let error = terrain
        .execute_postprocessing_features_with_observed_light_using(
            &wrong_section,
            prepared,
            false,
            &engine,
            &mut classify,
        )
        .err()
        .context("changed checkpoint section was accepted")?;
    assert!(format!("{error:#}").contains("postprocessing light checkpoint differs"));
    assert!(Arc::ptr_eq(&terrain.world, &before_world));
    assert_eq!(
        original.world.block(15, 8, 8).unwrap().name,
        "minecraft:torch"
    );
    assert_eq!(
        immediate.world.block(15, 8, 8).unwrap().name,
        "minecraft:air"
    );

    let mut input = terrain.captured_postprocessing_feature_input(&immediate)?;
    let tags = OreBlockTags::load(&mut FeatureData, &registry(), &BTreeSet::new())?;
    let height_tags = HeightmapTags::load(&mut FeatureData, &registry())?;
    let mut region = input.decoration_region(
        &tags,
        &height_tags,
        BTreeSet::from([ChunkPos { x: 1, z: 0 }]),
    )?;
    region.set_section_block(
        [16, 7, 8],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: BTreeMap::new(),
        },
    )?;
    region.finish()?;
    let (next, mut resumed, proof) = input.reconcile_light_invariant_features_proved_with(
        &terrain,
        &immediate,
        &BTreeSet::new(),
        &mut classify,
    )?;
    let rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &next)?;
    assert!(same_light_checkpoint(
        &resumed.light_checkpoint,
        &immediate.light_checkpoint
    ));
    assert!(
        resumed
            .observed_feature_light(&rebound)?
            .contains_visible_snapshot(drained_light)
    );
    assert_eq!(next.world.block(16, 7, 8).unwrap().name, "minecraft:stone");
    assert_eq!(
        resumed.world.block(16, 7, 8).unwrap().name,
        "minecraft:diamond_ore"
    );
    let glass_state = BlockState {
        name: "minecraft:glass".into(),
        properties: BTreeMap::new(),
    };
    let previous = resumed.world.block_id(15, 8, 8).context("air missing")?;
    let world = Arc::make_mut(&mut resumed.world);
    let glass = world.intern_state(glass_state.clone());
    world.set_block_id(15, 8, 8, glass)?;
    resumed.edits.push(BlockPosition { x: 15, y: 8, z: 8 });
    resumed.edit_states.push((previous, glass));
    let tags = resumed
        .heightmap_tags
        .as_ref()
        .context("height tags missing")?;
    let flags = crate::spawn_heightmaps::classify(&glass_state, tags)?;
    let world = Arc::clone(&resumed.world);
    resumed
        .heightmaps
        .get_mut(&center)
        .context("heightmaps missing")?
        .update_after_change(15, 8, 8, flags, |x, y, z| {
            crate::spawn_heightmaps::classify(world.block(x, y, z).context("block missing")?, tags)
        })?;
    resumed.light_section_statuses.push((center, 0, true));

    // A feature between this new status event and the next drain still sees
    // the previous visible revision, even after the earlier feature write.
    let input = next.captured_postprocessing_feature_input(&resumed)?;
    let (after_read, mut read_stage, read_engine, values, _) = input
        .execute_with_observed_light_using(
            &next,
            &resumed,
            prepared,
            false,
            &rebound,
            &mut classify,
            None,
            |input, visible| {
                input.execute_with_tracked_visible_light(visible, |terrain, block, raw| {
                    Ok((block(TARGET)?, raw(&terrain.world, TARGET)?))
                })
            },
        )?;
    assert_eq!(values.0, drained_light.block_light(TARGET).unwrap());
    assert_eq!(values.1, drained_light.raw_brightness(TARGET, 0).unwrap());
    assert!(same_light_checkpoint(
        &read_stage.light_checkpoint,
        &resumed.light_checkpoint
    ));
    assert!(drain(
        &after_read,
        &mut read_stage,
        &read_engine,
        game_registry
    )?);
    assert!(
        read_stage
            .light_checkpoint
            .as_ref()
            .unwrap()
            .queued
            .as_ref()
            .unwrap()
            .data_sections()
            .contains(&(center, 0))
    );

    // The same baseline is needed when a block check is pending but another
    // block keeps the section allocated.
    let (check_terrain, mut check_stage, check_engine) = fixture(sky, saved, true, true)?;
    assert!(matches!(
        check_stage.try_poll(center, 1)?,
        PostprocessingAttempt::Progress { .. }
    ));
    assert!(check_stage.light_section_statuses.is_empty());
    assert_eq!(check_stage.light_checks.len(), 1);
    let (check_after, mut checked, check_rebound, placements) = check_terrain
        .execute_postprocessing_features_with_observed_light_using(
            &check_stage,
            prepared,
            false,
            &check_engine,
            &mut classify,
        )?;
    assert_eq!(placements, [false]);
    assert!(checked.creature_spawn_terrain_guard().is_some());
    let baseline = checked
        .light_checkpoint
        .as_ref()
        .context("light baseline missing")?;
    assert_eq!((baseline.drained_checks, baseline.drained_statuses), (0, 0));
    assert!(drain(
        &check_after,
        &mut checked,
        &check_rebound,
        game_registry
    )?);
    Ok(lines)
}

#[test]
fn feature_reads_observed_light_across_postprocessing_drains() -> Result<()> {
    for sky in [false, true] {
        for saved in [false, true] {
            let trace = section_feature_trace(sky, saved, None)?;
            assert!(trace.len() > 3);
            assert_eq!(trace[0].replace("before", "pending"), trace[1]);
        }
    }
    Ok(())
}

#[test]
fn completed_postprocessing_continues_observed_light_history() -> Result<()> {
    let center = ChunkPos { x: 0, z: 0 };
    for sky in [false, true] {
        for saved in [false, true] {
            for already_drained in [false, true] {
                let (terrain, mut stage, engine) = fixture(sky, saved, false, true)?;
                let original = engine.tracker().clone();
                assert!(matches!(
                    stage.try_poll(center, 1)?,
                    PostprocessingAttempt::Progress { .. }
                ));
                if already_drained {
                    assert!(drain(&terrain, &mut stage, &engine, None)?);
                }
                while !stage.completed.contains(&center) {
                    stage.poll(center, 64)?;
                }
                let completed = stage.clone().finish()?;
                let mut expected = stage;
                if !already_drained {
                    assert!(drain(&terrain, &mut expected, &engine, None)?);
                }
                let checkpoint = expected.light_checkpoint.as_ref().unwrap();
                let continued = terrain.captured_postprocessed_observed_light_engine_using(
                    &completed,
                    &engine,
                    |state| classify(state).map(|(air, _)| air),
                )?;
                assert!(continued.tracker() == checkpoint.queued.as_deref().unwrap());
                assert_eq!(continued.sky_sources(), &checkpoint.sky_sources);
                continued.verify_world(&completed.world)?;
                engine.verify_terrain(&terrain)?;
                assert!(engine.tracker() == &original);

                if already_drained {
                    let mut stale = engine.clone();
                    stale
                        .tracker
                        .apply_events(&[QueuedLightEvent::Queue {
                            channel: LightChannel::Block,
                            position: center,
                            section_y: 3,
                            bytes: Some(Arc::new([0x42; LIGHT_BYTES])),
                        }])
                        .context("cannot change saved light queue")?;
                    assert!(
                        terrain
                            .captured_postprocessed_observed_light_engine_using(
                                &completed,
                                &stale,
                                |state| classify(state).map(|(air, _)| air),
                            )
                            .is_err()
                    );
                    assert!(engine.tracker() == &original);
                }

                let mut changed = completed;
                changed.edits.clear();
                assert!(
                    terrain
                        .captured_postprocessed_observed_light_engine_using(
                            &changed,
                            &engine,
                            |state| classify(state).map(|(air, _)| air),
                        )
                        .is_err()
                );
            }
        }
    }
    Ok(())
}

fn section_mushroom_write_trace(
    sky: bool,
    saved: bool,
    empty: bool,
    red: bool,
    two: bool,
    game_registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
) -> Result<Vec<String>> {
    with_prepared(|prepared| {
        let (terrain, stage, engine) = fixture(sky, saved, false, !empty)?;
        let original_world = Arc::clone(&stage.world);
        let east = ChunkPos { x: 1, z: 0 };
        let tags = OreBlockTags::load(&mut FeatureData, &registry(), &BTreeSet::new())?;
        let height_tags = HeightmapTags::load(&mut FeatureData, &registry())?;
        let name = if red {
            "minecraft:red_mushroom"
        } else {
            "minecraft:brown_mushroom"
        };
        let mushroom = BlockState {
            name: name.into(),
            properties: BTreeMap::new(),
        };
        let input = terrain.captured_postprocessing_feature_input(&stage)?;
        let (next, mut changed, rebound, (), _) = input.execute_with_observed_light_using(
            &terrain,
            &stage,
            prepared,
            false,
            &engine,
            &mut classify,
            None,
            |input, _| {
                let mut region =
                    input.decoration_region(&tags, &height_tags, BTreeSet::from([east]))?;
                region.set_proto_block_for_test(TARGET, &mushroom)?;
                if two {
                    region.set_proto_block_for_test([17, 8, 8], &mushroom)?;
                }
                region.finish()?;
                Ok(())
            },
        )?;
        let writes = if two { 2 } else { 1 };
        assert_eq!(changed.light_checks.len(), if red { 0 } else { writes });
        assert_eq!(changed.light_section_statuses.len(), usize::from(empty));
        assert_eq!(changed.edits.len(), writes);
        assert_eq!(stage.world.block(16, 8, 8).unwrap().name, "minecraft:air");
        assert!(Arc::ptr_eq(&stage.world, &original_world));
        assert_eq!(next.world.block(16, 8, 8).unwrap().name, "minecraft:air");
        let heights = changed
            .heightmaps
            .get(&east)
            .context("heightmaps missing")?;
        let a = heights.first_available_heights(16, 8);
        let b = heights.first_available_heights(17, 8);
        let mut lines = vec![format!(
            "P {name} {} {} {} {} {} {} {} {} {} {}",
            if red { 0 } else { writes },
            usize::from(empty),
            a[0],
            a[1],
            a[2],
            a[3],
            b[0],
            b[1],
            b[2],
            b[3]
        )];
        assert_eq!(
            drain(&next, &mut changed, &rebound, game_registry)?,
            !red || empty
        );
        let (visible, queued) = if let Some(checkpoint) = &changed.light_checkpoint {
            (&checkpoint.visible, checkpoint.queued.as_deref())
        } else {
            (rebound.tracker().snapshot(), Some(rebound.tracker()))
        };
        lines.extend(super::torch_shape_tests::visible_light_rows(
            visible, queued, "write", sky,
        ));
        Ok(lines)
    })
}

#[test]
fn converted_mushroom_writes_record_checks_and_section_statuses() -> Result<()> {
    for empty in [false, true] {
        for red in [false, true] {
            for two in [false, true] {
                let rows = section_mushroom_write_trace(false, false, empty, red, two, None)?;
                assert!(rows.len() > 1);
            }
        }
    }
    Ok(())
}

#[test]
fn unsupported_mushroom_transition_rolls_back_prior_writes() -> Result<()> {
    with_prepared(|prepared| {
        let (terrain, stage, engine) = fixture(false, false, false, true)?;
        let before = Arc::clone(&stage.world);
        let east = ChunkPos { x: 1, z: 0 };
        let tags = OreBlockTags::load(&mut FeatureData, &registry(), &BTreeSet::new())?;
        let height_tags = HeightmapTags::load(&mut FeatureData, &registry())?;
        let mushroom = BlockState {
            name: "minecraft:brown_mushroom".into(),
            properties: BTreeMap::new(),
        };
        let input = terrain.captured_postprocessing_feature_input(&stage)?;
        let result = input.execute_with_observed_light_using(
            &terrain,
            &stage,
            prepared,
            false,
            &engine,
            &mut classify,
            None,
            |input, _| {
                let mut region =
                    input.decoration_region(&tags, &height_tags, BTreeSet::from([east]))?;
                region.set_proto_block_for_test(TARGET, &mushroom)?;
                // Replacing the stone support is outside the reconciled subset.
                region.set_proto_block_for_test([16, 7, 8], &mushroom)?;
                region.finish()?;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(Arc::ptr_eq(&stage.world, &before));
        assert!(Arc::ptr_eq(&terrain.world, &before));
        assert!(stage.edits.is_empty() && stage.light_checks.is_empty());
        assert!(stage.light_section_statuses.is_empty());
        assert_eq!(stage.world.block(16, 8, 8).unwrap().name, "minecraft:air");
        assert_eq!(stage.world.block(16, 7, 8).unwrap().name, "minecraft:stone");
        engine.verify_terrain(&terrain)?;
        Ok(())
    })
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_mushroom_writes_match_java() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    for sky in [false, true] {
        for saved in [false, true] {
            for empty in [false, true] {
                for red in [false, true] {
                    for two in [false, true] {
                        let mut args = vec!["write"];
                        if !sky {
                            args.push("no-sky");
                        }
                        if saved {
                            args.push("saved");
                        }
                        if empty {
                            args.push("empty-east");
                        }
                        if red {
                            args.push("red");
                        }
                        if two {
                            args.push("two");
                        }
                        let java = super::tests::java_results_with_args(
                            "GeneratedTorchSectionLightOracle",
                            include_str!("../../tests/java/GeneratedTorchSectionLightOracle.java"),
                            &args,
                        );
                        let rust = section_mushroom_write_trace(
                            sky,
                            saved,
                            empty,
                            red,
                            two,
                            Some(&registry),
                        )?;
                        assert_trace_matches(
                            &rust,
                            &java,
                            &format!("sky={sky} saved={saved} empty={empty} red={red} two={two}"),
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn section_postprocessing_feature_light_matches_java() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    for sky in [false, true] {
        for saved in [false, true] {
            let mut args = vec!["feature"];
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
            assert_trace_matches(
                &section_feature_trace(sky, saved, Some(&registry))?,
                &java,
                &format!("sky={sky} saved={saved}"),
            );
        }
    }
    Ok(())
}
