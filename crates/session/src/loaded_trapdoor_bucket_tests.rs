use super::{
    tests::{bucket_environment, session, splash_test_session},
    *,
};
use crate::inventory::{ItemStack, PlayerSlot};
use native_persistence::nbt::Tag;

fn trapdoor(
    name: &str,
    facing: &str,
    half: &str,
    open: bool,
    powered: bool,
    wet: bool,
) -> BlockState {
    state(
        name,
        &[
            ("facing", facing),
            ("half", half),
            ("open", if open { "true" } else { "false" }),
            ("powered", if powered { "true" } else { "false" }),
            ("waterlogged", if wet { "true" } else { "false" }),
        ],
    )
}

fn aim_at(session: &mut LoadedSession, block: &BlockState) -> IVec3 {
    let pos = IVec3::new(8, 2, 6);
    let open = block.properties["open"] == "true";
    let x = if open {
        match block.properties["facing"].as_str() {
            "east" => 8.05,
            "west" => 8.95,
            _ => 8.5,
        }
    } else {
        8.5
    };
    let eye_y = if open {
        2.5
    } else if block.properties["half"] == "bottom" {
        2.1
    } else {
        2.9
    };
    session.player.position = Vec3::new(x, eye_y - session.player.pose.eye_height(), 8.5);
    session.motion.position = session.player.position.as_dvec3();
    session.player.yaw = 0.0;
    session.player.pitch = 0.0;
    if block.properties["powered"] == "true" {
        let power = session.intern_block(state("minecraft:redstone_block", &[]));
        assert!(session.set_with_notify(pos + IVec3::X, power, false));
    }
    let id = session.intern_block(block.clone());
    assert!(session.set_with_notify(pos, id, false));
    pos
}

fn equip(session: &mut LoadedSession, hand: PlayerSlot, item: &str, max_count: u32) {
    let mut inventory = PlayerInventory::default();
    assert!(inventory.set_slot(
        hand,
        ItemStack::new(item.into(), 1, max_count, Tag::Compound(vec![]))
    ));
    session.set_player_inventory(inventory);
}

