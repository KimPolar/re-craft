//! Prepare the data packs selected on the create-world screen.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use native_resources::{
    datapack_snapshot::DataPackSnapshot, datapacks::DataPackSettings, packs::ResourceStack,
    world_presets::WorldPresets,
};

pub(crate) struct CreationPacks {
    pub snapshot: Arc<DataPackSnapshot>,
    pub selection: DataPackSettings,
    pub selected: Vec<PathBuf>,
    pub available: Vec<PathBuf>,
    pub presets: WorldPresets,
}

impl CreationPacks {
    pub fn freeze(
        &self,
        settings: &crate::world_creation::WorldCreationSettings,
        minecraft_dir: PathBuf,
    ) -> crate::world_creation::FrozenWorldCreation {
        settings.freeze_with_snapshot(
            minecraft_dir,
            Arc::clone(&self.snapshot),
            self.selection.clone(),
        )
    }

    /// Run on a worker: pack copying, JAR access and registry loading can be slow.
    pub fn prepare(
        minecraft_dir: &Path,
        selected: &[PathBuf],
        available: &[PathBuf],
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        let selection = selection(selected, available)?;
        let paths: Vec<_> = selected.iter().chain(available).cloned().collect();
        let checkpoint = || {
            ensure!(
                !cancelled.load(Ordering::Acquire),
                "data pack selection cancelled"
            );
            Ok(())
        };
        for path in &paths {
            checkpoint()?;
            crate::pack_metadata::validate(path)
                .with_context(|| format!("cannot read data pack {}", path.display()))?;
        }
        let snapshot = Arc::new(DataPackSnapshot::capture_paths_with_checkpoint(
            &paths, checkpoint,
        )?);
        let captured = |paths: &[PathBuf]| -> Result<Vec<PathBuf>> {
            paths
                .iter()
                .map(|path| {
                    let name = path.file_name().context("data pack has no name")?;
                    snapshot
                        .pack_path(name)
                        .context("imported data pack is missing")
                })
                .collect()
        };
        let selected = captured(selected)?;
        let available = captured(available)?;
        // Check the imported bytes as well: the original may have changed
        // between the preliminary metadata check and the snapshot copy.
        for path in selected.iter().chain(&available) {
            checkpoint()?;
            crate::pack_metadata::validate(path)
                .with_context(|| format!("cannot read imported data pack {}", path.display()))?;
        }
        checkpoint()?;
        let mut resources = ResourceStack::open(minecraft_dir)?;
        checkpoint()?;
        let warnings = resources.configure_snapshot_data_with_checkpoint(
            Arc::clone(&snapshot),
            &selection,
            checkpoint,
        )?;
        ensure!(warnings.is_empty(), "{}", warnings.join("; "));
        let actual = resources
            .selected_data_pack_ids()
            .context("data pack selection is unavailable")?;
        ensure!(
            actual
                == selection
                    .enabled
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            "selected data packs could not be enabled"
        );
        checkpoint()?;
        let presets = WorldPresets::load(&mut resources)?;
        checkpoint()?;
        Ok(Self {
            selected,
            available,
            snapshot,
            selection,
            presets,
        })
    }
}

