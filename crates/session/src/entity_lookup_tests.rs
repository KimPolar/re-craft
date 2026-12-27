use super::*;

fn uuid(value: i32) -> EntityUuid {
    [0, 0, if value < 0 { -1 } else { 0 }, value]
}

#[test]
fn registration_removal_and_retracking_preserve_order() {
    let mut lookup = EntityLookup::default();
    assert!(lookup.add(40, uuid(1), "first"));
    assert!(lookup.add(-5, uuid(2), "second"));
    assert!(lookup.add(0, uuid(3), "third"));
    lookup.remove(-5, uuid(2));
    assert!(lookup.add(77, uuid(2), "returned"));
    assert_eq!(
        lookup.iter().map(|e| *e.value()).collect::<Vec<_>>(),
        ["first", "third", "returned"]
    );
    assert_eq!(lookup.by_id(77).unwrap().uuid(), uuid(2));
    assert_eq!(lookup.by_uuid(uuid(2)).unwrap().id(), 77);
    assert_eq!(lookup.len(), 3);
}

#[test]
fn duplicate_uuid_and_id_collisions_match_java_maps() {
    let mut lookup = EntityLookup::default();
    assert!(lookup.add(1, uuid(1), "old"));
    assert!(lookup.add(2, uuid(2), "middle"));
    assert!(!lookup.add(3, uuid(1), "rejected"));
    assert!(lookup.by_id(3).is_none());
    assert!(lookup.add(1, uuid(3), "replacement"));
    assert_eq!(lookup.len(), 3);
    assert_eq!(lookup.by_uuid(uuid(1)).unwrap().value(), &"old");
    assert_eq!(lookup.by_id(1).unwrap().value(), &"replacement");
    assert_eq!(
        lookup.iter().map(|e| *e.value()).collect::<Vec<_>>(),
        ["replacement", "middle"]
    );
    lookup.remove(1, uuid(1));
    assert!(lookup.by_id(1).is_none());
    assert_eq!(lookup.by_uuid(uuid(3)).unwrap().value(), &"replacement");
    assert_eq!(lookup.len(), 2);
}

#[test]
fn slots_are_reused_after_repeated_tracking_churn() {
    let mut lookup = EntityLookup::default();
    for id in 0..1_000 {
        assert!(lookup.add(id, uuid(id), id));
        lookup.remove(id, uuid(id));
    }
    assert!(lookup.is_empty());
    assert_eq!(lookup.nodes.len(), 1);
    assert_eq!(lookup.iter().count(), 0);
}

#[cfg(windows)]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn ordered_lookup_matches_java_26_3() -> anyhow::Result<()> {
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
    let source = temp.path().join("EntityLookupOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/EntityLookupOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "entity lookup oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("EntityLookupOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "entity lookup oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut lookup = EntityLookup::default();
    let mut rows = 0;
    for row in output.lines().filter(|line| line.starts_with("L ")) {
        let fields: Vec<_> = row.split_whitespace().collect();
        ensure!(fields.len() == 10, "invalid oracle row: {row}");
        let id: i32 = fields[2].parse()?;
        let token: i32 = fields[3].parse()?;
        let value: i32 = fields[4].parse()?;
        match fields[1] {
            "A" => {
                lookup.add(id, uuid(token), value);
            }
            "R" => lookup.remove(id, uuid(token)),
            _ => anyhow::bail!("invalid oracle operation: {row}"),
        }
        let expected_len: usize = fields[5].parse()?;
        let expected_by_id: i32 = fields[6].parse()?;
        let expected_by_uuid: i32 = fields[7].parse()?;
        let expected_hash: u64 = fields[8].parse()?;
        let expected_iter_len: usize = fields[9].parse()?;
        assert_eq!(lookup.len(), expected_len, "{row}");
        assert_eq!(
            lookup.by_id(id).map_or(-1, |e| *e.value()),
            expected_by_id,
            "{row}"
        );
        assert_eq!(
            lookup.by_uuid(uuid(token)).map_or(-1, |e| *e.value()),
            expected_by_uuid,
            "{row}"
        );
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut iter_len = 0;
        for entity in lookup.iter() {
            for value in [entity.id(), entity.uuid()[3], *entity.value()] {
                hash = (hash ^ value as i64 as u64).wrapping_mul(0x100_0000_01b3);
            }
            iter_len += 1;
        }
        assert_eq!(hash, expected_hash, "{row}");
        assert_eq!(iter_len, expected_iter_len, "{row}");
        rows += 1;
    }
    ensure!(rows == 7_007, "unexpected Java lookup row count: {rows}");
    Ok(())
}
