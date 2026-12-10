use std::{collections::BTreeSet, sync::Arc};

use anyhow::Result;
use native_persistence::heightmap::{
    BlockHeightFlags, FullHeightmaps, GeneratedHeightmaps, HeightBounds,
    encode_generated_heightmaps, generated_full_heightmaps,
};
use native_resources::{
    heightmap_tags::HeightmapTags,
    ore_feature::{OreBlockTags, OreVein, OreVeinWorld, OreWorld},
    packs::ResourceProvider,
};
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
            Ok(Some(
                br#"{"values":["minecraft:stone","minecraft:bee_nest","minecraft:beehive"]}"#
                    .to_vec(),
            ))
        } else {
            Ok(None)
        }
    }
}

fn height_tags() -> HeightmapTags {
    let registry = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:water",
        "minecraft:ancient_debris",
        "minecraft:diamond_ore",
        "minecraft:diamond_block",
        "minecraft:chest",
        "minecraft:bee_nest",
        "minecraft:beehive",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    HeightmapTags::load(&mut Tags, &registry).unwrap()
}

fn ore_tags() -> OreBlockTags {
    let registry = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:water",
        "minecraft:ancient_debris",
        "minecraft:diamond_ore",
        "minecraft:diamond_block",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    OreBlockTags::load(&mut Tags, &registry, &BTreeSet::new()).unwrap()
}

fn converted_maps() -> FullHeightmaps {
    converted_maps_at(8)
}

fn converted_maps_at(height: i32) -> FullHeightmaps {
    let bounds = HeightBounds {
        min_y: 0,
        max_y: 16,
    };
    let heights = [height; 256];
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

pub(super) fn fixture(
    primed: bool,
    edit: &str,
) -> (CarvedTerrainWorld, GeneratedPostprocessing, ChunkPos) {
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
    lines.extend(feature_write_trace());
    lines.extend(converted_ore_trace());
    lines.push(converted_history_trace());
    lines
}

fn converted_history_trace() -> String {
    use crate::worldgen::{
        CapturedFeatureWriteKind as Feature, CapturedGenerationWriteKind as Kind,
    };
    let (terrain, stage, pos) = fixture(true, "stone");
    let mut input = terrain
        .captured_postprocessing_feature_input(&stage)
        .unwrap();
    let tags = ore_tags();
    let motion = height_tags();
    let mut region = input
        .decoration_region(&tags, &motion, BTreeSet::from([pos]))
        .unwrap();
    region
        .set_section_block(
            [0, 10, 0],
            &BlockState {
                name: "minecraft:air".into(),
                properties: Default::default(),
            },
        )
        .unwrap();
    assert!(
        region
            .set_block(
                [0, 10, 0],
                &BlockState {
                    name: "minecraft:ancient_debris".into(),
                    properties: Default::default(),
                },
                2
            )
            .unwrap()
    );
    region.finish().unwrap();
    let world = input.terrain().snapshot();
    let writes = input.ordered_block_writes(&terrain, &stage).unwrap();
    let entries = writes
        .iter()
        .map(|write| {
            let operation = match write.kind {
                Kind::Postprocessing => "postprocessing",
                Kind::Feature(Feature::DirectSection) => "direct",
                Kind::Feature(Feature::ChunkSetBlock) => "chunk",
            };
            format!(
                "{operation}:{}>{}",
                world.state(write.before).unwrap().name,
                world.state(write.after).unwrap().name
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    format!("history {entries}")
}

fn converted_ore_trace() -> Vec<String> {
    converted_ore_trace_with_reconciliation(false)
}

fn converted_ore_trace_with_reconciliation(reconcile: bool) -> Vec<String> {
    let (terrain, stage, pos) = fixture(true, "none");
    let mut input = terrain
        .captured_postprocessing_feature_input(&stage)
        .unwrap();
    let tags = ore_tags();
    let motion = height_tags();
    let feature = OreVein::decode(
        &serde_json::json!({
            "type": "minecraft:ore",
            "size": 33,
            "discard_chance_on_air_exposure": 0.0,
            "targets": [{
                "target": { "predicate_type": "minecraft:block_match", "block": "minecraft:stone" },
                "state": "minecraft:diamond_ore"
            }]
        }),
        &mut |value| {
            Ok(BlockState {
                name: value.as_str().unwrap().to_owned(),
                properties: Default::default(),
            })
        },
    )
    .unwrap();
    let mut random = native_core::random::DecorationRandom::new(123);
    let mut region = input
        .decoration_region(&tags, &motion, BTreeSet::from([pos]))
        .unwrap();
    let placed = region.place(&feature, &mut random, [8, 4, 8]).unwrap();
    region.finish().unwrap();
    if reconcile {
        let (next_terrain, mut next_stage) = input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .unwrap();
        let next_input = next_terrain
            .captured_postprocessing_feature_input(&next_stage)
            .unwrap();
        let combined = next_input
            .ordered_block_writes(&next_terrain, &next_stage)
            .unwrap();
        assert_eq!(combined.len(), 85);
        assert!(combined.iter().all(|write| matches!(
            write.kind,
            crate::worldgen::CapturedGenerationWriteKind::Feature(
                crate::worldgen::CapturedFeatureWriteKind::DirectSection
            )
        )));
        assert_eq!(
            next_input
                .terrain()
                .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor),
            input
                .terrain()
                .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
        );
        for write in &combined {
            let [x, y, z] = write.position;
            assert_eq!(
                next_stage.world.block_id(x, y, z),
                input.terrain().snapshot().block_id(x, y, z)
            );
            assert_eq!(
                terrain.world.block(x, y, z).unwrap().name,
                "minecraft:stone"
            );
            assert_eq!(stage.world.block(x, y, z).unwrap().name, "minecraft:stone");
        }
        while !next_stage.poll(pos, 64).unwrap() {}
        let completed = next_stage.finish().unwrap();
        assert_eq!(completed.block_changes_for_chunk(pos).unwrap().len(), 85);
    }
    let ocean_primed = input
        .terrain()
        .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
        .is_some();
    let surface_primed = input
        .terrain()
        .worldgen_heightmap(pos, WorldgenHeightmapKind::WorldSurface)
        .is_some();
    let world = input.terrain().snapshot();
    let mut positions = Vec::new();
    for x in 0..16 {
        for y in 0..8 {
            for z in 0..16 {
                if world.block(x, y, z).unwrap().name == "minecraft:diamond_ore" {
                    positions.push(format!("{x},{y},{z}"));
                }
            }
        }
    }
    let writes = input.block_writes().unwrap();
    assert!(writes.iter().all(|write| {
        write.converted && write.kind == crate::worldgen::CapturedFeatureWriteKind::DirectSection
    }));
    let order = writes
        .iter()
        .map(|write| {
            let [x, y, z] = write.position;
            format!("{x},{y},{z}")
        })
        .collect::<Vec<_>>()
        .join(";");
    vec![
        format!(
            "ore {placed} {} {ocean_primed} {surface_primed} {}",
            random.next_long(),
            positions.join(";")
        ),
        format!("ore_order {order}"),
    ]
}

pub(super) fn fixture_state(state: &BlockState) -> Option<(bool, bool)> {
    match state.name.as_str() {
        "minecraft:air" => Some((true, false)),
        "minecraft:stone" | "minecraft:diamond_ore" | "minecraft:ancient_debris" => {
            Some((false, false))
        }
        "minecraft:chest" => Some((false, true)),
        "minecraft:potent_sulfur" => Some((false, true)),
        _ => None,
    }
}

#[test]
fn converted_ore_reconciles_into_resumable_postprocessing() {
    assert_eq!(
        converted_ore_trace_with_reconciliation(true),
        converted_ore_trace()
    );
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3"]
fn converted_ore_reconciliation_accepts_vanilla_block_registry() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let (terrain, stage, pos) = fixture(false, "none");
    let tags = ore_tags();
    let motion = height_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    region.set_section_block(
        [0, 7, 0],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    let (_, result) = input.reconcile_light_invariant_features(&terrain, &stage, &registry)?;
    assert_eq!(
        result.world.block(0, 7, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(stage.world.block(0, 7, 0).unwrap().name, "minecraft:stone");
    Ok(())
}

#[test]
fn reconciled_features_preserve_light_and_stale_worldgen_maps_across_resume() -> Result<()> {
    use native_world::loaded::LIGHT_BYTES;
    let (mut terrain, mut stage, pos) = fixture(false, "none");
    let world = Arc::make_mut(&mut terrain.world);
    let chunk = Arc::make_mut(world.chunks.get_mut(&pos).unwrap());
    chunk.block_light_correct = true;
    let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
    section.block_light = Some(Box::new([0x35; LIGHT_BYTES]));
    section.sky_light = Some(Box::new([0x92; LIGHT_BYTES]));
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();

    let tags = ore_tags();
    let motion = height_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    input.prime_worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor, &motion)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    region.set_section_block(
        [0, 7, 0],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    assert!(!input.terrain().snapshot().chunks[&pos].block_light_correct);
    assert!(
        input.terrain().snapshot().chunks[&pos].sections[&0]
            .sky_light
            .is_none()
    );
    let (terrain_after, mut stage_after) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    let chunk = &stage_after.world.chunks[&pos];
    assert!(chunk.block_light_correct);
    assert_eq!(
        chunk.sections[&0].block_light.as_deref(),
        Some(&[0x35; LIGHT_BYTES])
    );
    assert_eq!(
        chunk.sections[&0].sky_light.as_deref(),
        Some(&[0x92; LIGHT_BYTES])
    );
    assert_eq!(stage.world.block(0, 7, 0).unwrap().name, "minecraft:stone");

    let next = terrain_after.captured_postprocessing_feature_input(&stage_after)?;
    assert_eq!(
        next.terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
            .unwrap()[0],
        8
    );
    while !stage_after.poll(pos, 64)? {}
    let complete = stage_after.finish()?;
    let resumed = GeneratedPostprocessing::from_completed(&complete, None, None, Arc::new(motion))?;
    let next = terrain_after.captured_postprocessing_feature_input(&resumed)?;
    assert_eq!(
        next.terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
            .unwrap()[0],
        8
    );
    assert!(matches!(
        next.ordered_block_writes(&terrain_after, &resumed)?[0].kind,
        crate::worldgen::CapturedGenerationWriteKind::Feature(
            crate::worldgen::CapturedFeatureWriteKind::DirectSection
        )
    ));
    Ok(())
}

#[test]
fn feature_reconciliation_rejects_stale_or_unsupported_effects_without_mutation() -> Result<()> {
    let (terrain, stage, pos) = fixture(false, "none");
    let tags = ore_tags();
    let motion = height_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    region.set_section_block(
        [0, 7, 0],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    let mut stale = stage.clone();
    assert!(!stale.poll(pos, 1)?);
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stale, &mut fixture_state)
            .is_err()
    );
    assert_eq!(stage.world.block(0, 7, 0).unwrap().name, "minecraft:stone");
    assert_eq!(
        terrain.world.block(0, 7, 0).unwrap().name,
        "minecraft:stone"
    );

    let entities = Arc::make_mut(input.terrain.feature_block_entities.as_mut().unwrap());
    entities.mark_unknown([0, 7, 0]);
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    let mut unsafe_input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = unsafe_input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    region.set_section_block(
        [0, 8, 0],
        &BlockState {
            name: "minecraft:stone".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    assert!(
        unsafe_input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    assert_eq!(stage.world.block(0, 8, 0).unwrap().name, "minecraft:air");

    let mut callback_input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = callback_input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    assert!(region.set_block(
        [0, 7, 0],
        &BlockState {
            name: "minecraft:ancient_debris".into(),
            properties: Default::default(),
        },
        2
    )?);
    region.finish()?;
    let error = callback_input
        .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
        .err()
        .unwrap();
    assert!(error.to_string().contains("callback reconciliation"));
    Ok(())
}

fn feature_write_trace() -> Vec<String> {
    use native_resources::mob_spawn_placement::MobSpawnHeightmap as Kind;
    let tags = ore_tags();
    let motion = height_tags();
    let mut lines = Vec::new();
    for case in [
        "direct",
        "one_map",
        "direct_then_set",
        "set",
        "primed",
        "same",
    ] {
        let (terrain, stage, pos) = fixture(true, "none");
        let mut input = terrain
            .captured_postprocessing_feature_input(&stage)
            .unwrap();
        if case == "one_map" {
            input
                .prime_worldgen_heightmap(pos, WorldgenHeightmapKind::WorldSurface, &motion)
                .unwrap();
        } else if case == "primed" {
            input.prime_worldgen_heightmaps(pos, &motion).unwrap();
        }
        let stone = BlockState {
            name: "minecraft:stone".into(),
            properties: Default::default(),
        };
        let debris = BlockState {
            name: "minecraft:ancient_debris".into(),
            properties: Default::default(),
        };
        let mut region = input
            .decoration_region(&tags, &motion, BTreeSet::from([pos]))
            .unwrap();
        match case {
            "direct" | "one_map" => region.set_section_block([0, 12, 0], &stone).unwrap(),
            "direct_then_set" => {
                region.set_section_block([0, 12, 0], &stone).unwrap();
                assert!(region.set_block([0, 7, 0], &debris, 2).unwrap());
            }
            "set" | "primed" => assert!(region.set_block([0, 12, 0], &debris, 2).unwrap()),
            "same" => {
                region.set_section_block([0, 12, 0], &debris).unwrap();
                assert!(region.set_block([0, 12, 0], &debris, 2).unwrap());
            }
            _ => unreachable!(),
        }
        region.finish().unwrap();
        let surface_absent = input
            .terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::WorldSurface)
            .is_none();
        let ocean_absent = input
            .terrain()
            .worldgen_heightmap(pos, WorldgenHeightmapKind::OceanFloor)
            .is_none();
        input.prime_worldgen_heightmaps(pos, &motion).unwrap();
        let (surface, ocean) = input.terrain().worldgen_heightmaps(pos).unwrap();
        let maps: Vec<_> = [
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
            "write {case} {surface_absent} {ocean_absent} {} {} {} {} {} {}",
            surface[0], ocean[0], maps[0], maps[1], maps[2], maps[3]
        ));
        assert_eq!(
            terrain.snapshot().block(0, 12, 0).unwrap().name,
            "minecraft:air"
        );
    }
    let (terrain, stage, pos) = fixture(true, "none");
    let mut input = terrain
        .captured_postprocessing_feature_input(&stage)
        .unwrap();
    let mut region = input
        .decoration_region(&tags, &motion, BTreeSet::from([pos]))
        .unwrap();
    region
        .record_generated_entity(
            [0, 8, 0],
            crate::worldgen::GeneratedEntityRecord::Saved(native_persistence::nbt::Tag::Compound(
                vec![],
            )),
        )
        .unwrap();
    region.finish().unwrap();
    lines.push(format!(
        "entity full {}",
        input
            .terrain()
            .recorded_generated_entities(pos)
            .unwrap()
            .is_empty()
    ));
    lines
}

#[test]
fn converted_feature_input_preserves_stale_full_maps_and_recalculates_worldgen_maps() {
    let mut trace = feature_heightmap_trace();
    assert_eq!(
        trace.pop().unwrap(),
        "history postprocessing:minecraft:air>minecraft:stone;direct:minecraft:stone>minecraft:air;chunk:minecraft:air>minecraft:ancient_debris"
    );
    let order = trace.pop().expect("ore write order");
    assert_eq!(
        order.strip_prefix("ore_order ").unwrap().split(';').count(),
        85
    );
    let ore = trace.pop().expect("ore placement trace");
    assert!(ore.starts_with("ore true 7882559469615681306 true false "));
    assert_eq!(
        ore.split_whitespace().nth(5).unwrap().split(';').count(),
        85
    );
    assert_eq!(
        trace,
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
            .chain(
                [
                    "write direct true true 13 13 8 8 8 8",
                    "write one_map false true 8 13 8 8 8 8",
                    "write direct_then_set true true 13 13 8 7 7 7",
                    "write set true true 13 8 13 8 8 8",
                    "write primed false false 8 8 13 8 8 8",
                    "write same true true 13 8 8 8 8 8",
                    "entity full true",
                ]
                .into_iter()
                .map(str::to_owned)
            )
            .collect::<Vec<_>>()
    );
}

#[test]
fn captured_feature_journal_drops_long_shared_histories_iteratively() -> Result<()> {
    use crate::worldgen::{CapturedFeatureBlockWrite, CapturedFeatureWriteKind};
    use native_world::loaded::BlockStateId;
    let write = CapturedFeatureBlockWrite {
        position: [0, 0, 0],
        before: BlockStateId(0),
        after: BlockStateId(1),
        kind: CapturedFeatureWriteKind::DirectSection,
        converted: true,
    };
    let mut journal = super::super::FeatureWriteJournal::default();
    let mut shared = None;
    for index in 0..20_000 {
        journal = journal.append(vec![write])?;
        if index == 9_999 {
            shared = Some(journal.clone());
        }
    }
    drop(journal);
    let shared = shared.unwrap();
    assert_eq!(shared.writes().len(), 10_000);
    drop(shared);
    Ok(())
}

#[test]
fn captured_feature_journal_rejects_missing_or_discontinuous_writes() -> Result<()> {
    let (terrain, stage, pos) = fixture(true, "none");
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([pos]))?;
    region.set_section_block(
        [0, 12, 0],
        &BlockState {
            name: "minecraft:stone".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    let writes = input.block_writes()?;
    assert_eq!(writes.len(), 1);
    let mut reversed = writes[0];
    std::mem::swap(&mut reversed.before, &mut reversed.after);
    input.terrain.feature_write_journal =
        Some(super::super::FeatureWriteJournal::default().append(vec![reversed])?);
    assert!(input.block_writes().is_err());
    input.terrain.feature_write_journal = Some(super::super::FeatureWriteJournal::default());
    assert!(input.block_writes().is_err());
    assert_eq!(
        terrain.snapshot().block(0, 12, 0).unwrap().name,
        "minecraft:air"
    );
    Ok(())
}

fn converted_feature_chest_scenario() -> Result<Vec<String>> {
    use crate::worldgen::GeneratedLootChest;
    use native_persistence::nbt::Tag;
    use native_resources::{
        monster_room::MonsterRoomWorld, structure_piece::TreasureWorld,
        structure_start::HorizontalDirection,
    };

    let (mut terrain, mut stage, chunk) = fixture(true, "none");
    let chest_state = BlockState {
        name: "minecraft:chest".into(),
        properties: [
            ("facing".into(), "north".into()),
            ("type".into(), "single".into()),
            ("waterlogged".into(), "false".into()),
        ]
        .into(),
    };
    let shadow = [1, 8, 1];
    let pending = [2, 8, 1];
    let absent = [3, 8, 1];
    let placed = [4, 8, 1];
    let world = Arc::make_mut(&mut terrain.world);
    let id = world.intern_state(chest_state.clone());
    for pos in [shadow, pending, absent] {
        world.set_block_id(pos[0], pos[1], pos[2], id)?;
    }
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    let entities = stage.block_entities.get_mut(&chunk).unwrap();
    for pos in [shadow, pending, placed] {
        entities.pending_records.insert(
            pos,
            Tag::Compound(vec![
                ("id".into(), Tag::String("DUMMY".into())),
                ("x".into(), Tag::Int(pos[0])),
                ("y".into(), Tag::Int(pos[1])),
                ("z".into(), Tag::Int(pos[2])),
            ]),
        );
        entities.pending.insert(pos);
    }
    let loot = GeneratedLootChest::new(
        shadow,
        HorizontalDirection::North,
        "minecraft:chests/simple_dungeon",
        37,
    )?;
    entities.live_records.insert(shadow, loot.block_entity());
    entities.live.insert(shadow);
    let source_entities = stage.block_entities[&chunk].clone();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let pending_positions = |input: &super::CapturedPostprocessingFeatureInput| {
        input
            .terrain
            .feature_block_entities
            .as_ref()
            .unwrap()
            .chunks[&chunk]
            .pending
            .members()
            .clone()
    };
    let mut rows = Vec::new();
    rows.push(format!(
        "initial_loot {}",
        input
            .live_chest(shadow)?
            .unwrap()
            .get("LootTable")
            .is_some()
    ));
    let initial_entities = Arc::clone(input.terrain.feature_block_entities.as_ref().unwrap());
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    let found_shadow = region.resolve_pending_chest(shadow)?;
    region.finish()?;
    assert!(Arc::ptr_eq(
        &initial_entities,
        input.terrain.feature_block_entities.as_ref().unwrap()
    ));
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    let found_pending = region.resolve_pending_chest(pending)?;
    let found_absent = region.resolve_pending_chest(absent)?;
    region.finish()?;
    assert!(!Arc::ptr_eq(
        &initial_entities,
        input.terrain.feature_block_entities.as_ref().unwrap()
    ));
    rows.push(format!(
        "lookup {found_shadow} {found_pending} {found_absent}"
    ));
    rows.push(format!(
        "pending_after_lookup {} {}",
        pending_positions(&input).contains(&shadow),
        pending_positions(&input).contains(&pending)
    ));
    assert!(input.live_chest(pending)?.is_some());
    assert!(input.live_chest(absent)?.is_none());

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(shadow, &chest_state)?;
    region.finish()?;
    rows.push(format!(
        "rewrite_loot {}",
        input
            .live_chest(shadow)?
            .unwrap()
            .get("LootTable")
            .is_some()
    ));
    rows.push(format!(
        "pending_after_rewrite {}",
        pending_positions(&input).contains(&shadow)
    ));
    assert!(input.block_writes()?.is_empty());

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    assert!(region.resolve_pending_chest(shadow)?);
    MonsterRoomWorld::set_chest_loot(&mut region, shadow, 79)?;
    region.finish()?;
    let saved = input.live_chest(shadow)?.unwrap();
    rows.push(format!(
        "new_loot {} {}",
        saved.get("LootTable").is_some(),
        matches!(saved.get("LootTableSeed"), Some(Tag::Long(79)))
    ));

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    assert!(region.resolve_pending_chest(pending)?);
    TreasureWorld::set_chest_loot(
        &mut region,
        pending,
        "minecraft:chests/buried_treasure",
        103,
    )?;
    region.finish()?;
    let saved = input.live_chest(pending)?.unwrap();
    rows.push(format!("treasure_loot {} {}",
        matches!(saved.get("LootTable"), Some(Tag::String(value)) if value.matches("minecraft:chests/buried_treasure")),
        matches!(saved.get("LootTableSeed"), Some(Tag::Long(103)))));

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(placed, &chest_state)?;
    region.finish()?;
    rows.push(format!(
        "placed_pending {}",
        pending_positions(&input).contains(&placed)
    ));

    let before = Arc::clone(input.terrain.feature_block_entities.as_ref().unwrap());
    let mut failed = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    failed.set_proto_block_for_test(shadow, &chest_state)?;
    assert!(
        OreWorld::set_block(
            &mut failed,
            [0, 12, 0],
            &BlockState {
                name: "minecraft:diamond_ore".into(),
                properties: Default::default(),
            },
            2,
        )
        .is_err()
    );
    assert!(failed.finish().is_err());
    assert!(Arc::ptr_eq(
        &before,
        input.terrain.feature_block_entities.as_ref().unwrap()
    ));
    assert_eq!(
        stage.block_entities[&chunk].live_records,
        source_entities.live_records
    );
    assert_eq!(
        stage.block_entities[&chunk].pending_records,
        source_entities.pending_records
    );
    Ok(rows)
}

#[test]
fn converted_features_resolve_and_replace_chests_without_mutating_source() -> Result<()> {
    let rows = converted_feature_chest_scenario()?;
    assert_eq!(
        rows,
        [
            "initial_loot true",
            "lookup true true false",
            "pending_after_lookup true false",
            "rewrite_loot false",
            "pending_after_rewrite true",
            "new_loot true true",
            "treasure_loot true true",
            "placed_pending false"
        ]
    );
    Ok(())
}

#[test]
fn converted_chest_lookup_rejects_unknown_writes_until_chest_replacement() -> Result<()> {
    let (terrain, stage, chunk) = fixture(true, "none");
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let pos = [0, 0, 0];
    let stone = BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    };
    let chest = BlockState {
        name: "minecraft:chest".into(),
        properties: [
            ("facing".into(), "north".into()),
            ("type".into(), "single".into()),
            ("waterlogged".into(), "false".into()),
        ]
        .into(),
    };
    let initial_entities = Arc::clone(input.terrain.feature_block_entities.as_ref().unwrap());
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(pos, &stone)?;
    region.finish()?;
    let after_unclassified = input.terrain.feature_block_entities.as_ref().unwrap();
    assert!(!Arc::ptr_eq(&initial_entities, after_unclassified));
    assert!(Arc::ptr_eq(
        &initial_entities.chunks[&chunk],
        &after_unclassified.chunks[&chunk]
    ));
    assert!(input.live_chest(pos).is_err());
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(pos, &chest)?;
    region.finish()?;
    assert!(!Arc::ptr_eq(
        &initial_entities.chunks[&chunk],
        &input
            .terrain
            .feature_block_entities
            .as_ref()
            .unwrap()
            .chunks[&chunk]
    ));
    assert!(input.live_chest(pos)?.is_some());
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(
        pos,
        &BlockState {
            name: "minecraft:air".into(),
            properties: Default::default(),
        },
    )?;
    region.set_section_block(pos, &chest)?;
    assert!(region.resolve_pending_chest(pos).is_err());
    assert!(region.finish().is_err());
    assert!(input.live_chest(pos)?.is_some());
    assert_eq!(stage.world.block(pos[0], pos[1], pos[2]).unwrap(), &stone);
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_feature_chest_operations_match_java() -> Result<()> {
    let mut actual = super::tests::java_results(
        "ConvertedFeatureChestOracle",
        include_str!("../../tests/java/ConvertedFeatureChestOracle.java"),
    );
    actual.retain(|row| {
        !row.starts_with("waterlog_reset ")
            && !row.starts_with("water_tick ")
            && !row.starts_with("ruin_loot ")
    });
    assert_eq!(converted_feature_chest_scenario()?, actual);
    Ok(())
}

fn converted_feature_beehive_scenario() -> Result<Vec<String>> {
    use crate::worldgen::GeneratedBeeNest;
    use native_persistence::nbt::Tag;
    use native_resources::tree_beehive::BeehiveWorld;

    let (mut terrain, mut stage, chunk) = fixture(true, "none");
    let shadow = [1, 8, 1];
    let placed = [2, 8, 1];
    let state = BlockState {
        name: "minecraft:bee_nest".into(),
        properties: [
            ("facing".into(), "south".into()),
            ("honey_level".into(), "0".into()),
        ]
        .into(),
    };
    let world = Arc::make_mut(&mut terrain.world);
    let state_id = world.intern_state(state.clone());
    world.set_block_id(shadow[0], shadow[1], shadow[2], state_id)?;
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    let entities = stage.block_entities.get_mut(&chunk).unwrap();
    for pos in [shadow, placed] {
        entities.pending_records.insert(
            pos,
            Tag::Compound(vec![
                ("id".into(), Tag::String("DUMMY".into())),
                ("x".into(), Tag::Int(pos[0])),
                ("y".into(), Tag::Int(pos[1])),
                ("z".into(), Tag::Int(pos[2])),
            ]),
        );
        entities.pending.insert(pos);
    }
    let initial = GeneratedBeeNest::new(shadow, vec![17, 18])?.block_entity();
    entities.live_records.insert(shadow, initial.clone());
    entities.live.insert(shadow);
    let source_entities = entities.clone();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let count_and_pending = |input: &super::CapturedPostprocessingFeatureInput, pos| {
        let context = input.terrain.feature_block_entities.as_ref().unwrap();
        assert!(!context.is_unknown(pos));
        let entities = &context.chunks[&chunk];
        let Some(Tag::List { values, .. }) = entities.live_records[&pos].get("bees") else {
            panic!("missing bee list");
        };
        (values.len(), entities.pending.members().contains(&pos))
    };
    let mut rows = Vec::new();
    let (count, pending) = count_and_pending(&input, shadow);
    rows.push(format!("initial {count} {pending}"));
    let before = Arc::clone(input.terrain.feature_block_entities.as_ref().unwrap());
    let mut rejected = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    assert!(rejected.store_bees(shadow, &[1, 2]).is_err());
    drop(rejected);
    assert!(Arc::ptr_eq(
        &before,
        input.terrain.feature_block_entities.as_ref().unwrap()
    ));
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.set_proto_block_for_test(shadow, &state)?;
    region.finish()?;
    let (count, pending) = count_and_pending(&input, shadow);
    let current = &input
        .terrain
        .feature_block_entities
        .as_ref()
        .unwrap()
        .chunks[&chunk]
        .live_records[&shadow];
    rows.push(format!("reset {} {count} {pending}", current != &initial));
    assert!(input.block_writes()?.is_empty());

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.store_bees(shadow, &[79, 103])?;
    region.finish()?;
    let (count, pending) = count_and_pending(&input, shadow);
    rows.push(format!("stored {count} {pending}"));

    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    assert!(region.place_bee_nest(placed)?);
    region.finish()?;
    let (count, pending) = count_and_pending(&input, placed);
    rows.push(format!("placed {count} {pending}"));
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    region.store_bees(placed, &[12, 34, 56])?;
    region.finish()?;
    let (count, pending) = count_and_pending(&input, placed);
    rows.push(format!("fresh_stored {count} {pending}"));

    let context = input.terrain.feature_block_entities.as_ref().unwrap();
    assert_eq!(
        context.chunks[&chunk].live_records[&placed],
        GeneratedBeeNest::new(placed, vec![12, 34, 56])?.block_entity()
    );
    assert_eq!(
        stage.block_entities[&chunk].live_records,
        source_entities.live_records
    );
    assert_eq!(
        stage.block_entities[&chunk].pending_records,
        source_entities.pending_records
    );
    assert!(
        input
            .terrain
            .generated_block_entity_data_with(chunk, |_| Some(false))
            .is_err()
    );

    let before = Arc::clone(input.terrain.feature_block_entities.as_ref().unwrap());
    let mut failed = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    assert!(failed.store_bees([3, 8, 1], &[0, 599]).is_err());
    drop(failed);
    assert!(Arc::ptr_eq(
        &before,
        input.terrain.feature_block_entities.as_ref().unwrap()
    ));
    Ok(rows)
}

#[test]
fn converted_feature_beehives_preserve_live_and_pending_entities() -> Result<()> {
    assert_eq!(
        converted_feature_beehive_scenario()?,
        [
            "initial 2 true",
            "reset true 0 true",
            "stored 2 true",
            "placed 0 false",
            "fresh_stored 3 false",
        ]
    );
    Ok(())
}

#[test]
fn pending_beehive_promotion_requires_a_valid_state() -> Result<()> {
    use native_persistence::nbt::{Tag, TagType};

    let pos = [1, 8, 1];
    let mut entities = super::ConvertedBlockEntities::default();
    entities.pending_records.insert(
        pos,
        Tag::Compound(vec![
            ("id".into(), Tag::String("DUMMY".into())),
            ("x".into(), Tag::Int(pos[0])),
            ("y".into(), Tag::Int(pos[1])),
            ("z".into(), Tag::Int(pos[2])),
        ]),
    );
    entities.pending.insert(pos);
    let mut state = BlockState {
        name: "minecraft:bee_nest".into(),
        properties: [
            ("facing".into(), "south".into()),
            ("honey_level".into(), "6".into()),
        ]
        .into(),
    };
    assert!(entities.promote(pos, state.clone()).is_err());
    assert!(entities.pending.members().contains(&pos));
    assert!(!entities.has_live(pos));
    state.properties.insert("honey_level".into(), "0".into());
    entities.promote(pos, state)?;
    assert!(!entities.pending.members().contains(&pos));
    assert!(matches!(
        entities.live_records[&pos].get("bees"),
        Some(Tag::List { element_type: TagType::End, values }) if values.is_empty()
    ));
    Ok(())
}

fn converted_feature_mark_trace() -> Result<Vec<String>> {
    use crate::worldgen::postprocessing::PostprocessingTask;
    use native_resources::disk_feature::DiskWorld;

    let (mut terrain, mut stage, chunk) = fixture(true, "none");
    terrain.height = 32;
    let world = Arc::make_mut(&mut terrain.world);
    let second = Arc::clone(&world.chunks[&chunk].sections[&0]);
    Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
        .sections
        .insert(1, second);
    terrain.postprocessing.insert(
        chunk,
        vec![false; 2 * native_world::loaded::BLOCK_COUNT].into(),
    );
    let tags = ore_tags();
    let motion = height_tags();
    let mut region = terrain.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    for pos in [
        [1, 8, 1],
        [2, 8, 1],
        [4, 8, 1],
        [4, 8, 1],
        [3, 24, 1],
        [5, 24, 1],
    ] {
        DiskWorld::mark_postprocessing(&mut region, pos)?;
    }
    region.finish()?;
    let marks = Arc::clone(terrain.feature_postprocessing.get(&chunk).unwrap());
    let xs = |marks: &native_core::postprocessing::PostProcessing, section: usize| {
        marks.sections()[section]
            .iter()
            .map(|offset| marks.unpack(section, *offset, chunk.x, chunk.z).unwrap()[0].to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut rows = vec![
        format!("proto0 {}", xs(&marks, 0)),
        format!("proto1 {}", xs(&marks, 1)),
    ];
    let bounds = HeightBounds {
        min_y: 0,
        max_y: 32,
    };
    let heights = [8; 256];
    let data = encode_generated_heightmaps(
        bounds,
        &GeneratedHeightmaps {
            world_surface: Some(&heights),
            ocean_floor: Some(&heights),
            motion_blocking: Some(&heights),
            motion_blocking_no_leaves: Some(&heights),
            ..Default::default()
        },
    )?;
    stage.max_y = 32;
    stage.heightmaps.insert(
        chunk,
        FullHeightmaps::from_converted(bounds, &generated_full_heightmaps(bounds, &data)?)?,
    );
    stage
        .region
        .tasks
        .insert(chunk, PostprocessingTask::new(Arc::clone(&marks), chunk));
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    for pos in [[6, 8, 1], [6, 8, 1], [7, 24, 1]] {
        DiskWorld::mark_postprocessing(&mut region, pos)?;
    }
    region.finish()?;
    let after = input.terrain.feature_postprocessing.get(&chunk).unwrap();
    assert!(Arc::ptr_eq(&marks, after));
    rows.push(format!("full0 {}", xs(after, 0)));
    rows.push(format!("full1 {}", xs(after, 1)));
    assert_eq!(input.block_writes()?.len(), 0);
    assert!(input.has_current_block_snapshot(&terrain, &stage));
    assert!(input.has_current_tick_snapshot(&stage));
    assert!(input.has_current_block_entity_snapshot(&stage));

    while !stage.poll(chunk, 64)? {}
    let mut late = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = late.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
    DiskWorld::mark_postprocessing(&mut region, [8, 8, 1])?;
    region.finish()?;
    assert!(Arc::ptr_eq(
        &marks,
        &late.terrain.feature_postprocessing[&chunk]
    ));
    rows.push("after_clear 0".into());
    Ok(rows)
}

#[test]
fn converted_feature_postprocessing_marks_are_ignored() -> Result<()> {
    assert_eq!(
        converted_feature_mark_trace()?,
        [
            "proto0 1,2,4,4",
            "proto1 3,5",
            "full0 1,2,4,4",
            "full1 3,5",
            "after_clear 0"
        ]
    );
    Ok(())
}

fn resumed_mark_fixture() -> Result<(
    CarvedTerrainWorld,
    GeneratedPostprocessing,
    ChunkPos,
    ChunkPos,
)> {
    use native_core::postprocessing::PostProcessing;

    let (terrain, stage, converted) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    let mut carver = PostProcessing::new(0, 16).unwrap();
    carver.mark(16, 7, 0);
    added.carver_postprocessing = Some(Arc::new(carver));
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&added)?;
    let (mut terrain, stage, _) = append.finish()?;
    let mut previous = PostProcessing::new(0, 16).unwrap();
    previous.mark(17, 8, 1);
    terrain
        .feature_postprocessing
        .insert(neighbor, Arc::new(previous));
    Ok((terrain, stage, converted, neighbor))
}

#[test]
fn unlit_gateway_features_reconcile_generated_block_entities() -> Result<()> {
    use native_persistence::nbt::Tag;
    use native_resources::end_gateway_feature::EndGatewayFeature;

    let origin = [20, 7, 5];
    for (exit, nonempty) in [(None, true), (Some([100, 50, 0]), true), (None, false)] {
        let (base, stage, original) = fixture(true, "none");
        let engine = observed_feature_light(&base, &[original], original, false)?;
        let neighbor = ChunkPos { x: 1, z: 0 };
        let mut added = tests::append_chunk(neighbor, 42);
        let air = added.world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: Default::default(),
        });
        let stone = added.world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: Default::default(),
        });
        let chunk = Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap());
        chunk.status = Some("minecraft:terrain".into());
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
            .blocks
            .as_mut()
            .unwrap()
            .fill(air);
        if nonempty {
            added.world.set_block_id(31, 1, 15, stone).unwrap();
        }
        let mut append = base.begin_captured_postprocessing_append(&stage)?;
        append.insert(&added)?;
        let (terrain, stage, append_proof) = append.finish()?;
        let engine = engine.rebase_after_unlit_terrain_append(
            &append_proof,
            &base,
            &terrain,
            &BTreeSet::from([neighbor]),
            || Ok(()),
        )?;
        let before = terrain.snapshot();

        let registry = [
            "air", "stone", "bedrock", "end_gateway", "bee_nest", "beehive",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let motion = HeightmapTags::load(&mut Tags, &registry)?;
        let tags = ore_tags();
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
        assert!(
            EndGatewayFeature {
                exit,
                exact: exit.is_some(),
            }
            .place(&mut region, origin)?
        );
        region.finish()?;

        let mut classify = |state: &BlockState| match state.name.as_str() {
            "minecraft:bedrock" => Some((false, false)),
            "minecraft:end_gateway" => Some((false, true)),
            _ => fixture_state(state),
        };
        assert!(
            input
                .reconcile_features_without_light_tasks_proved_with(
                    &terrain,
                    &stage,
                    &BTreeSet::new(),
                    &BTreeSet::new(),
                    &mut classify,
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        let result = input.reconcile_features_without_light_tasks_proved_with(
            &terrain,
            &stage,
            &BTreeSet::new(),
            &BTreeSet::from([neighbor]),
            &mut classify,
        );
        if !nonempty {
            let error = result.err().expect("empty light section must be rejected");
            assert!(error.to_string().contains("empty or full protochunk section"));
            assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
            continue;
        }
        let (after, resumed, proof) = result?;
        assert_eq!(proof.unlit_callbacks, BTreeSet::from([neighbor]));
        let rebound = engine.rebase_after_features_without_light_tasks(&proof, &terrain, &after)?;
        assert!(rebound.verify_terrain(&after).is_ok());
        assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
        assert_eq!(
            after.world.block(origin[0], origin[1], origin[2]).unwrap().name,
            "minecraft:end_gateway"
        );
        assert_eq!(
            resumed.world.block(origin[0], origin[1], origin[2]).unwrap().name,
            "minecraft:end_gateway"
        );
        assert_eq!(resumed.light_checks, stage.light_checks);
        let data = after.generated_block_entity_data_with(neighbor, |state| {
            classify(state).map(|(_, entity)| entity)
        })?;
        let Tag::List { values, .. } = data else {
            anyhow::bail!("gateway block entity list is missing")
        };
        assert_eq!(values.len(), 1);
        let expected = if let Some(exit) = exit {
            native_persistence::generated_end_gateway::live(origin, Some(exit), true)
        } else {
            native_persistence::generated_end_gateway::pending(origin)
        };
        assert!(values[0].exact_eq(&expected));
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

        if exit.is_some() {
            Arc::make_mut(input.terrain.generated_entity_order.get_mut(&neighbor).unwrap())
                .remove(origin);
        } else {
            Arc::make_mut(input.terrain.generated_pending_order.get_mut(&neighbor).unwrap())
                .remove(origin);
        }
        let error = input
            .reconcile_features_without_light_tasks_proved_with(
                &terrain,
                &stage,
                &BTreeSet::new(),
                &BTreeSet::from([neighbor]),
                &mut classify,
            )
            .err()
            .expect("incomplete gateway entity history must be rejected");
        assert!(error.to_string().contains("gateway block entity order differs"));
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    }
    Ok(())
}

#[test]
fn resumed_feature_marks_preserve_protochunk_order_and_conversion() -> Result<()> {
    use crate::worldgen::{
        chunk_ticks::{ChunkTicks, ConvertedChunkTicks},
        postprocessing::{ConvertedChunkPostprocessing, PostprocessingTask},
    };
    use native_resources::disk_feature::DiskWorld;

    let (terrain, stage, converted, neighbor) = resumed_mark_fixture()?;
    let before = Arc::clone(&terrain.feature_postprocessing[&neighbor]);
    let ticks = stage.ticks().activated_snapshot();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([converted, neighbor]))?;
    for pos in [[18, 8, 1], [18, 8, 1], [19, 9, 1], [2, 8, 1]] {
        DiskWorld::mark_postprocessing(&mut region, pos)?;
    }
    region.finish()?;
    let (after, mut stage) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    assert!(Arc::ptr_eq(
        &before,
        &terrain.feature_postprocessing[&neighbor]
    ));
    assert_eq!(before.sections()[0], [0x181]);
    assert_eq!(
        after.feature_postprocessing[&neighbor].sections()[0],
        [0x181, 0x182, 0x182, 0x193]
    );
    assert!(!after.feature_postprocessing.contains_key(&converted));
    assert_eq!(stage.ticks().activated_snapshot(), ticks);

    let marks = after.postprocessing_marks_to_date(neighbor).unwrap();
    assert_eq!(marks.sections()[0], [0x070, 0x181, 0x182, 0x182, 0x193]);
    stage.register_retry_neighbor(
        neighbor,
        ConvertedChunkPostprocessing {
            task: PostprocessingTask::new(Arc::new(marks.clone()), neighbor),
            ticks: ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(neighbor, vec![])?,
                fluids: ChunkTicks::from_saved(neighbor, vec![])?,
            },
        },
        super::ConvertedBlockEntities::default(),
        converted_maps_at(16),
        None,
    )?;
    assert_eq!(stage.region.tasks[&neighbor].unstarted_marks()?, &marks);
    Ok(())
}

#[test]
fn resumed_feature_marks_reject_unverifiable_changes() -> Result<()> {
    use native_core::postprocessing::PostProcessing;

    let (terrain, stage, converted, neighbor) = resumed_mark_fixture()?;
    let before = Arc::clone(&terrain.feature_postprocessing[&neighbor]);
    for case in 0..5 {
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        match case {
            0 => {
                input.terrain.feature_postprocessing.remove(&neighbor);
            }
            1 => {
                let mut reordered = PostProcessing::new(0, 16).unwrap();
                reordered.mark(19, 8, 1);
                input
                    .terrain
                    .feature_postprocessing
                    .insert(neighbor, Arc::new(reordered));
            }
            2 => {
                let wrong_bounds = PostProcessing::new(-16, 16).unwrap();
                input
                    .terrain
                    .feature_postprocessing
                    .insert(neighbor, Arc::new(wrong_bounds));
            }
            3 => {
                let marks = PostProcessing::new(0, 16).unwrap();
                input
                    .terrain
                    .feature_postprocessing
                    .insert(converted, Arc::new(marks));
            }
            _ => {
                let marks = PostProcessing::new(0, 16).unwrap();
                input
                    .terrain
                    .feature_postprocessing
                    .insert(ChunkPos { x: 2, z: 0 }, Arc::new(marks));
            }
        }
        assert!(
            input
                .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
                .is_err(),
            "unverifiable mark case {case} was accepted"
        );
        assert!(Arc::ptr_eq(
            &before,
            &terrain.feature_postprocessing[&neighbor]
        ));
    }
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    Arc::make_mut(
        input
            .terrain
            .feature_postprocessing
            .get_mut(&neighbor)
            .unwrap(),
    )
    .mark(18, 8, 1);
    assert!(
        input
            .reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::from([neighbor]),
                &mut fixture_state,
            )
            .is_err()
    );
    Ok(())
}

fn sulfur_resume_fixture() -> Result<(
    CarvedTerrainWorld,
    GeneratedPostprocessing,
    ChunkPos,
    ChunkPos,
)> {
    let (mut terrain, mut stage, converted, neighbor) = resumed_mark_fixture()?;
    let world = Arc::make_mut(&mut terrain.world);
    let stone = world.block_id(0, 0, 0).unwrap();
    let chunk = Arc::make_mut(world.chunks.get_mut(&neighbor).unwrap());
    let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
    section.blocks.as_mut().unwrap().fill(stone);
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    Ok((terrain, stage, converted, neighbor))
}

fn sulfur_motion_tags() -> HeightmapTags {
    struct SulfurTags;
    impl ResourceProvider for SulfurTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path.contains("blocks_motion_in_heightmap").then(|| {
                br#"{"values":["minecraft:stone","minecraft:diamond_block","minecraft:potent_sulfur"]}"#.to_vec()
            }))
        }
    }
    let names = ["air", "stone", "diamond_block", "potent_sulfur"]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
    HeightmapTags::load(&mut SulfurTags, &names).unwrap()
}

