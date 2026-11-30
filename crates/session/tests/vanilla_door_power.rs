use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use native_session::door_power;
use native_world::loaded::BlockState;

#[test]
#[cfg(target_os = "windows")]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn door_and_trapdoor_power_callbacks_match_java() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("missing libraries")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("DoorPowerOracle.java");
    let output = temp.path().join("power.json");
    std::fs::write(&source, include_str!("java/DoorPowerOracle.java"))?;
    let compile = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("DoorPowerOracle")
        .arg(&output)
        .output()?;
    ensure!(
        run.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
    ensure!(rows.len() == 16_896, "unexpected Java door registry size");
    for row in &rows {
        let state = BlockState {
            name: row["id"].as_str().context("missing block id")?.to_owned(),
            properties: serde_json::from_value(row["before"].clone())?,
        };
        let power = row["power"].as_u64().unwrap() != 0;
        let same = row["same"].as_bool().unwrap();
        let actual = door_power::evaluate(&state, power, same);
        let mut random = native_core::random::LegacyRandom::new(42);
        if let Some(actual) = actual {
            assert_eq!(
                serde_json::to_value(&actual.state.properties)?,
                row["after"],
                "{state:?} power={power} same={same}"
            );
            assert_eq!(row["flags"].as_i64(), Some(2), "{state:?}");
            assert_eq!(
                row["water_delay"].as_i64(),
                Some(if actual.waterlogged { 5 } else { -1 }),
                "{state:?}"
            );
            let mut trace = String::new();
            if let Some(sound) = actual.sound {
                assert_eq!(row["sound"].as_str(), Some(sound), "{state:?}");
                assert_eq!(row["category"], "BLOCKS", "{state:?}");
                assert_eq!(row["volume"].as_f64(), Some(1.0), "{state:?}");
                assert_eq!(
                    (random.next_float() * 0.1 + 0.9).to_bits(),
                    (row["pitch"].as_f64().unwrap() as f32).to_bits(),
                    "{state:?}"
                );
                trace.push('S');
            } else {
                assert!(row["sound"].is_null(), "{state:?}");
            }
            if let Some(event) = actual.game_event {
                assert_eq!(
                    row["event"].as_str(),
                    event.strip_prefix("minecraft:"),
                    "{state:?}"
                );
                trace.push('E');
            } else {
                assert!(row["event"].is_null(), "{state:?}");
            }
            trace.push('B');
            if actual.waterlogged {
                trace.push('W');
            }
            assert_eq!(row["trace"].as_str(), Some(trace.as_str()), "{state:?}");
        } else {
            assert!(
                row["after"].is_null(),
                "{state:?} power={power} same={same}"
            );
            assert_eq!(row["trace"], "", "{state:?}");
        }
        assert_eq!(
            i64::from(random.next_int()),
            row["next_random"].as_i64().unwrap(),
            "{state:?}"
        );
    }
    eprintln!(
        "Compared {} Java door and trapdoor redstone callbacks",
        rows.len()
    );
    Ok(())
}
