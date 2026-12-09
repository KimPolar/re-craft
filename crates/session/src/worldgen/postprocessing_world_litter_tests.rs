use super::*;
use native_core::{postprocessing::PostProcessing, random::LegacyRandom};
use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};

struct Tags;
impl ResourceProvider for Tags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("blocks_motion_in_heightmap.json") {
            Ok(Some(br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block","minecraft:oak_planks","minecraft:stone_slab","minecraft:oak_fence","minecraft:dark_oak_leaves","minecraft:azalea"]}"#.to_vec()))
        } else if path.ends_with("blocks_motion_in_heightmap_no_leaves.json") {
            Ok(Some(br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block","minecraft:oak_planks","minecraft:stone_slab","minecraft:oak_fence","minecraft:azalea"]}"#.to_vec()))
        } else {
            Ok(None)
        }
    }
}

fn support(index: usize) -> BlockState {
    let (name, properties) = match index {
        0 => ("stone", BTreeMap::new()),
        1 => ("air", BTreeMap::new()),
        2 => ("dirt", BTreeMap::new()),
        3 => (
            "grass_block",
            BTreeMap::from([("snowy".into(), "false".into())]),
        ),
        4 => ("oak_planks", BTreeMap::new()),
        5..=7 => (
            "stone_slab",
            BTreeMap::from([
                ("type".into(), ["bottom", "top", "double"][index - 5].into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        8 => (
            "oak_fence",
            BTreeMap::from([
                ("north".into(), "false".into()),
                ("east".into(), "false".into()),
                ("south".into(), "false".into()),
                ("west".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        9 => (
            "dark_oak_leaves",
            BTreeMap::from([
                ("distance".into(), "7".into()),
                ("persistent".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        ),
        10 => ("azalea", BTreeMap::new()),
        11 => ("water", BTreeMap::from([("level".into(), "0".into())])),
        12 => ("unknown_support", BTreeMap::new()),
        _ => panic!("invalid support"),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn litter(facing: &str, amount: u8) -> BlockState {
    BlockState {
        name: "minecraft:leaf_litter".into(),
        properties: BTreeMap::from([
            ("facing".into(), facing.into()),
            ("segment_amount".into(), amount.to_string()),
        ]),
    }
}

fn setup(
    facing: &str,
    amount: u8,
    support_index: usize,
    isolated: bool,
) -> Result<(GeneratedPostprocessing, ChunkPos)> {
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let world = Arc::make_mut(&mut stage.world);
    let fill = if isolated { support(1) } else { support(0) };
    let fill = world.intern_state(fill);
    Arc::make_mut(
        Arc::make_mut(world.chunks.get_mut(&chunk).context("chunk missing")?)
            .sections
            .get_mut(&0)
            .context("section missing")?,
    )
    .blocks
    .as_mut()
    .context("block states missing")?
    .fill(fill);
    let source = world.intern_state(litter(facing, amount));
    let support = world.intern_state(support(support_index));
    world.set_block_id(8, 8, 8, source).unwrap();
    world.set_block_id(8, 7, 8, support).unwrap();
    stage.source = Arc::clone(&stage.world);
    stage.heightmaps.insert(
        chunk,
        super::tests::fixture_maps(if isolated { 9 } else { 16 }),
    );
    let registry = [
        "air",
        "cave_air",
        "void_air",
        "stone",
        "dirt",
        "grass_block",
        "oak_planks",
        "stone_slab",
        "oak_fence",
        "dark_oak_leaves",
        "azalea",
        "water",
        "leaf_litter",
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
    Ok((stage, chunk))
}

fn litter_case(facing: &str, amount: u8, support_index: usize) -> Result<String> {
    let (mut stage, chunk) = setup(facing, amount, support_index, false)?;
    let original = Arc::clone(&stage.source);
    let ticks = stage.region.ticks.clone();
    while !stage.poll(chunk, 1)? {}
    let result = stage.finish()?;
    let after = result
        .world
        .block(8, 8, 8)
        .context("litter result missing")?;
    let removed = after.name == "minecraft:air";
    ensure!(
        removed || *after == litter(facing, amount),
        "litter state changed"
    );
    ensure!(
        *original.block(8, 8, 8).context("source litter missing")? == litter(facing, amount),
        "source changed"
    );
    ensure!(
        result.edits.len() == usize::from(removed),
        "unexpected edit count"
    );
    ensure!(
        result.light_checks.is_empty(),
        "litter removal queued a light check"
    );
    ensure!(
        result.ticks == ticks,
        "litter postprocessing scheduled a tick"
    );
    let next_random = LegacyRandom::new(-17).next_int();
    Ok(format!(
        "{facing} {amount} {support_index} {} {} {} 0 0 0 {next_random}",
        after.name,
        usize::from(removed),
        if removed { 276 } else { -1 }
    ))
}

#[test]
fn marked_litter_preserves_supported_state_and_removes_unsupported_state() -> Result<()> {
    assert!(litter_case("south", 1, 0)?.contains("minecraft:leaf_litter 0 -1"));
    assert!(litter_case("south", 1, 1)?.contains("minecraft:air 1 276"));
    assert!(supported_postprocessing_block(&litter("up", 1)).is_err());
    assert!(supported_postprocessing_block(&litter("south", 5)).is_err());
    for missing_heightmap in [false, true] {
        let (mut stage, chunk) = if missing_heightmap {
            setup("south", 1, 1, true)?
        } else {
            setup("south", 1, 12, false)?
        };
        if missing_heightmap {
            stage.heightmap_tags = None;
        }
        let before = Arc::clone(&stage.world);
        let ticks = stage.region.ticks.clone();
        assert!(stage.try_poll(chunk, 1).is_err());
        assert!(Arc::ptr_eq(&before, &stage.world));
        assert!(stage.region.ticks == ticks);
        assert!(stage.edits.is_empty());
        assert!(stage.light_checks.is_empty());
        assert!(stage.light_section_statuses.is_empty());
    }
    Ok(())
}

fn isolated_litter_case(facing: &str, amount: u8) -> Result<String> {
    let (mut stage, chunk) = setup(facing, amount, 1, true)?;
    let original = Arc::clone(&stage.source);
    let ticks = stage.region.ticks.clone();
    loop {
        match stage.try_poll(chunk, 1)? {
            PostprocessingAttempt::Progress { complete: true } => break,
            PostprocessingAttempt::Progress { complete: false } => {}
            PostprocessingAttempt::NeedsChunk(pos) => panic!("unexpected missing chunk {pos:?}"),
        }
    }
    let result = stage.finish()?;
    assert_eq!(result.world.block(8, 8, 8), Some(&support(1)));
    assert_eq!(original.block(8, 8, 8), Some(&litter(facing, amount)));
    assert_eq!(result.light_section_statuses, vec![(chunk, 0, false)]);
    assert!(result.light_checks.is_empty());
    assert_eq!(
        result.heightmaps[&chunk].first_available_heights(8, 8),
        [0; 4]
    );
    assert!(result.ticks == ticks);
    Ok(format!(
        "S {facing} {amount} minecraft:air {} 276 {} false 0 0 0 {}",
        result.edits.len(),
        result.light_checks.len(),
        LegacyRandom::new(-17).next_int()
    ))
}

#[test]
fn isolated_litter_removal_records_empty_section_without_a_light_check() -> Result<()> {
    for facing in ["north", "south", "west", "east"] {
        for amount in 1..=4 {
            isolated_litter_case(facing, amount)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn isolated_litter_section_status_matches_java() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedLeafLitterPostprocessingOracle",
        include_str!("../../tests/java/GeneratedLeafLitterPostprocessingOracle.java"),
        &["section"],
    );
    let mut expected = Vec::new();
    for facing in ["north", "south", "west", "east"] {
        for amount in 1..=4 {
            expected.push(isolated_litter_case(facing, amount)?);
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_litter_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results(
        "GeneratedLeafLitterPostprocessingOracle",
        include_str!("../../tests/java/GeneratedLeafLitterPostprocessingOracle.java"),
    );
    let mut expected = Vec::new();
    for facing in ["north", "south", "west", "east"] {
        for amount in 1..=4 {
            for support in 0..12 {
                expected.push(litter_case(facing, amount, support)?);
            }
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
