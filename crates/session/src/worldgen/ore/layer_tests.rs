use super::{
    tests::{Data, batch_registry, fixture, resolve_test},
    *,
};
use native_resources::packs::ResourceProvider;
use serde_json::json;

struct LayerData;
impl ResourceProvider for LayerData {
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
                br#"{"values":["minecraft:stone","minecraft:diamond_ore","minecraft:melon"]}"#
                    .to_vec(),
            ));
        }
        Data.read_data(path)
    }
}

#[test]
fn layered_feature_reads_and_updates_the_generation_region() {
    let definition = json!({"feature":{"type":"minecraft:simple_block","to_place":{"id":"minecraft:melon"}},
        "placement":[{"type":"minecraft:count_on_every_layer","count":3}]});
    let placed = PlacedDecorationFeature::from_placement(
        &mut LayerData,
        PlacedFeature::decode(&definition).unwrap(),
        &mut resolve_test,
    )
    .unwrap();
    let (mut terrain, tags, _, _) = fixture();
    let mut registry = batch_registry();
    registry.insert("minecraft:melon".into());
    let motion = HeightmapTags::load(&mut LayerData, &registry).unwrap();
    let center = ChunkPos { x: 0, z: 0 };
    let mut region = terrain
        .decoration_region(&tags, &motion, BTreeSet::from([center]))
        .unwrap();
    let mut random = DecorationRandom::new(42);
    assert!(
        region
            .place_nested(&placed, &mut random, [0, 0, 0], 0, 16)
            .unwrap()
    );
    region.finish().unwrap();
    let world = terrain.snapshot();
    let placed = (0..16)
        .flat_map(|x| (0..16).map(move |z| (x, z)))
        .filter(|&(x, z)| {
            world
                .block(x, 8, z)
                .is_some_and(|s| s.name == "minecraft:melon")
        })
        .count();
    assert!(placed > 0);
}