fn sulfur_state(value: &str) -> BlockState {
    BlockState {
        name: "minecraft:potent_sulfur".into(),
        properties: [("potent_sulfur_state".into(), value.into())].into(),
    }
}

fn interrupted_sulfur_feature_trace() -> Result<Vec<String>> {
    use native_persistence::nbt::Tag;
    use native_resources::simple_block_feature::SimpleBlockWorld;

    let (terrain, stage, converted, neighbor) = sulfur_resume_fixture()?;
    let before = terrain.snapshot();
    let ticks = stage.ticks().activated_snapshot();
    let tags = ore_tags();
    let motion = sulfur_motion_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([converted, neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    assert!(region.place_simple_state([17, 7, 0], &sulfur_state("wet"))?);
    region.finish()?;
    let (after, stage) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    assert_eq!(before.block(16, 7, 0).unwrap().name, "minecraft:stone");
    assert_eq!(after.snapshot().block(16, 7, 0), Some(&sulfur_state("dry")));
    assert_eq!(stage.ticks().activated_snapshot(), ticks);

    let mut second = after.captured_postprocessing_feature_input(&stage)?;
    let mut region = second.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dormant"))?);
    assert!(region.place_simple_state([18, 7, 0], &sulfur_state("continuous"))?);
    region.finish()?;
    let (after, stage) =
        second.reconcile_light_invariant_features_with(&after, &stage, &mut fixture_state)?;
    let data = after.generated_block_entity_data_with(neighbor, |state| {
        Some(state.name == "minecraft:potent_sulfur")
    })?;
    let Tag::List { values, .. } = &data else {
        anyhow::bail!("generated entities missing")
    };
    assert_eq!(values.len(), 3);
    assert!(
        values
            .iter()
            .all(|value| value.get("id") == Some(&Tag::String("DUMMY".into())))
    );
    let states = [16, 17, 18]
        .into_iter()
        .map(|x| after.snapshot().block(x, 7, 0).unwrap().properties["potent_sulfur_state"].clone())
        .collect::<Vec<_>>()
        .join(",");
    let proto_order = values
        .iter()
        .map(|value| match value.get("x") {
            Some(Tag::Int(x)) => Ok(x.to_string()),
            _ => anyhow::bail!("missing pending entity coordinate"),
        })
        .collect::<Result<Vec<_>>>()?
        .join(",");
    let mut entities = super::ConvertedBlockEntities::from_proto(
        data,
        after.generated_entity_order.get(&neighbor).map(Arc::as_ref),
        after
            .generated_pending_order
            .get(&neighbor)
            .map(Arc::as_ref),
    )?;
    let converted_pending = entities
        .pending
        .positions()?
        .iter()
        .map(|pos| pos[0].to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut promoted = Vec::new();
    for x in [16, 17, 18] {
        let pos = [x, 7, 0];
        assert!(entities.pending.members().contains(&pos));
        let state = after
            .snapshot()
            .block(pos[0], pos[1], pos[2])
            .unwrap()
            .clone();
        entities.promote(pos, state)?;
        assert_eq!(
            entities.live_records[&pos].get("id"),
            Some(&Tag::String("minecraft:potent_sulfur".into()))
        );
        let Some(Tag::String(id)) = entities.live_records[&pos].get("id") else {
            anyhow::bail!("promoted entity id is missing")
        };
        promoted.push(id.to_string_lossy());
    }
    assert!(entities.pending.members().is_empty());
    assert!(Arc::ptr_eq(&after.world, &stage.source));
    Ok(vec![
        format!("states {states}"),
        format!("proto_order {proto_order}"),
        format!("converted_pending {converted_pending}"),
        format!("promoted {}", promoted.join(",")),
        format!("remaining {}", entities.pending.members().len()),
    ])
}

#[test]
fn interrupted_sulfur_features_preserve_pending_entities_across_passes() -> Result<()> {
    assert_eq!(
        interrupted_sulfur_feature_trace()?,
        [
            "states dormant,wet,continuous",
            "proto_order 16,17,18",
            "converted_pending 16,17,18",
            "promoted minecraft:potent_sulfur,minecraft:potent_sulfur,minecraft:potent_sulfur",
            "remaining 0",
        ]
    );
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn interrupted_sulfur_features_match_java_chunk_conversion() -> Result<()> {
    let java = super::tests::java_results(
        "InterruptedSulfurOracle",
        include_str!("../../tests/java/InterruptedSulfurOracle.java"),
    );
    assert_eq!(interrupted_sulfur_feature_trace()?, java);
    Ok(())
}

#[test]
fn interrupted_sulfur_features_rebind_observed_light_without_new_tasks() -> Result<()> {
    use native_resources::simple_block_feature::SimpleBlockWorld;

    let (terrain, stage, converted, neighbor) = sulfur_resume_fixture()?;
    let tags = ore_tags();
    let motion = sulfur_motion_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    region.finish()?;
    let (after, _, proof) = input.reconcile_light_invariant_features_proved_with(
        &terrain,
        &stage,
        &BTreeSet::new(),
        &mut fixture_state,
    )?;
    for has_sky in [false, true] {
        let engine = observed_feature_light(&terrain, &[converted, neighbor], neighbor, has_sky)?;
        let rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
        assert!(rebound.verify_terrain(&after).is_ok());
        assert_eq!(
            rebound.tracker().data_sections(),
            engine.tracker().data_sections()
        );
        assert_eq!(
            rebound.tracker().active_chunks(),
            engine.tracker().active_chunks()
        );
        assert_eq!(rebound.sky_sources(), engine.sky_sources());
        assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
    }
    Ok(())
}

#[test]
fn interrupted_sulfur_features_reject_incomplete_history_and_light_changes() -> Result<()> {
    use native_resources::simple_block_feature::SimpleBlockWorld;

    let (terrain, stage, converted, neighbor) = sulfur_resume_fixture()?;
    let before = terrain.snapshot();
    let tags = ore_tags();
    let motion = sulfur_motion_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    region.finish()?;
    Arc::make_mut(
        input
            .terrain
            .generated_pending_order
            .get_mut(&neighbor)
            .unwrap(),
    )
    .remove([16, 7, 0]);
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([converted]))?;
    assert!(region.place_simple_state([0, 7, 0], &sulfur_state("dry"))?);
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    region.set_section_block([16, 7, 0], &sulfur_state("dry"))?;
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::from([neighbor]),
                &mut fixture_state,
            )
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

    let (mut air_terrain, mut air_stage, _, _) = sulfur_resume_fixture()?;
    let world = Arc::make_mut(&mut air_terrain.world);
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: Default::default(),
    });
    world.set_block_id(16, 7, 0, air)?;
    air_stage.source = air_terrain.snapshot();
    air_stage.world = air_terrain.snapshot();
    let air_before = air_terrain.snapshot();
    let mut input = air_terrain.captured_postprocessing_feature_input(&air_stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    assert!(region.place_simple_state([16, 7, 0], &sulfur_state("dry"))?);
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_with(&air_terrain, &air_stage, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&air_before, &air_terrain.snapshot()));
    Ok(())
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_feature_postprocessing_marks_match_java() -> Result<()> {
    let java = super::tests::java_results(
        "ConvertedFeatureMarkOracle",
        include_str!("../../tests/java/ConvertedFeatureMarkOracle.java"),
    );
    assert_eq!(converted_feature_mark_trace()?, java);
    Ok(())
}

#[test]
fn captured_block_entity_snapshot_detects_content_and_map_history_changes() -> Result<()> {
    use native_persistence::nbt::Tag;

    let (terrain, mut stage, chunk) = fixture(true, "none");
    let pos = [1, 8, 1];
    let entity = Tag::Compound(vec![
        ("id".into(), Tag::String("minecraft:beehive".into())),
        (
            "nested".into(),
            Tag::List {
                element_type: native_persistence::nbt::TagType::Compound,
                values: vec![Tag::Compound(vec![
                    ("nan".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
                    ("zero".into(), Tag::Double(0.0)),
                ])],
            },
        ),
    ]);
    let entities = stage.block_entities.get_mut(&chunk).unwrap();
    entities.live_records.insert(pos, entity);
    entities.live.insert(pos);
    let input = terrain.captured_postprocessing_feature_input(&stage)?;
    assert!(input.has_current_block_entity_snapshot(&stage));
    assert!(input.has_current_block_entity_snapshot(&stage.clone()));

    let mut changed = stage.clone();
    let set_nested = |stage: &mut GeneratedPostprocessing, nan: u32, zero: f64| {
        let Tag::Compound(fields) = stage
            .block_entities
            .get_mut(&chunk)
            .unwrap()
            .live_records
            .get_mut(&pos)
            .unwrap()
        else {
            unreachable!()
        };
        let Tag::List { values, .. } = &mut fields[1].1 else {
            unreachable!()
        };
        let Tag::Compound(nested) = &mut values[0] else {
            unreachable!()
        };
        nested[0].1 = Tag::Float(f32::from_bits(nan));
        nested[1].1 = Tag::Double(zero);
    };
    set_nested(&mut changed, 0x7fc0_0001, -0.0);
    assert!(input.has_current_block_snapshot(&terrain, &changed));
    assert!(input.has_current_tick_snapshot(&changed));
    assert!(!input.has_current_block_entity_snapshot(&changed));

    set_nested(&mut changed, 0x7fc0_0002, 0.0);
    assert!(!input.has_current_block_entity_snapshot(&changed));
    set_nested(&mut changed, 0x7fc0_0001, 0.0);
    assert!(input.has_current_block_entity_snapshot(&changed));

    // HashMap.clear retains its capacity. Equal members and NBT do not imply
    // the same future Java iteration order after insertions.
    let history = &mut changed.block_entities.get_mut(&chunk).unwrap().pending;
    for x in 0..40 {
        history.insert([x, 8, 0]);
    }
    history.clear();
    assert!(history.members().is_empty());
    assert!(!input.has_current_block_entity_snapshot(&changed));

    let mut missing = stage.clone();
    missing.block_entities.remove(&chunk);
    assert!(!input.has_current_block_entity_snapshot(&missing));
    let mut failed = stage.clone();
    failed.failed = true;
    assert!(!input.has_current_block_entity_snapshot(&failed));
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_feature_beehive_operations_match_java() -> Result<()> {
    let actual = super::tests::java_results(
        "ConvertedFeatureBeeNestOracle",
        include_str!("../../tests/java/ConvertedFeatureBeeNestOracle.java"),
    );
    assert_eq!(converted_feature_beehive_scenario()?, actual);
    Ok(())
}

#[test]
fn captured_feature_journal_preserves_order_and_shares_prior_segments() -> Result<()> {
    use crate::worldgen::CapturedFeatureWriteKind as Kind;
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&tests::append_chunk(neighbor, 42))?;
    let (terrain, stage, _) = append.finish()?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: Default::default(),
    };
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block([0, 12, 0], &state("stone"))?;
    assert!(region.set_block([0, 12, 0], &state("ancient_debris"), 2)?);
    assert!(region.set_block([0, 12, 0], &state("ancient_debris"), 2)?);
    region.set_section_block([0, 12, 0], &state("air"))?;
    region.finish()?;
    let previous = input
        .terrain
        .feature_write_journal
        .as_ref()
        .unwrap()
        .last
        .clone()
        .unwrap();
    let first = input.block_writes()?;
    assert_eq!(first.len(), 3);
    let world = input.terrain().snapshot();
    let readable = first
        .iter()
        .map(|entry| {
            (
                entry.kind,
                world.state(entry.before).unwrap().name.as_str(),
                world.state(entry.after).unwrap().name.as_str(),
                entry.converted,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        readable,
        [
            (
                Kind::DirectSection,
                "minecraft:air",
                "minecraft:stone",
                true
            ),
            (
                Kind::ChunkSetBlock,
                "minecraft:stone",
                "minecraft:ancient_debris",
                true
            ),
            (
                Kind::DirectSection,
                "minecraft:ancient_debris",
                "minecraft:air",
                true
            ),
        ]
    );
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block([16, 12, 0], &state("stone"))?;
    region.finish()?;
    let journal = input.terrain.feature_write_journal.as_ref().unwrap();
    assert!(Arc::ptr_eq(
        journal.last.as_ref().unwrap().previous.as_ref().unwrap(),
        &previous
    ));
    let all = input.block_writes()?;
    assert_eq!(&all[..3], first.as_slice());
    assert_eq!(all[3].position, [16, 12, 0]);
    assert_eq!(all[3].kind, Kind::DirectSection);
    assert!(!all[3].converted);
    let snapshot = input.terrain().snapshot();
    let mut failed =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    assert!(
        failed
            .set_block([0, 12, 0], &state("diamond_ore"), 2)
            .is_err()
    );
    assert!(failed.finish().is_err());
    assert_eq!(input.block_writes()?, all);
    assert!(Arc::ptr_eq(&snapshot, &input.terrain().snapshot()));
    Ok(())
}

#[test]
fn captured_generation_history_combines_postprocessing_and_mixed_feature_writes() -> Result<()> {
    use crate::worldgen::{
        CapturedFeatureWriteKind as Feature, CapturedGenerationWriteKind as Kind,
    };

    let (terrain, stage, original) = fixture(true, "stone");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&tests::append_chunk(neighbor, 42))?;
    let (terrain, stage, _) = append.finish()?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: Default::default(),
    };
    let tags = ore_tags();
    let motion = height_tags();
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block([0, 10, 0], &state("air"))?;
    assert!(region.set_block([0, 10, 0], &state("ancient_debris"), 2)?);
    region.set_section_block([16, 12, 0], &state("stone"))?;
    region.finish()?;

    let writes = input.ordered_block_writes(&terrain, &stage)?;
    let world = input.terrain().snapshot();
    let actual = writes
        .iter()
        .map(|write| {
            (
                write.position,
                write.kind,
                write.converted,
                world.state(write.before).unwrap().name.as_str(),
                world.state(write.after).unwrap().name.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            (
                [0, 10, 0],
                Kind::Postprocessing,
                true,
                "minecraft:air",
                "minecraft:stone"
            ),
            (
                [0, 10, 0],
                Kind::Feature(Feature::DirectSection),
                true,
                "minecraft:stone",
                "minecraft:air"
            ),
            (
                [0, 10, 0],
                Kind::Feature(Feature::ChunkSetBlock),
                true,
                "minecraft:air",
                "minecraft:ancient_debris"
            ),
            (
                [16, 12, 0],
                Kind::Feature(Feature::DirectSection),
                false,
                "minecraft:diamond_block",
                "minecraft:stone"
            ),
        ]
    );
    assert_eq!(stage.world.block(0, 10, 0).unwrap().name, "minecraft:stone");
    assert_eq!(terrain.world.block(0, 10, 0).unwrap().name, "minecraft:air");
    Ok(())
}

fn mixed_direct_features_trace() -> Result<Vec<String>> {
    use crate::worldgen::{
        CapturedFeatureWriteKind as Feature, CapturedGenerationWriteKind as Kind,
        chunk_ticks::{ChunkTicks, ConvertedChunkTicks},
        postprocessing::{ConvertedChunkPostprocessing, PostprocessingTask},
    };

    let (terrain, stage, original) = fixture(true, "stone");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    let stone = added.world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    });
    Arc::make_mut(
        Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
            .sections
            .get_mut(&0)
            .unwrap(),
    )
    .blocks
    .as_mut()
    .unwrap()
    .fill(stone);
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&added)?;
    let (terrain, stage, _) = append.finish()?;
    let before_terrain = terrain.snapshot();
    let before_stage = Arc::clone(&stage.world);
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: Default::default(),
    };
    let tags = ore_tags();
    let motion = height_tags();

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block([0, 10, 0], &state("diamond_ore"))?;
    region.set_section_block([16, 7, 0], &state("diamond_ore"))?;
    region.set_section_block([16, 7, 0], &state("ancient_debris"))?;
    region.finish()?;
    let writes = input.ordered_block_writes(&terrain, &stage)?;
    assert_eq!(writes.len(), 4);
    assert_eq!(
        writes
            .iter()
            .map(|write| write.converted)
            .collect::<Vec<_>>(),
        [true, true, false, false]
    );
    let world = input.terrain().snapshot();
    let history = writes
        .iter()
        .map(|write| {
            let operation = match write.kind {
                Kind::Postprocessing => "postprocessing",
                Kind::Feature(_) if write.converted => "full",
                Kind::Feature(_) => "proto",
            };
            format!(
                "{operation}:{}>{}",
                world.state(write.before).unwrap().name,
                world.state(write.after).unwrap().name
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut trace = vec![format!("mixed_history {history}")];

    let (terrain, stage) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    assert_eq!(
        before_terrain.block(16, 7, 0).unwrap().name,
        "minecraft:stone"
    );
    assert_eq!(
        before_stage.block(0, 10, 0).unwrap().name,
        "minecraft:stone"
    );
    assert_eq!(terrain.world.block(0, 10, 0).unwrap().name, "minecraft:air");
    assert_eq!(
        stage.world.block(0, 10, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(
        terrain.world.block(16, 7, 0).unwrap().name,
        "minecraft:ancient_debris"
    );
    assert_eq!(stage.world.block(16, 7, 0), terrain.world.block(16, 7, 0));
    assert!(Arc::ptr_eq(&terrain.world, &stage.source));
    assert_eq!(stage.edits.len(), 2);
    trace.push(format!(
        "mixed_first {} {}",
        stage.world.block(0, 10, 0).unwrap().name,
        stage.world.block(16, 7, 0).unwrap().name
    ));

    let later_neighbor = ChunkPos { x: 2, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    let mut added = tests::append_chunk(later_neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&later_neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    append.insert(&added)?;
    let (terrain, stage, _) = append.finish()?;
    assert!(terrain.world.chunks.contains_key(&later_neighbor));
    assert!(stage.world.chunks.contains_key(&later_neighbor));

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let history = input.ordered_block_writes(&terrain, &stage)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].kind, Kind::Postprocessing);
    assert_eq!(history[1].kind, Kind::Feature(Feature::DirectSection));
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block([0, 10, 0], &state("stone"))?;
    region.set_section_block([16, 7, 0], &state("diamond_ore"))?;
    region.finish()?;
    let (terrain, mut stage) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    assert_eq!(
        terrain.world.block(16, 7, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(stage.edits.len(), 3);
    trace.push(format!(
        "mixed_second {} {}",
        stage.world.block(0, 10, 0).unwrap().name,
        stage.world.block(16, 7, 0).unwrap().name
    ));

    stage.register_retry_neighbor(
        neighbor,
        ConvertedChunkPostprocessing {
            task: PostprocessingTask::new(
                Arc::new(native_core::postprocessing::PostProcessing::new(0, 16).unwrap()),
                neighbor,
            ),
            ticks: ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(neighbor, vec![])?,
                fluids: ChunkTicks::from_saved(neighbor, vec![])?,
            },
        },
        super::ConvertedBlockEntities::default(),
        converted_maps_at(16),
        None,
    )?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    region.set_section_block([16, 7, 0], &state("stone"))?;
    region.finish()?;
    let (terrain, mut stage) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    let next = terrain.captured_postprocessing_feature_input(&stage)?;
    let history = next.ordered_block_writes(&terrain, &stage)?;
    assert_eq!(history.len(), 4);
    assert!(history.iter().all(|write| write.converted));
    assert_eq!(
        stage.source.block(16, 7, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(stage.world.block(16, 7, 0).unwrap().name, "minecraft:stone");
    trace.push(format!(
        "mixed_converted {}>{} {} {}",
        stage.source.block(16, 7, 0).unwrap().name,
        stage.world.block(16, 7, 0).unwrap().name,
        stage.world.block(0, 10, 0).unwrap().name,
        stage.world.block(16, 7, 0).unwrap().name
    ));
    let heights = |chunk| {
        stage.heightmaps[&chunk]
            .first_available_heights(0, 0)
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    trace.push(format!(
        "mixed_heights {} {}",
        heights(original),
        heights(neighbor)
    ));
    while !stage.poll(original, 10)? {}
    let completed = stage.finish()?;
    let neighbor_changes = completed.block_changes_for_chunk(neighbor)?;
    assert_eq!(neighbor_changes.len(), 1);
    assert_eq!(neighbor_changes[0].expected.name, "minecraft:diamond_ore");
    assert_eq!(neighbor_changes[0].replacement.name, "minecraft:stone");
    Ok(trace)
}

#[test]
fn mixed_direct_features_preserve_proto_baseline_and_converted_history() -> Result<()> {
    mixed_direct_features_trace().map(|_| ())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn mixed_direct_features_match_java_conversion_and_heightmaps() -> Result<()> {
    let java = tests::java_results(
        "MixedFeatureReconciliationOracle",
        include_str!("../../tests/java/MixedFeatureReconciliationOracle.java"),
    );
    let mut rust = mixed_direct_features_trace()?;
    rust.extend(mixed_ore_feature_trace()?);
    assert_eq!(java, rust);
    Ok(())
}

fn mixed_ore_feature_trace() -> Result<Vec<String>> {
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    let stone = added.world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    });
    let air = added.world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: Default::default(),
    });
    let chunk = Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap());
    let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
    let blocks = section.blocks.as_mut().unwrap();
    blocks.fill(air);
    blocks[..8 * 256].fill(stone);
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&added)?;
    let (terrain, stage, _) = append.finish()?;
    let engine = observed_feature_light(&terrain, &[original, neighbor], neighbor, true)?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let feature = OreVein::decode(
        &serde_json::json!({
            "type": "minecraft:ore",
            "size": 33,
            "discard_chance_on_air_exposure": 0.0,
            "targets": [{
                "target": { "predicate_type": "minecraft:block_match", "block": "minecraft:stone" },
                "state": "minecraft:diamond_ore"
            }]
        }),
        &mut |value| {
            Ok(BlockState {
                name: value.as_str().unwrap().to_owned(),
                properties: Default::default(),
            })
        },
    )?;
    let mut random = native_core::random::DecorationRandom::new(123);
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    let placed = region.place(&feature, &mut random, [15, 4, 8])?;
    region.finish()?;
    let writes = input.block_writes()?;
    assert!(writes.iter().any(|write| write.converted));
    assert!(writes.iter().any(|write| !write.converted));
    assert!(
        writes
            .iter()
            .all(|write| write.kind == crate::worldgen::CapturedFeatureWriteKind::DirectSection)
    );
    let order = writes
        .iter()
        .map(|write| {
            let [x, y, z] = write.position;
            format!("{x},{y},{z}")
        })
        .collect::<Vec<_>>()
        .join(";");
    let (after_terrain, after_stage, proof) = input
        .reconcile_light_invariant_features_proved_with(
            &terrain,
            &stage,
            &BTreeSet::new(),
            &mut fixture_state,
        )?;
    let rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &after_terrain)?;
    let light_changed = [original, neighbor].into_iter().any(|position| {
        engine
            .tracker()
            .snapshot()
            .same_complete_column(rebound.tracker().snapshot(), position)
            != Some(true)
    }) || engine.tracker().data_sections() != rebound.tracker().data_sections()
        || engine.tracker().active_chunks() != rebound.tracker().active_chunks()
        || engine.tracker().has_pending_saved_data(neighbor)
            != rebound.tracker().has_pending_saved_data(neighbor)
        || engine.sky_sources() != rebound.sky_sources();
    assert!(!light_changed);
    let next = after_terrain.captured_postprocessing_feature_input(&after_stage)?;
    assert_eq!(
        next.ordered_block_writes(&after_terrain, &after_stage)?
            .len(),
        writes.iter().filter(|write| write.converted).count()
    );
    for write in &writes {
        let [x, y, z] = write.position;
        assert_eq!(
            after_stage.world.block(x, y, z).unwrap().name,
            "minecraft:diamond_ore"
        );
        assert_eq!(
            after_terrain.world.block(x, y, z).unwrap().name,
            if write.converted {
                "minecraft:stone"
            } else {
                "minecraft:diamond_ore"
            }
        );
        assert_eq!(
            terrain.world.block(x, y, z).unwrap().name,
            "minecraft:stone"
        );
    }
    let mut positions = Vec::new();
    for x in 0..32 {
        for y in 0..8 {
            for z in 0..16 {
                if after_stage.world.block(x, y, z).unwrap().name == "minecraft:diamond_ore" {
                    positions.push(format!("{x},{y},{z}"));
                }
            }
        }
    }
    Ok(vec![
        format!(
            "mixed_ore {placed} {} {}",
            random.next_long(),
            positions.join(";")
        ),
        format!("mixed_ore_order {order}"),
        format!("mixed_ore_light {light_changed}"),
    ])
}

#[test]
fn mixed_ore_feature_reconciles_across_chunk_conversion() -> Result<()> {
    mixed_ore_feature_trace().map(|_| ())
}

pub(super) fn stone_feature_neighbor(position: ChunkPos) -> crate::worldgen::MaterializedTerrain {
    let mut added = tests::append_chunk(position, 42);
    let stone = added.world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    });
    let chunk = Arc::make_mut(added.world.chunks.get_mut(&position).unwrap());
    chunk.status = Some("minecraft:terrain".into());
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
    added
}

