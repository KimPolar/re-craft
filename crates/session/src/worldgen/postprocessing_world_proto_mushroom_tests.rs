use super::*;

use std::cell::Cell;

use native_core::random::DecorationRandom;
use native_resources::{
    feature_order::FeatureSchedule,
    heightmap_tags::HeightmapTags,
    packs::{ResourceId, ResourceProvider},
};
use native_world::loaded::ChunkPos;

use super::feature_input_tests::{
    fixture, fixture_state, observed_feature_light_using, stone_feature_neighbor,
};

const NEIGHBOR: ChunkPos = ChunkPos { x: 1, z: 0 };
const RETAINED: ChunkPos = ChunkPos { x: 5, z: 0 };

#[derive(Clone, Copy)]
struct Case {
    color: &'static str,
    air: &'static str,
    empty: bool,
    override_light: bool,
    twice: bool,
    sky: bool,
}

impl Case {
    fn target(self) -> [i32; 3] {
        [16, if self.empty { 0 } else { 8 }, 8]
    }

    fn tagged_support(self) -> Option<&'static str> {
        if self.empty {
            Some("minecraft:void_air")
        } else if self.override_light {
            Some("minecraft:stone")
        } else {
            None
        }
    }
}

struct Data(Case);

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path == "data/minecraft/worldgen/biome/plains.json" {
            let target = self.0.target();
            return Ok(Some(serde_json::to_vec(&serde_json::json!({
                "features": [[{
                    "feature": {
                        "type": "minecraft:simple_block",
                        "to_place": {"id": format!("minecraft:{}_mushroom", self.0.color)}
                    },
                    "placement": [
                        {"type": "minecraft:count", "count": if self.0.twice { 2 } else { 1 }},
                        {"type": "minecraft:offset", "x": target[0], "y": target[1], "z": target[2]}
                    ]
                }]]
            }))?));
        }
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            return Ok(Some(br#"{"values":["minecraft:stone"]}"#.to_vec()));
        }
        if path == "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
            return Ok(Some(serde_json::to_vec(&serde_json::json!({
                "values": self.0.tagged_support().into_iter().collect::<Vec<_>>()
            }))?));
        }
        if path == "data/minecraft/tags/block/unstable_bottom_center.json" {
            return Ok(Some(br#"{"values":[]}"#.to_vec()));
        }
        Ok(None)
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        ensure!(folder == "worldgen/biome", "unexpected registry");
        Ok(vec![ResourceId::parse("minecraft:plains")?])
    }
}

fn registry() -> BTreeSet<String> {
    [
        "air",
        "cave_air",
        "void_air",
        "stone",
        "diamond_ore",
        "ancient_debris",
        "brown_mushroom",
        "red_mushroom",
    ]
    .into_iter()
    .map(|name| format!("minecraft:{name}"))
    .collect()
}

fn classify(state: &BlockState) -> Option<(bool, bool)> {
    if !state.properties.is_empty() {
        return None;
    }
    match state.name.as_str() {
        "minecraft:cave_air" | "minecraft:void_air" => Some((true, false)),
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => Some((false, false)),
        _ => fixture_state(state),
    }
}

