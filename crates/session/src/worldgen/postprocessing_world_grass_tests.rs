use super::*;
use native_core::{
    postprocessing::PostProcessing,
    random::{LegacyRandom, XoroshiroRandom},
};
use native_persistence::random_sequences::RandomSequences;
use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};

struct Data;
impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            return Ok(Some(br#"{"values":["minecraft:stone"]}"#.to_vec()));
        }
        if path == "data/minecraft/loot_table/blocks/short_grass.json" {
            return Ok(Some(br#"{"type":"minecraft:block","pools":[]}"#.to_vec()));
        }
        Ok(None)
    }
}

fn setup(case: &str, washable: bool, drops: bool) -> Result<(GeneratedPostprocessing, ChunkPos)> {
    use super::super::chunk_ticks::{ChunkTicks, ConvertedChunkTicks};
    use super::super::postprocessing::PostprocessingTask;
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let world = Arc::make_mut(&mut stage.world);
    let state = |name: &str| BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    };
    let stone = world.intern_state(state("stone"));
    let grass = world.intern_state(state("short_grass"));
    let air = world.intern_state(state("air"));
    let water = world.intern_state(BlockState {
        name: "minecraft:water".into(),
        properties: BTreeMap::from([("level".into(), "0".into())]),
    });
    Arc::make_mut(
        Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
            .sections
            .get_mut(&0)
            .unwrap(),
    )
    .blocks
    .as_mut()
    .unwrap()
    .fill(stone);
    world.set_block_id(8, 8, 8, water).unwrap();
    match case {
        "down" => {
            world.set_block_id(8, 7, 8, grass).unwrap();
        }
        "side" => {
            world.set_block_id(9, 8, 8, grass).unwrap();
        }
        "neighbor" => {
            world.set_block_id(8, 7, 8, air).unwrap();
            world.set_block_id(9, 7, 8, grass).unwrap();
        }
        _ => bail!("unknown grass water case"),
    }
    stage.source = Arc::clone(&stage.world);
    let mut marks = PostProcessing::new(0, 16).unwrap();
    marks.mark(8, 8, 8);
    stage.region.tasks = BTreeMap::from([(chunk, PostprocessingTask::new(Arc::new(marks), chunk))]);
    let ticks = ConvertedChunkTicks {
        blocks: ChunkTicks::from_saved(chunk, vec![])?,
        fluids: ChunkTicks::from_saved(chunk, vec![])?,
    };
    stage.region.ticks = RegionTicks::new(BTreeMap::from([(chunk, ticks)]), 100, 2)?;
    stage.required = BTreeSet::from([chunk]);
    stage
        .heightmaps
        .insert(chunk, super::tests::fixture_maps(16));
    let registry = ["air", "stone", "water", "short_grass"]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
    stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Data, &registry)?));
    stage.set_bubble_tags(Some(Arc::new(
        native_resources::fluid_tags::BubbleColumnTags::new(BTreeSet::new(), BTreeSet::new()),
    )));
    let mut washed = BTreeSet::from(["minecraft:air".into(), "minecraft:water".into()]);
    if washable {
        washed.insert("minecraft:short_grass".into());
    }
    stage.set_fluid_tags(
        Some(Arc::new(washed)),
        Some(Arc::new(BTreeSet::from([
            "minecraft:lava".into(),
            "minecraft:flowing_lava".into(),
        ]))),
    );
    if drops {
        let loot = native_resources::loot::BlockLootTables::load(&mut Data)?;
        stage.set_block_drops(
            super::super::postprocessing_drops::GeneratedBlockDrops::new(
                Arc::new(loot),
                42,
                RandomSequences::read(None)?,
                LegacyRandom::new(42),
                XoroshiroRandom::new(77),
                true,
            ),
        )?;
    }
    Ok((stage, chunk))
}

fn trace(case: &str) -> Result<Vec<String>> {
    let (mut stage, chunk) = setup(case, true, true)?;
    while !stage.poll(chunk, 1)? {}
    let result = stage.finish()?;
    let drops = result.block_drops().context("missing block drops")?;
    ensure!(
        drops.operations() == 1 && drops.destroy_events().is_empty(),
        "unexpected grass drop callback"
    );
    let proof = drops.certify_inert_events(|_| bail!("unexpected destroy listener check"))?;
    result.ensure_inert_drops_for_region_draft(&proof)?;
    assert!(result.ensure_drops_integrated_for_save().is_err());
    ensure!(
        drops.records(chunk).is_empty(),
        "synthetic grass table returned drops"
    );
    let mut trace = vec![format!("case {case}")];
    for [x, y, z] in [
        [8, 8, 8],
        [8, 7, 8],
        [8, 8, 7],
        [8, 8, 9],
        [7, 8, 8],
        [9, 8, 8],
    ] {
        let state = result
            .world
            .block(x, y, z)
            .context("missing result block")?;
        trace.push(format!(
            "state {x},{y},{z} {} {}",
            state.name,
            state.properties.get("level").map_or("-", String::as_str)
        ));
    }
    trace.push("drops 1".into());
    for check in &result.light_checks {
        trace.push(format!("light {},{},{}", check.x, check.y, check.z));
    }
    let ticks = result.ticks.chunk(chunk).context("missing tick chunk")?;
    for (label, saved) in [
        ("block", ticks.blocks.pack(100)),
        ("fluid", ticks.fluids.pack(100)),
    ] {
        for tick in saved {
            trace.push(format!(
                "{label} {} {},{},{} {}",
                tick.kind, tick.position[0], tick.position[1], tick.position[2], tick.delay
            ));
        }
    }
    trace.push(format!("counter {}", result.ticks.next_sub_tick()));
    Ok(trace)
}

#[test]
fn grass_water_preserves_drops_and_rejects_unverified_callbacks() -> Result<()> {
    for case in ["down", "side"] {
        let trace = trace(case)?;
        assert!(trace.iter().any(|line| line == "drops 1"), "{trace:?}");
    }
    for (case, washable, drops) in [
        ("down", false, true),
        ("down", true, false),
        ("neighbor", true, true),
    ] {
        let (mut stage, chunk) = setup(case, washable, drops)?;
        let original = Arc::clone(&stage.world);
        let ticks = stage.region.ticks.activated_snapshot();
        assert!(stage.try_poll(chunk, 1).is_err());
        assert!(Arc::ptr_eq(&original, &stage.world));
        assert_eq!(stage.region.ticks.activated_snapshot(), ticks);
        assert!(stage.edits.is_empty());
        if let Some(drops) = &stage.block_drops {
            assert_eq!(drops.operations(), 0);
            assert!(drops.records(chunk).is_empty());
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn grass_water_spread_matches_java() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedGrassWaterOracle",
        include_str!("../../tests/java/GeneratedGrassWaterOracle.java"),
        &[],
    );
    let expected = ["down", "side"]
        .into_iter()
        .map(trace)
        .collect::<Result<Vec<_>>>()?
        .concat();
    assert_eq!(actual, expected);
    Ok(())
}
