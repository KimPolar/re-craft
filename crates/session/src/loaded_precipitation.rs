//! Per-chunk precipitation rolls, with conservative handling of unknown effects.

use super::*;
use anyhow::{Context, Result, ensure};

fn valid_liquid_level(block: &BlockState) -> bool {
    block.properties.len() == 1
        && block.properties.get("level").is_some_and(|level| {
            matches!(
                level.as_str(),
                "0" | "1"
                    | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "10"
                    | "11"
                    | "12"
                    | "13"
                    | "14"
                    | "15"
            )
        })
}

/// Confirmed vanilla blocks that inherit Block's empty precipitation callback.
fn inert_precipitation_block(block: &BlockState) -> bool {
    match block.name.as_str() {
        "minecraft:stone"
        | "minecraft:granite"
        | "minecraft:diorite"
        | "minecraft:andesite"
        | "minecraft:dirt"
        | "minecraft:coarse_dirt"
        | "minecraft:rooted_dirt"
        | "minecraft:sand"
        | "minecraft:red_sand"
        | "minecraft:gravel"
        | "minecraft:clay"
        | "minecraft:ice"
        | "minecraft:snow_block"
        | "minecraft:netherrack" => block.properties.is_empty(),
        "minecraft:grass_block" | "minecraft:mycelium" | "minecraft:podzol" => {
            block.properties.len() == 1
                && matches!(
                    block.properties.get("snowy").map(String::as_str),
                    Some("true" | "false")
                )
        }
        "minecraft:water" | "minecraft:lava" => valid_liquid_level(block),
        _ => leaf_state_distance(block).is_some(),
    }
}

