//! Compare an entire portal piece with the installed Java implementation.
use super::*;
use native_core::beardifier::{BoundingBox, TerrainAdjustment};
use native_persistence::{nbt, nbt::Tag, structure_template::StructureTemplate};
use native_resources::{
    heightmap_tags::HeightmapTags,
    packs::ResourceStack,
    ruined_portal::{GenerationPoint, InitialSelection, Setup, VerticalPlacement},
    structure_transform::{Mirror, Rotation, bounding_box},
};
use native_world::loaded::{BLOCK_COUNT, BlockStateId, SavedBlockTick, SavedFluidTick, Section};
use std::{collections::BTreeMap, path::PathBuf, process::Command};

fn canonicalize(tag: &mut Tag) {
    match tag {
        Tag::Compound(fields) => {
            for (_, value) in fields.iter_mut() {
                canonicalize(value);
            }
            fields.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        }
        Tag::List { values, .. } => values.iter_mut().for_each(canonicalize),
        _ => {}
    }
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn installed_ruined_portal_pieces_match_java_on_flat_terrain() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game)?;
    let blocks = resources.vanilla_block_ids()?;
    let registry = resources.vanilla_generated_block_registry()?;
    let motion = HeightmapTags::load(&mut resources, &blocks)?;
    let portal_resources = PortalPlacementResources::load(&mut resources, &blocks, &registry)?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("missing libraries")?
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
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/java/RuinedPortalPlacementOracle.java");
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(temp.path())
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    let mut cases = vec![
        (
            "portal_1".to_owned(),
            Rotation::None,
            "NONE",
            Mirror::None,
            "NONE",
            0,
            42,
        ),
        (
            "portal_2".to_owned(),
            Rotation::Clockwise90,
            "CLOCKWISE_90",
            Mirror::FrontBack,
            "FRONT_BACK",
            1,
            -1,
        ),
        (
            "portal_6".to_owned(),
            Rotation::Clockwise180,
            "CLOCKWISE_180",
            Mirror::None,
            "NONE",
            2,
            0,
        ),
        (
            "giant_portal_3".to_owned(),
            Rotation::Counterclockwise90,
            "COUNTERCLOCKWISE_90",
            Mirror::FrontBack,
            "FRONT_BACK",
            0,
            42,
        ),
    ];
    let rotations = [
        (Rotation::None, "NONE"),
        (Rotation::Clockwise90, "CLOCKWISE_90"),
        (Rotation::Clockwise180, "CLOCKWISE_180"),
        (Rotation::Counterclockwise90, "COUNTERCLOCKWISE_90"),
    ];
    let names = (1..=10)
        .map(|n| format!("portal_{n}"))
        .chain((1..=3).map(|n| format!("giant_portal_{n}")));
    for (index, name) in names.enumerate() {
        let (rotation, java_rotation) = rotations[index % rotations.len()];
        let (mirror, java_mirror) = if (index / 4) % 2 == 0 {
            (Mirror::None, "NONE")
        } else {
            (Mirror::FrontBack, "FRONT_BACK")
        };
        cases.push((
            name,
            rotation,
            java_rotation,
            mirror,
            java_mirror,
            (index % 3) as i32,
            [42, -1, 0, 173][index % 4],
        ));
    }
    let mut compared_entities = 0;
    let mut compared_ticks = 0;
    for (name, rotation, java_rotation, mirror, java_mirror, style, seed) in cases {
        let context = format!("{name}, {java_rotation}, {java_mirror}, style {style}, seed {seed}");
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("RuinedPortalPlacementOracle")
            .arg(version.join("26.3.jar"))
            .arg(&name)
            .arg(java_rotation)
            .arg(java_mirror)
            .arg(style.to_string())
            .arg(seed.to_string())
            .arg(temp.path())
            .output()?;
        ensure!(
            output.status.success(),
            "Java placement failed for {context}: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        let mut expected_blocks = BTreeMap::new();
        let mut expected_entities = BTreeMap::new();
        let mut expected_block_ticks = BTreeMap::<ChunkPos, Vec<SavedBlockTick>>::new();
        let mut expected_fluid_ticks = BTreeMap::<ChunkPos, Vec<SavedFluidTick>>::new();
        let mut expected_clip = None;
        let mut expected_random = None;
        for line in std::str::from_utf8(&output.stdout)?.lines() {
            let fields = line.split('\t').collect::<Vec<_>>();
            match fields.as_slice() {
                ["BLOCK", x, y, z, id, properties] => {
                    let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                    ensure!(
                        (-48..=63).contains(&pos[0])
                            && (0..48).contains(&pos[1])
                            && (-48..=63).contains(&pos[2]),
                        "Java block is outside the comparison region: {pos:?}"
                    );
                    ensure!(
                        expected_blocks
                            .insert(
                                pos,
                                BlockState {
                                    name: (*id).into(),
                                    properties: serde_json::from_str(properties)?,
                                }
                            )
                            .is_none(),
                        "duplicate Java block"
                    );
                }
                ["ENTITY", x, y, z, filename] => {
                    let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                    let mut data = nbt::read(&std::fs::read(temp.path().join(filename))?)?.value;
                    canonicalize(&mut data);
                    ensure!(
                        expected_entities.insert(pos, data).is_none(),
                        "duplicate Java entity"
                    );
                }
                ["BTICK", x, y, z, id, delay, priority] => {
                    let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                    let chunk = ChunkPos {
                        x: pos[0].div_euclid(16),
                        z: pos[2].div_euclid(16),
                    };
                    expected_block_ticks
                        .entry(chunk)
                        .or_default()
                        .push(SavedBlockTick {
                            block: (*id).into(),
                            position: pos,
                            delay: delay.parse()?,
                            priority: priority.parse()?,
                        });
                }
                ["FTICK", x, y, z, id, delay, priority] => {
                    let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                    let chunk = ChunkPos {
                        x: pos[0].div_euclid(16),
                        z: pos[2].div_euclid(16),
                    };
                    expected_fluid_ticks
                        .entry(chunk)
                        .or_default()
                        .push(SavedFluidTick {
                            fluid: (*id).into(),
                            position: pos,
                            delay: delay.parse()?,
                            priority: priority.parse()?,
                        });
                }
                ["CLIP", x0, y0, z0, x1, y1, z1] => {
                    let bounds = BoundingBox::new(
                        [x0.parse()?, y0.parse()?, z0.parse()?],
                        [x1.parse()?, y1.parse()?, z1.parse()?],
                    )
                    .map_err(anyhow::Error::msg)?;
                    ensure!(
                        expected_clip.replace(bounds).is_none(),
                        "duplicate Java clip"
                    );
                }
                ["RANDOM", value] => {
                    ensure!(
                        expected_random.replace(value.parse::<i64>()?).is_none(),
                        "duplicate Java random"
                    );
                }
                _ => {}
            }
        }
        ensure!(
            !expected_blocks.is_empty() && expected_clip.is_some() && expected_random.is_some(),
            "incomplete Java result: {context}"
        );

        let id = ResourceId::parse(&format!("minecraft:ruined_portal/{name}"))?;
        let template =
            StructureTemplate::load(&mut resources, &id)?.context("portal template missing")?;
        let selection = InitialSelection {
            setup_index: 0,
            air_pocket: false,
            template: id,
            rotation,
            mirror,
        };
        let setup = Setup {
            placement: if style == 2 {
                VerticalPlacement::InNether
            } else {
                VerticalPlacement::OnLandSurface
            },
            air_pocket_probability: 0.0,
            mossiness: if style == 2 { 0.0 } else { 0.8 },
            overgrown: style == 1,
            vines: style == 1,
            can_be_cold: false,
            replace_with_blackstone: style == 2,
            weight: 1.0,
        };
        let position = [0, 8, 0];
        let pivot = [template.size[0] / 2, 0, template.size[2] / 2];
        let bounds = bounding_box(template.size, position, mirror, rotation, pivot)?;
        let point = GenerationPoint {
            position,
            pivot,
            bounds,
        };
        let piece = super::super::super::ruined_portal::SavedRuinedPortalPiece::capture(
            &selection,
            &setup,
            &point,
            template.size,
            false,
        )?;
        let start = super::super::super::ruined_portal::PreparedStart {
            chunk: [0, 0],
            point,
            terrain_adjustment: TerrainAdjustment::None,
            template: Arc::new(template),
            piece,
        };
        let prepared = portal_resources.prepare(&mut resources, &start)?;
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        terrain.height = 48;
        let world = Arc::make_mut(&mut terrain.world);
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let base = world.chunks[&ChunkPos { x: 0, z: 0 }].as_ref().clone();
        for z in -3..=3 {
            for x in -3..=3 {
                let position = ChunkPos { x, z };
                let mut chunk = base.clone();
                chunk.position = position;
                for y in 1..3 {
                    chunk.sections.insert(
                        y,
                        Arc::new(Section {
                            blocks: Some(Box::new([BlockStateId(air.0); BLOCK_COUNT])),
                            biomes: None,
                            block_light: None,
                            sky_light: None,
                        }),
                    );
                }
                world.chunks.insert(position, Arc::new(chunk));
            }
        }
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut clip = BoundingBox::new([-32, 0, -32], [31, 47, 31]).map_err(anyhow::Error::msg)?;
        let mut random = DecorationRandom::new(seed);
        ensure!(
            prepared.place(&mut region, &start, &mut clip, &mut random)?,
            "portal not placed: {context}"
        );
        region.finish()?;
        assert_eq!(Some(clip), expected_clip, "clip: {context}");
        let world = terrain.snapshot();
        let air = BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        };
        let stone = BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        };
        let mut mismatches = Vec::new();
        let mut mismatch_count = 0;
        for y in 0..48 {
            for z in -48..=63 {
                for x in -48..=63 {
                    let pos = [x, y, z];
                    let expected =
                        expected_blocks
                            .get(&pos)
                            .unwrap_or(if y < 8 { &stone } else { &air });
                    let actual = world.block(x, y, z);
                    if actual != Some(expected) {
                        mismatch_count += 1;
                        if mismatches.len() < 8 {
                            mismatches.push((pos, actual.cloned(), expected.clone()));
                        }
                    }
                }
            }
        }
        ensure!(
            mismatch_count == 0,
            "{mismatch_count} block differences for {context}: {mismatches:?}"
        );
        let mut actual_entities = BTreeMap::new();
        for z in -3..=3 {
            for x in -3..=3 {
                let Tag::List { values, .. } =
                    terrain.generated_block_entity_data(ChunkPos { x, z }, &registry)?
                else {
                    bail!("missing generated block entity list")
                };
                for mut data in values {
                    let coordinate = |name| match data.get(name) {
                        Some(Tag::Int(value)) => Ok(*value),
                        _ => bail!("missing entity coordinate {name}"),
                    };
                    let pos = [coordinate("x")?, coordinate("y")?, coordinate("z")?];
                    canonicalize(&mut data);
                    ensure!(
                        actual_entities.insert(pos, data).is_none(),
                        "duplicate generated entity"
                    );
                }
            }
        }
        assert_eq!(
            actual_entities, expected_entities,
            "block entities: {context}"
        );
        let block_ticks: BTreeMap<_, _> = world
            .saved_block_ticks
            .iter()
            .filter(|(_, ticks)| !ticks.is_empty())
            .map(|(chunk, ticks)| (*chunk, ticks.clone()))
            .collect();
        let fluid_ticks: BTreeMap<_, _> = world
            .saved_fluid_ticks
            .iter()
            .filter(|(_, ticks)| !ticks.is_empty())
            .map(|(chunk, ticks)| (*chunk, ticks.clone()))
            .collect();
        assert_eq!(block_ticks, expected_block_ticks, "block ticks: {context}");
        assert_eq!(fluid_ticks, expected_fluid_ticks, "fluid ticks: {context}");
        compared_ticks += block_ticks.values().map(Vec::len).sum::<usize>()
            + fluid_ticks.values().map(Vec::len).sum::<usize>();
        compared_entities += actual_entities.len();
        assert_eq!(
            Some(random.next_long()),
            expected_random,
            "random: {context}"
        );
    }
    ensure!(
        compared_entities > 0,
        "no Java block entities were compared"
    );
    ensure!(compared_ticks > 0, "no Java scheduled ticks were compared");
    Ok(())
}
