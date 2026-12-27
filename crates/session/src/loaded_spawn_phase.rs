//! Spawning-chunk ordering for worlds with natural mob spawning disabled.

use super::*;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
    /// Isolate other unit-tested subsystems from this synthetic spawn phase.
    /// Integration tests exercise the actual guard without this test-only hook.
    #[cfg(test)]
    pub(crate) fn isolate_spawning_for_test(&mut self) {
        assert_eq!(self.tick, 0);
        self.isolate_spawning_for_test = true;
    }

    /// Once a saved session has skipped an unmodeled spawning phase, changing
    /// the rule later cannot recover its random draws or missing entities.
    pub(super) fn advance_saved_spawning_phase(&mut self) {
        #[cfg(test)]
        if self.isolate_spawning_for_test {
            return;
        }
        if self.unresolved_spawn_phase.is_some()
            || (!self.holder_managed_saved_ticks && self.saved_world_session.is_none())
        {
            return;
        }
        let result = if !self.holder_managed_saved_ticks {
            Err(anyhow::anyhow!(
                "spawning chunk holder state is unavailable"
            ))
        } else {
            match self
                .generation_world_settings
                .map(|settings| settings.spawn_mobs)
            {
                Some(false) => self.advance_disabled_mob_spawning(),
                Some(true) => Err(anyhow::anyhow!("natural mob spawning is not yet supported")),
                None => Err(anyhow::anyhow!("mob spawning rule is unavailable")),
            }
        };
        if let Err(error) = result {
            self.unresolved_spawn_phase = Some(format!("{error:#}"));
        }
    }

    pub(super) fn advance_disabled_mob_spawning(&mut self) -> Result<()> {
        ensure!(
            self.holder_ticking_owner.is_some(),
            "ticking holder is unavailable"
        );
        let simulation = self
            .player_simulation
            .as_ref()
            .context("player simulation is unavailable")?;
        let mut chunks = self
            .collect_spawning_chunks(&self.holder_block_ticking)
            .context("spawning chunk order is not ready")?;
        let mut random = self.level_random.clone();
        let mut positions = self.random_block_position;
        let inhabited = &mut self.inhabited_time_deltas;
        let can_have_weather = self.can_have_weather;
        let saved_weather = self.weather.as_ref();
        let result = crate::disabled_mob_spawning::tick(
            &mut chunks,
            &mut random,
            &mut positions,
            |chunk| {
                let ticks = inhabited.entry(chunk).or_default();
                *ticks = ticks.wrapping_add(1);
            },
            |chunk| simulation.player.tracker().in_entity_ticking_range(chunk),
            || match can_have_weather {
                Some(false) => Ok((false, false)),
                Some(true) => {
                    let weather = saved_weather.context("weather is unavailable")?;
                    Ok((weather.is_raining(true), weather.is_thundering(true)))
                }
                None => anyhow::bail!("weather capability is unavailable"),
            },
            |position| anyhow::bail!("lightning effects are not yet supported at {position:?}"),
        );
        self.level_random = random;
        self.random_block_position = positions;
        result
    }

    pub(super) fn validate_spawn_phase_for_save(&self) -> Result<()> {
        ensure!(
            !self.entity_ids.wrapped(),
            "entity ID counter wrapped before tracked IDs were fully connected"
        );
        ensure!(
            self.unresolved_spawn_phase.is_none(),
            "spawning or lightning effects could not be preserved for saving: {}",
            self.unresolved_spawn_phase
                .as_deref()
                .unwrap_or("unknown cause")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GameSession;
    use crate::simulation_player::PlayerSimulation;
    use crate::simulation_tickets::SimulationTickets;
    use native_core::random::{BlockRandomPosition, LegacyRandom};

    fn session(thunder: bool) -> Result<LoadedSession> {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        let mut player = PlayerSimulation::new(SimulationTickets::default(), 12);
        player.observe_player(session.player_section().unwrap(), false, true);
        player.run_updates();
        session.player_simulation = Some(PlayerSimulationState {
            player,
            spectators_generate_chunks: true,
            view_distance: 12,
        });
        session.holder_managed_saved_ticks = true;
        session.holder_ticking_owner = Some(crate::loading_holders::LoadingHolders::new()?.owner());
        session.holder_block_ticking = Arc::new(BTreeSet::from([
            home,
            ChunkPos {
                x: home.x + 1,
                z: home.z,
            },
            ChunkPos {
                x: home.x - 1,
                z: home.z,
            },
            ChunkPos {
                x: home.x,
                z: home.z + 1,
            },
        ]));
        session.set_generation_world_settings(
            false,
            native_persistence::world::SavedWorldBorder::default(),
        )?;
        session.set_weather(
            Some(true),
            Some(native_persistence::world::SavedWeather {
                raining: thunder,
                thundering: thunder,
                ..Default::default()
            }),
            false,
        );
        Ok(session)
    }

    #[test]
    fn save_is_blocked_after_entity_ids_wrap_without_tracking() -> Result<()> {
        let mut session = session(false)?;
        let ids = crate::entity_ids::EntityIds::with_last(-1);
        session.entity_ids = ids.clone();
        session.dropped_items = crate::items::ItemEntities::with_entity_ids(ids.clone());
        session.experience_orbs = crate::orbs::Orbs::with_entity_ids(ids);
        assert!(session.validate_spawn_phase_for_save().is_ok());
        let stack = crate::inventory::ItemStack::new(
            "minecraft:stone".into(),
            1,
            64,
            native_persistence::nbt::Tag::Compound(vec![]),
        )
        .unwrap();
        session
            .dropped_items
            .spawn_from_entity(glam::DVec3::ZERO, stack);
        assert!(session.validate_spawn_phase_for_save().is_err());
        Ok(())
    }

    #[test]
    fn disabled_mobs_still_shuffle_ready_spawn_chunks() -> Result<()> {
        let mut session = session(false)?;
        let mut chunks = session
            .collect_spawning_chunks(&session.holder_block_ticking)
            .unwrap();
        assert_eq!(chunks.len(), 4);
        let mut expected = LegacyRandom::new(42);
        PlayerSimulation::shuffle_spawning_chunks(&mut chunks, &mut expected);
        session.level_random = LegacyRandom::new(42);
        session.random_block_position = BlockRandomPosition::new(123);
        session.update(TICK);
        assert_eq!(session.level_random.next_int(), expected.next_int());
        assert_eq!(session.random_block_position, BlockRandomPosition::new(123));
        assert!(
            session.unresolved_spawn_phase.is_none(),
            "{:?}",
            session.unresolved_spawn_phase
        );
        Ok(())
    }

    #[test]
    fn inhabited_time_follows_spawning_chunks_and_is_saved_only_with_other_changes() -> Result<()> {
        use native_persistence::nbt::Tag;

        let mut session = session(false)?;
        let chunks = session
            .collect_spawning_chunks(&session.holder_block_ticking)
            .unwrap();
        let home = session.player_chunk().unwrap();
        assert!(chunks.contains(&home));
        let dirty_before = session.dirty_chunk_positions();
        session.advance_disabled_mob_spawning()?;
        session.advance_disabled_mob_spawning()?;
        assert_eq!(session.dirty_chunk_positions(), dirty_before);
        for chunk in chunks {
            assert_eq!(session.inhabited_time_deltas.get(&chunk), Some(&2));
        }

        let mut source = super::super::tests::fixture_chunk_document(home);
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("InhabitedTime".into(), Tag::Long(123)));
        let before = native_persistence::nbt::write(&source)?;
        session.dirty_chunks.insert(home);
        let tags = super::super::tests::test_heightmap_tags();
        let draft = session.draft_dirty_chunk_with_heightmaps_and_simulated_ticks(
            home,
            &source,
            &tags,
            |_| Ok((true, false)),
        )?;
        assert_eq!(
            draft.document().value.get("InhabitedTime"),
            Some(&Tag::Long(125))
        );
        assert_eq!(native_persistence::nbt::write(&source)?, before);
        assert!(draft.matches_source(&source)?);

        session.dirty_chunks.remove(&home);
        session.forget_clean_streamed_ticks(home);
        assert!(!session.inhabited_time_deltas.contains_key(&home));
        Ok(())
    }

    #[test]
    fn inhabited_time_is_discarded_on_clean_unload_and_kept_for_dirty_chunks() -> Result<()> {
        for dirty in [false, true] {
            let mut session = session(false)?;
            let home = session.player_chunk().unwrap();
            session.advance_disabled_mob_spawning()?;
            if dirty {
                session.dirty_chunks.insert(home);
            }
            session.queue_chunk_window(
                ChunkPos {
                    x: home.x + 3,
                    z: home.z,
                },
                0,
            );
            session.apply_streaming();
            assert!(!session.world.chunks.contains_key(&home));
            assert_eq!(session.parked_chunks.contains_key(&home), dirty);
            assert_eq!(
                session.inhabited_time_deltas.get(&home).copied(),
                dirty.then_some(1)
            );
        }
        Ok(())
    }

    #[test]
    fn enabled_or_unknown_spawning_blocks_saving_after_a_tick() -> Result<()> {
        let mut enabled = session(false)?;
        let home = enabled.player_chunk().unwrap();
        enabled.update(TICK);
        enabled.validate_spawn_phase_for_save()?;
        enabled.set_generation_spawn_mobs(true)?;
        enabled.update(TICK);
        assert!(
            enabled
                .draft_block_ticks(home)
                .unwrap_err()
                .to_string()
                .contains("natural mob spawning")
        );
        enabled.set_generation_spawn_mobs(false)?;
        enabled.update(TICK);
        assert!(enabled.validate_spawn_phase_for_save().is_err());

        let mut unknown = session(false)?;
        unknown.generation_world_settings = None;
        unknown.update(TICK);
        assert!(
            unknown
                .validate_spawn_phase_for_save()
                .unwrap_err()
                .to_string()
                .contains("mob spawning rule")
        );
        Ok(())
    }

    #[test]
    fn saved_session_without_holder_state_cannot_freeze_after_a_tick() {
        let (_directory, _reader, mut session) = super::super::tests::locked_session_for_save();
        assert!(session.validate_spawn_phase_for_save().is_ok());
        session.update(TICK);
        let failure = match session.freeze_partial_save() {
            Ok(_) => panic!("saved session without a spawning holder was frozen"),
            Err(failure) => failure,
        };
        let (_session, error) = failure.into_parts();
        assert!(format!("{error:#}").contains("spawning chunk holder"));
    }

    #[test]
    fn unknown_holder_or_lightning_blocks_saving() -> Result<()> {
        let mut missing = session(false)?;
        missing.holder_ticking_owner = None;
        missing.update(TICK);
        assert!(
            missing
                .validate_spawn_phase_for_save()
                .unwrap_err()
                .to_string()
                .contains("holder")
        );
        missing.set_generation_spawn_mobs(true)?;
        assert!(missing.validate_spawn_phase_for_save().is_err());

        let mut thunder = session(true)?;
        let chunks = thunder
            .collect_spawning_chunks(&thunder.holder_block_ticking)
            .unwrap();
        assert_eq!(chunks.len(), 4);
        assert!(chunks.iter().all(|chunk| {
            thunder
                .player_simulation
                .as_ref()
                .unwrap()
                .player
                .tracker()
                .in_entity_ticking_range(*chunk)
        }));
        thunder.level_random = LegacyRandom::new(5404);
        thunder.random_block_position = BlockRandomPosition::new(0);
        let mut expected_random = thunder.level_random.clone();
        let mut expected_position = thunder.random_block_position;
        let mut expected_chunks = chunks;
        let mut strike = None;
        assert!(
            crate::disabled_mob_spawning::tick(
                &mut expected_chunks,
                &mut expected_random,
                &mut expected_position,
                |_| {},
                |_| true,
                || Ok((true, true)),
                |position| {
                    strike = Some(position);
                    anyhow::bail!("lightning")
                },
            )
            .is_err()
        );
        thunder.update(TICK);
        assert!(strike.is_some());
        assert_eq!(thunder.level_random.next_int(), expected_random.next_int());
        assert_eq!(thunder.random_block_position, expected_position);
        assert!(
            thunder
                .validate_spawn_phase_for_save()
                .unwrap_err()
                .to_string()
                .contains("lightning")
        );
        Ok(())
    }
}
