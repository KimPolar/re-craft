//! Apply mushroom random ticks to a loaded world without guessing missing data.

use super::*;
use crate::mushroom_random_tick::MushroomTickWorld;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
    pub fn set_mushroom_support_tags(
        &mut self,
        tags: Arc<crate::mushroom_random_tick::MushroomSupportTags>,
    ) {
        self.mushroom_support = Some(tags);
    }

    pub(super) fn mushroom_survives(
        &self,
        relative: IVec3,
        changes: &[(IVec3, BlockState)],
    ) -> Result<bool> {
        let below = add(relative, IVec3::NEG_Y).context("mushroom support overflow")?;
        let support = self.plant_update_block(below, changes)?;
        let tags = self
            .mushroom_support
            .as_ref()
            .context("mushroom support tag is unavailable")?;
        if tags.overrides_light(&support)? {
            return Ok(true);
        }
        let absolute = add(self.origin, relative).context("mushroom position overflow")?;
        ensure!(
            (-30_000_000..30_000_000).contains(&absolute.x)
                && (-30_000_000..30_000_000).contains(&absolute.z)
                && (self.bounds.min_y..self.bounds.max_y).contains(&absolute.y),
            "mushroom brightness outside the supported world bounds"
        );
        ensure!(
            self.world.dimension != "minecraft:the_end"
                || self.sky_lighting.capability() == Some(false),
            "custom End skylight is not supported for mushroom brightness"
        );
        let brightness = self
            .crop_brightness(relative, 13)
            .context("mushroom brightness is unavailable")?;
        if brightness >= 13 {
            return Ok(false);
        }
        if matches!(
            support.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) {
            ensure!(
                support.properties.is_empty(),
                "invalid mushroom air support"
            );
        }
        crate::worldgen::mushroom_support_solid_render(&support)
    }

    pub(super) fn random_tick_mushroom(
        &mut self,
        state: &BlockState,
        absolute: IVec3,
    ) -> Result<Option<IVec3>> {
        ensure!(
            !self.notifying_blocks && self.block_notifications.is_empty(),
            "pending block notifications"
        );
        let mut random = self.level_random.clone();
        let result = crate::mushroom_random_tick::random_tick(
            &mut SessionMushroom { session: self },
            state,
            absolute,
            &mut random,
        );
        // World lookups and callbacks can fail after Java has consumed RNG.
        self.level_random = random;
        let Some(target) = result? else {
            return Ok(None);
        };
        if !(self.bounds.min_y..self.bounds.max_y).contains(&target.y) {
            // Level.setBlock rejects positions outside the build height.
            return Ok(None);
        }
        ensure!(
            (-30_000_000..30_000_000).contains(&target.x)
                && (-30_000_000..30_000_000).contains(&target.z),
            "mushroom target is outside supported world bounds"
        );
        let relative = subtract(target, self.origin).context("mushroom target overflow")?;
        let changes = [(relative, state.clone())];
        let effects = self.plant_update_shape_effects(relative, &changes)?;
        let id = self.intern_block(state.clone());
        let checked = self
            .check_block_set(relative, id, false, false)
            .context("mushroom target is unavailable")?;
        ensure!(
            self.apply_block_set(relative, id, false, checked),
            "mushroom placement failed"
        );
        self.apply_plant_update_effects(effects);
        Ok(Some(target))
    }

    /// A new mushroom can activate a later section during this same pass.
    pub(super) fn queue_mushroom_tick_section(
        &self,
        sections: &mut Vec<(ChunkPos, i8, RandomTickCounts)>,
        next: usize,
        source: (ChunkPos, i8),
        target: (ChunkPos, i8),
    ) -> Result<()> {
        if source == target {
            return Ok(());
        }
        let Some(chunk) = self.world.chunks.get(&target.0) else {
            return Ok(());
        };
        if chunk.status.as_deref() != Some("minecraft:full")
            || !self.saved_chunk_preparation_verified(target.0)
            || (self.holder_managed_saved_ticks && !self.holder_block_ticking.contains(&target.0))
            || self.transient_generated_tick_pending(target.0)
            || !self.ticking_neighbors_resident(target.0)
        {
            return Ok(());
        }
        let mut order = BTreeMap::new();
        if let Some(chunks) = &self.random_tick_chunk_order {
            for &chunk in chunks.iter() {
                if self
                    .player_simulation
                    .as_ref()
                    .is_none_or(|state| state.player.tracker().in_entity_ticking_range(chunk))
                {
                    let rank = order.len();
                    order.entry(chunk).or_insert(rank);
                }
            }
        } else if let Some(state) = &self.player_simulation {
            for chunk in state.player.tracker().entity_ticking_order() {
                let rank = order.len();
                order.entry(chunk).or_insert(rank);
            }
        } else {
            for &chunk in self.world.chunks.keys() {
                let rank = order.len();
                order.insert(chunk, rank);
            }
        }
        let Some(&target_rank) = order.get(&target.0) else {
            return Ok(());
        };
        let source_rank = *order
            .get(&source.0)
            .context("source tick chunk order is unavailable")?;
        let target_key = (target_rank, target.1);
        if target_key <= (source_rank, source.1) {
            return Ok(());
        }
        let Some(section) = chunk.sections.get(&target.1) else {
            anyhow::bail!("new mushroom section is unavailable");
        };
        let active = count_random_ticks(section, |id| {
            self.world.state(id).map_or(0, random_tick_kind)
        });
        ensure!(
            active.active(),
            "new mushroom section is not randomly ticking"
        );
        let mut index = next;
        while let Some((chunk, section, _)) = sections.get(index) {
            let rank = *order
                .get(chunk)
                .context("queued tick chunk order is unavailable")?;
            if (rank, *section) >= target_key {
                break;
            }
            index += 1;
        }
        let entry = (target.0, target.1, active);
        if sections
            .get(index)
            .is_some_and(|(chunk, section, _)| (*chunk, *section) == target)
        {
            sections[index] = entry;
        } else {
            sections.insert(index, entry);
        }
        Ok(())
    }
}

