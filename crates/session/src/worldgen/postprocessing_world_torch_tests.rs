use super::*;
use native_core::postprocessing::PostProcessing;
use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};

struct Tags;
impl ResourceProvider for Tags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            Ok(Some(br#"{"values":["minecraft:stone","minecraft:oak_planks","minecraft:stone_slab","minecraft:stone_brick_wall","minecraft:oak_fence"]}"#.to_vec()))
        } else {
            Ok(None)
        }
    }
}

fn support(index: usize) -> BlockState {
    let (name, properties) = match index {
        0 => ("stone", BTreeMap::new()),
        1 => ("air", BTreeMap::new()),
        2 => ("oak_planks", BTreeMap::new()),
        3 | 4 => (
            "stone_slab",
            BTreeMap::from([
                (
                    "type".into(),
                    if index == 3 { "bottom" } else { "double" }.into(),
                ),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        5 => (
            "stone_brick_wall",
            BTreeMap::from([
                ("north".into(), "none".into()),
                ("east".into(), "none".into()),
                ("south".into(), "none".into()),
                ("west".into(), "none".into()),
                ("up".into(), "true".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        6 => (
            "oak_fence",
            BTreeMap::from([
                ("north".into(), "false".into()),
                ("east".into(), "false".into()),
                ("south".into(), "false".into()),
                ("west".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        7 => (
            "stone_slab",
            BTreeMap::from([
                ("type".into(), "top".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        8 | 22 => (
            if index == 8 {
                "glass_pane"
            } else {
                "iron_bars"
            },
            ["north", "east", "south", "west", "waterlogged"]
                .into_iter()
                .map(|key| (key.into(), "false".into()))
                .collect(),
        ),
        9 | 10 => (
            "oak_stairs",
            BTreeMap::from([
                ("facing".into(), "north".into()),
                (
                    "half".into(),
                    if index == 9 { "bottom" } else { "top" }.into(),
                ),
                ("shape".into(), "straight".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        11 => (
            "oak_leaves",
            BTreeMap::from([
                ("distance".into(), "7".into()),
                ("persistent".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        12 => ("soul_sand", BTreeMap::new()),
        13 => (
            "farmland",
            BTreeMap::from([("moisture".into(), "0".into())]),
        ),
        14 => ("dirt_path", BTreeMap::new()),
        15 => (
            "oak_trapdoor",
            BTreeMap::from([
                ("facing".into(), "north".into()),
                ("half".into(), "bottom".into()),
                ("open".into(), "false".into()),
                ("powered".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        16 | 17 => (
            "iron_chain",
            BTreeMap::from([
                ("axis".into(), if index == 16 { "y" } else { "x" }.into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        18 | 19 => (
            if index == 18 {
                "lantern"
            } else {
                "soul_lantern"
            },
            BTreeMap::from([
                (
                    "hanging".into(),
                    if index == 18 { "false" } else { "true" }.into(),
                ),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        20 => ("water", BTreeMap::from([("level".into(), "0".into())])),
        21 => (
            "stone_brick_wall",
            BTreeMap::from([
                ("north".into(), "none".into()),
                ("east".into(), "none".into()),
                ("south".into(), "none".into()),
                ("west".into(), "none".into()),
                ("up".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        23 => ("unknown_support", BTreeMap::new()),
        _ => panic!("invalid support"),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn torch_case(name: &str, facing: &str, support_index: usize) -> Result<String> {
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let floor = matches!(name, "torch" | "soul_torch");
    let torch = BlockState {
        name: format!("minecraft:{name}"),
        properties: if floor {
            BTreeMap::new()
        } else {
            BTreeMap::from([("facing".into(), facing.into())])
        },
    };
    let direction = if floor {
        ensure!(facing == "up", "invalid floor torch fixture");
        [0, -1, 0]
    } else {
        let facing = wall_torch_facing(&torch).context("invalid fixture facing")?;
        [-facing[0], -facing[1], -facing[2]]
    };
    let support = support(support_index);
    let world = Arc::make_mut(&mut stage.world);
    let stone = world.block_id(0, 0, 0).context("stone missing")?;
    Arc::make_mut(
        Arc::make_mut(world.chunks.get_mut(&chunk).context("chunk missing")?)
            .sections
            .get_mut(&0)
            .context("section missing")?,
    )
    .blocks
    .as_mut()
    .context("block states missing")?
    .fill(stone);
    let torch_id = world.intern_state(torch.clone());
    let support_id = world.intern_state(support);
    world.set_block_id(8, 8, 8, torch_id).unwrap();
    world
        .set_block_id(
            8 + direction[0],
            8 + direction[1],
            8 + direction[2],
            support_id,
        )
        .unwrap();
    stage.source = Arc::clone(&stage.world);
    let source = Arc::clone(&stage.source);
    stage
        .heightmaps
        .insert(chunk, super::tests::fixture_maps(16));
    let registry = [
        "air",
        "void_air",
        "stone",
        "oak_planks",
        "stone_slab",
        "stone_brick_wall",
        "oak_fence",
        "wall_torch",
        "soul_wall_torch",
        "torch",
        "soul_torch",
        "glass_pane",
        "iron_bars",
        "oak_stairs",
        "oak_leaves",
        "soul_sand",
        "farmland",
        "dirt_path",
        "oak_trapdoor",
        "iron_chain",
        "lantern",
        "soul_lantern",
        "water",
        "unknown_support",
    ]
    .into_iter()
    .map(|id| format!("minecraft:{id}"))
    .collect();
    stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Tags, &registry)?));
    let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
    marks.mark(8, 8, 8);
    stage.region.tasks.insert(
        chunk,
        crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), chunk),
    );
    while !stage.poll(chunk, 1)? {}
    let result = stage.finish()?;
    let actual = result
        .world
        .block(8, 8, 8)
        .context("torch result missing")?;
    let removed = actual.name == "minecraft:air";
    ensure!(
        *source.block(8, 8, 8).context("source torch missing")? == torch,
        "source changed"
    );
    ensure!(
        result.edits.len() == usize::from(removed),
        "unexpected edit count"
    );
    ensure!(
        result.light_checks.len() == usize::from(removed),
        "torch light change was not queued"
    );
    Ok(format!(
        "minecraft:{name} {facing} {support_index} {} {} {}",
        actual.name,
        usize::from(removed),
        if removed { 276 } else { -1 }
    ))
}

#[test]
fn marked_wall_torch_removes_only_unsupported_states() -> Result<()> {
    assert_eq!(
        torch_case("wall_torch", "west", 2)?,
        "minecraft:wall_torch west 2 minecraft:wall_torch 0 -1"
    );
    assert_eq!(
        torch_case("wall_torch", "west", 1)?,
        "minecraft:wall_torch west 1 minecraft:air 1 276"
    );
    assert!(torch_case("wall_torch", "west", 23).is_err());
    let invalid = BlockState {
        name: "minecraft:wall_torch".into(),
        properties: BTreeMap::from([("facing".into(), "up".into())]),
    };
    assert!(supported_postprocessing_block(&invalid).is_err());
    Ok(())
}

#[test]
fn marked_floor_torch_checks_center_support_and_light() -> Result<()> {
    for name in ["torch", "soul_torch"] {
        for (support, removed) in [
            (0, false),
            (1, true),
            (3, true),
            (5, false),
            (6, false),
            (21, true),
        ] {
            let result = torch_case(name, "up", support)?;
            let expected_name = if removed { "air" } else { name };
            assert_eq!(
                result,
                format!(
                    "minecraft:{name} up {support} minecraft:{expected_name} {} {}",
                    usize::from(removed),
                    if removed { 276 } else { -1 }
                )
            );
        }
        assert!(torch_case(name, "up", 23).is_err());
    }
    let invalid = BlockState {
        name: "minecraft:torch".into(),
        properties: BTreeMap::from([("facing".into(), "up".into())]),
    };
    assert!(supported_postprocessing_block(&invalid).is_err());
    Ok(())
}

#[test]
fn floor_torch_rejects_invalid_or_unregistered_support() -> Result<()> {
    let registry = [
        "stone",
        "air",
        "oak_planks",
        "stone_slab",
        "stone_brick_wall",
        "oak_fence",
    ]
    .into_iter()
    .map(|name| format!("minecraft:{name}"))
    .collect();
    let tags = HeightmapTags::load(&mut Tags, &registry)?;
    let mut malformed = support(0);
    malformed
        .properties
        .insert("unexpected".into(), "true".into());
    assert!(floor_torch_support(&malformed, Some(&tags)).is_err());
    let mut unknown = support(7);
    unknown.name = "minecraft:future_slab".into();
    assert!(floor_torch_support(&unknown, Some(&tags)).is_err());
    unknown.name = "minecraft:future_log".into();
    unknown.properties = BTreeMap::from([("axis".into(), "y".into())]);
    assert!(floor_torch_support(&unknown, Some(&tags)).is_err());
    assert!(floor_torch_support(&support(7), None).is_err());
    let mut farmland = support(13);
    farmland.properties.insert("moisture".into(), "8".into());
    assert!(floor_torch_support(&farmland, Some(&tags)).is_err());
    Ok(())
}

#[test]
fn last_torch_removal_preserves_state_until_section_lighting_is_supported() -> Result<()> {
    for name in ["torch", "soul_torch", "wall_torch", "soul_wall_torch"] {
        let (mut stage, _, chunk) = super::tests::fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).context("chunk missing")?)
                .sections
                .get_mut(&0)
                .context("section missing")?,
        )
        .blocks
        .as_mut()
        .context("block states missing")?
        .fill(air);
        let torch = world.intern_state(BlockState {
            name: format!("minecraft:{name}"),
            properties: if name.contains("wall") {
                BTreeMap::from([("facing".into(), "east".into())])
            } else {
                BTreeMap::new()
            },
        });
        world.set_block_id(8, 8, 8, torch)?;
        stage.source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
        marks.mark(8, 8, 8);
        stage.region.tasks.insert(
            chunk,
            crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), chunk),
        );
        let before = Arc::clone(&stage.world);
        let ticks = stage.region.ticks.activated_snapshot();
        let error = stage.try_poll(chunk, 1).unwrap_err();
        assert!(format!("{error:#}").contains("light section allocation update"));
        assert!(Arc::ptr_eq(&stage.world, &before), "{name}");
        assert_eq!(stage.region.ticks.activated_snapshot(), ticks, "{name}");
        assert!(
            stage.edits.is_empty() && stage.light_checks.is_empty(),
            "{name}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_floor_torch_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
        &["floor"],
    );
    let mut expected = Vec::new();
    for name in ["torch", "soul_torch"] {
        for support in 0..23 {
            expected.push(torch_case(name, "up", support)?);
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn floor_torch_center_support_matches_java_states() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
        &["center"],
    );
    let registry = actual
        .iter()
        .map(|line| {
            line.split('\t')
                .nth(1)
                .context("support block missing")
                .map(str::to_owned)
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let tags = HeightmapTags::load(&mut Tags, &registry)?;
    for line in &actual {
        let fields: Vec<_> = line.split('\t').collect();
        ensure!(
            fields.len() == 4 && fields[0] == "SUPPORT",
            "invalid support result"
        );
        let state = BlockState {
            name: fields[1].into(),
            properties: serde_json::from_str(fields[2])?,
        };
        assert_eq!(
            floor_torch_support(&state, Some(&tags))?,
            fields[3].parse::<bool>()?,
            "{state:?}"
        );
    }
    assert!(actual.len() >= 20_000, "missing Java support states");
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_wall_torch_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results(
        "GeneratedWallTorchPostprocessingOracle",
        include_str!("../../tests/java/GeneratedWallTorchPostprocessingOracle.java"),
    );
    let mut expected = Vec::new();
    for name in ["wall_torch", "soul_wall_torch"] {
        for facing in ["north", "south", "west", "east"] {
            for support in 0..7 {
                expected.push(torch_case(name, facing, support)?);
            }
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
