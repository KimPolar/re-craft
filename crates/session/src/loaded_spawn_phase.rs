//! Spawning-chunk ordering for worlds with natural mob spawning disabled.

use super::*;
use anyhow::{Context, Result, ensure};

impl LoadedSession {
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
        let result = crate::disabled_mob_spawning::tick(
            &mut chunks,
            &mut random,
            &mut positions,
            |chunk| simulation.player.tracker().in_entity_ticking_range(chunk),
            || match self.can_have_weather {
                Some(false) => Ok((false, false)),
                Some(true) => {
                    let weather = self.weather.as_ref().context("weather is unavailable")?;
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
