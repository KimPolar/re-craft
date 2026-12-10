use super::{tests, *};
use native_persistence::nbt::Tag;
use native_resources::end_gateway_feature::{EndGatewayBlock, EndGatewayFeature, EndGatewayWorld};

const CENTER: ChunkPos = ChunkPos { x: 0, z: 0 };
const POSITION: [i32; 3] = [8, 8, 8];

fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    }
}

fn setup(mode: usize) -> (CarvedTerrainWorld, OreBlockTags, HeightmapTags) {
    let (mut terrain, tags, _, _) = tests::fixture();
    let mut registry = tests::batch_registry();
    registry.extend(["minecraft:bedrock".into(), "minecraft:end_gateway".into()]);
    let motion = HeightmapTags::load(&mut tests::Data, &registry).unwrap();
    let world = Arc::make_mut(&mut terrain.world);
    let air = world.intern_state(state("air"));
    Arc::make_mut(
        Arc::make_mut(world.chunks.get_mut(&CENTER).unwrap())
            .sections
            .get_mut(&0)
            .unwrap(),
    )
    .blocks
    .as_mut()
    .unwrap()
    .fill(air);
    if mode >= 2 {
        let pos = if mode >= 4 { [7, 6, 7] } else { POSITION };
        let gateway = world.intern_state(state("end_gateway"));
        world.set_block_id(pos[0], pos[1], pos[2], gateway).unwrap();
        let record = if mode == 2 || mode == 4 {
            Arc::make_mut(terrain.generated_pending_order.entry(CENTER).or_default()).insert(pos);
            super::super::GeneratedMonsterRoomEntity::PendingGateway { position: pos }
        } else {
            Arc::make_mut(terrain.generated_entity_order.entry(CENTER).or_default()).insert(pos);
            super::super::GeneratedMonsterRoomEntity::Gateway {
                position: pos,
                exit: None,
                exact: false,
            }
        };
        Arc::make_mut(&mut terrain.generated_monster_entities).insert(pos, Some(record));
    }
    (terrain, tags, motion)
}

struct Restricted<'a, 'b> {
    region: &'a mut DecorationRegion<'b>,
    reject_center: bool,
}

impl EndGatewayWorld for Restricted<'_, '_> {
    fn write_gateway_block(&mut self, pos: [i32; 3], block: EndGatewayBlock) -> Result<bool> {
        if self.reject_center && pos == POSITION {
            Ok(false)
        } else {
            self.region.write_gateway_block(pos, block)
        }
    }

    fn configure_gateway_exit(&mut self, pos: [i32; 3], exit: [i32; 3], exact: bool) -> Result<()> {
        self.region.configure_gateway_exit(pos, exit, exact)
    }
}

fn assert_compound_matches(actual: &Tag, expected: &Tag, case: usize) -> Result<()> {
    let (Tag::Compound(actual), Tag::Compound(expected)) = (actual, expected) else {
        bail!("gateway NBT is not a compound");
    };
    assert_eq!(actual.len(), expected.len(), "case {case}: field count");
    for (name, expected) in expected {
        let actual = &actual
            .iter()
            .find(|(key, _)| key == name)
            .context("gateway NBT field is missing")?
            .1;
        assert!(
            actual.exact_eq(expected),
            "case {case}: {}",
            name.to_string_lossy()
        );
    }
    Ok(())
}

#[test]
fn configured_gateway_places_and_promotes_its_entity() -> Result<()> {
    struct EmptyPlacement;
    impl PlacementEnvironment for EmptyPlacement {
        fn min_y(&self) -> i32 {
            0
        }
        fn heightmap(&mut self, _: &str, _: i32, _: i32) -> Result<i32> {
            bail!("unexpected heightmap")
        }
        fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
            bail!("unexpected biome")
        }
    }
    let placement = PlacedFeature::decode(&serde_json::json!({
        "feature": {"type":"minecraft:end_gateway", "exact":true, "exit":[100,50,0]},
        "placement": []
    }))?;
    let feature =
        PlacedDecorationFeature::from_placement(&mut tests::Data, placement, &mut |_| {
            bail!("unexpected block state")
        })?;
    let (mut terrain, tags, motion) = setup(0);
    let mut region = terrain.decoration_region(&tags, &motion, BTreeSet::from([CENTER]))?;
    let mut random = DecorationRandom::new(42);
    assert!(region.place_placed(&feature, &mut random, POSITION, 0, 16, &mut EmptyPlacement)?);
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    region.finish()?;
    assert!(matches!(
        terrain.generated_monster_entities.get(&POSITION),
        Some(Some(super::super::GeneratedMonsterRoomEntity::Gateway {
            exit: Some([100, 50, 0]),
            exact: true,
            ..
        }))
    ));
    Ok(())
}

#[test]
fn gateway_rejects_unknown_sources_and_converted_chunks_transactionally() {
    for converted in [false, true] {
        let (mut terrain, tags, motion) = setup(0);
        if converted {
            terrain.converted_feature_chunks = Arc::new(BTreeSet::from([CENTER]));
        } else {
            let world = Arc::make_mut(&mut terrain.world);
            let chest = world.intern_state(state("chest"));
            // The final iteration fails after the gateway and its NBT were staged.
            world.set_block_id(9, 10, 9, chest).unwrap();
        }
        let before = terrain.snapshot();
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([CENTER]))
            .unwrap();
        let feature = EndGatewayFeature {
            exit: Some([100, 50, 0]),
            exact: true,
        };
        assert!(feature.place(&mut region, POSITION).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        assert!(terrain.generated_monster_entities.is_empty());
    }
}

