//! Exercise a saved STRUCTURE_STARTS chunk in a disposable world copy.
use super::*;
use native_persistence::nbt::TagType;
use native_session::worldgen::{
    MaterializedTerrain, schedule::GenerationStage, structure_batch::CapturedStructureStarts,
};
use native_world::loaded::ChunkPos;
use std::path::{Path, PathBuf};

pub(super) fn verify_treasure_with_java(
    game: &Path,
    full: &NamedTag,
    target: ChunkPos,
    bounds: [i32; 3],
) -> Result<NamedTag> {
    let oracle = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let metadata: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), oracle.path().to_path_buf()];
    for library in metadata["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let source = oracle.path().join("CapturedTreasureStructuresOracle.java");
    std::fs::write(
        &source,
        include_str!("../../tests/java/CapturedTreasureStructuresOracle.java"),
    )?;
    let compiled = std::process::Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let input = oracle.path().join("captured-full.nbt");
    let output = oracle.path().join("java-full.nbt");
    std::fs::write(&input, native_persistence::nbt::write(full)?)?;
    let checked = std::process::Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("CapturedTreasureStructuresOracle")
        .arg(&input)
        .arg(target.x.to_string())
        .arg(target.z.to_string())
        .args(bounds.map(|coordinate| coordinate.to_string()))
        .arg(&output)
        .output()?;
    ensure!(
        checked.status.success(),
        "Java structure round trip failed: {} {}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    native_persistence::nbt::read(&std::fs::read(output)?)
}

pub(super) fn exercise_saved_structure_start_resume(
    source_world: &Path,
    game: &Path,
    target: ChunkPos,
    starts: &CapturedStructureStarts,
    references: &CapturedGeneratedReferences,
    expected_terrain: &MaterializedTerrain,
) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let world = temp.path().join("world");
    std::fs::create_dir(&world)?;
    for name in ["data", "datapacks"] {
        crate::generated_save_integration_tests::copy_private_world(
            &source_world.join(name),
            &world.join(name),
        )?;
    }
    std::fs::copy(source_world.join("level.dat"), world.join("level.dat"))?;
    ensure!(starts.position() == target, "test structure source differs");
    let structure_data = starts.structure_data(&references.references)?;
    let saved = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("xPos".into(), Tag::Int(target.x)),
            ("zPos".into(), Tag::Int(target.z)),
            (
                "Status".into(),
                Tag::String("minecraft:structure_starts".into()),
            ),
            ("example:root".into(), Tag::Int(73)),
            (
                "structures".into(),
                Tag::Compound(vec![
                    (
                        "starts".into(),
                        structure_data
                            .get("starts")
                            .context("starts missing")?
                            .clone(),
                    ),
                    ("example:retain".into(), Tag::String("unchanged".into())),
                ]),
            ),
            (
                "entities".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: Vec::new(),
                },
            ),
        ]),
    };
    let saved_pos = native_persistence::world::ChunkPos {
        x: target.x,
        z: target.z,
    };
    let directory = world.join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&directory)?;
    let region_path = directory.join(format!(
        "r.{}.{}.mca",
        target.x.div_euclid(32),
        target.z.div_euclid(32)
    ));
    std::fs::write(&region_path, vec![0u8; 8192])?;
    crate::generated_save_integration_tests::append_private_chunk(&world, target, &saved)?;
    let original_region = std::fs::read(&region_path)?;

    // An unstarted saved neighbor must not be mistaken for an empty generated
    // start when structure generation is enabled.
    let incomplete = temp.path().join("incomplete");
    crate::generated_save_integration_tests::copy_private_world(&world, &incomplete)?;
    let neighbor = ChunkPos {
        x: target.x + if target.x.rem_euclid(32) == 31 { -1 } else { 1 },
        z: target.z,
    };
    let empty = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("xPos".into(), Tag::Int(neighbor.x)),
            ("zPos".into(), Tag::Int(neighbor.z)),
            ("Status".into(), Tag::String("minecraft:empty".into())),
        ]),
    };
    crate::generated_save_integration_tests::append_private_chunk(&incomplete, neighbor, &empty)?;
    let mut schedule = GenerationSchedule::new();
    schedule.request(target, GenerationStage::Spawn)?;
    {
        let mut reader =
            WorldReader::open_for_session(&incomplete, DimensionId::parse("overworld")?)?;
        let mut generator = prepare_existing_generator_for_schedule(&mut reader, &schedule, game)?;
        assert!(generator.generate_structures);
        let error = generator
            .begin_captured_generation_schedule(schedule.clone())
            .err()
            .context("unstarted saved neighbor was accepted")?;
        assert!(format!("{error:#}").contains("saved chunk has not generated structure starts"));
    }

    let mut reader = WorldReader::open_for_session(&world, DimensionId::parse("overworld")?)?;
    let mut generator = prepare_existing_generator_for_schedule(&mut reader, &schedule, game)?;
    assert!(generator.generate_structures);
    let mut work = generator.begin_captured_generation_schedule(schedule)?;
    assert!(!work.generated_starts.contains_key(&target));
    assert!(captured_references_match(
        &work.generated_references[&target],
        references
    ));
    let biome_positions: Vec<_> = work
        .schedule
        .requirements()
        .filter_map(|(position, required)| {
            (required >= GenerationStage::Biomes
                && work.schedule.completed(position) < Some(GenerationStage::Biomes))
            .then_some(position)
        })
        .collect();
    let mut evaluator = native_resources::density::DensityEvaluator::default();
    for position in biome_positions {
        generator.run_captured_biomes(&mut work, &mut evaluator, position)?;
    }
    let order: Vec<_> = references.references.membership().keys().cloned().collect();
    let saved_references = work
        .generated_references
        .remove(&target)
        .context("references missing")?;
    work.generated_references.insert(
        target,
        CapturedGeneratedReferences {
            original: saved_references.original.clone(),
            references: native_session::worldgen::structure_references::collect_ordered_structure_references(
                target,
                |_| Ok(Vec::new()),
            )?,
        },
    );
    assert!(
        generator
            .run_captured_saved_terrain(&mut work, &mut evaluator, target, &order)
            .is_err()
    );
    assert_eq!(
        work.schedule.completed(target),
        Some(GenerationStage::Biomes)
    );
    assert!(work.terrain_chunk(saved_pos).is_none());
    work.generated_references.insert(target, saved_references);

    let neighbor = *work
        .generated_starts
        .keys()
        .find(|position| (position.x - target.x).abs() <= 8 && (position.z - target.z).abs() <= 8)
        .context("generated neighbor missing")?;
    let start = work.generated_starts.remove(&neighbor).unwrap();
    assert!(
        generator
            .run_captured_saved_terrain(&mut work, &mut evaluator, target, &order)
            .is_err()
    );
    assert_eq!(
        work.schedule.completed(target),
        Some(GenerationStage::Biomes)
    );
    work.generated_starts.insert(neighbor, start);
    generator.run_captured_saved_terrain(&mut work, &mut evaluator, target, &order)?;
    let resumed = work
        .terrain_chunk(saved_pos)
        .context("resumed terrain missing")?;
    let terrain = resumed.materialized();
    for y in generator.lighting.min_y..generator.lighting.min_y + generator.lighting.height {
        for z in 0..16 {
            for x in 0..16 {
                let pos = [target.x * 16 + x, y, target.z * 16 + z];
                assert_eq!(
                    terrain.world().block(pos[0], pos[1], pos[2]),
                    expected_terrain.world().block(pos[0], pos[1], pos[2])
                );
            }
        }
    }
    assert_eq!(
        terrain.fluid_postprocessing(),
        expected_terrain.fluid_postprocessing()
    );
    assert_eq!(
        terrain.noise_postprocessing(),
        expected_terrain.noise_postprocessing()
    );
    assert_eq!(
        terrain.surface_postprocessing(),
        expected_terrain.surface_postprocessing()
    );
    assert_eq!(
        terrain.carver_postprocessing(),
        expected_terrain.carver_postprocessing()
    );

    let terrain_positions: Vec<_> = work
        .schedule
        .requirements()
        .filter_map(|(position, required)| {
            (required >= GenerationStage::Terrain
                && work.schedule.completed(position) < Some(GenerationStage::Terrain))
            .then_some(position)
        })
        .collect();
    for position in terrain_positions {
        let order: Vec<_> = work.generated_references[&position]
            .references
            .membership()
            .keys()
            .cloned()
            .collect();
        generator.run_captured_new_terrain_with_structure_order(
            &mut work,
            &mut evaluator,
            position,
            &order,
        )?;
    }
    let mut batch = generator.assemble_captured_terrain(work)?;
    let covered = batch
        .terrain
        .snapshot()
        .chunks
        .keys()
        .copied()
        .collect::<Vec<_>>();
    let tracker =
        native_world::generation_light::QueuedSectionLightTracker::fresh(true, true, covered)
            .context("initial light tracker missing")?;
    let mut light = generator.bind_captured_queued_light(&batch, tracker, [], BTreeMap::new())?;
    let feature_positions: Vec<_> = batch
        .schedule
        .requirements()
        .filter_map(|(position, required)| {
            (required >= GenerationStage::Features
                && batch.schedule.completed(position) < Some(GenerationStage::Features))
            .then_some(position)
        })
        .collect();
    for position in feature_positions {
        let context = generator.prepare_captured_decoration(
            &batch,
            native_persistence::world::ChunkPos {
                x: position.x,
                z: position.z,
            },
        )?;
        generator.run_captured_features_with_queued_light(&mut batch, &context, &mut light)?;
    }
    let light_positions: Vec<_> = batch
        .schedule
        .requirements()
        .filter_map(|(position, required)| {
            (required >= GenerationStage::InitializeLight
                && batch.schedule.completed(position) < Some(GenerationStage::InitializeLight))
            .then_some(position)
        })
        .collect();
    for position in light_positions {
        generator.initialize_captured_queued_light(&mut batch, &mut light, position)?;
    }
    let mut light = light.try_into_staged(&batch).map_err(|(_, error)| error)?;
    generator.propagate_captured_light(&mut batch, &mut light, target)?;
    let lit = generator.draft_captured_saved_lit_chunk(&batch, &light, saved_pos)?;
    assert!(lit.matches_source(&saved)?);
    assert_eq!(
        lit.document().value.get("example:root"),
        Some(&Tag::Int(73))
    );
    let structures = lit
        .document()
        .value
        .get("structures")
        .context("structures missing")?;
    assert_eq!(
        structures.get("example:retain"),
        Some(&Tag::String("unchanged".into()))
    );
    assert_eq!(
        structures.get("References"),
        Some(&batch.generated_references[&target].references.to_tag())
    );
    let revised = generator.draft_captured_structure_starts(&batch, saved_pos)?;
    assert_eq!(
        structures.get("starts"),
        revised
            .document()
            .value
            .get("structures")
            .and_then(|tag| tag.get("starts"))
    );

    let saved_references = batch
        .generated_references
        .remove(&target)
        .context("references missing")?;
    assert!(
        generator
            .draft_captured_saved_lit_chunk(&batch, &light, saved_pos)
            .is_err()
    );
    batch.generated_references.insert(target, saved_references);
    generator.complete_captured_spawn_without_mobs(&mut batch, &mut light, target, false)?;
    let spawn = generator.draft_captured_empty_spawn(&batch, &light, saved_pos, false, 42)?;
    assert!(optional_tags_match(
        unique_root_field(lit.document(), "structures")?,
        unique_root_field(spawn.document(), "structures")?,
    ));
    assert!(
        CapturedPostprocessingSpawn::Empty(&spawn)
            .entity_candidates(&batch, true)?
            .is_none()
    );
    let proof = generator.convert_captured_heightmaps(&batch, &light, &spawn)?;
    let field = |name| -> Result<Tag> {
        Ok(unique_root_field(spawn.document(), name)?
            .context("spawn field missing")?
            .clone())
    };
    let parts = native_session::worldgen::PostprocessedChunkComponents {
        sections: field("sections")?,
        heightmaps: proof.heightmaps().to_tag()?,
        block_ticks: field("block_ticks")?,
        fluid_ticks: field("fluid_ticks")?,
        block_entities: field("block_entities")?,
        // This draft checks serialization only; entity completeness is unknown.
        entity_records: Some(Arc::new(Vec::new())),
    };
    let (full, _) = assemble_captured_mixed_full_chunk(
        target,
        generator.lighting.min_y,
        generator.lighting.height,
        42,
        Some(&saved),
        unique_root_field(spawn.document(), "structures")?,
        &parts,
        None,
    )?;
    assert_eq!(full.value.get("example:root"), Some(&Tag::Int(73)));
    let treasure = ResourceId::parse("example:treasure")?;
    let placed = batch
        .treasure_starts
        .get(&(treasure, target))
        .context("resumed treasure start missing")?;
    let java_chunk = verify_treasure_with_java(game, &full, target, placed.placement.bounds.min)?;
    assert!(unique_root_field(&java_chunk, "structures")?.is_some());
    assert_eq!(std::fs::read(region_path)?, original_region);
    Ok(())
}
