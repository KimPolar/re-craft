//! Natural mob spawn entries from 26.3 environment-attribute layers.
//!
//! Callers must apply every applicable dimension, biome and timeline layer in
//! server order and independently resolve the spawn-probability attribute.
//! The creature-only API remains available for chunk-generation callers.

use anyhow::{Context, Result, bail, ensure};
use native_core::random::LegacyRandom;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    entity_category::EntityCategory,
    heightmap_tags::resolve,
    packs::{ResourceId, ResourceProvider},
    placed_feature::IntProvider,
    transforms::read_block_tag,
};

/// Resolve the active data-pack tag used by Java's empty spawn-block check.
pub fn load_prevent_mob_spawning_inside(
    provider: &mut impl ResourceProvider,
    registry: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let id = ResourceId::parse("minecraft:prevent_mob_spawning_inside")?;
    let mut raw = BTreeMap::new();
    let mut failed = BTreeSet::new();
    read_block_tag(provider, &id, &mut raw, &mut failed, 0)?;
    resolve(
        &id,
        &raw,
        registry,
        &mut BTreeMap::new(),
        &mut BTreeSet::new(),
    )
    .context("cannot resolve prevent-mob-spawning-inside tag")
}

#[derive(Clone, Debug)]
pub struct MobSpawnEntry {
    entity: ResourceId,
    count: IntProvider,
    weight: i32,
}

#[derive(Clone, Debug, Default)]
pub struct MobSpawnList {
    entries: Vec<MobSpawnEntry>,
    total_weight: i32,
}

/// The world-generation API uses the same weighted entry representation.
pub type CreatureSpawns = MobSpawnList;

/// The optional list distinguishes an undefined category from an explicitly
/// empty category, which removes inherited entries under the overlay modifier.
#[derive(Clone, Debug, Default)]
pub struct NaturalMobSpawns {
    categories: [Option<MobSpawnList>; 8],
    costs: BTreeMap<ResourceId, MobSpawnCost>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MobSpawnCost {
    pub energy_budget: f64,
    pub charge: f64,
}

#[derive(Clone, Debug)]
pub struct NaturalMobSpawnLayer {
    overlay: bool,
    settings: NaturalMobSpawns,
}

#[derive(Clone, Debug)]
pub struct CreatureSpawnLayer {
    overlay: bool,
    creatures: Option<CreatureSpawns>,
}

#[derive(Clone, Debug)]
pub struct ResolvedCreatureSpawns {
    pub probability: f32,
    pub spawns: CreatureSpawns,
}

#[derive(Clone, Copy)]
enum FloatModifier {
    Override,
    Add,
    Subtract,
    Multiply,
    Minimum,
    Maximum,
}

#[derive(Clone, Copy)]
struct ProbabilityLayer {
    modifier: FloatModifier,
    argument: f32,
}

impl ProbabilityLayer {
    fn from_attributes(attributes: &Value) -> Result<Option<Self>> {
        let attributes = attributes
            .as_object()
            .context("environment attributes must be an object")?;
        let mut result = None;
        for (name, value) in attributes {
            let id = ResourceId::parse(name)?;
            if id.namespace != "minecraft"
                || id.path != "gameplay/creature_world_gen_spawn_probability"
            {
                continue;
            }
            ensure!(
                result.is_none(),
                "duplicate creature spawn probability attribute"
            );
            let (modifier, argument) = if value.is_number() {
                (FloatModifier::Override, value)
            } else {
                let modifier = value
                    .get("modifier")
                    .and_then(Value::as_str)
                    .context("missing probability modifier")?;
                let modifier = ResourceId::parse(modifier)?;
                ensure!(
                    modifier.namespace == "minecraft",
                    "unsupported probability modifier"
                );
                let modifier = match modifier.path.as_str() {
                    "override" => FloatModifier::Override,
                    "add" => FloatModifier::Add,
                    "subtract" => FloatModifier::Subtract,
                    "multiply" => FloatModifier::Multiply,
                    "minimum" => FloatModifier::Minimum,
                    "maximum" => FloatModifier::Maximum,
                    _ => bail!("unsupported probability modifier"),
                };
                (
                    modifier,
                    value
                        .get("argument")
                        .context("missing probability argument")?,
                )
            };
            let argument = argument.as_f64().context("invalid probability argument")? as f32;
            ensure!(argument.is_finite(), "non-finite probability argument");
            result = Some(Self { modifier, argument });
        }
        Ok(result)
    }

