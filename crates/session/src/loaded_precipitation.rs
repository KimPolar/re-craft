//! Per-chunk precipitation rolls, with conservative handling of unknown effects.

use super::*;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
    pub(super) fn advance_chunk_precipitation(&mut self, chunk: ChunkPos) -> Result<()> {
        ensure!(
            self.random_tick_speed <= 64,
            "precipitation speed is not supported"
        );
        let mut random = self.level_random.clone();
        let mut positions = self.random_block_position;
        let result = crate::chunk_random_tick::precipitation_rolls(
            &mut random,
            &mut positions,
            chunk,
            self.random_tick_speed,
            |position| self.certify_precipitation_no_effect(position),
        );
        // Preserve the draws already performed even if a later effect is unknown.
        self.level_random = random;
        self.random_block_position = positions;
        result
    }

    fn certify_precipitation_no_effect(&self, sample: IVec3) -> Result<()> {
        ensure!(
            (-30_000_000..30_000_000).contains(&sample.x)
                && (-30_000_000..30_000_000).contains(&sample.z),
            "precipitation position is outside supported world bounds"
        );
        let chunk_pos = ChunkPos {
            x: sample.x.div_euclid(16),
            z: sample.z.div_euclid(16),
        };
        let top = self
            .spawn_heightmaps
            .get(&chunk_pos)
            .and_then(|maps| maps.highest(SpawnHeightmapKind::MotionBlocking, sample.x, sample.z))
            .and_then(|height| height.checked_add(1))
            .context("precipitation heightmap is unavailable")?;
        let below = top
            .checked_sub(1)
            .context("precipitation height overflow")?;
        let biome = self
            .world
            .biome_at_block_in_bounds(
                sample.x,
                top,
                sample.z,
                self.bounds.min_y,
                self.bounds.max_y,
            )
            .context("precipitation biome is unavailable")?;
        let climate = self
            .biome_climates
            .as_ref()
            .and_then(|climates| climates.get(biome))
            .context("precipitation climate is unavailable")?;
        let sea = self
            .generator_sea_level
            .context("precipitation sea level is unavailable")?;
        let raining = match self.can_have_weather {
            Some(false) => false,
            Some(true) => self
                .weather
                .as_ref()
                .context("weather is unavailable")?
                .is_raining(true),
            None => anyhow::bail!("weather capability is unavailable"),
        };
        let temperature = climate.temperature_at(sample.x, below, sample.z, sea);
        ensure!(
            temperature.is_finite(),
            "precipitation temperature is invalid"
        );
        if temperature < 0.15 && (self.bounds.min_y..self.bounds.max_y).contains(&below) {
            let position = BlockPosition {
                x: sample.x,
                y: below,
                z: sample.z,
            };
            ensure!(
                !pending_light_affects(&self.pending_light, position),
                "precipitation block lighting is pending"
            );
            let chunk = self
                .world
                .chunks
                .get(&chunk_pos)
                .context("precipitation chunk is unavailable")?;
            ensure!(
                chunk.block_light_correct,
                "precipitation block lighting is unavailable"
            );
            let light = self
                .world
                .light(sample.x, below, sample.z, false)
                .context("precipitation block light is unavailable")?;
            if light < 10 {
                let relative = subtract(IVec3::new(sample.x, below, sample.z), self.origin)
                    .context("precipitation position overflow")?;
                let block = self.plant_update_block(relative, &[])?;
                ensure!(
                    self.vanilla_block_ids
                        .as_ref()
                        .is_some_and(|registry| registry.contains(&block.name)),
                    "precipitation block registry is unavailable for {}",
                    block.name
                );
                if block.name == "minecraft:water" {
                    ensure!(
                        block.properties.len() == 1 && block.properties.contains_key("level"),
                        "invalid precipitation water state"
                    );
                    let fluid = FluidState::from_block(&block)
                        .map_err(anyhow::Error::msg)?
                        .context("invalid precipitation water")?;
                    ensure!(
                        !fluid.source,
                        "water freezing effects are not yet supported"
                    );
                }
            }
        }
        ensure!(
            !raining || !climate.has_precipitation,
            "rain and snow block effects are not yet supported"
        );
        Ok(())
    }

    pub(super) fn validate_precipitation_for_save(&self) -> Result<()> {
        ensure!(
            self.unresolved_precipitation.is_none(),
            "precipitation effects could not be preserved for saving: {}",
            self.unresolved_precipitation
                .as_deref()
                .unwrap_or("unknown cause")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_core::random::{BlockRandomPosition, LegacyRandom};
    use native_resources::biome_climate::{BiomeClimate, TemperatureModifier};
    use native_world::loaded::{BIOME_COUNT, LIGHT_BYTES};

    fn session(temperature: f32, raining: bool, has_precipitation: bool) -> LoadedSession {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        let world = Arc::make_mut(&mut session.world);
        world.set_biome_world_seed(Some(0));
        let biome = world.intern_biome("minecraft:test".into());
        let chunk = Arc::make_mut(world.chunks.get_mut(&home).unwrap());
        chunk.block_light_correct = true;
        let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
        section.biomes = Some(Box::new([biome; BIOME_COUNT]));
        section.block_light = Some(Box::new([0; LIGHT_BYTES]));
        let maps = SpawnHeightmaps::from_first_available(
            HeightBounds {
                min_y: 0,
                max_y: 32,
            },
            &[1; 256],
            &[1; 256],
            &[1; 256],
        )
        .unwrap();
        Arc::make_mut(&mut session.spawn_heightmaps).insert(home, Arc::new(maps));
        session.set_precipitation_environment(
            Arc::new(BTreeMap::from([(
                "minecraft:test".into(),
                BiomeClimate {
                    has_precipitation,
                    temperature,
                    modifier: TemperatureModifier::None,
                },
            )])),
            Some(63),
        );
        session.set_weather(
            Some(true),
            Some(native_persistence::world::SavedWeather {
                raining,
                ..Default::default()
            }),
            false,
        );
        session.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:water".into(),
        ])));
        session
    }

    fn sample(session: &LoadedSession) -> IVec3 {
        session.origin + IVec3::new(8, 0, 8)
    }

    #[test]
    fn dry_warm_or_non_freezing_cold_conditions_have_no_effect() -> Result<()> {
        for temperature in [0.8, 0.0] {
            let session = session(temperature, false, true);
            session.certify_precipitation_no_effect(sample(&session))?;
        }
        let session = session(0.8, true, false);
        session.certify_precipitation_no_effect(sample(&session))?;
        Ok(())
    }

    #[test]
    fn freezing_or_rain_effects_are_rejected_without_changing_blocks() -> Result<()> {
        let mut cold = session(0.0, false, true);
        let position = sample(&cold);
        let water = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        Arc::make_mut(&mut cold.world)
            .set_block_id(position.x, 0, position.z, water)
            .context("water test block is unavailable")?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        assert_eq!(cold.world.block_id(position.x, 0, position.z), Some(water));
        let home = cold.player_chunk().unwrap();
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut cold.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([0xaa; LIGHT_BYTES]));
        cold.certify_precipitation_no_effect(position)?;
        let rainy = session(0.8, true, true);
        assert!(
            rainy
                .certify_precipitation_no_effect(sample(&rainy))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn empty_chunks_still_consume_the_precipitation_roll() {
        let mut session = super::super::tests::session();
        session.set_random_tick_speed(1);
        let seed = (0..1000)
            .find(|&seed| LegacyRandom::new(seed).next_int_bound(48) != Some(0))
            .unwrap();
        session.level_random = LegacyRandom::new(seed);
        session.random_block_position = BlockRandomPosition::new(123);
        let mut expected = session.level_random.clone();
        expected.next_int_bound(48);
        session.advance_chunk_random_ticks(true);
        assert_eq!(session.level_random.next_int(), expected.next_int());
        assert_eq!(session.random_block_position, BlockRandomPosition::new(123));
        assert!(session.unresolved_precipitation.is_none());
    }

    #[test]
    fn precipitation_is_run_for_each_chunk_before_its_active_sections() {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        let east = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let ore = session.intern_block(state("minecraft:redstone_ore", &[("lit", "true")]));
        let world = Arc::make_mut(&mut session.world);
        let mut neighbor = world.chunks[&home].as_ref().clone();
        neighbor.position = east;
        world.chunks.insert(east, Arc::new(neighbor));
        world
            .set_block_id(east.x * 16 + 1, 2, east.z * 16 + 1, ore)
            .unwrap();
        session.random_tick_chunk_order = Some(Arc::from([home, east]));
        session.set_random_tick_speed(1);
        let seed = (0..1000)
            .find(|&seed| {
                let mut random = LegacyRandom::new(seed);
                random.next_int_bound(48) != Some(0) && random.next_int_bound(48) != Some(0)
            })
            .unwrap();
        session.level_random = LegacyRandom::new(seed);
        session.random_block_position = BlockRandomPosition::new(123);
        let mut expected_random = session.level_random.clone();
        expected_random.next_int_bound(48);
        expected_random.next_int_bound(48);
        let mut expected_positions = session.random_block_position;
        expected_positions.next_section_offset();
        session.advance_chunk_random_ticks(true);
        assert_eq!(session.level_random.next_int(), expected_random.next_int());
        assert_eq!(session.random_block_position, expected_positions);
        assert!(session.unresolved_precipitation.is_none());
    }

    #[test]
    fn successful_precipitation_roll_advances_the_position_before_block_sampling() {
        let mut session = session(0.8, false, true);
        let home = session.player_chunk().unwrap();
        let ore = session.intern_block(state("minecraft:redstone_ore", &[("lit", "true")]));
        Arc::make_mut(&mut session.world)
            .set_block_id(home.x * 16 + 1, 2, home.z * 16 + 1, ore)
            .unwrap();
        session.set_random_tick_speed(1);
        let seed = (0..1000)
            .find(|&seed| LegacyRandom::new(seed).next_int_bound(48) == Some(0))
            .unwrap();
        let position_seed = (0..100_000)
            .find(|&seed| {
                let mut position = BlockRandomPosition::new(seed);
                let [x, _, z] = position.next_section_offset();
                x == 8 && z == 8 && position.next_section_offset() != [1, 2, 1]
            })
            .unwrap();
        session.level_random = LegacyRandom::new(seed);
        session.random_block_position = BlockRandomPosition::new(position_seed);
        let mut expected_random = session.level_random.clone();
        expected_random.next_int_bound(48);
        let mut expected_positions = session.random_block_position;
        expected_positions.skip(2);
        session.advance_chunk_random_ticks(true);
        assert_eq!(session.level_random.next_int(), expected_random.next_int());
        assert_eq!(session.random_block_position, expected_positions);
        assert!(
            session.unresolved_precipitation.is_none(),
            "{:?}",
            session.unresolved_precipitation
        );
    }

    #[test]
    fn unknown_precipitation_blocks_saving_even_after_speed_changes() {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        session.set_random_tick_speed(1);
        let seed = (0..1000)
            .find(|&seed| LegacyRandom::new(seed).next_int_bound(48) == Some(0))
            .unwrap();
        session.level_random = LegacyRandom::new(seed);
        let mut expected = session.level_random.clone();
        expected.next_int_bound(48);
        let mut positions = session.random_block_position;
        positions.next_section_offset();
        session.advance_chunk_random_ticks(true);
        assert_eq!(session.level_random.next_int(), expected.next_int());
        assert_eq!(session.random_block_position, positions);
        assert!(session.unresolved_precipitation.is_some());
        assert!(
            session
                .draft_block_ticks(home)
                .unwrap_err()
                .to_string()
                .contains("precipitation")
        );
        session.set_random_tick_speed(0);
        session.advance_chunk_random_ticks(true);
        assert!(session.validate_precipitation_for_save().is_err());
    }
}
