use std::{fs, io::Write, path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use glam::DVec3;
use native_persistence::{
    anvil,
    level_data::{NewLevelData, NewWorldDifficulty, NewWorldGameType, draft_new_level_data},
    nbt::{self, NamedTag, Tag},
    save::{WorldSavePlan, WorldWriteGuard},
    world::{DimensionId, RespawnData, WorldReader},
};
use native_session::{
    GameMode,
    experience::Experience,
    inventory::PlayerInventory,
    player_data::{PlayerSaveState, SavedPlayerMotion, draft_new_player_state, draft_player_state},
    survival::PlayerVitals,
};

fn data_fields(document: &mut NamedTag) -> Result<&mut Vec<(nbt::JavaString, Tag)>> {
    let Tag::Compound(root) = &mut document.value else {
        anyhow::bail!("level root is not a compound");
    };
    let (_, Tag::Compound(data)) = root
        .iter_mut()
        .find(|(key, _)| key.matches("Data"))
        .context("level Data compound missing")?
    else {
        anyhow::bail!("level Data is not a compound");
    };
    Ok(data)
}

fn canonicalize(tag: &mut Tag) {
    match tag {
        Tag::Compound(fields) => {
            for (_, value) in fields.iter_mut() {
                canonicalize(value);
            }
            fields.sort_by(|left, right| left.0.0.cmp(&right.0.0));
        }
        Tag::List { values, .. } => {
            for value in values {
                canonicalize(value);
            }
        }
        _ => {}
    }
}

fn replace_field(document: &mut NamedTag, name: &str, value: Tag) -> Result<()> {
    let (_, old) = data_fields(document)?
        .iter_mut()
        .find(|(key, _)| key.matches(name))
        .with_context(|| format!("level field {name} missing"))?;
    *old = value;
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn java_and_rust_level_and_player_storage_roundtrip() -> Result<()> {
    let game = match std::env::var_os("MINECRAFT_DIR") {
        Some(path) => PathBuf::from(path),
        None => native_resources::default_minecraft_dir()?,
    };
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE missing")).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let temp = tempfile::tempdir()?;
    let saves = temp.path().join("saves");
    let world = saves.join("roundtrip");
    fs::create_dir_all(&world)?;
    let spawn = RespawnData {
        dimension: DimensionId::parse("minecraft:overworld")?,
        position: [12, 72, -17],
        yaw: 45.0,
        pitch: -12.0,
    };
    let mut original = draft_new_level_data(&NewLevelData {
        name: "Original world",
        game_type: NewWorldGameType::Survival,
        difficulty: NewWorldDifficulty::Normal,
        hardcore: false,
        difficulty_locked: false,
        allow_commands: true,
        spawn: &spawn,
        game_time: 123,
        initialized: true,
        last_played_ms: 123456789,
        singleplayer_uuid: None,
        packs: None,
        server_brands: &["vanilla".into()],
        was_modded: false,
    })?;
    data_fields(&mut original)?.push((
        "future_data".into(),
        Tag::Compound(vec![
            ("marker".into(), Tag::Long(123456789)),
            ("unicode".into(), Tag::String("한글 😀".into())),
            ("future_array".into(), Tag::IntArray(vec![1, -2, i32::MAX])),
        ]),
    ));
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&nbt::write(&original)?)?;
    fs::write(world.join("level.dat"), encoder.finish()?)?;
    let mut stale_plan = WorldSavePlan::new();
    stale_plan.add_level_time(&original, 999)?;
    let reader = WorldReader::open(&world, DimensionId::parse("minecraft:overworld")?)?;
    drop(reader);

    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("LevelStorageRoundtripOracle.java");
    fs::write(
        &source,
        include_str!("java/LevelStorageRoundtripOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .args(["-encoding", "UTF-8", "-cp"])
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java storage oracle failed to compile: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let checked = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("LevelStorageRoundtripOracle")
        .arg(&saves)
        .output()?;
    ensure!(
        checked.status.success(),
        "Java storage roundtrip failed: {} {}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    ensure!(
        String::from_utf8_lossy(&checked.stdout).contains("LEVEL_STORAGE_ROUNDTRIP_OK"),
        "Java storage result missing"
    );

    let (_, java_saved) = anvil::read_level_document(&world)?;
    let mut actual = java_saved.clone();
    let mut expected = original.clone();
    replace_field(
        &mut expected,
        "LevelName",
        Tag::String("Java 저장 월드".into()),
    )?;
    replace_field(&mut expected, "LastPlayed", Tag::Long(9876543210))?;
    canonicalize(&mut actual.value);
    canonicalize(&mut expected.value);
    assert_eq!(actual, expected);
    let mut backup = nbt::read_gzip(fs::File::open(world.join("level.dat_old"))?)?;
    canonicalize(&mut backup.value);
    canonicalize(&mut original.value);
    assert_eq!(backup, original);
    let reader = WorldReader::open(&world, DimensionId::parse("minecraft:overworld")?)?;
    assert_eq!(reader.info.data_version, 5023);
    drop(reader);

    let mut guard = WorldWriteGuard::acquire(&world)?;
    let java_level_bytes = fs::read(world.join("level.dat"))?;
    let java_backup_bytes = fs::read(world.join("level.dat_old"))?;
    assert!(guard.write_plan(stale_plan, |_, _| Ok(())).is_err());
    assert_eq!(fs::read(world.join("level.dat"))?, java_level_bytes);
    assert_eq!(fs::read(world.join("level.dat_old"))?, java_backup_bytes);

    let uuid = [1, 2, 3, 4];
    let player_state = PlayerSaveState {
        position: DVec3::new(12.5, 72.0, -17.5),
        motion: SavedPlayerMotion {
            velocity: DVec3::ZERO,
            on_ground: true,
            fall_distance: 0.0,
        },
        yaw: 30.0,
        pitch: -10.0,
        dimension: "minecraft:overworld".into(),
        game_mode: GameMode::Survival,
        vitals: PlayerVitals::default(),
        experience: Experience::default(),
        score: 0,
    };
    let player =
        draft_new_player_state(uuid, 55, &player_state, &PlayerInventory::default(), false)?;
    let mut plan = WorldSavePlan::new();
    player.add_to_save_plan(&mut plan, &java_saved, 456)?;
    let written = guard.write_plan(plan, |_, _| Ok(()))?;
    let player_path = world.join("players/data/00000001-0000-0002-0000-000300000004.dat");
    assert_eq!(written.player_paths, vec![player_path.canonicalize()?]);
    let mut rust_backup = nbt::read_gzip(fs::File::open(
        written.backup_directory.join("world-data/level.dat"),
    )?)?;
    let mut java_expected = java_saved.clone();
    canonicalize(&mut rust_backup.value);
    canonicalize(&mut java_expected.value);
    assert_eq!(rust_backup, java_expected);
    let mut older_backup = nbt::read_gzip(fs::File::open(
        written.backup_directory.join("world-data/level.dat_old"),
    )?)?;
    canonicalize(&mut older_backup.value);
    assert_eq!(older_backup, original);
    let mut current_old = nbt::read_gzip(fs::File::open(world.join("level.dat_old"))?)?;
    canonicalize(&mut current_old.value);
    assert_eq!(current_old, java_expected);
    drop(guard);
    let (_, mut rust_saved) = anvil::read_level_document(&world)?;
    assert_eq!(WorldReader::validate_level_game_time(&rust_saved)?, 456);
    replace_field(&mut expected, "Time", Tag::Long(456))?;
    data_fields(&mut expected)?.push(("singleplayer_uuid".into(), Tag::IntArray(uuid.to_vec())));
    canonicalize(&mut rust_saved.value);
    canonicalize(&mut expected.value);
    assert_eq!(rust_saved, expected);
    let reader = WorldReader::open(&world, DimensionId::parse("minecraft:overworld")?)?;
    assert_eq!(reader.singleplayer_uuid_words()?, Some(uuid));
    assert_eq!(reader.read_player()?.as_ref(), Some(player.document()));
    drop(reader);
    let checked = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("LevelStorageRoundtripOracle")
        .arg(&saves)
        .arg("verify-rust")
        .output()?;
    ensure!(
        checked.status.success(),
        "Java could not reopen Rust storage output: {} {}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    ensure!(
        String::from_utf8_lossy(&checked.stdout).contains("LEVEL_STORAGE_RUST_WRITE_OK"),
        "Java Rust-write verification result missing"
    );
    let reader = WorldReader::open(&world, DimensionId::parse("minecraft:overworld")?)?;
    let java_player = reader.read_player()?.context("Java-saved player missing")?;
    let future_player = java_player
        .value
        .get("future_player")
        .context("future player data missing")?;
    assert_eq!(future_player.get("marker"), Some(&Tag::Long(7123456789)));
    assert_eq!(
        future_player.get("note"),
        Some(&Tag::String("확장 데이터".into()))
    );
    assert_eq!(
        native_session::player_data::read_saved_position(&java_player)?,
        Some(DVec3::new(13.5, 72.0, -17.5))
    );
    assert_eq!(reader.singleplayer_uuid_words()?, Some(uuid));
    drop(reader);
    let mut player_backup = nbt::read_gzip(fs::File::open(
        world.join("players/data/00000001-0000-0002-0000-000300000004.dat_old"),
    )?)?;
    let mut expected_player = player.document().clone();
    canonicalize(&mut player_backup.value);
    canonicalize(&mut expected_player.value);
    assert_eq!(player_backup, expected_player);

    let mut updated_state = player_state.clone();
    updated_state.position = DVec3::new(14.5, 72.0, -17.5);
    let updated = draft_player_state(&java_player, &updated_state, &PlayerInventory::default())?;
    assert_eq!(
        updated.document().value.get("future_player"),
        Some(future_player)
    );
    let mut plan = WorldSavePlan::new();
    updated.add_to_save_plan(&mut plan, uuid, &java_player)?;
    let prior_java_backup =
        fs::read(world.join("players/data/00000001-0000-0002-0000-000300000004.dat_old"))?;
    let mut guard = WorldWriteGuard::acquire(&world)?;
    let written = guard.write_plan(plan, |_, _| Ok(()))?;
    drop(guard);
    assert_eq!(written.player_paths, vec![player_path.canonicalize()?]);
    assert_eq!(
        fs::read(world.join("players/data/00000001-0000-0002-0000-000300000004.dat_old"))?,
        prior_java_backup
    );
    let mut saved_backup = nbt::read_gzip(fs::File::open(
        written
            .backup_directory
            .join("players/00000001-0000-0002-0000-000300000004.dat"),
    )?)?;
    let mut expected_backup = java_player.clone();
    canonicalize(&mut saved_backup.value);
    canonicalize(&mut expected_backup.value);
    assert_eq!(saved_backup, expected_backup);
    let reader = WorldReader::open(&world, DimensionId::parse("minecraft:overworld")?)?;
    assert_eq!(reader.read_player()?.as_ref(), Some(updated.document()));
    drop(reader);
    let checked = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("LevelStorageRoundtripOracle")
        .arg(&saves)
        .arg("verify-rust-player")
        .output()?;
    ensure!(
        checked.status.success(),
        "Java could not reopen the Rust player update: {} {}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    ensure!(
        String::from_utf8_lossy(&checked.stdout).contains("PLAYER_STORAGE_RUST_UPDATE_OK"),
        "Java player-update verification result missing"
    );
    Ok(())
}
