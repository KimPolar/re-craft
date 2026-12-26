//! Connect world biome selection and current clocks to natural-spawn data.

use std::{collections::BTreeMap, path::PathBuf, process::Command, sync::Arc};

use anyhow::Result;
use glam::{IVec3, Vec3};
use native_core::{
    beardifier::{BoundingBox, TerrainAdjustment},
    random::LegacyRandom,
};
use native_persistence::{
    nbt::Tag,
    world::{DimensionId, SavedClock},
};
use native_resources::{
    entity_category::EntityCategory,
    natural_spawn_environment::NaturalSpawnEnvironmentRegistry,
    packs::{ResourceId, ResourceProvider, ResourceStack},
};
use native_session::{
    PlayerPose, PlayerState,
    loaded::{BuildBounds, LoadedSession},
    worldgen::saved_structure_starts::{RestoredStructurePiece, RestoredStructureStart},
};
use native_world::loaded::{BIOME_COUNT, Chunk, ChunkPos, Section, World};
use serde_json::{Value, json};

struct Data(BTreeMap<String, Value>);

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        self.0
            .get(path)
            .map(serde_json::to_vec)
            .transpose()
            .map_err(Into::into)
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        match folder {
            "worldgen/biome" => Ok(vec![ResourceId::parse("minecraft:plains")?]),
            "worldgen/structure" => Ok(vec![
                ResourceId::parse("example:piece")?,
                ResourceId::parse("example:full")?,
            ]),
            _ => anyhow::bail!("unexpected registry"),
        }
    }
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn loaded_world_uses_biome_and_current_clock_for_natural_spawns() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game)?;
    let categories = Arc::new(resources.vanilla_entity_category_registry()?);
    let layer = |mob: &str| {
        json!({"spawns_by_category":{"monster":[{"type":mob,"weight":1,"count":1}]},
               "spawn_costs":{}})
    };
    let mut data = Data(BTreeMap::from([
        (
            "data/minecraft/worldgen/biome/plains.json".into(),
            json!({"attributes":{"gameplay/natural_mob_spawns":{
                "spawns_by_category":{"creature":[{"type":"minecraft:pig","weight":1,"count":1}]},
                "spawn_costs":{}
            }}}),
        ),
        (
            "data/example/timeline/cycle.json".into(),
            json!({"clock":"example:clock","period_ticks":20,"tracks":{
                "gameplay/natural_mob_spawns":{"modifier":"overlay","keyframes":[
                    {"ticks":0,"value":layer("minecraft:zombie")},
                    {"ticks":10,"value":layer("minecraft:skeleton")}
                ]}
            }}),
        ),
        (
            "data/example/worldgen/structure/piece.json".into(),
            json!({"spawn_overrides":{"monster":{"bounding_box":"piece","spawns":[
                {"type":"minecraft:witch","weight":1,"count":1}
            ]}}}),
        ),
        (
            "data/example/worldgen/structure/full.json".into(),
            json!({"spawn_overrides":{"monster":{"bounding_box":"full","spawns":[]}}}),
        ),
    ]));
    let environment = Arc::new(NaturalSpawnEnvironmentRegistry::from_definition(
        &mut data,
        &json!({"timelines":["example:cycle"]}),
        categories,
    )?);

    let mut world = World::new("minecraft:overworld");
    let plains = world.intern_biome("minecraft:plains".into());
    world.set_biome_world_seed(Some(42));
    let chunk = ChunkPos { x: 0, z: 0 };
    world.chunks.insert(
        chunk,
        Arc::new(Chunk {
            position: chunk,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::from([(
                0,
                Arc::new(Section {
                    blocks: None,
                    biomes: Some(Box::new([plains; BIOME_COUNT])),
                    block_light: None,
                    sky_light: None,
                }),
            )]),
        }),
    );
    let player = PlayerState {
        position: Vec3::new(8.5, 1.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: false,
        pose: PlayerPose::Standing,
    };
    let mut session = LoadedSession::new(
        world,
        IVec3::ZERO,
        BuildBounds {
            min_y: 0,
            max_y: 16,
        },
        player,
    )
    .map_err(anyhow::Error::msg)?;
    let position = IVec3::new(8, 8, 8);
    assert!(session.natural_spawn_settings_at(position).is_err());
    session.set_natural_spawn_environment(Arc::clone(&environment))?;
    assert!(session.set_natural_spawn_environment(environment).is_err());
    assert!(session.natural_spawn_settings_at(position).is_err());

    let piece_id = ResourceId::parse("example:piece")?;
    let full_id = ResourceId::parse("example:full")?;
    let start = |min, max, adjustment| RestoredStructureStart::Present {
        chunk,
        references: 0,
        adjustment,
        pieces: vec![RestoredStructurePiece::BuriedTreasure(
            BoundingBox::new(min, max).unwrap(),
        )],
        original: Tag::Compound(vec![]),
    };
    let matching_piece = start([7, 7, 7], [9, 9, 9], TerrainAdjustment::None);
    let nearby_full = start([1, 1, 1], [2, 2, 2], TerrainAdjustment::Bury);
    let selected = session.natural_spawn_list_for_starts(
        position,
        EntityCategory::Monster,
        [(&piece_id, &matching_piece)],
    )?;
    assert_eq!(
        selected.choose(&mut LegacyRandom::new(42)).unwrap().0,
        ResourceId::parse("minecraft:witch")?
    );
    assert!(
        session
            .natural_spawn_list_for_starts(
                position,
                EntityCategory::Monster,
                [(&full_id, &nearby_full)],
            )?
            .is_empty()
    );
    assert!(
        session
            .natural_spawn_list_for_starts(
                position,
                EntityCategory::Monster,
                [(&piece_id, &matching_piece), (&full_id, &nearby_full)],
            )
            .is_err()
    );
    assert!(
        session
            .natural_spawn_list_for_starts(
                position,
                EntityCategory::Monster,
                [(&piece_id, &nearby_full)],
            )
            .is_err(),
        "a point outside the piece must fall back to the missing clock"
    );

    for (ticks, expected) in [(0, "zombie"), (10, "skeleton"), (20, "zombie")] {
        session.set_world_clocks(
            BTreeMap::from([(
                DimensionId::parse("example:clock")?,
                SavedClock {
                    total_ticks: ticks,
                    ..Default::default()
                },
            )]),
            true,
        );
        let settings = session.natural_spawn_settings_at(position)?;
        let choice = |category| {
            settings
                .category(category)
                .unwrap()
                .choose(&mut LegacyRandom::new(42))
                .unwrap()
                .0
        };
        assert_eq!(choice(EntityCategory::Creature), ResourceId::parse("pig")?);
        assert_eq!(
            choice(EntityCategory::Monster),
            ResourceId::parse(expected)?
        );
        assert_eq!(
            session
                .natural_spawn_list_for_starts(
                    position,
                    EntityCategory::Monster,
                    [(&piece_id, &nearby_full)],
                )?
                .choose(&mut LegacyRandom::new(42))
                .unwrap()
                .0,
            ResourceId::parse(expected)?
        );
    }
    assert!(
        session
            .natural_spawn_settings_at(IVec3::new(1000, 8, 8))
            .is_err()
    );

    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let points: Vec<_> = [4, 5, 6, 7, 9, 10, 11, 12]
        .into_iter()
        .flat_map(|x| {
            [4, 5, 6, 7, 9, 10, 11, 12].into_iter().flat_map(move |y| {
                [4, 5, 6, 7, 9, 10, 11, 12]
                    .into_iter()
                    .map(move |z| [x, y, z])
            })
        })
        .collect();
    let boxes = [([5, 5, 5], [6, 6, 6]), ([10, 10, 10], [11, 11, 11])];
    let mut cases = Vec::new();
    for (id, bounds, spawns) in [
        (
            &piece_id,
            "piece",
            json!([{"type":"minecraft:witch","weight":1,"count":1}]),
        ),
        (&full_id, "full", json!([])),
    ] {
        for (adjustment, name) in [
            (TerrainAdjustment::None, "none"),
            (TerrainAdjustment::Bury, "bury"),
        ] {
            for empty in [false, true] {
                let pieces: Vec<_> = if empty { vec![] } else { boxes.to_vec() };
                let start = RestoredStructureStart::Present {
                    chunk,
                    references: 0,
                    adjustment,
                    pieces: pieces
                        .iter()
                        .map(|&(min, max)| {
                            RestoredStructurePiece::BuriedTreasure(
                                BoundingBox::new(min, max).unwrap(),
                            )
                        })
                        .collect(),
                    original: Tag::Compound(vec![]),
                };
                let java_boxes: Vec<_> = pieces
                    .iter()
                    .map(|(min, max)| json!([min[0], min[1], min[2], max[0], max[1], max[2]]))
                    .collect();
                cases.push((
                    id,
                    start,
                    json!({
                        "override":{"bounding_box":bounds,"spawns":spawns},
                        "adjustment":name,"pieces":java_boxes,"points":points
                    }),
                ));
            }
        }
    }
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("StructureSpawnSelectionOracle.java");
    std::fs::write(
        &source,
        include_str!("java/StructureSpawnSelectionOracle.java"),
    )?;
    let run = |command: &mut Command| -> Result<()> {
        let output = command.output()?;
        anyhow::ensure!(
            output.status.success(),
            "Java structure spawn oracle failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source))?;
    let input = temp.path().join("cases.json");
    let output = temp.path().join("results.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&cases.iter().map(|(_, _, case)| case).collect::<Vec<_>>())?,
    )?;
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("StructureSpawnSelectionOracle")
        .arg(input)
        .arg(&output))?;
    let expected: Vec<Vec<Value>> = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(expected.len(), cases.len());
    for ((id, start, case), expected) in cases.iter().zip(expected) {
        let mut actual = Vec::new();
        for &point in &points {
            let list = session.natural_spawn_list_for_starts(
                IVec3::from_array(point),
                EntityCategory::Monster,
                [(*id, start)],
            )?;
            actual.push(match list.choose(&mut LegacyRandom::new(42)) {
                Some((entity, _)) => json!(format!("{}:{}", entity.namespace, entity.path)),
                None => Value::Null,
            });
        }
        assert_eq!(actual, expected, "structure selection case {case}");
    }
    eprintln!(
        "Compared {} structure-boundary selections with Java 26.3",
        cases.len() * points.len()
    );
    Ok(())
}