#[test]
fn minecart_candidate_validation_preserves_order_and_rejects_conflicts() -> Result<()> {
    use crate::worldgen::{GeneratedEntityRecord, draft_fresh_mineshaft_chest_minecart};
    use native_persistence::nbt::Tag;

    let (terrain, stage, converted) = fixture(true, "none");
    let destination = ChunkPos { x: -1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&stone_feature_neighbor(destination))?;
    let (mut terrain, stage, _) = append.finish()?;
    let old = Tag::Compound(vec![(
        "unknown".into(),
        Tag::Double(f64::from_bits(0x7ff8_0000_0000_0042)),
    )]);
    terrain.generated_entities = Arc::new(std::collections::BTreeMap::from([(
        destination,
        Arc::new(vec![old]),
    )]));
    let source = Arc::clone(&terrain.generated_entities);
    let first_id = [1, 2, 3, 4];
    let second_id = [5, 6, 7, 8];
    let first = draft_fresh_mineshaft_chest_minecart(first_id, [-0.5, 2.5, 0.5], 17)?;
    let second = draft_fresh_mineshaft_chest_minecart(second_id, [-15.5, 3.5, 0.5], 0)?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([destination]))?;
    region.record_generated_entity([-1, 2, 0], GeneratedEntityRecord::Saved(first.clone()))?;
    region.record_generated_entity([-16, 3, 0], GeneratedEntityRecord::Saved(second.clone()))?;
    region.finish()?;
    let allowed = BTreeSet::from([destination]);
    assert_eq!(
        input.validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())?,
        BTreeSet::from([first_id, second_id])
    );
    assert!(Arc::ptr_eq(&source, &terrain.generated_entities));
    assert_eq!(terrain.recorded_generated_entities(destination)?.len(), 1);
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    let no_ids = BTreeSet::new();
    let no_chunks = BTreeSet::new();
    let checks = super::FeatureMinecartChecks {
        allowed: &allowed,
        known_ids: &no_ids,
    };
    let (reconciled, reconciled_stage, proof) = input
        .reconcile_features_without_light_tasks_with_minecarts(
            &terrain,
            &stage,
            &no_chunks,
            &no_chunks,
            &mut fixture_state,
            false,
            Some(checks),
        )?;
    assert_eq!(
        proof.minecart_uuids(),
        &BTreeSet::from([first_id, second_id])
    );
    let saved = reconciled.recorded_generated_entities(destination)?;
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[1], first);
    assert_eq!(saved[2], second);
    assert_eq!(terrain.recorded_generated_entities(destination)?.len(), 1);
    assert!(Arc::ptr_eq(&source, &terrain.generated_entities));
    assert_eq!(
        reconciled_stage.ticks().game_time(),
        stage.ticks().game_time()
    );
    let engine = observed_feature_light(&terrain, &[converted], converted, false)?;
    let rebound =
        engine.rebase_after_features_without_light_tasks(&proof, &terrain, &reconciled)?;
    assert!(rebound.verify_terrain(&reconciled).is_ok());
    assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
    let conflict = BTreeSet::from([first_id]);
    assert!(
        input
            .reconcile_features_without_light_tasks_with_minecarts(
                &terrain,
                &stage,
                &no_chunks,
                &no_chunks,
                &mut fixture_state,
                false,
                Some(super::FeatureMinecartChecks {
                    allowed: &allowed,
                    known_ids: &conflict,
                }),
            )
            .is_err()
    );
    assert!(
        input
            .reconcile_features_without_light_tasks_with_minecarts(
                &terrain,
                &stage,
                &allowed,
                &no_chunks,
                &mut fixture_state,
                false,
                Some(checks),
            )
            .is_err()
    );
    assert!(
        input
            .validate_mineshaft_minecarts(&terrain, &stage, &BTreeSet::new(), &BTreeSet::new())
            .is_err()
    );
    assert!(
        input
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::from([first_id]))
            .is_err()
    );

    let make_candidate = || -> Result<super::CapturedPostprocessingFeatureInput> {
        let mut changed = terrain.captured_postprocessing_feature_input(&stage)?;
        changed.terrain.generated_entities = Arc::clone(&input.terrain.generated_entities);
        Ok(changed)
    };
    let mut changed = make_candidate()?;
    let list = Arc::make_mut(
        Arc::make_mut(&mut changed.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    );
    list[0] = Tag::Compound(vec![("unknown".into(), Tag::Double(f64::NAN))]);
    assert!(
        changed
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );

    let mut removed = make_candidate()?;
    Arc::make_mut(
        Arc::make_mut(&mut removed.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    )
    .remove(0);
    assert!(
        removed
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );
    let mut reordered = make_candidate()?;
    Arc::make_mut(
        Arc::make_mut(&mut reordered.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    )
    .swap(0, 1);
    assert!(
        reordered
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );

    let mut duplicate = make_candidate()?;
    Arc::make_mut(
        Arc::make_mut(&mut duplicate.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    )
    .push(first.clone());
    assert!(
        duplicate
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );

    let mut misplaced = make_candidate()?;
    Arc::make_mut(
        Arc::make_mut(&mut misplaced.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    )[1] = draft_fresh_mineshaft_chest_minecart(first_id, [0.5, 2.5, 0.5], 17)?;
    assert!(
        misplaced
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );

    let mut unsupported = make_candidate()?;
    let records = Arc::make_mut(
        Arc::make_mut(&mut unsupported.terrain.generated_entities)
            .get_mut(&destination)
            .unwrap(),
    );
    let Tag::Compound(fields) = &mut records[1] else {
        unreachable!()
    };
    fields.push(("unexpected".into(), Tag::Int(1)));
    assert!(
        unsupported
            .validate_mineshaft_minecarts(&terrain, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );

    let mut converted_input = terrain.captured_postprocessing_feature_input(&stage)?;
    Arc::make_mut(&mut converted_input.terrain.generated_entities).insert(
        converted,
        Arc::new(vec![draft_fresh_mineshaft_chest_minecart(
            [9, 10, 11, 12],
            [0.5, 2.5, 0.5],
            0,
        )?]),
    );
    assert!(
        converted_input
            .validate_mineshaft_minecarts(
                &terrain,
                &stage,
                &BTreeSet::from([converted]),
                &BTreeSet::new()
            )
            .is_err()
    );

    let mut stale = terrain.clone();
    Arc::make_mut(&mut stale.generated_entities).clear();
    assert!(
        input
            .validate_mineshaft_minecarts(&stale, &stage, &allowed, &BTreeSet::new())
            .is_err()
    );
    let mut stale_stage = stage.clone();
    stale_stage
        .entity_candidates
        .insert(destination, Some(Arc::new(vec![first])));
    assert!(
        input
            .validate_mineshaft_minecarts(&terrain, &stale_stage, &allowed, &BTreeSet::new())
            .is_err()
    );
    Ok(())
}

#[test]
fn observed_mineshaft_reconciles_only_proven_unlit_arrivals() -> Result<()> {
    use crate::worldgen::{
        MixedMineshaftPlacementContext, MixedOceanRuinPlacement, PreparedDecoration,
        PreparedStructureStart, SavedMineshaftPiece,
        structure_batch::{PlannedMixedStructureDecoration, PlannedStructureStart},
    };
    use native_core::{
        beardifier::{BoundingBox, TerrainAdjustment},
        random::DecorationRandom,
    };
    use native_resources::{
        feature_order::FeatureSchedule,
        mineshaft::{MineshaftGraphPiece, MineshaftGraphPieceKind, MineshaftVariant},
        packs::ResourceId,
        structure_decoration::StructureDecorationEntry,
        structure_piece::StructureFrame,
        structure_start::HorizontalDirection,
    };

    struct Data;
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            match path {
                "data/minecraft/worldgen/biome/plains.json" => {
                    Ok(Some(br#"{"features":[]}"#.to_vec()))
                }
                "data/minecraft/tags/block/unstable_bottom_center.json"
                | "data/minecraft/tags/worldgen/biome/mineshaft_blocking.json" => {
                    Ok(Some(br#"{"values":[]}"#.to_vec()))
                }
                "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                    Ok(Some(br#"{"values":["minecraft:stone","minecraft:spawner"]}"#.to_vec()))
                }
                _ => Tags.read_data(path),
            }
        }
        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            anyhow::ensure!(folder == "worldgen/biome", "unexpected registry");
            Ok(vec![ResourceId::parse("minecraft:plains")?])
        }
    }

    #[derive(Clone)]
    struct NoOcean;
    impl MixedOceanRuinPlacement for NoOcean {
        fn place(
            &mut self,
            _: &mut crate::worldgen::DecorationRegion<'_>,
            _: &mut crate::worldgen::ocean_ruin::PreparedStart,
            _: BoundingBox,
            _: &mut DecorationRandom,
        ) -> Result<()> {
            anyhow::bail!("unexpected ocean ruin")
        }
    }

    let plains = ResourceId::parse("minecraft:plains")?;
    let schedule = FeatureSchedule::load(&mut Data, &[plains.clone()], &BTreeSet::new())?;
    let mut biomes = crate::worldgen::BiomeNeighborhood::new(42, 0, 16)?;
    for z in -1..=1 {
        for x in 0..=2 {
            biomes.insert(Arc::new(crate::worldgen::QuartBiomeChunk::from_values(
                [x, z],
                42,
                0,
                16,
                vec![plains.clone(); 64],
            )?))?;
        }
    }
    let mut random = DecorationRandom::new(0);
    let plan = crate::worldgen::DecorationPlan {
        origin: [16, 0, 0],
        decoration_seed: random.set_decoration_seed(42, 16, 0),
        features: schedule.select([&plains]),
        schedule: &schedule,
        biomes: &biomes,
        generator_min_y: 0,
        generator_height: 16,
        sea_level: 8,
    };
    let registry = [
        "minecraft:air",
        "minecraft:cave_air",
        "minecraft:void_air",
        "minecraft:stone",
        "minecraft:spawner",
        "minecraft:cobweb",
        "minecraft:bee_nest",
        "minecraft:beehive",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let prepared = PreparedDecoration::load_with_mineshaft(
        &mut Data,
        &plan,
        &registry,
        &mut |value| {
            Ok(BlockState {
                name: value.as_str().unwrap().to_owned(),
                properties: Default::default(),
            })
        },
        true,
    )?;
    let entry = StructureDecorationEntry {
        id: ResourceId::parse("minecraft:mineshaft")?,
        step: 0,
        index: 0,
    };
    let room = MineshaftGraphPiece {
        bounds: BoundingBox::new([18, 1, 2], [26, 6, 10]).unwrap(),
        direction: None,
        depth: 0,
        kind: MineshaftGraphPieceKind::Room { entrances: vec![] },
    };
    let start = crate::worldgen::mineshaft::PreparedStart {
        chunk: [1, 0],
        generation_point: [24, 1, 0],
        terrain_adjustment: TerrainAdjustment::None,
        variant: MineshaftVariant::Normal,
        pieces: vec![SavedMineshaftPiece::capture(
            &room,
            MineshaftVariant::Normal,
            false,
        )?],
    };
    let structures = [PlannedMixedStructureDecoration {
        entry: &entry,
        starts: vec![PlannedStructureStart::Mineshaft(&start)],
    }];
    let placement = MixedMineshaftPlacementContext {
        other: NoOcean,
        blocking_biomes: prepared.mineshaft_blocking_biomes().unwrap(),
        uuid_factory: |_: [f64; 3]| Ok(Some([1, 2, 3, 4])),
    };

    let (base, stage, original) = fixture(true, "none");
    let base_engine = observed_feature_light(&base, &[original], original, false)?;
    let mut append = base.begin_captured_postprocessing_append(&stage)?;
    let mut arrivals = BTreeSet::new();
    for z in -1..=1 {
        for x in 0..=2 {
            let position = ChunkPos { x, z };
            if position != original {
                append.insert(&stone_feature_neighbor(position))?;
                arrivals.insert(position);
            }
        }
    }
    let (terrain, stage, append_proof) = append.finish()?;
    let engine = base_engine.rebase_after_unlit_terrain_append(
        &append_proof,
        &base,
        &terrain,
        &arrivals,
        || Ok(()),
    )?;
    let before = terrain.snapshot();
    let mut classify = |state: &BlockState| match state.name.as_str() {
        "minecraft:cave_air" => Some((true, false)),
        "minecraft:spawner" => Some((false, true)),
        "minecraft:cobweb" => Some((false, false)),
        _ => fixture_state(state),
    };

    let target = ChunkPos { x: 1, z: 0 };
    let registered = observed_feature_light(&terrain, &[original, target], original, false)?;
    let error = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_light_using(
            &terrain,
            &stage,
            &prepared,
            &structures,
            &placement,
            &registered,
            &mut classify,
        )
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("feature block updates need callback reconciliation"));
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    assert!(registered.verify_terrain(&terrain).is_ok());

    let (after, after_stage, rebound, effects, _) = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_light_using(
            &terrain,
            &stage,
            &prepared,
            &structures,
            &placement,
            &engine,
            &mut classify,
        )?;
    assert!(effects.placements.is_empty());
    assert!(matches!(
        &effects.starts[0][0],
        PreparedStructureStart::Mineshaft(updated) if updated.pieces == start.pieces
    ));
    assert_eq!(before.block(19, 2, 3).unwrap().name, "minecraft:stone");
    assert_eq!(
        after.snapshot().block(19, 2, 3).unwrap().name,
        "minecraft:cave_air"
    );
    assert_eq!(stage.world.block(19, 2, 3).unwrap().name, "minecraft:stone");
    assert_eq!(
        after_stage.world.block(19, 2, 3).unwrap().name,
        "minecraft:cave_air"
    );
    assert!(!terrain.completed_decoration.contains(&target));
    assert!(after.completed_decoration.contains(&target));
    assert!(engine.verify_terrain(&terrain).is_ok());
    assert!(rebound.verify_terrain(&after).is_ok());
    assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());

    // Exercise the same observed-light boundary with a staged minecart. The
    // callback changes only its private clone; no-policy and duplicate-ID
    // attempts must leave the original terrain and engine untouched.
    #[derive(Clone)]
    struct CartProbe<'a> {
        calls: usize,
        uuid: [i32; 4],
        blocking: &'a native_resources::mineshaft::MineshaftBlockingBiomes,
    }
    impl MixedOceanRuinPlacement for CartProbe<'_> {
        fn place(
            &mut self,
            _: &mut crate::worldgen::DecorationRegion<'_>,
            _: &mut crate::worldgen::ocean_ruin::PreparedStart,
            _: BoundingBox,
            _: &mut DecorationRandom,
        ) -> Result<()> {
            anyhow::bail!("unexpected ocean ruin")
        }
        fn place_mineshaft(
            &mut self,
            region: &mut crate::worldgen::DecorationRegion<'_>,
            start: &mut crate::worldgen::mineshaft::PreparedStart,
            clip: BoundingBox,
            random: &mut DecorationRandom,
            biomes: &crate::worldgen::BiomeNeighborhood,
        ) -> Result<()> {
            self.calls += 1;
            region.place_mineshaft_start(
                start,
                clip,
                biomes,
                self.blocking,
                random,
                &mut |_: [f64; 3]| Ok(None),
            )?;
            region.record_generated_entity(
                [19, 2, 3],
                crate::worldgen::GeneratedEntityRecord::Saved(
                    crate::worldgen::draft_fresh_mineshaft_chest_minecart(
                        self.uuid,
                        [19.5, 2.5, 3.5],
                        42,
                    )?,
                ),
            )
        }
    }
    let cart_id = [11, 12, 13, 14];
    let probe = CartProbe {
        calls: 0,
        uuid: cart_id,
        blocking: prepared.mineshaft_blocking_biomes().unwrap(),
    };
    assert!(
        terrain
            .captured_postprocessing_feature_input(&stage)?
            .execute_mixed_with_observed_light_using(
                &terrain,
                &stage,
                &prepared,
                &structures,
                &probe,
                &engine,
                &mut classify,
            )
            .is_err()
    );
    assert!(
        terrain
            .captured_postprocessing_feature_input(&stage)?
            .execute_mixed_with_observed_minecarts_using(
                &terrain,
                &stage,
                &prepared,
                &structures,
                &probe,
                &engine,
                &mut classify,
                Some(&BTreeSet::from([cart_id])),
            )
            .is_err()
    );
    let (cart_terrain, _, cart_light, effects, proof) = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_minecarts_using(
            &terrain,
            &stage,
            &prepared,
            &structures,
            &probe,
            &engine,
            &mut classify,
            Some(&BTreeSet::new()),
        )?;
    assert_eq!(probe.calls, 0);
    assert_eq!(effects.placement.calls, 1);
    assert_eq!(proof.minecart_uuids(), &BTreeSet::from([cart_id]));
    assert_eq!(cart_terrain.recorded_generated_entities(target)?.len(), 1);
    assert_eq!(
        cart_terrain.snapshot().block(19, 2, 3).unwrap().name,
        "minecraft:cave_air"
    );
    assert_eq!(
        terrain.snapshot().block(19, 2, 3).unwrap().name,
        "minecraft:stone"
    );
    assert!(terrain.recorded_generated_entities(target)?.is_empty());
    assert!(cart_light.verify_terrain(&cart_terrain).is_ok());
    assert!(cart_light.tracker().snapshot() == engine.tracker().snapshot());

    // Place real mineshaft spawners after carving the room, keeping the
    // untouched terrain and observed light engine as the rollback boundary.
    #[derive(Clone)]
    struct SpawnerProbe<'a> {
        blocking: &'a native_resources::mineshaft::MineshaftBlockingBiomes,
    }
    impl MixedOceanRuinPlacement for SpawnerProbe<'_> {
        fn place(
            &mut self,
            _: &mut crate::worldgen::DecorationRegion<'_>,
            _: &mut crate::worldgen::ocean_ruin::PreparedStart,
            _: BoundingBox,
            _: &mut DecorationRandom,
        ) -> Result<()> {
            anyhow::bail!("unexpected ocean ruin")
        }
        fn place_mineshaft(
            &mut self,
            region: &mut crate::worldgen::DecorationRegion<'_>,
            start: &mut crate::worldgen::mineshaft::PreparedStart,
            clip: BoundingBox,
            random: &mut DecorationRandom,
            biomes: &crate::worldgen::BiomeNeighborhood,
        ) -> Result<()> {
            region.place_mineshaft_start(
                start,
                clip,
                biomes,
                self.blocking,
                random,
                &mut |_: [f64; 3]| Ok(None),
            )?;
            region.place_mineshaft_spawner([19, 2, 3])?;
            region.place_mineshaft_spawner([21, 2, 3])?;
            let frame = StructureFrame {
                bounds: BoundingBox::new([27, 1, 11], [29, 3, 15]).unwrap(),
                orientation: Some(HorizontalDirection::South),
            };
            let cave_air = BlockState {
                name: "minecraft:cave_air".into(),
                properties: Default::default(),
            };
            for local in [[2, 1, 0], [2, 1, 2]] {
                let pos = frame.world_position(local);
                region.set_proto_block_for_test(pos, &cave_air)?;
                anyhow::ensure!(
                    region.place_mineshaft_corridor_cobweb(
                        frame,
                        local,
                        1.0,
                        MineshaftVariant::Normal,
                        clip,
                        random,
                    )?,
                    "expected a cobweb placement"
                );
            }
            region.place_mineshaft_spawner([29, 2, 13])
        }
    }
    let spawners = SpawnerProbe {
        blocking: prepared.mineshaft_blocking_biomes().unwrap(),
    };
    assert!(
        terrain
            .captured_postprocessing_feature_input(&stage)?
            .execute_mixed_with_observed_light_using(
                &terrain,
                &stage,
                &prepared,
                &structures,
                &spawners,
                &registered,
                &mut classify,
            )
            .is_err()
    );
    let (spawner_terrain, spawner_stage, spawner_light, _, _) = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_light_using(
            &terrain,
            &stage,
            &prepared,
            &structures,
            &spawners,
            &engine,
            &mut classify,
        )?;
    for pos in [[19, 2, 3], [21, 2, 3], [29, 2, 13]] {
        assert_eq!(
            spawner_terrain.snapshot().block(pos[0], pos[1], pos[2]).unwrap().name,
            "minecraft:spawner"
        );
        assert_eq!(
            spawner_stage.world.block(pos[0], pos[1], pos[2]).unwrap().name,
            "minecraft:spawner"
        );
        assert!(matches!(
            spawner_terrain.generated_monster_entities.get(&pos),
            Some(Some(crate::worldgen::GeneratedMonsterRoomEntity::CaveSpiderSpawner(spawner)))
                if spawner.position == pos
        ));
    }
    let saved_order = spawner_terrain.generated_entity_order[&target].saving_order()?;
    assert_eq!(saved_order.len(), 3);
    assert!(saved_order.contains(&[19, 2, 3]));
    assert!(saved_order.contains(&[21, 2, 3]));
    assert!(saved_order.contains(&[29, 2, 13]));
    assert_eq!(
        spawner_terrain.snapshot().block(29, 2, 11).unwrap().name,
        "minecraft:cobweb"
    );
    assert!(spawner_terrain.generated_pending_order.is_empty());
    assert!(terrain.generated_monster_entities.is_empty());
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    assert!(spawner_light.verify_terrain(&spawner_terrain).is_ok());
    assert!(spawner_light.tracker().snapshot() == engine.tracker().snapshot());

    // Check the record and ordering proof independently of the placement
    // callback, including malformed or incomplete captured sidecars.
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = OreBlockTags::load(&mut Data, &registry, &BTreeSet::new())?;
    let motion = HeightmapTags::load(&mut Data, &registry)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([target]))?;
    let cave_air = BlockState {
        name: "minecraft:cave_air".into(),
        properties: Default::default(),
    };
    for pos in [[19, 2, 3], [21, 2, 3]] {
        region.set_proto_block_for_test(pos, &cave_air)?;
        region.place_mineshaft_spawner(pos)?;
    }
    region.finish()?;
    let writes = input.ordered_block_writes(&terrain, &stage)?;
    let writes = &writes[stage.edits.len()..];
    let converted = BTreeSet::from([original]);
    let unlit = BTreeSet::from([target]);
    let none = BTreeSet::new();
    let check = |source: &CarvedTerrainWorld,
                 candidate: &CarvedTerrainWorld,
                 writes: &[super::CapturedGenerationBlockWrite],
                 converted: &BTreeSet<ChunkPos>,
                 light_only: &BTreeSet<ChunkPos>,
                 unlit: &BTreeSet<ChunkPos>| {
        super::spawner::validate_cave_spider_spawners(
            source, candidate, writes, converted, light_only, unlit,
        )
    };
    check(&terrain, &input.terrain, writes, &converted, &none, &unlit)?;
    assert!(check(&terrain, &input.terrain, writes, &converted, &none, &none).is_err());
    assert!(check(&terrain, &input.terrain, writes, &unlit, &none, &unlit).is_err());
    assert!(check(&terrain, &input.terrain, writes, &converted, &unlit, &unlit).is_err());

    let pos = [19, 2, 3];
    let mut bad = input.terrain.clone();
    Arc::make_mut(&mut bad.generated_monster_entities).insert(
        pos,
        Some(crate::worldgen::GeneratedMonsterRoomEntity::CaveSpiderSpawner(
            crate::worldgen::GeneratedCaveSpiderSpawner {
                position: [19, 3, 3],
            },
        )),
    );
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut bad = input.terrain.clone();
    Arc::make_mut(&mut bad.generated_monster_entities).remove(&pos);
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut bad = input.terrain.clone();
    Arc::make_mut(&mut bad.generated_monster_entities).insert(
        [22, 2, 3],
        Some(crate::worldgen::GeneratedMonsterRoomEntity::CaveSpiderSpawner(
            crate::worldgen::GeneratedCaveSpiderSpawner {
                position: [22, 2, 3],
            },
        )),
    );
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut bad = input.terrain.clone();
    let world = Arc::make_mut(&mut bad.world);
    let stone = world.block_id(17, 1, 1).unwrap();
    world.set_block_id(pos[0], pos[1], pos[2], stone).unwrap();
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut bad = input.terrain.clone();
    bad.generated_entity_order.remove(&target);
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut bad = input.terrain.clone();
    Arc::make_mut(bad.generated_pending_order.entry(target).or_default()).insert(pos);
    assert!(check(&terrain, &bad, writes, &converted, &none, &unlit).is_err());
    let mut source = terrain.clone();
    Arc::make_mut(&mut source.world)
        .saved_block_entities
        .insert(target, native_world::loaded::SavedBlockEntities::Unavailable);
    assert!(check(&source, &input.terrain, writes, &converted, &none, &unlit).is_err());
    let mut source = terrain.clone();
    Arc::make_mut(&mut source.world).live_block_entities.insert(
        target,
        native_world::loaded::SavedBlockEntities::Encoded(Arc::from([1u8, 2, 3])),
    );
    assert!(check(&source, &input.terrain, writes, &converted, &none, &unlit).is_err());
    let mut source = terrain.clone();
    Arc::make_mut(&mut source.world).remember_saved_chunk_source(target, [4; 32]);
    assert!(check(&source, &input.terrain, writes, &converted, &none, &unlit).is_err());
    let mut source = terrain.clone();
    Arc::make_mut(source.generated_pending_order.entry(target).or_default()).insert(pos);
    assert!(check(&source, &input.terrain, writes, &converted, &none, &unlit).is_err());
    let mut source = terrain.clone();
    Arc::make_mut(source.generated_entity_order.entry(target).or_default()).insert(pos);
    assert!(check(&source, &input.terrain, writes, &converted, &none, &unlit).is_err());
    let mut reordered = writes.to_vec();
    let spawner_write = *reordered
        .iter()
        .find(|write| {
            write.position == pos
                && input.terrain.world.state(write.after).unwrap().name == "minecraft:spawner"
        })
        .unwrap();
    reordered.push(spawner_write);
    assert!(check(&terrain, &input.terrain, &reordered, &converted, &none, &unlit).is_err());
    let mut wrong_source = writes.to_vec();
    let transition = wrong_source
        .iter_mut()
        .find(|write| **write == spawner_write)
        .unwrap();
    transition.before = input.terrain.world.block_id(17, 1, 1).unwrap();
    assert!(check(&terrain, &input.terrain, &wrong_source, &converted, &none, &unlit).is_err());
    let mut wrong_kind = writes.to_vec();
    let transition = wrong_kind
        .iter_mut()
        .find(|write| **write == spawner_write)
        .unwrap();
    transition.kind = super::CapturedGenerationWriteKind::Feature(
        crate::worldgen::CapturedFeatureWriteKind::DirectSection,
    );
    assert!(check(&terrain, &input.terrain, &wrong_kind, &converted, &none, &unlit).is_err());
    Ok(())
}

