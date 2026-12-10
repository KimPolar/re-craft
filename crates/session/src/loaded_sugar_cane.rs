//! Apply sugar cane random ticks with the supported live neighbor callbacks.

use super::*;
use anyhow::{Context, Result, ensure};

pub(super) enum PlantUpdateEffect {
    Falling(IVec3, FallingKind),
    Water(IVec3, FluidState),
    Bubble(IVec3),
}

impl LoadedSession {
    pub fn set_sugar_cane_support_tags(
        &mut self,
        tags: Arc<crate::sugar_cane::SugarCaneSupportTags>,
    ) {
        self.sugar_cane_support = Some(tags);
    }

    pub(super) fn plant_update_block(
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
            anyhow::bail!("plant neighbor is unavailable")
        };
        self.world
            .state(id)
            .cloned()
            .context("invalid plant neighbor")
    }

    fn sugar_cane_survives(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        let below = add(relative, IVec3::NEG_Y).context("sugar cane support overflow")?;
        let base = self.plant_update_block(below, changes)?;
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
            if tags.adjacent(&self.plant_update_block(neighbor, changes)?)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn plant_update_water_bubble_effect(
        &self,
        position: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        let tags = self
            .bubble_column_tags
            .as_ref()
            .context("bubble column tags are unavailable")?;
        if !tags.water_can_occupy() {
            return Ok(false);
        }
        let below = add(position, IVec3::NEG_Y).context("water support overflow")?;
        Ok(tags.enables(&self.plant_update_block(below, changes)?.name))
    }

    /// The upper placement first sends neighborChanged in this order.
    pub(super) fn plant_update_neighbor_effects(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<Vec<PlantUpdateEffect>> {
        let mut effects = Vec::new();
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Y,
            IVec3::Y,
            IVec3::NEG_Z,
            IVec3::Z,
        ] {
            let neighbor = add(relative, direction).context("plant neighbor overflow")?;
            let block = self.plant_update_block(neighbor, changes)?;
            if block.name != "minecraft:water" {
                continue;
            }
            let fluid = bubble_proof_water(&block).context("invalid neighboring water")?;
            let lava_tag = self
                .lava_fluid_tag
                .context("lava fluid tag is unavailable")?;
            ensure!(
                lava_tag & (1 << 1) == 0,
                "water tagged as lava requires an unsupported reaction"
            );
            effects.push(PlantUpdateEffect::Water(neighbor, fluid));
            if fluid.source && self.plant_update_water_bubble_effect(neighbor, changes)? {
                effects.push(PlantUpdateEffect::Bubble(neighbor));
            }
        }
        Ok(effects)
    }

    /// Preflight shape updates before either block is written.
    pub(super) fn plant_update_shape_effects(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<Vec<PlantUpdateEffect>> {
        let mut effects = Vec::new();
        for direction in [
            IVec3::NEG_X,
            IVec3::X,
            IVec3::NEG_Z,
            IVec3::Z,
            IVec3::NEG_Y,
            IVec3::Y,
        ] {
            let neighbor = add(relative, direction).context("plant neighbor overflow")?;
            let block = self.plant_update_block(neighbor, changes)?;
            if block.name == "minecraft:water" {
                let fluid = bubble_proof_water(&block).context("invalid neighboring water")?;
                // The changed plant has no fluid, so only a source water
                // neighbor schedules a fluid tick from updateShape.
                if fluid.source {
                    effects.push(PlantUpdateEffect::Water(neighbor, fluid));
                    if direction == IVec3::Y
                        && self.plant_update_water_bubble_effect(neighbor, changes)?
                    {
                        effects.push(PlantUpdateEffect::Bubble(neighbor));
                    }
                }
            } else if block.name == "minecraft:sugar_cane" {
                ensure!(
                    crate::sugar_cane::age(&block).is_some(),
                    "invalid neighboring sugar cane"
                );
                ensure!(
                    self.sugar_cane_survives(neighbor, changes)?,
                    "neighboring sugar cane requires a survival tick"
                );
            } else if block.name == "minecraft:cactus" {
                ensure!(
                    crate::cactus::age(&block).is_some(),
                    "invalid neighboring cactus"
                );
                ensure!(
                    self.cactus_survives(neighbor, changes)?,
                    "neighboring cactus requires a survival tick"
                );
            } else if block.name == "minecraft:cactus_flower" && block.properties.is_empty() {
                ensure!(
                    self.cactus_flower_survives(neighbor, changes)?,
                    "neighboring cactus flower would break"
                );
            } else if matches!(
                block.name.as_str(),
                "minecraft:brown_mushroom" | "minecraft:red_mushroom"
            ) {
                ensure!(
                    crate::mushroom_random_tick::is_mushroom(&block),
                    "invalid neighboring mushroom"
                );
                ensure!(
                    self.mushroom_survives(neighbor, changes)?,
                    "neighboring mushroom would break"
                );
            } else if block.properties.is_empty() && sugar_cane_plain_vegetation(&block.name) {
                let below = add(neighbor, IVec3::NEG_Y).context("vegetation support overflow")?;
                let support = self.plant_update_block(below, changes)?;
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
                effects.push(PlantUpdateEffect::Falling(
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
                anyhow::bail!("unsupported plant neighbor {}", block.name);
            }
        }
        Ok(effects)
    }

    pub(super) fn apply_plant_update_effects(&mut self, effects: Vec<PlantUpdateEffect>) {
        for effect in effects {
            match effect {
                PlantUpdateEffect::Falling(position, kind) => self.schedule_sand(position, kind),
                PlantUpdateEffect::Water(position, fluid) => {
                    self.schedule_fluid(position, fluid, self.fluid_settings().delay(fluid.kind));
                }
                PlantUpdateEffect::Bubble(position) => {
                    self.schedule_bubble(position, BubbleTickKind::Water, 20);
                }
            }
        }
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
            self.plant_update_block(relative, &[])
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
            let mut effects = self.plant_update_neighbor_effects(upper, &changes)?;
            effects.extend(self.plant_update_shape_effects(upper, &changes)?);
            placement = Some((upper, effects));
        }
        changes.push((relative, reset.clone()));
        let reset_effects = self.plant_update_shape_effects(relative, &changes)?;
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
            self.apply_plant_update_effects(effects);
        }
        let checked = self
            .check_block_set(relative, reset_id, false, false)
            .expect("preflighted sugar cane age update");
        assert!(self.apply_block_set(relative, reset_id, false, checked));
        self.apply_plant_update_effects(reset_effects);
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
                place(&mut session, relative + IVec3::X, plain("cactus"));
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
    fn unknown_water_callbacks_are_rejected_before_growth() {
        let relative = IVec3::new(8, 5, 8);
        for variant in 0..4 {
            let mut session = session(true, true, false);
            plant(&mut session, relative, 15, water());
            place(&mut session, relative + IVec3::Y + IVec3::X, water());
            match variant {
                0 => session.bubble_column_tags = None,
                1 => session.lava_fluid_tag = None,
                2 => {
                    session.set_lava_fluid_tag(Arc::new(BTreeSet::from(["minecraft:water".into()])))
                }
                _ => place(
                    &mut session,
                    relative + IVec3::Y + IVec3::X,
                    BlockState {
                        name: "minecraft:water".into(),
                        properties: BTreeMap::from([("level".into(), "16".into())]),
                    },
                ),
            }
            let absolute = session.origin + relative;
            let revision = session.revision;
            let subtick = session.next_sub_tick;
            let random = session.level_random.state();
            assert!(
                session
                    .random_tick_sugar_cane(&crate::sugar_cane::state(15), absolute)
                    .is_err(),
                "variant {variant}"
            );
            assert_eq!(at(&session, relative), crate::sugar_cane::state(15));
            assert_eq!(at(&session, relative + IVec3::Y), plain("air"));
            assert_eq!(session.revision, revision);
            assert_eq!(session.next_sub_tick, subtick);
            assert_eq!(session.level_random.state(), random);
            assert!(session.sand_ticks.is_empty());
            assert!(session.fluid_ticks.is_empty());
            assert!(session.bubble_ticks.is_empty());
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn growth_water_neighbor_callbacks_match_java() {
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")
            })
            .join("bin");
        let source = temp.path().join("SugarCaneWaterNeighborOracle.java");
        let output = temp.path().join("output.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/SugarCaneWaterNeighborOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("SugarCaneWaterNeighborOracle")
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 800);
        let center = IVec3::new(8, 5, 8);
        for row in rows {
            let age = row["age"].as_u64().unwrap() as u8;
            let level = row["level"].as_u64().unwrap();
            let pattern = row["pattern"].as_u64().unwrap();
            let tag_case = row["tags"].as_u64().unwrap();
            let mut session = session(true, true, false);
            if tag_case == 4 {
                session.set_lava_fluid_tag(Arc::new(BTreeSet::from([
                    "minecraft:lava".into(),
                    "minecraft:flowing_lava".into(),
                    "minecraft:flowing_water".into(),
                ])));
            }
            let drag = match tag_case {
                1 | 3 => [
                    "minecraft:sand",
                    "minecraft:stone",
                    "minecraft:sugar_cane",
                    "minecraft:water",
                ]
                .as_slice(),
                2 => ["minecraft:air"].as_slice(),
                _ => [].as_slice(),
            }
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
            let fluids = if tag_case == 3 {
                BTreeSet::new()
            } else {
                BTreeSet::from(["minecraft:water".into()])
            };
            session.set_bubble_column_tags(Arc::new(
                native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                    drag,
                    BTreeSet::new(),
                    fluids,
                ),
            ));
            plant(&mut session, center, age, water());
            let level_water = || BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), level.to_string())]),
            };
            for (index, direction) in [IVec3::NEG_X, IVec3::X, IVec3::NEG_Z, IVec3::Z]
                .into_iter()
                .enumerate()
            {
                let lower = match pattern {
                    0 => level_water(),
                    1 => plain("stone"),
                    2 if index % 2 == 0 => water(),
                    2 => level_water(),
                    3 if index % 2 == 0 => plain("sand"),
                    3 => level_water(),
                    _ if index == 1 => level_water(),
                    _ => plain("air"),
                };
                let upper = match pattern {
                    0 => plain("air"),
                    1 => level_water(),
                    2 if index % 2 == 0 => level_water(),
                    2 => water(),
                    3 if index % 2 == 0 => level_water(),
                    3 => plain("gravel"),
                    _ if index == 0 => level_water(),
                    _ => plain("air"),
                };
                place(&mut session, center + direction, lower);
                place(&mut session, center + IVec3::Y + direction, upper);
            }
            if pattern == 4 {
                place(&mut session, center + IVec3::Y * 2, level_water());
            }
            session.level_random = native_core::random::LegacyRandom::new(-17);
            let absolute = session.origin + center;
            let subtick = session.next_sub_tick;
            let now = session.scheduled_tick();
            session
                .random_tick_sugar_cane(&crate::sugar_cane::state(age), absolute)
                .unwrap_or_else(|error| panic!("{error:#}: {row}"));
            let changes = if age == 15 {
                serde_json::json!([
                    [8, 6, 8, "minecraft:sugar_cane", 0, 3],
                    [8, 5, 8, "minecraft:sugar_cane", 0, 260]
                ])
            } else {
                serde_json::json!([[8, 5, 8, "minecraft:sugar_cane", 1, 260]])
            };
            assert_eq!(row["changes"], changes, "{row}");
            assert_eq!(
                at(&session, center),
                crate::sugar_cane::state(if age == 15 { 0 } else { 1 }),
                "{row}"
            );
            assert_eq!(
                at(&session, center + IVec3::Y),
                if age == 15 {
                    crate::sugar_cane::state(0)
                } else {
                    plain("air")
                },
                "{row}"
            );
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
                        i64::try_from(order.0 - now).unwrap(),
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
                        i64::try_from(order.0 - now).unwrap(),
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
                        i64::try_from(order.0 - now).unwrap(),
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
        place(&mut session, relative + IVec3::X, water());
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
        let saved_fluids = session
            .draft_fluid_ticks(session.player_chunk().unwrap())
            .unwrap();
        assert_eq!(saved_fluids.len(), 1);
        assert_eq!(saved_fluids[0].fluid, "minecraft:water");
        assert_eq!(
            saved_fluids[0].position,
            (session.origin + relative + IVec3::X).to_array()
        );
        assert_eq!(saved_fluids[0].delay, 5);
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
