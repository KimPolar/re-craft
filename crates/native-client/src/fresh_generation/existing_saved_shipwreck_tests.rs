use super::*;
use native_core::beardifier::{BoundingBox, TerrainAdjustment};
use native_persistence::structure_template::StructureTemplate;
use native_resources::{shipwreck::Piece, structure_transform::Rotation};
use native_session::worldgen::{
    saved_structure_starts::RestoredStructurePiece,
    shipwreck::{PreparedStart, SavedShipwreckPiece},
};
use native_world::loaded::ChunkPos;

fn prepared_piece(x: i32, z: i32, rotation: Rotation, adjusted: bool) -> Result<PreparedStart> {
    let piece = Piece {
        template: "minecraft:shipwreck/with_mast".into(),
        position: [x, 64, z],
        rotation,
        beached: false,
    };
    let template = Arc::new(StructureTemplate {
        document: NamedTag {
            name: "".into(),
            value: Tag::Compound(Vec::new()),
        },
        data_version: Some(5023),
        size: [7, 4, 5],
        palettes: Vec::new(),
        blocks: Vec::new(),
        entities: Vec::new(),
    });
    let start = PreparedStart {
        chunk: [x.div_euclid(16), z.div_euclid(16)],
        generation_point: piece.position,
        terrain_adjustment: TerrainAdjustment::None,
        bounds: piece.bounds(template.size)?,
        piece,
        template,
        height_adjusted: adjusted,
    };
    Ok(start)
}

fn saved_piece(x: i32, z: i32, rotation: Rotation) -> Result<RestoredStructurePiece> {
    Ok(RestoredStructurePiece::Shipwreck(
        SavedShipwreckPiece::capture(&prepared_piece(x, z, rotation, false)?)?,
    ))
}

fn resumed_shipwreck(placement: PreparedStart) -> Result<ResumedShipwreckStart> {
    let original = placement.to_tag(&ResourceId::parse("minecraft:shipwreck")?)?;
    Ok(ResumedShipwreckStart {
        source: Arc::new(NamedTag {
            name: "".into(),
            value: Tag::Compound(Vec::new()),
        }),
        original,
        references: 0,
        placement,
        changed: false,
    })
}

#[test]
fn saved_shipwreck_filter_handles_boundaries_and_unknown_pieces() -> Result<()> {
    let target = ChunkPos { x: -1, z: 2 };
    assert!(shipwreck_may_touch_chunk(
        target,
        &[saved_piece(-1, 47, Rotation::None)?]
    )?);
    assert!(!shipwreck_may_touch_chunk(
        target,
        &[saved_piece(0, 32, Rotation::None)?]
    )?);
    let unknown = RestoredStructurePiece::BuriedTreasure(
        BoundingBox::new([0; 3], [1; 3]).map_err(anyhow::Error::msg)?,
    );
    assert!(shipwreck_may_touch_chunk(target, &[unknown]).is_err());
    assert!(shipwreck_may_touch_chunk(ChunkPos { x: i32::MAX, z: 0 }, &[]).is_err());
    Ok(())
}