struct SessionMushroom<'a> {
    session: &'a mut LoadedSession,
}

impl MushroomTickWorld for SessionMushroom<'_> {
    fn can_spread(&mut self, position: IVec3, state: &BlockState) -> Result<bool> {
        let min_x = position
            .x
            .checked_sub(4)
            .context("mushroom scan overflow")?;
        let max_x = position
            .x
            .checked_add(4)
            .context("mushroom scan overflow")?;
        let min_z = position
            .z
            .checked_sub(4)
            .context("mushroom scan overflow")?;
        let max_z = position
            .z
            .checked_add(4)
            .context("mushroom scan overflow")?;
        let min_y = position
            .y
            .checked_sub(1)
            .context("mushroom scan overflow")?
            .max(self.session.bounds.min_y);
        let max_y = position
            .y
            .checked_add(1)
            .context("mushroom scan overflow")?
            .min(self.session.bounds.max_y - 1);
        let mut count = 0;
        for cx in min_x.div_euclid(16)..=max_x.div_euclid(16) {
            for cz in min_z.div_euclid(16)..=max_z.div_euclid(16) {
                let pos = ChunkPos { x: cx, z: cz };
                let chunk = self
                    .session
                    .world
                    .chunks
                    .get(&pos)
                    .with_context(|| format!("mushroom scan chunk {pos:?} is unavailable"))?;
                ensure!(
                    chunk.status.as_deref() == Some("minecraft:full"),
                    "mushroom scan chunk {pos:?} is not full"
                );
                for sy in min_y.div_euclid(16)..=max_y.div_euclid(16) {
                    let sy = i8::try_from(sy).context("mushroom scan section overflow")?;
                    let Some(blocks) = chunk.sections.get(&sy).and_then(|s| s.blocks.as_ref())
                    else {
                        continue;
                    };
                    let y0 = min_y.max(i32::from(sy) * 16);
                    let y1 = max_y.min(i32::from(sy) * 16 + 15);
                    let x0 = min_x.max(cx * 16);
                    let x1 = max_x.min(cx * 16 + 15);
                    let z0 = min_z.max(cz * 16);
                    let z1 = max_z.min(cz * 16 + 15);
                    for y in y0..=y1 {
                        for z in z0..=z1 {
                            for x in x0..=x1 {
                                let index = (y.rem_euclid(16) * 256
                                    + z.rem_euclid(16) * 16
                                    + x.rem_euclid(16))
                                    as usize;
                                let block = self
                                    .session
                                    .world
                                    .state(blocks[index])
                                    .context("invalid mushroom scan block")?;
                                if block.name == state.name {
                                    ensure!(
                                        crate::mushroom_random_tick::is_mushroom(block),
                                        "invalid mushroom scan state"
                                    );
                                    count += 1;
                                    if count >= 5 {
                                        return Ok(false);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    }

    fn is_empty(&mut self, position: IVec3) -> Result<bool> {
        let relative =
            subtract(position, self.session.origin).context("mushroom position overflow")?;
        let block = self.session.plant_update_block(relative, &[])?;
        if matches!(
            block.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) {
            ensure!(block.properties.is_empty(), "invalid mushroom air state");
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn can_survive(&mut self, position: IVec3) -> Result<bool> {
        let relative =
            subtract(position, self.session.origin).context("mushroom position overflow")?;
        self.session.mushroom_survives(relative, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_core::random::{BlockRandomPosition, LegacyRandom};
    use native_resources::packs::ResourceProvider;
    use native_world::loaded::LIGHT_BYTES;

    struct SupportData(bool);

    impl ResourceProvider for SupportData {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path != "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
                return Ok(None);
            }
            let values = if self.0 {
                r#"["minecraft:stone"]"#
            } else {
                "[]"
            };
            Ok(Some(format!(r#"{{"values":{values}}}"#).into_bytes()))
        }
    }

    fn plain(name: &str) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        }
    }

    fn session(override_stone: bool, light: u8) -> LoadedSession {
        let mut session = super::super::tests::session();
        session.set_has_skylight(false).unwrap();
        let registry = [
            "air",
            "cave_air",
            "void_air",
            "stone",
            "brown_mushroom",
            "red_mushroom",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let tags = crate::mushroom_random_tick::MushroomSupportTags::load(
            &mut SupportData(override_stone),
            &registry,
        )
        .unwrap();
        session.set_mushroom_support_tags(Arc::new(tags));
        let home = session.player_chunk().unwrap();
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut session.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        chunk.block_light_correct = true;
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap()).block_light =
            Some(Box::new([light * 17; LIGHT_BYTES]));
        session
    }

    fn place(session: &mut LoadedSession, relative: IVec3, block: BlockState) {
        let id = session.intern_block(block);
        let pos = session.origin + relative;
        Arc::make_mut(&mut session.world)
            .set_block_id(pos.x, pos.y, pos.z, id)
            .unwrap();
    }

    fn sample_seed(offset: [i32; 3]) -> i32 {
        (0..1_000_000)
            .find(|&seed| BlockRandomPosition::new(seed).next_section_offset() == offset)
            .expect("sample seed")
    }

    fn growth_seed(
        session: &mut LoadedSession,
        source: IVec3,
        target: impl Fn(IVec3) -> bool,
    ) -> u64 {
        let state = plain("red_mushroom");
        (0..100_000)
            .find(|&seed| {
                let mut rng = LegacyRandom::new(seed as i64);
                crate::mushroom_random_tick::random_tick(
                    &mut SessionMushroom { session },
                    &state,
                    source,
                    &mut rng,
                )
                .is_ok_and(|result| result.is_some_and(&target))
            })
            .expect("growth seed")
    }

    #[test]
    fn support_tag_bypasses_light_but_untagged_support_obeys_brightness() -> Result<()> {
        let position = IVec3::new(8, 1, 8);
        for (tagged, brightness, expected) in
            [(false, 12, true), (false, 13, false), (true, 15, true)]
        {
            let session = session(tagged, brightness);
            assert_eq!(session.mushroom_survives(position, &[])?, expected);
        }
        let mut session = session(true, 15);
        let home = session.player_chunk().unwrap();
        Arc::make_mut(
            Arc::make_mut(&mut session.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        )
        .block_light_correct = false;
        assert!(session.mushroom_survives(position, &[])?);
        session.mushroom_support = None;
        assert!(session.mushroom_survives(position, &[]).is_err());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn support_tag_and_brightness_match_java() -> Result<()> {
        use std::{path::PathBuf, process::Command};

        struct NamedSupport(Option<String>);
        impl ResourceProvider for NamedSupport {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path != "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
                    return Ok(None);
                }
                Ok(Some(serde_json::to_vec(&serde_json::json!({
                    "values": self.0.iter().collect::<Vec<_>>()
                }))?))
            }
        }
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
        let source = temp.path().join("MushroomSurvivalOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/MushroomSurvivalOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "mushroom survival oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("MushroomSurvivalOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "mushroom survival oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let registry: BTreeSet<String> = [
            "air",
            "cave_air",
            "void_air",
            "stone",
            "glass",
            "mycelium",
            "grass_block",
            "podzol",
            "crimson_nylium",
            "warped_nylium",
            "red_mushroom",
            "brown_mushroom",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let output = String::from_utf8(output.stdout)?;
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        ensure!(
            rows.len() == 128,
            "unexpected mushroom survival oracle row count"
        );
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 7, "invalid oracle row: {row}");
            let name = fields[2];
            let tagged: bool = fields[3].parse()?;
            let brightness: u8 = fields[4].parse()?;
            let expected: bool = fields[5].parse()?;
            let light_reads: usize = fields[6].parse()?;
            ensure!(
                light_reads == usize::from(!tagged),
                "unexpected Java light reads: {row}"
            );
            let mut session = session(false, brightness);
            let tag = tagged.then(|| format!("minecraft:{name}"));
            let tags = crate::mushroom_random_tick::MushroomSupportTags::load(
                &mut NamedSupport(tag),
                &registry,
            )?;
            session.set_mushroom_support_tags(Arc::new(tags));
            let mut support = plain(name);
            if matches!(name, "grass_block" | "mycelium" | "podzol") {
                support.properties.insert("snowy".into(), "false".into());
            }
            place(&mut session, IVec3::new(8, 0, 8), support);
            if tagged {
                let home = session.player_chunk().unwrap();
                Arc::make_mut(
                    Arc::make_mut(&mut session.world)
                        .chunks
                        .get_mut(&home)
                        .unwrap(),
                )
                .block_light_correct = false;
            }
            assert_eq!(
                session.mushroom_survives(IVec3::new(8, 1, 8), &[])?,
                expected,
                "{row}"
            );
        }
        Ok(())
    }

    #[test]
    fn density_limit_counts_only_same_mushroom_and_rejects_missing_chunks() -> Result<()> {
        let mut session = session(true, 0);
        let source = IVec3::new(8, 1, 8);
        let state = plain("red_mushroom");
        for x in 8..=11 {
            place(&mut session, IVec3::new(x, 1, 8), state.clone());
        }
        place(&mut session, IVec3::new(8, 1, 9), plain("brown_mushroom"));
        let absolute = session.origin + source;
        assert!(
            SessionMushroom {
                session: &mut session
            }
            .can_spread(absolute, &state)?
        );
        place(&mut session, IVec3::new(12, 1, 8), state.clone());
        assert!(
            !SessionMushroom {
                session: &mut session
            }
            .can_spread(absolute, &state)?
        );
        let edge = session.origin + IVec3::new(15, 1, 8);
        assert!(
            SessionMushroom {
                session: &mut session
            }
            .can_spread(edge, &state)
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn new_mushroom_in_later_section_ticks_during_same_pass() -> Result<()> {
        let mut session = session(true, 0);
        let home = session.player_chunk().unwrap();
        let air = session.states[0];
        let chunk = Arc::make_mut(
            Arc::make_mut(&mut session.world)
                .chunks
                .get_mut(&home)
                .unwrap(),
        );
        chunk.sections.insert(
            1,
            Arc::new(Section {
                blocks: Some(Box::new([air; BLOCK_COUNT])),
                biomes: None,
                block_light: Some(Box::new([0; LIGHT_BYTES])),
                sky_light: None,
            }),
        );
        for x in 3..=13 {
            for z in 3..=13 {
                place(&mut session, IVec3::new(x, 15, z), plain("stone"));
            }
        }
        let source = IVec3::new(8, 15, 8);
        place(&mut session, source + IVec3::NEG_Y, plain("stone"));
        place(&mut session, source, plain("red_mushroom"));
        let absolute = session.origin + source;
        let seed = growth_seed(&mut session, absolute, |target| target.y == 16);
        session.level_random = LegacyRandom::new(seed as i64);
        session.random_block_position = BlockRandomPosition::new(sample_seed([8, 15, 8]));
        session.set_random_tick_speed(1);
        let mut expected = session.random_block_position;
        expected.skip(2);
        session.advance_random_block_ticks();
        assert_eq!(session.random_block_position, expected);
        assert!(
            !session.unresolved_other_random_tick,
            "{:?}",
            session.unresolved_other_random_tick_detail
        );
        assert!(
            session
                .block_edits
                .values()
                .any(|edits| edits.values().any(|edit| {
                    session
                        .world
                        .state(edit.current)
                        .is_some_and(|state| state.name == "minecraft:red_mushroom")
                }))
        );
        Ok(())
    }

    #[test]
    fn new_mushroom_obeys_chunk_tick_order_in_the_same_pass() -> Result<()> {
        for source_first in [true, false] {
            let mut session = session(true, 0);
            let home = session.player_chunk().unwrap();
            let east = ChunkPos {
                x: home.x + 1,
                z: home.z,
            };
            let world = Arc::make_mut(&mut session.world);
            let mut neighbor = world.chunks[&home].as_ref().clone();
            neighbor.position = east;
            world.chunks.insert(east, Arc::new(neighbor));
            let source = IVec3::new(15, 1, 8);
            place(&mut session, source, plain("red_mushroom"));
            let absolute = session.origin + source;
            let seed = growth_seed(&mut session, absolute, |target| target.x >= absolute.x + 1);
            session.level_random = LegacyRandom::new(seed as i64);
            session.random_block_position = BlockRandomPosition::new(sample_seed([15, 1, 8]));
            session.random_tick_chunk_order = Some(if source_first {
                Arc::from([home, east])
            } else {
                Arc::from([east, home])
            });
            session.set_random_tick_speed(1);
            let mut expected = session.random_block_position;
            expected.skip(if source_first { 2 } else { 1 });
            session.advance_random_block_ticks();
            assert_eq!(
                session.random_block_position, expected,
                "source_first={source_first}"
            );
            assert!(
                !session.unresolved_other_random_tick,
                "{:?}",
                session.unresolved_other_random_tick_detail
            );
            assert!(!session.block_edits.is_empty());
        }
        Ok(())
    }
}
