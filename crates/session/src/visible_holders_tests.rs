use std::{collections::BTreeSet, sync::Arc};

#[cfg(windows)]
use anyhow::Context;
use anyhow::Result;
use glam::DVec3;

use super::*;
use crate::{
    distance_updates::DistanceUpdateDriver,
    player_chunk_visibility::{player_touches_unloaded, touches_unloaded},
};

fn change(holders: &mut LoadingHolders, position: ChunkPos, old: u8, level: u8) -> Result<()> {
    holders.schedule(LoadingLevelChange {
        position,
        previous: old,
        level,
    })?;
    Ok(())
}

fn record(trace: &mut Vec<String>, name: &str, holders: &LoadingHolders, promoted: bool) {
    let center = holders.has_visible_full(ChunkPos { x: 0, z: 0 });
    let east = holders.has_visible_full(ChunkPos { x: 1, z: 0 });
    trace.push(format!(
        "V {name} {} {} {}",
        u8::from(center),
        u8::from(east),
        u8::from(promoted)
    ));
}

fn visible_trace() -> Result<Vec<String>> {
    let center = ChunkPos { x: 0, z: 0 };
    let east = ChunkPos { x: 1, z: 0 };
    let unloaded = unloaded_level();
    let mut holders = LoadingHolders::new()?;
    let mut trace = Vec::new();
    let promoted = holders.promote_visible();
    record(&mut trace, "initial", &holders, promoted);
    change(&mut holders, center, unloaded, 33)?;
    record(&mut trace, "insert-before", &holders, false);
    let promoted = holders.promote_visible();
    record(&mut trace, "insert-after", &holders, promoted);
    assert_eq!(holders.full_result(center), None);
    let first = Arc::clone(holders.visible_full_positions());
    let same = Arc::clone(holders.visible_full_positions());
    assert!(Arc::ptr_eq(&first, &same));

    change(&mut holders, center, 33, 34)?;
    let promoted = holders.promote_visible();
    record(&mut trace, "demote", &holders, promoted);
    let demoted = Arc::clone(holders.visible_full_positions());
    assert!(!Arc::ptr_eq(&first, &demoted));
    assert!(first.contains(&center));
    assert!(!demoted.contains(&center));
    change(&mut holders, center, 34, 32)?;
    let promoted = holders.promote_visible();
    record(&mut trace, "repromote", &holders, promoted);
    change(&mut holders, east, unloaded, 32)?;
    record(&mut trace, "neighbor-before", &holders, false);
    let promoted = holders.promote_visible();
    record(&mut trace, "neighbor-after", &holders, promoted);
    change(&mut holders, center, 32, unloaded)?;
    assert!(holders.retire_unloaded_holder(center)?);
    change(&mut holders, center, unloaded, 33)?;
    record(&mut trace, "replace-before", &holders, false);
    let promoted = holders.promote_visible();
    record(&mut trace, "replace-after", &holders, promoted);
    change(&mut holders, center, 33, 34)?;
    let promoted = holders.promote_visible();
    record(&mut trace, "replacement-demote", &holders, promoted);
    Ok(trace)
}

#[test]
fn visible_holder_publication_keeps_membership_and_level_lifetimes_distinct() -> Result<()> {
    assert_eq!(
        visible_trace()?,
        [
            "V initial 0 0 0",
            "V insert-before 0 0 0",
            "V insert-after 1 0 1",
            "V demote 0 0 0",
            "V repromote 1 0 0",
            "V neighbor-before 1 0 0",
            "V neighbor-after 1 1 1",
            "V replace-before 0 1 0",
            "V replace-after 1 1 1",
            "V replacement-demote 0 1 0",
        ]
    );
    Ok(())
}

