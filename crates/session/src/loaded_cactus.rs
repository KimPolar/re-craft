//! Apply cactus growth and the verified live neighbor callbacks.

use super::*;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
    pub fn set_cactus_support_tags(&mut self, tags: Arc<crate::cactus::CactusSupportTags>) {
        self.cactus_support = Some(tags);
    }

    /// Java checks horizontal solidity and lava before the supporting block.
    pub(super) fn cactus_survives(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        for direction in [IVec3::NEG_Z, IVec3::X, IVec3::Z, IVec3::NEG_X] {
            let position = add(relative, direction).context("cactus neighbor overflow")?;
            let block = self.plant_update_block(position, changes)?;
            if cactus_solid(&block)? {
                return Ok(false);
            }
            let fluid = cactus_fluid(&block)?;
            let tag = self
                .lava_fluid_tag
                .context("lava fluid tag is unavailable")?;
            if tag & fluid_state_tag_bit(fluid) != 0 {
                return Ok(false);
            }
        }
        let below = add(relative, IVec3::NEG_Y).context("cactus support overflow")?;
        let support = self.plant_update_block(below, changes)?;
        let supported = if support.name == "minecraft:cactus" {
            ensure!(
                crate::cactus::age(&support).is_some(),
                "invalid cactus support"
            );
            true
        } else {
            self.cactus_support
                .as_ref()
                .context("cactus support tag is unavailable")?
                .supports(&support)?
        };
        if !supported {
            return Ok(false);
        }
        let above = add(relative, IVec3::Y).context("cactus ceiling overflow")?;
        let ceiling = self.plant_update_block(above, changes)?;
        cactus_liquid_block(&ceiling).map(|liquid| !liquid)
    }

    pub(super) fn cactus_flower_survives(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        let below = add(relative, IVec3::NEG_Y).context("cactus flower support overflow")?;
        let support = self.plant_update_block(below, changes)?;
        let tags = self
            .cactus_support
            .as_ref()
            .context("cactus flower support tag is unavailable")?;
        if tags.supports_flower(&support)? {
            return Ok(true);
        }
        if support.name == "minecraft:cactus" {
            ensure!(
                crate::cactus::age(&support).is_some(),
                "invalid cactus support"
            );
            return Ok(false);
        }
        if support.properties.is_empty()
            && (matches!(
                support.name.as_str(),
                "minecraft:stone"
                    | "minecraft:sand"
                    | "minecraft:red_sand"
                    | "minecraft:gravel"
                    | "minecraft:glass"
                    | "minecraft:dirt"
            ) || crate::worldgen::inert_generated_full_cube(&support.name))
        {
            return Ok(true);
        }
        if cactus_solid(&support)? {
            anyhow::bail!("cactus flower support face is not verified")
        }
        Ok(false)
    }

    pub(super) fn random_tick_cactus(
        &mut self,
        current: &BlockState,
        absolute: IVec3,
    ) -> Result<bool> {
        ensure!(
            !self.notifying_blocks && self.block_notifications.is_empty(),
            "pending block notifications"
        );
        let mut random = self.level_random.clone();
        let result = crate::cactus::random_tick(
            current,
            absolute,
            &mut random,
            |position| {
                let relative =
                    subtract(position, self.origin).context("cactus position is unavailable")?;
                self.plant_update_block(relative, &[])
            },
            |position| {
                let relative =
                    subtract(position, self.origin).context("cactus position is unavailable")?;
                self.cactus_survives(relative, &[])
            },
        );
        // Even if a later neighbor callback cannot be represented, Java has
        // already consumed its flower roll at this point in the tick.
        self.level_random = random;
        let tick = result?;
        let Some(age) = tick.age else {
            return Ok(false);
        };
        let relative = subtract(absolute, self.origin).context("cactus position is unavailable")?;
        let reset = crate::cactus::state(age);
        let upper = match tick.upper {
            Some(crate::cactus::UpperGrowth::Cactus(position)) => {
                Some((position, crate::cactus::state(0)))
            }
            Some(crate::cactus::UpperGrowth::Flower(position)) => {
                Some((position, state("minecraft:cactus_flower", &[])))
            }
            None => None,
        };
        let mut changes = Vec::new();
        let mut placement = None;
        if let Some((position, block)) = &upper
            && position.y >= self.bounds.min_y
            && position.y < self.bounds.max_y
        {
            let upper = subtract(*position, self.origin).context("cactus target is unavailable")?;
            changes.push((upper, block.clone()));
            let mut effects = self.plant_update_neighbor_effects(upper, &changes)?;
            effects.extend(self.plant_update_shape_effects(upper, &changes)?);
            placement = Some((upper, block.clone(), effects));
        }
        changes.push((relative, reset.clone()));
        let reset_effects = self.plant_update_shape_effects(relative, &changes)?;
        let reset_id = self.intern_block(reset);
        self.check_block_set(relative, reset_id, false, false)
            .context("cactus age update is unavailable")?;
        let placement = placement
            .map(|(upper, block, effects)| -> Result<_> {
                let id = self.intern_block(block);
                let checked = self
                    .check_block_set(upper, id, false, false)
                    .context("cactus growth target is unavailable")?;
                Ok((upper, id, checked, effects))
            })
            .transpose()?;
        let recheck_upper_section = placement.is_some()
            && upper.as_ref().is_some_and(|(position, _)| {
                position.y.div_euclid(16) != absolute.y.div_euclid(16)
            });
        if let Some((upper, id, checked, effects)) = placement {
            ensure!(
                self.apply_block_set(upper, id, false, checked),
                "cactus placement failed"
            );
            self.apply_plant_update_effects(effects);
        }
        let checked = self
            .check_block_set(relative, reset_id, false, false)
            .expect("preflighted cactus age update");
        assert!(self.apply_block_set(relative, reset_id, false, checked));
        self.apply_plant_update_effects(reset_effects);
        Ok(recheck_upper_section)
    }
}

