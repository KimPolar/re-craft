//! Density-cost accounting for one Java natural-spawning pass.
//!
//! The caller must supply the active spawn settings for each entity position
//! and include the same eligible live entities in Java's iteration order.

use glam::IVec3;
use native_resources::{mob_spawns::NaturalMobSpawns, packs::ResourceId};

#[derive(Clone, Debug)]
struct PointCharge {
    position: IVec3,
    charge: f64,
}

#[derive(Clone, Debug)]
struct LastCheck {
    position: IVec3,
    entity: ResourceId,
    charge: f64,
}

/// Tracks charges in insertion order. Reordering the sum would change Java's
/// floating-point result and can alter a spawn decision near its budget.
#[derive(Clone, Debug, Default)]
pub struct SpawnPotential {
    charges: Vec<PointCharge>,
    last_check: Option<LastCheck>,
}

impl SpawnPotential {
    /// Add a charge from an already eligible entity. Java ignores both signs
    /// of zero but keeps other values, including non-finite values.
    pub fn add_charge(&mut self, position: IVec3, charge: f64) {
        if charge != 0.0 {
            self.charges.push(PointCharge { position, charge });
        }
    }

    pub fn add_existing(
        &mut self,
        position: IVec3,
        entity: &ResourceId,
        settings: &NaturalMobSpawns,
    ) {
        let charge = settings.cost(entity).map_or(0.0, |cost| cost.charge);
        self.add_charge(position, charge);
    }

    /// Match PotentialCalculator, including its positive infinity for a
    /// coincident stored point regardless of the stored charge's sign.
    pub fn energy_change(&self, position: IVec3, charge: f64) -> f64 {
        if charge == 0.0 {
            return 0.0;
        }
        let mut potential = 0.0;
        for point in &self.charges {
            let dx = f64::from(point.position.x) - f64::from(position.x);
            let dy = f64::from(point.position.y) - f64::from(position.y);
            let dz = f64::from(point.position.z) - f64::from(position.z);
            let distance_squared = (dx * dx + dy * dy) + dz * dz;
            potential += if distance_squared == 0.0 {
                f64::INFINITY
            } else {
                point.charge / distance_squared.sqrt()
            };
        }
        potential * charge
    }

    /// Java caches the last checked charge even when the budget rejects it.
    pub fn can_spawn(
        &mut self,
        position: IVec3,
        entity: &ResourceId,
        settings: &NaturalMobSpawns,
    ) -> bool {
        let cost = settings.cost(entity);
        let charge = cost.map_or(0.0, |cost| cost.charge);
        self.last_check = Some(LastCheck {
            position,
            entity: entity.clone(),
            charge,
        });
        cost.is_none_or(|cost| self.energy_change(position, charge) <= cost.energy_budget)
    }

    /// Finalization can move or replace an entity. Reuse the cached charge
    /// only for the exact type and block position that Java last checked.
    pub fn after_spawn(
        &mut self,
        position: IVec3,
        entity: &ResourceId,
        settings: &NaturalMobSpawns,
    ) {
        let charge = self
            .last_check
            .as_ref()
            .filter(|last| last.position == position && last.entity == *entity)
            .map_or_else(
                || settings.cost(entity).map_or(0.0, |cost| cost.charge),
                |last| last.charge,
            );
        self.add_charge(position, charge);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_resources::mob_spawns::NaturalMobSpawnLayer;
    use serde_json::json;

    fn settings(charge: Option<f64>) -> NaturalMobSpawns {
        let costs = charge.map_or_else(
            || json!({}),
            |charge| json!({"minecraft:pig":{"energy_budget":100.0,"charge":charge}}),
        );
        let value = json!({"gameplay/natural_mob_spawns":{
            "spawns_by_category":{}, "spawn_costs":costs
        }});
        let mut result = NaturalMobSpawns::default();
        result.apply(
            NaturalMobSpawnLayer::from_attributes(&value, |_| Some(false))
                .unwrap()
                .unwrap(),
        );
        result
    }

    #[test]
    fn coincident_charge_and_zero_follow_java() {
        let mut potential = SpawnPotential::default();
        potential.add_charge(IVec3::ZERO, -2.0);
        assert_eq!(potential.energy_change(IVec3::ZERO, 1.0), f64::INFINITY);
        assert_eq!(
            potential.energy_change(IVec3::ZERO, -1.0),
            f64::NEG_INFINITY
        );
        assert_eq!(potential.energy_change(IVec3::ZERO, -0.0).to_bits(), 0);
    }

    #[test]
    fn finalization_reuses_only_the_last_matching_check() {
        let pig = ResourceId::parse("minecraft:pig").unwrap();
        let mut potential = SpawnPotential::default();
        assert!(potential.can_spawn(IVec3::ZERO, &pig, &settings(Some(2.0))));
        potential.after_spawn(IVec3::ZERO, &pig, &settings(Some(5.0)));
        assert_eq!(potential.energy_change(IVec3::X, 1.0), 2.0);
        potential.after_spawn(IVec3::Y, &pig, &settings(Some(5.0)));
        assert!(potential.energy_change(IVec3::ZERO, 1.0).is_infinite());
        let mut absent = SpawnPotential::default();
        assert!(absent.can_spawn(IVec3::ZERO, &pig, &settings(None)));
        absent.after_spawn(IVec3::ZERO, &pig, &settings(Some(5.0)));
        assert_eq!(absent.energy_change(IVec3::X, 1.0), 0.0);
    }
}
