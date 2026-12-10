use super::{tests, *};
use serde_json::json;

struct Data;
impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if matches!(
            path,
            "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json"
        ) {
            return Ok(Some(
                br#"{"values":["minecraft:stone","minecraft:diamond_ore","minecraft:basalt","minecraft:magma_block","minecraft:end_stone","minecraft:obsidian"]}"#
                    .to_vec(),
            ));
        }
        tests::Data.read_data(path)
    }
}
fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: match name {
            "basalt" => BTreeMap::from([("axis".into(), "y".into())]),
            "lava" => BTreeMap::from([("level".into(), "0".into())]),
            _ => BTreeMap::new(),
        },
    }
}
fn resolve(value: &Value) -> Result<BlockState> {
    let name = value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))
        .context("missing block")?;
    Ok(state(
        name.strip_prefix("minecraft:").context("invalid block")?,
    ))
}
fn setup() -> (CarvedTerrainWorld, OreBlockTags, HeightmapTags) {
    let (terrain, tags, _, _) = tests::fixture();
    let mut registry = tests::batch_registry();
    registry.extend([
        "minecraft:basalt".into(),
        "minecraft:netherrack".into(),
        "minecraft:chest".into(),
        "minecraft:magma_block".into(),
        "minecraft:lava".into(),
        "minecraft:end_stone".into(),
        "minecraft:obsidian".into(),
    ]);
    let motion = HeightmapTags::load(&mut Data, &registry).unwrap();
    (terrain, tags, motion)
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
fn placed(value: Value) -> PlacedDecorationFeature {
    let placement = PlacedFeature::decode(&json!({"feature":value,"placement":[]})).unwrap();
    PlacedDecorationFeature::from_placement(&mut Data, placement, &mut resolve).unwrap()
}
fn air() -> Value {
    json!({"type":"minecraft:matching_blocks","blocks":["minecraft:air"]})
}

#[test]
fn pillar_places_blocks_and_executes_nested_cap() {
    let feature = placed(
        json!({"type":"minecraft:single_block_pillar","block":{"id":"minecraft:basalt"},
        "can_replace":air(),"direction":"down","cap_feature":{
            "feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:basalt"}},
            "placement":[{"type":"minecraft:offset","x":1,"y":0,"z":0}]
        }}),
    );
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(42),
                [8, 12, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 13);
    region.finish().unwrap();
    let after = terrain.snapshot();
    for y in 8..=12 {
        assert_eq!(after.block(8, y, 8).unwrap(), &state("basalt"));
    }
    assert_eq!(after.block(9, 8, 8).unwrap(), &state("basalt"));
}

