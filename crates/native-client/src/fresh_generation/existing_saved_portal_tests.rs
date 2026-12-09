use super::*;
use native_core::beardifier::TerrainAdjustment;
use native_persistence::nbt::TagType;
use native_resources::{
    ruined_portal::{GenerationPoint, InitialSelection, Setup, VerticalPlacement},
    structure_transform::{Mirror, Rotation, bounding_box},
};
use native_session::worldgen::{
    PreparedStructureStart,
    ruined_portal::{PreparedStart, SavedRuinedPortalPiece},
    saved_structure_starts::RestoredStructurePiece,
    structure_batch::PlannedStructureStart,
};
use native_world::loaded::ChunkPos;

fn start(position: [i32; 3]) -> Result<PreparedStart> {
    let size = [4, 4, 4];
    let pivot = [2, 0, 2];
    let selection = InitialSelection {
        setup_index: 0,
        air_pocket: false,
        template: ResourceId::parse("example:portal")?,
        rotation: Rotation::None,
        mirror: Mirror::None,
    };
    let setup = Setup {
        placement: VerticalPlacement::OnLandSurface,
        air_pocket_probability: 0.0,
        mossiness: 0.2,
        overgrown: false,
        vines: false,
        can_be_cold: false,
        replace_with_blackstone: false,
        weight: 1.0,
    };
    let point = GenerationPoint {
        position,
        pivot,
        bounds: bounding_box(size, position, Mirror::None, Rotation::None, pivot)?,
    };
    let piece = SavedRuinedPortalPiece::capture(&selection, &setup, &point, size, false)?;
    let list = |element_type, values| Tag::List {
        element_type,
        values,
    };
    let template =
        native_persistence::structure_template::StructureTemplate::from_document(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "size".into(),
                    list(TagType::Int, size.into_iter().map(Tag::Int).collect()),
                ),
                (
                    "palette".into(),
                    list(
                        TagType::Compound,
                        vec![Tag::Compound(vec![(
                            "id".into(),
                            Tag::String("minecraft:stone".into()),
                        )])],
                    ),
                ),
                ("blocks".into(), list(TagType::Compound, vec![])),
                ("entities".into(), list(TagType::Compound, vec![])),
            ]),
        })?;
    Ok(PreparedStart {
        chunk: [-1, 2],
        point,
        terrain_adjustment: TerrainAdjustment::None,
        template: Arc::new(template),
        piece,
    })
}

#[test]
fn saved_portal_filter_and_updates_preserve_the_original_piece() -> Result<()> {
    let target = ChunkPos { x: -1, z: 2 };
    let original = start([-1, 70, 47])?;
    let touching = RestoredStructurePiece::RuinedPortal(original.piece.clone());
    assert!(ruined_portal_may_touch_chunk(target, &[touching])?);
    let outside = RestoredStructurePiece::RuinedPortal(start([0, 70, 32])?.piece);
    assert!(!ruined_portal_may_touch_chunk(target, &[outside])?);
    let wrong = RestoredStructurePiece::BuriedTreasure(original.point.bounds);
    assert!(ruined_portal_may_touch_chunk(target, &[wrong]).is_err());
    assert!(ruined_portal_may_touch_chunk(ChunkPos { x: i32::MAX, z: 0 }, &[]).is_err());

    struct Data;
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(Some(br#"{"step":"surface_structures"}"#.to_vec()))
        }
        fn list_data(&mut self, _: &str) -> Result<Vec<ResourceId>> {
            Ok(vec![ResourceId::parse("example:ruined_portal")?])
        }
    }
    let id = ResourceId::parse("example:ruined_portal")?;
    let key = (id.clone(), target);
    let mut plan = SavedStructurePlan {
        schedule: Some(Arc::new(
            native_resources::structure_decoration::StructureDecorationSchedule::load(&mut Data)?,
        )),
        starts: BTreeMap::new(),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::new(),
        generated: BTreeMap::new(),
        portals: BTreeMap::from([(key.clone(), original.clone())]),
        shipwrecks: BTreeMap::new(),
        order: vec![(id, vec![key.clone()])],
    };
    assert!(plan.planned().is_err());
    assert!(matches!(
        plan.planned_mixed()?[0].starts[0],
        PlannedStructureStart::RuinedPortal(_)
    ));
    let mut changed = original.clone();
    changed.point.position[0] += 1;
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::RuinedPortal(changed)]])
            .is_err()
    );
    assert_eq!(plan.portals[&key].point, original.point);
    plan.apply_mixed_updates(vec![vec![PreparedStructureStart::RuinedPortal(
        original.clone(),
    )]])?;
    assert!(Arc::ptr_eq(
        &plan.portals[&key].template,
        &original.template
    ));
    Ok(())
}