#[test]
fn buckets_fill_and_drain_trapdoors_in_both_hands_and_modes() {
    for name in [
        "minecraft:oak_trapdoor",
        "minecraft:iron_trapdoor",
        "minecraft:copper_trapdoor",
    ] {
        for wet in [false, true] {
            for hand in [PlayerSlot::Storage(0), PlayerSlot::Offhand] {
                for mode in [GameMode::Survival, GameMode::Creative] {
                    let mut session = session();
                    session.set_game_mode(mode);
                    session.set_water_evaporation_environment(bucket_environment(false));
                    let block = trapdoor(name, "north", "bottom", true, false, wet);
                    let pos = aim_at(&mut session, &block);
                    equip(&mut session, hand, "minecraft:water_bucket", 1);
                    assert!(
                        session.try_empty_bucket(hand),
                        "{name} wet={wet} {hand:?} {mode:?}"
                    );
                    let absolute = session.origin + pos;
                    let after = session
                        .world
                        .block(absolute.x, absolute.y, absolute.z)
                        .unwrap();
                    let mut expected = block.clone();
                    expected
                        .properties
                        .insert("waterlogged".into(), "true".into());
                    assert_eq!(after, &expected);
                    assert_eq!(
                        session.inventory.slot(hand).unwrap().id(),
                        if mode == GameMode::Creative {
                            "minecraft:water_bucket"
                        } else {
                            "minecraft:bucket"
                        }
                    );
                    assert_eq!(
                        session.take_bucket_sounds()[0].kind,
                        BucketSoundKind::EmptyWater
                    );
                    assert_eq!(
                        session.fluid_pending.iter().any(|tick| tick.x == absolute.x
                            && tick.y == absolute.y
                            && tick.z == absolute.z
                            && tick.kind == FluidKind::Water),
                        !wet
                    );

                    equip(&mut session, hand, "minecraft:bucket", 16);
                    assert!(session.try_fill_bucket(hand));
                    let after = session
                        .world
                        .block(absolute.x, absolute.y, absolute.z)
                        .unwrap();
                    expected
                        .properties
                        .insert("waterlogged".into(), "false".into());
                    assert_eq!(after, &expected);
                    assert_eq!(
                        session.take_bucket_sounds()[0].kind,
                        BucketSoundKind::FillWater
                    );
                    if mode == GameMode::Creative {
                        assert_eq!(
                            session.inventory.slot(hand).unwrap().id(),
                            "minecraft:bucket"
                        );
                        assert!((0..36).any(|index| {
                            session
                                .inventory
                                .slot(PlayerSlot::Storage(index))
                                .is_some_and(|item| item.id() == "minecraft:water_bucket")
                        }));
                    } else {
                        assert_eq!(
                            session.inventory.slot(hand).unwrap().id(),
                            "minecraft:water_bucket"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn trapdoor_bucket_input_respects_hand_sneaking_and_iron_interaction() {
    for name in [
        "minecraft:oak_trapdoor",
        "minecraft:copper_trapdoor",
        "minecraft:iron_trapdoor",
    ] {
        for sneak in [false, true] {
            for hand in [PlayerSlot::Storage(0), PlayerSlot::Offhand] {
                for filling in [false, true] {
                    let mut session = session();
                    session.set_random_tick_speed(0);
                    session.set_water_evaporation_environment(bucket_environment(false));
                    let block = trapdoor(name, "north", "bottom", true, false, filling);
                    let pos = aim_at(&mut session, &block);
                    equip(
                        &mut session,
                        hand,
                        if filling {
                            "minecraft:bucket"
                        } else {
                            "minecraft:water_bucket"
                        },
                        if filling { 16 } else { 1 },
                    );
                    session.submit_command(PlayerCommand::Sneak(sneak));
                    session.submit_command(PlayerCommand::Place);
                    session.update(TICK);
                    let absolute = session.origin + pos;
                    let after = session
                        .world
                        .block(absolute.x, absolute.y, absolute.z)
                        .unwrap();
                    let opens_by_hand = !sneak && name != "minecraft:iron_trapdoor";
                    assert_eq!(
                        after.properties["open"] == "false",
                        opens_by_hand,
                        "{name} sneak={sneak} hand={hand:?} filling={filling}"
                    );
                    let wet_after = if opens_by_hand {
                        filling
                    } else if filling {
                        false
                    } else {
                        !sneak
                    };
                    assert_eq!(
                        after.properties["waterlogged"] == "true",
                        wet_after,
                        "{name} sneak={sneak} hand={hand:?} filling={filling}"
                    );
                    let adjacent = absolute + IVec3::Z;
                    assert_eq!(
                        session
                            .world
                            .block(adjacent.x, adjacent.y, adjacent.z)
                            .unwrap()
                            .name,
                        if !filling && sneak {
                            "minecraft:water"
                        } else {
                            "minecraft:air"
                        }
                    );
                    let expected_item = if opens_by_hand {
                        if filling {
                            "minecraft:bucket"
                        } else {
                            "minecraft:water_bucket"
                        }
                    } else if filling {
                        "minecraft:water_bucket"
                    } else {
                        "minecraft:bucket"
                    };
                    assert_eq!(
                        session.inventory.slot(hand).unwrap().id(),
                        expected_item,
                        "{name} sneak={sneak} hand={hand:?} filling={filling}"
                    );
                    assert_eq!(session.take_door_sounds().len(), usize::from(opens_by_hand));
                    assert_eq!(
                        session.take_bucket_sounds().len(),
                        usize::from(!opens_by_hand)
                    );
                }
            }
        }
    }
}

#[test]
fn water_bucket_waterlogs_trapdoor_via_adjacent_block() {
    for name in [
        "minecraft:oak_trapdoor",
        "minecraft:copper_trapdoor",
        "minecraft:iron_trapdoor",
    ] {
        for sneak in [false, true] {
            for hand in [PlayerSlot::Storage(0), PlayerSlot::Offhand] {
                for mode in [GameMode::Survival, GameMode::Creative] {
                    let mut session = session();
                    session.set_game_mode(mode);
                    session.set_random_tick_speed(0);
                    session.set_water_evaporation_environment(bucket_environment(false));
                    let clicked = IVec3::new(8, 2, 6);
                    let target = clicked + IVec3::Z;
                    let initial = trapdoor(name, "north", "bottom", false, false, false);
                    let id = session.intern_block(initial.clone());
                    assert!(session.set_with_notify(target, id, false));
                    assert_eq!(session.ray_hit().unwrap().position, clicked);
                    equip(&mut session, hand, "minecraft:water_bucket", 1);
                    session.submit_command(PlayerCommand::Sneak(sneak));
                    session.submit_command(PlayerCommand::Place);
                    session.update(TICK);
                    let absolute = session.origin + target;
                    let mut expected = initial;
                    expected
                        .properties
                        .insert("waterlogged".into(), "true".into());
                    assert_eq!(
                        session
                            .world
                            .block(absolute.x, absolute.y, absolute.z)
                            .unwrap(),
                        &expected,
                        "{name} sneak={sneak} hand={hand:?} mode={mode:?}"
                    );
                    assert_eq!(
                        session.inventory.slot(hand).unwrap().id(),
                        if mode == GameMode::Creative {
                            "minecraft:water_bucket"
                        } else {
                            "minecraft:bucket"
                        }
                    );
                    assert_eq!(
                        session.take_bucket_sounds()[0].kind,
                        BucketSoundKind::EmptyWater
                    );
                    assert!(session.fluid_pending.iter().any(|tick| tick.x == absolute.x
                        && tick.y == absolute.y
                        && tick.z == absolute.z
                        && tick.kind == FluidKind::Water));
                }
            }
        }
    }
}

#[test]
fn bucket_events_reach_sculk_with_player_context_and_respect_sneaking() {
    use native_resources::packs::ResourceProvider;
    struct Tags;
    impl ResourceProvider for Tags {
        fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data_stack(&mut self, path: &str) -> anyhow::Result<Vec<Vec<u8>>> {
            Ok(vec![if path.ends_with("dampens_vibrations.json") {
                br#"{"values":["minecraft:iron_trapdoor"]}"#.to_vec()
            } else {
                br#"{"values":[]}"#.to_vec()
            }])
        }
    }
    for filling in [false, true] {
        for sneak in [false, true] {
            for ignored in [false, true] {
                for evaporates in [false, true] {
                    if filling && evaporates {
                        continue;
                    }
                    let (mut session, sensor) =
                        splash_test_session(false, crate::sculk_sensor::Phase::Inactive, 0, false);
                    let ids = BTreeSet::from([
                        "minecraft:air".into(),
                        "minecraft:stone".into(),
                        "minecraft:water".into(),
                        "minecraft:iron_trapdoor".into(),
                        "minecraft:sculk_sensor".into(),
                    ]);
                    let blocks = native_resources::game_event_tags::VibrationBlockTags::load(
                        &mut Tags, &ids,
                    )
                    .unwrap();
                    let names = BTreeSet::from([
                        "minecraft:fluid_place".into(),
                        "minecraft:fluid_pickup".into(),
                    ]);
                    session.set_vibration_tags(
                        Arc::new(native_resources::game_event_tags::GameEventTags::new(
                            names.clone(),
                            if ignored { names } else { BTreeSet::new() },
                        )),
                        Arc::new(blocks),
                    );
                    session.set_water_evaporation_environment(bucket_environment(evaporates));
                    session.player_uuid = Some([1, 2, 3, 4]);
                    session.sneak = sneak;
                    let block = trapdoor(
                        "minecraft:iron_trapdoor",
                        "north",
                        "bottom",
                        true,
                        false,
                        filling,
                    );
                    let pos = aim_at(&mut session, &block);
                    equip(
                        &mut session,
                        PlayerSlot::Storage(0),
                        if filling {
                            "minecraft:bucket"
                        } else {
                            "minecraft:water_bucket"
                        },
                        if filling { 16 } else { 1 },
                    );
                    assert!(if filling {
                        session.try_fill_bucket(PlayerSlot::Storage(0))
                    } else {
                        session.try_empty_bucket(PlayerSlot::Storage(0))
                    });
                    let pending = session.sculk_listeners[&sensor.to_array()]
                        .vibration
                        .pending()
                        .map(|(_, event)| event);
                    let expected = !evaporates && !(sneak && ignored);
                    assert_eq!(
                        pending.is_some(),
                        expected,
                        "filling={filling} sneak={sneak} ignored={ignored} evaporates={evaporates}"
                    );
                    if let Some(event) = pending {
                        assert_eq!(
                            event.event,
                            if filling {
                                "minecraft:fluid_pickup"
                            } else {
                                "minecraft:fluid_place"
                            }
                        );
                        assert_eq!(event.source, session.player_uuid);
                        let target = if !filling && sneak {
                            pos + IVec3::Z
                        } else {
                            pos
                        };
                        assert_eq!(
                            event.position,
                            (session.origin + target).as_dvec3() + DVec3::splat(0.5)
                        );
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn trapdoor_bucket_actions_match_java_all_states() -> anyhow::Result<()> {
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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let source = temp.path().join("TrapdoorBucketOracle.java");
    let output = temp.path().join("bucket.json");
    std::fs::write(
        &source,
        include_str!("../tests/java/TrapdoorBucketOracle.java"),
    )?;
    for command in [
        Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source),
        Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("TrapdoorBucketOracle")
            .arg(&output),
    ] {
        let result = command.output()?;
        anyhow::ensure!(
            result.status.success(),
            "Java trapdoor bucket oracle failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(rows.len(), 7040);
    let environments = [bucket_environment(false), bucket_environment(true)];
    for row in rows {
        let block = BlockState {
            name: row["id"].as_str().unwrap().to_owned(),
            properties: row["before"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
                .collect(),
        };
        let expected = BlockState {
            name: block.name.clone(),
            properties: row["after"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
                .collect(),
        };
        let mut session = session();
        let pos = aim_at(&mut session, &block);
        assert_eq!(session.ray_hit().unwrap().position, pos, "{row}");
        let absolute = session.origin + pos;
        let wet = block.properties["waterlogged"] == "true";
        if row["kind"] == "pickup" {
            assert_eq!(bucket_waterloggable(&block), Some(true), "{row}");
            assert_eq!(row["can_water"], true, "{row}");
            assert_eq!(row["can_lava"], false, "{row}");
            equip(&mut session, PlayerSlot::Storage(0), "minecraft:bucket", 16);
            let success = session.try_fill_bucket(PlayerSlot::Storage(0));
            assert_eq!(success, row["water_bucket"].as_bool().unwrap(), "{row}");
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap(),
                &expected,
                "{row}"
            );
            assert_eq!(
                session.inventory.slot(PlayerSlot::Storage(0)).unwrap().id(),
                if wet {
                    "minecraft:water_bucket"
                } else {
                    "minecraft:bucket"
                },
                "{row}"
            );
            let sounds = session.take_bucket_sounds();
            assert_eq!(sounds.len(), usize::from(wet), "{row}");
            if let Some(sound) = sounds.first() {
                assert_eq!(
                    format!("minecraft:{}", sound.kind.event()),
                    row["sound"].as_str().unwrap(),
                    "{row}"
                );
                assert!(sound.kind.is_player_sound());
            }
        } else {
            let sneak = row["sneak"].as_bool().unwrap();
            let evaporates = row["evaporates"].as_bool().unwrap();
            session.sneak = sneak;
            session.set_water_evaporation_environment(Arc::clone(
                &environments[usize::from(evaporates)],
            ));
            session.level_random = native_core::random::LegacyRandom::new(123);
            equip(
                &mut session,
                PlayerSlot::Storage(0),
                "minecraft:water_bucket",
                1,
            );
            assert_eq!(
                session.try_empty_bucket(PlayerSlot::Storage(0)),
                row["success"].as_bool().unwrap(),
                "{row}"
            );
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap(),
                &expected,
                "{row}"
            );
            let adjacent = absolute + IVec3::Z;
            assert_eq!(
                session
                    .world
                    .block(adjacent.x, adjacent.y, adjacent.z)
                    .unwrap()
                    .name,
                row["adjacent"].as_str().unwrap(),
                "{row}"
            );
            assert_eq!(
                session.inventory.slot(PlayerSlot::Storage(0)).unwrap().id(),
                "minecraft:bucket",
                "{row}"
            );
            let sounds = session.take_bucket_sounds();
            assert_eq!(sounds.len(), 1, "{row}");
            let sound = sounds[0];
            assert_eq!(
                format!("minecraft:{}", sound.kind.event()),
                row["sound"].as_str().unwrap(),
                "{row}"
            );
            assert_eq!(
                sound.volume.to_bits(),
                row["volume_bits"].as_i64().unwrap() as i32 as u32,
                "{row}"
            );
            assert_eq!(
                sound.pitch.to_bits(),
                row["pitch_bits"].as_i64().unwrap() as i32 as u32,
                "{row}"
            );
            assert_eq!(
                sound.position,
                (absolute + IVec3::Z * row["sound_z"].as_i64().unwrap() as i32).as_dvec3()
                    + DVec3::splat(0.5),
                "{row}"
            );
            assert_eq!(
                session.level_random.next_int(),
                row["next_random"].as_i64().unwrap() as i32,
                "{row}"
            );
            let events = row["events"].as_array().unwrap();
            if evaporates {
                assert!(events.is_empty(), "{row}");
            } else {
                assert_eq!(
                    events[0],
                    format!("place:{}:player:none", row["sound_z"].as_i64().unwrap()),
                    "{row}"
                );
            }
            if !sneak && !evaporates {
                let scheduled = session.fluid_pending.iter().any(|tick| {
                    tick.x == absolute.x
                        && tick.y == absolute.y
                        && tick.z == absolute.z
                        && tick.kind == FluidKind::Water
                });
                assert_eq!(
                    scheduled,
                    !row["ticks"].as_array().unwrap().is_empty(),
                    "{row}"
                );
            }
        }
    }
    Ok(())
}
