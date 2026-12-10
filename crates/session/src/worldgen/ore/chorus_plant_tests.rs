use super::{tests, *};
use native_world::loaded::{BLOCK_COUNT, Section};
use serde_json::json;

struct Data {
    support: &'static str,
}

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path == "data/minecraft/tags/block/supports_chorus_plant.json" {
            return Ok(Some(serde_json::to_vec(&json!({"values":[self.support]}))?));
        }
        if matches!(
            path,
            "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json"
        ) {
            return Ok(Some(
                br#"{"values":["minecraft:stone","minecraft:end_stone"]}"#.to_vec(),
            ));
        }
        tests::Data.read_data(path)
    }
}

struct EmptyPlacement;
impl PlacementEnvironment for EmptyPlacement {
    fn min_y(&self) -> i32 {
        0
    }
    fn heightmap(&mut self, _: &str, _: i32, _: i32) -> Result<i32> {
        bail!("unexpected heightmap")
    }
    fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
        bail!("unexpected biome")
    }
}

fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    }
}

fn setup(
    support: &'static str,
) -> (
    CarvedTerrainWorld,
    OreBlockTags,
    HeightmapTags,
    PlacedDecorationFeature,
) {
    let placement = PlacedFeature::decode(&json!({
        "feature":{"type":"minecraft:chorus_plant"}, "placement":[]
    }))
    .unwrap();
    let mut data = Data { support };
    let feature = PlacedDecorationFeature::from_placement(&mut data, placement, &mut |_| {
        bail!("unexpected block state")
    })
    .unwrap();
    let mut registry = tests::batch_registry();
    registry.extend(
        [
            "minecraft:end_stone",
            "minecraft:chorus_plant",
            "minecraft:chorus_flower",
            "minecraft:chest",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    let tags = OreBlockTags::load(&mut data, &registry, &feature.required_tags()).unwrap();
    let motion = HeightmapTags::load(&mut data, &registry).unwrap();
    let (mut terrain, _, _, _) = tests::fixture();
    terrain.height = 64;
    let world = Arc::make_mut(&mut terrain.world);
    let air = world.intern_state(state("air"));
    let end_stone = world.intern_state(state("end_stone"));
    for chunk in world.chunks.values_mut() {
        let chunk = Arc::make_mut(chunk);
        let blocks = Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
            .blocks
            .as_mut()
            .unwrap();
        for y in 0..8 {
            blocks[y * 256..(y + 1) * 256].fill(end_stone);
        }
        for y in 1..4 {
            chunk.sections.insert(
                y,
                Arc::new(Section {
                    blocks: Some(Box::new([air; BLOCK_COUNT])),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                }),
            );
        }
    }
    (terrain, tags, motion, feature)
}

#[test]
fn chorus_generation_uses_the_active_support_tag() -> Result<()> {
    for support in ["minecraft:end_stone", "minecraft:stone"] {
        let (mut terrain, tags, motion, feature) = setup(support);
        if support == "minecraft:stone" {
            let world = Arc::make_mut(&mut terrain.world);
            let stone = world.intern_state(state("stone"));
            world.set_block_id(8, 7, 8, stone)?;
        }
        let mut region =
            terrain.decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))?;
        let mut random = DecorationRandom::new(42);
        assert!(region.place_placed(
            &feature,
            &mut random,
            [8, 8, 8],
            0,
            64,
            &mut EmptyPlacement
        )?);
        region.finish()?;
        let root = terrain.snapshot().block(8, 8, 8).unwrap().clone();
        assert_eq!(root.name, "minecraft:chorus_plant");
        assert_eq!(
            root.properties.get("down").map(String::as_str),
            Some("true")
        );
    }
    Ok(())
}