fn observed_feature_light(
    terrain: &CarvedTerrainWorld,
    registered: &[ChunkPos],
    retained: ChunkPos,
    has_sky: bool,
) -> Result<crate::worldgen::QueuedGenerationLightEngine> {
    observed_feature_light_using(terrain, registered, retained, has_sky, |state| {
        fixture_state(state).map(|(air, _)| air)
    })
}

pub(super) fn observed_feature_light_using(
    terrain: &CarvedTerrainWorld,
    registered: &[ChunkPos],
    retained: ChunkPos,
    has_sky: bool,
    is_air: fn(&BlockState) -> Option<bool>,
) -> Result<crate::worldgen::QueuedGenerationLightEngine> {
    use native_world::{
        block_light::LightBounds,
        generation_light::{QueuedLightEvent, QueuedSectionLightTracker},
    };
    let bounds = LightBounds::new(0, 16).unwrap();
    let mut tracker = QueuedSectionLightTracker::fresh(true, has_sky, []).unwrap();
    let mut sources = std::collections::BTreeMap::new();
    for &position in registered {
        tracker.cover_chunk_halo(position).unwrap();
        let events = QueuedSectionLightTracker::initialization_events(
            &terrain.world,
            position,
            bounds,
            is_air,
        )
        .unwrap();
        tracker.apply_events(&events).unwrap();
        let highest = if has_sky {
            let heights: Arc<[i32; 256]> = Arc::from(
                native_world::sky_light::generated_chunk_sky_sources(
                    &terrain.world,
                    bounds,
                    position,
                )
                .unwrap(),
            );
            let highest = *heights.iter().max().unwrap();
            sources.insert(position, heights);
            Some(highest)
        } else {
            None
        };
        tracker
            .apply_events(&[QueuedLightEvent::Enable {
                position,
                enabled: true,
                highest_source_y: highest,
            }])
            .unwrap();
    }
    tracker.cover_chunk_halo(retained).unwrap();
    tracker
        .apply_events(&[QueuedLightEvent::Retain {
            position: retained,
            retain: true,
        }])
        .unwrap();
    crate::worldgen::QueuedGenerationLightEngine::new(
        terrain,
        tracker,
        registered.iter().copied(),
        sources,
        has_sky,
        is_air,
    )
}

#[test]
fn appended_unlit_terrain_preserves_observed_light_and_rejects_stale_inputs() -> Result<()> {
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let retained = ChunkPos { x: 5, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&stone_feature_neighbor(neighbor))?;
    let (expanded, _, proof) = append.finish()?;
    let arrivals = BTreeSet::from([neighbor]);

    for has_sky in [false, true] {
        let engine = observed_feature_light(&terrain, &[original], retained, has_sky)?;
        let visible = engine.tracker().snapshot().clone();
        assert!(engine.tracker().has_pending_saved_data(retained));
        let rebound = engine.rebase_after_unlit_terrain_append(
            &proof,
            &terrain,
            &expanded,
            &arrivals,
            || Ok(()),
        )?;
        assert!(rebound.verify_terrain(&expanded).is_ok());
        assert!(engine.verify_terrain(&terrain).is_ok());
        assert!(rebound.tracker().snapshot() == &visible);
        assert!(rebound.tracker().has_pending_saved_data(retained));
        assert!(rebound.is_registered(original));
        assert!(!rebound.is_registered(neighbor));
        assert!(
            rebound
                .feature_context
                .as_ref()
                .unwrap()
                .unlit_arrivals
                .contains(&neighbor)
        );

        assert!(
            engine
                .rebase_after_unlit_terrain_append(
                    &proof,
                    &terrain,
                    &expanded,
                    &BTreeSet::from([original]),
                    || Ok(()),
                )
                .is_err()
        );
        assert!(
            engine
                .rebase_after_unlit_terrain_append(
                    &proof,
                    &terrain,
                    &expanded,
                    &BTreeSet::from([retained]),
                    || Ok(()),
                )
                .is_err()
        );
        assert!(
            engine
                .rebase_after_unlit_terrain_append(
                    &proof,
                    &terrain,
                    &expanded,
                    &arrivals,
                    || anyhow::bail!("cancelled"),
                )
                .is_err()
        );
        assert!(engine.tracker().snapshot() == &visible);
        assert!(engine.verify_terrain(&terrain).is_ok());

        let mut lit = expanded.clone();
        Arc::make_mut(
            Arc::make_mut(&mut lit.world)
                .chunks
                .get_mut(&neighbor)
                .unwrap(),
        )
        .block_light_correct = true;
        let lit_proof = super::GeneratedTerrainAppendProof {
            before: Arc::clone(&terrain.world),
            after: Arc::clone(&lit.world),
        };
        assert!(engine
            .rebase_after_unlit_terrain_append(
                &lit_proof,
                &terrain,
                &lit,
                &arrivals,
                || Ok(()),
            )
            .is_err());
        assert!(
            engine
                .rebase_after_unlit_terrain_append(&proof, &terrain, &lit, &arrivals, || Ok(()))
                .is_err()
        );
    }

    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&stone_feature_neighbor(retained))?;
    let (expanded, _, proof) = append.finish()?;
    let engine = observed_feature_light(&terrain, &[original], retained, false)?;
    assert!(engine.tracker().has_pending_saved_data(retained));
    assert!(
        engine
            .rebase_after_unlit_terrain_append(
                &proof,
                &terrain,
                &expanded,
                &BTreeSet::from([retained]),
                || Ok(()),
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn interrupted_solid_sulfur_updates_preserve_registered_light() -> Result<()> {
    use native_resources::lake_feature::LakeWorld;

    struct SolidTags;
    impl ResourceProvider for SolidTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path.contains("blocks_motion_in_heightmap").then(|| {
                br#"{"values":["minecraft:stone","minecraft:sulfur","minecraft:deepslate","minecraft:cinnabar","minecraft:dirt"]}"#.to_vec()
            }))
        }
    }

    fn classify(state: &BlockState) -> Option<(bool, bool)> {
        match state.name.as_str() {
            "minecraft:sulfur"
            | "minecraft:deepslate"
            | "minecraft:cinnabar"
            | "minecraft:dirt" => Some((false, false)),
            _ => fixture_state(state),
        }
    }

    for has_sky in [false, true] {
        for source in ["stone", "deepslate", "cinnabar", "dirt"] {
            let (terrain, stage, original) = fixture(true, "none");
            let neighbor = ChunkPos { x: 1, z: 0 };
            let retained = ChunkPos { x: 5, z: 0 };
            let mut added = stone_feature_neighbor(neighbor);
            let id = added.world.intern_state(BlockState {
                name: format!("minecraft:{source}"),
                properties: if source == "deepslate" {
                    [("axis".into(), "y".into())].into()
                } else {
                    Default::default()
                },
            });
            Arc::make_mut(
                Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                    .sections
                    .get_mut(&0)
                    .unwrap(),
            )
            .blocks
            .as_mut()
            .unwrap()
            .fill(id);
            let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
            append.insert(&added)?;
            let (terrain, stage, _) = append.finish()?;
            let engine = observed_feature_light_using(
                &terrain,
                &[original, neighbor],
                retained,
                has_sky,
                |state| classify(state).map(|(air, _)| air),
            )?;
            let tags = ore_tags();
            let registry = ["air", "stone", "sulfur", "deepslate", "cinnabar", "dirt"]
                .into_iter()
                .map(|name| format!("minecraft:{name}"))
                .collect();
            let motion = HeightmapTags::load(&mut SolidTags, &registry)?;
            let sulfur = BlockState {
                name: "minecraft:sulfur".into(),
                properties: Default::default(),
            };
            let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
            let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
            assert!(region.set_lake_block([16, 7, 0], &sulfur)?);
            region.finish()?;
            let result = input.reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::new(),
                &mut classify,
            );
            if source == "dirt" {
                assert!(result.is_err());
                assert!(engine.verify_terrain(&terrain).is_ok());
                assert_eq!(
                    terrain.world.block(16, 7, 0).unwrap().name,
                    "minecraft:dirt"
                );
            } else {
                let (after, resumed, proof) = result?;
                assert_eq!(after.world.block(16, 7, 0), Some(&sulfur));
                assert_eq!(resumed.world.block(16, 7, 0), Some(&sulfur));
                assert_eq!(resumed.light_checks, stage.light_checks);
                let rebound =
                    engine.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
                assert!(rebound.verify_terrain(&after).is_ok());
                assert!(rebound.is_registered(neighbor));
                assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
                assert!(rebound.tracker().has_pending_saved_data(retained));
                assert_eq!(rebound.sky_sources(), engine.sky_sources());
            }
        }
    }
    Ok(())
}

#[test]
fn interrupted_waterlogged_spike_features_preserve_light_and_reject_other_writes() -> Result<()> {
    struct SpikeTags;
    impl ResourceProvider for SpikeTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path
                .contains("blocks_motion_in_heightmap")
                .then(|| br#"{"values":["minecraft:stone","minecraft:sulfur_spike"]}"#.to_vec()))
        }
    }

    fn classify(state: &BlockState) -> Option<(bool, bool)> {
        match state.name.as_str() {
            "minecraft:water" | "minecraft:sulfur_spike" => Some((false, false)),
            _ => fixture_state(state),
        }
    }

    fn spike(direction: &str, thickness: &str, waterlogged: bool) -> BlockState {
        BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: [
                ("vertical_direction".into(), direction.into()),
                ("thickness".into(), thickness.into()),
                ("waterlogged".into(), waterlogged.to_string()),
            ]
            .into(),
        }
    }

    let blocks = ["air", "stone", "water", "sulfur_spike"]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
    let motion = HeightmapTags::load(&mut SpikeTags, &blocks)?;
    let tags = ore_tags();
    for has_sky in [false, true] {
        for registered in [false, true] {
            let (terrain, stage, original) = fixture(true, "none");
            let neighbor = ChunkPos { x: 1, z: 0 };
            let retained = ChunkPos { x: 5, z: 0 };
            let mut added = stone_feature_neighbor(neighbor);
            let source_water = BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), "0".into())].into(),
            };
            let source = added.world.intern_state(source_water.clone());
            Arc::make_mut(
                Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                    .sections
                    .get_mut(&0)
                    .unwrap(),
            )
            .blocks
            .as_mut()
            .unwrap()
            .fill(source);
            let flowing = added.world.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), "1".into())].into(),
            });
            added.world.set_block_id(31, 7, 0, flowing)?;
            let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
            append.insert(&added)?;
            let (terrain, stage, _) = append.finish()?;
            let registrations = if registered {
                vec![original, neighbor]
            } else {
                vec![original]
            };
            let engine = observed_feature_light_using(
                &terrain,
                &registrations,
                retained,
                has_sky,
                |state| classify(state).map(|(air, _)| air),
            )?;

            let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
            let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
            let mut writes = Vec::new();
            for direction in ["up", "down"] {
                for thickness in ["tip_merge", "tip", "frustum", "middle", "base"] {
                    let pos = [16 + writes.len() as i32, 7, 0];
                    let state = spike(direction, thickness, true);
                    region.set_proto_block_for_test(pos, &state)?;
                    writes.push((pos, state));
                }
            }
            region.finish()?;
            let (after, resumed, proof) = input.reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::new(),
                &mut classify,
            )?;
            for (pos, state) in &writes {
                assert_eq!(after.world.block(pos[0], pos[1], pos[2]), Some(state));
                assert_eq!(resumed.world.block(pos[0], pos[1], pos[2]), Some(state));
                assert_eq!(
                    terrain.world.block(pos[0], pos[1], pos[2]),
                    Some(&source_water)
                );
            }
            assert_eq!(resumed.light_checks, stage.light_checks);
            let rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
            assert!(rebound.verify_terrain(&after).is_ok());
            assert_eq!(rebound.is_registered(neighbor), registered);
            assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
            assert!(rebound.tracker().has_pending_saved_data(retained));
            assert_eq!(rebound.sky_sources(), engine.sky_sources());

            for (position, state) in [
                ([17, 7, 0], spike("up", "tip", false)),
                ([31, 7, 0], spike("up", "tip", true)),
            ] {
                let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
                let mut region =
                    input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
                region.set_proto_block_for_test([16, 7, 0], &spike("up", "tip", true))?;
                region.set_proto_block_for_test(position, &state)?;
                region.finish()?;
                assert!(
                    input
                        .reconcile_light_invariant_features_proved_with(
                            &terrain,
                            &stage,
                            &BTreeSet::new(),
                            &mut classify,
                        )
                        .is_err()
                );
                assert_eq!(terrain.world.block(16, 7, 0), Some(&source_water));
                assert!(engine.verify_terrain(&terrain).is_ok());
            }
        }
    }

    let (terrain, stage, converted) = fixture(true, "water");
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([converted]))?;
    region.set_proto_block_for_test([0, 10, 0], &spike("up", "tip", true))?;
    region.finish()?;
    let error = match input.reconcile_light_invariant_features_proved_with(
        &terrain,
        &stage,
        &BTreeSet::new(),
        &mut classify,
    ) {
        Ok(_) => panic!("converted spike write must be rejected"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("converted: true"));
    assert_eq!(stage.world.block(0, 10, 0).unwrap().name, "minecraft:water");
    Ok(())
}

