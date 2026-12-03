use anyhow::{Result, ensure};
use native_core::random::LegacyRandom;
use native_resources::sapling_grower::{GrowerWorld, TreeGrower};
use serde_json::Value;
use std::{path::PathBuf, process::Command};

const BLOCKS: [&str; 11] = [
    "minecraft:oak_sapling",
    "minecraft:spruce_sapling",
    "minecraft:mangrove_propagule",
    "minecraft:azalea",
    "minecraft:birch_sapling",
    "minecraft:jungle_sapling",
    "minecraft:acacia_sapling",
    "minecraft:cherry_sapling",
    "minecraft:dark_oak_sapling",
    "minecraft:pale_oak_sapling",
    "minecraft:poplar_sapling",
];

struct World {
    flowers: bool,
    pattern: u8,
    mode: u8,
}
impl GrowerWorld for World {
    fn has_feature(&mut self, id: &str) -> Result<bool> {
        let mega = id.starts_with("minecraft:mega_")
            || matches!(id, "minecraft:dark_oak" | "minecraft:pale_oak_bonemeal");
        Ok(match self.mode {
            0 => true,
            1 => false,
            2 => !mega,
            3 => mega,
            _ => anyhow::bail!("invalid feature registry mode"),
        })
    }
    fn same_sapling(&mut self, x: i32, z: i32) -> Result<bool> {
        Ok((x == 0 && z == 0)
            || (self.pattern == 3 && (-1..=1).contains(&x) && (-1..=1).contains(&z))
            || (self.pattern == 1 && (0..=1).contains(&x) && (0..=1).contains(&z))
            || (self.pattern == 2 && (-1..=0).contains(&x) && (-1..=0).contains(&z)))
    }
    fn has_flowers(&mut self) -> Result<bool> {
        Ok(self.flowers)
    }
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn all_tree_growers_match_java_feature_choice_and_random_state() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing libraries"))?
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
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
        ))
        .join("bin");
    let source = temp.path().join("SaplingSelectionOracle.java");
    std::fs::write(&source, include_str!("java/SaplingSelectionOracle.java"))?;
    let compile = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compile.status.success(),
        "Java compilation: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("SaplingSelectionOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let mut total = 0;
    let mut outcomes = [0, 0, 0];
    for line in std::str::from_utf8(&output.stdout)?
        .lines()
        .filter_map(|line| line.strip_prefix("G "))
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 9, "invalid Java result: {line}");
        let species: usize = fields[0].parse()?;
        let mut world = World {
            flowers: fields[1] == "1",
            pattern: fields[2].parse()?,
            mode: fields[3].parse()?,
        };
        let seed: i64 = fields[4].parse()?;
        let mut random = LegacyRandom::new(seed);
        let selected = TreeGrower::for_block(BLOCKS[species])
            .unwrap()
            .select(&mut world, &mut random)?;
        let (feature, origin, removed) = match selected {
            None => {
                outcomes[0] += 1;
                ("-".to_owned(), "-".to_owned(), "-".to_owned())
            }
            Some(choice) => {
                outcomes[if choice.large { 2 } else { 1 }] += 1;
                let [x, z] = choice.offset;
                let removed = if choice.large {
                    format!("{x},{z};{},{z};{x},{};{},{}", x + 1, z + 1, x + 1, z + 1)
                } else {
                    "0,0".to_owned()
                };
                (choice.feature.to_owned(), format!("{x},{z}"), removed)
            }
        };
        assert_eq!(feature, fields[5], "{line}");
        assert_eq!(origin, fields[6], "{line}");
        assert_eq!(removed, fields[7], "{line}");
        assert_eq!(random.next_int(), fields[8].parse::<i32>()?, "{line}");
        total += 1;
    }
    assert_eq!(total, 11 * 2 * 4 * 4 * 5);
    assert!(outcomes.into_iter().all(|n| n > 0));
    Ok(())
}