    fn apply(self, base: f32) -> f32 {
        match self.modifier {
            FloatModifier::Override => self.argument,
            FloatModifier::Add => base + self.argument,
            FloatModifier::Subtract => base - self.argument,
            FloatModifier::Multiply => base * self.argument,
            FloatModifier::Minimum => {
                if base.is_nan() || self.argument.is_nan() {
                    f32::NAN
                } else if base == 0.0 && self.argument == 0.0 {
                    f32::from_bits(base.to_bits() | self.argument.to_bits())
                } else {
                    base.min(self.argument)
                }
            }
            FloatModifier::Maximum => {
                if base.is_nan() || self.argument.is_nan() {
                    f32::NAN
                } else if base == 0.0 && self.argument == 0.0 {
                    f32::from_bits(base.to_bits() & self.argument.to_bits())
                } else {
                    base.max(self.argument)
                }
            }
        }
    }
}

/// Resolve the two spawn attributes in Java's dimension, biome, then sampled
/// timeline order. The spawn list's biome uses the seeded full-resolution
/// lookup; the probability's biome uses the direct noise-biome lookup. Timeline
/// layers must already be sampled at the world's current clocks. Weather or
/// custom layers, if present, must be supplied afterward in their server order.
pub fn resolve_creature_spawns(
    dimension: &Value,
    spawn_biome: &Value,
    probability_biome: &Value,
    later_layers: &[Value],
    mut entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
) -> Result<ResolvedCreatureSpawns> {
    let mut spawns = CreatureSpawns::default();
    for attributes in [dimension, spawn_biome].into_iter().chain(later_layers) {
        if let Some(layer) = CreatureSpawnLayer::from_attributes(attributes, &mut entity_is_misc)? {
            spawns.apply(layer);
        }
    }
    let mut probability = 0.1_f32;
    for attributes in [dimension, probability_biome]
        .into_iter()
        .chain(later_layers)
    {
        if let Some(layer) = ProbabilityLayer::from_attributes(attributes)? {
            probability = layer.apply(probability);
        }
    }
    ensure!(!probability.is_nan(), "creature spawn probability is NaN");
    probability = probability.clamp(0.0, 0.999_999_9_f32);
    Ok(ResolvedCreatureSpawns {
        probability,
        spawns,
    })
}

/// Read only the active biome's attribute map. Other biome data is left to
/// its own consumers; pack overrides are resolved by the provider.
pub fn load_biome_spawn_attributes(
    provider: &mut impl ResourceProvider,
    biome: &ResourceId,
) -> Result<Value> {
    let path = format!(
        "data/{}/worldgen/biome/{}.json",
        biome.namespace, biome.path
    );
    let bytes = provider
        .read_data(&path)?
        .with_context(|| format!("missing biome {path}"))?;
    let value: Value =
        serde_json::from_slice(&bytes).with_context(|| format!("invalid biome {path}"))?;
    let object = value
        .as_object()
        .context("biome definition must be an object")?;
    let attributes = object
        .get("attributes")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    ensure!(attributes.is_object(), "biome attributes must be an object");
    Ok(attributes)
}

impl MobSpawnEntry {
    pub fn entity(&self) -> &ResourceId {
        &self.entity
    }

