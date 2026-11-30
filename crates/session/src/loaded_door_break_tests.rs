use super::{tests::session, *};
use crate::inventory::{ItemStack, PlayerSlot};
use native_persistence::nbt::Tag;
use native_resources::{loot::BlockLootTables, packs::ResourceProvider};

struct Loot {
    unsupported: bool,
}

impl ResourceProvider for Loot {
    fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(name) = path
            .rsplit('/')
            .next()
            .and_then(|s| s.strip_suffix(".json"))
        else {
            return Ok(None);
        };
        let id = format!("minecraft:{name}");
        if crate::door_placement::item_kind(&id) != Some(crate::door_placement::DoorItem::Door) {
            return Ok(None);
        }
        if self.unsupported {
            return Ok(Some(br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stick","condition":{"type":"minecraft:location_check","predicate":{}}}]}]}"#.to_vec()));
        }
        let table = serde_json::json!({
            "type": "minecraft:block",
            "pools": [
                {"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:diamond",
                    "condition": {"type": "minecraft:match_block", "blocks": id, "state": {"half": "lower"}}}]},
                {"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:stick",
                    "condition": {"type": "minecraft:match_block", "blocks": id, "state": {"half": "upper"}}}]},
                {"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:emerald",
                    "condition": {"type": "minecraft:entity_properties", "entity": "this", "predicate": {}}}]}
            ]
        });
        Ok(Some(serde_json::to_vec(&table)?))
    }
}

fn door(name: &str, half: &str) -> BlockState {
    state(
        name,
        &[
            ("facing", "north"),
            ("half", half),
            ("hinge", "left"),
            ("open", "false"),
            ("powered", "false"),
        ],
    )
}

fn setup(name: &str, loot: Arc<BlockLootTables>) -> (LoadedSession, IVec3) {
    let mut session = session();
    session.set_block_loot(loot);
    session.set_vanilla_block_ids(Arc::new(BTreeSet::from([
        "minecraft:air".into(),
        "minecraft:stone".into(),
        name.into(),
    ])));
    let lower = IVec3::new(8, 5, 8);
    let lower_id = session.intern_block(door(name, "lower"));
    let upper_id = session.intern_block(door(name, "upper"));
    assert!(session.set_with_notify(lower + IVec3::NEG_Y, session.states[3], false));
    assert!(session.set_with_notify(lower, lower_id, false));
    assert!(session.set_with_notify(lower + IVec3::Y, upper_id, false));
    (session, lower)
}

fn break_scenario(session: &mut LoadedSession, lower: IVec3, scenario: u64) {
    if scenario == 4 {
        assert!(session.set(lower + IVec3::NEG_Y, session.states[0]));
    } else {
        if scenario >= 2 {
            session.set_game_mode(GameMode::Creative);
        }
        let clicked = lower
            + if scenario % 2 == 1 {
                IVec3::Y
            } else {
                IVec3::ZERO
            };
        session.finish_breaking(session.origin + clicked);
    }
}

fn assert_air(session: &LoadedSession, lower: IVec3) {
    for pos in [lower, lower + IVec3::Y] {
        assert!(
            matches!(cell(&session.world, session.origin, session.bounds, pos,
            session.states[0]), Cell::State(id) if id == session.states[0])
        );
    }
    assert!(!session.unresolved_door_shape);
    assert!(!session.unresolved_door_power);
}

#[test]
fn door_break_preserves_pair_loot_order_and_player_context() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false }).unwrap());
    for name in [
        "minecraft:oak_door",
        "minecraft:iron_door",
        "minecraft:copper_door",
    ] {
        for scenario in 0..5 {
            let (mut session, lower) = setup(name, Arc::clone(&loot));
            break_scenario(&mut session, lower, scenario);
            assert_air(&session, lower);
            let drops: Vec<_> = session
                .dropped_items
                .snapshot()
                .iter()
                .map(|drop| drop.stack.id().to_owned())
                .collect();
            let expected = match scenario {
                0 => vec!["minecraft:stick", "minecraft:diamond", "minecraft:emerald"],
                1 => vec!["minecraft:diamond", "minecraft:stick", "minecraft:emerald"],
                2 | 3 => vec!["minecraft:stick"],
                _ => vec!["minecraft:diamond", "minecraft:stick"],
            };
            assert_eq!(drops, expected, "{name} scenario={scenario}");
            assert_eq!(
                session.vitals.exhaustion,
                if scenario < 2 { 0.005 } else { 0.0 },
                "{name} scenario={scenario}"
            );
        }
    }
}

