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
        7 => ("unknown_support", BTreeMap::new()),
        _ => panic!("invalid support"),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn torch_case(name: &str, facing: &str, support_index: usize) -> Result<String> {
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let torch = BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::from([("facing".into(), facing.into())]),
    };
    let direction = wall_torch_facing(&torch).context("invalid fixture facing")?;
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
        .set_block_id(8 - direction[0], 8, 8 - direction[2], support_id)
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
    assert!(torch_case("wall_torch", "west", 7).is_err());
    let invalid = BlockState {
        name: "minecraft:wall_torch".into(),
        properties: BTreeMap::from([("facing".into(), "up".into())]),
    };
    assert!(supported_postprocessing_block(&invalid).is_err());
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
