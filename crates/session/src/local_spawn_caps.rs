//! Java 26.3 local mob caps for a single player.

use native_resources::entity_category::EntityCategory;

use crate::natural_spawn::{CATEGORIES, category_properties};

fn index(category: EntityCategory) -> usize {
    CATEGORIES
        .iter()
        .position(|&candidate| candidate == category)
        .unwrap_or(7)
}

/// One NaturalSpawner pass. The caller must establish whether the player is
/// near each queried chunk using the matching simulation and holder state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalSpawnCaps {
    counts: Option<[i32; 8]>,
}

impl LocalSpawnCaps {
    pub fn add_mob(&mut self, category: EntityCategory, player_near_chunk: bool) {
        if !player_near_chunk {
            return;
        }
        let counts = self.counts.get_or_insert([0; 8]);
        let i = index(category);
        counts[i] = counts[i].wrapping_add(1);
    }

    pub fn can_spawn(&self, category: EntityCategory, player_near_chunk: bool) -> bool {
        if !player_near_chunk {
            return false;
        }
        self.counts.as_ref().is_none_or(|counts| {
            counts[index(category)] < category_properties(category).max_per_chunk
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_cap_tracks_only_nearby_mobs_and_requires_a_nearby_player() {
        let mut caps = LocalSpawnCaps::default();
        assert!(!caps.can_spawn(EntityCategory::Monster, false));
        assert!(caps.can_spawn(EntityCategory::Misc, true));
        caps.add_mob(EntityCategory::Monster, false);
        assert!(caps.can_spawn(EntityCategory::Misc, true));
        for _ in 0..70 {
            caps.add_mob(EntityCategory::Monster, true);
        }
        assert!(!caps.can_spawn(EntityCategory::Monster, true));
        assert!(caps.can_spawn(EntityCategory::Creature, true));
        assert!(!caps.can_spawn(EntityCategory::Misc, true));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn single_player_local_caps_match_java() -> anyhow::Result<()> {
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
        let source = temp.path().join("LocalSpawnCapsOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/LocalSpawnCapsOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "local caps oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("LocalSpawnCapsOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "local caps oracle failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("L "))
            .collect();
        ensure!(rows.len() == 832, "unexpected Java local caps row count");
        let categories = CATEGORIES
            .into_iter()
            .chain([EntityCategory::Misc])
            .collect::<Vec<_>>();
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 6, "invalid local caps row: {row}");
            let added = *categories
                .iter()
                .find(|category| category.as_str() == fields[1])
                .context("unknown added category")?;
            let amount: usize = fields[2].parse()?;
            let queried = *categories
                .iter()
                .find(|category| category.as_str() == fields[3])
                .context("unknown queried category")?;
            let mut caps = LocalSpawnCaps::default();
            caps.add_mob(EntityCategory::Monster, false);
            for _ in 0..amount {
                caps.add_mob(added, true);
            }
            assert_eq!(
                caps.can_spawn(queried, true),
                fields[4].parse::<bool>()?,
                "{row}"
            );
            assert_eq!(
                caps.can_spawn(queried, false),
                fields[5].parse::<bool>()?,
                "{row}"
            );
        }
        Ok(())
    }
}