    /// NaturalSpawner samples this only after it has chosen an entry.
    pub fn sample_count(&self, random: &mut LegacyRandom) -> i32 {
        self.count.sample_legacy(random)
    }
}

impl MobSpawnList {
    /// Apply a decoded layer. Overlay replaces only explicitly defined
    /// categories; an explicitly empty creature list removes prior entries.
    pub fn apply(&mut self, layer: CreatureSpawnLayer) {
        if !layer.overlay || layer.creatures.is_some() {
            *self = layer.creatures.unwrap_or_default();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total_weight == 0
    }

    /// Java's weighted choice. The caller controls when the selected entry's
    /// count provider consumes randomness.
    pub fn choose_entry(&self, random: &mut LegacyRandom) -> Option<&MobSpawnEntry> {
        if self.is_empty() {
            return None;
        }
        let mut choice = random.next_int_bound(self.total_weight)?;
        for entry in &self.entries {
            choice -= entry.weight;
            if choice < 0 {
                return Some(entry);
            }
        }
        unreachable!("validated mob spawn weight sum")
    }

    /// The generation path chooses an entry and samples its count together.
    pub fn choose(&self, random: &mut LegacyRandom) -> Option<(ResourceId, i32)> {
        let entry = self.choose_entry(random)?;
        Some((entry.entity.clone(), entry.sample_count(random)))
    }
}

pub(crate) fn category_index(category: EntityCategory) -> usize {
    match category {
        EntityCategory::Monster => 0,
        EntityCategory::Creature => 1,
        EntityCategory::Ambient => 2,
        EntityCategory::Axolotls => 3,
        EntityCategory::UndergroundWaterCreature => 4,
        EntityCategory::WaterCreature => 5,
        EntityCategory::WaterAmbient => 6,
        EntityCategory::Misc => 7,
    }
}

pub(crate) fn spawn_category(name: &str) -> Result<EntityCategory> {
    Ok(match name {
        "monster" => EntityCategory::Monster,
        "creature" => EntityCategory::Creature,
        "ambient" => EntityCategory::Ambient,
        "axolotls" => EntityCategory::Axolotls,
        "underground_water_creature" => EntityCategory::UndergroundWaterCreature,
        "water_creature" => EntityCategory::WaterCreature,
        "water_ambient" => EntityCategory::WaterAmbient,
        "misc" => EntityCategory::Misc,
        _ => bail!("unknown mob spawn category {name}"),
    })
}

/// Resolve the mob-spawn attribute in dimension, full-resolution biome, then
/// sampled timeline and other caller-supplied layer order.
pub fn resolve_natural_mob_spawns(
    dimension: &Value,
    spawn_biome: &Value,
    later_layers: &[Value],
    mut entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
) -> Result<NaturalMobSpawns> {
    let mut result = NaturalMobSpawns::default();
    for attributes in [dimension, spawn_biome].into_iter().chain(later_layers) {
        if let Some(layer) = NaturalMobSpawnLayer::from_attributes(attributes, &mut entity_is_misc)?
        {
            result.apply(layer);
        }
    }
    Ok(result)
}

impl NaturalMobSpawns {
    pub fn apply(&mut self, layer: NaturalMobSpawnLayer) {
        if !layer.overlay {
            *self = layer.settings;
            return;
        }
        for (current, incoming) in self.categories.iter_mut().zip(layer.settings.categories) {
            if incoming.is_some() {
                *current = incoming;
            }
        }
        self.costs.extend(layer.settings.costs);
    }

    /// `None` means the category was not defined; an empty list is still a
    /// defined category and can override a preceding nonempty one.
    pub fn category(&self, category: EntityCategory) -> Option<&MobSpawnList> {
        self.categories[category_index(category)].as_ref()
    }