#[test]
fn mixed_saved_and_generated_starts_keep_order_and_commit_atomically() -> Result<()> {
    use native_core::beardifier::BoundingBox;
    use native_resources::structure_start::{SimpleStructureKind, SimpleStructureStart};

    struct Data;
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(Some(br#"{"step":"surface_structures"}"#.to_vec()))
        }
        fn list_data(&mut self, _: &str) -> Result<Vec<ResourceId>> {
            Ok(vec![ResourceId::parse("minecraft:buried_treasure")?])
        }
    }

    let id = ResourceId::parse("minecraft:buried_treasure")?;
    let saved_pos = ChunkPos { x: -1, z: 0 };
    let generated_pos = ChunkPos { x: 0, z: 0 };
    let make_start = |position: ChunkPos, x| SimpleStructureStart {
        kind: SimpleStructureKind::BuriedTreasure,
        chunk: [position.x, position.z],
        generation_point: [x, 90, 9],
        orientation: None,
        bounds: BoundingBox::new([x, 90, 9], [x, 90, 9]).unwrap(),
        terrain_adjustment: TerrainAdjustment::None,
    };
    let saved = make_start(saved_pos, -7);
    let generated = make_start(generated_pos, 9);
    let source = Arc::new(NamedTag {
        name: "".into(),
        value: Tag::Compound(Vec::new()),
    });
    let saved_key = (id.clone(), saved_pos);
    let generated_key = (id.clone(), generated_pos);
    let mut plan = SavedStructurePlan {
        schedule: Some(Arc::new(
            native_resources::structure_decoration::StructureDecorationSchedule::load(&mut Data)?,
        )),
        starts: BTreeMap::from([(
            saved_key.clone(),
            ResumedTreasureStart {
                source: Arc::clone(&source),
                original: Tag::Compound(Vec::new()),
                references: 0,
                placement: saved.clone(),
            },
        )]),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::new(),
        portals: BTreeMap::new(),
        shipwrecks: BTreeMap::new(),
        generated: BTreeMap::from([(
            generated_key.clone(),
            PreparedStructureStart::Simple(generated.clone()),
        )]),
        order: vec![(id, vec![saved_key.clone(), generated_key.clone()])],
    };
    let planned = plan.planned_mixed()?;
    assert_eq!(planned[0].starts[0].chunk(), [saved_pos.x, saved_pos.z]);
    assert_eq!(
        planned[0].starts[1].chunk(),
        [generated_pos.x, generated_pos.z]
    );
    drop(planned);

    let mut saved_update = saved.clone();
    saved_update.bounds = BoundingBox::new([-7, 63, 9], [-7, 63, 9]).unwrap();
    let mut wrong_source = generated.clone();
    wrong_source.chunk[0] += 1;
    assert!(
        plan.apply_mixed_updates(vec![vec![
            PreparedStructureStart::Simple(saved_update.clone()),
            PreparedStructureStart::Simple(wrong_source),
        ]])
        .is_err()
    );
    assert_eq!(plan.starts[&saved_key].placement.bounds, saved.bounds);
    let PreparedStructureStart::Simple(unchanged) = &plan.generated[&generated_key] else {
        unreachable!()
    };
    assert_eq!(unchanged.bounds, generated.bounds);

    let mut generated_update = generated;
    generated_update.bounds = BoundingBox::new([9, 62, 9], [9, 62, 9]).unwrap();
    plan.apply_mixed_updates(vec![vec![
        PreparedStructureStart::Simple(saved_update.clone()),
        PreparedStructureStart::Simple(generated_update.clone()),
    ]])?;
    assert_eq!(
        plan.starts[&saved_key].placement.bounds,
        saved_update.bounds
    );
    assert!(Arc::ptr_eq(&plan.starts[&saved_key].source, &source));
    let PreparedStructureStart::Simple(updated) = &plan.generated[&generated_key] else {
        unreachable!()
    };
    assert_eq!(updated.bounds, generated_update.bounds);
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and a private generated portal world"]
fn captured_saved_portal_start_is_restored_for_intersecting_chunks() -> Result<()> {
    use native_session::worldgen::{
        saved_structure_starts::RestoredStructureStart, schedule::GenerationStage,
        structure_references::restore_saved_structure_references,
    };

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_PORTAL_SAVED_WORLD")
            .context("private portal world is not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "portal test world is outside the private directory"
    );
    let temp = tempfile::Builder::new()
        .prefix("saved-portal-plan-")
        .tempdir_in(&root)?;
    let copy = temp.path().join("world");
    crate::generated_save_integration_tests::copy_private_world(&fixture, &copy)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut reader = WorldReader::open_for_session(&copy, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let source = ChunkPos { x: 20, z: 19 };
    let saved_source = native_persistence::world::ChunkPos {
        x: source.x,
        z: source.z,
    };
    let mut schedule = GenerationSchedule::new();
    schedule.request(source, GenerationStage::StructureStarts)?;
    let mut generator = prepare_existing_generator_for_schedule(&mut reader, &schedule, &game)?;
    let id = ResourceId::parse("minecraft:ruined_portal_ocean")?;
    let starts = generator.restore_saved_structure_starts(saved_source)?;
    let RestoredStructureStart::Present {
        pieces,
        original,
        adjustment,
        ..
    } = &starts[&id]
    else {
        anyhow::bail!("saved portal start is missing")
    };
    let [RestoredStructurePiece::RuinedPortal(piece)] = pieces.as_slice() else {
        anyhow::bail!("saved portal piece is missing")
    };
    let target = ChunkPos {
        x: (piece.bounds.min[0] + (piece.bounds.max[0] - piece.bounds.min[0] + 1) / 2)
            .div_euclid(16),
        z: (piece.bounds.min[2] + (piece.bounds.max[2] - piece.bounds.min[2] + 1) / 2)
            .div_euclid(16),
    };
    let packed = (u64::from(source.x as u32) | (u64::from(source.z as u32) << 32)) as i64;
    let references = Tag::Compound(vec![(
        "minecraft:ruined_portal_ocean".into(),
        Tag::LongArray(vec![packed]),
    )]);
    let make_references = |target| -> Result<_> {
        let restored =
            restore_saved_structure_references(target, Some(&references), |candidate| {
                Ok(candidate == &id)
            })?;
        ensure!(
            restored.discarded.is_empty(),
            "portal reference was discarded"
        );
        Ok(restored.references)
    };
    let plan = generator.prepare_captured_structure_plan(
        &BTreeMap::new(),
        None,
        None,
        &make_references(target)?,
        native_persistence::world::ChunkPos {
            x: target.x,
            z: target.z,
        },
    )?;
    let key = (id.clone(), source);
    let restored = &plan.portals[&key];
    assert_eq!(restored.piece, *piece);
    assert_eq!(restored.terrain_adjustment, *adjustment);
    assert!(matches!(
        plan.planned_mixed()?[0].starts[0],
        PlannedStructureStart::RuinedPortal(_)
    ));
    assert!(matches!(
        &generator.restore_saved_structure_starts(saved_source)?[&id],
        RestoredStructureStart::Present { original: after, .. } if after == original
    ));
    Ok(())
}

/// Exercise the captured feature executor with a real installed template,
/// including rollback when the prepared portal is inconsistent.
pub(super) fn exercise_captured_portal_execution(
    generator: &mut PreparedExistingGenerator,
    batch: &CapturedTerrainBatch,
    context: &SavedDecorationContext,
    target: ChunkPos,
    source: ChunkPos,
    y: i32,
) -> Result<()> {
    use native_session::worldgen::schedule::GenerationStage;

    let id = ResourceId::parse("minecraft:ruined_portal")?;
    let template_id = ResourceId::parse("minecraft:ruined_portal/portal_1")?;
    let template = native_persistence::structure_template::StructureTemplate::load(
        &mut generator.resources,
        &template_id,
    )?
    .context("portal template missing")?;
    let size = template.size;
    let position = [target.x * 16 + 2, y, target.z * 16 + 2];
    let pivot = [size[0] / 2, 0, size[2] / 2];
    let selection = InitialSelection {
        setup_index: 0,
        air_pocket: false,
        template: template_id,
        rotation: Rotation::None,
        mirror: Mirror::None,
    };
    let setup = Setup {
        placement: VerticalPlacement::OnLandSurface,
        air_pocket_probability: 0.0,
        mossiness: 0.2,
        overgrown: false,
        vines: false,
        can_be_cold: false,
        replace_with_blackstone: false,
        weight: 1.0,
    };
    let point = GenerationPoint {
        position,
        pivot,
        bounds: bounding_box(size, position, Mirror::None, Rotation::None, pivot)?,
    };
    let piece = SavedRuinedPortalPiece::capture(&selection, &setup, &point, size, false)?;
    let start = PreparedStart::from_saved_piece(
        &mut generator.resources,
        [source.x, source.z],
        TerrainAdjustment::None,
        &piece,
    )?;
    let schedule = Arc::new(
        native_resources::structure_decoration::StructureDecorationSchedule::load(
            &mut generator.resources,
        )?,
    );
    let key = (id.clone(), source);
    let plan = |portal| SavedStructurePlan {
        schedule: Some(Arc::clone(&schedule)),
        starts: BTreeMap::new(),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::new(),
        generated: BTreeMap::new(),
        portals: BTreeMap::from([(key.clone(), portal)]),
        shipwrecks: BTreeMap::new(),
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
        generated_references: BTreeMap::new(),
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
    bad.point.position[0] += 1;
    generator.generate_structures = true;
    let mut unavailable = UnavailableOceanPlacement {
        region_random: generator.generator.region_random(target),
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
    assert!(format!("{error:#}").contains("portal generation point differs"));
    assert!(Arc::ptr_eq(&before, &draft.terrain.snapshot()));
    assert_eq!(
        draft.schedule.completed(target),
        Some(GenerationStage::Terrain)
    );
    assert!(
        generator
            .run_captured_features_with_ocean_inner(
                &mut draft,
                context,
                Some(plan(start)),
                None,
                None,
                None,
                None,
                &mut unavailable,
            )?
            .is_empty()
    );
    generator.generate_structures = false;
    assert_eq!(
        draft.schedule.completed(target),
        Some(GenerationStage::Features)
    );
    let after = draft.terrain.snapshot();
    let mut changed = false;
    for y in point.bounds.min[1]..=point.bounds.max[1] {
        for z in point.bounds.min[2]..=point.bounds.max[2] {
            for x in point.bounds.min[0]..=point.bounds.max[0] {
                changed |= before.block(x, y, z) != after.block(x, y, z);
            }
        }
    }
    ensure!(changed, "saved portal did not change the captured terrain");
    Ok(())
}