impl LoadedSession {
    /// Bind the active game rule; unknown values cannot certify snow-free ticks.
    pub fn set_snow_accumulation_limit(&mut self, height: i32) -> Result<()> {
        ensure!(
            self.tick == 0 && self.accumulated == Duration::ZERO,
            "snow accumulation rule must be bound before the first tick"
        );
        ensure!((0..=8).contains(&height), "invalid snow accumulation limit");
        self.max_snow_accumulation = Some(height as u8);
        Ok(())
    }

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
                        valid_liquid_level(&block),
                        "invalid precipitation water state"
                    );
                    let fluid = FluidState::from_block(&block)
                        .map_err(anyhow::Error::msg)?
                        .context("invalid precipitation water")?;
                    if fluid.source {
                        ensure!(
                            self.precipitation_water_is_surrounded(relative)?,
                            "water freezing effects are not yet supported"
                        );
                    }
                }
            }
        }
        if raining && climate.has_precipitation {
            let top_temperature = climate.temperature_at(sample.x, top, sample.z, sea);
            ensure!(top_temperature.is_finite(), "snow temperature is invalid");
            if top_temperature < 0.15
                && self.max_snow_accumulation != Some(0)
                && (self.bounds.min_y..self.bounds.max_y).contains(&top)
                && !self.precipitation_snow_at_limit(IVec3::new(sample.x, top, sample.z))
            {
                let position = BlockPosition {
                    x: sample.x,
                    y: top,
                    z: sample.z,
                };
                ensure!(
                    !pending_light_affects(&self.pending_light, position),
                    "snow block lighting is pending"
                );
                let chunk = self
                    .world
                    .chunks
                    .get(&chunk_pos)
                    .context("snow chunk is unavailable")?;
                ensure!(
                    chunk.block_light_correct,
                    "snow block lighting is unavailable"
                );
                let light = self
                    .world
                    .light(sample.x, top, sample.z, false)
                    .context("snow block light is unavailable")?;
                if light < 10 {
                    let surface = subtract(IVec3::new(sample.x, below, sample.z), self.origin)
                        .context("snow support position overflow")?;
                    let support = self.plant_update_block(surface, &[])?;
                    let target = add(surface, IVec3::Y).context("snow position overflow")?;
                    ensure!(
                        matches!(support.name.as_str(), "minecraft:water" | "minecraft:lava")
                            && valid_liquid_level(&support)
                            && self.snow_can_survive(target) == Some(false),
                        "snow accumulation effects are not yet supported"
                    );
                }
            }
            let relative = subtract(IVec3::new(sample.x, below, sample.z), self.origin)
                .context("precipitation position overflow")?;
            let Cell::State(id) = cell(
                &self.world,
                self.origin,
                self.bounds,
                relative,
                self.states[0],
            ) else {
                anyhow::bail!("precipitation surface is unavailable")
            };
            let block = self
                .world
                .state(id)
                .context("invalid precipitation surface")?;
            ensure!(
                self.vanilla_block_ids
                    .as_ref()
                    .is_some_and(|registry| registry.contains(&block.name))
                    && inert_precipitation_block(block),
                "rain and snow block effects are not yet supported for {}",
                block.name
            );
        }
        Ok(())
    }

    /// Java cannot add another layer once the active rule's limit is reached.
    fn precipitation_snow_at_limit(&self, position: IVec3) -> bool {
        let Some(limit) = self.max_snow_accumulation else {
            return false;
        };
        let Some(relative) = subtract(position, self.origin) else {
            return false;
        };
        let Cell::State(id) = cell(
            &self.world,
            self.origin,
            self.bounds,
            relative,
            self.states[0],
        ) else {
            return false;
        };
        self.vanilla_block_ids
            .as_ref()
            .is_some_and(|registry| registry.contains("minecraft:snow"))
            && self
                .world
                .state(id)
                .and_then(native_world::collision::snow_layers)
                .is_some_and(|layers| layers >= limit)
    }

    /// Only certify known liquid-water neighbors. Other blocks may contain a
    /// tagged fluid, but their full state must be proven before accepting them.
    fn precipitation_water_is_surrounded(&self, relative: IVec3) -> Result<bool> {
        let water_tag = self
            .farmland_water_tag
            .context("precipitation water fluid tag is unavailable")?;
        for direction in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z] {
            let neighbor = add(relative, direction).context("precipitation neighbor overflow")?;
            let Cell::State(id) = cell(
                &self.world,
                self.origin,
                self.bounds,
                neighbor,
                self.states[0],
            ) else {
                anyhow::bail!("precipitation neighbor is unavailable")
            };
            let block = self
                .world
                .state(id)
                .context("invalid precipitation neighbor")?;
            if block.name != "minecraft:water" {
                return Ok(false);
            }
            ensure!(valid_liquid_level(block), "invalid neighboring water state");
            let fluid = FluidState::from_block(block).map_err(anyhow::Error::msg)?;
            if water_tag & fluid_state_tag_bit(fluid) == 0 {
                return Ok(false);
            }
        }
        Ok(true)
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

    fn force_center_precipitation(session: &mut LoadedSession) -> BlockRandomPosition {
        let seed = (0..1_000)
            .find(|&seed| LegacyRandom::new(seed).next_int_bound(48) == Some(0))
            .unwrap();
        let position_seed = (0..100_000)
            .find(|&seed| {
                let [x, _, z] = BlockRandomPosition::new(seed).next_section_offset();
                x == 8 && z == 8
            })
            .unwrap();
        session.level_random = LegacyRandom::new(seed);
        session.random_block_position = BlockRandomPosition::new(position_seed);
        let mut expected = session.random_block_position;
        expected.next_section_offset();
        session.set_random_tick_speed(1);
        expected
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
        let mut rainy = session(0.8, true, true);
        let position = sample(&rainy);
        rainy.set_vanilla_block_ids(Arc::new(BTreeSet::from(["minecraft:cauldron".into()])));
        let cauldron = rainy.intern_block(state("minecraft:cauldron", &[]));
        Arc::make_mut(&mut rainy.world)
            .set_block_id(position.x, position.y, position.z, cauldron)?;
        assert!(rainy.certify_precipitation_no_effect(position).is_err());
        Ok(())
    }

    #[test]
    fn warm_rain_requires_a_known_inert_surface() -> Result<()> {
        let mut warm = session(0.15, true, true);
        let position = sample(&warm);
        warm.certify_precipitation_no_effect(position)?;
        let expected_position = force_center_precipitation(&mut warm);
        warm.advance_chunk_random_ticks(true);
        assert_eq!(warm.random_block_position, expected_position);
        assert!(warm.validate_precipitation_for_save().is_ok());
        warm.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:stone".into(),
            "minecraft:oak_leaves".into(),
        ])));
        let leaf = warm.intern_block(state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "true"),
            ],
        ));
        Arc::make_mut(&mut warm.world).set_block_id(position.x, position.y, position.z, leaf)?;
        warm.certify_precipitation_no_effect(position)?;
        let invalid_leaf = warm.intern_block(state(
            "minecraft:oak_leaves",
            &[
                ("distance", "08"),
                ("persistent", "false"),
                ("waterlogged", "true"),
            ],
        ));
        Arc::make_mut(&mut warm.world).set_block_id(
            position.x,
            position.y,
            position.z,
            invalid_leaf,
        )?;
        assert!(warm.certify_precipitation_no_effect(position).is_err());
        let invalid = warm.intern_block(state("minecraft:stone", &[("unknown", "true")]));
        Arc::make_mut(&mut warm.world).set_block_id(position.x, position.y, position.z, invalid)?;
        assert!(warm.certify_precipitation_no_effect(position).is_err());
        let cold = session(0.149, true, true);
        assert!(cold.certify_precipitation_no_effect(sample(&cold)).is_err());
        Ok(())
    }

    #[test]
    fn cold_precipitation_requires_proven_bright_snow_position() -> Result<()> {
        let mut cold = session(0.0, true, true);
        let position = sample(&cold);
        let home = cold.player_chunk().unwrap();
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut cold.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
        section.block_light = Some(Box::new([0xaa; LIGHT_BYTES]));
        cold.certify_precipitation_no_effect(position)?;
        let expected_position = force_center_precipitation(&mut cold);
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected_position);
        assert!(cold.validate_precipitation_for_save().is_ok());

        let top = BlockPosition {
            x: position.x,
            y: 1,
            z: position.z,
        };
        let change = native_world::block_light::LightChange::unknown();
        let pending = BlockPosition {
            x: top.x + change.radius(),
            y: top.y,
            z: top.z,
        };
        cold.pending_light.insert(
            pending,
            PendingLight {
                change,
                last_attempt: None,
            },
        );
        assert!(
            cold.certify_precipitation_no_effect(position)
                .unwrap_err()
                .to_string()
                .contains("snow block lighting is pending")
        );
        cold.pending_light.clear();

        let chunk = Arc::make_mut(
            Arc::make_mut(&mut cold.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
        let light = section.block_light.as_mut().unwrap();
        let index = 8 + 8 * 16 + 256;
        light[index / 2] = (light[index / 2] & 0xf0) | 9;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        Ok(())
    }

    #[test]
    fn disabled_snow_accumulation_skips_snow_but_not_freezing() -> Result<()> {
        let mut cold = session(0.0, true, true);
        let position = sample(&cold);
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        assert!(cold.set_snow_accumulation_limit(-1).is_err());
        assert!(cold.set_snow_accumulation_limit(9).is_err());
        cold.set_snow_accumulation_limit(0)?;
        cold.certify_precipitation_no_effect(position)?;
        let expected_position = force_center_precipitation(&mut cold);
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected_position);
        assert!(cold.validate_precipitation_for_save().is_ok());

        let water = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        Arc::make_mut(&mut cold.world).set_block_id(position.x, position.y, position.z, water)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        let stone = cold.intern_block(state("minecraft:stone", &[]));
        Arc::make_mut(&mut cold.world).set_block_id(position.x, position.y, position.z, stone)?;
        cold.set_snow_accumulation_limit(1)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        let mut ticked = session(0.0, true, true);
        ticked.update(TICK);
        assert!(ticked.set_snow_accumulation_limit(0).is_err());
        Ok(())
    }

    #[test]
    fn dark_liquid_rejects_snow_only_when_active_support_tags_allow_it() -> Result<()> {
        let mut cold = session(0.0, true, true);
        cold.set_snow_accumulation_limit(1)?;
        let position = sample(&cold);
        for name in ["minecraft:water", "minecraft:lava"] {
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([name.into()])));
            let liquid = cold.intern_block(state(name, &[("level", "1")]));
            Arc::make_mut(&mut cold.world)
                .set_block_id(position.x, position.y, position.z, liquid)?;
            cold.snow_support_tags = None;
            assert!(cold.certify_precipitation_no_effect(position).is_err());
            cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(&[], &[]));
            cold.certify_precipitation_no_effect(position)?;
            cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(&[], &[name]));
            assert!(cold.certify_precipitation_no_effect(position).is_err());
            cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(&[name], &[name]));
            cold.certify_precipitation_no_effect(position)?;
        }
        let mut expected_position = force_center_precipitation(&mut cold);
        // The section also consumes one random-block sample for lava.
        expected_position.next_section_offset();
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected_position);
        assert!(cold.validate_precipitation_for_save().is_ok());
        Ok(())
    }

    #[test]
    fn existing_snow_at_the_rule_limit_needs_no_accumulation() -> Result<()> {
        let mut cold = session(0.0, true, true);
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:stone".into(),
            "minecraft:snow".into(),
        ])));
        let position = sample(&cold);
        let top = position + IVec3::Y;
        let snow = cold.intern_block(state("minecraft:snow", &[("layers", "1")]));
        Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, snow)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        for limit in 1..=8 {
            cold.set_snow_accumulation_limit(limit)?;
            for layers in 1..=8 {
                let snow =
                    cold.intern_block(state("minecraft:snow", &[("layers", &layers.to_string())]));
                Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, snow)?;
                assert_eq!(
                    cold.certify_precipitation_no_effect(position).is_ok(),
                    layers >= limit,
                    "limit {limit}, layers {layers}"
                );
            }
        }
        cold.set_snow_accumulation_limit(1)?;
        let invalid = cold.intern_block(state("minecraft:snow", &[("layers", "9")]));
        Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, invalid)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        let snow = cold.intern_block(state("minecraft:snow", &[("layers", "1")]));
        Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, snow)?;
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from(["minecraft:stone".into()])));
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:stone".into(),
            "minecraft:snow".into(),
        ])));
        let change = native_world::block_light::LightChange::unknown();
        let pending = BlockPosition {
            x: top.x + change.radius(),
            y: top.y,
            z: top.z,
        };
        cold.pending_light.insert(
            pending,
            PendingLight {
                change,
                last_attempt: None,
            },
        );
        let top_position = BlockPosition {
            x: top.x,
            y: top.y,
            z: top.z,
        };
        let below_position = BlockPosition {
            x: position.x,
            y: position.y,
            z: position.z,
        };
        assert!(pending_light_affects(&cold.pending_light, top_position));
        assert!(!pending_light_affects(&cold.pending_light, below_position));
        cold.certify_precipitation_no_effect(position)?;
        cold.set_snow_accumulation_limit(2)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        cold.set_snow_accumulation_limit(1)?;
        cold.pending_light.clear();
        let mut expected_position = force_center_precipitation(&mut cold);
        expected_position.next_section_offset(); // Snow makes the section randomly ticking.
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected_position);
        assert!(cold.validate_precipitation_for_save().is_ok());
        Ok(())
    }

    #[test]
    fn surrounded_water_requires_known_neighbors_and_active_fluid_tags() -> Result<()> {
        let mut cold = session(0.0, false, true);
        let position = sample(&cold);
        let source = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        let flowing = cold.intern_block(state("minecraft:water", &[("level", "8")]));
        let world = Arc::make_mut(&mut cold.world);
        world.set_block_id(position.x, position.y, position.z, source)?;
        for direction in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z] {
            let neighbor = position + direction;
            world.set_block_id(neighbor.x, neighbor.y, neighbor.z, flowing)?;
        }
        cold.certify_precipitation_no_effect(position)?;
        let expected_position = force_center_precipitation(&mut cold);
        cold.update(TICK);
        assert_eq!(cold.random_block_position, expected_position);
        assert!(cold.validate_precipitation_for_save().is_ok());
        assert_eq!(
            cold.world.block_id(position.x, position.y, position.z),
            Some(source)
        );
        cold.set_farmland_water_tag(Arc::new(BTreeSet::from(["minecraft:water".into()])));
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        cold.set_farmland_water_tag(Arc::new(BTreeSet::from(["minecraft:flowing_water".into()])));
        cold.certify_precipitation_no_effect(position)?;

        let invalid = cold.intern_block(state("minecraft:water", &[("level", "01")]));
        let neighbor = position + IVec3::X;
        Arc::make_mut(&mut cold.world).set_block_id(neighbor.x, neighbor.y, neighbor.z, invalid)?;
        assert!(cold.certify_precipitation_no_effect(position).is_err());
        cold.farmland_water_tag = None;
        assert!(cold.certify_precipitation_no_effect(position).is_err());

        cold.set_farmland_water_tag(Arc::new(BTreeSet::from(["minecraft:water".into()])));
        let boundary = IVec3::new(0, 0, 8);
        assert!(
            cold.precipitation_water_is_surrounded(boundary)
                .unwrap_err()
                .to_string()
                .contains("neighbor is unavailable")
        );
        Ok(())
    }

    #[cfg(windows)]
    fn run_java_oracle(class_name: &str, java_source: &str) -> Result<String> {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let temp = tempfile::tempdir()?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths)?;
        let source = temp.path().join(format!("{class_name}.java"));
        std::fs::write(&source, java_source)?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "{class_name} compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg(class_name)
            .output()?;
        ensure!(
            output.status.success(),
            "{class_name} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn surrounded_water_freezing_matches_java() -> Result<()> {
        let output = run_java_oracle(
            "PrecipitationWaterOracle",
            include_str!("../tests/java/PrecipitationWaterOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("F "))
            .collect();
        ensure!(rows.len() == 324, "unexpected water oracle row count");

        let mut sessions = Vec::new();
        for mask in 0..4 {
            let mut cold = session(0.0, false, true);
            let mut tag = BTreeSet::new();
            if mask & 1 != 0 {
                tag.insert("minecraft:water".into());
            }
            if mask & 2 != 0 {
                tag.insert("minecraft:flowing_water".into());
            }
            cold.set_farmland_water_tag(Arc::new(tag));
            let ids = ["0", "1", "8"]
                .map(|level| cold.intern_block(state("minecraft:water", &[("level", level)])));
            let position = sample(&cold);
            Arc::make_mut(&mut cold.world)
                .set_block_id(position.x, position.y, position.z, ids[0])?;
            sessions.push((cold, ids));
        }
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 4, "invalid water oracle row: {row}");
            let mask: usize = fields[1].parse()?;
            let mut combination: usize = fields[2].parse()?;
            let freeze: bool = fields[3].parse()?;
            let (cold, ids) = sessions.get_mut(mask).context("invalid water tag mask")?;
            let position = sample(cold);
            let world = Arc::make_mut(&mut cold.world);
            for direction in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z] {
                let neighbor = position + direction;
                world.set_block_id(neighbor.x, neighbor.y, neighbor.z, ids[combination % 3])?;
                combination /= 3;
            }
            assert_eq!(
                cold.certify_precipitation_no_effect(position).is_ok(),
                !freeze,
                "{row}"
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn inert_precipitation_surfaces_match_java() -> Result<()> {
        let output = run_java_oracle(
            "PrecipitationRainOracle",
            include_str!("../tests/java/PrecipitationRainOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("R "))
            .collect();
        ensure!(
            rows.len() == 8_880,
            "unexpected precipitation oracle row count"
        );
        let names = [
            "stone",
            "granite",
            "diorite",
            "andesite",
            "dirt",
            "coarse_dirt",
            "rooted_dirt",
            "sand",
            "red_sand",
            "gravel",
            "clay",
            "ice",
            "snow_block",
            "netherrack",
            "grass_block",
            "mycelium",
            "podzol",
            "water",
            "lava",
            "oak_leaves",
            "spruce_leaves",
            "birch_leaves",
            "jungle_leaves",
            "acacia_leaves",
            "dark_oak_leaves",
            "mangrove_leaves",
            "cherry_leaves",
            "pale_oak_leaves",
            "red_poplar_leaves",
            "orange_poplar_leaves",
            "yellow_poplar_leaves",
            "azalea_leaves",
            "flowering_azalea_leaves",
        ];
        let registry: BTreeSet<_> = names
            .iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let mut sessions = [
            session(0.15, true, true),
            session(0.8, true, true),
            session(0.0, true, true),
            session(0.0, true, true),
        ];
        let home = sessions[2].player_chunk().unwrap();
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut sessions[2].world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([0xaa; LIGHT_BYTES]));
        for warm in &mut sessions {
            warm.set_vanilla_block_ids(Arc::new(registry.clone()));
        }
        let mut seen = BTreeSet::new();
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 8, "invalid rain oracle row: {row}");
            let temperature: usize = fields[1].parse()?;
            let snow_height: i32 = fields[2].parse()?;
            let seed: i64 = fields[3].parse()?;
            let name = fields[4];
            let variant = fields[5];
            ensure!(names.contains(&name), "unknown rain surface: {row}");
            ensure!(
                [0, 1, 8].contains(&snow_height) && [0, 42].contains(&seed),
                "invalid rain settings: {row}"
            );
            ensure!(
                seen.insert((
                    temperature,
                    snow_height,
                    seed,
                    name.to_owned(),
                    variant.to_owned()
                )),
                "duplicate rain oracle row: {row}"
            );
            let properties = match name {
                "water" | "lava" => vec![("level", variant)],
                "grass_block" | "mycelium" | "podzol" => vec![("snowy", variant)],
                name if name.ends_with("_leaves") => {
                    let mut values = variant.split(',');
                    let distance = values.next().context("leaf distance missing")?;
                    let persistent = values.next().context("leaf persistence missing")?;
                    let waterlogged = values.next().context("leaf waterlogging missing")?;
                    ensure!(values.next().is_none(), "extra leaf values: {row}");
                    vec![
                        ("distance", distance),
                        ("persistent", persistent),
                        ("waterlogged", waterlogged),
                    ]
                }
                _ => {
                    ensure!(variant == "-", "unexpected surface property: {row}");
                    Vec::new()
                }
            };
            let warm = sessions
                .get_mut(temperature)
                .context("invalid rain temperature")?;
            warm.set_snow_accumulation_limit(snow_height)?;
            let position = sample(warm);
            let id = warm.intern_block(state(&format!("minecraft:{name}"), &properties));
            let world = Arc::make_mut(&mut warm.world);
            world.set_block_id(position.x, position.y, position.z, id)?;
            if temperature == 3 && name == "water" && variant == "0" {
                for direction in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z] {
                    let neighbor = position + direction;
                    world.set_block_id(neighbor.x, neighbor.y, neighbor.z, id)?;
                }
            }
            assert_eq!(fields[6].parse::<u32>()?, 0, "{row}");
            assert_eq!(
                fields[7].parse::<i32>()?,
                LegacyRandom::new(seed).next_int(),
                "{row}"
            );
            assert!(
                warm.certify_precipitation_no_effect(position).is_ok(),
                "{row}"
            );
        }

        let liquid_rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        ensure!(
            liquid_rows.len() == 768,
            "unexpected snow support row count"
        );
        let mut cold_sessions = Vec::new();
        for mask in 0..4 {
            let mut cold = session(0.0, true, true);
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:water".into(),
                "minecraft:lava".into(),
            ])));
            cold.set_farmland_water_tag(Arc::new(BTreeSet::from([
                "minecraft:water".into(),
                "minecraft:flowing_water".into(),
            ])));
            let names = ["minecraft:water", "minecraft:lava"];
            let cannot = if mask & 2 != 0 { &names[..] } else { &[] };
            let can = if mask & 1 != 0 { &names[..] } else { &[] };
            cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(cannot, can));
            cold_sessions.push(cold);
        }
        let mut seen = BTreeSet::new();
        for row in liquid_rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 8, "invalid snow support row: {row}");
            let mask: usize = fields[1].parse()?;
            let snow_height: i32 = fields[2].parse()?;
            let seed: i64 = fields[3].parse()?;
            let name = fields[4];
            let level: u8 = fields[5].parse()?;
            let writes: u32 = fields[6].parse()?;
            ensure!(
                ["water", "lava"].contains(&name)
                    && [0, 1, 8].contains(&snow_height)
                    && [0, 42].contains(&seed)
                    && level <= 15
                    && writes <= 1,
                "invalid snow support settings: {row}"
            );
            ensure!(
                seen.insert((mask, snow_height, seed, name.to_owned(), level)),
                "duplicate snow support row: {row}"
            );
            let cold = cold_sessions
                .get_mut(mask)
                .context("invalid snow support mask")?;
            cold.set_snow_accumulation_limit(snow_height)?;
            let position = sample(cold);
            let id = cold.intern_block(state(
                &format!("minecraft:{name}"),
                &[("level", &level.to_string())],
            ));
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, id)?;
            for direction in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z] {
                let neighbor = position + direction;
                world.set_block_id(neighbor.x, neighbor.y, neighbor.z, id)?;
            }
            assert_eq!(
                fields[7].parse::<i32>()?,
                LegacyRandom::new(seed).next_int(),
                "{row}"
            );
            assert_eq!(
                cold.certify_precipitation_no_effect(position).is_ok(),
                writes == 0,
                "{row}"
            );
        }

        let cap_rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("C "))
            .collect();
        ensure!(cap_rows.len() == 144, "unexpected snow cap row count");
        let mut cold = session(0.0, true, true);
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:stone".into(),
            "minecraft:snow".into(),
        ])));
        let position = sample(&cold);
        let top = position + IVec3::Y;
        let mut seen = BTreeSet::new();
        for row in cap_rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 7, "invalid snow cap row: {row}");
            let limit: i32 = fields[1].parse()?;
            let seed: i64 = fields[2].parse()?;
            let layers: u8 = fields[3].parse()?;
            let writes: u32 = fields[4].parse()?;
            let entity_queries: u32 = fields[5].parse()?;
            ensure!(
                (0..=8).contains(&limit)
                    && [0, 42].contains(&seed)
                    && (1..=8).contains(&layers)
                    && writes <= 1,
                "invalid snow cap settings: {row}"
            );
            ensure!(
                seen.insert((limit, seed, layers)),
                "duplicate snow cap row: {row}"
            );
            cold.set_snow_accumulation_limit(limit)?;
            let snow =
                cold.intern_block(state("minecraft:snow", &[("layers", &layers.to_string())]));
            Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, snow)?;
            assert_eq!(entity_queries, writes, "{row}");
            assert_eq!(
                fields[6].parse::<i32>()?,
                LegacyRandom::new(seed).next_int(),
                "{row}"
            );
            assert_eq!(
                cold.certify_precipitation_no_effect(position).is_ok(),
                writes == 0,
                "{row}"
            );
        }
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