#[test]
fn inflated_player_box_crosses_negative_and_positive_chunk_boundaries() {
    let visible = BTreeSet::from([ChunkPos { x: 0, z: 0 }]);
    assert_eq!(
        touches_unloaded(DVec3::new(8.0, 64.0, 8.0), &visible),
        Some(false)
    );
    assert_eq!(
        touches_unloaded(DVec3::new(0.0, 64.0, 8.0), &visible),
        Some(true)
    );
    assert_eq!(
        touches_unloaded(DVec3::new(16.0, 64.0, 8.0), &visible),
        Some(true)
    );
    assert_eq!(
        touches_unloaded(DVec3::new(f64::NAN, 64.0, 8.0), &visible),
        None
    );
    assert_eq!(
        touches_unloaded(DVec3::new(f64::INFINITY, 64.0, 8.0), &visible),
        None
    );
    assert_eq!(
        touches_unloaded(DVec3::new(f64::from(i32::MAX), 64.0, 8.0), &visible),
        None
    );
}

#[test]
fn unknown_player_scale_only_reports_proven_chunk_coverage() {
    let visible = BTreeSet::from([ChunkPos { x: 0, z: 0 }]);
    assert_eq!(
        player_touches_unloaded(DVec3::new(8.0, 64.0, 8.0), &visible),
        Some(false)
    );
    assert_eq!(
        player_touches_unloaded(DVec3::new(0.0, 64.0, 8.0), &visible),
        Some(true)
    );
    // A default-sized player fits here, but a player scaled to 16 does not.
    assert_eq!(
        touches_unloaded(DVec3::new(3.0, 64.0, 8.0), &visible),
        Some(false)
    );
    assert_eq!(
        player_touches_unloaded(DVec3::new(3.0, 64.0, 8.0), &visible),
        None
    );
    assert_eq!(
        player_touches_unloaded(DVec3::new(f64::NAN, 64.0, 8.0), &visible),
        None
    );
}

#[cfg(windows)]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn visible_holders_and_player_bounds_match_java_26_3() -> Result<()> {
    use anyhow::ensure;
    use std::{path::PathBuf, process::Command};

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let source = temp.path().join("VisibleHoldersOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/VisibleHoldersOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(temp.path())
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compile failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("VisibleHoldersOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::str::from_utf8(&output.stdout)?;
    let java_trace: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("V "))
        .map(str::to_owned)
        .collect();
    assert_eq!(visible_trace()?, java_trace);

    let visible: BTreeSet<_> = (-2_i32..=2)
        .flat_map(|x| (-2_i32..=2).map(move |z| (x, z)))
        .filter(|&(x, z)| (x, z) != (-1, 0) && (x, z) != (1, 1) && ((x + z) & 3) != 0)
        .map(|(x, z)| ChunkPos { x, z })
        .collect();
    let mut cases = 0;
    for line in text.lines().filter(|line| line.starts_with("C ")) {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 4, "unexpected Java boundary case: {line}");
        let x = f64::from_bits(u64::from_str_radix(fields[1], 16)?);
        let z = f64::from_bits(u64::from_str_radix(fields[2], 16)?);
        let expected = fields[3] == "1";
        assert_eq!(
            touches_unloaded(DVec3::new(x, 64.0, z), &visible),
            Some(expected),
            "{line}"
        );
        cases += 1;
    }
    ensure!(cases == 1225, "Java oracle returned {cases} boundary cases");
    let (mut scaled_cases, mut proven_loaded, mut proven_unloaded, mut ambiguous) = (0, 0, 0, 0);
    for line in text.lines().filter(|line| line.starts_with("S ")) {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 5, "unexpected Java scale case: {line}");
        let x = f64::from_bits(u64::from_str_radix(fields[1], 16)?);
        let z = f64::from_bits(u64::from_str_radix(fields[2], 16)?);
        let expected = fields[4] == "1";
        match player_touches_unloaded(DVec3::new(x, 64.0, z), &visible) {
            Some(actual) => {
                assert_eq!(actual, expected, "{line}");
                if actual {
                    proven_unloaded += 1;
                } else {
                    proven_loaded += 1;
                }
            }
            None => ambiguous += 1,
        }
        scaled_cases += 1;
    }
    ensure!(
        scaled_cases == 6125,
        "Java oracle returned {scaled_cases} scale cases"
    );
    ensure!(
        proven_loaded > 0 && proven_unloaded > 0 && ambiguous > 0,
        "scaled coverage did not exercise all three outcomes"
    );
    Ok(())
}
