use super::{tests::session, *};
use native_persistence::nbt::{NamedTag, Tag};

fn player_source(fields: Vec<Tag>) -> NamedTag {
    NamedTag {
        name: "".into(),
        value: Tag::Compound(
            std::iter::once(("DataVersion".into(), Tag::Int(5023)))
                .chain(fields.into_iter().map(|value| ("HurtTime".into(), value)))
                .collect(),
        ),
    }
}

#[test]
fn hurt_time_is_restored_updated_and_rejects_unpreservable_sources() {
    for (initial, expected) in [(-32768, -32768), (-1, -1), (0, 0), (1, 0), (10, 9)] {
        let source = player_source(vec![Tag::Short(initial)]);
        let mut session = session();
        session.set_random_tick_speed(0);
        session.restore_saved_player_inventory(&source).unwrap();
        assert_eq!(session.player_hurt_time, i32::from(initial));
        session.update(TICK);
        let draft = session.draft_player_state(&source).unwrap();
        assert_eq!(
            draft.document().value.get("HurtTime"),
            Some(&Tag::Short(expected))
        );
        let changed = player_source(vec![Tag::Short(initial.saturating_add(1))]);
        assert!(session.draft_player_state(&changed).is_err());
    }

    for invalid in [vec![Tag::Int(10)], vec![Tag::Short(1), Tag::Short(1)]] {
        let source = player_source(invalid);
        let mut session = session();
        session.restore_saved_player_inventory(&source).unwrap();
        session.update(TICK);
        assert!(session.draft_player_state(&source).is_err());
    }

    let mut uncaptured = session();
    uncaptured.update(TICK);
    assert!(
        uncaptured
            .draft_player_state(&player_source(vec![Tag::Short(4)]))
            .is_err()
    );
}

#[test]
fn hurt_time_tracks_accepted_hits_at_the_correct_tick_phase() {
    let source = player_source(vec![Tag::Short(4)]);
    let mut test = session();
    test.set_random_tick_speed(0);
    test.restore_saved_player_inventory(&source).unwrap();
    assert!(test.player_damage(2.0, "minecraft:cactus", DeathCause::Cactus));
    assert_eq!(test.player_hurt_time, 10);
    test.update(TICK);
    assert_eq!(test.player_hurt_time, 9);
    assert!(!test.player_damage(1.0, "minecraft:cactus", DeathCause::Cactus));
    assert_eq!(test.player_hurt_time, 9);
    assert!(test.player_damage(3.0, "minecraft:cactus", DeathCause::Cactus));
    assert_eq!(test.player_hurt_time, 9);
    let draft = test.draft_player_state(&source).unwrap();
    assert_eq!(draft.document().value.get("HurtTime"), Some(&Tag::Short(9)));

    let burning_source = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("HurtTime".into(), Tag::Short(0)),
            ("Fire".into(), Tag::Short(20)),
        ]),
    };
    let mut burning = session();
    burning.set_weather(Some(false), None, false);
    burning
        .restore_saved_player_inventory(&burning_source)
        .unwrap();
    burning.update(TICK);
    assert_eq!(burning.vitals.health, 19.0);
    assert_eq!(burning.player_hurt_time, 9);
    assert_eq!(
        burning
            .draft_player_state(&burning_source)
            .unwrap()
            .document()
            .value
            .get("HurtTime"),
        Some(&Tag::Short(9))
    );

    let mut touching_fire = session();
    touching_fire.set_random_tick_speed(0);
    let fire = touching_fire.intern_block(state("minecraft:fire", &[]));
    assert!(touching_fire.set(IVec3::new(8, 1, 8), fire));
    touching_fire.update(TICK);
    assert_eq!(touching_fire.vitals.health, 19.0);
    assert_eq!(touching_fire.player_hurt_time, 10);
    touching_fire.update(TICK);
    assert_eq!(touching_fire.player_hurt_time, 9);
    assert!(touching_fire.unresolved_player_fire_contact);
}