#[test]
fn interrupted_aquatic_features_preserve_water_and_light_history() -> Result<()> {
    struct SeagrassTags;
    impl ResourceProvider for SeagrassTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path
                .contains("blocks_motion_in_heightmap")
                .then(|| br#"{"values":["minecraft:stone"]}"#.to_vec()))
        }
    }

    fn classify(state: &BlockState) -> Option<(bool, bool)> {
        match state.name.as_str() {
            "minecraft:water"
            | "minecraft:seagrass"
            | "minecraft:tall_seagrass"
            | "minecraft:kelp"
            | "minecraft:kelp_plant" => Some((false, false)),
            _ => fixture_state(state),
        }
    }

    let blocks = [
        "air",
        "stone",
        "water",
        "seagrass",
        "tall_seagrass",
        "kelp",
        "kelp_plant",
    ]
    .into_iter()
    .map(|name| format!("minecraft:{name}"))
    .collect();
    let motion = HeightmapTags::load(&mut SeagrassTags, &blocks)?;
    let tags = ore_tags();
    let lower = BlockState {
        name: "minecraft:tall_seagrass".into(),
        properties: [("half".into(), "lower".into())].into(),
    };
    let upper = BlockState {
        name: "minecraft:tall_seagrass".into(),
        properties: [("half".into(), "upper".into())].into(),
    };
    let short = BlockState {
        name: "minecraft:seagrass".into(),
        properties: Default::default(),
    };
    let kelp_body = BlockState {
        name: "minecraft:kelp_plant".into(),
        properties: Default::default(),
    };
    let kelp_head = BlockState {
        name: "minecraft:kelp".into(),
        properties: [("age".into(), "25".into())].into(),
    };
    let kelp_young = BlockState {
        name: "minecraft:kelp".into(),
        properties: [("age".into(), "0".into())].into(),
    };
    let writes = [
        ([16, 7, 0], &lower),
        ([16, 8, 0], &upper),
        ([17, 7, 0], &short),
        ([18, 7, 0], &kelp_body),
        ([18, 8, 0], &kelp_head),
        ([19, 7, 0], &kelp_young),
    ];
    for has_sky in [false, true] {
        for registered in [false, true] {
            let (terrain, stage, original) = fixture(true, "none");
            let neighbor = ChunkPos { x: 1, z: 0 };
            let retained = ChunkPos { x: 5, z: 0 };
            let mut added = stone_feature_neighbor(neighbor);
            let source_water = BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), "0".into())].into(),
            };
            let source = added.world.intern_state(source_water.clone());
            Arc::make_mut(
                Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                    .sections
                    .get_mut(&0)
                    .unwrap(),
            )
            .blocks
            .as_mut()
            .unwrap()
            .fill(source);
            let flowing = added.world.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), "1".into())].into(),
            });
            added.world.set_block_id(31, 7, 0, flowing)?;
            let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
            append.insert(&added)?;
            let (terrain, stage, _) = append.finish()?;
            let registrations = if registered {
                vec![original, neighbor]
            } else {
                vec![original]
            };
            let engine = observed_feature_light_using(
                &terrain,
                &registrations,
                retained,
                has_sky,
                |state| classify(state).map(|(air, _)| air),
            )?;
            let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
            let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
            for (pos, state) in writes {
                region.set_proto_block_for_test(pos, state)?;
            }
            region.finish()?;
            assert_eq!(
                input
                    .block_writes()?
                    .iter()
                    .map(|write| write.position)
                    .collect::<Vec<_>>(),
                writes.iter().map(|(pos, _)| *pos).collect::<Vec<_>>()
            );
            let (after, resumed, proof) = input.reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::new(),
                &mut classify,
            )?;
            for (pos, state) in writes {
                assert_eq!(after.world.block(pos[0], pos[1], pos[2]), Some(state));
                assert_eq!(resumed.world.block(pos[0], pos[1], pos[2]), Some(state));
                assert_eq!(
                    terrain.world.block(pos[0], pos[1], pos[2]),
                    Some(&source_water)
                );
            }
            assert_eq!(resumed.light_checks, stage.light_checks);
            let rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
            assert!(rebound.verify_terrain(&after).is_ok());
            assert_eq!(rebound.is_registered(neighbor), registered);
            assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
            assert!(rebound.tracker().has_pending_saved_data(retained));
            assert_eq!(rebound.sky_sources(), engine.sky_sources());

            let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
            let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
            region.set_proto_block_for_test([16, 7, 0], &lower)?;
            region.set_proto_block_for_test([31, 7, 0], &short)?;
            region.finish()?;
            assert!(
                input
                    .reconcile_light_invariant_features_proved_with(
                        &terrain,
                        &stage,
                        &BTreeSet::new(),
                        &mut classify,
                    )
                    .is_err()
            );
            assert_eq!(terrain.world.block(16, 7, 0), Some(&source_water));
            assert!(engine.verify_terrain(&terrain).is_ok());
        }
    }

    for plant in [&lower, &kelp_body, &kelp_head] {
        let (terrain, stage, converted) = fixture(true, "water");
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([converted]))?;
        region.set_proto_block_for_test([0, 10, 0], plant)?;
        region.finish()?;
        let error = match input.reconcile_light_invariant_features_proved_with(
            &terrain,
            &stage,
            &BTreeSet::new(),
            &mut classify,
        ) {
            Ok(_) => panic!("converted aquatic plant write must be rejected"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("converted: true"));
        assert_eq!(stage.world.block(0, 10, 0).unwrap().name, "minecraft:water");
    }
    Ok(())
}

#[test]
fn interrupted_dry_spike_features_preserve_nonempty_section_history() -> Result<()> {
    struct SpikeTags;
    impl ResourceProvider for SpikeTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path
                .contains("blocks_motion_in_heightmap")
                .then(|| br#"{"values":["minecraft:stone","minecraft:sulfur_spike"]}"#.to_vec()))
        }
    }

    fn classify(state: &BlockState) -> Option<(bool, bool)> {
        match state.name.as_str() {
            "minecraft:cave_air" => Some((true, false)),
            "minecraft:sulfur_spike" => Some((false, false)),
            _ => fixture_state(state),
        }
    }

    fn spike(direction: &str, thickness: &str, wet: bool) -> BlockState {
        BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: [
                ("vertical_direction".into(), direction.into()),
                ("thickness".into(), thickness.into()),
                ("waterlogged".into(), wet.to_string()),
            ]
            .into(),
        }
    }

    let registry = ["air", "cave_air", "stone", "sulfur_spike"]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
    let motion = HeightmapTags::load(&mut SpikeTags, &registry)?;
    let tags = ore_tags();
    for has_sky in [false, true] {
        for air in ["air", "cave_air"] {
            for case in ["registered", "empty", "wet", "ordered", "reversed"] {
                let (terrain, stage, original) = fixture(true, "none");
                let neighbor = ChunkPos { x: 1, z: 0 };
                let retained = ChunkPos { x: 5, z: 0 };
                let original_engine = observed_feature_light_using(
                    &terrain,
                    &[original],
                    retained,
                    has_sky,
                    |state| classify(state).map(|(air, _)| air),
                )?;
                let mut added = stone_feature_neighbor(neighbor);
                let stone = added.world.block_id(31, 7, 0).unwrap();
                let air_state = BlockState {
                    name: format!("minecraft:{air}"),
                    properties: Default::default(),
                };
                let air_id = added.world.intern_state(air_state.clone());
                let blocks = Arc::make_mut(
                    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                        .sections
                        .get_mut(&0)
                        .unwrap(),
                )
                .blocks
                .as_mut()
                .unwrap();
                blocks.fill(air_id);
                if case != "empty" {
                    blocks[7 * 256 + 15] = stone;
                }
                let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
                append.insert(&added)?;
                let (expanded, stage, append_proof) = append.finish()?;
                let unlit = matches!(case, "ordered" | "reversed");
                let engine = if unlit {
                    original_engine.rebase_after_unlit_terrain_append(
                        &append_proof,
                        &terrain,
                        &expanded,
                        &BTreeSet::from([neighbor]),
                        || Ok(()),
                    )?
                } else {
                    observed_feature_light_using(
                        &expanded,
                        &[original, neighbor],
                        retained,
                        has_sky,
                        |state| classify(state).map(|(air, _)| air),
                    )?
                };
                let terrain = expanded;
                let cave_air = BlockState {
                    name: "minecraft:cave_air".into(),
                    properties: Default::default(),
                };
                let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
                let mut region =
                    input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
                if case == "reversed" {
                    region.set_proto_block_for_test([31, 7, 0], &cave_air)?;
                }
                let mut writes = Vec::new();
                for direction in ["up", "down"] {
                    for thickness in ["tip_merge", "tip", "frustum", "middle", "base"] {
                        let pos = [16 + writes.len() as i32, 7, 0];
                        let state = spike(direction, thickness, case == "wet");
                        region.set_proto_block_for_test(pos, &state)?;
                        writes.push((pos, state));
                    }
                }
                if case == "ordered" {
                    region.set_proto_block_for_test([31, 7, 0], &cave_air)?;
                }
                region.finish()?;
                let arrivals = if unlit {
                    BTreeSet::from([neighbor])
                } else {
                    BTreeSet::new()
                };
                let result = input.reconcile_features_without_light_tasks_proved_with(
                    &terrain,
                    &stage,
                    &BTreeSet::new(),
                    &arrivals,
                    &mut classify,
                );
                if matches!(case, "registered" | "ordered") {
                    let (after, resumed, proof) = result?;
                    for (pos, state) in &writes {
                        assert_eq!(after.world.block(pos[0], pos[1], pos[2]), Some(state));
                        assert_eq!(resumed.world.block(pos[0], pos[1], pos[2]), Some(state));
                        assert_eq!(
                            terrain.world.block(pos[0], pos[1], pos[2]),
                            Some(&air_state)
                        );
                    }
                    assert_eq!(resumed.light_checks, stage.light_checks);
                    let rebound = engine
                        .rebase_after_features_without_light_tasks(&proof, &terrain, &after)?;
                    assert!(rebound.verify_terrain(&after).is_ok());
                    assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
                    assert!(rebound.tracker().has_pending_saved_data(retained));
                    assert_eq!(rebound.sky_sources(), engine.sky_sources());
                } else {
                    let error = match result {
                        Err(error) => error.to_string(),
                        Ok(_) => panic!("unsupported spike feature was accepted"),
                    };
                    let reason = match case {
                        "empty" => {
                            "feature writes a non-air block in an empty or full protochunk section"
                        }
                        "wet" => "feature block updates need callback reconciliation",
                        "reversed" => "feature would empty an unlit protochunk section",
                        _ => unreachable!(),
                    };
                    assert!(error.contains(reason), "{error}");
                    assert_eq!(terrain.world.block(16, 7, 0), Some(&air_state));
                    assert!(engine.verify_terrain(&terrain).is_ok());
                }
            }
        }
    }
    Ok(())
}

#[test]
fn interrupted_unlit_lichen_preserves_marks_and_section_history() -> Result<()> {
    use native_resources::multiface_growth::MultifaceWorld;

    struct LichenTags;
    impl ResourceProvider for LichenTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path
                .contains("blocks_motion_in_heightmap")
                .then(|| br#"{"values":["minecraft:stone"]}"#.to_vec()))
        }
    }

    fn classify(state: &BlockState) -> Option<(bool, bool)> {
        match state.name.as_str() {
            "minecraft:cave_air" => Some((true, false)),
            "minecraft:glow_lichen" => Some((false, false)),
            _ => fixture_state(state),
        }
    }

    let registry = ["air", "cave_air", "stone", "glow_lichen"]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
    let motion = HeightmapTags::load(&mut LichenTags, &registry)?;
    let tags = ore_tags();
    for has_sky in [false, true] {
        for air in ["air", "cave_air"] {
            for case in [
                "success",
                "empty",
                "wet",
                "noface",
                "remove",
                "multiple",
                "registered",
                "face_registered",
                "ordered",
                "reversed",
            ] {
                let (terrain, stage, original) = fixture(true, "none");
                let neighbor = ChunkPos { x: 1, z: 0 };
                let retained = ChunkPos { x: 5, z: 0 };
                let original_engine = observed_feature_light_using(
                    &terrain,
                    &[original],
                    retained,
                    has_sky,
                    |state| classify(state).map(|(air, _)| air),
                )?;
                let mut added = stone_feature_neighbor(neighbor);
                let stone = added.world.block_id(31, 7, 15).unwrap();
                let air_state = BlockState {
                    name: format!("minecraft:{air}"),
                    properties: Default::default(),
                };
                let air_id = added.world.intern_state(air_state.clone());
                let old_lichen = glow_lichen_state(32, false);
                let old_lichen_id = added.world.intern_state(old_lichen.clone());
                let blocks = Arc::make_mut(
                    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                        .sections
                        .get_mut(&0)
                        .unwrap(),
                )
                .blocks
                .as_mut()
                .unwrap();
                blocks.fill(air_id);
                if case != "empty" {
                    blocks[7 * 256 + 15 * 16 + 15] = stone;
                }
                if case == "face_registered" {
                    blocks[7 * 256] = old_lichen_id;
                }
                let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
                append.insert(&added)?;
                let (expanded, stage, append_proof) = append.finish()?;
                let engine = if matches!(case, "registered" | "face_registered") {
                    observed_feature_light_using(
                        &expanded,
                        &[original, neighbor],
                        retained,
                        has_sky,
                        |state| classify(state).map(|(air, _)| air),
                    )?
                } else {
                    original_engine.rebase_after_unlit_terrain_append(
                        &append_proof,
                        &terrain,
                        &expanded,
                        &BTreeSet::from([neighbor]),
                        || Ok(()),
                    )?
                };
                let terrain = expanded;
                let cave_air = BlockState {
                    name: "minecraft:cave_air".into(),
                    properties: Default::default(),
                };
                let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
                let mut region =
                    input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
                if case == "reversed" {
                    region.set_proto_block_for_test([31, 7, 15], &cave_air)?;
                }
                let masks: Vec<u8> = if case == "success" {
                    (1..64).collect()
                } else if case == "noface" {
                    vec![0]
                } else if case == "remove" {
                    vec![3]
                } else if case == "multiple" {
                    vec![1]
                } else if case == "face_registered" {
                    vec![40]
                } else {
                    vec![32]
                };
                let mut writes = Vec::new();
                let mut expected_marks = Vec::new();
                for (index, mask) in masks.into_iter().enumerate() {
                    let pos = [16 + index as i32 % 15, 7, index as i32 / 15];
                    let state = glow_lichen_state(mask, case == "wet");
                    assert!(region.set_growth(pos, &state, true)?);
                    region.mark_postprocessing(pos)?;
                    expected_marks.push(pos);
                    writes.push((pos, state));
                }
                if matches!(case, "success" | "remove" | "multiple") {
                    let pos = writes[0].0;
                    let next = match case {
                        "success" => 3,
                        "remove" => 1,
                        "multiple" => 7,
                        _ => unreachable!(),
                    };
                    let state = glow_lichen_state(next, false);
                    region.mark_postprocessing(pos)?;
                    assert!(region.set_growth(pos, &state, false)?);
                    expected_marks.push(pos);
                    writes[0].1 = state;
                }
                if case == "ordered" {
                    region.set_proto_block_for_test([31, 7, 15], &cave_air)?;
                }
                region.finish()?;
                let result = input.reconcile_features_without_light_tasks_proved_with(
                    &terrain,
                    &stage,
                    &BTreeSet::new(),
                    &BTreeSet::from([neighbor]),
                    &mut classify,
                );
                if matches!(
                    case,
                    "success" | "ordered" | "registered" | "face_registered"
                ) {
                    let (after, resumed, proof) = result?;
                    for (pos, state) in &writes {
                        assert_eq!(after.world.block(pos[0], pos[1], pos[2]), Some(state));
                        assert_eq!(resumed.world.block(pos[0], pos[1], pos[2]), Some(state));
                        let source = if case == "face_registered" {
                            &old_lichen
                        } else {
                            &air_state
                        };
                        assert_eq!(terrain.world.block(pos[0], pos[1], pos[2]), Some(source));
                    }
                    let marks = &after.feature_postprocessing[&neighbor];
                    let positions: Vec<_> = marks.sections()[0]
                        .iter()
                        .map(|offset| marks.unpack(0, *offset, neighbor.x, neighbor.z).unwrap())
                        .collect();
                    assert_eq!(positions, expected_marks);
                    assert_eq!(resumed.light_checks, stage.light_checks);
                    let rebound =
                        engine.rebase_after_features_without_light_tasks(&proof, &terrain, &after);
                    if case == "registered" {
                        assert!(rebound.is_err());
                        assert!(engine.verify_terrain(&terrain).is_ok());
                    } else {
                        let rebound = rebound?;
                        assert!(rebound.verify_terrain(&after).is_ok());
                        assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
                        assert!(rebound.tracker().has_pending_saved_data(retained));
                        assert_eq!(rebound.sky_sources(), engine.sky_sources());
                    }
                } else {
                    assert!(result.is_err(), "unsupported {case} lichen was accepted");
                    assert_eq!(terrain.world.block(16, 7, 0), Some(&air_state));
                    assert!(engine.verify_terrain(&terrain).is_ok());
                }
            }
        }
    }
    Ok(())
}

#[test]
fn interrupted_unlit_liquid_features_preserve_observed_light() -> Result<()> {
    use native_resources::lake_feature::LakeWorld;

    fn check(source: &str, fluid: &str, level: &str, has_sky: bool) -> Result<()> {
        struct WaterTags;
        impl ResourceProvider for WaterTags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }

            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok(path.contains("blocks_motion_in_heightmap").then(|| {
                br#"{"values":["minecraft:stone","minecraft:sulfur","minecraft:deepslate","minecraft:cinnabar","minecraft:bee_nest","minecraft:beehive"]}"#.to_vec()
            }))
            }
        }
        let (terrain, stage, original) = fixture(true, "none");
        let neighbor = ChunkPos { x: 1, z: 0 };
        let retained = ChunkPos { x: 5, z: 0 };
        let engine = observed_feature_light(&terrain, &[original], retained, has_sky)?;
        let mut added = stone_feature_neighbor(neighbor);
        let source_id = added.world.intern_state(BlockState {
            name: format!("minecraft:{source}"),
            properties: if source == "deepslate" {
                [("axis".into(), "y".into())].into()
            } else {
                Default::default()
            },
        });
        Arc::make_mut(
            Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(source_id);
        let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
        append.insert(&added)?;
        let (expanded, stage, append_proof) = append.finish()?;
        let engine = engine.rebase_after_unlit_terrain_append(
            &append_proof,
            &terrain,
            &expanded,
            &BTreeSet::from([neighbor]),
            || Ok(()),
        )?;
        let terrain = expanded;
        let liquid = BlockState {
            name: format!("minecraft:{fluid}"),
            properties: [("level".into(), level.into())].into(),
        };
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let tags = ore_tags();
        let blocks = [
            "air",
            "stone",
            "water",
            "lava",
            "sulfur",
            "deepslate",
            "cinnabar",
            "diamond_block",
            "bee_nest",
            "beehive",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let motion = HeightmapTags::load(&mut WaterTags, &blocks)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
        assert!(region.set_lake_block([16, 7, 0], &liquid)?);
        region.finish()?;
        let mut classify = |state: &BlockState| match state.name.as_str() {
            "minecraft:water"
            | "minecraft:lava"
            | "minecraft:sulfur"
            | "minecraft:deepslate"
            | "minecraft:cinnabar" => Some((false, false)),
            _ => fixture_state(state),
        };
        assert!(
            input
                .reconcile_light_invariant_features_proved_with(
                    &terrain,
                    &stage,
                    &BTreeSet::new(),
                    &mut classify,
                )
                .is_err()
        );
        let result = input.reconcile_features_without_light_tasks_proved_with(
            &terrain,
            &stage,
            &BTreeSet::new(),
            &BTreeSet::from([neighbor]),
            &mut classify,
        );
        if level != "0" {
            assert!(result.is_err());
            assert_eq!(
                terrain.world.block(16, 7, 0).unwrap().name,
                format!("minecraft:{source}")
            );
            assert!(engine.verify_terrain(&terrain).is_ok());
            return Ok(());
        }
        let (after, resumed, proof) = result?;
        assert_eq!(after.world.block(16, 7, 0), Some(&liquid));
        assert_eq!(resumed.world.block(16, 7, 0), Some(&liquid));
        assert_eq!(
            terrain.world.block(16, 7, 0).unwrap().name,
            format!("minecraft:{source}")
        );
        assert_eq!(resumed.light_checks, stage.light_checks);
        let rebound = engine.rebase_after_features_without_light_tasks(&proof, &terrain, &after)?;
        assert!(rebound.verify_terrain(&after).is_ok());
        assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
        assert!(rebound.tracker().has_pending_saved_data(retained));
        assert_eq!(rebound.sky_sources(), engine.sky_sources());
        let mut registered = engine.clone();
        registered
            .registered
            .insert(neighbor, Arc::clone(&terrain.world.chunks[&neighbor]));
        assert!(
            registered
                .rebase_after_features_without_light_tasks(&proof, &terrain, &after)
                .is_err()
        );
        assert!(engine.verify_terrain(&terrain).is_ok());
        Ok(())
    }

    for source in ["sulfur", "stone", "deepslate", "cinnabar"] {
        for has_sky in [false, true] {
            for fluid in ["water", "lava"] {
                check(source, fluid, "0", has_sky)?;
            }
        }
    }
    check("deepslate", "lava", "1", true)?;
    Ok(())
}

#[test]
fn interrupted_unlit_cave_air_keeps_sections_nonempty() -> Result<()> {
    use native_resources::lake_feature::LakeWorld;

    struct CaveTags;
    impl ResourceProvider for CaveTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path.contains("blocks_motion_in_heightmap").then(|| {
                br#"{"values":["minecraft:stone","minecraft:sulfur","minecraft:deepslate","minecraft:cinnabar"]}"#
                    .to_vec()
            }))
        }
    }

    for has_sky in [false, true] {
        for source in ["sulfur", "stone", "deepslate", "cinnabar"] {
            for writes in [1, 2] {
                let (terrain, stage, original) = fixture(true, "none");
                let neighbor = ChunkPos { x: 1, z: 0 };
                let retained = ChunkPos { x: 5, z: 0 };
                let engine = observed_feature_light(&terrain, &[original], retained, has_sky)?;
                let mut added = stone_feature_neighbor(neighbor);
                let solid = added.world.intern_state(BlockState {
                    name: format!("minecraft:{source}"),
                    properties: if source == "deepslate" {
                        [("axis".into(), "y".into())].into()
                    } else {
                        Default::default()
                    },
                });
                let air = added.world.intern_state(BlockState {
                    name: "minecraft:air".into(),
                    properties: Default::default(),
                });
                let blocks = Arc::make_mut(
                    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                        .sections
                        .get_mut(&0)
                        .unwrap(),
                )
                .blocks
                .as_mut()
                .unwrap();
                blocks.fill(air);
                blocks[7 * 256] = solid;
                blocks[7 * 256 + 1] = solid;
                let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
                append.insert(&added)?;
                let (expanded, stage, append_proof) = append.finish()?;
                let engine = engine.rebase_after_unlit_terrain_append(
                    &append_proof,
                    &terrain,
                    &expanded,
                    &BTreeSet::from([neighbor]),
                    || Ok(()),
                )?;
                let terrain = expanded;
                let cave_air = BlockState {
                    name: "minecraft:cave_air".into(),
                    properties: Default::default(),
                };
                let tags = ore_tags();
                let registry = [
                    "air",
                    "cave_air",
                    "stone",
                    "sulfur",
                    "deepslate",
                    "cinnabar",
                ]
                .into_iter()
                .map(|name| format!("minecraft:{name}"))
                .collect();
                let motion = HeightmapTags::load(&mut CaveTags, &registry)?;
                let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
                let mut region =
                    input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
                for x in 16..16 + writes {
                    assert!(region.set_lake_block([x, 7, 0], &cave_air)?);
                }
                region.finish()?;
                let mut classify = |state: &BlockState| match state.name.as_str() {
                    "minecraft:cave_air" => Some((true, false)),
                    "minecraft:sulfur" | "minecraft:deepslate" | "minecraft:cinnabar" => {
                        Some((false, false))
                    }
                    _ => fixture_state(state),
                };
                let result = input.reconcile_features_without_light_tasks_proved_with(
                    &terrain,
                    &stage,
                    &BTreeSet::new(),
                    &BTreeSet::from([neighbor]),
                    &mut classify,
                );
                if writes == 2 {
                    match result {
                        Err(error) => assert!(
                            error
                                .to_string()
                                .contains("feature would empty an unlit protochunk section")
                        ),
                        Ok(_) => panic!("feature incorrectly emptied the section"),
                    }
                    assert_eq!(
                        terrain.world.block(16, 7, 0).unwrap().name,
                        format!("minecraft:{source}")
                    );
                    assert!(engine.verify_terrain(&terrain).is_ok());
                } else {
                    let (after, resumed, proof) = result?;
                    assert_eq!(after.world.block(16, 7, 0), Some(&cave_air));
                    assert_eq!(resumed.world.block(16, 7, 0), Some(&cave_air));
                    let rebound = engine
                        .rebase_after_features_without_light_tasks(&proof, &terrain, &after)?;
                    assert!(rebound.verify_terrain(&after).is_ok());
                    assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
                    assert!(rebound.tracker().has_pending_saved_data(retained));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn interrupted_unlit_air_variants_require_a_nonempty_section() -> Result<()> {
    use native_resources::lake_feature::LakeWorld;

    struct AirTags;
    impl ResourceProvider for AirTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(path
                .contains("blocks_motion_in_heightmap")
                .then(|| br#"{"values":["minecraft:stone"]}"#.to_vec()))
        }
    }

    for has_sky in [false, true] {
        for solids in 0..=2 {
            let (terrain, stage, original) = fixture(true, "none");
            let neighbor = ChunkPos { x: 1, z: 0 };
            let retained = ChunkPos { x: 5, z: 0 };
            let engine = observed_feature_light(&terrain, &[original], retained, has_sky)?;
            let mut added = stone_feature_neighbor(neighbor);
            let stone = added.world.block_id(16, 7, 0).unwrap();
            let air = added.world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: Default::default(),
            });
            let blocks = Arc::make_mut(
                Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
                    .sections
                    .get_mut(&0)
                    .unwrap(),
            )
            .blocks
            .as_mut()
            .unwrap();
            blocks.fill(air);
            for x in 1..=solids {
                blocks[7 * 256 + x] = stone;
            }
            let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
            append.insert(&added)?;
            let (expanded, stage, append_proof) = append.finish()?;
            let engine = engine.rebase_after_unlit_terrain_append(
                &append_proof,
                &terrain,
                &expanded,
                &BTreeSet::from([neighbor]),
                || Ok(()),
            )?;
            let terrain = expanded;
            let cave_air = BlockState {
                name: "minecraft:cave_air".into(),
                properties: Default::default(),
            };
            let registry = ["air", "cave_air", "stone"]
                .into_iter()
                .map(|name| format!("minecraft:{name}"))
                .collect();
            let motion = HeightmapTags::load(&mut AirTags, &registry)?;
            let tags = ore_tags();
            let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
            let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
            if solids == 2 {
                assert!(region.set_lake_block([17, 7, 0], &cave_air)?);
            }
            assert!(region.set_lake_block([16, 7, 0], &cave_air)?);
            region.finish()?;
            let mut classify = |state: &BlockState| match state.name.as_str() {
                "minecraft:cave_air" => Some((true, false)),
                _ => fixture_state(state),
            };
            let result = input.reconcile_features_without_light_tasks_proved_with(
                &terrain,
                &stage,
                &BTreeSet::new(),
                &BTreeSet::from([neighbor]),
                &mut classify,
            );
            if solids == 0 {
                match result {
                    Err(error) => assert!(
                        error
                            .to_string()
                            .contains("feature writes air in an empty protochunk section")
                    ),
                    Ok(_) => panic!("feature incorrectly changed an empty section"),
                }
                assert_eq!(terrain.world.block(16, 7, 0).unwrap().name, "minecraft:air");
                assert!(engine.verify_terrain(&terrain).is_ok());
            } else {
                let (after, resumed, proof) = result?;
                assert_eq!(after.world.block(16, 7, 0), Some(&cave_air));
                assert_eq!(resumed.world.block(16, 7, 0), Some(&cave_air));
                assert_eq!(resumed.light_checks, stage.light_checks);
                let rebound =
                    engine.rebase_after_features_without_light_tasks(&proof, &terrain, &after)?;
                assert!(rebound.verify_terrain(&after).is_ok());
                assert!(rebound.tracker().snapshot() == engine.tracker().snapshot());
                assert!(rebound.tracker().has_pending_saved_data(retained));
            }
        }
    }
    Ok(())
}

fn proto_feature_light_trace() -> Vec<String> {
    use crate::worldgen::schedule::GenerationStage;

    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: if matches!(name, "water" | "lava") {
            [("level".into(), "0".into())].into()
        } else if name == "deepslate" {
            [("axis".into(), "y".into())].into()
        } else {
            Default::default()
        },
    };
    let transitions = [
        ("sulfur_water", state("sulfur"), state("water"), false),
        ("stone_water", state("stone"), state("water"), false),
        ("sulfur_stone", state("sulfur"), state("stone"), false),
        ("air_stone", state("air"), state("stone"), true),
        ("air_bedrock", state("air"), state("bedrock"), true),
        (
            "air_bedrock_nonempty",
            state("air"),
            state("bedrock"),
            false,
        ),
        ("air_gateway", state("air"), state("end_gateway"), true),
        (
            "air_gateway_nonempty",
            state("air"),
            state("end_gateway"),
            false,
        ),
        ("air_spawner", state("air"), state("spawner"), true),
        (
            "air_spawner_nonempty",
            state("air"),
            state("spawner"),
            false,
        ),
        (
            "cave_air_spawner_nonempty",
            state("cave_air"),
            state("spawner"),
            false,
        ),
        ("air_cobweb", state("air"), state("cobweb"), true),
        (
            "cave_air_cobweb_nonempty",
            state("cave_air"),
            state("cobweb"),
            false,
        ),
        (
            "cobweb_spawner_nonempty",
            state("cobweb"),
            state("spawner"),
            false,
        ),
        ("sulfur_cave_air", state("sulfur"), state("cave_air"), true),
        ("stone_cave_air", state("stone"), state("cave_air"), true),
        (
            "sulfur_cave_air_nonempty",
            state("sulfur"),
            state("cave_air"),
            false,
        ),
        (
            "stone_cave_air_nonempty",
            state("stone"),
            state("cave_air"),
            false,
        ),
        ("deepslate_water", state("deepslate"), state("water"), false),
        (
            "deepslate_cave_air",
            state("deepslate"),
            state("cave_air"),
            true,
        ),
        (
            "deepslate_cave_air_nonempty",
            state("deepslate"),
            state("cave_air"),
            false,
        ),
        ("air_cave_air", state("air"), state("cave_air"), false),
        (
            "air_cave_air_nonempty",
            state("air"),
            state("cave_air"),
            false,
        ),
        ("cinnabar_water", state("cinnabar"), state("water"), false),
        (
            "cinnabar_cave_air",
            state("cinnabar"),
            state("cave_air"),
            true,
        ),
        (
            "cinnabar_cave_air_nonempty",
            state("cinnabar"),
            state("cave_air"),
            false,
        ),
        (
            "deepslate_sulfur",
            state("deepslate"),
            state("sulfur"),
            false,
        ),
        ("stone_sulfur", state("stone"), state("sulfur"), false),
        ("cinnabar_sulfur", state("cinnabar"), state("sulfur"), false),
        ("sulfur_lava", state("sulfur"), state("lava"), false),
        ("stone_lava", state("stone"), state("lava"), false),
        ("deepslate_lava", state("deepslate"), state("lava"), false),
        ("cinnabar_lava", state("cinnabar"), state("lava"), false),
    ];
    let mut trace = Vec::new();
    for (name, stage) in [
        ("terrain", GenerationStage::Terrain),
        ("features", GenerationStage::Features),
        ("initialize_light", GenerationStage::InitializeLight),
    ] {
        for (transition, before, after, section_changes) in &transitions {
            let initialized = stage >= GenerationStage::InitializeLight;
            let checks = initialized
                && !native_world::block_light::same_light_behavior(before, after).unwrap();
            let sections = initialized && *section_changes;
            let mut line = format!(
                "{name} {transition} {} {}",
                u8::from(checks),
                u8::from(sections)
            );
            if after.name == "minecraft:cave_air" {
                line.push_str(if *section_changes || *transition == "air_cave_air" {
                    " minecraft:air minecraft:cave_air"
                } else {
                    " minecraft:cave_air minecraft:cave_air"
                });
            }
            trace.push(line);
        }
    }
    trace
}

fn glow_lichen_state(mask: u8, wet: bool) -> BlockState {
    let mut properties: std::collections::BTreeMap<String, String> =
        ["down", "up", "north", "south", "west", "east"]
            .into_iter()
            .enumerate()
            .map(|(index, face)| (face.into(), (mask & (1 << index) != 0).to_string()))
            .collect();
    properties.insert("waterlogged".into(), wet.to_string());
    BlockState {
        name: "minecraft:glow_lichen".into(),
        properties,
    }
}

fn proto_lichen_feature_trace() -> Vec<String> {
    use crate::worldgen::schedule::GenerationStage;

    let mut trace = Vec::new();
    for (name, stage) in [
        ("terrain", GenerationStage::Terrain),
        ("features", GenerationStage::Features),
        ("initialize_light", GenerationStage::InitializeLight),
    ] {
        for source in ["air", "cave_air"] {
            let before = BlockState {
                name: format!("minecraft:{source}"),
                properties: Default::default(),
            };
            for anchor in [false, true] {
                for mask in 0..64 {
                    let lichen = glow_lichen_state(mask, false);
                    let same = native_world::block_light::same_light_behavior(&before, &lichen)
                        .expect("known lichen light state");
                    assert_eq!(same, mask == 0);
                    let initialized = stage >= GenerationStage::InitializeLight;
                    let visible = if anchor { source } else { "air" };
                    trace.push(format!(
                        "{name} minecraft:{source} {anchor} {mask} minecraft:{visible} minecraft:{source} {} {} {}",
                        if mask == 0 { 0 } else { 7 },
                        u8::from(initialized && !same),
                        u8::from(initialized && !anchor),
                    ));
                }
            }
        }
        for previous in 1u8..64 {
            for face in 0..6 {
                if previous & (1 << face) != 0 {
                    continue;
                }
                let next = previous | (1 << face);
                assert_eq!(
                    native_world::block_light::same_light_behavior(
                        &glow_lichen_state(previous, false),
                        &glow_lichen_state(next, false),
                    ),
                    Some(true)
                );
                trace.push(format!("{name} add {previous} {next} 0 0"));
            }
        }
    }
    trace
}

#[test]
fn dry_lichen_light_states_are_consistent() {
    assert_eq!(proto_lichen_feature_trace().len(), 1326);
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn dry_lichen_feature_callbacks_and_sources_match_java() {
    let java = super::tests::java_results(
        "ProtoLichenFeatureOracle",
        include_str!("../../tests/java/ProtoLichenFeatureOracle.java"),
    );
    assert_eq!(proto_lichen_feature_trace(), java);
}

fn proto_aquatic_feature_trace() -> Vec<String> {
    use native_world::fluid::{FluidKind, FluidState};

    let mut plants = vec![
        (
            "seagrass".to_owned(),
            BlockState {
                name: "minecraft:seagrass".into(),
                properties: Default::default(),
            },
        ),
        (
            "lower".to_owned(),
            BlockState {
                name: "minecraft:tall_seagrass".into(),
                properties: [("half".into(), "lower".into())].into(),
            },
        ),
        (
            "upper".to_owned(),
            BlockState {
                name: "minecraft:tall_seagrass".into(),
                properties: [("half".into(), "upper".into())].into(),
            },
        ),
        (
            "kelp_plant".to_owned(),
            BlockState {
                name: "minecraft:kelp_plant".into(),
                properties: Default::default(),
            },
        ),
    ];
    for age in 0..=25 {
        plants.push((
            format!("kelp_{age}"),
            BlockState {
                name: "minecraft:kelp".into(),
                properties: [("age".into(), age.to_string())].into(),
            },
        ));
    }
    let mut trace = Vec::new();
    for stage in ["terrain", "features", "initialize_light"] {
        for level in 0..16 {
            let water = BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), level.to_string())].into(),
            };
            for (variant, plant) in &plants {
                assert_eq!(
                    native_world::block_light::same_light_behavior(&water, plant),
                    Some(true)
                );
                assert_eq!(
                    native_world::block_light::skips_light_check_for_edit(&water, plant),
                    Some(true)
                );
                assert_eq!(
                    native_world::block_light::skips_light_check_for_edit(plant, &water),
                    Some(true)
                );
                let fluid = FluidState::from_block(plant).unwrap().unwrap();
                assert_eq!(fluid.kind, FluidKind::Water);
                assert!(fluid.source && !fluid.falling);
                trace.push(format!(
                    "{stage} {level} {variant} 0 0 minecraft:water {} {}",
                    fluid.source, fluid.amount
                ));
            }
        }
    }
    trace
}

