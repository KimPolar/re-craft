//! The spawning-chunk pass when the mob spawning game rule is disabled.

use anyhow::{Context, Result};
use glam::IVec3;
use native_core::random::{BlockRandomPosition, LegacyRandom};
use native_world::loaded::ChunkPos;

pub(crate) fn tick(
    chunks: &mut [ChunkPos],
    random: &mut LegacyRandom,
    positions: &mut BlockRandomPosition,
    mut enter_chunk: impl FnMut(ChunkPos),
    mut entity_ticking: impl FnMut(ChunkPos) -> bool,
    mut weather: impl FnMut() -> Result<(bool, bool)>,
    mut lightning: impl FnMut(IVec3) -> Result<()>,
) -> Result<()> {
    crate::simulation_player::PlayerSimulation::shuffle_spawning_chunks(chunks, random);
    for &chunk in chunks.iter() {
        // ServerChunkCache.tickSpawningChunk increments inhabited time even
        // when the chunk is outside the entity-ticking range.
        enter_chunk(chunk);
        if !entity_ticking(chunk) {
            continue;
        }
        let (raining, thundering) = weather()?;
        if !raining || !thundering {
            continue;
        }
        if random.next_int_bound(100_000).expect("positive bound") == 0 {
            let x = chunk
                .x
                .checked_mul(16)
                .context("lightning chunk x overflow")?;
            let z = chunk
                .z
                .checked_mul(16)
                .context("lightning chunk z overflow")?;
            let [dx, y, dz] = positions.next_section_offset();
            let x = x.checked_add(dx).context("lightning x overflow")?;
            let z = z.checked_add(dz).context("lightning z overflow")?;
            lightning(IVec3::new(x, y, z))?;
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use anyhow::ensure;
    use std::{path::PathBuf, process::Command};

    fn coords(position: IVec3) -> String {
        format!("{},{},{}", position.x, position.y, position.z)
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn inhabited_time_and_dirty_state_match_java_chunk_ticks() -> Result<()> {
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
        let source = temp.path().join("InhabitedTimeOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/InhabitedTimeOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "inhabited-time oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("InhabitedTimeOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "inhabited-time oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        ensure!(
            rows.len() == 80,
            "unexpected inhabited-time oracle row count"
        );
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 9, "invalid oracle row: {row}");
            let initial: i64 = fields[1].parse()?;
            let ticks: usize = fields[2].parse()?;
            let ticking: bool = fields[3].parse()?;
            let dirty: bool = fields[4].parse()?;
            let expected: i64 = fields[5].parse()?;
            let mut chunks = [ChunkPos { x: 0, z: 0 }];
            let mut random = LegacyRandom::new(42);
            let mut positions = BlockRandomPosition::new(0);
            let mut inhabited = 0_i64;
            let mut weather_calls = 0;
            for _ in 0..ticks {
                tick(
                    &mut chunks,
                    &mut random,
                    &mut positions,
                    |_| inhabited = inhabited.wrapping_add(1),
                    |_| ticking,
                    || {
                        weather_calls += 1;
                        Ok((false, false))
                    },
                    |_| anyhow::bail!("unexpected lightning"),
                )?;
            }
            assert_eq!(initial.wrapping_add(inhabited), expected, "{row}");
            assert_eq!(fields[6].parse::<bool>()?, dirty, "{row}");
            assert_eq!(fields[7].parse::<bool>()?, dirty, "{row}");
            assert_eq!(weather_calls, fields[8].parse::<usize>()?, "{row}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn shuffle_and_thunder_rolls_match_java() -> Result<()> {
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
        let source = temp.path().join("DisabledMobSpawnPhaseOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/DisabledMobSpawnPhaseOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "spawning oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("DisabledMobSpawnPhaseOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "spawning oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        ensure!(rows.len() == 144, "unexpected spawning oracle row count");
        let original = [
            ChunkPos { x: -2, z: 3 },
            ChunkPos { x: 0, z: 0 },
            ChunkPos { x: 5, z: -7 },
            ChunkPos { x: -1, z: -1 },
        ];
        let mut strikes = 0;
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 10, "invalid oracle row: {row}");
            let seed: i64 = fields[1].parse()?;
            let position_seed: i32 = fields[2].parse()?;
            let weather: u32 = fields[3].parse()?;
            let mask: u32 = fields[4].parse()?;
            let mut chunks = original;
            let mut random = LegacyRandom::new(seed);
            let mut positions = BlockRandomPosition::new(position_seed);
            let mut visited = Vec::new();
            let mut strike = None;
            let result = tick(
                &mut chunks,
                &mut random,
                &mut positions,
                |_| {},
                |chunk| {
                    let index = original.iter().position(|&value| value == chunk).unwrap();
                    let active = mask & (1 << index) != 0;
                    if active {
                        visited.push(index.to_string());
                    }
                    active
                },
                || Ok((weather & 1 != 0, weather & 2 != 0)),
                |position| {
                    strike = Some(position);
                    anyhow::bail!("lightning")
                },
            );
            let order = chunks
                .iter()
                .map(|chunk| {
                    original
                        .iter()
                        .position(|value| value == chunk)
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(",");
            let visits = if visited.is_empty() {
                "-".into()
            } else {
                visited.join(",")
            };
            assert_eq!(order, fields[5], "{row}");
            assert_eq!(visits, fields[6], "{row}");
            assert_eq!(
                strike.map_or_else(|| "-".into(), coords),
                fields[7],
                "{row}"
            );
            assert_eq!(result.is_err(), strike.is_some(), "{row}");
            assert_eq!(random.next_int(), fields[8].parse::<i32>()?, "{row}");
            assert_eq!(
                coords(IVec3::from_array(positions.next_section_offset())),
                fields[9],
                "{row}"
            );
            strikes += usize::from(strike.is_some());
        }
        ensure!(strikes > 0, "oracle did not exercise lightning");
        Ok(())
    }
}