#[test]
fn door_cascade_refuses_unsupported_loot_before_any_world_change() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: true }).unwrap());
    for scenario in 0..5 {
        let (mut session, lower) = setup("minecraft:oak_door", Arc::clone(&loot));
        if scenario == 4 {
            assert!(!session.set(lower + IVec3::NEG_Y, session.states[0]));
        } else {
            break_scenario(&mut session, lower, scenario);
        }
        for (pos, half) in [(lower, "lower"), (lower + IVec3::Y, "upper")] {
            let absolute = session.origin + pos;
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap(),
                &door("minecraft:oak_door", half)
            );
        }
        assert!(session.dropped_items.snapshot().is_empty());
        assert_eq!(session.vitals.exhaustion, 0.0);
        assert!(!session.unresolved_door_shape);
    }
}

#[test]
fn mismatched_door_halves_keep_java_creative_drop_behavior() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false }).unwrap());
    for creative in [false, true] {
        let (mut session, lower) = setup("minecraft:oak_door", Arc::clone(&loot));
        let upper = session.intern_block(door("minecraft:iron_door", "upper"));
        assert!(session.set_with_notify(lower + IVec3::Y, upper, false));
        if creative {
            session.set_game_mode(GameMode::Creative);
        }
        session.finish_breaking(session.origin + lower + IVec3::Y);
        assert_air(&session, lower);
        let drops: Vec<_> = session
            .dropped_items
            .snapshot()
            .iter()
            .map(|drop| drop.stack.id().to_owned())
            .collect();
        assert_eq!(
            drops,
            if creative {
                vec!["minecraft:diamond"]
            } else {
                vec!["minecraft:diamond", "minecraft:stick", "minecraft:emerald"]
            }
        );
    }
}

#[test]
fn door_break_waits_when_a_dependent_ladder_cannot_be_dropped() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false }).unwrap());
    for scenario in 0..5 {
        let (mut session, lower) = setup("minecraft:oak_door", Arc::clone(&loot));
        let ladder_pos = lower + IVec3::Y + IVec3::X;
        let ladder = session.intern_block(state(
            "minecraft:ladder",
            &[("facing", "east"), ("waterlogged", "false")],
        ));
        assert!(session.set_with_notify(ladder_pos, ladder, false));
        if scenario == 4 {
            assert!(!session.set(lower + IVec3::NEG_Y, session.states[0]));
        } else {
            break_scenario(&mut session, lower, scenario);
        }
        for (pos, half) in [(lower, "lower"), (lower + IVec3::Y, "upper")] {
            let absolute = session.origin + pos;
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap(),
                &door("minecraft:oak_door", half),
                "scenario={scenario}"
            );
        }
        assert!(
            matches!(cell(&session.world, session.origin, session.bounds, ladder_pos,
            session.states[0]), Cell::State(id) if id == ladder)
        );
        assert!(session.dropped_items.snapshot().is_empty());
        assert!(!session.unresolved_door_shape);
    }
}

#[test]
fn door_support_change_waits_for_unknown_support_shape() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false }).unwrap());
    let (mut session, lower) = setup("minecraft:oak_door", loot);
    let support = lower + IVec3::NEG_Y;
    let unknown = session.intern_block(state("example:unknown_support", &[]));
    assert!(!session.set(support, unknown));
    assert!(
        matches!(cell(&session.world, session.origin, session.bounds, support,
        session.states[0]), Cell::State(id) if id == session.states[3])
    );
    assert!(session.dropped_items.snapshot().is_empty());
    assert!(!session.unresolved_door_shape);
}

