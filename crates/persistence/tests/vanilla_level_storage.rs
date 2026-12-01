use std::{fs, io::Write, path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use native_persistence::{
    anvil,
    level_data::{NewLevelData, NewWorldDifficulty, NewWorldGameType, draft_new_level_data},
    nbt::{self, NamedTag, Tag},
    save::{WorldSavePlan, WorldWriteGuard},
    world::{DimensionId, RespawnData, WorldReader},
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
fn java_level_storage_opens_and_saves_rust_metadata() -> Result<()> {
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
        singleplayer_uuid: Some([1, 2, 3, 4]),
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

    let mut plan = WorldSavePlan::new();
    plan.add_level_time(&java_saved, 456)?;
    let written = guard.write_plan(plan, |_, _| Ok(()))?;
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
    canonicalize(&mut rust_saved.value);
    canonicalize(&mut expected.value);
    assert_eq!(rust_saved, expected);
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
    Ok(())
}
