//! Resolve natural-spawn attributes against the loaded session's biome and clocks.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use glam::IVec3;
use native_resources::{
    mob_spawns::NaturalMobSpawns, natural_spawn_environment::NaturalSpawnEnvironmentRegistry,
};

use super::LoadedSession;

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