fn trace(
    case: Case,
    game_registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
) -> Result<(String, u8, (u8, u8))> {
    let plains = ResourceId::parse("minecraft:plains")?;
    let schedule = FeatureSchedule::load(&mut Data(case), &[plains.clone()], &BTreeSet::new())?;
    let mut biomes = super::super::BiomeNeighborhood::new(42, 0, 16)?;
    for z in -1..=1 {
        for x in -1..=1 {
            biomes.insert(Arc::new(super::super::QuartBiomeChunk::from_values(
                [x, z],
                42,
                0,
                16,
                vec![plains.clone(); 64],
            )?))?;
        }
    }
    let mut random = DecorationRandom::new(0);
    let plan = super::super::DecorationPlan {
        origin: [0, 0, 0],
        decoration_seed: random.set_decoration_seed(42, 0, 0),
        features: schedule.select([&plains]),
        schedule: &schedule,
        biomes: &biomes,
        generator_min_y: 0,
        generator_height: 16,
        sea_level: 8,
    };
    let prepared = super::super::PreparedDecoration::load(
        &mut Data(case),
        &plan,
        &registry(),
        &mut |value| {
            Ok(BlockState {
                name: value
                    .as_str()
                    .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
                    .context("feature state id missing")?
                    .into(),
                properties: BTreeMap::new(),
            })
        },
    )?;
    let (base, stage, original) = fixture(true, "none");
    let engine = observed_feature_light_using(&base, &[original], RETAINED, case.sky, |state| {
        classify(state).map(|(air, _)| air)
    })?;
    let source = BlockState {
        name: format!("minecraft:{}", case.air),
        properties: BTreeMap::new(),
    };
    let mut append = base.begin_captured_postprocessing_append(&stage)?;
    let mut arrivals = BTreeSet::new();
    for z in -1..=1 {
        for x in -1..=2 {
            let position = ChunkPos { x, z };
            if position == original {
                continue;
            }
            let mut added = stone_feature_neighbor(position);
            if position == NEIGHBOR {
                let air = added.world.intern_state(source.clone());
                let section = Arc::make_mut(
                    Arc::make_mut(added.world.chunks.get_mut(&position).unwrap())
                        .sections
                        .get_mut(&0)
                        .unwrap(),
                );
                let blocks = section.blocks.as_mut().unwrap();
                if case.empty {
                    blocks.fill(air);
                } else {
                    blocks[8 * 256..].fill(air);
                }
            }
            append.insert(&added)?;
            arrivals.insert(position);
        }
    }
    let (terrain, stage, append_proof) = append.finish()?;
    let engine = engine.rebase_after_unlit_terrain_append(
        &append_proof,
        &base,
        &terrain,
        &arrivals,
        || Ok(()),
    )?;
    let brightness = engine
        .tracker()
        .snapshot()
        .raw_brightness(case.target(), 0)
        .context("feature brightness missing")?;
    let before = terrain.snapshot();
    let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
    let height_tags = HeightmapTags::load(&mut Data(case), &registry())?;
    input.prime_worldgen_heightmaps(NEIGHBOR, &height_tags)?;
    let mut classify_for_run = |state: &BlockState| {
        if let Some(registry) = game_registry {
            if !registry.is_canonical_state(&state.name, &state.properties) {
                return None;
            }
            Some((
                super::super::generated_state_is_air(registry, state)?,
                registry.has_block_entity(&state.name)?,
            ))
        } else {
            classify(state)
        }
    };
    let (after, resumed, rebound, (placements, reads, writes), _) = input
        .execute_with_observed_light_using(
            &terrain,
            &stage,
            &prepared,
            false,
            &engine,
            &mut classify_for_run,
            None,
            |input, visible| {
                let reads = Cell::new(0);
                let placements = input.execute_with_tracked_visible_light(
                    visible,
                    |candidate, block, raw| {
                        let counted = |world: &World, pos| {
                            reads.set(reads.get() + 1);
                            raw(world, pos)
                        };
                        prepared.execute_with_lighting(candidate, false, block, &counted)
                    },
                )?;
                Ok((placements, reads.get(), input.block_writes()?.len()))
            },
        )?;
    let placed = case.tagged_support().is_some() || brightness < 13;
    assert_eq!(placements, [placed]);
    assert_eq!(
        reads,
        if case.tagged_support().is_some() {
            0
        } else if case.twice {
            2
        } else {
            1
        }
    );
    assert_eq!(writes, usize::from(placed));
    assert!(rebound.verify_terrain(&after).is_ok());
    assert!(rebound.tracker() == engine.tracker());
    assert!(rebound.tracker().has_pending_saved_data(RETAINED));
    assert_eq!(resumed.light_checks, stage.light_checks);
    assert_eq!(resumed.light_section_statuses, stage.light_section_statuses);
    assert!(Arc::ptr_eq(&terrain.world, &before));
    assert_eq!(
        before.block(case.target()[0], case.target()[1], case.target()[2]),
        Some(&source)
    );
    let result = after
        .world
        .block(case.target()[0], case.target()[1], case.target()[2])
        .unwrap();
    assert_eq!(
        result.name,
        if placed {
            format!("minecraft:{}_mushroom", case.color)
        } else {
            source.name.clone()
        }
    );
    assert_eq!(
        resumed
            .world
            .block(case.target()[0], case.target()[1], case.target()[2]),
        Some(result)
    );
    if case.color == "brown"
        && case.air == "air"
        && !case.empty
        && case.override_light
        && !case.twice
        && !case.sky
    {
        let mut unknown_arrival = engine.clone();
        unknown_arrival
            .feature_context
            .as_mut()
            .unwrap()
            .unlit_arrivals
            .remove(&NEIGHBOR);
        assert!(
            terrain
                .execute_postprocessing_features_with_observed_light_using(
                    &stage,
                    &prepared,
                    false,
                    &unknown_arrival,
                    &mut classify_for_run,
                )
                .is_err()
        );
        let mut saved_light = engine.clone();
        saved_light
            .tracker
            .apply_events(&[
                native_world::generation_light::QueuedLightEvent::Retain {
                    position: NEIGHBOR,
                    retain: true,
                },
                native_world::generation_light::QueuedLightEvent::Queue {
                    channel: native_world::generation_light::LightChannel::Block,
                    position: NEIGHBOR,
                    section_y: 0,
                    bytes: Some(Arc::new([0x42; native_world::loaded::LIGHT_BYTES])),
                },
            ])
            .context("cannot add pending saved light")?;
        assert!(saved_light.tracker.has_pending_saved_data(NEIGHBOR));
        assert!(
            terrain
                .execute_postprocessing_features_with_observed_light_using(
                    &stage,
                    &prepared,
                    false,
                    &saved_light,
                    &mut classify_for_run,
                )
                .is_err()
        );
        let mut registered = engine.clone();
        registered
            .registered
            .insert(NEIGHBOR, Arc::clone(&terrain.world.chunks[&NEIGHBOR]));
        assert!(
            terrain
                .execute_postprocessing_features_with_observed_light_using(
                    &stage,
                    &prepared,
                    false,
                    &registered,
                    &mut classify_for_run,
                )
                .is_err()
        );
        assert!(Arc::ptr_eq(&terrain.world, &before));
        assert!(stage.edits.is_empty() && stage.light_checks.is_empty());
        assert!(engine.verify_terrain(&terrain).is_ok());
    }
    let positions = after
        .feature_postprocessing(NEIGHBOR)
        .map(|marks| {
            marks.sections()[0]
                .iter()
                .map(|offset| marks.unpack(0, *offset, NEIGHBOR.x, NEIGHBOR.z).unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let marks = positions.len();
    assert_eq!(
        marks,
        if placed {
            if case.twice { 2 } else { 1 }
        } else {
            0
        }
    );
    assert_eq!(positions, vec![case.target(); marks]);
    let index = 8 * 16;
    let (surface, ocean) = after
        .worldgen_heightmaps(NEIGHBOR)
        .context("worldgen maps missing")?;
    let final_maps = after.final_heightmaps.get(&NEIGHBOR);
    let mut final_values = Vec::new();
    for kind in 0..4 {
        final_values.push(
            final_maps
                .filter(|maps| maps.primed & (1 << kind) != 0)
                .map(|maps| maps.values[kind][index].to_string())
                .unwrap_or_else(|| "-".into()),
        );
    }
    // These chunks' own feature passes are outside this fixture. Mark those
    // boundaries complete before initializing their sky-source columns.
    let mut completed = after.clone();
    let mut initialized = vec![NEIGHBOR];
    if case.sky {
        initialized.extend([
            ChunkPos { x: 2, z: 0 },
            ChunkPos { x: 1, z: -1 },
            ChunkPos { x: 1, z: 1 },
        ]);
    }
    completed
        .completed_decoration
        .extend(initialized.iter().copied());
    let mut activated = rebound.clone();
    for position in initialized {
        activated.initialize_chunk(&completed, position, |state| {
            classify_for_run(state).map(|(air, _)| air)
        })?;
    }
    let visible = activated.activate_chunk(&completed, NEIGHBOR)?;
    let block_light = visible
        .block_light(case.target())
        .context("activated feature light missing")?;
    let sky_light = visible.sky_light(case.target()).unwrap_or(0);
    assert_eq!(block_light, u8::from(placed && case.color == "brown"));
    let activated = (block_light, sky_light);
    Ok((
        format!(
            "M {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
            case.color,
            case.air,
            case.empty,
            case.tagged_support().is_some(),
            if case.twice { 2 } else { 1 },
            brightness,
            placed,
            reads,
            writes,
            0,
            0,
            marks,
            result.name,
            surface[index],
            ocean[index],
            final_values[0],
            final_values[1],
            final_values[2],
            final_values[3],
        ),
        brightness,
        activated,
    ))
}

#[test]
fn unlit_proto_mushrooms_keep_marks_and_engine_history() -> Result<()> {
    for color in ["brown", "red"] {
        for empty in [false, true] {
            for twice in [false, true] {
                for sky in [false, true] {
                    for air in ["air", "cave_air", "void_air"] {
                        for override_light in [false, true] {
                            trace(
                                Case {
                                    color,
                                    air,
                                    empty,
                                    override_light,
                                    twice,
                                    sky,
                                },
                                None,
                            )?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn unlit_proto_mushroom_features_match_java() -> Result<()> {
    let registry = vanilla_registry()?;
    for color in ["brown", "red"] {
        for empty in [false, true] {
            for twice in [false, true] {
                for sky in [false, true] {
                    let air = if empty {
                        if twice { "void_air" } else { "cave_air" }
                    } else if twice {
                        "air"
                    } else {
                        "cave_air"
                    };
                    let case = Case {
                        color,
                        air,
                        empty,
                        override_light: twice != sky,
                        twice,
                        sky,
                    };
                    let (expected, brightness, _) = trace(case, Some(&registry))?;
                    let actual = super::tests::java_results_with_args(
                        "ProtoMushroomFeatureOracle",
                        include_str!("../../tests/java/ProtoMushroomFeatureOracle.java"),
                        &[
                            color,
                            air,
                            if empty { "true" } else { "false" },
                            if case.tagged_support().is_some() {
                                "true"
                            } else {
                                "false"
                            },
                            if twice { "2" } else { "1" },
                            &brightness.to_string(),
                        ],
                    );
                    assert_eq!(
                        actual,
                        [expected],
                        "color={color} empty={empty} twice={twice} sky={sky}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn unlit_proto_mushroom_activation_matches_java() -> Result<()> {
    let registry = vanilla_registry()?;
    for color in ["brown", "red"] {
        for empty in [false, true] {
            for sky in [false, true] {
                let case = Case {
                    color,
                    air: "air",
                    empty,
                    override_light: true,
                    twice: false,
                    sky,
                };
                let (expected, brightness, activated) = trace(case, Some(&registry))?;
                let actual = super::tests::java_results_with_args(
                    "ProtoMushroomFeatureOracle",
                    include_str!("../../tests/java/ProtoMushroomFeatureOracle.java"),
                    &[
                        color,
                        "air",
                        if empty { "true" } else { "false" },
                        "true",
                        "1",
                        &brightness.to_string(),
                        if sky { "activate-sky" } else { "activate" },
                    ],
                );
                assert_eq!(
                    actual,
                    [expected, format!("A {} {}", activated.0, activated.1)]
                );
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn vanilla_registry() -> Result<native_resources::block_registry::GeneratedBlockRegistry> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    native_resources::packs::ResourceStack::open(&game)?.vanilla_generated_block_registry()
}
