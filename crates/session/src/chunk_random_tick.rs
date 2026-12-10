//! The per-chunk precipitation draws that precede block random ticks.

use anyhow::{Context, Result};
use glam::IVec3;
use native_core::random::{BlockRandomPosition, LegacyRandom};
use native_world::loaded::ChunkPos;

/// Invoke the precipitation callback for each successful Java 26.3 roll.
/// The callback may stop the pass if a weather effect cannot be represented.
pub(crate) fn precipitation_rolls(
    random: &mut LegacyRandom,
    positions: &mut BlockRandomPosition,
    chunk: ChunkPos,
    speed: u32,
    mut tick: impl FnMut(IVec3, &mut LegacyRandom) -> Result<()>,
) -> Result<()> {
    let x = chunk
        .x
        .checked_mul(16)
        .context("random tick chunk x overflow")?;
    let z = chunk
        .z
        .checked_mul(16)
        .context("random tick chunk z overflow")?;
    for _ in 0..speed {
        if random.next_int_bound(48).expect("positive bound") == 0 {
            let [dx, dy, dz] = positions.next_section_offset();
            let x = x.checked_add(dx).context("random tick x overflow")?;
            let z = z.checked_add(dz).context("random tick z overflow")?;
            tick(IVec3::new(x, dy, z), random)?;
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
    fn per_chunk_rolls_and_section_order_match_java() -> Result<()> {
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
        let source = temp.path().join("ChunkRandomTickOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/ChunkRandomTickOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "chunk tick oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("ChunkRandomTickOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "chunk tick oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("T "))
            .collect();
        ensure!(
            rows.len() == 2_304,
            "unexpected chunk tick oracle row count"
        );
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 8, "invalid oracle row: {row}");
            let speed: u32 = fields[1].parse()?;
            let seed: i64 = fields[2].parse()?;
            let position_seed: i32 = fields[3].parse()?;
            let pattern: usize = fields[4].parse()?;
            let masks = [[0, 0], [1, 5], [6, 2]][pattern];
            let chunks = [ChunkPos { x: -2, z: 3 }, ChunkPos { x: 5, z: -7 }];
            let mut random = LegacyRandom::new(seed);
            let mut positions = BlockRandomPosition::new(position_seed);
            let mut events = Vec::new();
            for (index, chunk) in chunks.into_iter().enumerate() {
                precipitation_rolls(&mut random, &mut positions, chunk, speed, |position, _| {
                    events.push(format!("P{}", coords(position)));
                    Ok(())
                })?;
                for section in 0..3 {
                    if masks[index] & (1 << section) == 0 {
                        continue;
                    }
                    for _ in 0..speed {
                        let [x, y, z] = positions.next_section_offset();
                        events.push(format!(
                            "B{}",
                            coords(IVec3::new(
                                chunk.x * 16 + x,
                                (section - 1) * 16 + y,
                                chunk.z * 16 + z,
                            ))
                        ));
                    }
                }
            }
            let actual = if events.is_empty() {
                "-".into()
            } else {
                events.join(";")
            };
            assert_eq!(actual, fields[5], "{row}");
            assert_eq!(random.next_int(), fields[6].parse::<i32>()?, "{row}");
            assert_eq!(
                coords(IVec3::from_array(positions.next_section_offset())),
                fields[7],
                "{row}"
            );
        }
        Ok(())
    }
}
