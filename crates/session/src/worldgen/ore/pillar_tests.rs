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
                br#"{"values":["minecraft:stone","minecraft:diamond_ore","minecraft:basalt"]}"#
                    .to_vec(),
            ));
        }
        tests::Data.read_data(path)
    }
}
fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: if name == "basalt" {
            BTreeMap::from([("axis".into(), "y".into())])
        } else {
            BTreeMap::new()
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
