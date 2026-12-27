use super::*;
#[cfg(windows)]
use std::collections::HashSet;

#[test]
fn shared_counter_skips_zero_and_tracked_ids() {
    let ids = EntityIds::with_last(-2);
    let other = ids.clone();
    assert_eq!(ids.allocate_avoiding(|_| false), -1);
    assert_eq!(other.allocate_avoiding(|id| id == 1 || id == 2), 3);
    assert!(ids.wrapped());
    assert_eq!(ids.allocate(), 4);
    let ids = EntityIds::with_last(i32::MAX);
    assert_eq!(ids.allocate(), i32::MIN);
    assert!(!ids.wrapped());
}

#[test]
fn item_and_orb_managers_share_constructor_order() {
    use crate::{inventory::ItemStack, items::ItemEntities, orbs::Orbs};
    use glam::DVec3;
    use native_persistence::nbt::Tag;

    let ids = EntityIds::default();
    assert_eq!(ids.allocate(), 1); // Player.
    let mut items = ItemEntities::with_entity_ids(ids.clone());
    let mut orbs = Orbs::with_entity_ids(ids);
    let item = || ItemStack::new("minecraft:stone".into(), 1, 64, Tag::Compound(vec![])).unwrap();
    items.spawn_from_entity(DVec3::ZERO, item());
    orbs.award(DVec3::new(10.0, 0.0, 0.0), 1);
    items.spawn_from_entity(DVec3::new(20.0, 0.0, 0.0), item());
    assert_eq!(
        items
            .snapshot()
            .iter()
            .map(|item| item.entity_id)
            .collect::<Vec<_>>(),
        [2, 4]
    );
    assert_eq!(orbs.debug_entity_ids(), [3]);
}

#[test]
fn demo_respawn_consumes_a_constructor_id() {
    use crate::{LocalSession, inventory::ItemStack};
    use glam::DVec3;
    use native_persistence::nbt::Tag;

    let mut session = LocalSession::new(native_world::World::demo());
    let stack = ItemStack::new("minecraft:stone".into(), 1, 64, Tag::Compound(vec![])).unwrap();
    session.dropped_items.spawn_from_entity(DVec3::ZERO, stack);
    assert_eq!(session.dropped_items.snapshot()[0].entity_id, 2);
    session.respawn();
    session.experience_orbs.award(DVec3::new(20.0, 0.0, 0.0), 1);
    assert_eq!(session.experience_orbs.debug_entity_ids(), [4]);
}

#[cfg(windows)]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn server_entity_id_counter_matches_java_26_3() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{path::PathBuf, process::Command};

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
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
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("EntityIdOracle.java");
    std::fs::write(&source, include_str!("../tests/java/EntityIdOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "entity ID oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("EntityIdOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "entity ID oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut current = None;
    let mut rows = 0;
    for row in output.lines().filter(|line| line.starts_with("I ")) {
        let fields: Vec<_> = row.split_whitespace().collect();
        ensure!(fields.len() == 6, "invalid entity ID row: {row}");
        let case: usize = fields[1].parse()?;
        let start: i32 = fields[2].parse()?;
        if current
            .as_ref()
            .is_none_or(|(previous, _): &(usize, EntityIds)| *previous != case)
        {
            current = Some((case, EntityIds::with_last(start)));
        }
        let tracked: HashSet<i32> = if fields[4] == "-" {
            HashSet::new()
        } else {
            fields[4]
                .split(',')
                .map(str::parse)
                .collect::<Result<_, _>>()?
        };
        let actual = current
            .as_ref()
            .unwrap()
            .1
            .allocate_avoiding(|id| tracked.contains(&id));
        assert_eq!(actual, fields[5].parse::<i32>()?, "{row}");
        rows += 1;
    }
    ensure!(rows == 256, "unexpected Java entity ID row count: {rows}");
    Ok(())
}