#[test]
fn saved_shipwreck_plan_preserves_aligned_state_and_rejects_mutations() -> Result<()> {
    use native_session::worldgen::{
        PreparedStructureStart, structure_batch::PlannedStructureStart,
    };
    struct Data;
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(Some(br#"{"step":"surface_structures"}"#.to_vec()))
        }
        fn list_data(&mut self, _: &str) -> Result<Vec<ResourceId>> {
            Ok(vec![ResourceId::parse("minecraft:shipwreck")?])
        }
    }
    let id = ResourceId::parse("minecraft:shipwreck")?;
    let position = ChunkPos { x: -1, z: 2 };
    let key = (id.clone(), position);
    let original = prepared_piece(-16, 32, Rotation::Clockwise90, true)?;
    let mut plan = SavedStructurePlan {
        schedule: Some(Arc::new(
            native_resources::structure_decoration::StructureDecorationSchedule::load(&mut Data)?,
        )),
        starts: BTreeMap::new(),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::new(),
        portals: BTreeMap::new(),
        shipwrecks: BTreeMap::from([(key.clone(), resumed_shipwreck(original.clone())?)]),
        generated: BTreeMap::new(),
        order: vec![(id, vec![key.clone()])],
    };
    assert!(plan.needs_shipwreck());
    assert!(plan.planned().is_err());
    assert!(matches!(
        plan.planned_mixed()?[0].starts[0],
        PlannedStructureStart::Shipwreck(_)
    ));
    let mut changed = original.clone();
    changed.piece.position[1] -= 1;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(changed)]])
            .is_err()
    );
    assert_eq!(plan.shipwrecks[&key].placement.piece, original.piece);
    let mut changed = original.clone();
    changed.height_adjusted = false;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(changed)]])
            .is_err()
    );
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(
        original.clone(),
    )]])?;
    assert!(Arc::ptr_eq(
        &plan.shipwrecks[&key].placement.template,
        &original.template
    ));
    let mut oversized = original.clone();
    Arc::make_mut(&mut oversized.template).size = [33, 4, 5];
    oversized.bounds = oversized.piece.bounds(oversized.template.size)?;
    oversized.height_adjusted = false;
    assert!(shipwreck_height_is_stable(&oversized));
    plan.shipwrecks
        .insert(key.clone(), resumed_shipwreck(oversized.clone())?);
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(
        oversized.clone(),
    )]])?;
    let mut wrong = oversized.clone();
    wrong.height_adjusted = true;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(wrong)]])
            .is_err()
    );
    let mut unaligned = original;
    unaligned.height_adjusted = false;
    assert!(!shipwreck_height_is_stable(&unaligned));
    plan.shipwrecks
        .insert(key.clone(), resumed_shipwreck(unaligned.clone())?);
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(
        unaligned.clone(),
    )]])?;
    assert!(!plan.shipwrecks[&key].changed);
    let mut aligned = unaligned.clone();
    aligned.height_adjusted = true;
    aligned.piece.position[1] = 48;
    aligned.bounds = aligned.piece.bounds(aligned.template.size)?;
    let mut wrong = aligned.clone();
    wrong.piece.position[0] += 1;
    wrong.bounds = wrong.piece.bounds(wrong.template.size)?;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(wrong)]])
            .is_err()
    );
    assert!(!plan.shipwrecks[&key].changed);
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(
        aligned.clone(),
    )]])?;
    assert!(plan.shipwrecks[&key].changed);
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(
        aligned.clone(),
    )]])?;
    let mut wrong = aligned.clone();
    wrong.piece.position[1] += 1;
    wrong.bounds = wrong.piece.bounds(wrong.template.size)?;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(wrong)]])
            .is_err()
    );
    assert_eq!(plan.shipwrecks[&key].placement.piece, aligned.piece);
    Ok(())
}

