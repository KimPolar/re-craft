use super::{
    tests::{session, test_heightmap_tags},
    *,
};
use crate::inventory::{ItemStack, PlayerSlot};
use native_persistence::{
    nbt::{self, NamedTag, Tag, TagType},
    scoreboard::Scoreboard,
    statistics::{PlayerStatistics, StatisticType},
    world::{DimensionId, WorldReader},
};

fn scoreboard_fixture() -> NamedTag {
    let objective = |name: &str, criterion: &str| {
        Tag::Compound(vec![
            ("Name".into(), Tag::String(name.into())),
            ("CriteriaName".into(), Tag::String(criterion.into())),
            ("DisplayName".into(), Tag::String(name.into())),
        ])
    };
    NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            (
                "data".into(),
                Tag::Compound(vec![
                    (
                        "Objectives".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![
                                objective("used", "minecraft.used:minecraft.shield"),
                                objective("broken", "minecraft.broken:minecraft.shield"),
                                objective(
                                    "blocked",
                                    "minecraft.custom:minecraft.damage_blocked_by_shield",
                                ),
                            ],
                        },
                    ),
                    (
                        "PlayerScores".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![Tag::Compound(vec![
                                ("Name".into(), Tag::String("Alex".into())),
                                ("Objective".into(), Tag::String("used".into())),
                                ("Score".into(), Tag::Int(i32::MAX)),
                                ("Locked".into(), Tag::Byte(1)),
                            ])],
                        },
                    ),
                ]),
            ),
        ]),
    }
}

#[test]
fn statistics_restore_requires_current_player_and_unmodified_source() {
    let uuid = [1, 2, 3, 4];
    let mut session = session();
    assert!(
        session
            .restore_player_statistics(uuid, PlayerStatistics::read(None).unwrap())
            .is_err()
    );
    assert!(
        session
            .restore_scoreboard(uuid, Some("Alex".into()), Scoreboard::read(None).unwrap())
            .is_err()
    );
    session.set_player_uuid(Some(uuid));
    let mut modified_board = Scoreboard::read(Some(scoreboard_fixture())).unwrap();
    modified_board
        .award(Some("Alex"), &[(StatisticType::Used, "shield", 1)])
        .unwrap();
    assert!(
        session
            .restore_scoreboard(uuid, Some("Alex".into()), modified_board)
            .is_err()
    );
    assert!(
        session
            .restore_scoreboard(uuid, Some(String::new()), Scoreboard::read(None).unwrap())
            .is_err()
    );
    session
        .restore_scoreboard(uuid, Some("Alex".into()), Scoreboard::read(None).unwrap())
        .unwrap();
    assert!(
        session
            .restore_scoreboard(uuid, Some("Alex".into()), Scoreboard::read(None).unwrap())
            .is_err()
    );
    let mut modified = PlayerStatistics::read(None).unwrap();
    modified
        .increment(StatisticType::Custom, "jump", 1)
        .unwrap();
    assert!(session.restore_player_statistics(uuid, modified).is_err());
    session
        .restore_player_statistics(uuid, PlayerStatistics::read(None).unwrap())
        .unwrap();
    assert!(
        session
            .restore_player_statistics(uuid, PlayerStatistics::read(None).unwrap())
            .is_err()
    );
}

