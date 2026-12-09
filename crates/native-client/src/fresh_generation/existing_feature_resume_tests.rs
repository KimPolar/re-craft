//! Exercise the interrupted feature transition using the existing-world fixture.

use super::*;
use native_core::postprocessing::PostProcessing;
use native_persistence::heightmap::{FullHeightmaps, HeightBounds, generated_full_heightmaps};
use native_persistence::nbt::TagType;
use native_resources::feature_order::FeatureSchedule;
use native_session::worldgen::{
    QueuedGenerationLightEngine,
    chunk_ticks::{ChunkTicks, ConvertedChunkTicks, RegionTicks, SavedTick},
    postprocessing::{ConvertedPostprocessingRegion, PostprocessingTask},
    schedule::GenerationStage,
};
use native_world::{
    block_light::LightBounds,
    generation_light::{QueuedLightEvent, QueuedSectionLightTracker},
    loaded::ChunkPos,
};

struct EmptyBiome;

impl ResourceProvider for EmptyBiome {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        Ok((path == "data/minecraft/worldgen/biome/plains.json")
            .then(|| br#"{"features":[]}"#.to_vec()))
    }
}

/// The stage is synthetic; the generator, captured chunks, data packs and
/// queued light are real fixture inputs. No world is published or saved.
pub(super) fn check_interrupted_features(
    actual: &mut PreparedExistingGenerator,
    original: &CapturedTerrainBatch,
    target: ChunkPos,
    converted: ChunkPos,
) -> Result<()> {
    let mut biomes = actual.generator.biome_neighborhood()?;
    for (position, _) in original.schedule.requirements() {
        if let Some(biome) = original.biomes.chunk([position.x, position.z]) {
            biomes.insert(Arc::clone(biome))?;
        }
    }
    let mut batch = CapturedTerrainBatch {
        identity: Arc::clone(&original.identity),
        schedule: original.schedule.clone(),
        biomes,
        terrain: original.terrain.clone(),
        sources: original.sources.clone(),
        saved_stages: original.saved_stages.clone(),
        generated_references: original.generated_references.clone(),
        generated_starts: original.generated_starts.clone(),
        treasure_starts: original.treasure_starts.clone(),
        mineshaft_starts: original.mineshaft_starts.clone(),
        ocean_starts: original.ocean_starts.clone(),
        shipwreck_starts: original.shipwreck_starts.clone(),
        feature_entity_sources: ResumedFeatureEntitySources::default(),
        revision: Arc::clone(&original.revision),
    };
    batch
        .schedule
        .restore_imported([(converted, GenerationStage::Spawn)])?;
    ensure!(batch.schedule.ready(target, GenerationStage::Features));
    let bounds = LightBounds::new(
        actual.lighting.min_y,
        actual.lighting.min_y + actual.lighting.height,
    )
    .context("invalid fixture light bounds")?;
    let assets = actual
        .terrain_assets
        .as_ref()
        .context("fixture assets are missing")?;
    let mut tracker = QueuedSectionLightTracker::fresh(true, true, [])
        .context("cannot create fixture light tracker")?;
    tracker
        .cover_chunk_halo(converted)
        .context("fixture light halo unavailable")?;
    let events = QueuedSectionLightTracker::initialization_events(
        &batch.terrain.snapshot(),
        converted,
        bounds,
        |state| {
            if !assets.blocks.is_registered(&state.name) {
                return None;
            }
            let air = matches!(
                state.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            (!air || state.properties.is_empty()).then_some(air)
        },
    )
    .context("fixture light registration unavailable")?;
    tracker
        .apply_events(&events)
        .context("fixture light registration failed")?;
    let sources: Arc<[i32; 256]> = Arc::from(
        native_world::sky_light::generated_chunk_sky_sources(
            &batch.terrain.snapshot(),
            bounds,
            converted,
        )
        .context("fixture sky sources unavailable")?,
    );
    tracker
        .apply_events(&[QueuedLightEvent::Enable {
            position: converted,
            enabled: true,
            highest_source_y: Some(*sources.iter().max().unwrap()),
        }])
        .context("fixture light activation failed")?;
    let engine = QueuedGenerationLightEngine::new(
        &batch.terrain,
        tracker,
        [converted],
        BTreeMap::from([(converted, sources)]),
        true,
        |state| {
            if !assets.blocks.is_registered(&state.name) {
                return None;
            }
            let air = matches!(
                state.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            (!air || state.properties.is_empty()).then_some(air)
        },
    )?;
    let light_revision = Arc::new(());
    let mut light = CapturedStagedLight {
        identity: Arc::clone(&batch.identity),
        revision: Arc::clone(&batch.revision),
        engine: CapturedGenerationLightEngine::Observed(engine),
        initialized: BTreeSet::from([converted]),
        activated: BTreeSet::from([converted]),
        light_revision: Arc::clone(&light_revision),
        completed_empty_spawns: BTreeMap::from([(converted, false)]),
        completed_creature_spawns: BTreeMap::new(),
    };
    let key = native_persistence::world::ChunkPos {
        x: converted.x,
        z: converted.z,
    };
    let source = batch
        .sources
        .get(&key)
        .and_then(Option::as_ref)
        .context("fixture saved spawn source is missing")?;
    let height_bounds = HeightBounds {
        min_y: actual.lighting.min_y,
        max_y: actual.lighting.min_y + actual.lighting.height,
    };
    let maps = generated_full_heightmaps(
        height_bounds,
        &batch.terrain.generated_heightmap_data(converted)?,
    )?;
    let maps = FullHeightmaps::from_converted(height_bounds, &maps)?;
    let proof = CapturedConvertedHeightmaps {
        identity: Arc::clone(&batch.identity),
        revision: Arc::clone(&batch.revision),
        light_revision: Arc::clone(&light_revision),
        heightmap_revision: batch.terrain.mob_heightmap_revision(converted)?,
        position: converted,
        spawn_mobs: false,
        source: Some(Arc::clone(source)),
        structures: unique_root_field(source, "structures")?
            .cloned()
            .map(Arc::new),
        heightmaps: maps.clone(),
        other_fields: Vec::new(),
    };
    let mut spawns = vec![CapturedCompletedSpawn::Empty(CapturedEmptySpawnDraft {
        lit: CapturedLitChunkDraft::Saved(CapturedSavedLitDraft {
            identity: Arc::clone(&batch.identity),
            revision: Arc::clone(&batch.revision),
            light_revision: Arc::clone(&light_revision),
            heightmap_revision: batch.terrain.mob_heightmap_revision(converted)?,
            source: Arc::clone(source),
            source_nbt: native_persistence::nbt::write(source)?,
            document: (**source).clone(),
            entity_sidecar: None,
            feature_entity_coverage: false,
        }),
        position: converted,
        spawn_mobs: false,
    })];
    let saved_source = Arc::clone(source);
    let world = batch.terrain.snapshot();
    let block_ticks = world
        .saved_block_ticks
        .get(&converted)
        .into_iter()
        .flatten()
        .map(|tick| SavedTick {
            kind: tick.block.clone(),
            position: tick.position,
            delay: tick.delay,
            priority: tick.priority,
        })
        .collect();
    let fluid_ticks = world
        .saved_fluid_ticks
        .get(&converted)
        .into_iter()
        .flatten()
        .map(|tick| SavedTick {
            kind: tick.fluid.clone(),
            position: tick.position,
            delay: tick.delay,
            priority: tick.priority,
        })
        .collect();
    let ticks = ConvertedChunkTicks {
        blocks: ChunkTicks::from_saved(converted, block_ticks)?,
        fluids: ChunkTicks::from_saved(converted, fluid_ticks)?,
    };
    let marks: PostProcessing = batch
        .terrain
        .postprocessing_marks_to_date(converted)
        .context("fixture postprocessing marks are missing")?;
    let mut ticks = RegionTicks::new(BTreeMap::from([(converted, ticks)]), 42, 9)?;
    ticks.begin_generated_replay()?;
    let region = ConvertedPostprocessingRegion {
        tasks: BTreeMap::from([(
            converted,
            PostprocessingTask::new(Arc::new(marks), converted),
        )]),
        ticks,
    };
    let visible = match &light.engine {
        CapturedGenerationLightEngine::Observed(engine) => {
            engine.snapshot(&batch.terrain, [converted])?
        }
        _ => unreachable!(),
    };
    let assets = actual
        .terrain_assets
        .as_ref()
        .context("fixture assets are missing")?;
    let mut inner = batch.terrain.begin_captured_postprocessing(
        &mut actual.resources,
        &assets.block_ids,
        &assets.blocks,
        region,
        BTreeMap::from([(converted, maps)]),
        Some(visible),
    )?;
    inner.set_water_source_conversion(true)?;
    inner.select_initial_targets(BTreeSet::from([converted]))?;
    let mut stage = CapturedMixedPostprocessingStage {
        proofs: BTreeMap::from([(converted, CapturedPostprocessingProof::Empty(proof))]),
        stage: inner,
        game_time: 42,
        next_sub_tick: 9,
        water_source_conversion: true,
        waiting_neighbor: Some(target),
        retry_target: Some(converted),
    };
    let mut provenance = CapturedObservedFeatureProvenance {
        feature_order: Vec::new(),
        mineshaft_starts: BTreeMap::new(),
        ocean_starts: BTreeMap::new(),
        observed_light_context: None,
    };
    let clocks = BTreeMap::new();
    let border = native_session::respawn::RespawnBorder {
        min_x: -1000.0,
        max_x: 1000.0,
        min_z: -1000.0,
        max_z: 1000.0,
    };
    let spawn_inputs = CapturedCreatureSpawnInputs {
        spawn_mobs: false,
        clocks: &clocks,
        border,
        last_update: 42,
    };
    let post_inputs = CapturedPostprocessingInputs {
        spawn_mobs: false,
        clocks: &clocks,
        border: Some(border),
        game_time: 42,
        next_sub_tick: 9,
        water_source_conversion: true,
    };
    ensure!(stage.matches_state(&batch, &light, post_inputs));
    ensure!(spawns[0].matches_state(&batch, &light, spawn_inputs));

    let plains = ResourceId::parse("minecraft:plains")?;
    let empty = Arc::new(FeatureSchedule::load(
        &mut EmptyBiome,
        &[plains],
        &BTreeSet::new(),
    )?);
    let previous_schedule = actual.feature_schedule.replace(empty);
    let previous_evidence = actual.feature_entity_evidence.replace(BTreeMap::new());
    let before = batch.terrain.snapshot();
    let revision = Arc::clone(&batch.revision);
    let previous_ticks = stage.ticks().activated_snapshot();
    let mut checks = 0;
    let error = actual
        .run_captured_features_during_postprocessing(
            &mut batch,
            &mut light,
            &mut stage,
            &mut spawns,
            &mut provenance,
            target,
            spawn_inputs,
            post_inputs,
            || {
                checks += 1;
                ensure!(checks < 12, "injected cancellation");
                Ok(())
            },
        )
        .err()
        .context("cancelled feature pass unexpectedly succeeded")?;
    ensure!(
        error.to_string().contains("injected cancellation"),
        "unexpected cancellation error: {error:#}"
    );
    assert_eq!(checks, 12);
    assert!(Arc::ptr_eq(&before, &batch.terrain.snapshot()));
    assert!(Arc::ptr_eq(&revision, &batch.revision));
    assert_eq!(
        batch.schedule.completed(target),
        Some(GenerationStage::Terrain)
    );
    assert!(stage.matches_state(&batch, &light, post_inputs));
    assert!(spawns[0].matches_state(&batch, &light, spawn_inputs));
    assert_eq!(stage.ticks().activated_snapshot(), previous_ticks);
    assert!(provenance.feature_order.is_empty());

    // Keep a saved mineshaft whose horizontal bounds intersect this center,
    // but whose room lies above the world. This exercises the mixed path
    // without inventing a light transition for the fixture's loaded chunks.
    use native_core::beardifier::{BoundingBox, TerrainAdjustment};
    use native_resources::mineshaft::{
        MineshaftGraphPiece, MineshaftGraphPieceKind, MineshaftVariant,
    };
    use native_session::worldgen::{
        SavedMineshaftPiece, structure_references::collect_ordered_structure_references,
    };
    let mine = ResourceId::parse("minecraft:mineshaft")?;
    let min_x = target.x.checked_mul(16).context("test X overflow")?;
    let min_z = target.z.checked_mul(16).context("test Z overflow")?;
    let y = actual.lighting.min_y + actual.lighting.height + 8;
    let room = MineshaftGraphPiece {
        bounds: BoundingBox::new([min_x + 2, y, min_z + 2], [min_x + 10, y + 5, min_z + 10])
            .unwrap(),
        direction: None,
        depth: 0,
        kind: MineshaftGraphPieceKind::Room { entrances: vec![] },
    };
    let start = native_session::worldgen::mineshaft::PreparedStart {
        chunk: [converted.x, converted.z],
        generation_point: room.bounds.min,
        terrain_adjustment: TerrainAdjustment::None,
        variant: MineshaftVariant::Normal,
        pieces: vec![SavedMineshaftPiece::capture(
            &room,
            MineshaftVariant::Normal,
            false,
        )?],
    };
    let bounds = start.reference_bounds(mine.clone())?;
    let references = collect_ordered_structure_references(target, |position| {
        Ok(if position == converted {
            vec![bounds.clone()]
        } else {
            Vec::new()
        })
    })?;
    batch.generated_references.insert(
        target,
        CapturedGeneratedReferences {
            original: None,
            references,
        },
    );
    let key = (mine, converted);
    let saved_start = Tag::Compound(vec![
        ("id".into(), Tag::String("minecraft:mineshaft".into())),
        ("ChunkX".into(), Tag::Int(converted.x)),
        ("ChunkZ".into(), Tag::Int(converted.z)),
        ("references".into(), Tag::Int(2)),
        ("example:retained".into(), Tag::Int(42)),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: start
                    .pieces
                    .iter()
                    .map(|piece| piece.to_tag())
                    .collect::<Result<_>>()?,
            },
        ),
    ]);
    provenance.mineshaft_starts.insert(
        key.clone(),
        ResumedMineshaftStart {
            source: Arc::clone(&saved_source),
            original: Arc::new(saved_start.clone()),
            references: 2,
            placement: start.clone(),
        },
    );
    let previous_structures = actual.generate_structures;
    actual.generate_structures = true;
    let mut checks = 0;
    let error = actual
        .run_captured_features_during_postprocessing(
            &mut batch,
            &mut light,
            &mut stage,
            &mut spawns,
            &mut provenance,
            target,
            spawn_inputs,
            post_inputs,
            || {
                checks += 1;
                ensure!(checks < 12, "injected mixed cancellation");
                Ok(())
            },
        )
        .err()
        .context("cancelled mixed feature pass unexpectedly succeeded")?;
    ensure!(
        error.to_string().contains("injected mixed cancellation"),
        "unexpected mixed cancellation error: {error:#}"
    );
    assert_eq!(checks, 12);
    assert!(Arc::ptr_eq(&before, &batch.terrain.snapshot()));
    assert!(Arc::ptr_eq(&revision, &batch.revision));
    assert!(provenance.feature_order.is_empty());
    assert_eq!(
        provenance.mineshaft_starts[&key].placement.pieces,
        start.pieces
    );
    assert!(Arc::ptr_eq(
        &provenance.mineshaft_starts[&key].source,
        &saved_source
    ));
    assert!(stage.matches_state(&batch, &light, post_inputs));
    assert!(spawns[0].matches_state(&batch, &light, spawn_inputs));
    assert_eq!(stage.ticks().activated_snapshot(), previous_ticks);

    assert!(
        actual
            .run_captured_features_during_postprocessing(
                &mut batch,
                &mut light,
                &mut stage,
                &mut spawns,
                &mut provenance,
                target,
                spawn_inputs,
                post_inputs,
                || Ok(()),
            )?
            .is_empty()
    );
    assert_eq!(
        batch.schedule.completed(target),
        Some(GenerationStage::Features)
    );
    assert_eq!(provenance.feature_order, [target]);
    let saved = &provenance.mineshaft_starts[&key];
    assert!(Arc::ptr_eq(&saved.source, &saved_source));
    assert_eq!(saved.original.as_ref(), &saved_start);
    assert_eq!(saved.references, 2);
    assert_eq!(saved.placement.pieces, start.pieces);
    assert!(stage.matches_state(&batch, &light, post_inputs));
    assert!(spawns[0].matches_state(&batch, &light, spawn_inputs));
    assert_eq!(stage.waiting_neighbor(), Some(target));
    assert_eq!(stage.ticks().activated_snapshot(), previous_ticks);
    assert!(provenance.matches_light(&batch, &light));
    assert!(
        actual
            .run_captured_features_during_postprocessing(
                &mut batch,
                &mut light,
                &mut stage,
                &mut spawns,
                &mut provenance,
                target,
                spawn_inputs,
                post_inputs,
                || Ok(()),
            )
            .is_err()
    );
    actual.feature_schedule = previous_schedule;
    actual.feature_entity_evidence = previous_evidence;
    actual.generate_structures = previous_structures;
    Ok(())
}