/// Only states whose Java solidity is known are accepted; a missing or
/// unrecognized neighbor must not be assumed to permit cactus growth.
fn cactus_solid(block: &BlockState) -> Result<bool> {
    if block.name == "minecraft:cactus" {
        ensure!(crate::cactus::age(block).is_some(), "invalid cactus state");
        return Ok(true);
    }
    if block.name == "minecraft:sugar_cane" {
        ensure!(
            crate::sugar_cane::age(block).is_some(),
            "invalid sugar cane state"
        );
        return Ok(false);
    }
    if matches!(
        block.name.as_str(),
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:cactus_flower"
            | "minecraft:short_grass"
            | "minecraft:fern"
            | "minecraft:dead_bush"
    ) {
        ensure!(block.properties.is_empty(), "invalid cactus neighbor state");
        return Ok(false);
    }
    if matches!(block.name.as_str(), "minecraft:water" | "minecraft:lava") {
        cactus_fluid(block)?;
        return Ok(false);
    }
    if block.properties.is_empty()
        && (block.name == "minecraft:glass"
            || crate::worldgen::inert_generated_full_cube(&block.name))
    {
        return Ok(true);
    }
    if let Some(solid) = known_soil_cover(&block.name)
        && native_world::collision::block_shape(block).is_some()
    {
        return Ok(solid);
    }
    anyhow::bail!("unsupported cactus neighbor {}", block.name)
}

fn cactus_fluid(block: &BlockState) -> Result<Option<FluidState>> {
    if matches!(block.name.as_str(), "minecraft:water" | "minecraft:lava") {
        let value = block
            .properties
            .get("level")
            .context("fluid level is missing")?;
        let level = value.parse::<u8>().context("invalid fluid level")?;
        ensure!(
            block.properties.len() == 1 && level <= 15 && *value == level.to_string(),
            "invalid fluid state"
        );
    }
    if let Some(value) = block.properties.get("waterlogged") {
        ensure!(
            matches!(value.as_str(), "true" | "false"),
            "invalid waterlogged state"
        );
    }
    FluidState::from_block(block).map_err(anyhow::Error::msg)
}

