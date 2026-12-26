use super::super::{LoadedSession, SavedPoiData};
use crate::{
    GameSession, TICK,
    inventory::{ItemStack, PlayerInventory, PlayerSlot},
};
use glam::IVec3;
use native_persistence::{
    nbt::{NamedTag, Tag, TagType},
    world::{SavedPoiChunk, TARGET_DATA_VERSION},
};
use native_resources::packs::{ResourceId, ResourceStack};
use native_world::loaded::{BlockState, ChunkPos};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Command,
    sync::Arc,
};

fn game_dir() -> PathBuf {
    std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft"))
}

fn block_ids(game: &std::path::Path) -> Arc<BTreeSet<String>> {
    ResourceStack::open(game)
        .unwrap()
        .vanilla_block_ids_shared()
        .unwrap()
}

fn poi_source(chunk: ChunkPos, target: IVec3, valid: bool, kind: Option<&str>) -> SavedPoiData {
    let records = kind
        .into_iter()
        .map(|kind| {
            Tag::Compound(vec![
                ("pos".into(), Tag::IntArray(target.to_array().to_vec())),
                ("type".into(), Tag::String(kind.into())),
                ("free_tickets".into(), Tag::Int(0)),
            ])
        })
        .collect::<Vec<_>>();
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            (
                "Sections".into(),
                Tag::Compound(vec![(
                    "0".into(),
                    Tag::Compound(vec![
                        ("Valid".into(), Tag::Byte(i8::from(valid))),
                        (
                            "Records".into(),
                            Tag::List {
                                element_type: if records.is_empty() {
                                    TagType::End
                                } else {
                                    TagType::Compound
                                },
                                values: records,
                            },
                        ),
                    ]),
                )]),
            ),
        ]),
    };
    SavedPoiData::Present(Arc::new(
        SavedPoiChunk::from_document(
            document,
            native_persistence::world::ChunkPos {
                x: chunk.x,
                z: chunk.z,
            },
        )
        .unwrap(),
    ))
}

fn set_original(session: &mut LoadedSession, chunk: ChunkPos, state: BlockState) {
    let id = session.intern_block(state);
    let world = Arc::make_mut(&mut session.world);
    let chunk = Arc::make_mut(world.chunks.get_mut(&chunk).unwrap());
    let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
    section.blocks.as_mut().unwrap()[8 + 6 * 16 + 2 * 256] = id;
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn refreshed_compass_poi_matches_java_for_registered_block_states() {
    let game = game_dir();
    let block_ids = block_ids(&game);
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths).unwrap();
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let source = temp.path().join("LoadedPoiCompassOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/LoadedPoiCompassOracle.java"),
    )
    .unwrap();
    let run = |command: &mut Command| {
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source));
    let output = temp.path().join("states.json");
    run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg("LoadedPoiCompassOracle")
        .arg(&output));
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert!(rows.len() > 10_000);
    let java_ids: BTreeSet<String> = rows
        .iter()
        .map(|row| row["name"].as_str().unwrap().into())
        .collect();
    assert_eq!(
        *block_ids, java_ids,
        "blockstate assets must match the Java block registry"
    );
    let mut session = super::super::tests::session();
    session.set_vanilla_block_ids(block_ids);
    let chunk = session.player_chunk().unwrap();
    let target = session.origin + IVec3::new(8, 2, 6);
    let sources = [None, Some("minecraft:lodestone"), Some("minecraft:meeting")]
        .map(|kind| poi_source(chunk, target, false, kind));
    let mut checked = 0;
    let mut unknown = BTreeMap::<String, usize>::new();
    for row in rows {
        let state = BlockState {
            name: row["name"].as_str().unwrap().into(),
            properties: serde_json::from_value(row["properties"].clone()).unwrap(),
        };
        // This exercise only looks up the state; avoid preparing unrelated
        // collision and rendering caches for every Java registry entry.
        let id = Arc::make_mut(&mut session.world).intern_state(state.clone());
        let world = Arc::make_mut(&mut session.world);
        let terrain = Arc::make_mut(world.chunks.get_mut(&chunk).unwrap());
        Arc::make_mut(terrain.sections.get_mut(&0).unwrap())
            .blocks
            .as_mut()
            .unwrap()[8 + 6 * 16 + 2 * 256] = id;
        for (index, source) in sources.iter().enumerate() {
            session.poi_chunks.insert(chunk, source.clone());
            let actual = session.known_lodestone_poi(target);
            if let Some(actual) = actual {
                assert_eq!(
                    actual,
                    row["expected"][index].as_bool().unwrap(),
                    "{state:?} prior={index}"
                );
                checked += 1;
            } else {
                *unknown.entry(state.name.clone()).or_default() += 1;
            }
        }
    }
    eprintln!("Compared {checked} recovered POI results; unresolved: {unknown:?}");
    assert!(checked > 30_000);
    assert!(
        unknown.is_empty(),
        "registered Java states should all be resolved"
    );
}

#[test]
#[ignore = "requires Minecraft 26.3"]
fn compass_tick_uses_refreshed_loaded_poi_without_losing_item_data() {
    let block_ids = block_ids(&game_dir());
    let cases = [
        (
            "minecraft:oak_stairs",
            vec![],
            false,
            Some("minecraft:lodestone"),
            Some(false),
        ),
        (
            "minecraft:white_bed",
            vec![("part", "head")],
            false,
            Some("minecraft:lodestone"),
            Some(true),
        ),
        (
            "minecraft:white_bed",
            vec![("part", "foot")],
            false,
            Some("minecraft:lodestone"),
            Some(false),
        ),
        (
            "minecraft:white_bed",
            vec![("part", "head"), ("future", "ignored")],
            false,
            Some("minecraft:lodestone"),
            Some(true),
        ),
        (
            "minecraft:stone",
            vec![],
            true,
            Some("minecraft:lodestone"),
            Some(true),
        ),
        (
            "example:unknown",
            vec![],
            false,
            Some("minecraft:lodestone"),
            None,
        ),
    ];
    for (name, props, valid, prior, poi) in cases {
        let mut session = super::super::tests::session();
        session.set_vanilla_block_ids(Arc::clone(&block_ids));
        let chunk = session.player_chunk().unwrap();
        let target = session.origin + IVec3::new(8, 2, 6);
        let properties = props
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        set_original(
            &mut session,
            chunk,
            BlockState {
                name: name.into(),
                properties,
            },
        );
        session
            .set_initial_poi_chunk(chunk, poi_source(chunk, target, valid, prior))
            .unwrap();
        assert_eq!(session.known_lodestone_poi(target), poi, "{name}");
        let tracker = crate::lodestone::Tracker::linked(
            ResourceId::parse("minecraft:overworld").unwrap(),
            target,
        );
        let components = Tag::Compound(vec![
            ("minecraft:lodestone_tracker".into(), tracker.to_nbt()),
            (
                "minecraft:custom_data".into(),
                Tag::Compound(vec![("kept".into(), Tag::Int(7))]),
            ),
        ]);
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(
            PlayerSlot::Storage(0),
            ItemStack::new("minecraft:compass".into(), 1, 64, components.clone()),
        );
        session.set_player_inventory(inventory);
        session.update(TICK);
        let item = session.inventory.slot(PlayerSlot::Storage(0)).unwrap();
        let tracker = item
            .components()
            .get("minecraft:lodestone_tracker")
            .and_then(crate::lodestone::Tracker::parse)
            .unwrap();
        assert_eq!(tracker.target.is_some(), poi != Some(false), "{name}");
        assert_eq!(
            item.components().get("minecraft:custom_data"),
            components.get("minecraft:custom_data")
        );
    }
}
