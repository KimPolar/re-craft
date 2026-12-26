//! Structure-specific natural spawn lists from the active world data packs.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::{
    entity_category::{EntityCategory, EntityCategoryRegistry},
    mob_spawns::{MobSpawnList, category_index, parse_spawn_list, spawn_category},
    packs::{ResourceId, ResourceProvider},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StructureSpawnBounds {
    Piece,
    Full,
}

#[derive(Clone, Debug)]
pub struct StructureSpawnOverride {
    bounds: StructureSpawnBounds,
    spawns: MobSpawnList,
}

impl StructureSpawnOverride {
    pub fn bounds(&self) -> StructureSpawnBounds {
        self.bounds
    }

    /// An empty list is meaningful: it prevents this category from spawning.
    pub fn spawns(&self) -> &MobSpawnList {
        &self.spawns
    }
}

/// This is prepared from the same active pack stack as the biome settings.
/// It does not determine which structure starts are loaded or their order.
pub struct StructureSpawnOverrides {
    structures: BTreeMap<ResourceId, [Option<StructureSpawnOverride>; 8]>,
}

impl StructureSpawnOverrides {
    pub fn load(
        provider: &mut impl ResourceProvider,
        entities: &EntityCategoryRegistry,
    ) -> Result<Self> {
        let mut structures = BTreeMap::new();
        for id in provider.list_registry_data("worldgen/structure")? {
            let path = format!("data/{}/worldgen/structure/{}.json", id.namespace, id.path);
            let bytes = provider
                .read_data(&path)?
                .with_context(|| format!("missing structure {path}"))?;
            let value: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid structure {path}"))?;
            let categories = value
                .get("spawn_overrides")
                .and_then(Value::as_object)
                .with_context(|| format!("missing structure spawn overrides in {path}"))?;
            let mut overrides = std::array::from_fn(|_| None);
            for (name, value) in categories {
                let category = spawn_category(name)?;
                let bounds = match value.get("bounding_box").and_then(Value::as_str) {
                    Some("piece") => StructureSpawnBounds::Piece,
                    Some("full") => StructureSpawnBounds::Full,
                    _ => bail!("invalid spawn bounding box in {path}"),
                };
                let spawns = parse_spawn_list(
                    value
                        .get("spawns")
                        .context("missing structure spawn list")?,
                    &mut |entity| entities.is_misc(entity),
                )
                .with_context(|| format!("invalid {name} spawn override in {path}"))?;
                overrides[category_index(category)] =
                    Some(StructureSpawnOverride { bounds, spawns });
            }
            ensure!(
                structures.insert(id, overrides).is_none(),
                "duplicate structure registry identifier"
            );
        }
        Ok(Self { structures })
    }

    /// A missing category differs from an explicitly empty spawn list.
    pub fn get(
        &self,
        structure: &ResourceId,
        category: EntityCategory,
    ) -> Result<Option<&StructureSpawnOverride>> {
        let categories = self.structures.get(structure).with_context(|| {
            format!(
                "unknown structure {}:{}",
                structure.namespace, structure.path
            )
        })?;
        Ok(categories[category_index(category)].as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Data(Value);

    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok((path == "data/example/worldgen/structure/test.json")
                .then(|| serde_json::to_vec(&self.0))
                .transpose()?)
        }

        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            ensure!(folder == "worldgen/structure");
            Ok(vec![ResourceId::parse("example:test")?])
        }
    }

    fn registry() -> EntityCategoryRegistry {
        EntityCategoryRegistry::test_registry(&[
            ("minecraft:pig", EntityCategory::Creature),
            ("minecraft:zombie", EntityCategory::Monster),
            ("minecraft:item", EntityCategory::Misc),
        ])
    }

    #[test]
    fn loads_empty_and_weighted_overrides_and_rejects_unknown_input() -> Result<()> {
        let id = ResourceId::parse("example:test")?;
        let mut data = Data(json!({"spawn_overrides":{
            "monster":{"bounding_box":"piece","spawns":[
                {"type":"minecraft:zombie","weight":3,"count":2},
                {"type":"minecraft:item","weight":1,"count":1}
            ]},
            "creature":{"bounding_box":"full","spawns":[]}
        }}));
        let overrides = StructureSpawnOverrides::load(&mut data, &registry())?;
        let monster = overrides.get(&id, EntityCategory::Monster)?.unwrap();
        assert_eq!(monster.bounds(), StructureSpawnBounds::Piece);
        assert!(!monster.spawns().is_empty());
        let creature = overrides.get(&id, EntityCategory::Creature)?.unwrap();
        assert_eq!(creature.bounds(), StructureSpawnBounds::Full);
        assert!(creature.spawns().is_empty());
        assert!(overrides.get(&id, EntityCategory::Ambient)?.is_none());
        assert!(
            overrides
                .get(
                    &ResourceId::parse("example:unknown")?,
                    EntityCategory::Monster
                )
                .is_err()
        );

        for invalid in [
            json!({}),
            json!({"spawn_overrides":{"unknown":{"bounding_box":"full","spawns":[]}}}),
            json!({"spawn_overrides":{"monster":{"bounding_box":"invalid","spawns":[]}}}),
            json!({"spawn_overrides":{"monster":{"bounding_box":"piece","spawns":[
                {"type":"example:unknown","weight":1,"count":1}
            ]}}}),
        ] {
            assert!(StructureSpawnOverrides::load(&mut Data(invalid), &registry()).is_err());
        }
        Ok(())
    }
}
