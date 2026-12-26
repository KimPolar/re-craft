//! Natural-spawn attributes from one active world data-pack snapshot.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{
    creature_timeline::CreatureSpawnEnvironment,
    entity_category::{EntityCategory, EntityCategoryRegistry},
    mob_spawns::{NaturalMobSpawnLayer, NaturalMobSpawns, resolve_natural_mob_spawns},
    packs::{ResourceId, ResourceProvider},
    structure_spawn_overrides::{StructureSpawnOverride, StructureSpawnOverrides},
};

/// Dimension, biome and timeline inputs for one world's natural spawning.
/// The provider must already have that world's data-pack selection applied.
pub struct NaturalSpawnEnvironmentRegistry {
    environment: CreatureSpawnEnvironment,
    dimension: NaturalMobSpawns,
    biomes: BTreeMap<String, Option<NaturalMobSpawnLayer>>,
    categories: Arc<EntityCategoryRegistry>,
    structure_overrides: StructureSpawnOverrides,
}

impl NaturalSpawnEnvironmentRegistry {
    pub fn load(
        provider: &mut impl ResourceProvider,
        dimension_type: &str,
        categories: Arc<EntityCategoryRegistry>,
    ) -> Result<Self> {
        let environment =
            CreatureSpawnEnvironment::load_with_registry(provider, dimension_type, &categories)?;
        Self::prepare(provider, environment, categories)
    }

    pub fn from_definition(
        provider: &mut impl ResourceProvider,
        definition: &Value,
        categories: Arc<EntityCategoryRegistry>,
    ) -> Result<Self> {
        let environment = CreatureSpawnEnvironment::from_definition_with_registry(
            provider,
            definition,
            &categories,
        )?;
        Self::prepare(provider, environment, categories)
    }

    fn prepare(
        provider: &mut impl ResourceProvider,
        environment: CreatureSpawnEnvironment,
        categories: Arc<EntityCategoryRegistry>,
    ) -> Result<Self> {
        let dimension = resolve_natural_mob_spawns(
            environment.dimension_attributes(),
            &json!({}),
            &[],
            |id| categories.is_misc(id),
        )?;
        let mut biomes = BTreeMap::new();
        for id in provider.list_data("worldgen/biome")? {
            let name = format!("{}:{}", id.namespace, id.path);
            let layer = NaturalMobSpawnLayer::load_biome(provider, &id, |entity| {
                categories.is_misc(entity)
            })
            .with_context(|| format!("invalid natural spawn settings for biome {name}"))?;
            ensure!(
                biomes.insert(name, layer).is_none(),
                "duplicate biome identifier"
            );
        }
        ensure!(!biomes.is_empty(), "biome registry is empty");
        let structure_overrides = StructureSpawnOverrides::load(provider, &categories)?;
        Ok(Self {
            environment,
            dimension,
            biomes,
            categories,
            structure_overrides,
        })
    }

    /// Resolve the active biome and only the natural-spawn timeline tracks.
    pub fn for_biome_at(
        &self,
        biome: &str,
        clock_ticks: impl FnMut(&ResourceId) -> Option<i64>,
    ) -> Result<NaturalMobSpawns> {
        let layer = self
            .biomes
            .get(biome)
            .or_else(|| {
                (!biome.contains(':'))
                    .then(|| self.biomes.get(&format!("minecraft:{biome}")))
                    .flatten()
            })
            .with_context(|| format!("unknown biome {biome}"))?;
        let mut result = self.dimension.clone();
        if let Some(layer) = layer {
            result.apply(layer.clone());
        }
        for attributes in self.environment.sample_natural_layers(clock_ticks)? {
            if let Some(layer) = NaturalMobSpawnLayer::from_attributes(&attributes, |id| {
                self.categories.is_misc(id)
            })? {
                result.apply(layer);
            }
        }
        Ok(result)
    }