#[test]
fn chorus_unknown_neighbors_and_converted_chunks_roll_back() -> Result<()> {
    for converted in [false, true] {
        let (mut terrain, tags, motion, feature) = setup("minecraft:end_stone");
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        } else {
            let world = Arc::make_mut(&mut terrain.world);
            let chest = world.intern_state(state("chest"));
            world.set_block_id(9, 9, 8, chest)?;
        }
        let before = terrain.snapshot();
        let mut random = DecorationRandom::new(42);
        let mut region =
            terrain.decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))?;
        assert!(
            region
                .place_placed(&feature, &mut random, [8, 8, 8], 0, 64, &mut EmptyPlacement)
                .is_err()
        );
        assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn chorus_chunks_and_heightmaps_match_java() -> Result<()> {
    use std::{path::PathBuf, process::Command};
    #[derive(Default)]
    struct Case {
        index: usize,
        x: i32,
        restricted: bool,
        seed: i64,
        placed: bool,
        next: i64,
        marks: usize,
        blocks: Vec<([i32; 3], String)>,
        heights: Vec<([i32; 2], [i32; 4])>,
    }
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let temp = tempfile::tempdir()?;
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
    let cp = std::env::join_paths(paths)?;
    let source = temp.path().join("ChorusPlantChunkOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/ChorusPlantChunkOracle.java"),
    )?;
    let compilation = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source)
        .output()?;
    ensure!(
        compilation.status.success(),
        "Java compilation: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-Xmx768m")
        .arg("-classpath")
        .arg(&cp)
        .arg("ChorusPlantChunkOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java chorus chunk oracle: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", index, x, restricted, seed, placed, next, marks] => cases.push(Case {
                index: index.parse()?,
                x: x.parse()?,
                restricted: restricted.parse()?,
                seed: seed.parse()?,
                placed: placed.parse()?,
                next: next.parse()?,
                marks: marks.parse()?,
                ..Case::default()
            }),
            ["B", x, y, z, block] => cases
                .last_mut()
                .context("block before case")?
                .blocks
                .push(([x.parse()?, y.parse()?, z.parse()?], (*block).into())),
            ["H", x, z, surface, ocean, motion, no_leaves] => cases
                .last_mut()
                .context("height before case")?
                .heights
                .push((
                    [x.parse()?, z.parse()?],
                    [
                        surface.parse()?,
                        ocean.parse()?,
                        motion.parse()?,
                        no_leaves.parse()?,
                    ],
                )),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 12);
    for case in cases {
        assert_eq!(case.blocks.len(), 9248);
        assert_eq!(case.heights.len(), 289);
        let (mut terrain, tags, motion, feature) = setup("minecraft:end_stone");
        let writable = if case.restricted {
            BTreeSet::from([ChunkPos { x: 0, z: 0 }])
        } else {
            terrain.snapshot().chunks.keys().copied().collect()
        };
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        for ([x, z], _) in &case.heights {
            for kind in 0..4 {
                region.final_height(kind, *x, *z)?;
            }
        }
        let mut random = DecorationRandom::new(case.seed);
        assert_eq!(
            region.place_placed(
                &feature,
                &mut random,
                [case.x, 8, 8],
                0,
                64,
                &mut EmptyPlacement
            )?,
            case.placed,
            "case {}",
            case.index
        );
        assert_eq!(random.next_long(), case.next, "case {}", case.index);
        for ([x, z], expected) in &case.heights {
            let mut heights = [0; 4];
            for (kind, height) in heights.iter_mut().enumerate() {
                *height = region.final_height(kind, *x, *z)?;
            }
            assert_eq!(&heights, expected, "case {}, height {x},{z}", case.index);
        }
        region.finish()?;
        let snapshot = terrain.snapshot();
        for (pos, expected) in &case.blocks {
            let block = snapshot
                .block(pos[0], pos[1], pos[2])
                .context("generated chorus block missing")?;
            let mut actual = format!("{}|", block.name);
            for (name, value) in &block.properties {
                actual.push_str(&format!("{name}={value};"));
            }
            assert_eq!(&actual, expected, "case {}, block {pos:?}", case.index);
        }
        let marks: usize = terrain
            .feature_postprocessing
            .values()
            .map(|marks| marks.sections().iter().map(Vec::len).sum::<usize>())
            .sum();
        assert_eq!(marks, case.marks);
    }
    Ok(())
}
