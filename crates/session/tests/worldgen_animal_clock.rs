use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn supported_worldgen_animals_ignore_local_difficulty() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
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
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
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
    let files = [
        (
            "GeneratedFarmAnimalOracle.java",
            include_str!("java/GeneratedFarmAnimalOracle.java"),
        ),
        (
            "GeneratedHorseOracle.java",
            include_str!("java/GeneratedHorseOracle.java"),
        ),
        (
            "GeneratedSheepOracle.java",
            include_str!("java/GeneratedSheepOracle.java"),
        ),
        (
            "GeneratedTurtleOracle.java",
            include_str!("java/GeneratedTurtleOracle.java"),
        ),
        (
            "WorldgenAnimalClockOracle.java",
            include_str!("java/WorldgenAnimalClockOracle.java"),
        ),
    ];
    let mut sources = Vec::new();
    for (name, contents) in files {
        let path = temp.path().join(name);
        std::fs::write(&path, contents)?;
        sources.push(path);
    }
    let check = |command: &mut Command| -> Result<std::process::Output> {
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output)
    };
    check(
        Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .args(&sources),
    )?;
    let output = check(
        Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("WorldgenAnimalClockOracle"),
    )?;
    ensure!(
        String::from_utf8_lossy(&output.stdout).contains("checked=672"),
        "incomplete oracle run"
    );
    Ok(())
}