#[test]
fn projected_patch_writes_on_the_existing_floor() {
    let feature = placed(json!({"type":"minecraft:projected_random_patchy_square",
        "block":{"type":"minecraft:rule_based","rules":[{"if_true":{"type":"minecraft:not",
            "predicate":{"type":"minecraft:matching_blocks","offset":[0,-1,0],"blocks":["minecraft:air"]}},
            "then":{"id":"minecraft:basalt"}}]},
        "project_through":air(),"size":3,"max_projection_height":3}));
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(42),
                [8, 10, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    region.finish().unwrap();
    let after = terrain.snapshot();
    let count = (5..=11)
        .flat_map(|x| (5..=11).map(move |z| (x, z)))
        .filter(|&(x, z)| {
            after
                .block(x, 8, z)
                .is_some_and(|block| block.name == "minecraft:basalt")
        })
        .count();
    assert!(count > 0);
}

#[test]
fn pillar_rejects_unknown_or_converted_writes_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        if !converted {
            region
                .write_pillar_block([8, 8, 8], &state("basalt"))
                .unwrap();
        }
        let unsupported = if converted {
            state("basalt")
        } else {
            state("chest")
        };
        assert!(region.write_pillar_block([8, 9, 8], &unsupported).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

#[test]
fn replacement_blob_updates_generated_terrain() {
    let feature = placed(json!({"type":"minecraft:netherrack_replace_blobs",
        "target":"minecraft:stone","state":"minecraft:basalt","radius":1}));
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(42),
                [8, 12, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 8);
    let air_feature = placed(json!({"type":"minecraft:netherrack_replace_blobs",
        "target":"minecraft:stone","state":"minecraft:air","radius":0}));
    assert_eq!(region.final_height(0, 4, 4).unwrap(), 8);
    assert!(
        region
            .place_placed(
                &air_feature,
                &mut DecorationRandom::new(42),
                [4, 12, 4],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    assert_eq!(region.final_height(0, 4, 4).unwrap(), 7);
    region.finish().unwrap();
    let after = terrain.snapshot();
    for pos in [
        [8, 7, 8],
        [7, 7, 8],
        [8, 6, 8],
        [8, 7, 9],
        [8, 7, 7],
        [9, 7, 8],
    ] {
        assert_eq!(
            after.block(pos[0], pos[1], pos[2]).unwrap(),
            &state("basalt")
        );
    }
    assert_eq!(after.block(8, 8, 8).unwrap(), &state("air"));
    assert_eq!(after.block(4, 7, 4).unwrap(), &state("air"));
}

#[test]
fn replacement_blob_rejects_unknown_or_converted_writes_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        if !converted {
            region
                .write_blob_block([8, 7, 8], &state("basalt"))
                .unwrap();
        }
        let unsupported = if converted {
            state("basalt")
        } else {
            state("chest")
        };
        assert!(region.write_blob_block([8, 6, 8], &unsupported).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

#[test]
fn delta_writes_lava_and_marks_magma_postprocessing() {
    let feature = placed(
        json!({"type":"minecraft:delta_feature", "contents":"minecraft:lava",
        "rim":"minecraft:magma_block", "size":0, "rim_size":1}),
    );
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    let seed = (0..16)
        .find(|seed| DecorationRandom::new(*seed).next_double() < 0.9)
        .unwrap();
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(seed),
                [8, 7, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    assert_eq!(region.read([8, 7, 8]).unwrap(), state("magma_block"));
    assert_eq!(region.read([9, 7, 9]).unwrap(), state("lava"));
    assert!(
        region
            .write_delta_block([8, 7, 8], &state("magma_block"))
            .unwrap()
    );
    let mut expected = native_core::postprocessing::PostProcessing::new(0, 16).unwrap();
    expected.mark(8, 8, 8);
    expected.mark(8, 8, 8);
    assert_eq!(
        region.feature_marks[&ChunkPos { x: 0, z: 0 }].sections(),
        expected.sections()
    );
    region.finish().unwrap();
    let after = terrain.snapshot();
    assert_eq!(after.block(8, 7, 8).unwrap(), &state("magma_block"));
    assert_eq!(after.block(9, 7, 9).unwrap(), &state("lava"));
}

#[test]
fn delta_rejects_unknown_or_converted_writes_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        if !converted {
            region
                .write_delta_block([8, 7, 8], &state("magma_block"))
                .unwrap();
        }
        let unsupported = if converted {
            state("lava")
        } else {
            state("chest")
        };
        assert!(region.write_delta_block([8, 6, 8], &unsupported).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        assert!(terrain.feature_postprocessing.is_empty());
    }
}

#[test]
fn height_range_uses_generator_bounds_and_sea_level_in_prepared_decoration() {
    struct HeightFilterData {
        min: Value,
        max: Value,
    }
    impl ResourceProvider for HeightFilterData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path == "data/minecraft/worldgen/biome/plains.json" {
                let feature = json!({"feature":{"type":"minecraft:simple_block",
                    "to_place":{"id":"minecraft:basalt","properties":{"axis":"y"}}},
                    "placement":[{"type":"minecraft:offset","x":8,"y":8,"z":8},
                        {"type":"minecraft:block_predicate_filter","predicate":{
                            "type":"minecraft:height_range", "min_inclusive":self.min,
                            "max_inclusive":self.max}}]});
                return Ok(Some(serde_json::to_vec(&json!({"features":[[feature]]}))?));
            }
            Data.read_data(path)
        }
    }

    let cases = [
        (
            0,
            8,
            8,
            json!({"above_bottom":0}),
            json!({"below_top":0}),
            false,
        ),
        (
            0,
            9,
            8,
            json!({"above_bottom":0}),
            json!({"below_top":0}),
            true,
        ),
        (
            8,
            16,
            8,
            json!({"above_bottom":0}),
            json!({"relative_to_sea_level":0}),
            true,
        ),
        (
            9,
            16,
            8,
            json!({"above_bottom":0}),
            json!({"absolute":15}),
            false,
        ),
        (
            0,
            16,
            7,
            json!({"above_bottom":0}),
            json!({"relative_to_sea_level":0}),
            false,
        ),
    ];
    for (generator_min_y, generator_height, sea_level, min, max, expected) in cases {
        let mut data = HeightFilterData { min, max };
        let plains = ResourceId::parse("minecraft:plains").unwrap();
        let schedule = FeatureSchedule::load(&mut data, &[plains], &BTreeSet::new()).unwrap();
        let (_, _, neighborhood) = tests::scheduled_fixture(None);
        let mut plan = tests::fixture_plan(&schedule, &neighborhood);
        plan.generator_min_y = generator_min_y;
        plan.generator_height = generator_height;
        plan.sea_level = sea_level;
        let mut registry = tests::batch_registry();
        registry.extend([
            "minecraft:basalt".into(),
            "minecraft:magma_block".into(),
            "minecraft:end_stone".into(),
            "minecraft:obsidian".into(),
        ]);
        let prepared = PreparedDecoration::load(&mut data, &plan, &registry, &mut resolve).unwrap();
        let (mut terrain, _, _) = setup();
        let results = prepared.execute(&mut terrain, false).unwrap();
        assert_eq!(results, [expected]);
        let block = terrain.snapshot().block(8, 8, 8).unwrap().clone();
        assert_eq!(block, state(if expected { "basalt" } else { "air" }));
    }
}

#[test]
fn stepped_columns_use_height_context_and_active_support_tag() {
    struct Tags(bool);
    impl ResourceProvider for Tags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path == "data/minecraft/tags/block/cannot_place_basalt_pillar_on.json" {
                let value = if self.0 {
                    "minecraft:stone"
                } else {
                    "minecraft:bedrock"
                };
                return Ok(Some(serde_json::to_vec(&json!({"values":[value]}))?));
            }
            Data.read_data(path)
        }
    }
    let feature = placed(json!({"type":"minecraft:stepped_column_cluster",
        "block":{"id":"minecraft:basalt"},
        "continue_through":{"type":"minecraft:matching_blocks","blocks":"minecraft:basalt"},
        "can_replace":{"type":"minecraft:all_of","predicates":[
            {"type":"minecraft:matching_blocks","blocks":"minecraft:air"},
            {"type":"minecraft:height_range","min_inclusive":{"above_bottom":0},
                "max_inclusive":{"relative_to_sea_level":0}}]},
        "cannot_place_on":"#minecraft:cannot_place_basalt_pillar_on",
        "cluster_reach":2,"column_count":20,"column_reach":1,"height":3}));
    for forbidden in [false, true] {
        let (mut terrain, _, motion) = setup();
        let mut registry = tests::batch_registry();
        registry.extend([
            "minecraft:basalt".into(),
            "minecraft:bedrock".into(),
            "minecraft:magma_block".into(),
            "minecraft:end_stone".into(),
        ]);
        let tags =
            OreBlockTags::load(&mut Tags(forbidden), &registry, &feature.required_tags()).unwrap();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        region.predicate_height_context = Some(native_resources::height_provider::HeightContext {
            min_y: 0,
            height: 16,
            sea_level: 9,
        });
        let mut random = DecorationRandom::new(42);
        let placed = region
            .place_placed(&feature, &mut random, [8, 8, 8], 0, 16, &mut EmptyPlacement)
            .unwrap();
        assert_eq!(placed, !forbidden);
        if forbidden {
            assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
        }
        region.finish().unwrap();
        let world = terrain.snapshot();
        let mut count = 0;
        for z in 0..16 {
            for x in 0..16 {
                for y in 8..16 {
                    if world
                        .block(x, y, z)
                        .is_some_and(|block| block.name == "minecraft:basalt")
                    {
                        assert!(y <= 9);
                        count += 1;
                    }
                }
            }
        }
        assert_eq!(count > 0, !forbidden);
    }
}

#[test]
fn stepped_columns_reject_unknown_or_converted_writes_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        if !converted {
            region
                .write_stepped_block([8, 8, 8], &state("basalt"))
                .unwrap();
        }
        let unsupported = if converted {
            state("basalt")
        } else {
            state("chest")
        };
        assert!(region.write_stepped_block([8, 9, 8], &unsupported).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

#[test]
fn end_island_updates_generated_blocks_and_heightmaps() {
    let feature = placed(json!({"type":"minecraft:end_island"}));
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 8);
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(42),
                [8, 12, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 13);
    region.finish().unwrap();
    let world = terrain.snapshot();
    assert_eq!(world.block(8, 12, 8).unwrap(), &state("end_stone"));
    assert!(terrain.feature_postprocessing.is_empty());
}

#[test]
fn end_island_rejects_unknown_or_converted_writes_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        } else {
            let world = Arc::make_mut(&mut terrain.world);
            let chest = world.intern_state(state("chest"));
            world.set_block_id(8, 9, 8, chest).unwrap();
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        if !converted {
            region.write_end_stone([8, 8, 8]).unwrap();
        }
        let pos = if converted { [8, 8, 8] } else { [8, 9, 8] };
        assert!(region.write_end_stone(pos).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

#[test]
fn fixed_end_platform_updates_blocks_and_heightmaps_without_consuming_randomness() {
    let placement = PlacedFeature::decode(&json!({
        "feature":{"type":"minecraft:end_platform"},
        "placement":[{"type":"minecraft:fixed_placement","positions":[[8,9,8],[16,9,8]]}]
    }))
    .unwrap();
    let feature =
        PlacedDecorationFeature::from_placement(&mut Data, placement, &mut resolve).unwrap();
    let (mut terrain, tags, motion) = setup();
    let world = Arc::make_mut(&mut terrain.world);
    let stone = world.intern_state(state("end_stone"));
    world.set_block_id(8, 10, 8, stone).unwrap();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 11);
    let mut random = DecorationRandom::new(42);
    assert!(
        region
            .place_placed(&feature, &mut random, [0, 0, 0], 0, 16, &mut EmptyPlacement)
            .unwrap()
    );
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    assert_eq!(region.final_height(0, 8, 8).unwrap(), 9);
    region.finish().unwrap();
    let world = terrain.snapshot();
    for z in 6..=10 {
        for x in 6..=10 {
            assert_eq!(world.block(x, 8, z).unwrap(), &state("obsidian"));
            for y in 9..=11 {
                assert_eq!(world.block(x, y, z).unwrap(), &state("air"));
            }
        }
    }
    assert_eq!(world.block(16, 8, 8).unwrap(), &state("air"));
    assert!(terrain.feature_postprocessing.is_empty());
}

#[test]
fn end_platform_respects_write_boundaries_and_rejects_unknown_effects() {
    let feature = placed(json!({"type":"minecraft:end_platform"}));
    let (mut terrain, tags, motion) = setup();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert!(
        region
            .place_placed(
                &feature,
                &mut DecorationRandom::new(0),
                [15, 9, 8],
                0,
                16,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    region.finish().unwrap();
    assert_eq!(
        terrain.snapshot().block(15, 8, 8).unwrap(),
        &state("obsidian")
    );
    assert_eq!(terrain.snapshot().block(16, 8, 8).unwrap(), &state("air"));

    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup();
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        } else {
            let world = Arc::make_mut(&mut terrain.world);
            let chest = world.intern_state(state("chest"));
            world.set_block_id(6, 9, 6, chest).unwrap();
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        assert!(
            region
                .place_placed(
                    &feature,
                    &mut DecorationRandom::new(0),
                    [8, 9, 8],
                    0,
                    16,
                    &mut EmptyPlacement
                )
                .is_err()
        );
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_platform_chunks_and_heightmaps_match_java() -> Result<()> {
    use std::{path::PathBuf, process::Command};

    #[derive(Default)]
    struct Case {
        origin_y: i32,
        restricted: bool,
        placed: bool,
        next: i64,
        blocks: Vec<([i32; 3], String)>,
        heights: Vec<([i32; 2], [i32; 4])>,
    }

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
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
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("EndPlatformChunkOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/EndPlatformChunkOracle.java"),
    )?;
    let compilation = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compilation.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg("EndPlatformChunkOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java platform oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", origin_y, restricted, placed, next] => cases.push(Case {
                origin_y: origin_y.parse()?,
                restricted: restricted.parse()?,
                placed: placed.parse()?,
                next: next.parse()?,
                ..Case::default()
            }),
            ["B", x, y, z, name] => cases
                .last_mut()
                .context("block before case")?
                .blocks
                .push(([x.parse()?, y.parse()?, z.parse()?], (*name).to_owned())),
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
    assert_eq!(cases.len(), 8);
    let feature = placed(json!({"type":"minecraft:end_platform"}));
    for case in cases {
        assert_eq!(case.blocks.len(), 400);
        assert_eq!(case.heights.len(), 25);
        let (mut terrain, tags, motion) = setup();
        let world = Arc::make_mut(&mut terrain.world);
        let stone = world.intern_state(state("end_stone"));
        world.set_block_id(15, 10, 8, stone)?;
        let mut writable = BTreeSet::from([ChunkPos { x: 0, z: 0 }]);
        if !case.restricted {
            writable.insert(ChunkPos { x: 1, z: 0 });
        }
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        for ([x, z], _) in &case.heights {
            for kind in 0..4 {
                region.final_height(kind, *x, *z)?;
            }
        }
        let mut random = DecorationRandom::new(42);
        assert_eq!(
            region.place_placed(
                &feature,
                &mut random,
                [15, case.origin_y, 8],
                0,
                16,
                &mut EmptyPlacement
            )?,
            case.placed,
            "origin {} restricted {}",
            case.origin_y,
            case.restricted
        );
        assert_eq!(random.next_long(), case.next);
        for ([x, z], expected) in &case.heights {
            let mut actual = [0; 4];
            for (kind, value) in actual.iter_mut().enumerate() {
                *value = region.final_height(kind, *x, *z)?;
            }
            assert_eq!(
                actual, *expected,
                "height at {x},{z}; origin {}",
                case.origin_y
            );
        }
        region.finish()?;
        let snapshot = terrain.snapshot();
        for (pos, expected) in &case.blocks {
            let actual = snapshot
                .block(pos[0], pos[1], pos[2])
                .context("generated block missing")?;
            assert_eq!(
                &actual.name, expected,
                "block {pos:?}; origin {}",
                case.origin_y
            );
            assert!(actual.properties.is_empty());
        }
    }
    Ok(())
}

#[test]
fn end_spike_skips_unrelated_chunks_and_rolls_back_selected_chunks() {
    for (configuration, unrelated, matching) in [
        (
            json!({"type":"minecraft:end_spike","spikes":[]}),
            [100, 0, 0],
            [42, 0, 0],
        ),
        (
            json!({"type":"minecraft:end_spike","spikes":[{"centerX":8,"centerZ":8}]}),
            [32, 0, 0],
            [8, 0, 8],
        ),
    ] {
        let feature = placed(configuration);
        let (mut terrain, tags, motion) = setup();
        let mut random = DecorationRandom::new(42);
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        assert!(
            region
                .place_placed(&feature, &mut random, unrelated, 0, 16, &mut EmptyPlacement)
                .unwrap()
        );
        assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
        region.finish().unwrap();

        let before = terrain.snapshot();
        let mut random = DecorationRandom::new(42);
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        assert!(
            region
                .place_placed(&feature, &mut random, matching, 0, 16, &mut EmptyPlacement)
                .is_err()
        );
        assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}

struct SpikeData {
    features: BTreeSet<String>,
    soul_bedrock: bool,
}

impl ResourceProvider for SpikeData {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn enabled_world_features(&self) -> Option<&BTreeSet<String>> {
        Some(&self.features)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path == "data/minecraft/tags/block/soul_fire_base_blocks.json" {
            let values = if self.soul_bedrock {
                vec!["minecraft:bedrock"]
            } else {
                vec![]
            };
            return Ok(Some(serde_json::to_vec(&json!({"values":values}))?));
        }
        Data.read_data(path)
    }
}

fn configured_spike_world(
    enabled: bool,
    soul_bedrock: bool,
) -> (
    CarvedTerrainWorld,
    OreBlockTags,
    HeightmapTags,
    PlacedDecorationFeature,
) {
    let mut data = SpikeData {
        features: if enabled {
            BTreeSet::from(["minecraft:vanilla".into()])
        } else {
            BTreeSet::new()
        },
        soul_bedrock,
    };
    let placement = PlacedFeature::decode(&json!({
        "feature":{"type":"minecraft:end_spike",
            "spikes":[{"centerX":8,"centerZ":8,"radius":1,"height":12,"guarded":true}],
            "crystal_invulnerable":true,"crystal_beam_target":[3,9,-11]},
        "placement":[]
    }))
    .unwrap();
    let feature =
        PlacedDecorationFeature::from_placement(&mut data, placement, &mut resolve).unwrap();
    let mut registry = tests::batch_registry();
    registry.extend([
        "minecraft:basalt".into(),
        "minecraft:magma_block".into(),
        "minecraft:end_stone".into(),
        "minecraft:obsidian".into(),
        "minecraft:bedrock".into(),
        "minecraft:iron_bars".into(),
        "minecraft:fire".into(),
        "minecraft:soul_fire".into(),
        "minecraft:chest".into(),
    ]);
    let tags = OreBlockTags::load(&mut data, &registry, &feature.required_tags()).unwrap();
    let motion = HeightmapTags::load(&mut Data, &registry).unwrap();
    let (terrain, _, _) = setup();
    (terrain, tags, motion, feature)
}

#[test]
fn end_spike_creates_crystal_and_uses_active_fire_tag() {
    use native_persistence::nbt::Tag;

    for (enabled, soul_bedrock) in [(true, false), (true, true), (false, false)] {
        let (mut terrain, tags, motion, feature) = configured_spike_world(enabled, soul_bedrock);
        let mut random = DecorationRandom::new(42);
        let mut expected_random = random.clone();
        if enabled {
            expected_random.next_float();
        }
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        assert!(
            region
                .place_placed(&feature, &mut random, [8, 0, 8], 0, 16, &mut EmptyPlacement)
                .unwrap()
        );
        assert_eq!(random.next_long(), expected_random.next_long());
        region.finish().unwrap();
        let snapshot = terrain.snapshot();
        assert_eq!(snapshot.block(8, 11, 8).unwrap(), &state("obsidian"));
        assert_eq!(
            snapshot.block(6, 12, 6).unwrap().name,
            "minecraft:iron_bars"
        );
        let entities = terrain
            .recorded_generated_entities(ChunkPos { x: 0, z: 0 })
            .unwrap();
        assert_eq!(entities.len(), usize::from(enabled));
        if enabled {
            assert_eq!(snapshot.block(8, 12, 8).unwrap(), &state("bedrock"));
            assert_eq!(
                snapshot.block(8, 13, 8).unwrap().name,
                if soul_bedrock {
                    "minecraft:soul_fire"
                } else {
                    "minecraft:fire"
                }
            );
            assert!(
                matches!(entities[0].get("id"), Some(Tag::String(value)) if value.matches("minecraft:end_crystal"))
            );
            assert_eq!(entities[0].get("Invulnerable"), Some(&Tag::Byte(1)));
            assert_eq!(
                entities[0].get("beam_target"),
                Some(&Tag::IntArray(vec![3, 9, -11]))
            );
            let Some(Tag::IntArray(uuid)) = entities[0].get("UUID") else {
                panic!("crystal UUID missing")
            };
            assert_eq!(uuid.len(), 4);
            assert_eq!((uuid[1] as u32) & 0x0000_f000, 0x0000_4000);
            assert_eq!((uuid[2] as u32) & 0xc000_0000, 0x8000_0000);
        } else {
            assert_eq!(snapshot.block(8, 12, 8).unwrap(), &state("air"));
        }
    }
}

#[test]
fn end_spike_unknown_sources_and_converted_chunks_roll_back() {
    for converted in [false, true] {
        let (mut terrain, tags, motion, feature) = configured_spike_world(true, false);
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([ChunkPos { x: 0, z: 0 }]));
        } else {
            let world = Arc::make_mut(&mut terrain.world);
            let chest = world.intern_state(state("chest"));
            world.set_block_id(7, 1, 7, chest).unwrap();
        }
        let before = terrain.snapshot();
        let mut random = DecorationRandom::new(42);
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        assert!(
            region
                .place_placed(&feature, &mut random, [8, 0, 8], 0, 16, &mut EmptyPlacement)
                .is_err()
        );
        assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        assert!(
            terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn end_spike_chunks_entities_and_heightmaps_match_java() -> Result<()> {
    use native_persistence::nbt::Tag;
    use native_world::loaded::{BLOCK_COUNT, Section};
    use std::{path::PathBuf, process::Command};

    #[derive(Default)]
    struct Case {
        index: usize,
        enabled: bool,
        soul: bool,
        restricted: bool,
        placed: bool,
        next: i64,
        entity_count: usize,
        blocks: Vec<([i32; 3], String)>,
        heights: Vec<([i32; 2], [i32; 4])>,
    }

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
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
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("EndSpikeChunkOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/EndSpikeChunkOracle.java"),
    )?;
    let compilation = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compilation.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-Xmx768m")
        .arg("-classpath")
        .arg(&classpath)
        .arg("EndSpikeChunkOracle")
        .arg(temp.path())
        .output()?;
    ensure!(
        output.status.success(),
        "Java End spike oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", index, enabled, soul, restricted, placed, next, count] => cases.push(Case {
                index: index.parse()?,
                enabled: enabled.parse()?,
                soul: soul.parse()?,
                restricted: restricted.parse()?,
                placed: placed.parse()?,
                next: next.parse()?,
                entity_count: count.parse()?,
                ..Case::default()
            }),
            ["B", x, y, z, state] => cases
                .last_mut()
                .context("block before case")?
                .blocks
                .push(([x.parse()?, y.parse()?, z.parse()?], (*state).to_owned())),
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
    assert_eq!(cases.len(), 8);
    for case in cases {
        assert_eq!(case.blocks.len(), 2200);
        assert_eq!(case.heights.len(), 25);
        let (mut terrain, tags, motion, _) = configured_spike_world(case.enabled, case.soul);
        terrain.height = 128;
        let world = Arc::make_mut(&mut terrain.world);
        let air = world.intern_state(state("air"));
        let end_stone = world.intern_state(state("end_stone"));
        for chunk in world.chunks.values_mut() {
            let chunk = Arc::make_mut(chunk);
            for section_y in 1..8 {
                chunk.sections.insert(
                    section_y,
                    Arc::new(Section {
                        blocks: Some(Box::new([air; BLOCK_COUNT])),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                );
            }
        }
        world.set_block_id(15, 10, 8, end_stone)?;
        let mut data = SpikeData {
            features: if case.enabled {
                BTreeSet::from(["minecraft:vanilla".into()])
            } else {
                BTreeSet::new()
            },
            soul_bedrock: case.soul,
        };
        let placement = PlacedFeature::decode(&json!({
            "feature":{"type":"minecraft:end_spike",
                "spikes":[{"centerX":15,"centerZ":8,"radius":2,"height":76,"guarded":true}],
                "crystal_invulnerable":true,"crystal_beam_target":[3,9,-11]},
            "placement":[]
        }))?;
        let feature = PlacedDecorationFeature::from_placement(&mut data, placement, &mut resolve)?;
        let mut writable = BTreeSet::from([ChunkPos { x: 0, z: 0 }]);
        if !case.restricted {
            writable.insert(ChunkPos { x: 1, z: 0 });
        }
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        for ([x, z], _) in &case.heights {
            for kind in 0..4 {
                region.final_height(kind, *x, *z)?;
            }
        }
        let mut random = DecorationRandom::new(42);
        assert_eq!(
            region.place_placed(
                &feature,
                &mut random,
                [15, 0, 8],
                0,
                128,
                &mut EmptyPlacement
            )?,
            case.placed,
            "case {}",
            case.index
        );
        assert_eq!(random.next_long(), case.next, "random {}", case.index);
        for ([x, z], expected) in &case.heights {
            let mut actual = [0; 4];
            for (kind, value) in actual.iter_mut().enumerate() {
                *value = region.final_height(kind, *x, *z)?;
            }
            assert_eq!(actual, *expected, "height {x},{z}; case {}", case.index);
        }
        region.finish()?;
        let snapshot = terrain.snapshot();
        for (pos, expected) in &case.blocks {
            let block = snapshot
                .block(pos[0], pos[1], pos[2])
                .context("generated block missing")?;
            let mut actual = format!("{}|", block.name);
            for (name, value) in &block.properties {
                actual.push_str(&format!("{name}={value};"));
            }
            assert_eq!(&actual, expected, "block {pos:?}; case {}", case.index);
        }
        assert!(terrain.feature_postprocessing.is_empty());
        let entities = terrain.recorded_generated_entities(ChunkPos { x: 0, z: 0 })?;
        assert_eq!(entities.len(), case.entity_count, "entities {}", case.index);
        if case.enabled {
            let expected = native_persistence::nbt::read(&std::fs::read(
                temp.path().join(format!("{}.nbt", case.index)),
            )?)?;
            let (Tag::Compound(actual), Tag::Compound(expected)) = (&entities[0], &expected.value)
            else {
                bail!("End crystal NBT is not a compound");
            };
            assert_eq!(
                actual.len(),
                expected.len(),
                "NBT field count {}",
                case.index
            );
            for (name, expected) in expected {
                let actual = &actual
                    .iter()
                    .find(|(key, _)| key == name)
                    .context("crystal NBT field missing")?
                    .1;
                if name.matches("UUID") {
                    let Tag::IntArray(uuid) = actual else {
                        bail!("crystal UUID is invalid")
                    };
                    assert_eq!(uuid.len(), 4);
                    assert_eq!((uuid[1] as u32) & 0x0000_f000, 0x0000_4000);
                    assert_eq!((uuid[2] as u32) & 0xc000_0000, 0x8000_0000);
                } else {
                    assert!(
                        actual.exact_eq(expected),
                        "NBT {} differs in case {}",
                        name.to_string_lossy(),
                        case.index
                    );
                }
            }
        }
    }
    Ok(())
}