    /// This only looks up the data-pack definition; callers must separately
    /// inspect the target chunk's complete, current structure references.
    pub fn structure_override(
        &self,
        structure: &ResourceId,
        category: EntityCategory,
    ) -> Result<Option<&StructureSpawnOverride>> {
        self.structure_overrides.get(structure, category)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_core::random::LegacyRandom;

    use crate::entity_category::EntityCategory;

    struct Memory {
        data: BTreeMap<String, Value>,
        biomes: Vec<ResourceId>,
    }

    impl ResourceProvider for Memory {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            self.data
                .get(path)
                .map(serde_json::to_vec)
                .transpose()
                .map_err(Into::into)
        }

        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            match folder {
                "worldgen/biome" => Ok(self.biomes.clone()),
                "worldgen/structure" => Ok(Vec::new()),
                _ => anyhow::bail!("unexpected registry"),
            }
        }
    }

    fn categories() -> Arc<EntityCategoryRegistry> {
        use EntityCategory::{Ambient, Creature, Monster};
        Arc::new(EntityCategoryRegistry::test_registry(&[
            ("minecraft:pig", Creature),
            ("minecraft:bat", Ambient),
            ("minecraft:zombie", Monster),
            ("minecraft:skeleton", Monster),
        ]))
    }

    fn choice(settings: &NaturalMobSpawns, category: EntityCategory) -> Option<ResourceId> {
        settings
            .category(category)
            .and_then(|list| list.choose(&mut LegacyRandom::new(42)))
            .map(|(id, _)| id)
    }

    #[test]
    fn dimension_biome_and_clock_layers_are_resolved_in_order() -> Result<()> {
        let entry = |id: &str| json!({"type":id,"weight":1,"count":1});
        let frame = |id: &str, charge: f64| {
            json!({"spawns_by_category":{"monster":[entry(id)]},
                   "spawn_costs":{"minecraft:zombie":{"energy_budget":3.0,"charge":charge}}})
        };
        let definition = json!({"timelines":["example:cycle"],"attributes":{
            "gameplay/natural_mob_spawns":{
                "spawns_by_category":{"creature":[entry("minecraft:pig")]},"spawn_costs":{}
            }
        }});
        let mut provider = Memory {
            biomes: vec![
                ResourceId::parse("minecraft:plains")?,
                ResourceId::parse("example:empty")?,
            ],
            data: BTreeMap::from([
                (
                    "data/minecraft/worldgen/biome/plains.json".into(),
                    json!({"attributes":{
                        "gameplay/natural_mob_spawns":{"modifier":"overlay","argument":{
                            "spawns_by_category":{"ambient":[entry("minecraft:bat")]},"spawn_costs":{}
                        }}
                    }}),
                ),
                (
                    "data/example/worldgen/biome/empty.json".into(),
                    json!({"attributes":{
                        "gameplay/natural_mob_spawns":{"spawns_by_category":{},"spawn_costs":{}}
                    }}),
                ),
                (
                    "data/example/timeline/cycle.json".into(),
                    json!({"clock":"example:clock",
                        "period_ticks":20,"tracks":{"gameplay/natural_mob_spawns":{
                            "modifier":"overlay","keyframes":[
                                {"ticks":0,"value":frame("minecraft:zombie",0.25)},
                                {"ticks":10,"value":frame("minecraft:skeleton",0.75)}
                            ]
                        }}
                    }),
                ),
            ]),
        };
        let environment = NaturalSpawnEnvironmentRegistry::from_definition(
            &mut provider,
            &definition,
            categories(),
        )?;
        assert!(environment.for_biome_at("missing", |_| Some(0)).is_err());
        assert!(
            environment
                .for_biome_at("minecraft:plains", |_| None)
                .is_err()
        );
        let plains = environment.for_biome_at("plains", |_| Some(10))?;
        assert_eq!(
            choice(&plains, EntityCategory::Creature),
            Some(ResourceId::parse("pig")?)
        );
        assert_eq!(
            choice(&plains, EntityCategory::Ambient),
            Some(ResourceId::parse("bat")?)
        );
        assert_eq!(
            choice(&plains, EntityCategory::Monster),
            Some(ResourceId::parse("skeleton")?)
        );
        assert_eq!(
            plains.cost(&ResourceId::parse("zombie")?).unwrap().charge,
            0.75
        );
        let empty = environment.for_biome_at("example:empty", |_| Some(0))?;
        assert!(choice(&empty, EntityCategory::Creature).is_none());
        assert_eq!(
            choice(&empty, EntityCategory::Monster),
            Some(ResourceId::parse("zombie")?)
        );
        Ok(())
    }

    #[test]
    fn missing_biomes_and_unknown_entity_types_are_rejected() -> Result<()> {
        let mut provider = Memory {
            data: BTreeMap::new(),
            biomes: Vec::new(),
        };
        assert!(
            NaturalSpawnEnvironmentRegistry::from_definition(
                &mut provider,
                &json!({}),
                categories()
            )
            .is_err()
        );
        provider.biomes.push(ResourceId::parse("example:missing")?);
        assert!(
            NaturalSpawnEnvironmentRegistry::from_definition(
                &mut provider,
                &json!({}),
                categories()
            )
            .is_err()
        );
        provider.data.insert(
            "data/example/worldgen/biome/missing.json".into(),
            json!({"attributes":{
                "gameplay/natural_mob_spawns":{"spawns_by_category":{"monster":[
                    {"type":"example:unknown","weight":1,"count":1}
                ]},"spawn_costs":{}}
            }}),
        );
        assert!(
            NaturalSpawnEnvironmentRegistry::from_definition(
                &mut provider,
                &json!({}),
                categories()
            )
            .is_err()
        );
        Ok(())
    }
}