    pub fn cost(&self, entity: &ResourceId) -> Option<MobSpawnCost> {
        self.costs.get(entity).copied()
    }
}

fn spawn_attribute(attributes: &Value) -> Result<Option<(bool, &Value)>> {
    let attributes = attributes
        .as_object()
        .context("environment attributes must be an object")?;
    let mut attribute = None;
    for (name, value) in attributes {
        let id = ResourceId::parse(name)?;
        if id.namespace == "minecraft" && id.path == "gameplay/natural_mob_spawns" {
            ensure!(
                attribute.replace(value).is_none(),
                "duplicate natural mob spawn attribute"
            );
        }
    }
    let Some(attribute) = attribute else {
        return Ok(None);
    };
    if attribute.get("modifier").is_none() {
        return Ok(Some((false, attribute)));
    }
    let id = ResourceId::parse(
        attribute
            .get("modifier")
            .and_then(Value::as_str)
            .context("invalid spawn modifier")?,
    )?;
    ensure!(id.namespace == "minecraft", "unsupported spawn modifier");
    let overlay = match id.path.as_str() {
        "override" => false,
        "overlay" => true,
        _ => bail!("unsupported spawn modifier"),
    };
    Ok(Some((
        overlay,
        attribute
            .get("argument")
            .context("missing spawn modifier argument")?,
    )))
}

fn spawn_settings_maps(
    settings: &Value,
) -> Result<(
    &serde_json::Map<String, Value>,
    &serde_json::Map<String, Value>,
)> {
    let categories = settings
        .get("spawns_by_category")
        .and_then(Value::as_object)
        .context("missing spawn categories")?;
    let costs = settings
        .get("spawn_costs")
        .and_then(Value::as_object)
        .context("missing spawn costs")?;
    Ok((categories, costs))
}

pub(crate) fn parse_spawn_list(
    value: &Value,
    entity_is_misc: &mut impl FnMut(&ResourceId) -> Option<bool>,
) -> Result<MobSpawnList> {
    let values = value.as_array().context("mob spawns must be a list")?;
    let mut list = MobSpawnList::default();
    for value in values {
        let name = value
            .get("type")
            .and_then(Value::as_str)
            .context("missing mob type")?;
        let mut entity = ResourceId::parse(name)?;
        let misc =
            entity_is_misc(&entity).with_context(|| format!("unknown entity type {name}"))?;
        if misc {
            entity = ResourceId::parse("minecraft:pig")?;
        }
        let weight = value
            .get("weight")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .context("invalid mob spawn weight")?;
        ensure!(weight >= 0, "negative mob spawn weight");
        list.total_weight = list
            .total_weight
            .checked_add(weight)
            .context("mob spawn weight overflow")?;
        let count = IntProvider::parse(value.get("count").context("missing mob count")?, 0)?;
        list.entries.push(MobSpawnEntry {
            entity,
            count,
            weight,
        });
    }
    Ok(list)
}

impl NaturalMobSpawnLayer {
    /// Decode all vanilla categories and cost entries with the active entity
    /// registry. MISC entries use Java's pig fallback only in spawn lists.
    pub fn from_attributes(
        attributes: &Value,
        mut entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
    ) -> Result<Option<Self>> {
        let Some((overlay, value)) = spawn_attribute(attributes)? else {
            return Ok(None);
        };
        let (categories, costs) = spawn_settings_maps(value)?;
        let mut settings = NaturalMobSpawns::default();
        for (name, value) in categories {
            let category = spawn_category(name)?;
            settings.categories[category_index(category)] =
                Some(parse_spawn_list(value, &mut entity_is_misc)?);
        }
        for (name, value) in costs {
            let entity = ResourceId::parse(name)?;
            entity_is_misc(&entity).with_context(|| format!("unknown entity type {name}"))?;
            let energy_budget = value
                .get("energy_budget")
                .and_then(Value::as_f64)
                .context("invalid mob spawn energy budget")?;
            let charge = value
                .get("charge")
                .and_then(Value::as_f64)
                .context("invalid mob spawn charge")?;
            ensure!(
                energy_budget.is_finite() && charge.is_finite(),
                "mob spawn cost is not finite"
            );
            ensure!(
                settings
                    .costs
                    .insert(
                        entity,
                        MobSpawnCost {
                            energy_budget,
                            charge,
                        }
                    )
                    .is_none(),
                "duplicate mob spawn cost"
            );
        }
        Ok(Some(Self { overlay, settings }))
    }

    pub fn load_biome(
        provider: &mut impl ResourceProvider,
        biome: &ResourceId,
        entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
    ) -> Result<Option<Self>> {
        Self::from_attributes(
            &load_biome_spawn_attributes(provider, biome)?,
            entity_is_misc,
        )
    }
}

impl CreatureSpawnLayer {
    /// Decode only `gameplay/natural_mob_spawns` in one attribute map.
    /// `entity_is_misc` must consult the active entity registry: `None`
    /// rejects an unknown type, `Some(true)` models Java's pig fallback.
    pub fn from_attributes(
        attributes: &Value,
        mut entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
    ) -> Result<Option<Self>> {
        let Some((overlay, settings)) = spawn_attribute(attributes)? else {
            return Ok(None);
        };
        let (categories, _) = spawn_settings_maps(settings)?;
        let creatures = categories
            .get("creature")
            .map(|value| parse_spawn_list(value, &mut entity_is_misc))
            .transpose()?;
        Ok(Some(Self { overlay, creatures }))
    }

