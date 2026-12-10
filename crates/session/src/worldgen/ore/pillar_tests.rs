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
                br#"{"values":["minecraft:stone","minecraft:diamond_ore","minecraft:basalt","minecraft:magma_block","minecraft:end_stone"]}"#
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