#[test]
fn aquatic_plant_light_and_fluid_states_are_consistent() {
    assert_eq!(proto_aquatic_feature_trace().len(), 1440);
    let water = BlockState {
        name: "minecraft:water".into(),
        properties: [("level".into(), "0".into())].into(),
    };
    let invalid = BlockState {
        name: "minecraft:tall_seagrass".into(),
        properties: [("half".into(), "invalid".into())].into(),
    };
    assert_eq!(
        native_world::block_light::skips_light_check_for_edit(&water, &invalid),
        None
    );
    let invalid_kelp = BlockState {
        name: "minecraft:kelp".into(),
        properties: [("age".into(), "26".into())].into(),
    };
    assert_eq!(
        native_world::block_light::skips_light_check_for_edit(&water, &invalid_kelp),
        None
    );
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn aquatic_feature_light_and_fluid_states_match_java() {
    let java = super::tests::java_results(
        "ProtoAquaticFeatureOracle",
        include_str!("../../tests/java/ProtoAquaticFeatureOracle.java"),
    );
    assert_eq!(proto_aquatic_feature_trace(), java);
}

fn proto_spike_feature_trace() -> Vec<String> {
    use crate::worldgen::schedule::GenerationStage;
    use native_world::fluid::{FluidKind, FluidState};

    let mut trace = Vec::new();
    for (name, stage) in [
        ("terrain", GenerationStage::Terrain),
        ("features", GenerationStage::Features),
        ("initialize_light", GenerationStage::InitializeLight),
    ] {
        for level in 0..16 {
            let water = BlockState {
                name: "minecraft:water".into(),
                properties: [("level".into(), level.to_string())].into(),
            };
            for direction in ["up", "down"] {
                for thickness in ["tip_merge", "tip", "frustum", "middle", "base"] {
                    for wet in [false, true] {
                        let spike = BlockState {
                            name: "minecraft:sulfur_spike".into(),
                            properties: [
                                ("vertical_direction".into(), direction.into()),
                                ("thickness".into(), thickness.into()),
                                ("waterlogged".into(), wet.to_string()),
                            ]
                            .into(),
                        };
                        let skip =
                            native_world::block_light::skips_light_check_for_edit(&water, &spike)
                                .unwrap();
                        assert_eq!(skip, wet);
                        assert_eq!(
                            native_world::block_light::skips_light_check_for_edit(&spike, &water),
                            Some(wet)
                        );
                        assert_eq!(
                            native_world::block_light::same_light_behavior(&water, &spike),
                            Some(wet)
                        );
                        let (fluid, source, amount) = match FluidState::from_block(&spike).unwrap()
                        {
                            Some(fluid) => {
                                assert_eq!(fluid.kind, FluidKind::Water);
                                assert!(!fluid.falling);
                                ("minecraft:water", fluid.source, fluid.amount)
                            }
                            None => ("minecraft:empty", false, 0),
                        };
                        let checks = stage >= GenerationStage::InitializeLight && !skip;
                        trace.push(format!(
                            "{name} {level} {direction} {thickness} {wet} {} 0 false true false {fluid} {source} {amount}",
                            u8::from(checks),
                        ));
                    }
                }
            }
        }
    }
    trace
}

fn air_and_sulfur_spike_feature_trace() -> Vec<String> {
    use crate::worldgen::schedule::GenerationStage;

    let mut trace = Vec::new();
    for (name, stage) in [
        ("terrain", GenerationStage::Terrain),
        ("features", GenerationStage::Features),
        ("initialize_light", GenerationStage::InitializeLight),
    ] {
        for source in ["air", "cave_air"] {
            let before = BlockState {
                name: format!("minecraft:{source}"),
                properties: Default::default(),
            };
            for anchor in [false, true] {
                for direction in ["up", "down"] {
                    for thickness in ["tip_merge", "tip", "frustum", "middle", "base"] {
                        for wet in [false, true] {
                            let spike = BlockState {
                                name: "minecraft:sulfur_spike".into(),
                                properties: [
                                    ("vertical_direction".into(), direction.into()),
                                    ("thickness".into(), thickness.into()),
                                    ("waterlogged".into(), wet.to_string()),
                                ]
                                .into(),
                            };
                            let skip = native_world::block_light::skips_light_check_for_edit(
                                &before, &spike,
                            )
                            .unwrap();
                            assert_eq!(skip, !wet);
                            assert_eq!(
                                native_world::block_light::same_light_behavior(&before, &spike),
                                Some(!wet)
                            );
                            let initialized = stage >= GenerationStage::InitializeLight;
                            let visible = if anchor { source } else { "air" };
                            trace.push(format!(
                                "{name} minecraft:{source} {anchor} {direction} {thickness} {wet} minecraft:{visible} minecraft:{source} {} {}",
                                u8::from(initialized && !skip),
                                u8::from(initialized && !anchor),
                            ));
                        }
                    }
                }
            }
        }
    }
    trace
}

#[test]
fn air_and_sulfur_spike_light_states_are_consistent() {
    assert_eq!(air_and_sulfur_spike_feature_trace().len(), 240);
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn air_and_sulfur_spike_section_callbacks_match_java() {
    let java = super::tests::java_results(
        "ProtoAirSpikeFeatureOracle",
        include_str!("../../tests/java/ProtoAirSpikeFeatureOracle.java"),
    );
    assert_eq!(air_and_sulfur_spike_feature_trace(), java);
}

#[test]
fn water_and_sulfur_spike_light_and_fluid_states_are_consistent() {
    assert_eq!(proto_spike_feature_trace().len(), 960);
    let invalid_water = BlockState {
        name: "minecraft:water".into(),
        properties: [("level".into(), "16".into())].into(),
    };
    let spike = BlockState {
        name: "minecraft:sulfur_spike".into(),
        properties: [
            ("vertical_direction".into(), "up".into()),
            ("thickness".into(), "tip".into()),
            ("waterlogged".into(), "true".into()),
        ]
        .into(),
    };
    assert_eq!(
        native_world::block_light::skips_light_check_for_edit(&invalid_water, &spike),
        None
    );
    let mut invalid_spike = spike.clone();
    invalid_spike
        .properties
        .insert("thickness".into(), "invalid".into());
    let water = BlockState {
        name: "minecraft:water".into(),
        properties: [("level".into(), "0".into())].into(),
    };
    assert_eq!(
        native_world::block_light::skips_light_check_for_edit(&water, &invalid_spike),
        None
    );
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn water_and_sulfur_spike_light_and_fluid_states_match_java() {
    let java = super::tests::java_results(
        "ProtoSpikeFeatureOracle",
        include_str!("../../tests/java/ProtoSpikeFeatureOracle.java"),
    );
    assert_eq!(proto_spike_feature_trace(), java);
}

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn proto_feature_light_callbacks_match_java_chunk_status() {
    let java = super::tests::java_results(
        "ProtoFeatureLightOracle",
        include_str!("../../tests/java/ProtoFeatureLightOracle.java"),
    );
    assert_eq!(proto_feature_light_trace(), java);
}

#[test]
fn reconciled_features_rebind_light_and_unchanged_spawn_heightmaps() -> Result<()> {
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let next = ChunkPos { x: 2, z: 0 };
    let retained = ChunkPos { x: 5, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    for position in [neighbor, next, retained] {
        append.insert(&stone_feature_neighbor(position))?;
    }
    let (mut terrain, stage, _) = append.finish()?;
    terrain.completed_decoration.insert(next);
    let original_revision = terrain.mob_heightmap_revision(original)?;
    let changed_revision = terrain.mob_heightmap_revision(neighbor)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    for position in [[0, 7, 0], [16, 7, 0]] {
        region.set_section_block(
            position,
            &BlockState {
                name: "minecraft:diamond_ore".into(),
                properties: Default::default(),
            },
        )?;
    }
    region.finish()?;
    let (after, after_stage, proof) = input.reconcile_light_invariant_features_proved_with(
        &terrain,
        &stage,
        &BTreeSet::new(),
        &mut fixture_state,
    )?;
    assert_eq!(
        after_stage.world.block(0, 7, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(
        after.world.block(16, 7, 0).unwrap().name,
        "minecraft:diamond_ore"
    );
    assert_eq!(
        terrain.world.block(16, 7, 0).unwrap().name,
        "minecraft:stone"
    );
    let rebased_height =
        original_revision.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
    assert!(rebased_height.is_current(&after));
    assert!(original_revision.is_current(&terrain));
    assert!(
        changed_revision
            .rebase_after_light_invariant_features(&proof, &terrain, &after)
            .is_err()
    );
    let mut stale_maps = after.clone();
    Arc::make_mut(stale_maps.final_heightmaps.get_mut(&original).unwrap()).primed = 0;
    assert!(
        original_revision
            .rebase_after_light_invariant_features(&proof, &terrain, &stale_maps)
            .is_err()
    );

    let is_air = |state: &BlockState| fixture_state(state).map(|(air, _)| air);
    for has_sky in [false, true] {
        let engine = observed_feature_light(&terrain, &[original, neighbor], retained, has_sky)?;
        let before_light = engine.tracker().snapshot().clone();
        assert!(engine.tracker().has_pending_saved_data(retained));
        assert!(engine.verify_terrain(&after).is_err());
        let mut rebound = engine.rebase_after_light_invariant_features(&proof, &terrain, &after)?;
        assert!(engine.verify_terrain(&terrain).is_ok());
        assert!(engine.verify_terrain(&after).is_err());
        assert!(rebound.verify_terrain(&after).is_ok());
        assert!(
            rebound
                .rebase_after_light_invariant_features(&proof, &terrain, &after)
                .is_err()
        );
        assert_eq!(
            rebound.tracker().data_sections(),
            engine.tracker().data_sections()
        );
        assert_eq!(
            rebound.tracker().active_chunks(),
            engine.tracker().active_chunks()
        );
        assert_eq!(rebound.sky_sources(), engine.sky_sources());
        assert!(rebound.tracker().has_pending_saved_data(retained));
        for position in [original, neighbor, next, retained] {
            assert_eq!(
                before_light.same_complete_column(rebound.tracker().snapshot(), position),
                Some(true)
            );
        }

        let mut expected = engine.clone();
        expected.initialize_chunk(&terrain, next, is_air)?;
        rebound.initialize_chunk(&after, next, is_air)?;
        assert!(rebound.is_registered(next));
        assert_eq!(
            rebound.tracker().data_sections(),
            expected.tracker().data_sections()
        );
        assert_eq!(
            rebound.tracker().active_chunks(),
            expected.tracker().active_chunks()
        );
        assert_eq!(rebound.sky_sources(), expected.sky_sources());
        assert!(rebound.tracker().has_pending_saved_data(retained));
        for position in [original, neighbor, next, retained] {
            assert_eq!(
                expected
                    .tracker()
                    .snapshot()
                    .same_complete_column(rebound.tracker().snapshot(), position),
                Some(true)
            );
        }
        let mut stale = after.clone();
        Arc::make_mut(&mut stale.world).missing_chunks.insert(next);
        assert!(
            engine
                .rebase_after_light_invariant_features(&proof, &terrain, &stale)
                .is_err()
        );
        assert!(engine.verify_terrain(&terrain).is_ok());
    }
    Ok(())
}

#[test]
fn feature_light_rebind_rejects_unobserved_retained_chunk_changes() -> Result<()> {
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let retained = ChunkPos { x: 5, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    for position in [neighbor, retained] {
        append.insert(&stone_feature_neighbor(position))?;
    }
    let (terrain, stage, _) = append.finish()?;
    let engine = observed_feature_light(&terrain, &[original, neighbor], retained, true)?;
    let mut stale = terrain.clone();
    let world = Arc::make_mut(&mut stale.world);
    let ore = world.intern_state(BlockState {
        name: "minecraft:diamond_ore".into(),
        properties: Default::default(),
    });
    assert!(world.set_block_id(80, 7, 0, ore)?);
    assert!(engine.verify_terrain(&stale).is_ok());
    let mut stale_stage = stage.clone();
    stale_stage.source = stale.snapshot();
    stale_stage.world = stale.snapshot();
    let tags = ore_tags();
    let motion = height_tags();
    let mut input = stale.captured_postprocessing_feature_input(&stale_stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    region.set_section_block(
        [16, 7, 0],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    let (after, _, proof) = input.reconcile_light_invariant_features_proved_with(
        &stale,
        &stale_stage,
        &BTreeSet::new(),
        &mut fixture_state,
    )?;
    assert!(
        engine
            .rebase_after_light_invariant_features(&proof, &stale, &after)
            .is_err()
    );
    assert!(engine.tracker().has_pending_saved_data(retained));
    assert!(engine.verify_terrain(&terrain).is_ok());
    Ok(())
}

#[test]
fn postprocessing_resume_preserves_light_read_outside_registered_chunks() -> Result<()> {
    use native_world::generation_light::{VisibleLightColumn, VisibleLightSnapshot};

    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let unused = ChunkPos { x: 2, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&stone_feature_neighbor(neighbor))?;
    append.insert(&stone_feature_neighbor(unused))?;
    let (_, mut stage, _) = append.finish()?;
    let column = |value| {
        VisibleLightColumn::new(
            std::collections::BTreeMap::from([(
                0,
                Arc::new([value; native_world::loaded::LIGHT_BYTES]),
            )]),
            Default::default(),
        )
    };
    let mut visible = VisibleLightSnapshot::new(true, false);
    visible.insert_complete_column(original, column(0));
    visible.insert_complete_column(neighbor, column(0x55));
    visible.insert_complete_column(unused, column(0x77));
    stage.light = Some(visible.clone());
    stage.light_reads.borrow_mut().insert(neighbor);
    assert_eq!(
        stage.light_input_positions(),
        BTreeSet::from([original, neighbor])
    );

    let mut retained = VisibleLightSnapshot::new(true, false);
    retained.insert_complete_column(original, column(0));
    retained.insert_complete_column(neighbor, column(0x55));
    stage.validate_light_input(&retained)?;
    let mut missing = VisibleLightSnapshot::new(true, false);
    missing.insert_complete_column(original, column(0));
    assert!(stage.validate_light_input(&missing).is_err());
    let mut changed = retained.clone();
    changed.insert_complete_column(neighbor, column(0x66));
    assert!(stage.validate_light_input(&changed).is_err());
    assert!(stage.light.as_ref() == Some(&visible));

    while !stage.poll(original, 32)? {}
    let completed = stage.finish()?;
    let recorded = completed.observed_light.as_ref().unwrap();
    assert!(recorded.complete_column(original).is_none());
    assert!(recorded.complete_column(neighbor).is_some());
    assert!(recorded.complete_column(unused).is_none());
    let tags = Arc::new(height_tags());
    assert!(
        GeneratedPostprocessing::from_completed(&completed, Some(missing), None, Arc::clone(&tags))
            .is_err()
    );
    assert!(
        GeneratedPostprocessing::from_completed(&completed, Some(changed), None, Arc::clone(&tags))
            .is_err()
    );
    let resumed = GeneratedPostprocessing::from_completed(&completed, Some(retained), None, tags)?;
    assert_eq!(*resumed.light_reads.borrow(), BTreeSet::from([neighbor]));
    assert_eq!(
        resumed.light_input_positions(),
        BTreeSet::from([original, neighbor])
    );
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3"]
fn captured_resume_checks_light_read_outside_registered_chunks() -> Result<()> {
    use native_world::generation_light::{
        LightChannel, QueuedLightEvent, QueuedSectionLightTracker,
    };

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&stone_feature_neighbor(neighbor))?;
    let (terrain, mut stage, _) = append.finish()?;
    let engine = observed_feature_light(&terrain, &[original], original, false)?;
    stage.light = Some(engine.snapshot(&terrain, [original, neighbor])?);
    stage.light_reads.borrow_mut().insert(neighbor);
    stage.heightmap_tags = Some(Arc::new(height_tags()));
    while !stage.poll(original, 32)? {}
    let completed = stage.finish()?;

    let resumed = terrain.resume_captured_postprocessing(&registry, &engine, &completed)?;
    assert_eq!(*resumed.light_reads.borrow(), BTreeSet::from([neighbor]));
    assert_eq!(
        completed
            .observed_light
            .as_ref()
            .unwrap()
            .same_complete_column(resumed.light.as_ref().unwrap(), neighbor),
        Some(true)
    );

    let mut tracker = QueuedSectionLightTracker::fresh(true, false, []).unwrap();
    tracker.cover_chunk_halo(original).unwrap();
    tracker
        .apply_events(&[
            QueuedLightEvent::Queue {
                channel: LightChannel::Block,
                position: neighbor,
                section_y: 0,
                bytes: Some(Arc::new([0x11; native_world::loaded::LIGHT_BYTES])),
            },
            QueuedLightEvent::SectionStatus {
                position: original,
                section_y: 0,
                nonempty: true,
            },
            QueuedLightEvent::Enable {
                position: original,
                enabled: true,
                highest_source_y: None,
            },
        ])
        .unwrap();
    let changed = crate::worldgen::QueuedGenerationLightEngine::new(
        &terrain,
        tracker,
        [original],
        Default::default(),
        false,
        |state| fixture_state(state).map(|(air, _)| air),
    )?;
    assert!(
        terrain
            .resume_captured_postprocessing(&registry, &changed, &completed)
            .is_err()
    );
    assert!(terrain.validate_captured_postprocessing(&completed).is_ok());
    Ok(())
}

#[test]
fn prepared_postprocessing_features_use_observed_brightness_atomically() -> Result<()> {
    use native_core::beardifier::{BoundingBox, TerrainAdjustment};
    use native_core::random::DecorationRandom;
    use native_resources::{
        feature_order::FeatureSchedule,
        mineshaft::{MineshaftGraphPiece, MineshaftGraphPieceKind, MineshaftVariant},
        packs::ResourceId,
        structure_decoration::StructureDecorationEntry,
    };
    use native_world::generation_light::{
        LightChannel, QueuedLightEvent, QueuedSectionLightTracker,
    };

    struct MushroomData {
        read_auxiliary: bool,
    }
    impl ResourceProvider for MushroomData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path == "data/minecraft/worldgen/biome/plains.json" {
                let placement = if self.read_auxiliary {
                    serde_json::json!([
                        {"type": "minecraft:offset", "x": 16, "y": 8, "z": 8},
                        {"type": "minecraft:offset", "x": 16, "y": 0, "z": 0}
                    ])
                } else {
                    serde_json::json!([{"type": "minecraft:offset", "x": 16, "y": 8, "z": 8}])
                };
                return Ok(Some(serde_json::to_vec(&serde_json::json!({
                    "features": [[{
                        "feature": {
                            "type": "minecraft:simple_block",
                            "to_place": {"id": "minecraft:brown_mushroom"}
                        },
                        "placement": placement
                    }]]
                }))?));
            }
            if matches!(
                path,
                "data/minecraft/tags/block/overrides_mushroom_light_requirement.json"
                    | "data/minecraft/tags/block/unstable_bottom_center.json"
                    | "data/minecraft/tags/worldgen/biome/mineshaft_blocking.json"
            ) {
                return Ok(Some(br#"{"values":[]}"#.to_vec()));
            }
            Tags.read_data(path)
        }

        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            anyhow::ensure!(folder == "worldgen/biome", "unexpected registry");
            Ok(vec![ResourceId::parse("minecraft:plains")?])
        }
    }

    let plains = ResourceId::parse("minecraft:plains")?;
    let schedule = FeatureSchedule::load(
        &mut MushroomData {
            read_auxiliary: false,
        },
        &[plains.clone()],
        &BTreeSet::new(),
    )?;
    let mut biomes = crate::worldgen::BiomeNeighborhood::new(42, 0, 16)?;
    for z in -1..=1 {
        for x in -1..=1 {
            biomes.insert(Arc::new(crate::worldgen::QuartBiomeChunk::from_values(
                [x, z],
                42,
                0,
                16,
                vec![plains.clone(); 64],
            )?))?;
        }
    }
    let mut random = DecorationRandom::new(0);
    let plan = crate::worldgen::DecorationPlan {
        origin: [0, 0, 0],
        decoration_seed: random.set_decoration_seed(42, 0, 0),
        features: schedule.select([&plains]),
        schedule: &schedule,
        biomes: &biomes,
        generator_min_y: 0,
        generator_height: 16,
        sea_level: 8,
    };
    let registry = [
        "minecraft:air",
        "minecraft:cave_air",
        "minecraft:void_air",
        "minecraft:stone",
        "minecraft:diamond_ore",
        "minecraft:bee_nest",
        "minecraft:beehive",
        "minecraft:brown_mushroom",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let prepared = crate::worldgen::PreparedDecoration::load(
        &mut MushroomData {
            read_auxiliary: false,
        },
        &plan,
        &registry,
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .unwrap()
                    .to_owned(),
                properties: Default::default(),
            })
        },
    )?;

    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    for z in -1..=1 {
        for x in -1..=1 {
            let position = ChunkPos { x, z };
            if position != original {
                let mut added = stone_feature_neighbor(position);
                if position == neighbor {
                    let air = added.world.intern_state(BlockState {
                        name: "minecraft:air".into(),
                        properties: Default::default(),
                    });
                    Arc::make_mut(
                        Arc::make_mut(added.world.chunks.get_mut(&position).unwrap())
                            .sections
                            .get_mut(&0)
                            .unwrap(),
                    )
                    .blocks
                    .as_mut()
                    .unwrap()[8 * 256..]
                        .fill(air);
                }
                append.insert(&added)?;
            }
        }
    }
    let (terrain, stage, _) = append.finish()?;
    // A deliberately bright saved block-light layer makes the mushroom fail
    // its light check without performing a block update.
    let mut tracker = QueuedSectionLightTracker::fresh(true, false, []).unwrap();
    tracker.cover_chunk_halo(original).unwrap();
    tracker
        .apply_events(&[
            QueuedLightEvent::Queue {
                channel: LightChannel::Block,
                position: neighbor,
                section_y: 0,
                bytes: Some(Arc::new([0xff; native_world::loaded::LIGHT_BYTES])),
            },
            QueuedLightEvent::SectionStatus {
                position: original,
                section_y: 0,
                nonempty: true,
            },
            QueuedLightEvent::Enable {
                position: original,
                enabled: true,
                highest_source_y: None,
            },
        ])
        .unwrap();
    let bright = crate::worldgen::QueuedGenerationLightEngine::new(
        &terrain,
        tracker,
        [original],
        Default::default(),
        false,
        |state| fixture_state(state).map(|(air, _)| air),
    )?;
    let dark = observed_feature_light(&terrain, &[original], original, false)?;
    assert_eq!(
        bright.tracker().snapshot().raw_brightness([16, 8, 8], 0),
        Some(15)
    );
    assert_eq!(
        dark.tracker().snapshot().raw_brightness([16, 8, 8], 0),
        Some(0)
    );

    let mut without_light = terrain.captured_postprocessing_feature_input(&stage)?;
    assert!(without_light.execute_prepared(&prepared, false).is_err());
    assert!(Arc::ptr_eq(&without_light.terrain.world, &stage.world));
    assert!(
        without_light
            .execute_prepared_with_visible_light(
                &prepared,
                false,
                &native_world::generation_light::VisibleLightSnapshot::new(true, false),
            )
            .is_err()
    );
    assert!(Arc::ptr_eq(&without_light.terrain.world, &stage.world));

    let mut drained_stage = stage.clone();
    drained_stage.light_checkpoint = Some(super::PostprocessingLightCheckpoint {
        world: Arc::clone(&stage.world),
        visible: bright.tracker().snapshot().clone(),
        sky_sources: Default::default(),
        drained_checks: 0,
        drained_statuses: 0,
        origin: None,
        queued: None,
    });
    let mut drained_input = terrain.captured_postprocessing_feature_input(&drained_stage)?;
    assert!(
        drained_input
            .execute_prepared_with_visible_light(&prepared, false, bright.tracker().snapshot())
            .is_err()
    );
    assert!(Arc::ptr_eq(&drained_input.terrain.world, &stage.world));

    let mut subset_stage = stage.clone();
    subset_stage.light = Some(bright.snapshot(&terrain, [original])?);
    let (after, mut next, rebound, placements) = terrain
        .execute_postprocessing_features_with_observed_light_using(
            &subset_stage,
            &prepared,
            false,
            &bright,
            &mut fixture_state,
        )?;
    assert_eq!(placements, [false]);
    assert!(after.completed_decoration.contains(&original));
    assert!(!terrain.completed_decoration.contains(&original));
    assert_eq!(next.world.block(16, 8, 8).unwrap().name, "minecraft:air");
    assert!(rebound.verify_terrain(&after).is_ok());
    assert!(bright.tracker().snapshot() == rebound.tracker().snapshot());
    assert_eq!(*next.light_reads.borrow(), BTreeSet::from([neighbor]));
    assert!(next.light.as_ref() == Some(bright.tracker().snapshot()));

    // A dark result would place a mushroom through a block update, which the
    // direct-write reconciliation cannot yet preserve. No input is changed.
    let mut dark_candidate = terrain.captured_postprocessing_feature_input(&stage)?;
    assert_eq!(
        dark_candidate.execute_prepared_with_visible_light(
            &prepared,
            false,
            dark.tracker().snapshot(),
        )?,
        [true]
    );
    assert_eq!(
        dark_candidate.terrain.world.block(16, 8, 8).unwrap().name,
        "minecraft:brown_mushroom"
    );
    assert!(
        terrain
            .execute_postprocessing_features_with_observed_light_using(
                &stage,
                &prepared,
                false,
                &dark,
                &mut fixture_state,
            )
            .is_err()
    );
    assert!(!terrain.completed_decoration.contains(&original));
    assert_eq!(stage.world.block(16, 8, 8).unwrap().name, "minecraft:air");
    assert!(dark.verify_terrain(&terrain).is_ok());

    // Run the light-sensitive feature before an intersecting mineshaft room.
    // A later structure failure must roll back both its writes and the light
    // reads already observed by the feature.
    #[derive(Clone)]
    struct MineshaftRunner<'a> {
        blocking: &'a native_resources::mineshaft::MineshaftBlockingBiomes,
        calls: usize,
        fail: bool,
    }
    impl crate::worldgen::MixedOceanRuinPlacement for MineshaftRunner<'_> {
        fn place(
            &mut self,
            _: &mut crate::worldgen::DecorationRegion<'_>,
            _: &mut crate::worldgen::ocean_ruin::PreparedStart,
            _: BoundingBox,
            _: &mut DecorationRandom,
        ) -> Result<()> {
            anyhow::bail!("unexpected ocean ruin")
        }

        fn place_mineshaft(
            &mut self,
            region: &mut crate::worldgen::DecorationRegion<'_>,
            start: &mut crate::worldgen::mineshaft::PreparedStart,
            clip: BoundingBox,
            random: &mut DecorationRandom,
            biomes: &crate::worldgen::BiomeNeighborhood,
        ) -> Result<()> {
            self.calls += 1;
            region.place_mineshaft_start(
                start,
                clip,
                biomes,
                self.blocking,
                random,
                &mut |_: [f64; 3]| Ok(Some([1, 2, 3, 4])),
            )?;
            anyhow::ensure!(!self.fail, "injected mineshaft failure");
            Ok(())
        }
    }

    let prepared_mineshaft = crate::worldgen::PreparedDecoration::load_with_mineshaft(
        &mut MushroomData {
            read_auxiliary: false,
        },
        &plan,
        &registry,
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .unwrap()
                    .to_owned(),
                properties: Default::default(),
            })
        },
        true,
    )?;
    let entry = StructureDecorationEntry {
        id: ResourceId::parse("minecraft:mineshaft")?,
        step: 1,
        index: 0,
    };
    let room = MineshaftGraphPiece {
        bounds: BoundingBox::new([2, 1, 2], [10, 6, 10]).unwrap(),
        direction: None,
        depth: 0,
        kind: MineshaftGraphPieceKind::Room { entrances: vec![] },
    };
    let start = crate::worldgen::mineshaft::PreparedStart {
        chunk: [0, 0],
        generation_point: [8, 1, 0],
        terrain_adjustment: TerrainAdjustment::None,
        variant: MineshaftVariant::Normal,
        pieces: vec![crate::worldgen::SavedMineshaftPiece::capture(
            &room,
            MineshaftVariant::Normal,
            false,
        )?],
    };
    let structures = [
        crate::worldgen::structure_batch::PlannedMixedStructureDecoration {
            entry: &entry,
            starts: vec![
                crate::worldgen::structure_batch::PlannedStructureStart::Mineshaft(&start),
            ],
        },
    ];
    let mut runner = MineshaftRunner {
        blocking: prepared_mineshaft.mineshaft_blocking_biomes().unwrap(),
        calls: 0,
        fail: true,
    };
    let mut failed = terrain.captured_postprocessing_feature_input(&stage)?;
    let error = failed
        .execute_mixed_with_visible_light(
            &prepared_mineshaft,
            &structures,
            &runner,
            bright.tracker().snapshot(),
        )
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("injected mineshaft failure"));
    assert_eq!(runner.calls, 0);
    assert!(Arc::ptr_eq(&failed.terrain.world, &stage.world));
    assert!(failed.feature_light.is_none());
    assert!(failed.feature_light_reads.is_empty());

    runner.fail = false;
    let mut missing_light = terrain.captured_postprocessing_feature_input(&stage)?;
    assert!(
        missing_light
            .execute_mixed_with_visible_light(
                &prepared_mineshaft,
                &structures,
                &runner,
                &native_world::generation_light::VisibleLightSnapshot::new(true, false),
            )
            .is_err()
    );
    assert_eq!(runner.calls, 0);
    assert!(Arc::ptr_eq(&missing_light.terrain.world, &stage.world));
    assert!(missing_light.feature_light_reads.is_empty());

    let mut mixed = terrain.captured_postprocessing_feature_input(&stage)?;
    let (results, starts, candidate_runner) = mixed.execute_mixed_with_visible_light(
        &prepared_mineshaft,
        &structures,
        &runner,
        bright.tracker().snapshot(),
    )?;
    assert_eq!(results, [false]);
    assert_eq!(runner.calls, 0);
    assert_eq!(candidate_runner.calls, 1);
    assert!(matches!(
        &starts[0][0],
        crate::worldgen::PreparedStructureStart::Mineshaft(_)
    ));
    assert_eq!(mixed.feature_light_reads, BTreeSet::from([neighbor]));
    assert!(mixed.feature_light.as_ref() == Some(bright.tracker().snapshot()));
    assert_eq!(
        mixed.terrain.world.block(3, 2, 3).unwrap().name,
        "minecraft:cave_air"
    );
    assert_eq!(stage.world.block(3, 2, 3).unwrap().name, "minecraft:stone");
    let mut direct = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut direct_runner = runner.clone();
    let (direct_results, direct_starts) = prepared_mineshaft.execute_mixed_with_visible_light(
        &mut direct.terrain,
        &structures,
        &mut direct_runner,
        bright.tracker().snapshot(),
    )?;
    assert_eq!(direct_results, results);
    assert_eq!(direct_runner.calls, candidate_runner.calls);
    assert!(matches!(
        &direct_starts[0][0],
        crate::worldgen::PreparedStructureStart::Mineshaft(_)
    ));
    for z in 0..16 {
        for y in 0..16 {
            for x in 0..16 {
                assert_eq!(
                    mixed.terrain.world.block(x, y, z),
                    direct.terrain.world.block(x, y, z)
                );
            }
        }
    }
    let error = mixed
        .reconcile_light_invariant_features_with(&terrain, &stage, &mut |state| {
            if state.name == "minecraft:cave_air" {
                Some((true, false))
            } else {
                fixture_state(state)
            }
        })
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("feature block updates need callback reconciliation"));
    assert!(!terrain.completed_decoration.contains(&original));

    let mut classify = |state: &BlockState| {
        if state.name == "minecraft:cave_air" {
            Some((true, false))
        } else {
            fixture_state(state)
        }
    };
    let rejected = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_light_using(
            &terrain,
            &stage,
            &prepared_mineshaft,
            &structures,
            &runner,
            &bright,
            &mut classify,
        )
        .err()
        .unwrap();
    assert!(format!("{rejected:#}").contains("feature block updates need callback reconciliation"));
    assert_eq!(runner.calls, 0);
    assert_eq!(stage.world.block(3, 2, 3).unwrap().name, "minecraft:stone");
    assert!(bright.verify_terrain(&terrain).is_ok());

    let mut distant = start.clone();
    distant.pieces[0].piece.bounds = BoundingBox::new([34, 1, 2], [42, 6, 10]).unwrap();
    let distant_structures = [
        crate::worldgen::structure_batch::PlannedMixedStructureDecoration {
            entry: &entry,
            starts: vec![
                crate::worldgen::structure_batch::PlannedStructureStart::Mineshaft(&distant),
            ],
        },
    ];
    let (observed, observed_stage, rebound, effects, _) = terrain
        .captured_postprocessing_feature_input(&stage)?
        .execute_mixed_with_observed_light_using(
            &terrain,
            &stage,
            &prepared_mineshaft,
            &distant_structures,
            &runner,
            &bright,
            &mut classify,
        )?;
    assert_eq!(effects.placements, [false]);
    assert_eq!(effects.placement.calls, 1);
    assert_eq!(runner.calls, 0);
    assert!(matches!(
        &effects.starts[0][0],
        crate::worldgen::PreparedStructureStart::Mineshaft(updated)
            if updated.pieces == distant.pieces
    ));
    assert_eq!(
        *observed_stage.light_reads.borrow(),
        BTreeSet::from([neighbor])
    );
    assert!(rebound.tracker().snapshot() == bright.tracker().snapshot());
    assert!(rebound.verify_terrain(&observed).is_ok());
    assert!(observed.completed_decoration.contains(&original));
    assert!(!terrain.completed_decoration.contains(&original));

    let mut stale_light = stage.clone();
    stale_light.light = Some(dark.tracker().snapshot().clone());
    assert!(
        terrain
            .execute_postprocessing_features_with_observed_light_using(
                &stale_light,
                &prepared,
                false,
                &bright,
                &mut fixture_state,
            )
            .is_err()
    );
    assert!(bright.verify_terrain(&terrain).is_ok());
    while !next.poll(original, 32)? {}
    let completed = next.finish()?;
    let resumed = GeneratedPostprocessing::from_completed(
        &completed,
        Some(rebound.tracker().snapshot().clone()),
        None,
        Arc::new(height_tags()),
    )?;
    assert_eq!(*resumed.light_reads.borrow(), BTreeSet::from([neighbor]));
    assert!(
        GeneratedPostprocessing::from_completed(
            &completed,
            Some(dark.tracker().snapshot().clone()),
            None,
            Arc::new(height_tags()),
        )
        .is_err()
    );

    // The saved light engine also contains a FULL chunk beyond the feature
    // write radius. It is not a terrain dependency and must not be read as
    // generation terrain merely because lighting loaded it.
    let auxiliary = ChunkPos { x: 2, z: 0 };
    let mut generation = terrain.clone();
    let original_chunk = Arc::make_mut(
        Arc::make_mut(&mut generation.world)
            .chunks
            .get_mut(&original)
            .unwrap(),
    );
    original_chunk.status = Some("minecraft:full".into());
    original_chunk.block_light_correct = true;
    let mut saved = generation.clone();
    Arc::make_mut(&mut saved.world)
        .chunks
        .retain(|&position, _| position == original);
    let mut saved_auxiliary = stone_feature_neighbor(auxiliary);
    let air = saved_auxiliary.world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: Default::default(),
    });
    let chunk = Arc::make_mut(saved_auxiliary.world.chunks.get_mut(&auxiliary).unwrap());
    chunk.status = Some("minecraft:full".into());
    chunk.block_light_correct = true;
    Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
        .blocks
        .as_mut()
        .unwrap()[8 * 256..]
        .fill(air);
    assert!(Arc::make_mut(&mut saved.world).import_chunk(&saved_auxiliary.world, auxiliary)?);
    let mut tracker = QueuedSectionLightTracker::fresh(true, false, []).unwrap();
    for position in [original, auxiliary] {
        tracker.cover_chunk_halo(position).unwrap();
    }
    for position in [neighbor, auxiliary] {
        tracker
            .apply_events(&[QueuedLightEvent::Queue {
                channel: LightChannel::Block,
                position,
                section_y: 0,
                bytes: Some(Arc::new([0xff; native_world::loaded::LIGHT_BYTES])),
            }])
            .unwrap();
    }
    let bounds = native_world::block_light::LightBounds::new(0, 16).unwrap();
    for position in [original, auxiliary] {
        let events = QueuedSectionLightTracker::initialization_events(
            &saved.world,
            position,
            bounds,
            |state| fixture_state(state).map(|(air, _)| air),
        )
        .unwrap();
        tracker.apply_events(&events).unwrap();
        tracker
            .apply_events(&[QueuedLightEvent::Enable {
                position,
                enabled: true,
                highest_source_y: None,
            }])
            .unwrap();
    }
    let saved_engine = crate::worldgen::QueuedGenerationLightEngine::new(
        &saved,
        tracker,
        [original, auxiliary],
        Default::default(),
        false,
        |state| fixture_state(state).map(|(air, _)| air),
    )?;
    let arrivals: BTreeSet<_> = generation
        .world
        .chunks
        .keys()
        .copied()
        .filter(|&position| position != original)
        .collect();
    let (combined, engine, context) =
        saved_engine.rebase_with_saved_light_context(&generation, &arrivals, || Ok(()))?;
    assert_eq!(context, BTreeSet::from([auxiliary]));
    assert_eq!(
        engine.tracker().snapshot().raw_brightness([32, 8, 8], 0),
        Some(15)
    );
    let mut combined_stage = stage.clone();
    combined_stage.source = combined.snapshot();
    combined_stage.world = combined.snapshot();
    let before = combined.snapshot();
    let (after, resumed, rebound, placements) = combined
        .execute_postprocessing_features_with_observed_light_using(
            &combined_stage,
            &prepared,
            false,
            &engine,
            &mut fixture_state,
        )?;
    assert_eq!(placements, [false]);
    assert!(Arc::ptr_eq(
        &before.chunks[&auxiliary],
        &after.world.chunks[&auxiliary]
    ));
    assert!(Arc::ptr_eq(
        &before.chunks[&auxiliary],
        &resumed.world.chunks[&auxiliary]
    ));
    assert!(rebound.has_feature_light_context([auxiliary]));
    rebound.verify_terrain(&after)?;
    assert!(!resumed.read_chunks.borrow().contains(&auxiliary));

    let earlier_read = combined_stage.clone();
    earlier_read.read_chunks.borrow_mut().insert(auxiliary);
    let (_, with_earlier_read, _, _) = combined
        .execute_postprocessing_features_with_observed_light_using(
            &earlier_read,
            &prepared,
            false,
            &engine,
            &mut fixture_state,
        )?;
    assert!(with_earlier_read.read_chunks.borrow().contains(&auxiliary));

    let original_heightmaps = combined.mob_heightmap_revision(original)?;
    let mut primed = combined.captured_postprocessing_feature_input(&combined_stage)?;
    primed.prime_worldgen_heightmaps(original, &height_tags())?;
    let (primed_terrain, _, primed_light, primed_placements, proof) = primed
        .execute_prepared_with_observed_light_using(
            &combined,
            &combined_stage,
            &prepared,
            false,
            &engine,
            &mut fixture_state,
        )?;
    assert_eq!(primed_placements, placements);
    original_heightmaps.rebase_after_features_without_light_tasks(
        &proof,
        &combined,
        &primed_terrain,
    )?;
    primed_light.verify_terrain(&primed_terrain)?;

    let mut already_run = combined.captured_postprocessing_feature_input(&combined_stage)?;
    already_run.execute_prepared_with_visible_light(
        &prepared,
        false,
        engine.tracker().snapshot(),
    )?;
    let duplicate = already_run
        .execute_prepared_with_observed_light_using(
            &combined,
            &combined_stage,
            &prepared,
            false,
            &engine,
            &mut fixture_state,
        )
        .err()
        .unwrap();
    assert!(duplicate.to_string().contains("stale or already executed"));

    let near_plan = crate::worldgen::DecorationPlan {
        origin: [16, 0, 0],
        decoration_seed: plan.decoration_seed,
        features: schedule.select([&plains]),
        schedule: &schedule,
        biomes: &biomes,
        generator_min_y: 0,
        generator_height: 16,
        sea_level: 8,
    };
    let near_prepared = crate::worldgen::PreparedDecoration::load(
        &mut MushroomData {
            read_auxiliary: false,
        },
        &near_plan,
        &registry,
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .unwrap()
                    .to_owned(),
                properties: Default::default(),
            })
        },
    )?;
    let overlap = combined
        .execute_postprocessing_features_with_observed_light_using(
            &combined_stage,
            &near_prepared,
            false,
            &engine,
            &mut fixture_state,
        )
        .err()
        .unwrap();
    assert!(overlap.to_string().contains("auxiliary saved-light chunk"));

    let mut cached = combined.clone();
    cached.final_heightmaps.insert(
        auxiliary,
        Arc::new(FinalHeightmaps {
            values: Box::new([[8; 256]; 4]),
            primed: 0b1111,
        }),
    );
    let cached_error = cached
        .execute_postprocessing_features_with_observed_light_using(
            &combined_stage,
            &prepared,
            false,
            &engine,
            &mut fixture_state,
        )
        .err()
        .unwrap();
    assert!(
        cached_error
            .to_string()
            .contains("auxiliary saved-light chunk")
    );

    let far_schedule = FeatureSchedule::load(
        &mut MushroomData {
            read_auxiliary: true,
        },
        &[plains.clone()],
        &BTreeSet::new(),
    )?;
    let far_plan = crate::worldgen::DecorationPlan {
        features: far_schedule.select([&plains]),
        schedule: &far_schedule,
        ..plan
    };
    let far_prepared = crate::worldgen::PreparedDecoration::load(
        &mut MushroomData {
            read_auxiliary: true,
        },
        &far_plan,
        &registry,
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .unwrap()
                    .to_owned(),
                properties: Default::default(),
            })
        },
    )?;
    let mut unisolated = combined.captured_postprocessing_feature_input(&combined_stage)?;
    assert_eq!(
        unisolated.execute_prepared_with_visible_light(
            &far_prepared,
            false,
            engine.tracker().snapshot(),
        )?,
        [false]
    );
    assert_eq!(unisolated.feature_light_reads, BTreeSet::from([auxiliary]));
    assert!(
        combined
            .execute_postprocessing_features_with_observed_light_using(
                &combined_stage,
                &far_prepared,
                false,
                &engine,
                &mut fixture_state,
            )
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &combined.world));
    assert!(Arc::ptr_eq(&before, &combined_stage.world));
    engine.verify_terrain(&combined)?;
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn java_features_region_requires_a_captured_chunk_for_saved_terrain() {
    let result = tests::java_results(
        "AuxiliaryLightRegionOracle",
        include_str!("../../tests/java/AuxiliaryLightRegionOracle.java"),
    );
    assert_eq!(
        result,
        [
            "center=true",
            "neighbor=true",
            "uncaptured-unavailable=true",
            "captured-saved=true",
            "direct-radius=8",
            "write-radius=1",
            "distance-four=true",
            "distance-eight=true",
            "distance-nine-unavailable=true",
            "entity-full-proto-distance-four=true",
            "entity-distance-eight=true",
            "entity-distance-nine-unavailable=true",
            "uncaptured-entity-unavailable=true",
            "level-chunk-ignores-entity=true",
        ]
    );
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn java_generation_layer_visits_match_the_generation_plan() -> Result<()> {
    use crate::worldgen::schedule::GenerationStage;
    use std::fmt::Write as _;

    let output = tests::java_results(
        "ChunkGenerationLayerOracle",
        include_str!("../../tests/java/ChunkGenerationLayerOracle.java"),
    );
    let mut lines = output.into_iter();
    let center = ChunkPos { x: -3, z: 4 };
    for (target_index, target) in GenerationStage::ALL.into_iter().enumerate() {
        for (layer_index, layer) in GenerationStage::ALL
            .into_iter()
            .enumerate()
            .take(target_index + 1)
        {
            let positions: Vec<_> = target.generation_layer_positions(layer, center)?.collect();
            let mut expected = format!("L {target_index} {layer_index} {}", positions.len());
            for pos in positions {
                write!(&mut expected, " {},{}", pos.x, pos.z)?;
            }
            assert_eq!(
                lines.next().as_deref(),
                Some(expected.as_str()),
                "{target:?} {layer:?}"
            );
        }
    }
    for (target_index, target) in GenerationStage::ALL.into_iter().enumerate() {
        for (layer_index, layer) in GenerationStage::ALL
            .into_iter()
            .enumerate()
            .take(target_index + 1)
        {
            let positions: Vec<_> = target.loading_layer_positions(layer, center)?.collect();
            let mut expected = format!("R {target_index} {layer_index} {}", positions.len());
            for pos in positions {
                write!(&mut expected, " {},{}", pos.x, pos.z)?;
            }
            assert_eq!(
                lines.next().as_deref(),
                Some(expected.as_str()),
                "loading {target:?} {layer:?}"
            );
        }
    }
    assert_eq!(lines.next().as_deref(), Some("W true true true"));
    for (target_index, target) in GenerationStage::ALL.into_iter().enumerate() {
        for dx in -1..=1 {
            for dz in -1..=1 {
                let changed = ChunkPos {
                    x: center.x + dx,
                    z: center.z + dz,
                };
                for persisted_index in -1..GenerationStage::ALL.len() as i32 {
                    let status = usize::try_from(persisted_index)
                        .ok()
                        .and_then(|index| GenerationStage::ALL.get(index).copied());
                    let can_load = target.can_load_without_generation(center, |pos| {
                        Ok(if pos == changed {
                            status
                        } else {
                            Some(GenerationStage::Full)
                        })
                    })?;
                    let expected =
                        format!("D {target_index} {dx} {dz} {persisted_index} {can_load}");
                    assert_eq!(
                        lines.next().as_deref(),
                        Some(expected.as_str()),
                        "{expected}"
                    );
                }
            }
        }
    }
    assert_eq!(lines.next(), None);
    Ok(())
}

#[test]
fn structure_writable_clip_requires_a_complete_aligned_chunk() -> Result<()> {
    use crate::worldgen::ore::structure_writable_clip;
    let clip = structure_writable_clip([-32, 0, 48], -64, 384)?;
    assert_eq!(clip.min, [-32, -63, 48]);
    assert_eq!(clip.max, [-17, 319, 63]);
    assert!(structure_writable_clip([-31, 0, 48], -64, 384).is_err());
    assert!(structure_writable_clip([i32::MAX - 15, 0, 0], -64, 384).is_ok());
    assert!(structure_writable_clip([0, 0, 0], i32::MAX, 384).is_err());
    assert!(structure_writable_clip([0, 0, 0], 0, 1).is_err());
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn java_structure_writable_clip_matches_chunk_bounds() -> Result<()> {
    use crate::worldgen::ore::structure_writable_clip;
    let output = tests::java_results(
        "StructureWritableClipOracle",
        include_str!("../../tests/java/StructureWritableClipOracle.java"),
    );
    let mut lines = output.into_iter();
    for x in [-2048, -1, 0, 1, 2048] {
        for z in [-513, -1, 0, 1, 513] {
            for [min_y, height] in [[-64, 384], [0, 256], [-32, 64]] {
                let clip = structure_writable_clip([x * 16, 0, z * 16], min_y, height)?;
                let expected = format!(
                    "C {x} {z} {min_y} {height} {} {} {} {} {} {}",
                    clip.min[0], clip.min[1], clip.min[2], clip.max[0], clip.max[1], clip.max[2],
                );
                assert_eq!(lines.next().as_deref(), Some(expected.as_str()));
            }
        }
    }
    assert_eq!(lines.next().as_deref(), Some("W true"));
    assert_eq!(lines.next(), None);
    Ok(())
}

#[test]
fn distant_full_chunks_are_preserved_only_when_features_do_not_read_them() -> Result<()> {
    use native_core::random::DecorationRandom;
    use native_resources::{feature_order::FeatureSchedule, packs::ResourceId};
    use native_world::loaded::{
        SavedBlockEntities, SavedBlockTick, SavedChunkActivation, SavedFluidTick,
    };

    struct Data(&'static str);
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path == "data/minecraft/worldgen/biome/plains.json" {
                let x = if self.0 == "unread" { 8 } else { 16 };
                let mut placement = vec![serde_json::json!({
                    "type": "minecraft:offset", "x": x, "y": 8, "z": 8
                })];
                if self.0 != "unread" {
                    for _ in 0..3 {
                        placement.push(serde_json::json!({
                            "type": "minecraft:offset", "x": 16, "y": 0, "z": 0
                        }));
                    }
                }
                if self.0 == "height" {
                    placement.push(serde_json::json!({
                        "type": "minecraft:heightmap", "heightmap": "WORLD_SURFACE_WG"
                    }));
                } else {
                    placement.push(serde_json::json!({
                        "type": "minecraft:block_predicate_filter",
                        "predicate": {"type": "minecraft:matching_blocks", "blocks": "minecraft:diamond_ore"}
                    }));
                }
                return Ok(Some(serde_json::to_vec(&serde_json::json!({
                    "features": [[{
                        "feature": {"type": "minecraft:simple_block", "to_place": {"id": "minecraft:stone"}},
                        "placement": placement
                    }]]
                }))?));
            }
            Tags.read_data(path)
        }
    }

    let plains = ResourceId::parse("minecraft:plains")?;
    let mut biomes = crate::worldgen::BiomeNeighborhood::new(42, 0, 16)?;
    for z in -1..=1 {
        for x in -1..=1 {
            biomes.insert(Arc::new(crate::worldgen::QuartBiomeChunk::from_values(
                [x, z],
                42,
                0,
                16,
                vec![plains.clone(); 64],
            )?))?;
        }
    }
    let registry = [
        "minecraft:air",
        "minecraft:cave_air",
        "minecraft:void_air",
        "minecraft:stone",
        "minecraft:diamond_ore",
        "minecraft:bee_nest",
        "minecraft:beehive",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    for far_x in [2, 4] {
        let (terrain, stage, original) = fixture(true, "none");
        let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
        for z in -1..=1 {
            for x in -1..=1 {
                let position = ChunkPos { x, z };
                if position != original {
                    append.insert(&stone_feature_neighbor(position))?;
                }
            }
        }
        let (mut terrain, mut stage, _) = append.finish()?;
        let far = ChunkPos { x: far_x, z: 0 };
        let mut saved = stone_feature_neighbor(far);
        let chunk = Arc::make_mut(saved.world.chunks.get_mut(&far).unwrap());
        chunk.status = Some("minecraft:full".into());
        chunk.block_light_correct = true;
        let world = Arc::make_mut(&mut terrain.world);
        assert!(world.import_chunk(&saved.world, far)?);
        world.saved_block_ticks.insert(
            far,
            vec![SavedBlockTick {
                block: "minecraft:stone".into(),
                position: [far_x * 16, 1, 0],
                delay: 7,
                priority: 0,
            }],
        );
        world.saved_fluid_ticks.insert(
            far,
            vec![SavedFluidTick {
                fluid: "minecraft:water".into(),
                position: [far_x * 16, 2, 0],
                delay: 3,
                priority: 0,
            }],
        );
        world
            .saved_block_entities
            .insert(far, SavedBlockEntities::Empty);
        world
            .live_block_entities
            .insert(far, SavedBlockEntities::Unavailable);
        world.remember_saved_chunk_source_with_activation(
            far,
            [42; 32],
            SavedChunkActivation::Unavailable,
        );
        stage.source = terrain.snapshot();
        stage.world = terrain.snapshot();
        let engine = observed_feature_light(&terrain, &[original, far], far, false)?;
        let before = terrain.snapshot();
        let mut cached = terrain.clone();
        if far_x == 4 {
            cached.final_heightmaps.insert(
                far,
                Arc::new(FinalHeightmaps {
                    values: Box::new([[8; 256]; 4]),
                    primed: 0b1111,
                }),
            );
            cached
                .feature_world_surface_heights
                .insert(far, Arc::new([9; 256]));
            cached
                .ore_ocean_floor_heights
                .insert(far, Arc::new([7; 256]));
        }

        for mode in ["unread", "block", "height"] {
            if far_x == 2 && mode != "unread" {
                continue;
            }
            let schedule =
                FeatureSchedule::load(&mut Data(mode), &[plains.clone()], &BTreeSet::new())?;
            let mut random = DecorationRandom::new(0);
            let plan = crate::worldgen::DecorationPlan {
                origin: [0, 0, 0],
                decoration_seed: random.set_decoration_seed(42, 0, 0),
                features: schedule.select([&plains]),
                schedule: &schedule,
                biomes: &biomes,
                generator_min_y: 0,
                generator_height: 16,
                sea_level: 8,
            };
            let prepared = crate::worldgen::PreparedDecoration::load(
                &mut Data(mode),
                &plan,
                &registry,
                &mut |value| {
                    Ok(BlockState {
                        name: value
                            .as_str()
                            .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                            .unwrap()
                            .to_owned(),
                        properties: Default::default(),
                    })
                },
            )?;
            let feature_terrain = if far_x == 4 { &cached } else { &terrain };
            let result = feature_terrain.execute_postprocessing_features_with_observed_light_using(
                &stage,
                &prepared,
                false,
                &engine,
                &mut fixture_state,
            );
            if far_x == 4 && mode == "unread" {
                let (after, resumed, rebound, placements) = result?;
                assert_eq!(placements, [false]);
                assert!(after.completed_decoration.contains(&original));
                assert!(Arc::ptr_eq(&before.chunks[&far], &after.world.chunks[&far]));
                assert!(Arc::ptr_eq(
                    &before.chunks[&far],
                    &resumed.world.chunks[&far]
                ));
                assert_eq!(
                    before.saved_block_ticks.get(&far),
                    after.world.saved_block_ticks.get(&far)
                );
                assert_eq!(
                    before.saved_fluid_ticks.get(&far),
                    after.world.saved_fluid_ticks.get(&far)
                );
                assert_eq!(
                    before.saved_block_entities.get(&far),
                    after.world.saved_block_entities.get(&far)
                );
                assert_eq!(
                    before.saved_chunk_source(far),
                    after.world.saved_chunk_source(far)
                );
                assert_eq!(
                    before.saved_chunk_activation(far),
                    after.world.saved_chunk_activation(far)
                );
                assert_eq!(
                    before.live_block_entities.get(&far),
                    after.world.live_block_entities.get(&far)
                );
                assert!(resumed.read_chunks.borrow().contains(&far));
                assert!(engine.tracker().snapshot() == rebound.tracker().snapshot());
                rebound.verify_terrain(&after)?;
                assert!(Arc::ptr_eq(
                    &cached.final_heightmaps[&far],
                    &after.final_heightmaps[&far]
                ));
                assert!(Arc::ptr_eq(
                    &cached.feature_world_surface_heights[&far],
                    &after.feature_world_surface_heights[&far]
                ));
                assert!(Arc::ptr_eq(
                    &cached.ore_ocean_floor_heights[&far],
                    &after.ore_ocean_floor_heights[&far]
                ));

                let mut equivalent_stage = stage.clone();
                equivalent_stage.world = Arc::new((*stage.world).clone());
                let (equivalent, _, _, _) = cached
                    .execute_postprocessing_features_with_observed_light_using(
                        &equivalent_stage,
                        &prepared,
                        false,
                        &engine,
                        &mut fixture_state,
                    )?;
                assert!(Arc::ptr_eq(
                    &cached.final_heightmaps[&far],
                    &equivalent.final_heightmaps[&far]
                ));

                let mut changed_chunk = stage.clone();
                let staged_world = Arc::make_mut(&mut changed_chunk.world);
                Arc::make_mut(staged_world.chunks.get_mut(&far).unwrap()).block_light_correct =
                    false;
                let error = terrain
                    .execute_postprocessing_features_with_observed_light_using(
                        &changed_chunk,
                        &prepared,
                        false,
                        &engine,
                        &mut fixture_state,
                    )
                    .err()
                    .expect("changed FULL chunk must fail");
                assert!(format!("{error:#}").contains("not a known terrain-stage protochunk"));

                let mut changed_ticks = stage.clone();
                Arc::make_mut(&mut changed_ticks.world)
                    .saved_block_ticks
                    .get_mut(&far)
                    .unwrap()
                    .clear();
                let error = terrain
                    .execute_postprocessing_features_with_observed_light_using(
                        &changed_ticks,
                        &prepared,
                        false,
                        &engine,
                        &mut fixture_state,
                    )
                    .err()
                    .expect("changed FULL chunk ticks must fail");
                assert!(format!("{error:#}").contains("not a known terrain-stage protochunk"));
            } else {
                let error = format!("{:#}", result.err().expect("unsafe FULL chunk must fail"));
                let expected = if far_x == 2 {
                    "not a known terrain-stage protochunk"
                } else if mode == "block" {
                    "generation block or section is missing"
                } else {
                    "generation heightmap chunk is missing"
                };
                assert!(
                    error.contains(expected),
                    "far_x={far_x} mode={mode}: {error}"
                );
            }
            assert!(Arc::ptr_eq(&before, &terrain.world));
            assert!(Arc::ptr_eq(&before, &stage.world));
            engine.verify_terrain(&terrain)?;
        }
    }
    Ok(())
}

#[test]
fn mixed_direct_features_reject_unsafe_proto_writes_without_mutation() -> Result<()> {
    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    let stone = added.world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    });
    Arc::make_mut(
        Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap())
            .sections
            .get_mut(&0)
            .unwrap(),
    )
    .blocks
    .as_mut()
    .unwrap()
    .fill(stone);
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    append.insert(&added)?;
    let (terrain, stage, _) = append.finish()?;
    let before_terrain = terrain.snapshot();
    let before_stage = Arc::clone(&stage.world);
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    region.set_section_block(
        [0, 7, 0],
        &BlockState {
            name: "minecraft:diamond_ore".into(),
            properties: Default::default(),
        },
    )?;
    region.set_section_block(
        [16, 7, 0],
        &BlockState {
            name: "minecraft:air".into(),
            properties: Default::default(),
        },
    )?;
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&before_terrain, &terrain.world));
    assert!(Arc::ptr_eq(&before_stage, &stage.world));
    assert_eq!(
        terrain.world.block(16, 7, 0).unwrap().name,
        "minecraft:stone"
    );
    assert_eq!(stage.world.block(0, 7, 0).unwrap().name, "minecraft:stone");

    for sidecar in ["ticks", "light"] {
        let mut stale = stage.clone();
        let world = Arc::make_mut(&mut stale.world);
        if sidecar == "ticks" {
            world.saved_block_ticks.insert(neighbor, Vec::new());
        } else {
            let chunk = Arc::make_mut(world.chunks.get_mut(&neighbor).unwrap());
            Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
                Some(Box::new([1; native_world::loaded::LIGHT_BYTES]));
        }
        let mut input = terrain.captured_postprocessing_feature_input(&stale)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
        region.set_section_block(
            [16, 7, 0],
            &BlockState {
                name: "minecraft:diamond_ore".into(),
                properties: Default::default(),
            },
        )?;
        region.finish()?;
        let error = input
            .reconcile_light_invariant_features_with(&terrain, &stale, &mut fixture_state)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("sidecars differ"),
            "{sidecar}: {error:#}"
        );
        assert!(Arc::ptr_eq(&before_terrain, &terrain.world));
        assert!(Arc::ptr_eq(&before_stage, &stage.world));
    }
    for status in [Some("minecraft:full"), Some("minecraft:carvers"), None] {
        let mut other_terrain = terrain.clone();
        let world = Arc::make_mut(&mut other_terrain.world);
        Arc::make_mut(world.chunks.get_mut(&neighbor).unwrap()).status = status.map(str::to_owned);
        let mut other_stage = stage.clone();
        other_stage.source = other_terrain.snapshot();
        other_stage.world = other_terrain.snapshot();
        let source_snapshot = other_terrain.snapshot();
        for write_neighbor in [true, false] {
            let mut input = other_terrain.captured_postprocessing_feature_input(&other_stage)?;
            let (write_chunk, position) = if write_neighbor {
                (neighbor, [16, 7, 0])
            } else {
                (original, [0, 7, 0])
            };
            let mut region =
                input.decoration_region(&tags, &motion, BTreeSet::from([write_chunk]))?;
            region.set_section_block(
                position,
                &BlockState {
                    name: "minecraft:diamond_ore".into(),
                    properties: Default::default(),
                },
            )?;
            region.finish()?;
            let error = input
                .reconcile_light_invariant_features_with(
                    &other_terrain,
                    &other_stage,
                    &mut fixture_state,
                )
                .err()
                .unwrap();
            assert!(
                error
                    .to_string()
                    .contains("not a known terrain-stage protochunk"),
                "{status:?}, {write_neighbor}: {error:#}"
            );
            assert!(Arc::ptr_eq(&source_snapshot, &other_terrain.world));
        }
    }
    Ok(())
}