#[test]
fn shield_hits_update_statistics_but_still_block_partial_saves() {
    for damage in [0, 335] {
        let mut session = session();
        let uuid = [1, 2, 3, 4];
        session.set_player_uuid(Some(uuid));
        let source = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":7},"minecraft:broken":{"minecraft:shield":2},"minecraft:custom":{"minecraft:damage_blocked_by_shield":9}}}"#;
        session
            .restore_player_statistics(uuid, PlayerStatistics::read(Some(source)).unwrap())
            .unwrap();
        session
            .restore_scoreboard(
                uuid,
                Some("Alex".into()),
                Scoreboard::read(Some(scoreboard_fixture())).unwrap(),
            )
            .unwrap();
        let hand = PlayerSlot::Offhand;
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(
            hand,
            ItemStack::new(
                "minecraft:shield".into(),
                1,
                1,
                Tag::Compound(vec![("minecraft:damage".into(), Tag::Int(damage))]),
            ),
        );
        session.set_player_inventory(inventory);
        assert!(session.item_use.start_hand(
            &mut session.inventory,
            hand,
            &mut session.vitals,
            GameMode::Survival
        ));
        for _ in 0..5 {
            session.item_use.tick(
                &mut session.inventory,
                &mut session.vitals,
                GameMode::Survival,
            );
        }
        session.player.yaw = std::f32::consts::PI;
        let position = session.origin.as_dvec3() + session.motion.position + DVec3::Z;
        let first = session
            .apply_player_damage_at(
                4.0,
                "minecraft:mob_attack",
                DeathCause::FallingStalactite,
                Some(position),
            )
            .unwrap();
        assert!(first.shield_used && first.fresh_hit);
        if damage == 0 {
            let second = session
                .apply_player_damage_at(
                    4.0,
                    "minecraft:mob_attack",
                    DeathCause::FallingStalactite,
                    Some(position),
                )
                .unwrap();
            assert!(second.shield_used && !second.accepted && !second.fresh_hit);
        }
        let statistics = &session.player_statistics.as_ref().unwrap().data;
        assert_eq!(
            statistics.value(StatisticType::Used, "shield").unwrap(),
            if damage == 0 { 9 } else { 8 }
        );
        assert_eq!(
            statistics.value(StatisticType::Broken, "shield").unwrap(),
            if damage == 0 { 2 } else { 3 }
        );
        assert_eq!(
            statistics
                .value(StatisticType::Custom, "damage_blocked_by_shield")
                .unwrap(),
            49
        );
        let scoreboard = &session.scoreboard.as_ref().unwrap().data;
        assert_eq!(
            scoreboard.score("Alex", "used"),
            Some(if damage == 0 { i32::MIN + 1 } else { i32::MIN })
        );
        assert_eq!(
            scoreboard.score("Alex", "broken"),
            if damage == 0 { None } else { Some(1) }
        );
        assert_eq!(scoreboard.score("Alex", "blocked"), Some(40));
        assert_eq!(scoreboard.score("Steve", "used"), None);
        assert!(session.unresolved_player_damage);
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("DataVersion".into(), Tag::Int(5023))]),
        };
        assert!(session.draft_player_state(&player).is_err());
    }
}

#[test]
fn unsupported_shield_statistics_are_reported_once_without_stopping_damage() {
    let mut session = session();
    let uuid = [1, 2, 3, 4];
    session.set_player_uuid(Some(uuid));
    let source =
        br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":"unsupported"}}}"#;
    session
        .restore_player_statistics(uuid, PlayerStatistics::read(Some(source)).unwrap())
        .unwrap();
    session
        .restore_scoreboard(
            uuid,
            None,
            Scoreboard::read(Some(scoreboard_fixture())).unwrap(),
        )
        .unwrap();
    let hand = PlayerSlot::Offhand;
    let mut inventory = PlayerInventory::default();
    inventory.set_slot(
        hand,
        ItemStack::new("minecraft:shield".into(), 1, 1, Tag::Compound(vec![])),
    );
    session.set_player_inventory(inventory);
    assert!(session.item_use.start_hand(
        &mut session.inventory,
        hand,
        &mut session.vitals,
        GameMode::Survival,
    ));
    for _ in 0..5 {
        session.item_use.tick(
            &mut session.inventory,
            &mut session.vitals,
            GameMode::Survival,
        );
    }
    session.player.yaw = std::f32::consts::PI;
    let position = session.origin.as_dvec3() + session.motion.position + DVec3::Z;
    for _ in 0..2 {
        assert!(
            session
                .apply_player_damage_at(
                    4.0,
                    "minecraft:mob_attack",
                    DeathCause::FallingStalactite,
                    Some(position)
                )
                .unwrap()
                .shield_used
        );
    }
    assert_eq!(
        session
            .stream_errors
            .iter()
            .filter(|error| error.contains("shield statistics"))
            .count(),
        1
    );
    assert!(!session.player_statistics.as_ref().unwrap().data.is_dirty());
    assert_eq!(
        session
            .stream_errors
            .iter()
            .filter(|error| error.contains("shield scoreboard"))
            .count(),
        1
    );
    assert!(!session.scoreboard.as_ref().unwrap().data.is_dirty());
    assert!(
        session
            .scoreboard
            .as_ref()
            .unwrap()
            .validate(Some(uuid))
            .is_err()
    );
    assert!(session.unresolved_player_damage);
    assert_eq!(session.vitals.health, 20.0);
}