fn cactus_liquid_block(block: &BlockState) -> Result<bool> {
    if matches!(block.name.as_str(), "minecraft:water" | "minecraft:lava") {
        cactus_fluid(block)?;
        return Ok(true);
    }
    cactus_solid(block)?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_core::random::LegacyRandom;
    use native_resources::packs::ResourceProvider;

    struct SupportData {
        sand: bool,
        flower: bool,
    }

    impl ResourceProvider for SupportData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            let values = match path {
                "data/minecraft/tags/block/supports_cactus.json" if self.sand => {
                    r#"["minecraft:sand"]"#
                }
                "data/minecraft/tags/block/supports_cactus.json" => "[]",
                "data/minecraft/tags/block/support_override_cactus_flower.json" if self.flower => {
                    r#"["minecraft:cactus"]"#
                }
                "data/minecraft/tags/block/support_override_cactus_flower.json" => "[]",
                _ => return Ok(None),
            };
            Ok(Some(format!(r#"{{"values":{values}}}"#).into_bytes()))
        }
    }

    fn session(sand: bool, flower: bool) -> LoadedSession {
        let mut session = super::super::tests::session();
        let registry = ["air", "sand", "stone", "cactus", "cactus_flower"]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let tags =
            crate::cactus::CactusSupportTags::load(&mut SupportData { sand, flower }, &registry)
                .unwrap();
        session.set_cactus_support_tags(Arc::new(tags));
        session
    }

    fn place(session: &mut LoadedSession, relative: IVec3, state: BlockState) {
        let id = session.intern_block(state);
        let absolute = session.origin + relative;
        Arc::make_mut(&mut session.world)
            .set_block_id(absolute.x, absolute.y, absolute.z, id)
            .unwrap();
    }

    fn plain(name: &str) -> BlockState {
        state(&format!("minecraft:{name}"), &[])
    }

    fn at(session: &LoadedSession, relative: IVec3) -> BlockState {
        let absolute = session.origin + relative;
        session
            .world
            .block(absolute.x, absolute.y, absolute.z)
            .unwrap()
            .clone()
    }

    fn plant(session: &mut LoadedSession, relative: IVec3, age: u8, height: i32) {
        for offset in 0..height {
            place(
                session,
                relative - IVec3::Y * offset,
                crate::cactus::state(age),
            );
        }
        place(session, relative - IVec3::Y * height, plain("sand"));
    }

    #[test]
    fn growth_resets_age_and_schedules_sand_without_randomness() -> Result<()> {
        for y in [5, 15] {
            let mut session = session(true, true);
            let relative = IVec3::new(8, y, 8);
            plant(&mut session, relative, 15, 1);
            let absolute = session.origin + relative;
            let before = session.level_random.state();
            let recheck = session.random_tick_cactus(&crate::cactus::state(15), absolute)?;
            assert_eq!(recheck, y == 15);
            assert_eq!(at(&session, relative), crate::cactus::state(0));
            assert_eq!(at(&session, relative + IVec3::Y), crate::cactus::state(0));
            assert_eq!(session.level_random.state(), before);
            assert_eq!(session.sand_ticks.len(), 1);
            let (order, key) = session.sand_ticks.first_key_value().unwrap();
            assert_eq!(order.0, session.scheduled_tick() + 2);
            assert_eq!([key.x, key.y, key.z], (absolute + IVec3::NEG_Y).to_array());
        }
        Ok(())
    }

    #[test]
    fn flower_growth_consumes_one_java_double() -> Result<()> {
        let mut session = session(true, true);
        let relative = IVec3::new(8, 5, 8);
        plant(&mut session, relative, 8, 1);
        session.level_random = LegacyRandom::new(4096);
        let mut expected_random = session.level_random.clone();
        assert!(expected_random.next_double() <= 0.1);
        let absolute = session.origin + relative;
        assert!(!session.random_tick_cactus(&crate::cactus::state(8), absolute)?);
        assert_eq!(at(&session, relative), crate::cactus::state(9));
        assert_eq!(at(&session, relative + IVec3::Y), plain("cactus_flower"));
        assert_eq!(session.level_random.state(), expected_random.state());
        Ok(())
    }

    #[test]
    fn blocked_and_tall_cacti_remain_unchanged() -> Result<()> {
        let relative = IVec3::new(8, 5, 8);
        for blocked in [false, true] {
            let mut session = session(true, true);
            plant(&mut session, relative, 15, 3);
            if blocked {
                place(&mut session, relative + IVec3::Y, plain("stone"));
            }
            let absolute = session.origin + relative;
            let revision = session.revision;
            let before = session.level_random.state();
            assert!(!session.random_tick_cactus(&crate::cactus::state(15), absolute)?);
            assert_eq!(at(&session, relative), crate::cactus::state(15));
            assert_eq!(session.revision, revision);
            assert_eq!(session.level_random.state(), before);
            assert!(session.sand_ticks.is_empty());
        }
        Ok(())
    }

    #[test]
    fn unverified_flower_survival_stops_before_writes_after_the_roll() {
        let mut session = session(true, false);
        let relative = IVec3::new(8, 5, 8);
        plant(&mut session, relative, 8, 1);
        session.level_random = LegacyRandom::new(4096);
        let mut expected_random = session.level_random.clone();
        expected_random.next_double();
        let absolute = session.origin + relative;
        let revision = session.revision;
        let subtick = session.next_sub_tick;
        assert!(
            session
                .random_tick_cactus(&crate::cactus::state(8), absolute)
                .is_err()
        );
        assert_eq!(at(&session, relative), crate::cactus::state(8));
        assert_eq!(at(&session, relative + IVec3::Y), plain("air"));
        assert_eq!(session.revision, revision);
        assert_eq!(session.next_sub_tick, subtick);
        assert_eq!(session.level_random.state(), expected_random.state());
        assert!(session.sand_ticks.is_empty());
    }

    #[test]
    fn support_and_lava_tags_control_cactus_survival() -> Result<()> {
        let relative = IVec3::new(8, 5, 8);
        for supported in [false, true] {
            let mut session = session(supported, true);
            plant(&mut session, relative, 8, 1);
            assert_eq!(session.cactus_survives(relative, &[])?, supported);
            if supported {
                session.set_lava_fluid_tag(Arc::new(BTreeSet::from(["minecraft:empty".into()])));
                assert!(!session.cactus_survives(relative, &[])?);
            }
        }
        Ok(())
    }

    #[test]
    fn regular_random_tick_updates_the_world_and_saves_the_sand_tick() -> Result<()> {
        let mut session = session(true, true);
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
        plant(&mut session, relative, 14, 1);
        session.random_block_position = native_core::random::BlockRandomPosition::new(seed);
        session.set_random_tick_speed(1);
        let random = session.level_random.state();
        session.advance_random_block_ticks();
        assert_eq!(at(&session, relative), crate::cactus::state(15));
        assert!(
            !session.unresolved_other_random_tick,
            "{:?}",
            session.unresolved_other_random_tick_detail
        );
        assert_eq!(session.level_random.state(), random);
        let ticks = session.draft_block_ticks(session.player_chunk().unwrap())?;
        assert_eq!(ticks.len(), 1);
        assert_eq!(ticks[0].block, "minecraft:sand");
        assert_eq!(
            ticks[0].position,
            (session.origin + relative + IVec3::NEG_Y).to_array()
        );
        assert_eq!(ticks[0].delay, 2);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn neighbor_updates_and_scheduled_ticks_match_java_26_3() -> Result<()> {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        let temp = tempfile::tempdir()?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"]
            .as_array()
            .context("missing libraries")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let source = temp.path().join("CactusNeighborOracle.java");
        let output = temp.path().join("output.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/CactusNeighborOracle.java"),
        )?;
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("CactusNeighborOracle")
                .arg(&output),
        ] {
            let result = command.output()?;
            ensure!(
                result.status.success(),
                "Java cactus oracle failed: {}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(output)?)?;
        assert_eq!(rows.len(), 768);
        let center = IVec3::new(8, 5, 8);
        for row in rows {
            let age = row["age"].as_u64().unwrap() as u8;
            let level = row["level"].as_u64().unwrap();
            let pattern = row["pattern"].as_u64().unwrap();
            let seed = row["seed"].as_i64().unwrap();
            let drag = if row["tags"].as_u64() == Some(1) {
                BTreeSet::from([
                    "minecraft:sand".into(),
                    "minecraft:cactus".into(),
                    "minecraft:water".into(),
                ])
            } else {
                BTreeSet::new()
            };
            let mut session = session(true, true);
            session.set_bubble_column_tags(Arc::new(
                native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                    drag,
                    BTreeSet::new(),
                    BTreeSet::from(["minecraft:water".into()]),
                ),
            ));
            plant(&mut session, center, age, 1);
            let water = || BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), level.to_string())]),
            };
            for (index, direction) in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z]
                .into_iter()
                .enumerate()
            {
                if pattern == 1 || (pattern == 3 && index % 2 == 0) {
                    place(&mut session, center + direction, water());
                }
                if pattern == 2 || (pattern == 3 && index % 2 != 0) {
                    place(&mut session, center + IVec3::Y + direction, water());
                }
            }
            session.level_random = LegacyRandom::new(seed);
            let absolute = session.origin + center;
            let subtick = session.next_sub_tick;
            let now = session.scheduled_tick();
            let (mut observation, _initial) = session.begin_terrain_observation()?;
            session
                .random_tick_cactus(&crate::cactus::state(age), absolute)
                .unwrap_or_else(|error| panic!("{error:#}: {row}"));
            let batch = session.take_terrain_events(&mut observation)?;
            let edits = batch.light_edits(0..batch.events().len())?;
            let changes: Vec<_> = edits
                .iter()
                .map(|edit| {
                    let relative = IVec3::from_array(edit.position) - session.origin;
                    serde_json::json!([
                        relative.x,
                        relative.y,
                        relative.z,
                        edit.after.name,
                        crate::cactus::age(&edit.after).map_or(-1, i32::from)
                    ])
                })
                .collect();
            let java_changes: Vec<_> = row["changes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| serde_json::Value::Array(entry.as_array().unwrap()[..5].to_vec()))
                .collect();
            assert_eq!(changes, java_changes, "{row}");
            assert_eq!(
                session.next_sub_tick - subtick,
                row["calls"].as_i64().unwrap(),
                "{row}"
            );
            let mut ticks = Vec::new();
            for (order, scheduled) in &session.fluid_ticks {
                let key = scheduled.key;
                ticks.push((
                    order.2,
                    serde_json::json!([
                        "fluid",
                        if key.source {
                            "minecraft:water"
                        } else {
                            "minecraft:flowing_water"
                        },
                        key.x - session.origin.x,
                        key.y - session.origin.y,
                        key.z - session.origin.z,
                        i64::try_from(order.0 - now)?,
                        order.2 - subtick
                    ]),
                ));
            }
            for (order, key) in &session.sand_ticks {
                ticks.push((
                    order.2,
                    serde_json::json!([
                        "block",
                        key.kind.id(),
                        key.x - session.origin.x,
                        key.y - session.origin.y,
                        key.z - session.origin.z,
                        i64::try_from(order.0 - now)?,
                        order.2 - subtick
                    ]),
                ));
            }
            for (order, key) in &session.bubble_ticks {
                ticks.push((
                    order.2,
                    serde_json::json!([
                        "block",
                        key.kind.id(),
                        key.x - session.origin.x,
                        key.y - session.origin.y,
                        key.z - session.origin.z,
                        i64::try_from(order.0 - now)?,
                        order.2 - subtick
                    ]),
                ));
            }
            ticks.sort_by_key(|entry| entry.0);
            assert_eq!(
                serde_json::json!(ticks.into_iter().map(|entry| entry.1).collect::<Vec<_>>()),
                row["ticks"],
                "{row}"
            );
            assert_eq!(
                session.level_random.next_int(),
                row["next"].as_i64().unwrap() as i32,
                "{row}"
            );
        }
        Ok(())
    }
}
