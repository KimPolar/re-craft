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

/// Neighbors whose fluid state and callbacks are known for an ice placement.
fn inert_freezing_neighbor(block: &BlockState) -> bool {
    if block.name == "minecraft:frosted_ice" {
        return block.properties.len() == 1
            && matches!(
                block.properties.get("age").map(String::as_str),
                Some("0" | "1" | "2" | "3")
            );
    }
    block.properties.is_empty()
        && matches!(
            block.name.as_str(),
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:stone"
                | "minecraft:granite"
                | "minecraft:diorite"
                | "minecraft:andesite"
                | "minecraft:dirt"
                | "minecraft:coarse_dirt"
                | "minecraft:rooted_dirt"
                | "minecraft:clay"
                | "minecraft:ice"
                | "minecraft:snow_block"
                | "minecraft:netherrack"
                | "minecraft:magma_block"
                | "minecraft:soul_sand"
        )
}

fn falling_freezing_neighbor(block: &BlockState) -> Option<FallingKind> {
    (block.properties.is_empty()
        && matches!(
            block.name.as_str(),
            "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
        ))
    .then(|| FallingKind::from_id(&block.name))
    .flatten()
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

    pub(super) fn advance_chunk_precipitation(
        &mut self,
        chunk: ChunkPos,
        changed_sections: &mut BTreeSet<i8>,
    ) -> Result<()> {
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
            |position, random| {
                // Block callbacks share the same level RNG as the precipitation roll.
                self.level_random = random.clone();
                let result = self.apply_precipitation_effects(position, changed_sections);
                *random = self.level_random.clone();
                result
            },
        );
        // Preserve the draws already performed even if a later effect is unknown.
        self.level_random = random;
        self.random_block_position = positions;
        result
    }

    fn apply_precipitation_effects(
        &mut self,
        sample: IVec3,
        changed_sections: &mut BTreeSet<i8>,
    ) -> Result<()> {
        let original = match self.certify_precipitation_no_effect(sample) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let frozen = self
            .apply_precipitation_freeze(sample)
            .with_context(|| format!("precipitation: {original:#}"))?;
        if let Some(section) = frozen {
            changed_sections.insert(section);
            // Java checks for snowfall after the water and its neighbors have
            // changed; a data pack can allow snow on the new ice.
            if self.certify_precipitation_no_effect(sample).is_ok() {
                return Ok(());
            }
        }
        let section = self
            .apply_precipitation_snow(sample)
            .with_context(|| format!("precipitation: {original:#}"))?;
        changed_sections.insert(section);
        Ok(())
    }

    fn certify_precipitation_no_effect(&self, sample: IVec3) -> Result<()> {
        self.certify_precipitation_without_snow(sample, false, false)
            .map(|_| ())
    }

    /// Inspect the water and surface callbacks before applying any change.
    /// When enabled, return a freezing water position relative to the origin.
    fn certify_precipitation_without_snow(
        &self,
        sample: IVec3,
        skip_snow: bool,
        allow_freezing: bool,
    ) -> Result<Option<IVec3>> {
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
        let mut freezing = None;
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
                    if fluid.source && !self.precipitation_water_is_surrounded(relative)? {
                        ensure!(allow_freezing, "water freezing effects are required");
                        freezing = Some(relative);
                    }
                }
            }
        }
        if raining && climate.has_precipitation {
            let top_temperature = climate.temperature_at(sample.x, top, sample.z, sea);
            ensure!(top_temperature.is_finite(), "snow temperature is invalid");
            if !skip_snow
                && top_temperature < 0.15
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
                        ((matches!(support.name.as_str(), "minecraft:water" | "minecraft:lava")
                            && valid_liquid_level(&support))
                            || (support.name == "minecraft:ice" && support.properties.is_empty()))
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
        Ok(freezing)
    }

    /// Freeze before evaluating snowfall, as ServerLevel.tickPrecipitation does.
    fn apply_precipitation_freeze(&mut self, sample: IVec3) -> Result<Option<i8>> {
        let Some(relative) = self.certify_precipitation_without_snow(sample, true, true)? else {
            return Ok(None);
        };
        let absolute = add(self.origin, relative).context("freeze position overflow")?;
        let section =
            i8::try_from(absolute.y.div_euclid(16)).context("freeze section is out of range")?;
        self.validate_freezing_neighbors(relative)?;
        ensure!(
            self.vanilla_block_ids
                .as_ref()
                .is_some_and(|ids| ids.contains("minecraft:ice")),
            "ice block registry is unavailable"
        );
        let ice = self.intern_block(state("minecraft:ice", &[]));
        ensure!(
            self.heightmap_air.is_some()
                && self
                    .heightmap_flags
                    .get(ice.0 as usize)
                    .copied()
                    .flatten()
                    .is_some(),
            "ice heightmap behavior is unavailable"
        );
        let checked = self
            .check_block_set(relative, ice, true, false)
            .context("ice block change is unavailable")?;
        // This restricted set of neighbors is replayed below in Java's two
        // different orders. Generic notification currently merges those steps.
        ensure!(
            self.apply_block_set(relative, ice, false, checked),
            "ice block change failed"
        );
        self.notify_ice_replacement_neighbors(relative, false);
        Ok(Some(section))
    }

    fn validate_freezing_neighbors(&self, relative: IVec3) -> Result<()> {
        ensure!(
            !self.notifying_blocks && self.block_notifications.is_empty(),
            "freezing cannot interrupt pending block notifications"
        );
        let registry = self
            .vanilla_block_ids
            .as_ref()
            .context("freezing block registry is unavailable")?;
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Y,
            IVec3::Y,
            IVec3::NEG_Z,
            IVec3::Z,
        ] {
            let neighbor = add(relative, direction).context("freeze neighbor overflow")?;
            let block = self.plant_update_block(neighbor, &[])?;
            ensure!(
                registry.contains(&block.name),
                "unknown freeze neighbor {}",
                block.name
            );
            if block.name != "minecraft:water" {
                ensure!(
                    inert_freezing_neighbor(&block) || falling_freezing_neighbor(&block).is_some(),
                    "unsupported freeze neighbor {}",
                    block.name
                );
                continue;
            }
            ensure!(
                valid_liquid_level(&block),
                "invalid neighboring water state"
            );
            let fluid = FluidState::from_block(&block)
                .map_err(anyhow::Error::msg)?
                .context("neighboring water is unavailable")?;
            ensure!(
                self.lava_fluid_tag
                    .context("lava fluid tag is unavailable")?
                    & (1 << 1)
                    == 0,
                "water with lava-tag reactions is not supported during freezing"
            );
            if fluid.source {
                let tags = self
                    .bubble_column_tags
                    .as_ref()
                    .context("bubble column tags are unavailable")?;
                if tags.water_can_occupy() {
                    let below =
                        add(neighbor, IVec3::NEG_Y).context("water support position overflow")?;
                    if below != relative {
                        let support = self.plant_update_block(below, &[])?;
                        ensure!(
                            support.name != "minecraft:bubble_column"
                                || bubble_column_drag(&support).is_some(),
                            "water bubble column support is invalid"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// The first pass is neighborChanged, the second is updateShape. Water
    /// schedules again if either it or the replacement is a source; duplicates
    /// still consume a sub-tick.
    fn notify_ice_replacement_neighbors(&mut self, relative: IVec3, new_water_source: bool) {
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Y,
            IVec3::Y,
            IVec3::NEG_Z,
            IVec3::Z,
        ] {
            let neighbor = add(relative, direction).expect("validated freeze neighbor");
            let Cell::State(id) = cell(
                &self.world,
                self.origin,
                self.bounds,
                neighbor,
                self.states[0],
            ) else {
                unreachable!("validated freeze neighbor")
            };
            if let Some(fluid) = self.ordinary_fluid(id) {
                self.schedule_fluid(neighbor, fluid, self.fluid_settings().delay(fluid.kind));
                self.schedule_water_bubble_check(neighbor, id);
            }
        }
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Z,
            IVec3::Z,
            IVec3::NEG_Y,
            IVec3::Y,
        ] {
            let neighbor = add(relative, direction).expect("validated freeze neighbor");
            let Cell::State(id) = cell(
                &self.world,
                self.origin,
                self.bounds,
                neighbor,
                self.states[0],
            ) else {
                unreachable!("validated freeze neighbor")
            };
            if let Some(kind) = self.world.state(id).and_then(falling_freezing_neighbor) {
                self.schedule_sand(neighbor, kind);
            }
            if let Some(fluid) = self
                .ordinary_fluid(id)
                .filter(|fluid| fluid.source || new_water_source)
            {
                self.schedule_fluid(neighbor, fluid, self.fluid_settings().delay(fluid.kind));
                if direction == IVec3::Y && fluid.source {
                    self.schedule_water_bubble_check(neighbor, id);
                }
            }
        }
    }

    /// Run the ordinary ice random tick, preserving block updates and event
    /// ordering. An unproven event listener still blocks subsequent saving.
    pub(super) fn random_tick_ice(&mut self, block: &BlockState, absolute: IVec3) -> Result<()> {
        ensure!(
            block.name == "minecraft:ice"
                && block.properties.is_empty()
                && self
                    .vanilla_block_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains("minecraft:ice")),
            "ice random tick state is unavailable"
        );
        let position = BlockPosition {
            x: absolute.x,
            y: absolute.y,
            z: absolute.z,
        };
        ensure!(
            !pending_light_affects(&self.pending_light, position),
            "ice random tick lighting is pending"
        );
        let chunk = self
            .world
            .chunks
            .get(&ChunkPos {
                x: absolute.x.div_euclid(16),
                z: absolute.z.div_euclid(16),
            })
            .context("ice random tick chunk is unavailable")?;
        ensure!(
            chunk.block_light_correct,
            "ice block lighting is unavailable"
        );
        let light = self
            .world
            .light(absolute.x, absolute.y, absolute.z, false)
            .context("ice block light is unavailable")?;
        if light <= 10 {
            return Ok(());
        }

        let evaporates = self
            .water_evaporates()
            .context("water evaporation or its clock is unavailable")?;
        let relative = subtract(absolute, self.origin).context("ice position overflow")?;
        ensure!(
            self.world.block(absolute.x, absolute.y, absolute.z) == Some(block),
            "ice block changed before its random tick"
        );
        self.validate_freezing_neighbors(relative)?;
        let replacement_name = if evaporates {
            "minecraft:air"
        } else {
            "minecraft:water"
        };
        ensure!(
            self.vanilla_block_ids
                .as_ref()
                .is_some_and(|ids| ids.contains(replacement_name)),
            "ice replacement block is unavailable"
        );
        if !evaporates {
            ensure!(
                self.lava_fluid_tag
                    .context("lava fluid tag is unavailable")?
                    & (1 << 1)
                    == 0,
                "water with lava-tag reactions is not supported during melting"
            );
            self.bubble_column_tags
                .as_ref()
                .context("bubble column tags are unavailable")?;
        }
        let replacement = if evaporates {
            self.intern_block(state("minecraft:air", &[]))
        } else {
            self.intern_block(state("minecraft:water", &[("level", "0")]))
        };
        let water = if evaporates {
            None
        } else {
            Some(
                self.ordinary_fluid(replacement)
                    .filter(|fluid| fluid.kind == FluidKind::Water && fluid.source)
                    .context("ice replacement water state is unavailable")?,
            )
        };
        ensure!(
            self.heightmap_air.is_some()
                && self
                    .heightmap_flags
                    .get(replacement.0 as usize)
                    .copied()
                    .flatten()
                    .is_some(),
            "ice replacement heightmap behavior is unavailable"
        );
        let checked = self
            .check_block_set(relative, replacement, true, false)
            .context("ice melting block change is unavailable")?;
        let event_position = absolute.as_dvec3() + DVec3::splat(0.5);
        let listener_proof = (!evaporates).then(|| self.no_game_event_listeners(event_position));
        ensure!(
            self.apply_block_set(relative, replacement, false, checked),
            "ice melting block change failed"
        );
        if let Some(fluid) = water {
            self.schedule_fluid(relative, fluid, self.fluid_settings().delay(fluid.kind));
            self.schedule_water_bubble_check(relative, replacement);
        }
        self.notify_ice_replacement_neighbors(relative, !evaporates);
        if let Some(fluid) = water {
            // IceBlock.melt explicitly notifies the newly placed water again.
            self.schedule_fluid(relative, fluid, self.fluid_settings().delay(fluid.kind));
            self.schedule_water_bubble_check(relative, replacement);
            self.dispatch_vibration(
                "minecraft:block_destroy",
                event_position,
                None,
                None,
                Some("minecraft:ice"),
            );
            let proof = listener_proof
                .expect("water replacement has a listener proof")
                .context("ice melt game-event listeners could not be preserved")?;
            self.landing_listener_sources.extend(proof);
        }
        Ok(())
    }

    /// Apply a snowfall after independently proving that freezing and the
    /// surface precipitation callback need no other changes.
    fn apply_precipitation_snow(&mut self, sample: IVec3) -> Result<i8> {
        self.certify_precipitation_without_snow(sample, true, false)?;
        let chunk_pos = ChunkPos {
            x: sample.x.div_euclid(16),
            z: sample.z.div_euclid(16),
        };
        let top = self
            .spawn_heightmaps
            .get(&chunk_pos)
            .and_then(|maps| maps.highest(SpawnHeightmapKind::MotionBlocking, sample.x, sample.z))
            .and_then(|height| height.checked_add(1))
            .context("snow heightmap is unavailable")?;
        ensure!(
            (self.bounds.min_y..self.bounds.max_y).contains(&top),
            "snow position is outside build height"
        );
        let section = i8::try_from(top.div_euclid(16)).context("snow section is out of range")?;
        let biome = self
            .world
            .biome_at_block_in_bounds(
                sample.x,
                top,
                sample.z,
                self.bounds.min_y,
                self.bounds.max_y,
            )
            .context("snow biome is unavailable")?;
        let climate = self
            .biome_climates
            .as_ref()
            .and_then(|climates| climates.get(biome))
            .context("snow climate is unavailable")?;
        let sea = self
            .generator_sea_level
            .context("snow sea level is unavailable")?;
        let temperature = climate.temperature_at(sample.x, top, sample.z, sea);
        ensure!(
            temperature.is_finite() && temperature < 0.15 && climate.has_precipitation,
            "snowfall is not present"
        );
        ensure!(
            self.can_have_weather == Some(true)
                && self
                    .weather
                    .as_ref()
                    .is_some_and(|weather| weather.is_raining(true)),
            "snowfall weather is unavailable"
        );
        let limit = self
            .max_snow_accumulation
            .filter(|limit| *limit > 0)
            .context("snow accumulation limit is unavailable or disabled")?;
        let absolute = IVec3::new(sample.x, top, sample.z);
        let position = BlockPosition {
            x: absolute.x,
            y: absolute.y,
            z: absolute.z,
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
        ensure!(
            self.world
                .light(absolute.x, absolute.y, absolute.z, false)
                .context("snow block light is unavailable")?
                < 10,
            "snowfall is too bright"
        );
        ensure!(
            self.vanilla_block_ids
                .as_ref()
                .is_some_and(|ids| ids.contains("minecraft:snow")),
            "snow block registry is unavailable"
        );
        let relative = subtract(absolute, self.origin).context("snow position overflow")?;
        let old = self.plant_update_block(relative, &[])?;
        let previous = if matches!(
            old.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) && old.properties.is_empty()
        {
            None
        } else {
            let layers =
                native_world::collision::snow_layers(&old).context("snow target is unsupported")?;
            ensure!(layers < limit, "snow is already at its limit");
            Some(layers)
        };
        ensure!(
            self.snow_can_survive(relative) == Some(true),
            "snow support is unavailable"
        );
        self.validate_snow_neighbors(relative)?;
        if previous.is_some() {
            self.validate_snow_push_entities(absolute)?;
        }
        let layers = previous.map_or(1, |layers| layers + 1);
        let id = self.intern_block(state("minecraft:snow", &[("layers", &layers.to_string())]));
        ensure!(
            self.heightmap_air.is_some()
                && self
                    .heightmap_flags
                    .get(id.0 as usize)
                    .copied()
                    .flatten()
                    .is_some(),
            "snow heightmap behavior is unavailable"
        );
        let checked = self
            .check_block_set(relative, id, true, false)
            .context("snow block change is unavailable")?;
        if let Some(previous) = previous {
            self.push_entities_from_snow_layer(relative, absolute, previous);
        }
        ensure!(
            self.apply_block_set(relative, id, true, checked),
            "snow block change failed"
        );
        Ok(section)
    }

    fn validate_snow_neighbors(&self, relative: IVec3) -> Result<()> {
        ensure!(
            !self.notifying_blocks && self.block_notifications.is_empty(),
            "snow cannot interrupt pending block notifications"
        );
        let registry = self
            .vanilla_block_ids
            .as_ref()
            .context("snow block registry is unavailable")?;
        for direction in [
            IVec3::NEG_Y,
            IVec3::Y,
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Z,
            IVec3::Z,
        ] {
            let neighbor = add(relative, direction).context("snow neighbor overflow")?;
            let block = self.plant_update_block(neighbor, &[])?;
            ensure!(
                registry.contains(&block.name),
                "unknown snow neighbor {}",
                block.name
            );
            if matches!(
                block.name.as_str(),
                "minecraft:grass_block" | "minecraft:mycelium" | "minecraft:podzol"
            ) {
                ensure!(inert_precipitation_block(&block), "invalid snowy surface");
                if direction == IVec3::NEG_Y {
                    ensure!(self.snowy_tag.is_some(), "snowy block tag is unavailable");
                }
            } else if block.name == "minecraft:snow" {
                ensure!(
                    native_world::collision::snow_layers(&block).is_some()
                        && self.snow_can_survive(neighbor) == Some(true),
                    "neighboring snow may break"
                );
            } else {
                ensure!(
                    block.properties.is_empty()
                        && matches!(
                            block.name.as_str(),
                            "minecraft:air"
                                | "minecraft:cave_air"
                                | "minecraft:void_air"
                                | "minecraft:stone"
                                | "minecraft:granite"
                                | "minecraft:diorite"
                                | "minecraft:andesite"
                                | "minecraft:dirt"
                                | "minecraft:coarse_dirt"
                                | "minecraft:rooted_dirt"
                                | "minecraft:clay"
                                | "minecraft:ice"
                                | "minecraft:snow_block"
                                | "minecraft:netherrack"
                        ),
                    "unsupported snow neighbor {}",
                    block.name
                );
            }
        }
        Ok(())
    }

    /// Java's entity section lookup reaches two blocks beyond the added shape.
    /// Unknown saved entities must not be silently skipped by the push.
    fn validate_snow_push_entities(&self, position: IVec3) -> Result<()> {
        ensure!(
            self.stream_errors.is_empty(),
            "entity loading reported an error"
        );
        let min_x = position
            .x
            .checked_sub(2)
            .context("snow entity bounds overflow")?
            .div_euclid(16);
        let max_x = position
            .x
            .checked_add(3)
            .context("snow entity bounds overflow")?
            .div_euclid(16);
        let min_z = position
            .z
            .checked_sub(2)
            .context("snow entity bounds overflow")?
            .div_euclid(16);
        let max_z = position
            .z
            .checked_add(3)
            .context("snow entity bounds overflow")?
            .div_euclid(16);
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let pos = ChunkPos { x, z };
                ensure!(
                    self.world.chunks.contains_key(&pos),
                    "snow entity chunk is unavailable"
                );
                match self.entity_chunks.get(&pos) {
                    Some(SavedEntityData::Empty) => {}
                    Some(SavedEntityData::Present(chunk)) => {
                        for entity in crate::spawn_entities::entity_chunk_entries(chunk)? {
                            let native_persistence::nbt::Tag::Compound(fields) = entity else {
                                anyhow::bail!("snow entity is not a compound");
                            };
                            let mut names = BTreeSet::new();
                            ensure!(
                                fields.iter().all(|(name, _)| names.insert(&name.0)),
                                "snow entity contains duplicated fields"
                            );
                            ensure!(
                                entity.get("Passengers").is_none(),
                                "snow entity passengers are unsupported"
                            );
                            let (source, uuid) = if let Some(item) =
                                crate::saved_item::read(entity)?
                            {
                                ensure!(
                                    self.item_chunks_seen.contains(&pos),
                                    "snow item entity is not active"
                                );
                                let uuid = item.uuid.context("snow item UUID is unavailable")?;
                                ensure!(
                                    self.saved_item_uuids.get(&uuid) == Some(&pos),
                                    "snow item UUID is not active in its source chunk"
                                );
                                (item.position, uuid)
                            } else if let Some(orb) = crate::saved_orb::read(entity)? {
                                ensure!(
                                    self.orb_chunks_seen.contains(&pos),
                                    "snow experience orb is not active"
                                );
                                let uuid = orb.uuid.context("snow orb UUID is unavailable")?;
                                ensure!(
                                    self.saved_orb_uuids.get(&uuid) == Some(&pos),
                                    "snow orb UUID is not active in its source chunk"
                                );
                                (orb.position, uuid)
                            } else {
                                anyhow::bail!("snow entity type is not simulated");
                            };
                            ensure!(
                                (source.x.floor() as i32).div_euclid(16) == pos.x
                                    && (source.z.floor() as i32).div_euclid(16) == pos.z,
                                "snow entity {uuid:?} is outside its source chunk"
                            );
                        }
                    }
                    _ => anyhow::bail!("snow entity data is unavailable"),
                }
            }
        }
        Ok(())
    }

    fn push_entities_from_snow_layer(&mut self, relative: IVec3, absolute: IVec3, layers: u8) {
        let bounds =
            crate::movement::player_bounds(self.motion.position, self.player.pose.height());
        if self.game_mode != GameMode::Spectator
            && let Some(delta) =
                native_world::movement::snow_layer_expansion_push(bounds, relative, layers)
        {
            self.motion.position.y += delta;
            self.player.position = self.motion.position.as_vec3();
            self.camera.snap_position(self.motion.position);
        }
        self.dropped_items
            .push_from_snow_layer_expansion(absolute, layers);
        self.experience_orbs
            .push_from_snow_layer_expansion(absolute, layers);
        for entity in &mut self.falling_sand {
            let at = entity.motion.position.floor().as_ivec3();
            if !self.world.chunks.contains_key(&ChunkPos {
                x: at.x.div_euclid(16),
                z: at.z.div_euclid(16),
            }) {
                continue;
            }
            if let Some(delta) = native_world::movement::snow_layer_expansion_push(
                entity.motion.bounds(),
                absolute,
                layers,
            ) {
                entity.motion.position.y += delta;
                entity.previous = entity.motion.position;
            }
        }
    }

    /// Refresh only sections changed by snowfall before Java's per-section
    /// random-tick sampling reaches the current chunk.
    pub(super) fn refresh_precipitation_tick_sections(
        &self,
        sections: &mut Vec<(ChunkPos, i8, RandomTickCounts)>,
        next: usize,
        chunk: ChunkPos,
        changed: &BTreeSet<i8>,
    ) {
        for &y in changed {
            let active = self
                .world
                .chunks
                .get(&chunk)
                .and_then(|chunk| chunk.sections.get(&y))
                .map(|section| {
                    count_random_ticks(section, |id| {
                        self.world.state(id).map_or(0, random_tick_kind)
                    })
                })
                .filter(RandomTickCounts::active);
            let index = (next..sections.len())
                .find(|&index| sections[index].0 != chunk || sections[index].1 >= y)
                .unwrap_or(sections.len());
            let queued = sections
                .get(index)
                .is_some_and(|entry| entry.0 == chunk && entry.1 == y);
            match (active, queued) {
                (Some(active), true) => sections[index] = (chunk, y, active),
                (Some(active), false) => sections.insert(index, (chunk, y, active)),
                (None, true) => {
                    sections.remove(index);
                }
                (None, false) => {}
            }
        }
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

    /// An active water tag can include the empty or lava fluids. Unknown
    /// waterlogged blocks cannot be guessed to be dry.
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
            let fluid = if matches!(block.name.as_str(), "minecraft:water" | "minecraft:lava") {
                ensure!(
                    valid_liquid_level(block),
                    "invalid neighboring liquid state"
                );
                FluidState::from_block(block).map_err(anyhow::Error::msg)?
            } else {
                ensure!(
                    inert_freezing_neighbor(block) || falling_freezing_neighbor(block).is_some(),
                    "unknown fluid in precipitation neighbor {}",
                    block.name
                );
                None
            };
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

    fn snowfall_session() -> Result<LoadedSession> {
        let mut cold = session(0.0, true, true);
        let home = cold.player_chunk().context("test chunk is unavailable")?;
        let maps = Arc::make_mut(&mut cold.spawn_heightmaps)
            .remove(&home)
            .context("test heightmaps are unavailable")?;
        cold.set_spawn_heightmap_tags(super::super::tests::test_heightmap_tags())?;
        Arc::make_mut(&mut cold.spawn_heightmaps).insert(home, maps);
        cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(&[], &[]));
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:snow".into(),
        ])));
        cold.set_snow_accumulation_limit(8)?;
        cold.set_initial_entity_chunk(home, SavedEntityData::Empty)?;
        Ok(cold)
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
    fn exposed_water_freezes_in_the_live_precipitation_tick() -> Result<()> {
        for raining in [false, true] {
            let mut cold = snowfall_session()?;
            cold.set_weather(
                Some(true),
                Some(native_persistence::world::SavedWeather {
                    raining,
                    ..Default::default()
                }),
                false,
            );
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:void_air".into(),
                "minecraft:stone".into(),
                "minecraft:water".into(),
                "minecraft:ice".into(),
                "minecraft:snow".into(),
            ])));
            cold.set_snow_support_tags(super::super::tests::fixture_snow_tags(
                &["minecraft:ice"],
                &[],
            ));
            let position = sample(&cold);
            let water = cold.intern_block(state("minecraft:water", &[("level", "0")]));
            let neighbor = position + IVec3::X;
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, water)?;
            world.set_block_id(neighbor.x, neighbor.y, neighbor.z, water)?;
            let home = cold.player_chunk().unwrap();
            let expected_position = force_center_precipitation(&mut cold);
            let mut changed = BTreeSet::new();
            cold.advance_chunk_precipitation(home, &mut changed)?;
            assert_eq!(cold.random_block_position, expected_position);
            assert_eq!(
                cold.world.block(position.x, position.y, position.z),
                Some(&state("minecraft:ice", &[])),
                "raining={raining}"
            );
            assert!(changed.contains(&0));
            assert!(cold.dirty_chunks.contains(&home));
            assert!(cold.fluid_pending.iter().any(|tick| {
                tick.x == neighbor.x && tick.y == neighbor.y && tick.z == neighbor.z
            }));
        }
        Ok(())
    }

    #[test]
    fn frozen_water_and_neighbor_ticks_survive_the_chunk_draft() -> Result<()> {
        use native_persistence::{
            edit::{BlockChange, draft_chunk_blocks},
            nbt::{self, Tag},
            palette::{self, BlockState as SavedBlockState},
            world::ChunkPos as SavedChunkPos,
        };

        let mut cold = snowfall_session()?;
        cold.set_snow_accumulation_limit(0)?;
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:void_air".into(),
            "minecraft:stone".into(),
            "minecraft:water".into(),
            "minecraft:ice".into(),
            "minecraft:snow".into(),
        ])));
        let position = sample(&cold);
        let neighbor = position + IVec3::X;
        let home = cold.player_chunk().unwrap();
        let source = super::super::tests::fixture_chunk_document(home);
        let stone = SavedBlockState {
            name: "minecraft:stone".into(),
            properties: vec![],
        };
        let water = SavedBlockState {
            name: "minecraft:water".into(),
            properties: vec![("level".into(), "0".into())],
        };
        let prepared = draft_chunk_blocks(
            &source,
            SavedChunkPos {
                x: home.x,
                z: home.z,
            },
            &[position, neighbor].map(|at| BlockChange {
                x: at.x,
                y: at.y,
                z: at.z,
                expected: stone.clone(),
                replacement: water.clone(),
            }),
        )?
        .document()
        .clone();
        let original = nbt::write(&prepared)?;
        let water_id = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        let world = Arc::make_mut(&mut cold.world);
        for at in [position, neighbor] {
            world.set_block_id(at.x, at.y, at.z, water_id)?;
        }
        cold.apply_precipitation_effects(position, &mut BTreeSet::new())?;
        let draft = cold.draft_dirty_chunk_with_heightmaps_and_simulated_ticks(
            home,
            &prepared,
            &super::super::tests::test_heightmap_tags(),
            |block| {
                Ok((
                    block.name.matches("minecraft:air"),
                    block.name.matches("minecraft:water"),
                ))
            },
        )?;
        let sections = palette::decode_sections(&draft.document().value)?;
        let blocks = sections
            .iter()
            .find(|section| section.y == 0)
            .unwrap()
            .blocks
            .as_ref()
            .unwrap();
        assert!(blocks.block(8, 0, 8).unwrap().name.matches("minecraft:ice"));
        assert!(
            blocks
                .block(9, 0, 8)
                .unwrap()
                .name
                .matches("minecraft:water")
        );
        let Some(Tag::List { values: ticks, .. }) = draft.document().value.get("fluid_ticks")
        else {
            panic!("missing frozen water neighbor ticks")
        };
        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0].get("i"),
            Some(&Tag::String("minecraft:water".into()))
        );
        assert_eq!(ticks[0].get("x"), Some(&Tag::Int(neighbor.x)));
        assert_eq!(ticks[0].get("y"), Some(&Tag::Int(neighbor.y)));
        assert_eq!(ticks[0].get("z"), Some(&Tag::Int(neighbor.z)));
        assert_eq!(ticks[0].get("t"), Some(&Tag::Int(5)));
        assert_eq!(
            draft.document().value.get("unknown_chunk_data"),
            Some(&Tag::Long(42))
        );
        assert_eq!(nbt::write(&prepared)?, original);
        Ok(())
    }

    #[test]
    fn freezing_respects_fluid_tags_and_rejects_unknown_neighbors_before_writing() -> Result<()> {
        let mut cold = snowfall_session()?;
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:water".into(),
            "minecraft:ice".into(),
            "minecraft:snow".into(),
            "minecraft:oak_fence".into(),
        ])));
        cold.set_snow_accumulation_limit(0)?;
        let position = sample(&cold);
        let water = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        Arc::make_mut(&mut cold.world).set_block_id(position.x, position.y, position.z, water)?;
        cold.set_farmland_water_tag(Arc::new(BTreeSet::from(["minecraft:empty".into()])));
        let mut changed = BTreeSet::new();
        cold.apply_precipitation_effects(position, &mut changed)?;
        assert_eq!(
            cold.world.block_id(position.x, position.y, position.z),
            Some(water)
        );
        assert!(changed.is_empty());

        cold.set_farmland_water_tag(Arc::new(BTreeSet::from([
            "minecraft:water".into(),
            "minecraft:flowing_water".into(),
        ])));
        let fence = cold.intern_block(state("minecraft:oak_fence", &[]));
        let neighbor = position + IVec3::X;
        Arc::make_mut(&mut cold.world).set_block_id(neighbor.x, neighbor.y, neighbor.z, fence)?;
        assert!(
            cold.apply_precipitation_effects(position, &mut changed)
                .is_err()
        );
        assert_eq!(
            cold.world.block_id(position.x, position.y, position.z),
            Some(water)
        );
        assert!(changed.is_empty());
        assert!(cold.fluid_pending.is_empty());
        Arc::make_mut(&mut cold.world).set_block_id(neighbor.x, neighbor.y, neighbor.z, water)?;
        cold.set_lava_fluid_tag(Arc::new(BTreeSet::from(["minecraft:water".into()])));
        assert!(
            cold.apply_precipitation_effects(position, &mut changed)
                .is_err()
        );
        assert_eq!(
            cold.world.block_id(position.x, position.y, position.z),
            Some(water)
        );
        assert!(changed.is_empty());
        assert!(cold.fluid_pending.is_empty());
        Ok(())
    }

    fn tick_ice_at_light(light: u8) -> Result<LoadedSession> {
        let mut cold = session(0.0, false, true);
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from(["minecraft:ice".into()])));
        let position = sample(&cold);
        let ice = cold.intern_block(state("minecraft:ice", &[]));
        let home = cold.player_chunk().unwrap();
        let world = Arc::make_mut(&mut cold.world);
        world.set_block_id(position.x, position.y, position.z, ice)?;
        let chunk = Arc::make_mut(world.chunks.get_mut(&home).unwrap());
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([light * 0x11; LIGHT_BYTES]));
        cold.set_random_tick_speed(1);
        cold.random_block_position = BlockRandomPosition::new(375_190);
        assert_eq!(
            cold.random_block_position.clone().next_section_offset(),
            [8, 0, 8]
        );
        cold.level_random = LegacyRandom::new(42);
        cold.advance_random_block_ticks();
        Ok(cold)
    }

    #[test]
    fn ice_random_tick_requires_complete_melting_context() -> Result<()> {
        for light in [0, 10, 11, 15] {
            let mut cold = tick_ice_at_light(light)?;
            assert_eq!(
                cold.unresolved_other_random_tick,
                light > 10,
                "light={light}"
            );
            let position = sample(&cold);
            assert_eq!(
                cold.world.block(position.x, position.y, position.z),
                Some(&state("minecraft:ice", &[]))
            );
            assert_eq!(
                cold.level_random.next_int(),
                LegacyRandom::new(42).next_int()
            );
        }
        let mut cold = tick_ice_at_light(0)?;
        let home = cold.player_chunk().unwrap();
        Arc::make_mut(
            Arc::make_mut(&mut cold.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        )
        .block_light_correct = false;
        let position = sample(&cold);
        assert!(
            cold.random_tick_ice(&state("minecraft:ice", &[]), position)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn melting_emits_destroy_vibration_and_guards_unknown_listeners() -> Result<()> {
        use native_resources::packs::ResourceProvider;

        struct EmptyTags;
        impl ResourceProvider for EmptyTags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data_stack(&mut self, _: &str) -> Result<Vec<Vec<u8>>> {
                Ok(vec![br#"{"values":[]}"#.to_vec()])
            }
        }
        for evaporates in [false, true] {
            let (mut cold, sensor) = super::super::tests::splash_test_session(
                false,
                crate::sculk_sensor::Phase::Inactive,
                0,
                false,
            );
            let registry = BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:ice".into(),
                "minecraft:water".into(),
                "minecraft:sculk_sensor".into(),
            ]);
            let blocks = native_resources::game_event_tags::VibrationBlockTags::load(
                &mut EmptyTags,
                &registry,
            )?;
            let events = native_resources::game_event_tags::GameEventTags::new(
                BTreeSet::from(["minecraft:block_destroy".into()]),
                BTreeSet::new(),
            );
            cold.set_vibration_tags(Arc::new(events), Arc::new(blocks));
            cold.set_vanilla_block_ids(Arc::new(registry));
            cold.set_spawn_heightmap_tags(super::super::tests::test_heightmap_tags())?;
            cold.set_water_evaporation_environment(super::super::tests::bucket_environment(
                evaporates,
            ));
            let home = cold.player_chunk().unwrap();
            let position = cold.origin + IVec3::new(8, 2, 8);
            let ice = cold.intern_block(state("minecraft:ice", &[]));
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, ice)?;
            let chunk = Arc::make_mut(world.chunks.get_mut(&home).unwrap());
            chunk.block_light_correct = true;
            Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
                Some(Box::new([0xff; LIGHT_BYTES]));
            cold.pending_light.clear();
            cold.set_random_tick_speed(1);
            cold.random_block_position = BlockRandomPosition::new(549_953);
            assert_eq!(
                cold.random_block_position.clone().next_section_offset(),
                [8, 2, 8]
            );
            cold.advance_random_block_ticks();
            assert_eq!(cold.unresolved_other_random_tick, !evaporates);
            assert_eq!(
                cold.world
                    .block(position.x, position.y, position.z)
                    .unwrap()
                    .name,
                if evaporates {
                    "minecraft:air"
                } else {
                    "minecraft:water"
                }
            );
            let pending = cold.sculk_listeners[&sensor.to_array()].vibration.pending();
            assert_eq!(pending.is_some(), !evaporates);
            if let Some((_, event)) = pending {
                assert_eq!(event.event, "minecraft:block_destroy");
                assert_eq!(event.position, position.as_dvec3() + DVec3::splat(0.5));
                assert_eq!(event.source, None);
            }
        }
        Ok(())
    }

    #[test]
    fn evaporated_ice_and_neighbor_water_survive_chunk_draft() -> Result<()> {
        use native_persistence::{
            edit::{BlockChange, draft_chunk_blocks},
            nbt::{self, Tag},
            palette::{self, BlockState as SavedBlockState},
            world::ChunkPos as SavedChunkPos,
        };

        let mut cold = snowfall_session()?;
        cold.set_water_evaporation_environment(super::super::tests::bucket_environment(true));
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:water".into(),
            "minecraft:ice".into(),
            "minecraft:snow".into(),
        ])));
        let home = cold.player_chunk().unwrap();
        let position = sample(&cold) + IVec3::Y * 2;
        let neighbor = position + IVec3::X;
        let source = super::super::tests::fixture_chunk_document(home);
        let air = SavedBlockState {
            name: "minecraft:air".into(),
            properties: vec![],
        };
        let ice = SavedBlockState {
            name: "minecraft:ice".into(),
            properties: vec![],
        };
        let water = SavedBlockState {
            name: "minecraft:water".into(),
            properties: vec![("level".into(), "0".into())],
        };
        let prepared = draft_chunk_blocks(
            &source,
            SavedChunkPos {
                x: home.x,
                z: home.z,
            },
            &[(position, ice), (neighbor, water)].map(|(at, replacement)| BlockChange {
                x: at.x,
                y: at.y,
                z: at.z,
                expected: air.clone(),
                replacement,
            }),
        )?
        .document()
        .clone();
        let original = nbt::write(&prepared)?;
        let ice = state("minecraft:ice", &[]);
        let ice_id = cold.intern_block(ice.clone());
        let water_id = cold.intern_block(state("minecraft:water", &[("level", "0")]));
        let world = Arc::make_mut(&mut cold.world);
        world.set_block_id(position.x, position.y, position.z, ice_id)?;
        world.set_block_id(neighbor.x, neighbor.y, neighbor.z, water_id)?;
        let chunk = Arc::make_mut(world.chunks.get_mut(&home).unwrap());
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([0xff; LIGHT_BYTES]));
        cold.random_tick_ice(&ice, position)?;
        let draft = cold.draft_dirty_chunk_with_heightmaps_and_simulated_ticks(
            home,
            &prepared,
            &super::super::tests::test_heightmap_tags(),
            |block| {
                Ok((
                    block.name.matches("minecraft:air"),
                    block.name.matches("minecraft:water"),
                ))
            },
        )?;
        let sections = palette::decode_sections(&draft.document().value)?;
        let blocks = sections
            .iter()
            .find(|section| section.y == 0)
            .unwrap()
            .blocks
            .as_ref()
            .unwrap();
        assert!(blocks.block(8, 2, 8).unwrap().name.matches("minecraft:air"));
        assert!(
            blocks
                .block(9, 2, 8)
                .unwrap()
                .name
                .matches("minecraft:water")
        );
        let Some(Tag::List { values: ticks, .. }) = draft.document().value.get("fluid_ticks")
        else {
            panic!("missing melt neighbor ticks")
        };
        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0].get("i"),
            Some(&Tag::String("minecraft:water".into()))
        );
        assert_eq!(ticks[0].get("x"), Some(&Tag::Int(neighbor.x)));
        assert_eq!(ticks[0].get("y"), Some(&Tag::Int(neighbor.y)));
        assert_eq!(ticks[0].get("z"), Some(&Tag::Int(neighbor.z)));
        assert_eq!(ticks[0].get("t"), Some(&Tag::Int(5)));
        assert_eq!(
            draft.document().value.get("unknown_chunk_data"),
            Some(&Tag::Long(42))
        );
        assert_eq!(nbt::write(&prepared)?, original);
        Ok(())
    }

    #[test]
    fn melting_updates_surface_and_ocean_floor_heightmaps() -> Result<()> {
        for evaporates in [false, true] {
            let mut cold = snowfall_session()?;
            cold.set_water_evaporation_environment(super::super::tests::bucket_environment(
                evaporates,
            ));
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:water".into(),
                "minecraft:ice".into(),
                "minecraft:snow".into(),
            ])));
            let home = cold.player_chunk().unwrap();
            let position = sample(&cold) + IVec3::Y * 2;
            let ice = state("minecraft:ice", &[]);
            let ice_id = cold.intern_block(ice.clone());
            let stone = cold.intern_block(state("minecraft:stone", &[]));
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, ice_id)?;
            world.set_block_id(position.x, position.y - 1, position.z, stone)?;
            let chunk = Arc::make_mut(world.chunks.get_mut(&home).unwrap());
            Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
                Some(Box::new([0xff; LIGHT_BYTES]));
            let mut heights = [1; 256];
            heights[8 + 8 * 16] = 3;
            let maps = SpawnHeightmaps::from_first_available(
                HeightBounds {
                    min_y: 0,
                    max_y: 32,
                },
                &heights,
                &heights,
                &heights,
            )?;
            Arc::make_mut(&mut cold.spawn_heightmaps).insert(home, Arc::new(maps));
            let result = cold.random_tick_ice(&ice, position);
            if evaporates {
                result?;
            } else {
                assert!(format!("{:#}", result.unwrap_err()).contains("listeners"));
            }
            let maps = &cold.spawn_heightmaps[&home];
            let surface = if evaporates { 1 } else { 2 };
            assert_eq!(
                maps.highest(SpawnHeightmapKind::MotionBlocking, position.x, position.z),
                Some(surface)
            );
            assert_eq!(
                maps.highest(SpawnHeightmapKind::WorldSurface, position.x, position.z),
                Some(surface)
            );
            assert_eq!(
                maps.highest(SpawnHeightmapKind::OceanFloor, position.x, position.z),
                Some(1)
            );
            assert_eq!(
                maps.highest(SpawnHeightmapKind::WorldSurface, position.x + 1, position.z),
                Some(0)
            );
        }
        Ok(())
    }

    #[test]
    fn water_melt_captures_listener_sources_and_survives_chunk_draft() -> Result<()> {
        use native_persistence::{
            edit::{BlockChange, draft_chunk_blocks},
            nbt::Tag,
            palette::{self, BlockState as SavedBlockState},
            world::ChunkPos as SavedChunkPos,
        };
        use native_world::loaded::SavedBlockEntities;

        let (_directory, _reader, mut cold) = super::super::tests::locked_session_for_save();
        let home = cold.player_chunk().unwrap();
        let position = cold.origin + IVec3::new(8, 2, 8);
        let source = super::super::tests::fixture_chunk_document(home);
        let prepared = draft_chunk_blocks(
            &source,
            SavedChunkPos {
                x: home.x,
                z: home.z,
            },
            &[BlockChange {
                x: position.x,
                y: position.y,
                z: position.z,
                expected: SavedBlockState {
                    name: "minecraft:air".into(),
                    properties: vec![],
                },
                replacement: SavedBlockState {
                    name: "minecraft:ice".into(),
                    properties: vec![],
                },
            }],
        )?
        .document()
        .clone();
        let fingerprint = native_persistence::nbt::fingerprint(&prepared)?;
        let air = cold.states[0];
        let mut template = cold.world.chunks[&home].as_ref().clone();
        template.block_light_correct = true;
        Arc::make_mut(template.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([0xff; LIGHT_BYTES]));
        template.sections.insert(
            1,
            Arc::new(Section {
                blocks: Some(Box::new([air; BLOCK_COUNT])),
                biomes: None,
                block_light: None,
                sky_light: None,
            }),
        );
        for dx in -1..=1 {
            for dz in -1..=1 {
                let pos = ChunkPos {
                    x: home.x + dx,
                    z: home.z + dz,
                };
                let mut chunk = template.clone();
                chunk.position = pos;
                let world = Arc::make_mut(&mut cold.world);
                world.chunks.insert(pos, Arc::new(chunk));
                world
                    .saved_block_entities
                    .insert(pos, SavedBlockEntities::Empty);
                world.remember_saved_chunk_source(pos, fingerprint);
                cold.entity_chunks.insert(pos, SavedEntityData::Empty);
            }
        }
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:ice".into(),
            "minecraft:water".into(),
        ])));
        cold.set_spawn_heightmap_tags(super::super::tests::test_heightmap_tags())?;
        cold.set_water_evaporation_environment(super::super::tests::bucket_environment(false));
        let ice = state("minecraft:ice", &[]);
        let id = cold.intern_block(ice.clone());
        Arc::make_mut(&mut cold.world).set_block_id(position.x, position.y, position.z, id)?;
        cold.checked_chunk_preparation.insert(home, fingerprint);
        cold.random_tick_ice(&ice, position)?;
        assert_eq!(cold.landing_listener_sources.len(), 9);
        let draft = cold.draft_dirty_chunk_with_heightmaps_and_simulated_ticks(
            home,
            &prepared,
            &super::super::tests::test_heightmap_tags(),
            |block| {
                Ok((
                    block.name.matches("minecraft:air"),
                    block.name.matches("minecraft:water"),
                ))
            },
        )?;
        let sections = palette::decode_sections(&draft.document().value)?;
        let blocks = sections
            .iter()
            .find(|section| section.y == 0)
            .unwrap()
            .blocks
            .as_ref()
            .unwrap();
        assert!(
            blocks
                .block(8, 2, 8)
                .unwrap()
                .name
                .matches("minecraft:water")
        );
        let Some(Tag::List { values: ticks, .. }) = draft.document().value.get("fluid_ticks")
        else {
            panic!("missing melt water tick")
        };
        assert_eq!(ticks.len(), 1);
        assert_eq!(
            ticks[0].get("i"),
            Some(&Tag::String("minecraft:water".into()))
        );
        assert_eq!(ticks[0].get("x"), Some(&Tag::Int(position.x)));
        assert_eq!(ticks[0].get("y"), Some(&Tag::Int(position.y)));
        assert_eq!(ticks[0].get("z"), Some(&Tag::Int(position.z)));
        assert_eq!(ticks[0].get("t"), Some(&Tag::Int(5)));
        assert_eq!(
            draft.document().value.get("unknown_chunk_data"),
            Some(&Tag::Long(42))
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn ice_random_ticks_below_melting_match_java() -> Result<()> {
        let output = run_java_oracle(
            "IceRandomTickOracle",
            include_str!("../tests/java/IceRandomTickOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("I "))
            .collect();
        ensure!(
            rows.len() == 11,
            "unexpected ice random tick oracle row count"
        );
        for (expected_light, row) in rows.into_iter().enumerate() {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(
                fields.len() == 5,
                "invalid ice random tick oracle row: {row}"
            );
            let light: u8 = fields[1].parse()?;
            ensure!(
                usize::from(light) == expected_light && fields[2] == "1" && fields[3] == "0",
                "unexpected ice random tick oracle result: {row}"
            );
            let mut cold = tick_ice_at_light(light)?;
            assert!(!cold.unresolved_other_random_tick, "{row}");
            assert_eq!(
                cold.level_random.next_int(),
                fields[4].parse::<i32>()?,
                "{row}"
            );
            let position = sample(&cold);
            assert_eq!(
                cold.world.block(position.x, position.y, position.z),
                Some(&state("minecraft:ice", &[])),
                "{row}"
            );
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn ordinary_ice_melting_and_neighbor_order_match_java() -> Result<()> {
        let output = run_java_oracle(
            "IceMeltOracle",
            include_str!("../tests/java/IceMeltOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("M "))
            .collect();
        ensure!(
            rows.len() == 1_232,
            "unexpected ice melting oracle row count"
        );
        let environments = [
            super::super::tests::bucket_environment(false),
            super::super::tests::bucket_environment(true),
        ];
        let mut seen = BTreeSet::new();
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 11, "invalid ice melting oracle row: {row}");
            let light: u8 = fields[1].parse()?;
            let evaporates: bool = fields[2].parse()?;
            let kind: usize = fields[3].parse()?;
            let mask: u8 = fields[4].parse()?;
            let seed: i64 = fields[5].parse()?;
            let writes: u64 = fields[7].parse()?;
            let events: u8 = fields[8].parse()?;
            ensure!(
                [0, 10, 11, 15].contains(&light)
                    && kind < 11
                    && [1, 2, 4, 8, 16, 32, 63].contains(&mask)
                    && [0, 42].contains(&seed)
                    && writes <= 1
                    && events <= 1,
                "invalid ice melting oracle settings: {row}"
            );
            ensure!(
                seen.insert((light, evaporates, kind, mask, seed)),
                "duplicate oracle row: {row}"
            );
            let mut cold = snowfall_session()?;
            cold.set_water_evaporation_environment(Arc::clone(
                &environments[usize::from(evaporates)],
            ));
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:ice".into(),
                "minecraft:frosted_ice".into(),
                "minecraft:water".into(),
                "minecraft:sand".into(),
                "minecraft:red_sand".into(),
                "minecraft:gravel".into(),
                "minecraft:magma_block".into(),
                "minecraft:soul_sand".into(),
                "minecraft:snow".into(),
            ])));
            let home = cold.player_chunk().unwrap();
            let chunk = Arc::make_mut(
                Arc::make_mut(&mut cold.world)
                    .chunks
                    .get_mut(&home)
                    .unwrap(),
            );
            Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
                Some(Box::new([light * 0x11; LIGHT_BYTES]));
            let position = sample(&cold) + IVec3::Y * 2;
            let ice = state("minecraft:ice", &[]);
            let ice_id = cold.intern_block(ice.clone());
            let stone = cold.intern_block(state("minecraft:stone", &[]));
            let neighbor = match kind {
                0 => state("minecraft:air", &[]),
                1 => state("minecraft:stone", &[]),
                2 => ice.clone(),
                3 => state("minecraft:frosted_ice", &[("age", "1")]),
                4 => state("minecraft:water", &[("level", "0")]),
                5 => state("minecraft:water", &[("level", "1")]),
                6 => state("minecraft:sand", &[]),
                7 => state("minecraft:red_sand", &[]),
                8 => state("minecraft:gravel", &[]),
                9 => state("minecraft:magma_block", &[]),
                _ => state("minecraft:soul_sand", &[]),
            };
            let neighbor_id = cold.intern_block(neighbor);
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, ice_id)?;
            for (index, direction) in [
                IVec3::NEG_Y,
                IVec3::Y,
                IVec3::NEG_Z,
                IVec3::Z,
                IVec3::NEG_X,
                IVec3::X,
            ]
            .into_iter()
            .enumerate()
            {
                let at = position + direction;
                world.set_block_id(
                    at.x,
                    at.y,
                    at.z,
                    if mask & (1 << index) != 0 {
                        neighbor_id
                    } else {
                        stone
                    },
                )?;
            }
            cold.level_random = LegacyRandom::new(seed);
            let revision = cold.revision;
            let subtick = cold.next_sub_tick;
            let result = cold.random_tick_ice(&ice, position);
            if light > 10 && !evaporates {
                assert!(
                    format!("{:#}", result.unwrap_err()).contains("listeners"),
                    "{row}"
                );
            } else {
                result.with_context(|| format!("ice melting oracle: {row}"))?;
            }
            assert_eq!(
                cold.world
                    .block(position.x, position.y, position.z)
                    .unwrap()
                    .name,
                format!("minecraft:{}", fields[6]),
                "{row}"
            );
            assert_eq!(cold.revision - revision, writes, "{row}");
            assert_eq!(events, u8::from(light > 10 && !evaporates), "{row}");
            assert_eq!(
                cold.level_random.next_int(),
                fields[9].parse::<i32>()?,
                "{row}"
            );
            let expected: Vec<_> = if fields[10] == "-" {
                Vec::new()
            } else {
                fields[10].split(';').collect()
            };
            assert_eq!(cold.next_sub_tick - subtick, expected.len() as i64, "{row}");
            let mut unique = BTreeSet::new();
            let expected_unique: Vec<_> = expected
                .into_iter()
                .filter(|tick| unique.insert(*tick))
                .collect();
            let mut actual: Vec<(i64, String)> = cold
                .fluid_ticks
                .iter()
                .map(|(order, tick)| {
                    let key = tick.key;
                    (
                        order.2,
                        format!(
                            "{},{},{}:5:{}",
                            key.x - position.x,
                            key.y - position.y,
                            key.z - position.z,
                            if key.source { "water" } else { "flowing_water" }
                        ),
                    )
                })
                .collect();
            actual.extend(cold.sand_ticks.iter().map(|(order, tick)| {
                (
                    order.2,
                    format!(
                        "{},{},{}:2:{}",
                        tick.x - position.x,
                        tick.y - position.y,
                        tick.z - position.z,
                        tick.kind.id().strip_prefix("minecraft:").unwrap()
                    ),
                )
            }));
            actual.extend(cold.bubble_ticks.iter().map(|(order, tick)| {
                (
                    order.2,
                    format!(
                        "{},{},{}:20:{}",
                        tick.x - position.x,
                        tick.y - position.y,
                        tick.z - position.z,
                        tick.kind.id().strip_prefix("minecraft:").unwrap()
                    ),
                )
            }));
            actual.sort_by_key(|(order, _)| *order);
            let actual: Vec<_> = actual.into_iter().map(|(_, value)| value).collect();
            assert_eq!(actual, expected_unique, "{row}");
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn freezing_and_following_snow_match_java() -> Result<()> {
        let output = run_java_oracle(
            "PrecipitationFreezeOracle",
            include_str!("../tests/java/PrecipitationFreezeOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("R "))
            .collect();
        ensure!(rows.len() == 4_608, "unexpected freezing oracle row count");
        let mut seen = BTreeSet::new();
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 15, "invalid freezing oracle row: {row}");
            let support: bool = fields[1].parse()?;
            let temperature: usize = fields[2].parse()?;
            let raining: bool = fields[3].parse()?;
            let light: u8 = fields[4].parse()?;
            let limit: i32 = fields[5].parse()?;
            let level: u8 = fields[6].parse()?;
            let neighbors: usize = fields[7].parse()?;
            let depth: i32 = fields[8].parse()?;
            let empty_tagged: bool = fields[9].parse()?;
            let snow: u8 = fields[11].parse()?;
            let writes: u64 = fields[12].parse()?;
            ensure!(
                temperature <= 1
                    && [0, 9, 10, 11].contains(&light)
                    && [0, 8].contains(&limit)
                    && [0, 1, 8].contains(&level)
                    && neighbors < 6
                    && (0..=1).contains(&depth)
                    && snow <= 1
                    && writes <= 2,
                "invalid freezing oracle settings: {row}"
            );
            ensure!(
                seen.insert((
                    support,
                    temperature,
                    raining,
                    light,
                    limit,
                    level,
                    neighbors,
                    depth,
                    empty_tagged
                )),
                "duplicate freezing oracle row: {row}"
            );
            let mut cold = snowfall_session()?;
            cold.set_weather(
                Some(true),
                Some(native_persistence::world::SavedWeather {
                    raining,
                    ..Default::default()
                }),
                false,
            );
            cold.set_snow_accumulation_limit(limit)?;
            cold.set_farmland_water_tag(Arc::new(if empty_tagged {
                BTreeSet::from([
                    "minecraft:empty".into(),
                    "minecraft:water".into(),
                    "minecraft:flowing_water".into(),
                ])
            } else {
                BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()])
            }));
            cold.set_snow_support_tags(if support {
                super::super::tests::fixture_snow_tags(&[], &["minecraft:ice"])
            } else {
                super::super::tests::fixture_snow_tags(&["minecraft:ice"], &[])
            });
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:water".into(),
                "minecraft:ice".into(),
                "minecraft:snow".into(),
                "minecraft:sand".into(),
                "minecraft:red_sand".into(),
                "minecraft:gravel".into(),
            ])));
            Arc::make_mut(cold.biome_climates.as_mut().unwrap())
                .get_mut("minecraft:test")
                .unwrap()
                .temperature = if temperature == 0 { 0.0 } else { 0.15 };
            let home = cold.player_chunk().unwrap();
            if depth == 1 {
                let heights = [2; 256];
                let maps = SpawnHeightmaps::from_first_available(
                    HeightBounds {
                        min_y: 0,
                        max_y: 32,
                    },
                    &heights,
                    &heights,
                    &heights,
                )?;
                Arc::make_mut(&mut cold.spawn_heightmaps).insert(home, Arc::new(maps));
            }
            let chunk = Arc::make_mut(
                Arc::make_mut(&mut cold.world)
                    .chunks
                    .get_mut(&home)
                    .unwrap(),
            );
            Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
                Some(Box::new([light * 0x11; LIGHT_BYTES]));
            let position = sample(&cold) + IVec3::Y * depth;
            let water =
                cold.intern_block(state("minecraft:water", &[("level", &level.to_string())]));
            let source = cold.intern_block(state("minecraft:water", &[("level", "0")]));
            let flowing = cold.intern_block(state("minecraft:water", &[("level", "1")]));
            let stone = cold.intern_block(state("minecraft:stone", &[]));
            let sand = cold.intern_block(state("minecraft:sand", &[]));
            let red_sand = cold.intern_block(state("minecraft:red_sand", &[]));
            let gravel = cold.intern_block(state("minecraft:gravel", &[]));
            let world = Arc::make_mut(&mut cold.world);
            world.set_block_id(position.x, position.y, position.z, water)?;
            if depth == 1 {
                world.set_block_id(position.x, position.y - 1, position.z, source)?;
            }
            for (index, direction) in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z]
                .into_iter()
                .enumerate()
            {
                let id = if neighbors >= 3 && index == 0 {
                    match neighbors {
                        3 => sand,
                        4 => red_sand,
                        _ => gravel,
                    }
                } else if neighbors == 2 || ((neighbors == 1 || neighbors >= 3) && index != 0) {
                    if index % 2 == 0 { flowing } else { source }
                } else {
                    stone
                };
                let at = position + direction;
                world.set_block_id(at.x, at.y, at.z, id)?;
            }
            cold.level_random = LegacyRandom::new(42);
            let revision = cold.revision;
            let subtick = cold.next_sub_tick;
            let mut changed = BTreeSet::new();
            cold.apply_precipitation_effects(position, &mut changed)
                .with_context(|| format!("freezing oracle: {row}"))?;
            assert_eq!(
                cold.world
                    .block(position.x, position.y, position.z)
                    .unwrap()
                    .name,
                format!("minecraft:{}", fields[10]),
                "{row}"
            );
            let top = position + IVec3::Y;
            assert_eq!(
                cold.world
                    .block(top.x, top.y, top.z)
                    .and_then(native_world::collision::snow_layers)
                    .unwrap_or(0),
                snow,
                "{row}"
            );
            assert_eq!(cold.revision - revision, writes, "{row}");
            assert_eq!(
                cold.level_random.next_int(),
                fields[13].parse::<i32>()?,
                "{row}"
            );
            let expected: Vec<_> = if fields[14] == "-" {
                Vec::new()
            } else {
                fields[14].split(';').collect()
            };
            assert_eq!(cold.next_sub_tick - subtick, expected.len() as i64, "{row}");
            let mut unique = BTreeSet::new();
            let expected_unique: Vec<_> = expected
                .into_iter()
                .filter(|tick| unique.insert(*tick))
                .collect();
            let mut actual: Vec<_> = cold
                .fluid_ticks
                .iter()
                .map(|(order, tick)| {
                    let key = tick.key;
                    (
                        order.2,
                        format!(
                            "{},{},{}:5:{}",
                            key.x - position.x,
                            key.y - position.y,
                            key.z - position.z,
                            if key.source { "source" } else { "flowing" }
                        ),
                    )
                })
                .collect();
            actual.extend(cold.sand_ticks.iter().map(|(order, tick)| {
                (
                    order.2,
                    format!(
                        "{},{},{}:2:{}",
                        tick.x - position.x,
                        tick.y - position.y,
                        tick.z - position.z,
                        tick.kind.id().strip_prefix("minecraft:").unwrap(),
                    ),
                )
            }));
            actual.sort_by_key(|(subtick, _)| *subtick);
            let actual: Vec<_> = actual.into_iter().map(|(_, tick)| tick).collect();
            assert_eq!(actual, expected_unique, "{row}");
        }
        Ok(())
    }

    #[test]
    fn snowfall_places_and_grows_snow_with_player_push() -> Result<()> {
        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        let top = position + IVec3::Y;
        let original_player = cold.motion.position;
        assert_eq!(cold.apply_precipitation_snow(position)?, 0);
        assert_eq!(
            cold.world.block(top.x, top.y, top.z),
            Some(&state("minecraft:snow", &[("layers", "1")]))
        );
        assert_eq!(cold.motion.position, original_player);
        let maps = cold
            .spawn_heightmaps
            .get(&cold.player_chunk().unwrap())
            .unwrap();
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, top.x, top.z),
            Some(0)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::WorldSurface, top.x, top.z),
            Some(1)
        );
        assert_eq!(cold.apply_precipitation_snow(position)?, 0);
        assert_eq!(
            cold.world.block(top.x, top.y, top.z),
            Some(&state("minecraft:snow", &[("layers", "2")]))
        );
        assert_eq!(cold.motion.position.y, original_player.y + 0.125);
        Ok(())
    }

    #[test]
    fn snowfall_updates_random_tick_sections_before_sampling() -> Result<()> {
        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        let top = position + IVec3::Y;
        let mut expected = force_center_precipitation(&mut cold);
        expected.next_section_offset();
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected);
        assert_eq!(
            cold.world.block(top.x, top.y, top.z),
            Some(&state("minecraft:snow", &[("layers", "1")]))
        );
        cold.validate_precipitation_for_save()?;
        Ok(())
    }

    #[test]
    fn snowfall_activates_a_previously_empty_upper_section() -> Result<()> {
        let mut cold = snowfall_session()?;
        let home = cold.player_chunk().context("test chunk missing")?;
        let position = sample(&cold);
        let stone = cold.intern_block(state("minecraft:stone", &[]));
        Arc::make_mut(&mut cold.world).set_block_id(position.x, 15, position.z, stone)?;
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut cold.world)
                .chunks
                .get_mut(&home)
                .context("test chunk missing")?,
        );
        let biome = chunk
            .sections
            .get(&0)
            .context("test section missing")?
            .biomes
            .as_ref()
            .context("test biomes missing")?[0];
        chunk.sections.insert(
            1,
            Arc::new(Section {
                blocks: None,
                biomes: Some(Box::new([biome; BIOME_COUNT])),
                block_light: Some(Box::new([0; LIGHT_BYTES])),
                sky_light: None,
            }),
        );
        let maps = SpawnHeightmaps::from_first_available(
            HeightBounds {
                min_y: 0,
                max_y: 32,
            },
            &[16; 256],
            &[16; 256],
            &[16; 256],
        )?;
        Arc::make_mut(&mut cold.spawn_heightmaps).insert(home, Arc::new(maps));
        let mut expected = force_center_precipitation(&mut cold);
        expected.next_section_offset();
        cold.advance_chunk_random_ticks(true);
        assert_eq!(cold.random_block_position, expected);
        assert_eq!(
            cold.world.block(position.x, 16, position.z),
            Some(&state("minecraft:snow", &[("layers", "1")]))
        );
        cold.validate_precipitation_for_save()?;
        Ok(())
    }

    #[test]
    fn snowfall_updates_snowy_surfaces_using_active_tag() -> Result<()> {
        for tagged in [false, true] {
            let mut cold = snowfall_session()?;
            let position = sample(&cold);
            cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:snow".into(),
                "minecraft:grass_block".into(),
            ])));
            cold.set_snowy_tag(Arc::new(if tagged {
                BTreeSet::from(["minecraft:snow".into()])
            } else {
                BTreeSet::new()
            }));
            let grass = cold.intern_block(state("minecraft:grass_block", &[("snowy", "false")]));
            Arc::make_mut(&mut cold.world)
                .set_block_id(position.x, position.y, position.z, grass)?;
            cold.apply_precipitation_snow(position)?;
            assert_eq!(
                cold.world.block(position.x, position.y, position.z),
                Some(&state(
                    "minecraft:grass_block",
                    &[("snowy", if tagged { "true" } else { "false" })]
                ))
            );
        }
        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        cold.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:snow".into(),
            "minecraft:grass_block".into(),
        ])));
        let grass = cold.intern_block(state("minecraft:grass_block", &[("snowy", "false")]));
        Arc::make_mut(&mut cold.world).set_block_id(position.x, position.y, position.z, grass)?;
        assert!(cold.apply_precipitation_snow(position).is_err());
        assert_eq!(
            cold.world.block(position.x, position.y + 1, position.z),
            Some(&state("minecraft:air", &[]))
        );
        Ok(())
    }

    #[test]
    fn growing_snow_pushes_items_and_orbs_but_not_spectators() -> Result<()> {
        use native_persistence::nbt::Tag;

        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        cold.apply_precipitation_snow(position)?;
        cold.set_game_mode(GameMode::Spectator);
        let before_player = cold.motion.position;
        let entity_position = (position + IVec3::Y).as_dvec3() + DVec3::new(0.5, 0.0, 0.5);
        cold.dropped_items
            .spawn_saved(crate::saved_item::SavedItemState {
                source: Arc::new(Tag::Compound(vec![])),
                uuid: None,
                position: entity_position,
                velocity: DVec3::ZERO,
                on_ground: false,
                no_gravity: true,
                age: 0,
                pickup_delay: i16::MAX,
                health: 5,
                fire_ticks: 0,
                invulnerable: false,
                invulnerable_time: 0,
                owner: None,
                thrower: None,
                stack: crate::inventory::ItemStack::new(
                    "minecraft:stone".into(),
                    1,
                    64,
                    Tag::Compound(vec![]),
                )
                .context("test item stack is invalid")?,
            });
        cold.experience_orbs
            .spawn_saved(crate::saved_orb::SavedOrb {
                source: Arc::new(Tag::Compound(vec![])),
                uuid: None,
                position: entity_position,
                velocity: DVec3::ZERO,
                on_ground: false,
                no_gravity: true,
                age: 0,
                value: 1,
                count: 1,
                health: 5,
                fire_ticks: 0,
                invulnerable: false,
                invulnerable_time: 0,
            });
        cold.apply_precipitation_snow(position)?;
        assert_eq!(cold.motion.position, before_player);
        assert_eq!(
            cold.dropped_items.snapshot()[0].position.y,
            entity_position.y + 0.125
        );
        assert_eq!(
            cold.experience_orbs.snapshot()[0].position.y,
            entity_position.y + 0.125
        );
        Ok(())
    }

    fn saved_entities(position: DVec3) -> Vec<native_persistence::nbt::Tag> {
        use native_persistence::nbt::{Tag, TagType};
        let position_tag = || Tag::List {
            element_type: TagType::Double,
            values: position.to_array().into_iter().map(Tag::Double).collect(),
        };
        vec![
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:item".into())),
                ("UUID".into(), Tag::IntArray(vec![1, 2, 3, 4])),
                ("Pos".into(), position_tag()),
                ("NoGravity".into(), Tag::Byte(1)),
                ("PickupDelay".into(), Tag::Short(i16::MAX)),
                (
                    "Item".into(),
                    Tag::Compound(vec![
                        ("id".into(), Tag::String("minecraft:stone".into())),
                        ("count".into(), Tag::Int(1)),
                    ]),
                ),
                ("unknown".into(), Tag::Int(123)),
            ]),
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:experience_orb".into())),
                ("UUID".into(), Tag::IntArray(vec![5, 6, 7, 8])),
                ("Pos".into(), position_tag()),
                ("NoGravity".into(), Tag::Byte(1)),
                ("Value".into(), Tag::Short(1)),
                ("unknown".into(), Tag::Int(456)),
            ]),
        ]
    }

    fn install_saved_entities(
        session: &mut LoadedSession,
        entities: Vec<native_persistence::nbt::Tag>,
    ) -> Result<ChunkPos> {
        use native_persistence::nbt::{NamedTag, Tag, TagType};
        let pos = session
            .player_chunk()
            .context("test chunk is unavailable")?;
        let chunk = native_persistence::world::SavedEntityChunk {
            position: native_persistence::world::ChunkPos { x: pos.x, z: pos.z },
            document: Arc::new(NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    ("Position".into(), Tag::IntArray(vec![pos.x, pos.z])),
                    (
                        "Entities".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: entities,
                        },
                    ),
                ]),
            }),
        };
        session.set_initial_entity_chunk(pos, SavedEntityData::Present(Arc::new(chunk)))?;
        Ok(pos)
    }

    #[test]
    fn growing_snow_pushes_saved_entities_and_preserves_their_data() -> Result<()> {
        use native_persistence::nbt::Tag;
        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        let entity_position = (position + IVec3::Y).as_dvec3() + DVec3::new(0.5, 0.0, 0.5);
        let home = install_saved_entities(&mut cold, saved_entities(entity_position))?;
        cold.activate_saved_items();
        cold.activate_saved_orbs();
        cold.apply_precipitation_snow(position)?;
        cold.apply_precipitation_snow(position)?;
        let draft = cold.draft_existing_entity_chunk(home)?;
        let Tag::List { values, .. } = draft.document().value.get("Entities").unwrap() else {
            panic!("missing entity list")
        };
        let item = crate::saved_item::read(&values[0])?.unwrap();
        let orb = crate::saved_orb::read(&values[1])?.unwrap();
        assert_eq!(item.position.y, entity_position.y + 0.125);
        assert_eq!(orb.position.y, entity_position.y + 0.125);
        assert_eq!(item.source.get("unknown"), Some(&Tag::Int(123)));
        assert_eq!(orb.source.get("unknown"), Some(&Tag::Int(456)));
        Ok(())
    }

    #[test]
    fn growing_snow_rejects_ambiguous_or_unsimulated_saved_entities() -> Result<()> {
        use native_persistence::nbt::{Tag, TagType};
        for case in [
            "duplicate id",
            "duplicate position",
            "duplicate uuid",
            "outside",
            "mob",
        ] {
            let mut cold = snowfall_session()?;
            let position = sample(&cold);
            let top = position + IVec3::Y;
            let entity_position = top.as_dvec3() + DVec3::new(0.5, 0.0, 0.5);
            let entities = saved_entities(entity_position);
            install_saved_entities(&mut cold, entities.clone())?;
            cold.activate_saved_items();
            cold.activate_saved_orbs();
            cold.apply_precipitation_snow(position)?;
            let mut malformed = entities;
            let Tag::Compound(fields) = &mut malformed[0] else {
                unreachable!()
            };
            match case {
                "duplicate id" => fields.push(("id".into(), Tag::String("minecraft:pig".into()))),
                "duplicate position" => fields.push((
                    "Pos".into(),
                    Tag::List {
                        element_type: TagType::Double,
                        values: vec![Tag::Double(0.0); 3],
                    },
                )),
                "duplicate uuid" => fields.push(("UUID".into(), Tag::IntArray(vec![8, 7, 6, 5]))),
                "outside" => {
                    let (_, tag) = fields
                        .iter_mut()
                        .find(|(key, _)| key.matches("Pos"))
                        .unwrap();
                    *tag = Tag::List {
                        element_type: TagType::Double,
                        values: [
                            entity_position.x + 32.0,
                            entity_position.y,
                            entity_position.z,
                        ]
                        .into_iter()
                        .map(Tag::Double)
                        .collect(),
                    };
                }
                "mob" => {
                    let (_, tag) = fields
                        .iter_mut()
                        .find(|(key, _)| key.matches("id"))
                        .unwrap();
                    *tag = Tag::String("minecraft:pig".into());
                }
                _ => unreachable!(),
            }
            install_saved_entities(&mut cold, malformed)?;
            let before = cold.motion.position;
            assert!(cold.apply_precipitation_snow(position).is_err(), "{case}");
            assert_eq!(cold.motion.position, before, "{case}");
            assert_eq!(
                cold.world.block(top.x, top.y, top.z),
                Some(&state("minecraft:snow", &[("layers", "1")])),
                "{case}"
            );
        }
        Ok(())
    }

    #[test]
    fn snowfall_rejects_unknown_neighbors_and_unavailable_entity_data_before_changes() -> Result<()>
    {
        let mut cold = snowfall_session()?;
        let position = sample(&cold);
        let top = position + IVec3::Y;
        let chest = cold.intern_block(state(
            "minecraft:chest",
            &[
                ("facing", "north"),
                ("type", "single"),
                ("waterlogged", "false"),
            ],
        ));
        let neighbor = top + IVec3::X;
        Arc::make_mut(&mut cold.world).set_block_id(neighbor.x, neighbor.y, neighbor.z, chest)?;
        assert!(cold.apply_precipitation_snow(position).is_err());
        assert_eq!(
            cold.world.block(top.x, top.y, top.z),
            Some(&state("minecraft:air", &[]))
        );
        let air = cold.states[0];
        Arc::make_mut(&mut cold.world).set_block_id(neighbor.x, neighbor.y, neighbor.z, air)?;
        cold.apply_precipitation_snow(position)?;
        cold.entity_chunks.clear();
        let before = cold.motion.position;
        assert!(cold.apply_precipitation_snow(position).is_err());
        assert_eq!(cold.motion.position, before);
        assert_eq!(
            cold.world.block(top.x, top.y, top.z),
            Some(&state("minecraft:snow", &[("layers", "1")]))
        );
        Ok(())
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
    fn snowfall_and_entity_push_match_java() -> Result<()> {
        let output = run_java_oracle(
            "PrecipitationSnowOracle",
            include_str!("../tests/java/PrecipitationSnowOracle.java"),
        )?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        ensure!(rows.len() == 864, "unexpected snowfall oracle row count");
        let mut seen = BTreeSet::new();
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 11, "invalid snowfall oracle row: {row}");
            let temperature: usize = fields[1].parse()?;
            let light: u8 = fields[2].parse()?;
            let limit: i32 = fields[3].parse()?;
            let old_layers: u8 = fields[4].parse()?;
            let player_present: bool = fields[5].parse()?;
            let seed: i64 = fields[6].parse()?;
            let writes: u8 = fields[7].parse()?;
            let new_layers: u8 = fields[8].parse()?;
            ensure!(
                temperature <= 1
                    && [0, 9, 10].contains(&light)
                    && [0, 1, 2, 8].contains(&limit)
                    && old_layers <= 8
                    && [0, 42].contains(&seed)
                    && writes <= 1
                    && new_layers <= 8,
                "invalid snowfall oracle settings: {row}"
            );
            ensure!(
                seen.insert((temperature, light, limit, old_layers, player_present, seed)),
                "duplicate snowfall oracle row: {row}"
            );
            let mut cold = snowfall_session()?;
            cold.set_snow_accumulation_limit(limit)?;
            Arc::make_mut(
                cold.biome_climates
                    .as_mut()
                    .context("test climate missing")?,
            )
            .get_mut("minecraft:test")
            .context("test biome missing")?
            .temperature = if temperature == 0 { 0.0 } else { 0.15 };
            let home = cold.player_chunk().context("test chunk missing")?;
            let chunk = Arc::make_mut(
                Arc::make_mut(&mut cold.world)
                    .chunks
                    .get_mut(&home)
                    .context("test chunk missing")?,
            );
            Arc::make_mut(chunk.sections.get_mut(&0).context("test section missing")?)
                .block_light = Some(Box::new([light * 0x11; LIGHT_BYTES]));
            let position = sample(&cold);
            let top = position + IVec3::Y;
            if old_layers != 0 {
                let snow = cold.intern_block(state(
                    "minecraft:snow",
                    &[("layers", &old_layers.to_string())],
                ));
                Arc::make_mut(&mut cold.world).set_block_id(top.x, top.y, top.z, snow)?;
            }
            if !player_present {
                cold.motion.position.x = 2.5;
                cold.player.position = cold.motion.position.as_vec3();
            }
            let before = cold.motion.position.y;
            cold.level_random = LegacyRandom::new(seed);
            if writes == 0 {
                cold.certify_precipitation_no_effect(position)?;
            } else {
                cold.apply_precipitation_snow(position)?;
            }
            let actual = cold
                .world
                .block(top.x, top.y, top.z)
                .context("test snow block missing")?;
            let layers = native_world::collision::snow_layers(actual).unwrap_or(0);
            assert_eq!(layers, new_layers, "{row}");
            let expected_push = if fields[9] == "-" {
                0.0
            } else {
                fields[9].parse::<f64>()?
            };
            assert!(
                (cold.motion.position.y - before - expected_push).abs() < 1.0e-10,
                "{row}"
            );
            assert_eq!(
                cold.level_random.next_int(),
                fields[10].parse::<i32>()?,
                "{row}"
            );
        }

        let neighbor_rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("N "))
            .collect();
        ensure!(
            neighbor_rows.len() == 1_344,
            "unexpected snow neighbor row count"
        );
        let names = [
            "air",
            "cave_air",
            "void_air",
            "stone",
            "granite",
            "diorite",
            "andesite",
            "dirt",
            "coarse_dirt",
            "rooted_dirt",
            "clay",
            "ice",
            "snow_block",
            "netherrack",
        ];
        let mut cold = snowfall_session()?;
        cold.set_vanilla_block_ids(Arc::new(
            names
                .iter()
                .map(|name| format!("minecraft:{name}"))
                .chain(["minecraft:snow".to_owned()])
                .collect(),
        ));
        let target = IVec3::new(8, 1, 8);
        let mut seen = BTreeSet::new();
        for row in neighbor_rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 9, "invalid snow neighbor row: {row}");
            let name = fields[1];
            let direction = match fields[2] {
                "down" => IVec3::NEG_Y,
                "up" => IVec3::Y,
                "north" => IVec3::NEG_Z,
                "south" => IVec3::Z,
                "west" => IVec3::NEG_X,
                "east" => IVec3::X,
                _ => anyhow::bail!("unknown snow neighbor direction: {row}"),
            };
            let layers: u8 = fields[3].parse()?;
            let seed: i64 = fields[4].parse()?;
            ensure!(
                names.contains(&name) && (1..=8).contains(&layers) && [0, 42].contains(&seed),
                "invalid snow neighbor settings: {row}"
            );
            ensure!(
                seen.insert((name.to_owned(), fields[2].to_owned(), layers, seed)),
                "duplicate snow neighbor row: {row}"
            );
            assert_eq!(fields[5], "true", "{row}");
            assert_eq!(fields[6], "0", "{row}");
            for value in [fields[7], fields[8]] {
                assert_eq!(
                    value.parse::<i32>()?,
                    LegacyRandom::new(seed).next_int(),
                    "{row}"
                );
            }
            let neighbor = target - direction;
            let absolute = cold.origin + neighbor;
            let previous = cold
                .world
                .block_id(absolute.x, absolute.y, absolute.z)
                .context("test neighbor missing")?;
            let id = cold.intern_block(state(&format!("minecraft:{name}"), &[]));
            Arc::make_mut(&mut cold.world).set_block_id(absolute.x, absolute.y, absolute.z, id)?;
            assert!(cold.validate_snow_neighbors(target).is_ok(), "{row}");
            Arc::make_mut(&mut cold.world)
                .set_block_id(absolute.x, absolute.y, absolute.z, previous)?;
        }
        Ok(())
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
