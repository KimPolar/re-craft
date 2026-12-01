use std::sync::Arc;

use anyhow::Result;
use native_persistence::heightmap::{
    BlockHeightFlags, FullHeightmaps, GeneratedHeightmaps, HeightBounds,
    encode_generated_heightmaps, generated_full_heightmaps,
};
use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};
use native_world::loaded::{BlockPosition, BlockState, ChunkPos};

use super::{GeneratedPostprocessing, tests};
use crate::worldgen::{CarvedTerrainWorld, WorldgenHeightmapKind, ore::FinalHeightmaps};

struct Tags;

impl ResourceProvider for Tags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            Ok(Some(br#"{"values":["minecraft:stone"]}"#.to_vec()))
        } else {
            Ok(None)
        }
    }
}

fn height_tags() -> HeightmapTags {
    let registry = ["minecraft:air", "minecraft:stone", "minecraft:water"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    HeightmapTags::load(&mut Tags, &registry).unwrap()
}

fn converted_maps() -> FullHeightmaps {
    let bounds = HeightBounds {
        min_y: 0,
        max_y: 16,
    };
    let heights = [8; 256];
    let source = encode_generated_heightmaps(
        bounds,
        &GeneratedHeightmaps {
            world_surface: Some(&heights),
            ocean_floor: Some(&heights),
            motion_blocking: Some(&heights),
            motion_blocking_no_leaves: Some(&heights),
            ..Default::default()
        },
    )
    .unwrap();
    FullHeightmaps::from_converted(bounds, &generated_full_heightmaps(bounds, &source).unwrap())
        .unwrap()
}

fn fixture(primed: bool, edit: &str) -> (CarvedTerrainWorld, GeneratedPostprocessing, ChunkPos) {
    let (mut terrain, mut stage, pos) = tests::captured_append_fixture();
    let world = Arc::make_mut(&mut terrain.world);
    let stone = world.block_id(0, 0, 0).unwrap();
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: Default::default(),
    });
    let chunk = Arc::make_mut(world.chunks.get_mut(&pos).unwrap());
    let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
    let blocks = section.blocks.as_mut().unwrap();
    blocks.fill(air);
    blocks[..8 * 256].fill(stone);
    terrain.final_heightmaps.insert(
        pos,
        Arc::new(FinalHeightmaps {
            values: Box::new([[8; 256]; 4]),
            primed: 0b1111,
        }),
    );
    if primed {
        terrain
            .feature_world_surface_heights
            .insert(pos, Arc::new([8; 256]));
        terrain
            .ore_ocean_floor_heights
            .insert(pos, Arc::new([8; 256]));
    }
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    stage.heightmaps.insert(pos, converted_maps());
    if edit != "none" {
        let world = Arc::make_mut(&mut stage.world);
        let state = if edit == "water" {
            BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), "0".into())].into(),
            }
        } else {
            world.state(stone).unwrap().clone()
        };
        let next = world.intern_state(state);
        world.set_block_id(0, 10, 0, next).unwrap();
        stage.edits.push(BlockPosition { x: 0, y: 10, z: 0 });
        stage.edit_states.push((air, next));
        let flags = BlockHeightFlags {
            is_air: false,
            blocks_motion: edit != "water",
            blocks_motion_no_leaves: edit != "water",
            has_fluid: edit == "water",
        };
        stage
            .heightmaps
            .get_mut(&pos)
            .unwrap()
            .update_after_change(0, 10, 0, flags, |_, y, _| {
                Ok(BlockHeightFlags {
                    is_air: y >= 8,
                    blocks_motion: y < 8,
                    blocks_motion_no_leaves: y < 8,
                    has_fluid: false,
                })
            })
            .unwrap();
    }
    (terrain, stage, pos)
}

