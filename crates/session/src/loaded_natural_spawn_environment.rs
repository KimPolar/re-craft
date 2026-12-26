//! Resolve natural-spawn attributes against the loaded session's biome and clocks.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use glam::IVec3;
use native_resources::{
    entity_category::EntityCategory,
    mob_spawns::{MobSpawnList, NaturalMobSpawns},
    natural_spawn_environment::NaturalSpawnEnvironmentRegistry,
    packs::ResourceId,
    structure_spawn_overrides::StructureSpawnBounds,
};

use super::LoadedSession;
use crate::worldgen::saved_structure_starts::RestoredStructureStart;

impl LoadedSession {
    /// Bind inputs prepared from the same active world data-pack snapshot.
    pub fn set_natural_spawn_environment(
        &mut self,
        environment: Arc<NaturalSpawnEnvironmentRegistry>,
    ) -> Result<()> {
        ensure!(
            self.tick == 0 && self.natural_spawn_environment.is_none(),
            "natural spawn environment must be installed once before ticking"
        );
        self.natural_spawn_environment = Some(environment);
        Ok(())
    }

    /// Resolve a block-position biome and the current world clocks. This does
    /// not establish holder readiness or account for structure spawn overrides.
    pub fn natural_spawn_settings_at(&self, position: IVec3) -> Result<NaturalMobSpawns> {
        let environment = self
            .natural_spawn_environment
            .as_ref()
            .context("natural spawn environment is unavailable")?;
        let biome = self.natural_spawn_biome_at(position)?;
        environment.for_biome_at(biome, |id| {
            self.world_clocks
                .iter()
                .find(|(clock, _)| clock.namespace == id.namespace && clock.path == id.path)
                .map(|(_, clock)| clock.total_ticks)
        })
    }

    /// Resolve the category list for a position using complete, current starts
    /// referenced by that position's chunk. If two different structures match,
    /// their Java identity-map order is unknown, so the result is not guessed.
    /// This does not load references, select an entry, or spawn an entity.
    pub fn natural_spawn_list_for_starts<'a>(
        &self,
        position: IVec3,
        category: EntityCategory,
        starts: impl IntoIterator<Item = (&'a ResourceId, &'a RestoredStructureStart)>,
    ) -> Result<MobSpawnList> {
        let environment = self
            .natural_spawn_environment
            .as_ref()
            .context("natural spawn environment is unavailable")?;
        let point = position.to_array();
        let mut selected: Option<(&ResourceId, &MobSpawnList)> = None;
        for (structure, start) in starts {
            let Some(override_) = environment.structure_override(structure, category)? else {
                continue;
            };
            let matches = match (override_.bounds(), start) {
                (_, RestoredStructureStart::Invalid { .. }) => false,
                (StructureSpawnBounds::Piece, RestoredStructureStart::Present { pieces, .. }) => {
                    let mut found = false;
                    for piece in pieces {
                        let bounds = piece.bounds();
                        ensure!(
                            (0..3).all(|axis| bounds.min[axis] <= bounds.max[axis]),
                            "invalid structure piece bounds"
                        );
                        found |= (0..3).all(|axis| {
                            (bounds.min[axis]..=bounds.max[axis]).contains(&point[axis])
                        });
                    }
                    found
                }
                (StructureSpawnBounds::Full, _) => {
                    start.reference_bounds(structure)?.is_some_and(|start| {
                        (0..3).all(|axis| {
                            (start.bounds.min[axis]..=start.bounds.max[axis]).contains(&point[axis])
                        })
                    })
                }
            };
            if matches {
                if let Some((previous, _)) = selected {
                    ensure!(
                        previous == structure,
                        "overlapping structure spawn overrides have unknown Java order"
                    );
                } else {
                    selected = Some((structure, override_.spawns()));
                }
            }
        }
        if let Some((_, list)) = selected {
            return Ok(list.clone());
        }
        Ok(self
            .natural_spawn_settings_at(position)?
            .category(category)
            .cloned()
            .unwrap_or_default())
    }

    fn natural_spawn_biome_at(&self, position: IVec3) -> Result<&str> {
        let seed = self
            .world
            .biome_zoom_seed()
            .context("biome world seed is unavailable")?;
        let quart = native_world::biome_zoom::quart_position(seed, position);
        let min_y = self.bounds.min_y.div_euclid(4);
        let max_y = self
            .bounds
            .max_y
            .checked_sub(1)
            .context("invalid dimension height")?
            .div_euclid(4);
        ensure!(min_y <= max_y, "invalid dimension height");
        let selected = IVec3::new(
            quart.x.checked_mul(4).context("biome X overflow")?,
            quart
                .y
                .clamp(min_y, max_y)
                .checked_mul(4)
                .context("biome Y overflow")?,
            quart.z.checked_mul(4).context("biome Z overflow")?,
        );
        self.respawn_biome(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_world::loaded::BIOME_COUNT;

    #[test]
    fn spawn_biome_uses_seeded_selection_and_retained_full_chunks() {
        let mut session = super::super::tests::session();
        let chunk_pos = session.player_chunk().unwrap();
        session.bounds.max_y = 16;
        let position = session.origin + IVec3::new(8, 4, 8);
        assert!(session.natural_spawn_biome_at(position).is_err());
        {
            let world = Arc::make_mut(&mut session.world);
            let plains = world.intern_biome("minecraft:plains".into());
            let forest = world.intern_biome("minecraft:forest".into());
            let chunk = Arc::make_mut(world.chunks.get_mut(&chunk_pos).unwrap());
            let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
            let mut biomes = Box::new([plains; BIOME_COUNT]);
            for (index, biome) in biomes.iter_mut().enumerate() {
                if index % 3 == 0 {
                    *biome = forest;
                }
            }
            section.biomes = Some(biomes);
            world.set_biome_world_seed(Some(42));
        }
        let mut expected = Vec::new();
        for x in 3..13 {
            for z in 3..13 {
                for y in [-100, 0, 7, 15, 100] {
                    let position = session.origin + IVec3::new(x, y, z);
                    let biome = session
                        .world
                        .biome_at_block_in_bounds(position.x, position.y, position.z, 0, 16)
                        .unwrap()
                        .to_owned();
                    assert_eq!(session.natural_spawn_biome_at(position).unwrap(), biome);
                    expected.push((position, biome));
                }
            }
        }
        let chunk = Arc::make_mut(&mut session.world)
            .chunks
            .remove(&chunk_pos)
            .unwrap();
        session.parked_chunks.insert(chunk_pos, chunk);
        for (position, biome) in expected {
            assert_eq!(session.natural_spawn_biome_at(position).unwrap(), biome);
        }
        Arc::make_mut(session.parked_chunks.get_mut(&chunk_pos).unwrap()).status =
            Some("minecraft:noise".into());
        assert!(session.natural_spawn_biome_at(position).is_err());
        session.bounds.max_y = 0;
        assert!(session.natural_spawn_biome_at(position).is_err());
    }
}
