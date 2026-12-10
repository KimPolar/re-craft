use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

use anyhow::Result;
use native_resources::{
    datapack_snapshot::DataPackSnapshot,
    datapacks::DataPackSettings,
    packs::{ResourceProvider, ResourceStack},
};

struct Unknown;
impl ResourceProvider for Unknown {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[test]
fn providers_without_world_context_report_unknown_flags() {
    assert_eq!(Unknown.enabled_world_features(), None);
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3"]
fn resource_stack_tracks_selected_world_features() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut stack = ResourceStack::open(&game).unwrap();
    let vanilla = BTreeSet::from(["minecraft:vanilla".to_owned()]);
    assert_eq!(stack.enabled_world_features(), Some(&vanilla));
    let world = tempfile::tempdir().unwrap();
    let empty = DataPackSettings {
        enabled: Vec::new(),
        disabled: Vec::new(),
        enabled_features: Vec::new(),
    };
    stack.configure_world_data(world.path(), &empty).unwrap();
    assert_eq!(stack.enabled_world_features(), Some(&BTreeSet::new()));
    let invalid = DataPackSettings {
        enabled_features: vec!["example:unknown".into()],
        ..empty.clone()
    };
    assert!(stack.configure_world_data(world.path(), &invalid).is_err());
    assert_eq!(stack.enabled_world_features(), Some(&BTreeSet::new()));
    let settings = DataPackSettings {
        enabled: vec!["vanilla".into()],
        enabled_features: vanilla.iter().cloned().collect(),
        ..empty
    };
    let snapshot = Arc::new(DataPackSnapshot::capture(world.path()).unwrap());
    stack.configure_snapshot_data(snapshot, &settings).unwrap();
    assert_eq!(stack.enabled_world_features(), Some(&vanilla));
}