#[test]
fn captured_generation_history_rejects_stale_or_incomplete_postprocessing() -> Result<()> {
    let (terrain, stage, pos) = fixture(true, "stone");
    let input = terrain.captured_postprocessing_feature_input(&stage)?;
    assert_eq!(input.ordered_block_writes(&terrain, &stage)?.len(), 1);

    let mut missing = stage.clone();
    missing.edits.clear();
    missing.edit_states.clear();
    assert!(input.ordered_block_writes(&terrain, &missing).is_err());

    let mut incomplete = stage.clone();
    incomplete.edit_states.clear();
    assert!(input.ordered_block_writes(&terrain, &incomplete).is_err());

    let mut discontinuous = stage.clone();
    discontinuous.edit_states[0].0 = discontinuous.edit_states[0].1;
    assert!(
        input
            .ordered_block_writes(&terrain, &discontinuous)
            .is_err()
    );

    let mut out_of_order = stage.clone();
    out_of_order.edits.push(BlockPosition { x: 0, y: 10, z: 0 });
    out_of_order.edit_states.push(stage.edit_states[0]);
    assert!(input.ordered_block_writes(&terrain, &out_of_order).is_err());

    let mut stale = stage.clone();
    let world = Arc::make_mut(&mut stale.world);
    let air = world.block_id(0, 11, 0).unwrap();
    world.set_block_id(0, 10, 0, air).unwrap();
    assert!(input.ordered_block_writes(&terrain, &stale).is_err());
    assert_eq!(stage.world.block(0, 10, 0).unwrap().name, "minecraft:stone");
    assert!(stage.region.tasks.contains_key(&pos));
    Ok(())
}

