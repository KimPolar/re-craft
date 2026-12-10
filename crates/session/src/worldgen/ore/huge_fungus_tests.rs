use super::*;
use serde_json::json;

#[path = "huge_fungus_java_tests.rs"]
mod java_tests;

fn fungus_motion() -> HeightmapTags {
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
                return Ok(Some(serde_json::to_vec(&json!({"values":[
                    "minecraft:stone", "minecraft:diamond_ore", "minecraft:crimson_nylium",
                    "minecraft:crimson_stem", "minecraft:nether_wart_block", "minecraft:shroomlight"
                ]}))?));
            }
            tests::Data.read_data(path)
        }
    }
    let mut registry = tests::batch_registry();
    registry.extend(
        [
            "minecraft:crimson_nylium",
            "minecraft:crimson_stem",
            "minecraft:nether_wart_block",
            "minecraft:shroomlight",
            "minecraft:crimson_roots",
            "minecraft:chest",
            "minecraft:weeping_vines",
            "minecraft:weeping_vines_plant",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    HeightmapTags::load(&mut Data, &registry).unwrap()
}

fn state(name: &str) -> BlockState {
    let properties = match name {
        "crimson_stem" | "warped_stem" => BTreeMap::from([("axis".into(), "y".into())]),
        "weeping_vines" => BTreeMap::from([("age".into(), "0".into())]),
        "water" | "lava" => BTreeMap::from([("level".into(), "0".into())]),
        _ => BTreeMap::new(),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn resolve(value: &Value) -> Result<BlockState> {
    let id = value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))
        .context("missing fungus block ID")?;
    Ok(state(
        id.strip_prefix("minecraft:")
            .context("invalid fungus block ID")?,
    ))
}

fn placed(planted: bool) -> PlacedDecorationFeature {
    let feature = json!({
        "type":"minecraft:huge_fungus", "valid_base_block":"minecraft:crimson_nylium",
        "stem_state":"minecraft:crimson_stem", "hat_state":"minecraft:nether_wart_block",
        "decor_state":"minecraft:shroomlight", "planted":planted,
        "replaceable_blocks":{"type":"minecraft:matching_blocks","blocks":["minecraft:stone"]}
    });
    let placement = PlacedFeature::decode(&json!({"feature":feature,"placement":[]})).unwrap();
    PlacedDecorationFeature::from_placement(&mut tests::Data, placement, &mut resolve).unwrap()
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
        bail!("unexpected biome check")
    }
}

fn prepare_origin(terrain: &mut CarvedTerrainWorld, x: i32, source: &str) {
    let world = Arc::make_mut(&mut terrain.world);
    let base = world.intern_state(state("crimson_nylium"));
    let source = world.intern_state(state(source));
    world.set_block_id(x, 7, 8, base).unwrap();
    world.set_block_id(x, 8, 8, source).unwrap();
}

fn short_seed() -> i64 {
    (0..1000)
        .find(|&seed| {
            let mut random = DecorationRandom::new(seed);
            random.next_int_bound(10).unwrap() <= 2
                && random.next_int_bound(12).unwrap() != 0
                && random.next_float() >= 0.06
        })
        .unwrap()
}

#[test]
fn known_fungus_states_validate_replaceability_and_properties() {
    for (name, expected) in [
        ("air", true),
        ("water", true),
        ("crimson_roots", true),
        ("nether_sprouts", true),
        ("crimson_fungus", false),
        ("bedrock", false),
        ("weeping_vines", false),
        ("crimson_stem", false),
        ("nether_wart_block", false),
        ("shroomlight", false),
    ] {
        assert_eq!(
            fungus_known_replaceable(&state(name)).unwrap(),
            expected,
            "{name}"
        );
    }
    let mut invalid = state("weeping_vines");
    invalid.properties.insert("age".into(), "26".into());
    assert!(fungus_known_replaceable(&invalid).is_err());
    assert!(fungus_known_replaceable(&state("chest")).is_err());
    assert!(!fungus_inert_destination(&state("magma_block")));
}

#[test]
fn natural_fungus_places_in_generated_chunk_and_respects_writable_boundary() {
    let (mut terrain, tags, _, _) = tests::fixture();
    let motion = fungus_motion();
    prepare_origin(&mut terrain, 15, "air");
    let before = terrain.snapshot();
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
        .unwrap();
    assert!(
        region
            .place_placed(
                &placed(false),
                &mut DecorationRandom::new(short_seed()),
                [15, 8, 8],
                0,
                128,
                &mut EmptyPlacement
            )
            .unwrap()
    );
    region.finish().unwrap();
    let after = terrain.snapshot();
    assert_eq!(
        after.block(15, 8, 8).unwrap().name,
        "minecraft:crimson_stem"
    );
    assert!((0..16).any(|x| (0..16).any(|z| {
        (8..16).any(|y| after.block(x, y, z).unwrap().name == "minecraft:nether_wart_block")
    })));
    assert!(Arc::ptr_eq(
        &before.chunks[&ChunkPos { x: 1, z: 0 }],
        &after.chunks[&ChunkPos { x: 1, z: 0 }]
    ));
}

#[test]
fn unsupported_fungus_effects_discard_writes_and_random_state() {
    for planted in [false, true] {
        let (mut terrain, tags, _, _) = tests::fixture();
        let motion = fungus_motion();
        prepare_origin(&mut terrain, 8, "air");
        let world = Arc::make_mut(&mut terrain.world);
        let chest = world.intern_state(state("chest"));
        world.set_block_id(8, 10, 8, chest).unwrap();
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
            .unwrap();
        let mut random = DecorationRandom::new(short_seed());
        let mut unchanged = random.clone();
        let error = region
            .place_placed(
                &placed(planted),
                &mut random,
                [8, 8, 8],
                0,
                128,
                &mut EmptyPlacement,
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("unsupported huge-fungus replacement state"));
        assert_eq!(
            region.read([8, 8, 8]).unwrap().name,
            "minecraft:crimson_stem"
        );
        assert_eq!(random.next_long(), unchanged.next_long());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
}
