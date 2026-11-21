//! Apply sugar cane random ticks with the supported live neighbor callbacks.

use super::*;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
    pub fn set_sugar_cane_support_tags(
        &mut self,
        tags: Arc<crate::sugar_cane::SugarCaneSupportTags>,
    ) {
        self.sugar_cane_support = Some(tags);
    }

    fn sugar_cane_block(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<BlockState> {
        if let Some((_, state)) = changes
            .iter()
            .rev()
            .find(|(position, _)| *position == relative)
        {
            return Ok(state.clone());
        }
        let Cell::State(id) = cell(
            &self.world,
            self.origin,
            self.bounds,
            relative,
            self.states[0],
        ) else {
            anyhow::bail!("sugar cane neighbor is unavailable")
        };
        self.world
            .state(id)
            .cloned()
            .context("invalid sugar cane neighbor")
    }

    fn sugar_cane_survives(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        let below = add(relative, IVec3::NEG_Y).context("sugar cane support overflow")?;
        let base = self.sugar_cane_block(below, changes)?;
        if base.name == "minecraft:sugar_cane" {
            ensure!(
                crate::sugar_cane::age(&base).is_some(),
                "invalid sugar cane support"
            );
            return Ok(true);
        }
        let tags = self
            .sugar_cane_support
            .as_ref()
            .context("sugar cane support tags are unavailable")?;
        if !tags.supports(&base)? {
            return Ok(false);
        }
        for direction in [IVec3::NEG_Z, IVec3::X, IVec3::Z, IVec3::NEG_X] {
            let neighbor = add(below, direction).context("sugar cane support overflow")?;
            if tags.adjacent(&self.sugar_cane_block(neighbor, changes)?)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The caller applies these schedules immediately after the corresponding
    /// write. Other neighbor callbacks must be proven inert before any write.
    fn sugar_cane_shape_effects(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<Vec<(IVec3, FallingKind)>> {
        let mut falling = Vec::new();
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Z,
            IVec3::Z,
            IVec3::NEG_Y,
            IVec3::Y,
        ] {
            let neighbor = add(relative, direction).context("sugar cane neighbor overflow")?;
            let block = self.sugar_cane_block(neighbor, changes)?;
            if block.name == "minecraft:sugar_cane" {
                ensure!(
                    crate::sugar_cane::age(&block).is_some(),
                    "invalid neighboring sugar cane"
                );
                ensure!(
                    self.sugar_cane_survives(neighbor, changes)?,
                    "neighboring sugar cane requires a survival tick"
                );
            } else if block.properties.is_empty() && sugar_cane_plain_vegetation(&block.name) {
                let below = add(neighbor, IVec3::NEG_Y).context("vegetation support overflow")?;
                let support = self.sugar_cane_block(below, changes)?;
                let tags = self
                    .sugar_cane_support
                    .as_ref()
                    .context("vegetation support tag is unavailable")?;
                ensure!(
                    tags.supports_vegetation(&support)?,
                    "neighboring vegetation would break"
                );
            } else if block.properties.is_empty()
                && matches!(
                    block.name.as_str(),
                    "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
                )
            {
                falling.push((
                    neighbor,
                    FallingKind::from_id(&block.name).expect("known falling block"),
                ));
            } else if (block.properties.is_empty()
                && (matches!(
                    block.name.as_str(),
                    "minecraft:air"
                        | "minecraft:cave_air"
                        | "minecraft:void_air"
                        | "minecraft:glass"
                ) || crate::worldgen::inert_generated_full_cube(&block.name)))
                || (matches!(
                    block.name.as_str(),
                    "minecraft:grass_block" | "minecraft:mycelium" | "minecraft:podzol"
                ) && block.properties.len() == 1
                    && block
                        .properties
                        .get("snowy")
                        .is_some_and(|value| value == "false"))
            {
                // These callbacks leave the neighboring state and queues unchanged.
            } else {
                anyhow::bail!("unsupported sugar cane neighbor {}", block.name);
            }
        }
        Ok(falling)
    }

    pub(super) fn random_tick_sugar_cane(
        &mut self,
        state: &BlockState,
        absolute: IVec3,
    ) -> Result<bool> {
        ensure!(
            !self.notifying_blocks && self.block_notifications.is_empty(),
            "pending block notifications"
        );
        let growth = crate::sugar_cane::random_tick(state, absolute, |position| {
            let relative =
                subtract(position, self.origin).context("sugar cane position is unavailable")?;
            self.sugar_cane_block(relative, &[])
        })?;
        let relative =
            subtract(absolute, self.origin).context("sugar cane position is unavailable")?;
        let (upper, next_age) = match growth {
            crate::sugar_cane::Growth::None => return Ok(false),
            crate::sugar_cane::Growth::Age(age) => (None, age),
            crate::sugar_cane::Growth::Grow(position) => {
                let upper =
                    subtract(position, self.origin).context("sugar cane target is unavailable")?;
                (Some((position, upper)), 0)
            }
        };
        let reset = crate::sugar_cane::state(next_age);
        let mut changes = Vec::new();
        let mut placement = None;
        if let Some((position, upper)) = upper
            && position.y >= self.bounds.min_y
            && position.y < self.bounds.max_y
        {
            changes.push((upper, crate::sugar_cane::state(0)));
            placement = Some((upper, self.sugar_cane_shape_effects(upper, &changes)?));
        }
        changes.push((relative, reset.clone()));
        let reset_effects = self.sugar_cane_shape_effects(relative, &changes)?;
        let reset_id = self.intern_block(reset);
        self.check_block_set(relative, reset_id, false, false)
            .context("sugar cane age update is unavailable")?;
        let placement = placement
            .map(|(upper, effects)| -> Result<_> {
                let id = self.intern_block(crate::sugar_cane::state(0));
                let checked = self
                    .check_block_set(upper, id, false, false)
                    .context("sugar cane growth target is unavailable")?;
                Ok((upper, id, checked, effects))
            })
            .transpose()?;
        let recheck_upper_section = placement.is_some()
            && upper.is_some_and(|(position, _)| {
                position.y.div_euclid(16) != absolute.y.div_euclid(16)
            });
        if let Some((upper, id, checked, effects)) = placement {
            ensure!(
                self.apply_block_set(upper, id, false, checked),
                "sugar cane placement failed"
            );
            for (position, kind) in effects {
                self.schedule_sand(position, kind);
            }
        }
        let checked = self
            .check_block_set(relative, reset_id, false, false)
            .expect("preflighted sugar cane age update");
        assert!(self.apply_block_set(relative, reset_id, false, checked));
        for (position, kind) in reset_effects {
            self.schedule_sand(position, kind);
        }
        Ok(recheck_upper_section)
    }
}

// These vanilla states use VegetationBlock's ordinary support check, with no
// additional shape-update effects when the plant survives.
fn sugar_cane_plain_vegetation(name: &str) -> bool {
    matches!(
        name,
        "minecraft:short_grass"
            | "minecraft:fern"
            | "minecraft:bush"
            | "minecraft:dandelion"
            | "minecraft:poppy"
            | "minecraft:blue_orchid"
            | "minecraft:allium"
            | "minecraft:azure_bluet"
            | "minecraft:red_tulip"
            | "minecraft:orange_tulip"
            | "minecraft:white_tulip"
            | "minecraft:pink_tulip"
            | "minecraft:oxeye_daisy"
            | "minecraft:cornflower"
            | "minecraft:lily_of_the_valley"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_resources::packs::ResourceProvider;

    struct SupportData {
        sand: bool,
        water: bool,
        ice: bool,
        vegetation: bool,
    }

    impl ResourceProvider for SupportData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            let values = match path {
                "data/minecraft/tags/block/supports_sugar_cane.json" => {
                    if self.sand {
                        r#"["minecraft:sand"]"#
                    } else {
                        "[]"
                    }
                }
                "data/minecraft/tags/block/supports_sugar_cane_adjacently.json" => {
                    if self.ice {
                        r#"["minecraft:ice"]"#
                    } else {
                        "[]"
                    }
                }
                "data/minecraft/tags/block/supports_vegetation.json" => {
                    if self.vegetation {
                        r#"["minecraft:grass_block"]"#
                    } else {
                        "[]"
                    }
                }
                "data/minecraft/tags/fluid/supports_sugar_cane_adjacently.json" => {
                    if self.water {
                        r#"["minecraft:water","minecraft:flowing_water"]"#
                    } else {
                        "[]"
                    }
                }
                _ => return Ok(None),
            };
            Ok(Some(format!(r#"{{"values":{values}}}"#).into_bytes()))
        }
    }

    fn session(sand: bool, water: bool, ice: bool) -> LoadedSession {
        let mut session = super::super::tests::session();
        let registry = [
            "air",
            "cave_air",
            "void_air",
            "stone",
            "sand",
            "red_sand",
            "gravel",
            "sugar_cane",
            "water",
            "ice",
            "grass_block",
            "short_grass",
            "poppy",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let tags = crate::sugar_cane::SugarCaneSupportTags::load(
            &mut SupportData {
                sand,
                water,
                ice,
                vegetation: true,
            },
            &registry,
        )
        .unwrap();
        session.set_sugar_cane_support_tags(Arc::new(tags));
        session
    }

    fn place(session: &mut LoadedSession, relative: IVec3, state: BlockState) {
        let id = session.intern_block(state);
        let pos = session.origin + relative;
        Arc::make_mut(&mut session.world)
            .set_block_id(pos.x, pos.y, pos.z, id)
            .unwrap();
    }

    fn plain(name: &str) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        }
    }

    fn water() -> BlockState {
        BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        }
    }

    fn plant(session: &mut LoadedSession, relative: IVec3, age: u8, adjacent: BlockState) {
        place(session, relative, crate::sugar_cane::state(age));
        place(session, relative + IVec3::NEG_Y, plain("sand"));
        place(session, relative + IVec3::NEG_Y + IVec3::NEG_Z, adjacent);
    }

    fn at(session: &LoadedSession, relative: IVec3) -> BlockState {
        let pos = session.origin + relative;
        session.world.block(pos.x, pos.y, pos.z).unwrap().clone()
    }

    #[test]
    fn grows_with_support_tags_and_schedules_sand_without_consuming_randomness() -> Result<()> {
        for (water_tag, ice_tag, adjacent) in [(true, false, water()), (false, true, plain("ice"))]
        {
            let mut session = session(true, water_tag, ice_tag);
            let relative = IVec3::new(8, 5, 8);
            plant(&mut session, relative, 15, adjacent);
            let absolute = session.origin + relative;
            let random = session.level_random.state();
            session.random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute)?;
            assert_eq!(at(&session, relative), crate::sugar_cane::state(0));
            assert_eq!(
                at(&session, relative + IVec3::Y),
                crate::sugar_cane::state(0)
            );
            assert_eq!(session.level_random.state(), random);
            assert_eq!(session.sand_ticks.len(), 1);
            let (order, key) = session.sand_ticks.first_key_value().unwrap();
            assert_eq!(order.0, session.scheduled_tick() + 2);
            assert_eq!([key.x, key.y, key.z], (absolute + IVec3::NEG_Y).to_array());
        }
        Ok(())
    }

    #[test]
    fn unsupported_neighbors_or_support_stop_before_writes() {
        let relative = IVec3::new(8, 5, 8);
        for variant in 0..3 {
            let mut session = session(variant != 0, variant != 1, false);
            plant(&mut session, relative, 15, water());
            if variant == 2 {
                place(&mut session, relative + IVec3::X, water());
            }
            let absolute = session.origin + relative;
            let revision = session.revision;
            let random = session.level_random.state();
            assert!(
                session
                    .random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute)
                    .is_err()
            );
            assert_eq!(at(&session, relative), crate::sugar_cane::state(15));
            assert_eq!(at(&session, relative + IVec3::Y), plain("air"));
            assert_eq!(session.revision, revision);
            assert_eq!(session.level_random.state(), random);
            assert!(session.sand_ticks.is_empty());
        }
    }

    #[test]
    fn regular_random_tick_advances_age_without_unresolved_effects() {
        let mut session = session(true, true, false);
        let seed = (0_i32..100_000)
            .map(|value| value.wrapping_mul(1_000_003))
            .find(|&value| {
                let [x, y, z] =
                    native_core::random::BlockRandomPosition::new(value).next_section_offset();
                (4..=11).contains(&x) && (4..=10).contains(&y) && (4..=11).contains(&z)
            })
            .unwrap();
        let relative = IVec3::from_array(
            native_core::random::BlockRandomPosition::new(seed).next_section_offset(),
        );
        plant(&mut session, relative, 14, water());
        session.random_block_position = native_core::random::BlockRandomPosition::new(seed);
        session.set_random_tick_speed(1);
        let random = session.level_random.state();
        session.advance_random_block_ticks();
        assert_eq!(at(&session, relative), crate::sugar_cane::state(15));
        assert!(
            !session.unresolved_other_random_tick,
            "{:?}",
            session.unresolved_other_random_tick_detail
        );
        assert_eq!(session.level_random.state(), random);
        assert_eq!(session.sand_ticks.len(), 1);
        let saved = session
            .draft_block_ticks(session.player_chunk().unwrap())
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].block, "minecraft:sand");
        assert_eq!(
            saved[0].position,
            (session.origin + relative + IVec3::NEG_Y).to_array()
        );
        assert_eq!(saved[0].delay, 2);
    }

    #[test]
    fn max_build_height_resets_age_without_placing_above() -> Result<()> {
        let mut session = session(true, true, false);
        let home = session.player_chunk().unwrap();
        let air = session.states[0];
        let world = Arc::make_mut(&mut session.world);
        Arc::make_mut(world.chunks.get_mut(&home).unwrap())
            .sections
            .insert(
                1,
                Arc::new(Section {
                    blocks: Some(Box::new([air; BLOCK_COUNT])),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                }),
            );
        let relative = IVec3::new(8, 31, 8);
        plant(&mut session, relative, 15, water());
        let absolute = session.origin + relative;
        session.random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute)?;
        assert_eq!(at(&session, relative), crate::sugar_cane::state(0));
        assert_eq!(session.sand_ticks.len(), 1);
        Ok(())
    }

    #[test]
    fn growth_across_section_boundary_ticks_new_section_in_same_pass() {
        for previously_active in [false, true] {
            let mut session = session(true, true, false);
            if previously_active {
                let home = session.player_chunk().unwrap();
                let air = session.states[0];
                let world = Arc::make_mut(&mut session.world);
                Arc::make_mut(world.chunks.get_mut(&home).unwrap())
                    .sections
                    .insert(
                        1,
                        Arc::new(Section {
                            blocks: Some(Box::new([air; BLOCK_COUNT])),
                            biomes: None,
                            block_light: None,
                            sky_light: None,
                        }),
                    );
                place(
                    &mut session,
                    IVec3::new(1, 20, 1),
                    BlockState {
                        name: "minecraft:redstone_ore".into(),
                        properties: BTreeMap::from([("lit".into(), "true".into())]),
                    },
                );
            }
            let relative = IVec3::new(11, 15, 8);
            plant(&mut session, relative, 15, water());
            session.random_block_position = native_core::random::BlockRandomPosition::new(293_381);
            session.set_random_tick_speed(3);
            let mut expected = session.random_block_position;
            expected.skip(6);
            session.advance_random_block_ticks();
            assert_eq!(at(&session, relative), crate::sugar_cane::state(0));
            assert_eq!(
                at(&session, relative + IVec3::Y),
                crate::sugar_cane::state(1)
            );
            assert_eq!(session.random_block_position, expected);
            assert!(
                !session.unresolved_other_random_tick,
                "{:?}",
                session.unresolved_other_random_tick_detail
            );
        }
    }

    #[test]
    fn growth_schedules_upper_and_lower_falling_blocks_in_write_order() -> Result<()> {
        let mut session = session(true, true, false);
        let relative = IVec3::new(8, 5, 8);
        plant(&mut session, relative, 15, water());
        place(&mut session, relative + IVec3::Y * 2, plain("gravel"));
        let absolute = session.origin + relative;
        session.random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute)?;
        let positions: Vec<_> = session
            .sand_ticks
            .values()
            .map(|key| [key.x, key.y, key.z])
            .collect();
        assert_eq!(
            positions,
            [
                (absolute + IVec3::Y * 2).to_array(),
                (absolute + IVec3::NEG_Y).to_array()
            ]
        );
        Ok(())
    }

    #[test]
    fn neighboring_vegetation_survives_only_on_active_tagged_support() -> Result<()> {
        let relative = IVec3::new(8, 5, 8);
        for permitted in [true, false] {
            let mut session = session(true, true, false);
            let registry = [
                "air",
                "cave_air",
                "void_air",
                "stone",
                "sand",
                "red_sand",
                "gravel",
                "sugar_cane",
                "water",
                "ice",
                "grass_block",
                "short_grass",
                "poppy",
            ]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
            let tags = crate::sugar_cane::SugarCaneSupportTags::load(
                &mut SupportData {
                    sand: true,
                    water: true,
                    ice: false,
                    vegetation: permitted,
                },
                &registry,
            )?;
            session.set_sugar_cane_support_tags(Arc::new(tags));
            plant(&mut session, relative, 15, water());
            place(&mut session, relative + IVec3::X, plain("short_grass"));
            place(
                &mut session,
                relative + IVec3::X + IVec3::NEG_Y,
                BlockState {
                    name: "minecraft:grass_block".into(),
                    properties: BTreeMap::from([("snowy".into(), "false".into())]),
                },
            );
            let absolute = session.origin + relative;
            let result = session.random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute);
            assert_eq!(result.is_ok(), permitted);
            assert_eq!(at(&session, relative + IVec3::X), plain("short_grass"));
            assert_eq!(
                at(&session, relative),
                crate::sugar_cane::state(if permitted { 0 } else { 15 })
            );
            assert_eq!(
                at(&session, relative + IVec3::Y),
                if permitted {
                    crate::sugar_cane::state(0)
                } else {
                    plain("air")
                }
            );
        }
        Ok(())
    }
}
