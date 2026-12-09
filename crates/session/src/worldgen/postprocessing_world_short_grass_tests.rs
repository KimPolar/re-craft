use super::*;
use native_core::{postprocessing::PostProcessing, random::LegacyRandom};
use native_resources::{
    heightmap_tags::HeightmapTags,
    ore_feature::OreBlockTags,
    packs::{ResourceId, ResourceProvider},
};

struct Tags {
    support: &'static str,
    tagged: bool,
}

impl ResourceProvider for Tags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path.ends_with("supports_vegetation.json") {
            let values = if self.tagged {
                vec![format!("minecraft:{}", self.support)]
            } else {
                Vec::new()
            };
            Ok(Some(serde_json::to_vec(
                &serde_json::json!({"values": values}),
            )?))
        } else if path.ends_with("blocks_motion_in_heightmap.json")
            || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
        {
            Ok(Some(br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block","minecraft:farmland","minecraft:oak_leaves","minecraft:oak_slab"]}"#.to_vec()))
        } else {
            Ok(None)
        }
    }
}

fn state(name: &str) -> BlockState {
    let properties = match name {
        "grass_block" => BTreeMap::from([("snowy".into(), "false".into())]),
        "farmland" => BTreeMap::from([("moisture".into(), "0".into())]),
        "oak_leaves" => BTreeMap::from([
            ("distance".into(), "7".into()),
            ("persistent".into(), "false".into()),
            ("waterlogged".into(), "false".into()),
        ]),
        "water" => BTreeMap::from([("level".into(), "0".into())]),
        "oak_slab" => BTreeMap::from([
            ("type".into(), "bottom".into()),
            ("waterlogged".into(), "false".into()),
        ]),
        _ => BTreeMap::new(),
    };
    BlockState {
        name: format!("minecraft:{name}"),
        properties,
    }
}

fn setup(
    plant: &'static str,
    support: &'static str,
    tagged: bool,
    isolated: bool,
) -> Result<(GeneratedPostprocessing, ChunkPos)> {
    let (mut stage, _, chunk) = super::tests::fixture(false);
    let world = Arc::make_mut(&mut stage.world);
    let fill = world.intern_state(state(if isolated { "air" } else { "stone" }));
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
    let grass = world.intern_state(state(plant));
    let support_state = world.intern_state(state(support));
    world.set_block_id(8, 8, 8, grass)?;
    world.set_block_id(8, 7, 8, support_state)?;
    stage.source = Arc::clone(&stage.world);
    stage.heightmaps.insert(
        chunk,
        super::tests::fixture_maps(if isolated { 9 } else { 16 }),
    );
    let registry: BTreeSet<_> = [
        "air",
        "cave_air",
        "void_air",
        "stone",
        "dirt",
        "grass_block",
        "farmland",
        "oak_leaves",
        "water",
        "oak_slab",
        "short_grass",
        "fern",
        "dandelion",
        "poppy",
    ]
    .into_iter()
    .map(|id| format!("minecraft:{id}"))
    .collect();
    let mut tags = Tags { support, tagged };
    stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut tags, &registry)?));
    stage.set_vegetation_tags(Some(Arc::new(OreBlockTags::load(
        &mut tags,
        &registry,
        &BTreeSet::from([ResourceId::parse("minecraft:supports_vegetation")?]),
    )?)));
    let mut marks = PostProcessing::new(0, 16).context("invalid postprocessing bounds")?;
    marks.mark(8, 8, 8);
    stage.region.tasks.insert(
        chunk,
        crate::worldgen::postprocessing::PostprocessingTask::new(Arc::new(marks), chunk),
    );
    Ok((stage, chunk))
}