fn converted_feature_tick_trace() -> Result<Vec<String>> {
    use crate::worldgen::chunk_ticks::{IndexedRegionQueue, RegionTicks, TickRegistry};
    use native_resources::packs::ResourceId;
    use native_resources::{
        lake_feature::LakeWorld, simple_block_feature::SimpleBlockWorld,
        spring_feature::SpringWorld, tree_leaf_update::ShapeEdgeWorld,
    };

    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    append.insert(&added)?;
    let (terrain, mut stage, _) = append.finish()?;
    stage.region.ticks.begin_generated_replay()?;
    let original_ticks = stage.ticks().activated_snapshot();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let stone = BlockState {
        name: "minecraft:stone".into(),
        properties: Default::default(),
    };
    let sand = BlockState {
        name: "minecraft:sand".into(),
        properties: Default::default(),
    };
    let water = BlockState {
        name: "minecraft:water".into(),
        properties: [("level".into(), "0".into())].into(),
    };
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [16, 4, 0])?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [16, 4, 0])?;
    LakeWorld::schedule_lake_air_tick(&mut region, [0, 10, 0])?;
    LakeWorld::schedule_lake_air_tick(&mut region, [0, 10, 0])?;
    SpringWorld::schedule_spring_tick(
        &mut region,
        [1, 9, 0],
        &ResourceId::parse("minecraft:water")?,
    )?;
    SpringWorld::schedule_spring_tick(
        &mut region,
        [17, 9, 0],
        &ResourceId::parse("minecraft:water")?,
    )?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [2, 3, 0])?;
    ShapeEdgeWorld::update_shape(&mut region, [3, 3, 0], &water, [1, 0, 0], [4, 3, 0], &stone)?;
    ShapeEdgeWorld::update_shape(&mut region, [4, 3, 0], &sand, [1, 0, 0], [5, 3, 0], &stone)?;
    // This request duplicates a pending FULL tick and still consumes order.
    ShapeEdgeWorld::update_shape(&mut region, [8, 8, 8], &sand, [1, 0, 0], [9, 8, 8], &stone)?;
    region.finish()?;
    assert_eq!(input.ticks().next_sub_tick(), 2);
    assert_eq!(stage.ticks().activated_snapshot(), original_ticks);
    assert!(input.has_current_tick_snapshot(&stage));

    // A new generation region starts its own counter at zero.
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    LakeWorld::schedule_lake_air_tick(&mut region, [5, 10, 0])?;
    region.finish()?;
    assert_eq!(input.ticks().next_sub_tick(), 2);
    let rebased = input.ticks().rebase_generated(200, 700)?;
    assert_eq!(rebased.next_sub_tick(), 700);
    assert!(
        rebased.activated_snapshot().chunks[&original]
            .fluids
            .iter()
            .any(|tick| tick.position == [3, 3, 0] && tick.trigger == 205 && tick.sub_tick == 7)
    );
    let live = RegionTicks::from_indexed_queues(
        &IndexedRegionQueue::default(),
        &IndexedRegionQueue::default(),
        200,
        700,
    )?;
    let (replayed, history) = input.ticks().replay_generated_on(live)?;
    assert_eq!(replayed.activated_snapshot(), rebased.activated_snapshot());
    assert_eq!(history.attempts.len(), 8);

    let snapshot = input.ticks().activated_snapshot();
    let mut failed =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    LakeWorld::schedule_lake_air_tick(&mut failed, [6, 10, 0])?;
    assert!(
        OreWorld::set_block(
            &mut failed,
            [0, 12, 0],
            &BlockState {
                name: "minecraft:diamond_ore".into(),
                properties: Default::default()
            },
            2
        )
        .is_err()
    );
    assert!(failed.finish().is_err());
    assert_eq!(input.ticks().activated_snapshot(), snapshot);

    let mut changed_stage = stage.clone();
    changed_stage
        .region
        .ticks
        .schedule(TickRegistry::Fluid, "water", [7, 7, 7], 5, 0)?;
    assert!(input.has_current_block_snapshot(&terrain, &changed_stage));
    assert!(!input.has_current_tick_snapshot(&changed_stage));

    let entries = |ticks: &[crate::worldgen::chunk_ticks::ScheduledTick]| {
        ticks
            .iter()
            .map(|tick| {
                let [x, y, z] = tick.position;
                format!(
                    "{}@{x},{y},{z}:{}:{}",
                    tick.kind, tick.trigger, tick.sub_tick
                )
            })
            .collect::<Vec<_>>()
            .join(";")
    };
    let chunk = &snapshot.chunks[&original];
    let (reconciled, resumed) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    assert_eq!(resumed.ticks().activated_snapshot(), snapshot);
    assert!(!terrain.snapshot().saved_block_ticks.contains_key(&neighbor));
    assert!(!terrain.snapshot().saved_fluid_ticks.contains_key(&neighbor));
    assert!(Arc::ptr_eq(&reconciled.world, &resumed.source));
    let world = reconciled.snapshot();
    let proto_blocks = world.saved_block_ticks[&neighbor]
        .iter()
        .map(|tick| {
            let [x, y, z] = tick.position;
            format!("{}@{x},{y},{z}:{}", tick.block, tick.delay)
        })
        .collect::<Vec<_>>()
        .join(";");
    let proto_fluids = world.saved_fluid_ticks[&neighbor]
        .iter()
        .map(|tick| {
            let [x, y, z] = tick.position;
            format!("{}@{x},{y},{z}:{}", tick.fluid, tick.delay)
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut trace = vec![
        format!("blocks {}", entries(&chunk.blocks)),
        format!("fluids {}", entries(&chunk.fluids)),
        format!("proto_blocks {proto_blocks}"),
        format!("proto_fluids {proto_fluids}"),
    ];
    let lava = BlockState {
        name: "minecraft:lava".into(),
        properties: [("level".into(), "0".into())].into(),
    };
    for fast_lava in [false, true] {
        let (terrain, mut stage, position) = fixture(true, "none");
        stage.set_lava_rules(super::GeneratedLavaRules {
            fast_lava,
            source_conversion: false,
        })?;
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([position]))?;
        ShapeEdgeWorld::update_shape(&mut region, [3, 3, 0], &lava, [1, 0, 0], [4, 3, 0], &stone)?;
        region.finish()?;
        let snapshot = input.ticks().activated_snapshot();
        let tick = &snapshot.chunks[&position].fluids[0];
        trace.push(format!(
            "lava {fast_lava} {} {}",
            tick.trigger, tick.sub_tick
        ));
        let mut changed = stage.clone();
        changed.set_lava_rules(super::GeneratedLavaRules {
            fast_lava: !fast_lava,
            source_conversion: false,
        })?;
        assert!(!input.has_current_tick_snapshot(&changed));
    }
    let (terrain, stage, position) = fixture(true, "none");
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([position]))?;
    assert!(
        ShapeEdgeWorld::update_shape(&mut region, [3, 3, 0], &lava, [1, 0, 0], [4, 3, 0], &stone)
            .is_err()
    );
    drop(region);
    assert_eq!(
        input.ticks().activated_snapshot(),
        stage.ticks().activated_snapshot()
    );
    Ok(trace)
}

#[test]
fn converted_feature_tick_schedules_preserve_both_counters_and_rollback() -> Result<()> {
    assert_eq!(
        converted_feature_tick_trace()?,
        [
            "blocks minecraft:sand@8,8,8:100:-1;minecraft:cave_air@5,10,0:100:0;minecraft:cave_air@0,10,0:100:2;minecraft:stone@2,3,0:101:6;minecraft:sand@4,3,0:102:8",
            "fluids minecraft:water@1,9,0:100:4;minecraft:water@3,3,0:105:7",
            "proto_blocks minecraft:diamond_block@16,4,0:0",
            "proto_fluids minecraft:water@17,9,0:0",
            "lava false 130 0",
            "lava true 110 0",
        ]
    );
    Ok(())
}

#[test]
fn proto_feature_tick_reconciliation_rejects_corrupt_or_unobserved_ticks() -> Result<()> {
    use native_resources::simple_block_feature::SimpleBlockWorld;
    use native_world::loaded::SavedBlockTick;

    let (terrain, stage, original) = fixture(true, "none");
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    let mut added = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    append.insert(&added)?;
    let (mut terrain, mut stage, _) = append.finish()?;
    Arc::make_mut(&mut terrain.world).saved_block_ticks.insert(
        neighbor,
        vec![SavedBlockTick {
            block: "minecraft:diamond_block".into(),
            position: [16, 4, 0],
            delay: 7,
            priority: 1,
        }],
    );
    stage.source = terrain.snapshot();
    stage.world = terrain.snapshot();
    let before = terrain.snapshot();
    let ticks_before = stage.ticks().activated_snapshot();
    let tags = ore_tags();
    let motion = height_tags();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [16, 4, 0])?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [17, 4, 0])?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [17, 4, 0])?;
    region.finish()?;
    let (updated, resumed) =
        input.reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)?;
    let updated_world = updated.snapshot();
    let saved = &updated_world.saved_block_ticks[&neighbor];
    assert_eq!(saved.len(), 2);
    assert_eq!(
        (saved[0].position, saved[0].delay, saved[0].priority),
        ([16, 4, 0], 7, 1)
    );
    assert_eq!(
        (saved[1].position, saved[1].delay, saved[1].priority),
        ([17, 4, 0], 0, 0)
    );
    assert_eq!(resumed.ticks().activated_snapshot(), ticks_before);
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    for case in 0..5 {
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
        SimpleBlockWorld::schedule_simple_tick(&mut region, [17, 4, 0])?;
        region.finish()?;
        let world = Arc::make_mut(&mut input.terrain.world);
        match case {
            0 => {
                world.saved_block_ticks.remove(&neighbor);
            }
            1 => {
                world.saved_block_ticks.get_mut(&neighbor).unwrap()[0].delay = 0;
            }
            2 => {
                let list = world.saved_block_ticks.get_mut(&neighbor).unwrap();
                list.push(list.last().unwrap().clone());
            }
            3 => {
                world.saved_block_ticks.get_mut(&neighbor).unwrap()[1].position[0] = 32;
            }
            _ => {
                world.saved_block_ticks.get_mut(&neighbor).unwrap()[1].priority = 1;
            }
        }
        assert!(
            input
                .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
                .is_err(),
            "corrupt tick case {case} was accepted"
        );
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        assert_eq!(stage.ticks().activated_snapshot(), ticks_before);
    }
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [17, 4, 0])?;
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_proved_with(
                &terrain,
                &stage,
                &BTreeSet::from([neighbor]),
                &mut fixture_state,
            )
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));

    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    Arc::make_mut(&mut input.terrain.world)
        .saved_block_ticks
        .entry(original)
        .or_default()
        .push(SavedBlockTick {
            block: "minecraft:stone".into(),
            position: [0, 4, 0],
            delay: 0,
            priority: 0,
        });
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stage, &mut fixture_state)
            .is_err()
    );
    let mut stale = stage.clone();
    Arc::make_mut(&mut stale.world).saved_block_entities.insert(
        neighbor,
        native_world::loaded::SavedBlockEntities::Unavailable,
    );
    let mut input = terrain.captured_postprocessing_feature_input(&stale)?;
    let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([neighbor]))?;
    SimpleBlockWorld::schedule_simple_tick(&mut region, [17, 4, 0])?;
    region.finish()?;
    assert!(
        input
            .reconcile_light_invariant_features_with(&terrain, &stale, &mut fixture_state)
            .is_err()
    );
    assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn converted_feature_tick_schedules_match_java() -> Result<()> {
    assert_eq!(
        tests::java_results(
            "ConvertedFeatureTickOracle",
            include_str!("../../tests/java/ConvertedFeatureTickOracle.java"),
        ),
        converted_feature_tick_trace()?
    );
    Ok(())
}

#[test]
fn converted_feature_entity_records_preserve_existing_and_protochunk_entries() -> Result<()> {
    use crate::worldgen::GeneratedEntityRecord;
    use native_persistence::nbt::Tag;
    let (mut terrain, stage, original) = fixture(true, "none");
    let old = Tag::Compound(vec![("marker".into(), Tag::Int(1))]);
    Arc::make_mut(&mut terrain.generated_entities).insert(original, Arc::new(vec![old.clone()]));
    let neighbor = ChunkPos { x: 1, z: 0 };
    let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
    let mut added_chunk = tests::append_chunk(neighbor, 42);
    Arc::make_mut(added_chunk.world.chunks.get_mut(&neighbor).unwrap()).status =
        Some("minecraft:terrain".into());
    append.insert(&added_chunk)?;
    let (terrain, stage, _) = append.finish()?;
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let tags = ore_tags();
    let motion = height_tags();
    let mut region =
        input.decoration_region(&tags, &motion, BTreeSet::from([original, neighbor]))?;
    let added = Tag::Compound(vec![("marker".into(), Tag::Int(2))]);
    region.record_generated_entity([0, 5, 0], GeneratedEntityRecord::Saved(added.clone()))?;
    region.record_generated_entity([16, 5, 0], GeneratedEntityRecord::Saved(added.clone()))?;
    region.finish()?;
    assert_eq!(
        input.terrain().recorded_generated_entities(original)?,
        &[old]
    );
    assert_eq!(
        input.terrain().recorded_generated_entities(neighbor)?,
        &[added]
    );
    assert!(terrain.recorded_generated_entities(neighbor)?.is_empty());
    Ok(())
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
    assert!(input.terrain().is_converted_feature_chunk(original));
    assert!(!input.terrain().is_converted_feature_chunk(neighbor));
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
    let java = tests::java_results(
        "ConvertedFeatureInputOracle",
        include_str!("../../tests/java/ConvertedFeatureInputOracle.java"),
    );
    assert_eq!(java, feature_heightmap_trace());
    let ore = java
        .into_iter()
        .filter(|line| line.starts_with("ore ") || line.starts_with("ore_order "))
        .collect::<Vec<_>>();
    assert_eq!(ore, converted_ore_trace_with_reconciliation(true));
}