fn feature_heightmap_trace() -> Vec<String> {
    use native_resources::mob_spawn_placement::MobSpawnHeightmap as Kind;
    let tags = height_tags();
    let mut lines = Vec::new();
    for primed in [false, true] {
        for edit in ["none", "stone", "water"] {
            let (terrain, stage, pos) = fixture(primed, edit);
            let mut input = terrain
                .captured_postprocessing_feature_input(&stage)
                .unwrap();
            let absent = input.terrain().worldgen_heightmaps(pos).is_none();
            input.prime_worldgen_heightmaps(pos, &tags).unwrap();
            let (surface, ocean) = input.terrain().worldgen_heightmaps(pos).unwrap();
            let final_maps: Vec<_> = [
                Kind::WorldSurface,
                Kind::OceanFloor,
                Kind::MotionBlocking,
                Kind::MotionBlockingNoLeaves,
            ]
            .into_iter()
            .map(|kind| {
                input
                    .terrain()
                    .primed_mob_spawn_height(0, 0, kind)
                    .unwrap()
                    .unwrap()
            })
            .collect();
            lines.push(format!(
                "{primed} {edit} {absent} {} {} {} {} {} {}",
                surface[0], ocean[0], final_maps[0], final_maps[1], final_maps[2], final_maps[3]
            ));
        }
    }
    for primed in [false, true] {
        let (terrain, stage, pos) = fixture(primed, "none");
        let mut input = terrain
            .captured_postprocessing_feature_input(&stage)
            .unwrap();
        input
            .prime_worldgen_heightmap(pos, WorldgenHeightmapKind::WorldSurface, &tags)
            .unwrap();
        let ocean_absent = input
            .terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
            .is_none();
        // A direct feature section write leaves an already-primed map stale.
        let world = Arc::make_mut(&mut input.terrain.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        world.set_block_id(0, 12, 0, stone).unwrap();
        input
            .prime_worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor, &tags)
            .unwrap();
        let surface = input
            .terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::WorldSurface)
            .unwrap()[0];
        let ocean = input
            .terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
            .unwrap()[0];
        lines.push(format!("{primed} ordered {ocean_absent} {surface} {ocean}"));
    }
    lines
}

#[test]
fn converted_feature_input_preserves_stale_full_maps_and_recalculates_worldgen_maps() {
    assert_eq!(
        feature_heightmap_trace(),
        [false, true]
            .into_iter()
            .flat_map(|primed| [
                format!("{primed} none true 8 8 8 8 8 8"),
                format!("{primed} stone true 11 11 11 11 11 11"),
                format!("{primed} water true 11 8 11 8 11 11"),
            ])
            .chain(
                [false, true]
                    .into_iter()
                    .map(|primed| format!("{primed} ordered true 8 13"))
            )
            .collect::<Vec<_>>()
    );
}

#[test]
fn converted_feature_input_does_not_recompute_stale_full_maps() -> Result<()> {
    use native_resources::mob_spawn_placement::MobSpawnHeightmap;
    let (terrain, mut stage, pos) = fixture(true, "none");
    // Saved FULL maps are permitted to be stale; the visible blocks still
    // have their top at Y=7 at every column.
    stage.heightmaps.insert(pos, tests::fixture_maps(13));
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    assert_eq!(
        input
            .terrain()
            .primed_mob_spawn_height(8, 8, MobSpawnHeightmap::WorldSurface,)?,
        Some(13)
    );
    input.prime_worldgen_heightmaps(pos, &height_tags())?;
    assert_eq!(
        input.terrain().worldgen_heightmaps(pos).unwrap().0[8 + 8 * 16],
        8
    );
    Ok(())
}

#[test]
fn converted_feature_input_shares_unchanged_chunks_and_rejects_stale_sources() -> Result<()> {
    let (terrain, stage, original) = fixture(true, "stone");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&tests::append_chunk(neighbor, 42))?;
    let (mut terrain, mut stage, _) = append.finish()?;
    terrain
        .feature_world_surface_heights
        .insert(neighbor, Arc::new([3; 256]));
    terrain
        .ore_ocean_floor_heights
        .insert(neighbor, Arc::new([4; 256]));
    let input = terrain.captured_postprocessing_feature_input(&stage)?;
    assert!(input.has_current_block_snapshot(&terrain, &stage));
    assert!(Arc::ptr_eq(
        &terrain.snapshot().chunks[&neighbor],
        &input.terrain().snapshot().chunks[&neighbor]
    ));
    assert_eq!(
        input.terrain().worldgen_heightmaps(neighbor).unwrap().0[0],
        3
    );
    assert_eq!(
        input.terrain().worldgen_heightmaps(neighbor).unwrap().1[0],
        4
    );
    assert_eq!(
        terrain.snapshot().block(0, 10, 0).unwrap().name,
        "minecraft:air"
    );
    assert_eq!(
        input.terrain().snapshot().block(0, 10, 0).unwrap().name,
        "minecraft:stone"
    );
    assert!(terrain.worldgen_heightmaps(original).is_some());
    assert!(input.terrain().worldgen_heightmaps(original).is_none());

    let world = Arc::make_mut(&mut stage.world);
    let air = world.block_id(0, 11, 0).unwrap();
    world.set_block_id(0, 10, 0, air).unwrap();
    assert!(!input.has_current_block_snapshot(&terrain, &stage));
    stage.heightmaps.remove(&original);
    assert!(
        terrain
            .captured_postprocessing_feature_input(&stage)
            .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_feature_input_heightmaps_match_java() {
    assert_eq!(
        tests::java_results(
            "ConvertedFeatureInputOracle",
            include_str!("../../tests/java/ConvertedFeatureInputOracle.java"),
        ),
        feature_heightmap_trace()
    );
}