    pub fn load_biome(
        provider: &mut impl ResourceProvider,
        biome: &ResourceId,
        entity_is_misc: impl FnMut(&ResourceId) -> Option<bool>,
    ) -> Result<Option<Self>> {
        let path = format!(
            "data/{}/worldgen/biome/{}.json",
            biome.namespace, biome.path
        );
        let bytes = provider
            .read_data(&path)?
            .with_context(|| format!("missing biome {path}"))?;
        let biome: Value =
            serde_json::from_slice(&bytes).with_context(|| format!("invalid biome {path}"))?;
        match biome.get("attributes") {
            Some(attributes) => Self::from_attributes(attributes, entity_is_misc),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layer(value: Value) -> CreatureSpawnLayer {
        CreatureSpawnLayer::from_attributes(
            &json!({"minecraft:gameplay/natural_mob_spawns": value}),
            |_| Some(false),
        )
        .unwrap()
        .unwrap()
    }
    fn settings(creature: Option<Value>) -> Value {
        let mut categories = json!({});
        if let Some(creature) = creature {
            categories["creature"] = creature;
        }
        json!({"spawns_by_category": categories, "spawn_costs": {}})
    }
    #[test]
    fn overlay_replaces_only_defined_creatures_and_empty_choice_does_not_consume_rng() {
        let entries = json!([{"type":"minecraft:pig","weight":1,"count":4}]);
        let mut spawns = CreatureSpawns::default();
        spawns.apply(layer(settings(Some(entries))));
        spawns.apply(layer(
            json!({"modifier":"overlay","argument":settings(None)}),
        ));
        assert!(!spawns.is_empty());
        let mut random = LegacyRandom::new(42);
        assert_eq!(spawns.choose(&mut random).unwrap().1, 4);
        spawns.apply(layer(
            json!({"modifier":"overlay","argument":settings(Some(json!([])))}),
        ));
        let before = random.state();
        assert!(spawns.choose(&mut random).is_none());
        assert_eq!(random.state(), before);
    }
    #[test]
    fn malformed_entries_and_unknown_types_are_rejected() {
        for entry in [
            json!({"type":"minecraft:pig","weight":-1,"count":1}),
            json!({"type":"minecraft:pig","weight":1}),
            json!({"type":"minecraft:pig","weight":1,"count":{"type":"minecraft:uniform","min_inclusive":4,"max_inclusive":2}}),
        ] {
            let attrs = json!({"gameplay/natural_mob_spawns":settings(Some(json!([entry])))});
            assert!(CreatureSpawnLayer::from_attributes(&attrs, |_| Some(false)).is_err());
        }
        let attrs = json!({"gameplay/natural_mob_spawns":settings(Some(json!([{"type":"example:unknown","weight":1,"count":1}])))});
        assert!(CreatureSpawnLayer::from_attributes(&attrs, |_| None).is_err());
    }

    #[test]
    fn natural_layers_keep_undefined_categories_and_overlay_costs() {
        let base = json!({"gameplay/natural_mob_spawns": {
            "spawns_by_category": {
                "monster": [{"type":"minecraft:zombie","weight":3,"count":2}],
                "creature": [{"type":"minecraft:pig","weight":1,"count":4}]
            },
            "spawn_costs": {
                "minecraft:zombie": {"energy_budget":1.5,"charge":0.25},
                "minecraft:pig": {"energy_budget":2.0,"charge":0.5}
            }
        }});
        let overlay = json!({"gameplay/natural_mob_spawns": {
            "modifier":"overlay", "argument": {
                "spawns_by_category": {"monster":[]},
                "spawn_costs": {"minecraft:pig":{"energy_budget":3.0,"charge":0.75}}
            }
        }});
        let mut settings = resolve_natural_mob_spawns(&base, &overlay, &[], |_| Some(false))
            .expect("natural layers should resolve");
        assert!(
            settings
                .category(EntityCategory::Monster)
                .unwrap()
                .is_empty()
        );
        assert!(settings.category(EntityCategory::Ambient).is_none());
        let mut random = LegacyRandom::new(42);
        let entry = settings
            .category(EntityCategory::Creature)
            .unwrap()
            .choose_entry(&mut random)
            .unwrap();
        assert_eq!(entry.entity(), &ResourceId::parse("minecraft:pig").unwrap());
        assert_eq!(entry.sample_count(&mut random), 4);
        assert_eq!(
            settings.cost(&ResourceId::parse("minecraft:zombie").unwrap()),
            Some(MobSpawnCost {
                energy_budget: 1.5,
                charge: 0.25
            })
        );
        assert_eq!(
            settings.cost(&ResourceId::parse("minecraft:pig").unwrap()),
            Some(MobSpawnCost {
                energy_budget: 3.0,
                charge: 0.75
            })
        );
        let reset = NaturalMobSpawnLayer::from_attributes(
            &json!({"gameplay/natural_mob_spawns": {
                "spawns_by_category":{}, "spawn_costs":{}
            }}),
            |_| Some(false),
        )
        .unwrap()
        .unwrap();
        settings.apply(reset);
        assert!(settings.category(EntityCategory::Creature).is_none());
        assert!(
            settings
                .cost(&ResourceId::parse("minecraft:zombie").unwrap())
                .is_none()
        );
    }

    #[test]
    fn natural_layers_reject_ambiguous_or_unknown_spawn_data() {
        for bad in [
            json!({"spawns_by_category":{"unknown":[]},"spawn_costs":{}}),
            json!({"spawns_by_category":{},"spawn_costs":{"minecraft:pig":{"charge":1}}}),
            json!({"spawns_by_category":{},"spawn_costs":{
                "pig":{"energy_budget":1,"charge":1},
                "minecraft:pig":{"energy_budget":2,"charge":2}
            }}),
        ] {
            assert!(
                NaturalMobSpawnLayer::from_attributes(
                    &json!({"gameplay/natural_mob_spawns":bad}),
                    |_| Some(false)
                )
                .is_err()
            );
        }
        let unknown = json!({"gameplay/natural_mob_spawns": {
            "spawns_by_category":{"monster":[{"type":"example:unknown","weight":1,"count":1}]},
            "spawn_costs":{}
        }});
        assert!(NaturalMobSpawnLayer::from_attributes(&unknown, |_| None).is_err());
    }

    #[test]
    fn prevent_inside_tag_resolves_nested_pack_values() {
        struct Data;
        impl ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok(match path {
                    "data/minecraft/tags/block/prevent_mob_spawning_inside.json" => {
                        Some(br##"{"values":["#minecraft:rails","minecraft:air"]}"##.to_vec())
                    }
                    "data/minecraft/tags/block/rails.json" => {
                        Some(br#"{"values":["minecraft:rail"]}"#.to_vec())
                    }
                    _ => None,
                })
            }
        }
        let registry = BTreeSet::from(["minecraft:air".into(), "minecraft:rail".into()]);
        assert_eq!(
            load_prevent_mob_spawning_inside(&mut Data, &registry).unwrap(),
            registry
        );
        let incomplete = BTreeSet::from(["minecraft:air".into()]);
        assert!(load_prevent_mob_spawning_inside(&mut Data, &incomplete).is_err());
    }

    #[test]
    fn spawn_attributes_use_distinct_biomes_and_sanitize_after_all_layers() {
        let dimension = json!({"gameplay/creature_world_gen_spawn_probability": 0.8});
        let full_biome = json!({
            "gameplay/creature_world_gen_spawn_probability": 0.01,
            "gameplay/natural_mob_spawns": settings(Some(json!([{"type":"minecraft:sheep","weight":1,"count":4}]))),
        });
        let noise_biome = json!({
            "gameplay/creature_world_gen_spawn_probability": {"modifier":"add","argument":0.8},
            "gameplay/natural_mob_spawns": settings(Some(json!([{"type":"minecraft:pig","weight":1,"count":1}]))),
        });
        let later = [
            json!({"gameplay/creature_world_gen_spawn_probability":{"modifier":"subtract","argument":1.0}}),
        ];
        let resolved =
            resolve_creature_spawns(&dimension, &full_biome, &noise_biome, &later, |_| {
                Some(false)
            })
            .unwrap();
        assert_eq!(
            resolved.probability.to_bits(),
            (0.8_f32 + 0.8_f32 - 1.0_f32).to_bits()
        );
        let (id, count) = resolved.spawns.choose(&mut LegacyRandom::new(42)).unwrap();
        assert_eq!((id.path.as_str(), count), ("sheep", 4));
        assert!(resolve_creature_spawns(&json!({"gameplay/creature_world_gen_spawn_probability":{"modifier":"example:unknown","argument":1}}), &json!({}), &json!({}), &[], |_| Some(false)).is_err());
    }
}