#[test]
fn held_door_mining_respects_material_and_fixed_ticks() {
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false }).unwrap());
    for split_frames in [false, true] {
        let mut session = session();
        session.set_block_loot(Arc::clone(&loot));
        session.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:oak_door".into(),
        ])));
        let tool =
            ItemStack::new("minecraft:iron_axe".into(), 1, 1, Tag::Compound(vec![])).unwrap();
        assert!(Arc::make_mut(&mut session.inventory).set_slot(PlayerSlot::Storage(0), Some(tool)));
        let lower = IVec3::new(8, 1, 6);
        let low = session.intern_block(door("minecraft:oak_door", "lower"));
        let high = session.intern_block(door("minecraft:oak_door", "upper"));
        assert!(session.set_with_notify(lower, low, false));
        assert!(session.set_with_notify(lower + IVec3::Y, high, false));
        session.update(TICK * 3);
        assert!(session.player.on_ground);
        session.submit_command(PlayerCommand::Break);
        for tick in 1..=15 {
            if split_frames {
                session.update(TICK / 2);
                session.update(TICK / 2);
            } else {
                session.update(TICK);
            }
            let absolute = session.origin + lower;
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap()
                    .name,
                if tick == 15 {
                    "minecraft:air"
                } else {
                    "minecraft:oak_door"
                },
                "tick={tick} split={split_frames}"
            );
        }
        assert_air(&session, lower);
        assert_eq!(
            session
                .inventory
                .slot(PlayerSlot::Storage(0))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            Some(&Tag::Int(1))
        );
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn door_break_sequences_match_java_callbacks() -> anyhow::Result<()> {
    use std::{path::PathBuf, process::Command};
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    anyhow::ensure!(metadata["id"] == "26.3", "wrong Minecraft version");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in metadata["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let source = temp.path().join("DoorBreakOracle.java");
    let output = temp.path().join("break.json");
    std::fs::write(&source, include_str!("../tests/java/DoorBreakOracle.java"))?;
    for command in [
        Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source),
        Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("DoorBreakOracle")
            .arg(&output),
    ] {
        let result = command.output()?;
        anyhow::ensure!(
            result.status.success(),
            "Java door oracle failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(rows.len(), 132);
    let loot = Arc::new(BlockLootTables::load(&mut Loot { unsupported: false })?);
    for row in rows {
        let name = row["id"].as_str().unwrap();
        let scenario = row["scenario"].as_u64().unwrap();
        let (mut session, lower) = setup(name, Arc::clone(&loot));
        if scenario == 5 {
            let other = if name == "minecraft:iron_door" {
                "minecraft:oak_door"
            } else {
                "minecraft:iron_door"
            };
            let upper = session.intern_block(door(other, "upper"));
            assert!(session.set_with_notify(lower + IVec3::Y, upper, false));
        }
        break_scenario(&mut session, lower, scenario);
        assert_air(&session, lower);
        assert_eq!(row["lower_air"], true, "{row}");
        assert_eq!(row["upper_air"], true, "{row}");
        let item = |half: &str| {
            if half == "lower" {
                "minecraft:diamond"
            } else {
                "minecraft:stick"
            }
        };
        let mut expected: Vec<&str> = row["automatic_loot"]
            .as_array()
            .unwrap()
            .iter()
            .map(|half| item(half.as_str().unwrap()))
            .collect();
        if let Some(half) = row["player_loot"].as_str() {
            expected.push(item(half));
            expected.push("minecraft:emerald");
        }
        let actual: Vec<_> = session
            .dropped_items
            .snapshot()
            .iter()
            .map(|drop| drop.stack.id().to_owned())
            .collect();
        assert_eq!(actual, expected, "{row}");
    }
    Ok(())
}

#[test]
#[ignore = "requires the locally installed Minecraft 26.3 assets"]
fn door_break_uses_all_vanilla_loot_tables() {
    use native_resources::packs::ResourceStack;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game).unwrap();
    let loot = Arc::new(BlockLootTables::load(&mut resources).unwrap());
    let mut names: BTreeSet<String> = native_core::wood::Planks::ALL
        .into_iter()
        .map(|wood| wood.id().replace("_planks", "_door"))
        .collect();
    names.extend(
        [
            "minecraft:iron_door",
            "minecraft:copper_door",
            "minecraft:exposed_copper_door",
            "minecraft:weathered_copper_door",
            "minecraft:oxidized_copper_door",
            "minecraft:waxed_copper_door",
            "minecraft:waxed_exposed_copper_door",
            "minecraft:waxed_weathered_copper_door",
            "minecraft:waxed_oxidized_copper_door",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    assert_eq!(names.len(), 22);
    for name in names {
        for scenario in 0..5 {
            let (mut session, lower) = setup(&name, Arc::clone(&loot));
            session
                .set_random_sequences(
                    0,
                    native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                )
                .unwrap();
            break_scenario(&mut session, lower, scenario);
            assert_air(&session, lower);
            let drops = session.dropped_items.snapshot();
            assert_eq!(
                drops.len(),
                usize::from(scenario < 2 || scenario == 4),
                "{name} scenario={scenario}"
            );
            if let Some(drop) = drops.first() {
                assert_eq!(drop.stack.id(), name, "scenario={scenario}");
                assert_eq!(drop.stack.count(), 1);
            }
        }
    }
}