#[test]
fn gateway_rejects_inconsistent_entity_order_transactionally() {
    for mode in [2, 3] {
        let (mut terrain, tags, motion) = setup(mode);
        if mode == 2 {
            Arc::make_mut(terrain.generated_pending_order.get_mut(&CENTER).unwrap())
                .remove(POSITION);
        } else {
            Arc::make_mut(terrain.generated_entity_order.get_mut(&CENTER).unwrap())
                .remove(POSITION);
        }
        let before = terrain.snapshot();
        let entities = Arc::clone(&terrain.generated_monster_entities);
        let mut region = terrain
            .decoration_region(&tags, &motion, BTreeSet::from([CENTER]))
            .unwrap();
        let feature = EndGatewayFeature {
            exit: Some([100, 50, 0]),
            exact: true,
        };
        assert!(feature.place(&mut region, POSITION).is_err());
        assert!(region.finish().is_err());
        assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
        assert!(Arc::ptr_eq(&entities, &terrain.generated_monster_entities));
    }
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn gateway_protochunk_and_block_entity_data_match_java() -> Result<()> {
    use std::{path::PathBuf, process::Command};

    #[derive(Default)]
    struct Case {
        index: usize,
        mode: usize,
        exit: bool,
        exact: bool,
        placed: bool,
        next: i64,
        pending: bool,
        live: bool,
        saved: bool,
        marks: usize,
        stale: bool,
        blocks: Vec<([i32; 3], String)>,
    }

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let cp = std::env::join_paths(paths)?;
    let source = temp.path().join("EndGatewayRegionOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/EndGatewayRegionOracle.java"),
    )?;
    let compilation = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source)
        .output()?;
    ensure!(
        compilation.status.success(),
        "Java compilation: {}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("EndGatewayRegionOracle")
        .arg(temp.path())
        .output()?;
    ensure!(
        output.status.success(),
        "Java gateway oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            [
                "C",
                index,
                mode,
                exit,
                exact,
                placed,
                next,
                pending,
                live,
                saved,
                marks,
                stale,
            ] => cases.push(Case {
                index: index.parse()?,
                mode: mode.parse()?,
                exit: exit.parse()?,
                exact: exact.parse()?,
                placed: placed.parse()?,
                next: next.parse()?,
                pending: pending.parse()?,
                live: live.parse()?,
                saved: saved.parse()?,
                marks: marks.parse()?,
                stale: stale.parse()?,
                ..Case::default()
            }),
            ["B", x, y, z, name] => cases
                .last_mut()
                .context("block before case")?
                .blocks
                .push(([x.parse()?, y.parse()?, z.parse()?], (*name).to_owned())),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 24);
    for case in cases {
        assert_eq!(case.blocks.len(), 45);
        let (mut terrain, tags, motion) = setup(case.mode);
        let mut region = terrain.decoration_region(&tags, &motion, BTreeSet::from([CENTER]))?;
        let feature = EndGatewayFeature {
            exit: case.exit.then_some([100, 50, 0]),
            exact: case.exact,
        };
        assert_eq!(
            feature.place(
                &mut Restricted {
                    region: &mut region,
                    reject_center: case.mode == 1 || case.mode == 2,
                },
                POSITION
            )?,
            case.placed,
            "case {}",
            case.index
        );
        assert_eq!(
            DecorationRandom::new(42).next_long(),
            case.next,
            "case {}",
            case.index
        );
        region.finish()?;
        let snapshot = terrain.snapshot();
        for (pos, name) in &case.blocks {
            assert_eq!(
                &snapshot
                    .block(pos[0], pos[1], pos[2])
                    .context("block missing")?
                    .name,
                name,
                "case {}, block {pos:?}",
                case.index
            );
        }
        assert_eq!(
            terrain
                .feature_postprocessing
                .values()
                .map(|marks| marks.sections().iter().map(Vec::len).sum::<usize>())
                .sum::<usize>(),
            case.marks
        );
        assert_eq!(
            terrain.generated_monster_entities.contains_key(&[7, 6, 7]),
            case.stale
        );
        let record = terrain
            .generated_monster_entities
            .get(&POSITION)
            .and_then(Option::as_ref);
        assert_eq!(
            matches!(
                record,
                Some(super::super::GeneratedMonsterRoomEntity::PendingGateway { .. })
            ),
            case.pending
        );
        assert_eq!(
            matches!(
                record,
                Some(super::super::GeneratedMonsterRoomEntity::Gateway { .. })
            ),
            case.live
        );
        let data = terrain.generated_block_entity_data_with(CENTER, |block| {
            Some(block.name == "minecraft:end_gateway")
        })?;
        let Tag::List { values, .. } = data else {
            bail!("block entity data is not a list")
        };
        assert_eq!(values.len(), usize::from(case.saved), "case {}", case.index);
        if case.saved {
            let java = native_persistence::nbt::read(&std::fs::read(
                temp.path().join(format!("{}.nbt", case.index)),
            )?)?;
            assert_compound_matches(&values[0], &java.value, case.index)?;
        }
    }
    Ok(())
}
