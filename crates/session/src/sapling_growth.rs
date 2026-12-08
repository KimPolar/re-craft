//! Immutable, active-data-pack inputs for live sapling growth.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use native_resources::{
    block_registry::GeneratedBlockRegistry,
    ore_feature::OreBlockTags,
    packs::{ResourceId, ResourceProvider},
    sapling_grower::{TreeGrower, VANILLA_GROWER_BLOCKS},
    tree_feature::TreeFeature,
};
use native_world::loaded::BlockState;

pub struct SaplingGrowthResources {
    flowers: OreBlockTags,
    features: BTreeMap<&'static str, SaplingFeature>,
    registry: Option<Arc<GeneratedBlockRegistry>>,
}

pub(crate) enum SaplingFeature {
    Tree {
        feature: TreeFeature<BlockState>,
        tags: Arc<OreBlockTags>,
    },
    Unsupported(String),
}

impl SaplingGrowthResources {
    /// Decode each candidate from the active stack. An unsupported feature is
    /// retained as present, so selection cannot accidentally fall back to a
    /// different tree; only that selected feature is then blocked.
    pub fn load(
        provider: &mut impl ResourceProvider,
        blocks: &BTreeSet<String>,
        registry: &GeneratedBlockRegistry,
    ) -> Result<Self> {
        let flowers = ResourceId::parse("minecraft:flowers")?;
        let flower_tags = OreBlockTags::load(provider, blocks, &BTreeSet::from([flowers]))
            .context("cannot resolve sapling flower tag")?;
        let names: BTreeSet<_> = VANILLA_GROWER_BLOCKS
            .iter()
            .filter_map(|name| TreeGrower::for_block(name))
            .flat_map(TreeGrower::feature_ids)
            .collect();
        let mut features = BTreeMap::new();
        let mut tag_sets: BTreeMap<
            BTreeSet<ResourceId>,
            std::result::Result<Arc<OreBlockTags>, String>,
        > = BTreeMap::new();
        for name in names {
            let id = ResourceId::parse(name)?;
            let path = format!("data/{}/worldgen/feature/{}.json", id.namespace, id.path);
            let Some(bytes) = provider.read_data(&path)? else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid sapling feature {name}"))?;
            let feature = TreeFeature::decode(provider, &value, &mut |value| {
                let (name, properties) = registry.resolve(value)?;
                Ok(BlockState { name, properties })
            });
            let entry = match feature {
                Ok(feature) => {
                    let mut required = feature.required_tags();
                    required.insert(ResourceId::parse("minecraft:prevents_nearby_leaf_decay")?);
                    required.insert(ResourceId::parse("minecraft:snow")?);
                    required.insert(ResourceId::parse("minecraft:supports_vegetation")?);
                    let tags = tag_sets.entry(required.clone()).or_insert_with(|| {
                        OreBlockTags::load(provider, blocks, &required)
                            .map(Arc::new)
                            .map_err(|error| format!("{error:#}"))
                    });
                    match tags {
                        Ok(tags) => SaplingFeature::Tree {
                            feature,
                            tags: Arc::clone(tags),
                        },
                        Err(error) => SaplingFeature::Unsupported(error.clone()),
                    }
                }
                Err(error) => SaplingFeature::Unsupported(format!("{error:#}")),
            };
            features.insert(name, entry);
        }
        Ok(Self {
            flowers: flower_tags,
            features,
            registry: Some(Arc::new(registry.clone())),
        })
    }

    pub(crate) fn has_feature(&self, id: &str) -> bool {
        self.features.contains_key(id)
    }

    pub(crate) fn is_flower(&self, block: &str) -> Result<bool> {
        static FLOWERS: OnceLock<ResourceId> = OnceLock::new();
        self.flowers.contains(
            FLOWERS.get_or_init(|| ResourceId::parse("minecraft:flowers").unwrap()),
            block,
        )
    }

    pub(crate) fn feature(&self, id: &str) -> Option<&SaplingFeature> {
        self.features.get(id)
    }

    pub(crate) fn registry(&self) -> Option<&GeneratedBlockRegistry> {
        self.registry.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn test_catalog(
        blocks: &BTreeSet<String>,
        flower_blocks: &[&str],
        present: &[&'static str],
    ) -> Result<Self> {
        struct Data(Vec<u8>);
        impl ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/minecraft/tags/block/flowers.json").then(|| self.0.clone()))
            }
        }
        let data = serde_json::to_vec(&serde_json::json!({ "values": flower_blocks }))?;
        let flowers = OreBlockTags::load(
            &mut Data(data),
            blocks,
            &BTreeSet::from([ResourceId::parse("minecraft:flowers")?]),
        )?;
        let features = present
            .iter()
            .copied()
            .map(|id| (id, SaplingFeature::Unsupported("test feature".into())))
            .collect();
        Ok(Self {
            flowers,
            features,
            registry: None,
        })
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use native_resources::packs::ResourceStack;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3"]
    fn loads_installed_trees_and_respects_active_overrides() -> Result<()> {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut base = ResourceStack::open(&game)?;
        let blocks = base.vanilla_block_ids()?;
        let registry = base.vanilla_generated_block_registry()?;
        let vanilla = SaplingGrowthResources::load(&mut base, &blocks, &registry)?;
        for name in ["minecraft:oak", "minecraft:birch", "minecraft:dark_oak"] {
            assert!(
                matches!(vanilla.feature(name), Some(SaplingFeature::Tree { .. })),
                "{name}"
            );
        }
        assert!(vanilla.is_flower("minecraft:dandelion")?);
        assert!(!vanilla.is_flower("minecraft:stone")?);

        struct Overrides<'a>(&'a mut ResourceStack);
        impl ResourceProvider for Overrides<'_> {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.0.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                match path {
                    "data/minecraft/worldgen/feature/oak.json" => {
                        Ok(Some(br#"{"type":"minecraft:unsupported_test"}"#.to_vec()))
                    }
                    "data/minecraft/worldgen/feature/spruce.json" => Ok(None),
                    _ => self.0.read_data(path),
                }
            }
            fn read_data_stack(&mut self, path: &str) -> Result<Vec<Vec<u8>>> {
                if path == "data/minecraft/tags/block/flowers.json" {
                    Ok(vec![
                        br#"{"replace":true,"values":["minecraft:stone"]}"#.to_vec(),
                    ])
                } else {
                    self.0.read_data_stack(path)
                }
            }
        }
        let custom = SaplingGrowthResources::load(&mut Overrides(&mut base), &blocks, &registry)?;
        assert!(matches!(
            custom.feature("minecraft:oak"),
            Some(SaplingFeature::Unsupported(_))
        ));
        assert!(!custom.has_feature("minecraft:spruce"));
        assert!(matches!(
            custom.feature("minecraft:birch"),
            Some(SaplingFeature::Tree { .. })
        ));
        assert!(custom.is_flower("minecraft:stone")?);
        assert!(!custom.is_flower("minecraft:dandelion")?);
        Ok(())
    }
}