fn selection(selected: &[PathBuf], available: &[PathBuf]) -> Result<DataPackSettings> {
    let mut seen = BTreeSet::new();
    let mut names = |paths: &[PathBuf]| -> Result<Vec<String>> {
        paths
            .iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .context("data pack name is missing or contains invalid Unicode")?;
                ensure!(
                    seen.insert(name.to_owned()),
                    "duplicate data pack name: {name}"
                );
                Ok(format!("file/{name}"))
            })
            .collect()
    };
    let mut enabled = vec!["vanilla".to_owned()];
    enabled.extend(names(selected)?);
    let disabled = names(available)?;
    Ok(DataPackSettings {
        enabled,
        disabled,
        enabled_features: vec!["minecraft:vanilla".to_owned()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_preserves_priority_and_disabled_packs() {
        let settings = selection(
            &[PathBuf::from("one.zip"), PathBuf::from("two")],
            &[PathBuf::from("three.zip")],
        )
        .unwrap();
        assert_eq!(settings.enabled, ["vanilla", "file/one.zip", "file/two"]);
        assert_eq!(settings.disabled, ["file/three.zip"]);
        assert_eq!(settings.enabled_features, ["minecraft:vanilla"]);
        assert!(selection(&[PathBuf::from("one/a")], &[PathBuf::from("two/a")]).is_err());
    }

    #[test]
    fn invalid_metadata_is_rejected_before_opening_the_game() {
        let source = tempfile::tempdir().unwrap();
        let pack = source.path().join("not-a-pack");
        std::fs::create_dir(&pack).unwrap();
        let error = CreationPacks::prepare(
            &source.path().join("missing-game"),
            &[pack],
            &[],
            &AtomicBool::new(false),
        )
        .err()
        .unwrap();
        assert!(format!("{error:#}").contains("pack.mcmeta"));
    }

    #[test]
    #[ignore = "requires the user's Minecraft Java Edition 26.3 installation"]
    fn imported_packs_remain_available_and_supply_world_presets() {
        use native_resources::packs::ResourceProvider;
        use std::io::Write;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let source = tempfile::tempdir().unwrap();
        let pack = source.path().join("custom");
        let tags = pack.join("data/minecraft/tags/worldgen/world_preset");
        let presets = pack.join("data/example/worldgen/world_preset");
        std::fs::create_dir_all(&tags).unwrap();
        std::fs::create_dir_all(&presets).unwrap();
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"description":"custom","min_format":121,"max_format":121}}"#,
        )
        .unwrap();
        std::fs::write(
            tags.join("normal.json"),
            br#"{"values":["example:custom"]}"#,
        )
        .unwrap();
        std::fs::write(presets.join("custom.json"), b"{}").unwrap();
        let write_zip = |path: &Path, entry: &str| {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("pack.mcmeta", options).unwrap();
            zip.write_all(br#"{"pack":{"description":"zip","min_format":121,"max_format":121}}"#)
                .unwrap();
            zip.start_file(entry, options).unwrap();
            zip.write_all(b"{}").unwrap();
            zip.finish().unwrap();
        };
        let enabled_zip = source.path().join("enabled.zip");
        let disabled_zip = source.path().join("disabled.zip");
        write_zip(
            &enabled_zip,
            "data/example/worldgen/world_preset/from_zip.json",
        );
        write_zip(
            &disabled_zip,
            "data/example/worldgen/world_preset/disabled.json",
        );
        let imported = CreationPacks::prepare(
            &game,
            &[pack.clone(), enabled_zip.clone()],
            std::slice::from_ref(&disabled_zip),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            imported.selection.enabled,
            ["vanilla", "file/custom", "file/enabled.zip"]
        );
        assert_eq!(imported.selection.disabled, ["file/disabled.zip"]);
        assert!(
            imported
                .presets
                .normal
                .iter()
                .any(|preset| { preset.namespace == "example" && preset.path == "custom" })
        );
        std::fs::remove_dir_all(&pack).unwrap();
        std::fs::remove_file(enabled_zip).unwrap();
        std::fs::remove_file(disabled_zip).unwrap();
        assert!(imported.selected[0].is_dir());
        assert!(imported.selected[1].is_file());
        assert!(imported.available[0].is_file());
        let mut resources = ResourceStack::open(&game).unwrap();
        assert!(
            resources
                .configure_snapshot_data(Arc::clone(&imported.snapshot), &imported.selection)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            resources
                .read_data("data/example/worldgen/world_preset/custom.json")
                .unwrap()
                .unwrap(),
            b"{}"
        );
        assert!(
            resources
                .read_data("data/example/worldgen/world_preset/from_zip.json")
                .unwrap()
                .is_some()
        );
        assert!(
            resources
                .read_data("data/example/worldgen/world_preset/disabled.json")
                .unwrap()
                .is_none()
        );
        let reopened = CreationPacks::prepare(
            &game,
            &imported.selected,
            &imported.available,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(reopened.selection, imported.selection);
        assert_eq!(reopened.presets.normal, imported.presets.normal);
    }

    #[test]
    #[ignore = "requires the user's Minecraft Java Edition 26.3 installation"]
    fn frozen_selection_reuses_the_same_snapshot_for_both_generators() -> Result<()> {
        use native_resources::packs::ResourceProvider;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir()?;
        let mut vanilla = ResourceStack::open(&game)?;
        let original = vanilla
            .read_data("data/minecraft/dimension_type/overworld.json")?
            .context("vanilla overworld dimension is missing")?;
        let mut dimension: serde_json::Value = serde_json::from_slice(&original)?;
        let make_pack = |name: &str, ambient: f32| -> Result<PathBuf> {
            let pack = temp.path().join(name);
            let folder = pack.join("data/minecraft/dimension_type");
            std::fs::create_dir_all(&folder)?;
            std::fs::write(
                pack.join("pack.mcmeta"),
                br#"{"pack":{"description":"test","min_format":121,"max_format":121}}"#,
            )?;
            let mut data = dimension.clone();
            data["ambient_light"] = serde_json::json!(ambient);
            std::fs::write(folder.join("overworld.json"), serde_json::to_vec(&data)?)?;
            Ok(pack)
        };
        let enabled = make_pack("enabled", 0.125)?;
        let disabled = make_pack("disabled", 0.75)?;
        let packs = CreationPacks::prepare(
            &game,
            std::slice::from_ref(&enabled),
            std::slice::from_ref(&disabled),
            &AtomicBool::new(false),
        )?;
        let expected = Arc::clone(&packs.snapshot);
        let selection = packs.selection.clone();
        let mut settings = crate::world_creation::WorldCreationSettings::new("Test".into());
        settings.seed = crate::chat_input::ChatInput::field("42");
        settings.generate_structures = false;
        let ordinary = packs.freeze(&settings, game.clone());
        settings.generate_structures = true;
        let structured = packs.freeze(&settings, game.clone());
        ordinary.validate()?;
        structured.validate()?;
        assert_eq!(ordinary.level.packs.as_ref(), Some(&selection));
        assert_eq!(structured.level.packs.as_ref(), Some(&selection));
        drop(packs);
        std::fs::remove_dir_all(&enabled)?;
        std::fs::remove_dir_all(&disabled)?;

        let ordinary = crate::fresh_generation::prepare(ordinary.generation)?;
        assert_eq!(ordinary.lighting.ambient_light, Some(0.125));
        let (_, mut ordinary_resources, _, _) = ordinary.into_worker_inputs();
        assert!(Arc::ptr_eq(
            &expected,
            &ordinary_resources.data_pack_snapshot().unwrap()
        ));
        let active: serde_json::Value = serde_json::from_slice(
            &ordinary_resources
                .read_data("data/minecraft/dimension_type/overworld.json")?
                .context("active dimension is missing")?,
        )?;
        assert_eq!(active["ambient_light"], serde_json::json!(0.125));
        let mut structured =
            crate::fresh_generation::prepare_with_structures(structured.generation)?;
        assert!(Arc::ptr_eq(
            &expected,
            structured.pack_snapshot.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            &expected,
            &structured.provider.data_pack_snapshot().unwrap()
        ));
        let active: serde_json::Value = serde_json::from_slice(
            &structured
                .provider
                .read_data("data/minecraft/dimension_type/overworld.json")?
                .context("active dimension is missing")?,
        )?;
        assert_eq!(active["ambient_light"], serde_json::json!(0.125));

        // A modified private snapshot must not silently become generation input.
        dimension["ambient_light"] = serde_json::json!(0.5);
        std::fs::write(
            expected
                .pack_path(std::ffi::OsStr::new("enabled"))
                .unwrap()
                .join("data/minecraft/dimension_type/overworld.json"),
            serde_json::to_vec(&dimension)?,
        )?;
        let mut settings = crate::world_creation::WorldCreationSettings::new("Test".into());
        settings.generate_structures = false;
        let altered = settings.freeze_with_snapshot(game, Arc::clone(&expected), selection);
        let error = crate::fresh_generation::prepare(altered.generation)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("snapshot changed"));
        Ok(())
    }
}