fn grass_case(plant: &'static str, support: &'static str, tagged: bool) -> Result<String> {
    let (mut stage, chunk) = setup(plant, support, tagged, false)?;
    let original = Arc::clone(&stage.source);
    let tags = Arc::clone(
        stage
            .vegetation_tags
            .as_ref()
            .context("vegetation tags missing")?,
    );
    let ticks = stage.region.ticks.clone();
    while !stage.poll(chunk, 1)? {}
    let result = stage.finish()?;
    let after = result
        .world
        .block(8, 8, 8)
        .context("grass result missing")?;
    let removed = !tagged;
    assert_eq!(*after, state(if removed { "air" } else { plant }));
    assert_eq!(
        *original.block(8, 8, 8).context("source missing")?,
        state(plant)
    );
    assert_eq!(result.edits.len(), usize::from(removed));
    assert!(result.light_checks.is_empty());
    assert!(result.ticks == ticks);
    assert!(Arc::ptr_eq(
        &tags,
        result
            .vegetation_tags
            .as_ref()
            .context("result tags missing")?
    ));
    Ok(format!(
        "{plant} {support} {tagged} {} {} {} 0 0 0 {}",
        if removed { "air" } else { plant },
        usize::from(removed),
        if removed { 276 } else { -1 },
        LegacyRandom::new(-17).next_int(),
    ))
}

#[test]
fn marked_vegetation_uses_active_support_tag_and_guards_missing_inputs() -> Result<()> {
    for plant in ["short_grass", "fern", "dandelion", "poppy"] {
        assert!(grass_case(plant, "stone", true)?.contains(&format!("{plant} 0 -1")));
        assert!(grass_case(plant, "dirt", false)?.contains("air 1 276"));
        let mut invalid = state(plant);
        invalid.properties.insert("extra".into(), "true".into());
        assert!(supported_postprocessing_block(&invalid).is_err());
    }
    for missing_heightmap in [false, true] {
        let (mut stage, chunk) = setup("short_grass", "air", false, true)?;
        if missing_heightmap {
            stage.heightmap_tags = None;
        } else {
            stage.set_vegetation_tags(None);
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

fn isolated_grass_case(plant: &'static str) -> Result<String> {
    let (mut stage, chunk) = setup(plant, "air", false, true)?;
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
    assert_eq!(result.world.block(8, 8, 8), Some(&state("air")));
    assert_eq!(original.block(8, 8, 8), Some(&state(plant)));
    assert_eq!(result.light_section_statuses, vec![(chunk, 0, false)]);
    assert!(result.light_checks.is_empty());
    assert_eq!(
        result.heightmaps[&chunk].first_available_heights(8, 8),
        [0; 4]
    );
    assert!(result.ticks == ticks);
    Ok(format!(
        "S {plant} air {} 276 {} false 0 0 0 {}",
        result.edits.len(),
        result.light_checks.len(),
        LegacyRandom::new(-17).next_int()
    ))
}

#[test]
fn isolated_vegetation_removal_records_empty_section_without_a_light_check() -> Result<()> {
    for plant in ["short_grass", "fern", "dandelion", "poppy"] {
        isolated_grass_case(plant)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn isolated_vegetation_section_status_matches_java() -> Result<()> {
    let actual = super::tests::java_results_with_args(
        "GeneratedShortGrassPostprocessingOracle",
        include_str!("../../tests/java/GeneratedShortGrassPostprocessingOracle.java"),
        &["section"],
    );
    let expected: Result<Vec<_>> = ["short_grass", "fern", "dandelion", "poppy"]
        .into_iter()
        .map(isolated_grass_case)
        .collect();
    assert_eq!(actual, expected?);
    Ok(())
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn marked_vegetation_postprocessing_matches_java() -> Result<()> {
    let actual = super::tests::java_results(
        "GeneratedShortGrassPostprocessingOracle",
        include_str!("../../tests/java/GeneratedShortGrassPostprocessingOracle.java"),
    );
    let mut expected = Vec::new();
    for plant in ["short_grass", "fern", "dandelion", "poppy"] {
        for support in [
            "stone",
            "air",
            "dirt",
            "grass_block",
            "farmland",
            "oak_leaves",
            "water",
            "oak_slab",
        ] {
            for tagged in [false, true] {
                expected.push(grass_case(plant, support, tagged)?);
            }
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