#[cfg(windows)]
#[test]
fn captured_statistics_are_source_bound_and_saved_with_player() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    for existed in [false, true] {
        let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/session-save-test-temp");
        std::fs::create_dir_all(&parent).unwrap();
        let root = tempfile::Builder::new()
            .prefix("stats-world-")
            .tempdir_in(parent)
            .unwrap();
        let gzip = |path: &std::path::Path, tag: &NamedTag| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut out = GzEncoder::new(Vec::new(), Compression::default());
            out.write_all(&nbt::write(tag).unwrap()).unwrap();
            std::fs::write(path, out.finish().unwrap()).unwrap();
        };
        let uuid = [0, 0, 0, 1];
        let level = Arc::new(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    ("Time".into(), Tag::Long(41)),
                    ("singleplayer_uuid".into(), Tag::IntArray(uuid.to_vec())),
                ]),
            )]),
        });
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        };
        let clock = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("data".into(), Tag::Compound(vec![])),
            ]),
        };
        gzip(&root.path().join("level.dat"), &level);
        let player_path = root
            .path()
            .join("players/data/00000000-0000-0000-0000-000000000001.dat");
        gzip(&player_path, &player);
        gzip(&root.path().join("data/minecraft/world_clocks.dat"), &clock);
        let scoreboard_path = root.path().join("data/minecraft/scoreboard.dat");
        gzip(&scoreboard_path, &scoreboard_fixture());
        let original_scoreboard = std::fs::read(&scoreboard_path).unwrap();
        let stats_path = root
            .path()
            .join("players/stats/00000000-0000-0000-0000-000000000001.json");
        std::fs::create_dir_all(stats_path.parent().unwrap()).unwrap();
        let original = br#"{"DataVersion":5023,"stats":{"minecraft:custom":{"minecraft:jump":4}},"future":{"keep":true}}"#;
        if existed {
            std::fs::write(&stats_path, original).unwrap();
        }
        let mut reader =
            WorldReader::open_for_session(root.path(), DimensionId::parse("overworld").unwrap())
                .unwrap();
        let guard = reader.session_guard().unwrap();
        let mut session = session();
        session.bind_saved_world_session(guard.clone()).unwrap();
        session.set_player_uuid(Some(uuid));
        session.restore_saved_player_inventory(&player).unwrap();
        session
            .restore_player_statistics(uuid, reader.read_player_statistics().unwrap().unwrap())
            .unwrap();
        session
            .restore_scoreboard(uuid, Some("Alex".into()), reader.scoreboard().unwrap())
            .unwrap();
        session.set_initial_game_time(41).unwrap();
        session
            .capture_level_time_source(Arc::clone(&level))
            .unwrap();
        session
            .restore_saved_world_clocks(&clock, BTreeMap::new(), true)
            .unwrap();
        session
            .player_statistics
            .as_mut()
            .unwrap()
            .data
            .increment(StatisticType::Custom, "jump", 2)
            .unwrap();
        session
            .scoreboard
            .as_mut()
            .unwrap()
            .data
            .award(Some("Alex"), &[(StatisticType::Used, "shield", 1)])
            .unwrap();
        let assemble = |sources: &native_persistence::world::SessionSaveSources| {
            session.draft_captured_partial_save(
                sources,
                &test_heightmap_tags(),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
                |_| unreachable!(),
                1,
            )
        };
        let captured = reader.capture_session_save_sources([]).unwrap();
        let stale = assemble(&captured).unwrap();
        let player_before = std::fs::read(&player_path).unwrap();
        let outside = br#"{"DataVersion":5023,"stats":{"minecraft:custom":{"minecraft:jump":99}}}"#;
        std::fs::write(&stats_path, outside).unwrap();
        let mut writer = guard.acquire_write().unwrap();
        assert!(writer.write_plan(stale, |_, _| Ok(())).is_err());
        assert_eq!(std::fs::read(&player_path).unwrap(), player_before);
        assert_eq!(std::fs::read(&stats_path).unwrap(), outside);
        drop(writer);
        let changed = reader.capture_session_save_sources([]).unwrap();
        assert!(
            format!("{:#}", assemble(&changed).err().unwrap())
                .contains("statistics source changed since loading")
        );
        if existed {
            std::fs::write(&stats_path, original).unwrap();
        } else {
            std::fs::remove_file(&stats_path).unwrap();
        }
        let captured = reader.capture_session_save_sources([]).unwrap();
        let plan = assemble(&captured).unwrap();
        let mut writer = guard.acquire_write().unwrap();
        let result = writer.write_plan(plan, |_, _| Ok(())).unwrap();
        drop(writer);
        let saved = reader.read_player_statistics().unwrap().unwrap();
        assert_eq!(
            saved.value(StatisticType::Custom, "jump").unwrap(),
            if existed { 6 } else { 2 }
        );
        assert_eq!(
            result.statistics_paths,
            vec![stats_path.canonicalize().unwrap()]
        );
        assert_eq!(
            result.scoreboard_path.as_deref(),
            Some(scoreboard_path.canonicalize().unwrap().as_path())
        );
        assert_eq!(
            reader.scoreboard().unwrap().score("Alex", "used"),
            Some(i32::MIN)
        );
        assert_eq!(
            std::fs::read(result.backup_directory.join("world-data/scoreboard.dat")).unwrap(),
            original_scoreboard
        );
        if existed {
            assert!(
                std::str::from_utf8(saved.source().unwrap())
                    .unwrap()
                    .contains(r#"{"keep":true}"#)
            );
            assert_eq!(
                std::fs::read(
                    result
                        .backup_directory
                        .join("player-statistics")
                        .join(stats_path.file_name().unwrap())
                )
                .unwrap(),
                original
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn new_player_statistics_are_created_with_the_player_and_level() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/session-save-test-temp");
    std::fs::create_dir_all(&parent).unwrap();
    let root = tempfile::Builder::new()
        .prefix("new-stats-world-")
        .tempdir_in(parent)
        .unwrap();
    let level = Arc::new(NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("Time".into(), Tag::Long(41)),
            ]),
        )]),
    });
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(&nbt::write(&level).unwrap()).unwrap();
    std::fs::write(root.path().join("level.dat"), gzip.finish().unwrap()).unwrap();
    let mut reader =
        WorldReader::open_for_session(root.path(), DimensionId::parse("overworld").unwrap())
            .unwrap();
    let guard = reader.session_guard().unwrap();
    let mut session = session();
    session.bind_saved_world_session(guard.clone()).unwrap();
    session.set_new_player_last_death().unwrap();
    let uuid = session.initialize_new_player().unwrap();
    session.set_initial_game_time(41).unwrap();
    session
        .capture_level_time_source(Arc::clone(&level))
        .unwrap();
    session
        .restore_missing_world_clocks(BTreeMap::new(), true)
        .unwrap();
    session
        .player_statistics
        .as_mut()
        .unwrap()
        .data
        .increment(StatisticType::Custom, "jump", 2)
        .unwrap();
    let sources = reader.capture_session_save_sources([]).unwrap();
    assert!(sources.player_uuid().is_none() && sources.statistics().is_none());
    let plan = session
        .draft_captured_partial_save(
            &sources,
            &test_heightmap_tags(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            1,
        )
        .unwrap();
    let mut writer = guard.acquire_write().unwrap();
    let saved = writer.write_plan(plan, |_, _| Ok(())).unwrap();
    drop(writer);
    let fresh = WorldReader::open_with_session(
        root.path(),
        DimensionId::parse("overworld").unwrap(),
        guard,
    )
    .unwrap();
    assert_eq!(fresh.singleplayer_uuid_words().unwrap(), Some(uuid));
    assert!(fresh.read_player().unwrap().is_some());
    assert_eq!(
        fresh
            .read_player_statistics()
            .unwrap()
            .unwrap()
            .value(StatisticType::Custom, "jump")
            .unwrap(),
        2
    );
    assert_eq!(saved.player_paths.len(), 1);
    assert_eq!(saved.statistics_paths.len(), 1);
}