#[test]
fn camera_hurt_time_is_not_loaded_from_server_and_tracks_health_sync() {
    let source = player_source(vec![Tag::Short(4)]);
    let mut test = session();
    test.set_random_tick_speed(0);
    test.set_player_vitals(crate::survival::PlayerVitals::default());
    test.restore_saved_player_inventory(&source).unwrap();
    assert_eq!(
        test.camera.hurt_transform(0.5, 1.0, None),
        glam::Mat4::IDENTITY
    );
    assert!(test.player_damage(2.0, "minecraft:cactus", DeathCause::Cactus));
    test.update(TICK);
    assert_eq!(test.player_hurt_time, 9);
    let first = test.snapshot().camera.hurt_transform(0.5, 1.0, None);
    assert_ne!(first, glam::Mat4::IDENTITY);
    assert!(test.player_damage(3.0, "minecraft:cactus", DeathCause::Cactus));
    test.update(TICK);
    assert_eq!(test.player_hurt_time, 8);
    assert_eq!(test.snapshot().camera.hurt_transform(0.5, 1.0, None), first);
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn saved_hurt_time_matches_java_load_damage_tick_and_save() -> anyhow::Result<()> {
    use native_resources::packs::{ResourceId, ResourceProvider};
    use std::{path::PathBuf, process::Command};

    struct DamagePack(bool);
    impl ResourceProvider for DamagePack {
        fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn list_data(&mut self, folder: &str) -> anyhow::Result<Vec<ResourceId>> {
            let names: &[&str] = match folder {
                "damage_type" => &["minecraft:cactus"],
                "tags/damage_type" => &[
                    "minecraft:bypasses_cooldown",
                    "minecraft:bypasses_armor",
                    "minecraft:bypasses_effects",
                    "minecraft:bypasses_enchantments",
                    "minecraft:no_knockback",
                ],
                _ => &[],
            };
            names.iter().map(|name| ResourceId::parse(name)).collect()
        }
        fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok((path == "data/minecraft/damage_type/cactus.json")
                .then(|| br#"{"exhaustion":0.1}"#.to_vec()))
        }
        fn read_data_stack(&mut self, path: &str) -> anyhow::Result<Vec<Vec<u8>>> {
            Ok(
                if path.ends_with("no_knockback.json")
                    || (self.0 && path.ends_with("bypasses_cooldown.json"))
                {
                    vec![br#"{"values":["minecraft:cactus"]}"#.to_vec()]
                } else {
                    vec![br#"{"values":[]}"#.to_vec()]
                },
            )
        }
    }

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
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let java_source = temp.path().join("PlayerHurtTimeOracle.java");
    let output = temp.path().join("hurt.json");
    std::fs::write(
        &java_source,
        include_str!("../tests/java/PlayerHurtTimeOracle.java"),
    )?;
    for command in [
        Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&java_source),
        Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("PlayerHurtTimeOracle")
            .arg(&output),
    ] {
        let result = command.output()?;
        anyhow::ensure!(
            result.status.success(),
            "Java hurt-time oracle failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
    assert_eq!(rows.len(), 60);
    for row in rows {
        let initial = row["initial"].as_i64().unwrap() as i16;
        let source = player_source(vec![Tag::Short(initial)]);
        let mut test = session();
        test.set_random_tick_speed(0);
        test.restore_saved_player_inventory(&source)?;
        if row["kind"] == "tick" {
            assert_eq!(
                test.player_hurt_time,
                row["loaded"].as_i64().unwrap() as i32
            );
            let ticks = row["ticks"].as_u64().unwrap();
            for _ in 0..ticks {
                // Split each tick into frames to check that rendering cadence
                // does not affect the saved counter.
                for _ in 0..5 {
                    test.update(TICK / 5);
                }
            }
            assert_eq!(
                test.player_hurt_time,
                row["result"].as_i64().unwrap() as i32,
                "{row}"
            );
            let draft = test.draft_player_state(&source)?;
            assert_eq!(
                draft.document().value.get("HurtTime"),
                Some(&Tag::Short(row["saved"].as_i64().unwrap() as i16)),
                "{row}"
            );
        } else {
            let bypass = row["bypass"].as_bool().unwrap();
            test.fall.configure(
                crate::player_data::SavedAttribute::with_base(3.0),
                crate::player_data::SavedAttribute::with_base(1.0),
                Default::default(),
                Arc::new(OxygenEnchantments::load(&mut DamagePack(bypass))?),
            );
            if row["cooldown"].as_i64().unwrap() == 15 {
                assert!(test.player_damage(2.0, "minecraft:cactus", DeathCause::Cactus));
                for _ in 0..5 {
                    test.damage_cooldown.tick();
                }
            }
            test.player_hurt_time = i32::from(initial);
            let accepted = test.player_damage(
                row["amount"].as_f64().unwrap() as f32,
                "minecraft:cactus",
                DeathCause::Cactus,
            );
            assert_eq!(accepted, row["accepted"].as_bool().unwrap(), "{row}");
            assert_eq!(
                test.player_hurt_time,
                row["result"].as_i64().unwrap() as i32,
                "{row}"
            );
            test.update(TICK);
            assert_eq!(
                test.player_hurt_time,
                row["after_tick"].as_i64().unwrap() as i32,
                "{row}"
            );
            let draft = test.draft_player_state(&source)?;
            assert_eq!(
                draft.document().value.get("HurtTime"),
                Some(&Tag::Short(row["saved_after_tick"].as_i64().unwrap() as i16)),
                "{row}"
            );
        }
    }
    Ok(())
}
