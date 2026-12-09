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
        shipwrecks: BTreeMap::from([(key.clone(), original.clone())]),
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
    assert_eq!(plan.shipwrecks[&key].piece, original.piece);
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
        &plan.shipwrecks[&key].template,
        &original.template
    ));
    let mut oversized = original.clone();
    Arc::make_mut(&mut oversized.template).size = [33, 4, 5];
    oversized.bounds = oversized.piece.bounds(oversized.template.size)?;
    oversized.height_adjusted = false;
    assert!(shipwreck_height_is_stable(&oversized));
    plan.shipwrecks.insert(key.clone(), oversized.clone());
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
    plan.shipwrecks.insert(key, unaligned.clone());
    assert!(
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::Shipwreck(unaligned)]])
            .is_err()
    );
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
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("xPos".into(), Tag::Int(source.x)),
                ("zPos".into(), Tag::Int(source.z)),
                (
                    "Status".into(),
                    Tag::String("minecraft:structure_starts".into()),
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
                        (
                            "starts".into(),
                            Tag::Compound(vec![("minecraft:shipwreck".into(), start_tag.clone())]),
                        ),
                        ("References".into(), Tag::Compound(Vec::new())),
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
    assert!(plan.shipwrecks[&key].height_adjusted);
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