/// Exercise two captured feature passes using the installed template. The
/// original tag here is synthetic; source-bound drafting is checked separately.
pub(super) fn exercise_captured_shipwreck_execution(
    generator: &mut PreparedExistingGenerator,
    batch: &CapturedTerrainBatch,
    context: &SavedDecorationContext,
    first: ChunkPos,
    source: ChunkPos,
) -> Result<()> {
    use native_session::worldgen::schedule::GenerationStage;

    let id = ResourceId::parse("minecraft:shipwreck")?;
    let template = Arc::new(
        StructureTemplate::load(
            &mut generator.resources,
            &ResourceId::parse("minecraft:shipwreck/with_mast")?,
        )?
        .context("shipwreck template missing")?,
    );
    let piece = Piece {
        template: "minecraft:shipwreck/with_mast".into(),
        position: [source.x * 16, 90, source.z * 16],
        rotation: Rotation::Counterclockwise90,
        beached: false,
    };
    let placement = PreparedStart {
        chunk: [source.x, source.z],
        generation_point: piece.position,
        terrain_adjustment: TerrainAdjustment::None,
        bounds: piece.bounds(template.size)?,
        piece,
        template,
        height_adjusted: false,
    };
    ensure!(
        placement.bounds.min[0] <= first.x * 16 + 15
            && placement.bounds.max[0] >= source.x * 16
            && placement.bounds.min[2] <= first.z * 16 + 15
            && placement.bounds.max[2] >= first.z * 16,
        "test shipwreck does not span both feature chunks"
    );
    let source_pos = native_persistence::world::ChunkPos {
        x: source.x,
        z: source.z,
    };
    let source_document = Arc::clone(
        batch.sources[&source_pos]
            .as_ref()
            .context("saved source missing")?,
    );
    let start = ResumedShipwreckStart {
        source: source_document,
        original: placement.to_tag(&id)?,
        references: 0,
        placement,
        changed: false,
    };
    let schedule = Arc::new(
        native_resources::structure_decoration::StructureDecorationSchedule::load(
            &mut generator.resources,
        )?,
    );
    let key = (id.clone(), source);
    let plan = |start: ResumedShipwreckStart| SavedStructurePlan {
        schedule: Some(Arc::clone(&schedule)),
        starts: BTreeMap::new(),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::new(),
        portals: BTreeMap::new(),
        shipwrecks: BTreeMap::from([(key.clone(), start)]),
        generated: BTreeMap::new(),
        order: vec![(id.clone(), vec![key.clone()])],
    };
    let mut biomes = generator.generator.biome_neighborhood()?;
    for (pos, _) in batch.schedule.requirements() {
        if let Some(biome) = batch.biomes.chunk([pos.x, pos.z]) {
            biomes.insert(Arc::clone(biome))?;
        }
    }
    let mut draft = CapturedTerrainBatch {
        identity: Arc::clone(&batch.identity),
        schedule: batch.schedule.clone(),
        biomes,
        terrain: batch.terrain.clone(),
        sources: batch.sources.clone(),
        saved_stages: batch.saved_stages.clone(),
        generated_references: batch.generated_references.clone(),
        generated_starts: batch.generated_starts.clone(),
        treasure_starts: batch.treasure_starts.clone(),
        mineshaft_starts: batch.mineshaft_starts.clone(),
        ocean_starts: batch.ocean_starts.clone(),
        shipwreck_starts: batch.shipwreck_starts.clone(),
        feature_entity_sources: ResumedFeatureEntitySources::default(),
        revision: Arc::clone(&batch.revision),
    };
    let before = draft.terrain.snapshot();
    let mut bad = start.clone();
    bad.original = Tag::Compound(Vec::new());
    generator.generate_structures = true;
    let mut unavailable = UnavailableOceanPlacement {
        region_random: generator.generator.region_random(first),
    };
    let error = generator
        .run_captured_features_with_ocean_inner(
            &mut draft,
            context,
            Some(plan(bad)),
            None,
            None,
            None,
            None,
            &mut unavailable,
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("missing or invalid structure integer references"),
        "unexpected shipwreck placement failure: {error:#}"
    );
    assert!(Arc::ptr_eq(&before, &draft.terrain.snapshot()));
    assert_eq!(
        draft.schedule.completed(first),
        Some(GenerationStage::Terrain)
    );
    assert!(draft.shipwreck_starts.is_empty());

    generator.run_captured_features_with_ocean_inner(
        &mut draft,
        context,
        Some(plan(start)),
        None,
        None,
        None,
        None,
        &mut unavailable,
    )?;
    assert_eq!(
        draft.schedule.completed(first),
        Some(GenerationStage::Features)
    );
    let aligned = draft.shipwreck_starts[&key].clone();
    assert!(aligned.changed && aligned.placement.height_adjusted);
    assert!(draft.has_retained_structure_sources());
    let height = aligned.placement.piece.position[1];
    assert_ne!(height, 90);
    let mut second_biomes = generator.generator.biome_neighborhood()?;
    for dz in -1..=1 {
        for dx in -1..=1 {
            let biome = draft
                .biomes
                .chunk([source.x + dx, source.z + dz])
                .context("second feature biome missing")?;
            second_biomes.insert(Arc::clone(biome))?;
        }
    }
    let second_context = SavedDecorationContext {
        identity: Arc::clone(&generator.identity),
        position: source_pos,
        schedule: Arc::clone(&context.schedule),
        biomes: second_biomes,
    };
    generator.run_captured_features_with_ocean_inner(
        &mut draft,
        &second_context,
        Some(plan(aligned.clone())),
        None,
        None,
        None,
        None,
        &mut unavailable,
    )?;
    generator.generate_structures = false;
    assert_eq!(
        draft.schedule.completed(source),
        Some(GenerationStage::Features)
    );
    assert_eq!(
        draft.shipwreck_starts[&key].placement.piece.position[1],
        height
    );
    assert_eq!(
        draft.shipwreck_starts[&key].placement.bounds,
        aligned.placement.bounds
    );
    assert!(draft.shipwreck_starts[&key].changed);
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and a private generated world copy"]
fn captured_saved_shipwreck_plan_uses_copied_world() -> Result<()> {
    use native_persistence::nbt::TagType;
    use native_session::worldgen::{
        schedule::GenerationStage, structure_batch::PlannedStructureStart,
        structure_references::restore_saved_structure_references,
    };

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_SHIPWRECK_TEST_WORLD")
            .context("private shipwreck test world is not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let temp = tempfile::Builder::new()
        .prefix("saved-shipwreck-plan-")
        .tempdir_in(&root)?;
    let world = temp.path().join("world");
    crate::generated_save_integration_tests::copy_private_world(&fixture, &world)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let template_id = ResourceId::parse("minecraft:shipwreck/with_mast")?;
    let template = Arc::new(
        StructureTemplate::load(&mut resources, &template_id)?
            .context("installed shipwreck template missing")?,
    );
    ensure!(
        template.data_version == Some(5023),
        "wrong shipwreck template version"
    );
    ensure!(
        !native_resources::shipwreck::too_big_for_region(template.size),
        "test template is oversized"
    );
    let id = ResourceId::parse("minecraft:shipwreck")?;
    let aligned = ChunkPos { x: 2, z: 20 };
    let unaligned = ChunkPos { x: 3, z: 20 };
    let mut original_starts = BTreeMap::new();
    let mut original_treasure = None;
    for (source, adjusted) in [(aligned, true), (unaligned, false)] {
        let piece = Piece {
            template: "minecraft:shipwreck/with_mast".into(),
            position: [source.x * 16, 64, source.z * 16],
            rotation: Rotation::None,
            beached: false,
        };
        let start = PreparedStart {
            chunk: [source.x, source.z],
            generation_point: piece.position,
            terrain_adjustment: TerrainAdjustment::None,
            bounds: piece.bounds(template.size)?,
            piece,
            template: Arc::clone(&template),
            height_adjusted: adjusted,
        };
        let start_tag = start.to_tag(&id)?;
        let packed = (u64::from(source.x as u32) | (u64::from(source.z as u32) << 32)) as i64;
        let mut starts = vec![("minecraft:shipwreck".into(), start_tag.clone())];
        if !adjusted {
            let x = source.x * 16 + 9;
            let z = source.z * 16 + 9;
            let treasure = Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:buried_treasure".into())),
                ("ChunkX".into(), Tag::Int(source.x)),
                ("ChunkZ".into(), Tag::Int(source.z)),
                ("references".into(), Tag::Int(0)),
                (
                    "Children".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("id".into(), Tag::String("minecraft:btp".into())),
                            ("BB".into(), Tag::IntArray(vec![x, 90, z, x, 90, z])),
                            ("O".into(), Tag::Int(-1)),
                            ("GD".into(), Tag::Int(0)),
                        ])],
                    },
                ),
            ]);
            starts.push(("minecraft:buried_treasure".into(), treasure.clone()));
            original_treasure = Some(treasure);
        }
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("xPos".into(), Tag::Int(source.x)),
                ("zPos".into(), Tag::Int(source.z)),
                (
                    "Status".into(),
                    Tag::String("minecraft:structure_references".into()),
                ),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: Vec::new(),
                    },
                ),
                (
                    "structures".into(),
                    Tag::Compound(vec![
                        ("starts".into(), Tag::Compound(starts)),
                        (
                            "References".into(),
                            Tag::Compound(vec![(
                                "minecraft:shipwreck".into(),
                                Tag::LongArray(vec![packed]),
                            )]),
                        ),
                    ]),
                ),
                ("example:retain".into(), Tag::Int(17)),
            ]),
        };
        crate::generated_save_integration_tests::append_private_chunk(&world, source, &document)?;
        original_starts.insert(source, start_tag);
    }
    let mut reader = WorldReader::open_for_session(&world, DimensionId::parse("overworld")?)?;
    let mut schedule = GenerationSchedule::new();
    for source in [aligned, unaligned] {
        schedule.request(source, GenerationStage::StructureStarts)?;
    }
    let mut generator = prepare_existing_generator_for_schedule(&mut reader, &schedule, &game)?;
    let references = |source: ChunkPos, target: ChunkPos| -> Result<_> {
        let packed = (u64::from(source.x as u32) | (u64::from(source.z as u32) << 32)) as i64;
        let data = Tag::Compound(vec![(
            "minecraft:shipwreck".into(),
            Tag::LongArray(vec![packed]),
        )]);
        let restored = restore_saved_structure_references(target, Some(&data), |candidate| {
            Ok(candidate == &id)
        })?;
        ensure!(
            restored.discarded.is_empty(),
            "shipwreck reference was discarded"
        );
        Ok(restored.references)
    };
    let source_pos = native_persistence::world::ChunkPos {
        x: aligned.x,
        z: aligned.z,
    };
    let restored = generator.restore_saved_structure_starts(source_pos)?;
    let native_session::worldgen::saved_structure_starts::RestoredStructureStart::Present {
        original,
        pieces,
        ..
    } = &restored[&id]
    else {
        anyhow::bail!("saved shipwreck start missing")
    };
    assert_eq!(original, &original_starts[&aligned]);
    assert!(
        matches!(pieces.as_slice(), [RestoredStructurePiece::Shipwreck(piece)] if piece.height_adjusted)
    );
    let plan = generator.prepare_captured_structure_plan(
        &BTreeMap::new(),
        None,
        None,
        &references(aligned, aligned)?,
        source_pos,
    )?;
    let key = (id.clone(), aligned);
    assert!(plan.needs_shipwreck());
    assert!(plan.shipwrecks[&key].placement.height_adjusted);
    assert!(matches!(
        plan.planned_mixed()?[0].starts[0],
        PlannedStructureStart::Shipwreck(_)
    ));
    let block_ids = generator.resources.vanilla_block_ids()?;
    let registry = generator.resources.vanilla_generated_block_registry()?;
    let planned = plan.planned_mixed()?;
    let prepared = native_session::worldgen::PreparedJigsawResources::load(
        &planned,
        &mut generator.resources,
        &block_ids,
        &registry,
    )?;
    assert!(prepared.features().is_empty());
    let distant = ChunkPos {
        x: aligned.x + 6,
        z: aligned.z,
    };
    let distant_pos = native_persistence::world::ChunkPos {
        x: distant.x,
        z: distant.z,
    };
    let skipped = generator.prepare_captured_structure_plan(
        &BTreeMap::new(),
        None,
        None,
        &references(aligned, distant)?,
        distant_pos,
    )?;
    assert!(skipped.order.is_empty() && skipped.shipwrecks.is_empty());
    let unaligned_pos = native_persistence::world::ChunkPos {
        x: unaligned.x,
        z: unaligned.z,
    };
    let error = generator
        .prepare_captured_structure_plan(
            &BTreeMap::new(),
            None,
            None,
            &references(unaligned, unaligned)?,
            unaligned_pos,
        )
        .err()
        .context("unadjusted shipwreck was accepted")?;
    assert!(format!("{error:#}").contains("height adjustment state retention"));
    let mut retained = BTreeMap::new();
    let mut plan = generator.prepare_captured_structure_plan_with_generated(
        &BTreeMap::new(),
        None,
        None,
        Some(&retained),
        &references(unaligned, unaligned)?,
        unaligned_pos,
        None,
    )?;
    let key = (id.clone(), unaligned);
    let mut adjusted = plan.shipwrecks[&key].placement.clone();
    adjusted.piece.position[1] = 45;
    adjusted.bounds = adjusted.piece.bounds(adjusted.template.size)?;
    adjusted.height_adjusted = true;
    plan.apply_mixed_updates(vec![vec![
        native_session::worldgen::PreparedStructureStart::Shipwreck(adjusted.clone()),
    ]])?;
    retained.append(&mut plan.shipwrecks);
    let continued = generator.prepare_captured_structure_plan_with_generated(
        &BTreeMap::new(),
        None,
        None,
        Some(&retained),
        &references(unaligned, unaligned)?,
        unaligned_pos,
        None,
    )?;
    assert_eq!(continued.shipwrecks[&key].placement.piece, adjusted.piece);
    assert!(continued.shipwrecks[&key].changed);
    let draft = generator.draft_saved_structure_starts(
        &BTreeMap::new(),
        &retained,
        &BTreeMap::new(),
        &BTreeMap::new(),
        unaligned_pos,
    )?;
    let saved = draft
        .document()
        .value
        .get("structures")
        .unwrap()
        .get("starts")
        .unwrap()
        .get("minecraft:shipwreck")
        .unwrap();
    assert_eq!(
        saved,
        &native_session::worldgen::saved_structure_starts::draft_saved_shipwreck_start(
            &original_starts[&unaligned],
            &id,
            unaligned,
            0,
            &adjusted,
        )?
    );
    let mut stale = retained.clone();
    stale.get_mut(&key).unwrap().source = Arc::new((*retained[&key].source).clone());
    assert!(
        generator
            .prepare_captured_structure_plan_with_generated(
                &BTreeMap::new(),
                None,
                None,
                Some(&stale),
                &references(unaligned, unaligned)?,
                unaligned_pos,
                None,
            )
            .is_err()
    );
    assert!(
        generator
            .draft_saved_structure_starts(
                &BTreeMap::new(),
                &stale,
                &BTreeMap::new(),
                &BTreeMap::new(),
                unaligned_pos,
            )
            .is_err()
    );
    use native_resources::structure_start::{SimpleStructureKind, SimpleStructureStart};
    use native_session::worldgen::{
        BiomeNeighborhood, CarvedTerrainWorld, QuartBiomeChunk, materialize_carved_terrain,
    };
    let biome = QuartBiomeChunk::from_values(
        [unaligned.x, unaligned.z],
        0,
        0,
        16,
        vec![ResourceId::parse("minecraft:plains")?; 64],
    )?;
    let terrain = native_resources::surface_pass::SurfaceStageChunk {
        chunk_position: [unaligned.x, unaligned.z],
        min_y: 0,
        height: 16,
        states: vec![Arc::new(serde_json::json!("minecraft:air")); 4096],
        fluid_updates: vec![false; 4096],
        noise_postprocessing: None,
        surface_postprocessing: None,
        carver_postprocessing: None,
    };
    let terrain = CarvedTerrainWorld::new(materialize_carved_terrain(
        terrain,
        &biome,
        "minecraft:overworld",
        |_| {
            Ok(native_world::loaded::BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            })
        },
    )?);
    let source = Arc::clone(&retained[&key].source);
    let treasure_id = ResourceId::parse("minecraft:buried_treasure")?;
    let treasure_pos = [unaligned.x * 16 + 9, 50, unaligned.z * 16 + 9];
    let treasure_bounds =
        BoundingBox::new(treasure_pos, treasure_pos).map_err(anyhow::Error::msg)?;
    let treasure = ResumedTreasureStart {
        source: Arc::clone(&source),
        original: original_treasure.context("treasure fixture missing")?,
        references: 0,
        placement: SimpleStructureStart {
            kind: SimpleStructureKind::BuriedTreasure,
            chunk: [unaligned.x, unaligned.z],
            generation_point: treasure_pos,
            orientation: None,
            bounds: treasure_bounds,
            terrain_adjustment: TerrainAdjustment::None,
        },
    };
    let batch = CapturedTerrainBatch {
        identity: Arc::clone(&generator.identity),
        schedule: GenerationSchedule::new(),
        biomes: BiomeNeighborhood::new(0, 0, 16)?,
        terrain,
        sources: BTreeMap::from([(unaligned_pos, Some(source))]),
        saved_stages: BTreeMap::new(),
        generated_references: BTreeMap::new(),
        generated_starts: BTreeMap::new(),
        treasure_starts: BTreeMap::from([((treasure_id, unaligned), treasure)]),
        mineshaft_starts: BTreeMap::new(),
        ocean_starts: BTreeMap::new(),
        shipwreck_starts: retained.clone(),
        feature_entity_sources: ResumedFeatureEntitySources::default(),
        revision: Arc::new(()),
    };
    let point = adjusted.bounds.min;
    assert!(
        generator
            .captured_structures_at(&batch, point)?
            .contains(&id)
    );
    let outside = [point[0], adjusted.bounds.max[1] + 1, point[2]];
    assert!(
        !generator
            .captured_structures_at(&batch, outside)?
            .contains(&id)
    );
    let lookup = generator.capture_ruin_structure_lookup(
        &batch,
        &BTreeMap::new(),
        &BTreeMap::new(),
        unaligned,
    )?;
    let other = (ResourceId::parse("example:other")?, unaligned);
    assert!(lookup.resolve(point, &other, &[], &[])?.contains(&id));
    assert!(!lookup.resolve(outside, &other, &[], &[])?.contains(&id));
    let drafts = generator.draft_captured_structure_sources(&batch)?;
    assert_eq!(drafts.len(), 1);
    let combined = drafts[&unaligned].document();
    let starts = combined
        .value
        .get("structures")
        .unwrap()
        .get("starts")
        .unwrap();
    assert_eq!(starts.get("minecraft:shipwreck"), Some(saved));
    let Tag::List { values, .. } = starts
        .get("minecraft:buried_treasure")
        .unwrap()
        .get("Children")
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!(
        values[0].get("BB"),
        Some(&Tag::IntArray(
            treasure_pos.into_iter().chain(treasure_pos).collect(),
        ))
    );
    assert_eq!(combined.value.get("example:retain"), Some(&Tag::Int(17)));
    let mut save = native_persistence::save::WorldSavePlan::new();
    save.add_generation_context(&generator.context)?;
    generator.stage_captured_external_structure_sources(&batch, &drafts, &mut save, 42)?;
    assert_eq!(save.chunk_count(), 1);
    assert_eq!(
        generator.restore_saved_structure_starts(source_pos)?[&id]
            .terrain_pieces()?
            .len(),
        1
    );
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn saved_shipwreck_clip_and_randomness_match_java() -> Result<()> {
    use std::process::Command;

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let _verified = native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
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
    let source = temp.path().join("SavedShipwreckClipOracle.java");
    std::fs::write(
        &source,
        include_str!("../../tests/java/SavedShipwreckClipOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let results = temp.path().join("cases.txt");
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("SavedShipwreckClipOracle")
        .arg(&results)
        .output()?;
    ensure!(
        output.status.success(),
        "Java comparison failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::fs::read_to_string(results)?;
    let mut inside = false;
    let mut count = 0;
    for line in text.lines() {
        match line {
            "BEGIN_RESULT" => {
                inside = true;
                continue;
            }
            "END_RESULT" => {
                inside = false;
                break;
            }
            _ if !inside => continue,
            _ => {}
        }
        let fields = line.split_whitespace().collect::<Vec<_>>();
        ensure!(
            fields.len() == 7 && fields[0] == "C",
            "invalid Java case: {line:?}"
        );
        let x = fields[1].parse()?;
        let z = fields[2].parse()?;
        let rotation = match fields[3] {
            "NONE" => Rotation::None,
            "CLOCKWISE_90" => Rotation::Clockwise90,
            "CLOCKWISE_180" => Rotation::Clockwise180,
            "COUNTERCLOCKWISE_90" => Rotation::Counterclockwise90,
            _ => bail!("unknown Java rotation"),
        };
        let target = ChunkPos {
            x: fields[4].parse()?,
            z: fields[5].parse()?,
        };
        let calls: u8 = fields[6].parse()?;
        assert_eq!(
            shipwreck_may_touch_chunk(target, &[saved_piece(x, z, rotation)?])?,
            calls == 1,
            "origin ({x}, {z}), rotation {rotation:?}, target {target:?}"
        );
        count += 1;
    }
    assert!(!inside);
    assert_eq!(count, 4 * 8 * 6 * 6);
    Ok(())
}
