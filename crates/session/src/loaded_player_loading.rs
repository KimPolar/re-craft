//! Connect the session's actual player tickets to the holder executor.
//!
//! The caller remains responsible for stepping dispatcher, holder and game
//! events in their observed order. These methods do not invent FULL results or
//! imply that a queued ticking callback has finished.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use native_persistence::{save::WorldReadStamp, world::DimensionId};
use native_world::loaded::{ChunkPos, SavedChunkStructureSource};

use super::LoadedSession;
use crate::{
    chunk_visibility::FullChunkStatus,
    distance_updates::DistanceUpdates,
    loading_holders::{HolderTaskDispatchers, LoadingHolders},
    simulation_player::PlayerSimulation,
    ticking_preparation::{EntityListenerId, TickingFutureState},
};

impl LoadedSession {
    /// Inspect the original saved structures only while the matching live
    /// holder is FULL and its independently read source still matches. This
    /// does not describe later structure mutations or enable mob spawning.
    /// The callback runs under the world read lease and must not reacquire it.
    pub fn with_saved_full_structure_source<R>(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        holders: &LoadingHolders,
        position: ChunkPos,
        inspect: impl FnOnce(&SavedChunkStructureSource) -> R,
    ) -> Result<Option<R>> {
        let _lease = stamp.lock_current()?;
        self.validate_saved_holder_world(stamp, dimension)?;
        let owner = self
            .holder_ticking_owner
            .as_ref()
            .context("player loading has not bound a holder coordinator")?;
        ensure!(
            holders.belongs_to_owner(owner),
            "holder ticking state belongs to another coordinator"
        );
        if !self.holder_dependencies.contains(&position) {
            return Ok(None);
        }
        let Some(source) = holders.saved_full_source(position, stamp) else {
            return Ok(None);
        };
        if !self.saved_full_chunk_attached(stamp, dimension, position, source)? {
            return Ok(None);
        }
        Ok(self
            .world
            .saved_chunk_structure_source(position)
            .map(inspect))
    }

    fn loading_player_mut(&mut self) -> Result<&mut PlayerSimulation> {
        let player = &mut self
            .player_simulation
            .as_mut()
            .context("player simulation is not installed")?
            .player;
        ensure!(
            player.loading_identity().is_some(),
            "player loading tracking is not enabled"
        );
        Ok(player)
    }

    /// Run one distance-update pass against this player's actual holders.
    /// A `true` result asks the caller to run another pass at the appropriate
    /// executor position; queued dispatcher and holder events stay separate.
    pub fn update_player_loading_holders(
        &mut self,
        updates: &mut DistanceUpdates,
        holders: &mut LoadingHolders,
    ) -> Result<bool> {
        self.update_player_loading_holders_using(updates, holders, |updates, player, holders| {
            updates.run(player, holders)
        })
    }

    /// Run player tickets against stage-aware holders, delivering status
    /// demotions synchronously and queuing priority changes to both workers.
    /// The caller still drives generation, light, and status executor events.
    pub fn update_player_loading_holders_with_priorities<F, T>(
        &mut self,
        updates: &mut DistanceUpdates,
        holders: &mut LoadingHolders,
        priorities: &mut HolderTaskDispatchers<T>,
        notify: &mut F,
    ) -> Result<bool>
    where
        F: FnMut(ChunkPos, FullChunkStatus) -> Result<()>,
    {
        self.update_player_loading_holders_using(updates, holders, |updates, player, holders| {
            let mut driver = holders.status_driver_with_priorities(notify, priorities)?;
            updates.run(player, &mut driver)
        })
    }

    fn update_player_loading_holders_using(
        &mut self,
        updates: &mut DistanceUpdates,
        holders: &mut LoadingHolders,
        run: impl FnOnce(
            &mut DistanceUpdates,
            &mut PlayerSimulation,
            &mut LoadingHolders,
        ) -> Result<bool>,
    ) -> Result<bool> {
        if let Some(owner) = &self.holder_ticking_owner {
            ensure!(
                holders.belongs_to_owner(owner),
                "holder ticking state belongs to another coordinator"
            );
        }
        let simulation_changed = self
            .player_simulation
            .as_ref()
            .context("player simulation is not installed")?
            .player
            .tracker()
            .has_pending_updates();
        if self.holder_managed_saved_ticks {
            self.holder_visible_full = None;
        }
        let changed = run(updates, self.loading_player_mut()?, holders)?;
        holders.promote_visible();
        if self.holder_managed_saved_ticks && self.holder_ticking_owner.is_none() {
            self.holder_ticking_owner = Some(holders.owner());
        }
        if self.holder_managed_saved_ticks {
            self.holder_visible_full = Some(Arc::clone(holders.visible_full_positions()));
        }
        if simulation_changed || self.player_loading_dependencies_dirty {
            let state = self.player_simulation.as_ref().expect("player was checked");
            let dependencies =
                Self::simulation_full_dependencies(&state.player, state.view_distance);
            if self.simulation_dependencies.as_ref() != &dependencies {
                self.simulation_dependencies = Arc::new(dependencies);
            }
            self.player_loading_dependencies_dirty = false;
            if simulation_changed {
                self.refresh_entity_ticking_chunks();
                self.random_tick_revision = None;
            }
        }
        Ok(changed)
    }

    /// Publish the actual current holder futures at a tick boundary. Older
    /// queued callbacks and FULL chunk presence are not ticking readiness.
    pub fn synchronize_holder_ticking(&mut self, holders: &mut LoadingHolders) -> Result<()> {
        ensure!(
            self.holder_managed_saved_ticks,
            "saved ticking is not holder-managed"
        );
        let owner = self
            .holder_ticking_owner
            .as_ref()
            .context("player loading has not bound a holder coordinator")?;
        ensure!(
            holders.belongs_to_owner(owner),
            "holder ticking state belongs to another coordinator"
        );
        let (blocks, entities) = holders.ticking_ready_positions()?;
        let block_changed = !Arc::ptr_eq(&self.holder_block_ticking, &blocks);
        let entity_changed = !Arc::ptr_eq(&self.holder_entity_ticking, &entities);
        if block_changed {
            self.holder_block_ticking = blocks;
        }
        if entity_changed {
            self.holder_entity_ticking = entities;
            self.refresh_entity_ticking_chunks();
        }
        // Random block ticks use block-holder readiness; entity-holder
        // changes alone do not invalidate their section cache.
        if block_changed {
            self.random_tick_revision = None;
        }
        Ok(())
    }

    /// Run one player-loading dispatcher task without consuming main events.
    pub fn step_player_loading_dispatcher(&mut self) -> Result<bool> {
        Ok(self.loading_player_mut()?.step_player_loading_dispatcher())
    }

    /// Run one player-loading main task. A later distance-update pass applies
    /// any loading-ticket change to the actual holder map.
    pub fn step_player_loading_main(&mut self) -> Result<bool> {
        let mut tickets_changed = false;
        let stepped = self
            .loading_player_mut()?
            .step_player_loading_main(|change| tickets_changed |= change.changed);
        self.player_loading_dependencies_dirty |= tickets_changed;
        Ok(stepped)
    }

    /// Deliver a previously dequeued entity-future event to this same player.
    pub fn deliver_player_loading_entity_event(
        &mut self,
        holders: &mut LoadingHolders,
        listener: EntityListenerId,
        state: TickingFutureState,
    ) -> Result<()> {
        holders.deliver_entity_event(self.loading_player_mut()?, listener, state)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{collections::BTreeMap, io::Write};

    use anyhow::{Context, Result, ensure};
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::{
        chunk_tickets::TicketKind,
        nbt::{self, NamedTag, Tag},
        world::{DimensionId, WorldReader},
    };

    use super::*;
    use crate::ticking_preparation::{TickingExecutorEvent, entity_ticking_dependencies};

    fn player_loading_session() -> Result<(tempfile::TempDir, WorldReader, LoadedSession)> {
        player_loading_session_with_holders(false)
    }

    fn player_loading_session_with_holders(
        holder_managed: bool,
    ) -> Result<(tempfile::TempDir, WorldReader, LoadedSession)> {
        let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/session-save-test-temp");
        std::fs::create_dir_all(&parent)?;
        let dir = tempfile::Builder::new()
            .prefix("session-player-loading-")
            .tempdir_in(parent)?;
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![("DataVersion".into(), Tag::Int(5023))]),
            )]),
        };
        let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
        compressed.write_all(&nbt::write(&level)?)?;
        std::fs::write(dir.path().join("level.dat"), compressed.finish()?)?;
        let reader = WorldReader::open_for_session(dir.path(), DimensionId::parse("overworld")?)?;
        let guard = reader.session_guard().context("session guard missing")?;
        let captured = reader.capture_chunk_tickets()?;
        let mut session = super::super::tests::session();
        if holder_managed {
            session.bind_saved_world_session_with_loading(guard)?;
        } else {
            session.bind_saved_world_session(guard)?;
        }
        session.install_player_simulation_with_loading(&captured, 2, 2, true)?;
        Ok((dir, reader, session))
    }

    fn pump_player(session: &mut LoadedSession) -> Result<()> {
        for _ in 0..100 {
            while session.step_player_loading_dispatcher()? {}
            if !session.step_player_loading_main()? {
                break;
            }
        }
        while session.step_player_loading_dispatcher()? {}
        Ok(())
    }

    fn loading_ticket_count(session: &LoadedSession) -> usize {
        session
            .player_simulation
            .as_ref()
            .unwrap()
            .player
            .tickets()
            .tickets()
            .filter(|ticket| ticket.kind == TicketKind::PlayerLoading)
            .count()
    }

    #[test]
    fn live_player_tickets_enqueue_holder_priorities_and_generation() -> Result<()> {
        use crate::{loading_chunks::unloaded_level, loading_holders::GenerationRequest};
        use native_world::generation_light::ChunkDispatchStep;

        let (_dir, _reader, mut session) = player_loading_session()?;
        let center = session.player_chunk().context("player chunk missing")?;
        pump_player(&mut session)?;
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new_with_status_tracking()?;
        let mut priorities = HolderTaskDispatchers::<GenerationRequest>::attach(&mut holders)?;
        let mut notifications = Vec::new();
        let mut notify = |position, status| {
            notifications.push((position, status));
            Ok(())
        };
        while session.update_player_loading_holders_with_priorities(
            &mut updates,
            &mut holders,
            &mut priorities,
            &mut notify,
        )? {}
        assert!(notifications.is_empty());
        assert!(holders.has_visible_full(center));
        assert_eq!(holders.visible_queue_level(center)?, unloaded_level());
        while let Some(step) = priorities.step_generation(&holders)? {
            assert!(matches!(step, ChunkDispatchStep::Reprioritized));
        }
        assert!(holders.visible_queue_level(center)? <= 33);

        assert!(priorities.submit_next_generation(&mut holders)?);
        loop {
            match priorities.step_generation(&holders)? {
                Some(ChunkDispatchStep::Dispatched {
                    mut tasks,
                    schedule,
                    ..
                }) => {
                    assert_eq!(tasks.len(), 1);
                    let task = tasks.pop().unwrap();
                    let GenerationRequest::Stage(request) = task.task else {
                        anyhow::bail!("status-tracked holder used a legacy FULL request")
                    };
                    priorities.complete_generation(task.receipt)?;
                    priorities.finish_generation_scheduling(schedule)?;
                    holders.defer_stage_generation(request)?;
                    break;
                }
                Some(_) => {}
                None => anyhow::bail!("player generation request was not dispatched"),
            }
        }
        Ok(())
    }

    #[test]
    fn spectator_time_uses_the_live_published_holder_view() -> Result<()> {
        use crate::{GameMode, GameSession, TICK};
        use native_persistence::{
            scoreboard::Scoreboard,
            statistics::{PlayerStatistics, StatisticType},
        };

        let (_dir, _reader, mut session) = player_loading_session_with_holders(true)?;
        session.isolate_spawning_for_test();
        let uuid = [1, 2, 3, 4];
        session.set_player_uuid(Some(uuid));
        session.restore_player_statistics(uuid, PlayerStatistics::read(None)?)?;
        session.restore_scoreboard(uuid, None, Scoreboard::read(None)?)?;
        session.set_game_mode(GameMode::Spectator);
        session.update_player_simulation();
        pump_player(&mut session)?;
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        let center = session.player_chunk().context("player chunk missing")?;
        assert!(holders.has_visible_full(center));
        assert_eq!(holders.full_result(center), None);
        assert!(
            session
                .holder_visible_full
                .as_ref()
                .unwrap()
                .contains(&center)
        );

        session.update(TICK);
        let statistics = session.player_statistics.as_ref().unwrap();
        assert!(statistics.is_valid());
        assert_eq!(
            statistics.data.value(StatisticType::Custom, "play_time")?,
            1
        );

        // A section move requires a fresh holder update before another tick
        // can trust the saved visibility snapshot.
        session.motion.position.x += 16.0;
        session.update_player_simulation();
        assert!(session.holder_visible_full.is_none());
        session.update(TICK);
        assert!(!session.player_statistics.as_ref().unwrap().is_valid());
        Ok(())
    }

    #[test]
    fn spectator_skipped_player_ticks_remain_unsafe_for_saved_statistics() -> Result<()> {
        use crate::{GameMode, GameSession, TICK};
        use native_persistence::{
            scoreboard::Scoreboard,
            statistics::{PlayerStatistics, StatisticType},
        };

        let (_dir, _reader, mut session) = player_loading_session_with_holders(true)?;
        session.isolate_spawning_for_test();
        let uuid = [1, 2, 3, 4];
        session.set_player_uuid(Some(uuid));
        session.restore_player_statistics(uuid, PlayerStatistics::read(None)?)?;
        session.restore_scoreboard(uuid, None, Scoreboard::read(None)?)?;
        session.set_game_mode(GameMode::Spectator);
        session.update_player_simulation();
        pump_player(&mut session)?;
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}

        // Move without a holder update to model the exact visibility check at
        // the old published map. Java skips its player tick in this case.
        session.motion.position.x += 1024.0;
        session.update(TICK);
        let statistics = session.player_statistics.as_ref().unwrap();
        assert!(!statistics.is_valid());
        assert_eq!(
            statistics.data.value(StatisticType::Custom, "play_time")?,
            0
        );
        assert!(
            session
                .stream_errors
                .iter()
                .any(|error| error.contains("unloaded chunk"))
        );
        Ok(())
    }

    #[test]
    fn live_player_loading_waits_for_holder_futures_and_follows_movement() -> Result<()> {
        let (_dir, _reader, mut session) = player_loading_session()?;
        let center = session.player_chunk().context("player chunk missing")?;
        pump_player(&mut session)?;
        assert_eq!(loading_ticket_count(&session), 4);

        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        assert!(session.update_player_loading_holders(&mut updates, &mut holders)?);
        assert!(!session.update_player_loading_holders(&mut updates, &mut holders)?);
        assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
        assert_eq!(holders.entity_state(center)?, TickingFutureState::Waiting);
        let mut different_holders = LoadingHolders::new()?;
        assert!(
            session
                .update_player_loading_holders(&mut updates, &mut different_holders)
                .is_err()
        );

        let mut requested = BTreeMap::new();
        while let Some(request) = holders.next_generation_request() {
            assert!(requested.insert(request.position(), request).is_none());
        }
        let neighbors = entity_ticking_dependencies(center);
        for &position in neighbors.iter().take(24) {
            holders.complete_full_generation(
                requested
                    .remove(&position)
                    .context("FULL neighbor was not requested")?,
            )?;
        }
        pump_player(&mut session)?;
        assert_eq!(loading_ticket_count(&session), 4);
        holders.complete_full_generation(
            requested
                .remove(&neighbors[24])
                .context("last FULL neighbor missing")?,
        )?;
        assert_eq!(holders.entity_state(center)?, TickingFutureState::Available);
        assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
        while let Some(event) = holders.next_executor_event() {
            match event {
                TickingExecutorEvent::StructureLoad(_) => {
                    anyhow::bail!("unexpected structure callback")
                }
                TickingExecutorEvent::AccessibleStatus(_) => {
                    anyhow::bail!("unexpected accessible callback")
                }
                TickingExecutorEvent::BlockQueued(expected) => {
                    let (actual, consumed) = holders
                        .preparations_mut()
                        .dispatch_next(|callback| {
                            callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                        })?
                        .context("block callback missing")?;
                    ensure!(actual == expected && consumed, "callback order changed");
                }
                TickingExecutorEvent::EntityListener { listener, state } => {
                    session.deliver_player_loading_entity_event(&mut holders, listener, state)?;
                }
            }
        }
        pump_player(&mut session)?;
        assert!(loading_ticket_count(&session) > 4);

        session.motion.position.x += 64.0;
        session.update_player_simulation();
        let moved = session
            .player_chunk()
            .context("moved player chunk missing")?;
        assert_ne!(center, moved);
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        pump_player(&mut session)?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        assert!(session.simulation_dependencies().contains(&moved));
        assert_eq!(holders.block_state(moved)?, TickingFutureState::Waiting);
        Ok(())
    }

    #[test]
    fn session_without_loading_tracker_rejects_holder_operations() -> Result<()> {
        let mut session = super::super::tests::session();
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        assert!(session.step_player_loading_main().is_err());
        assert!(
            session
                .update_player_loading_holders(&mut updates, &mut holders)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn live_holder_readiness_tracks_completion_demotion_and_owner() -> Result<()> {
        let (_dir, _reader, mut session) = player_loading_session_with_holders(true)?;
        let center = session.player_chunk().context("player chunk missing")?;
        let mut holders = LoadingHolders::new()?;
        assert!(session.synchronize_holder_ticking(&mut holders).is_err());
        pump_player(&mut session)?;
        let mut updates = DistanceUpdates::default();
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        session.synchronize_holder_ticking(&mut holders)?;
        assert!(!session.holder_block_ticking.contains(&center));
        assert!(!session.holder_entity_ticking.contains(&center));
        assert!(
            !session
                .entity_ticking_chunks
                .as_ref()
                .context("entity tick membership missing")?
                .contains(&center)
        );
        let mut foreign = LoadingHolders::new()?;
        assert!(session.synchronize_holder_ticking(&mut foreign).is_err());

        let mut requested = BTreeMap::new();
        while let Some(request) = holders.next_generation_request() {
            assert!(requested.insert(request.position(), request).is_none());
        }
        for position in entity_ticking_dependencies(center) {
            holders.complete_full_generation(
                requested
                    .remove(&position)
                    .context("FULL neighbor missing")?,
            )?;
        }
        session.random_tick_revision = Some(session.revision);
        session.synchronize_holder_ticking(&mut holders)?;
        assert!(session.holder_entity_ticking.contains(&center));
        assert!(!session.holder_block_ticking.contains(&center));
        assert_eq!(session.random_tick_revision, Some(session.revision));
        assert!(
            session
                .entity_ticking_chunks
                .as_ref()
                .unwrap()
                .contains(&center)
        );
        while let Some(event) = holders.next_executor_event() {
            match event {
                TickingExecutorEvent::StructureLoad(_) => {
                    anyhow::bail!("unexpected structure callback")
                }
                TickingExecutorEvent::AccessibleStatus(_) => {
                    anyhow::bail!("unexpected accessible callback")
                }
                TickingExecutorEvent::BlockQueued(expected) => {
                    let (actual, consumed) = holders
                        .preparations_mut()
                        .dispatch_next(|callback| {
                            callback.dispatch(|_| Ok(()), |_| Ok(()), |_| Ok(()))
                        })?
                        .context("block callback missing")?;
                    ensure!(actual == expected && consumed, "callback order changed");
                }
                TickingExecutorEvent::EntityListener { listener, state } => {
                    session.deliver_player_loading_entity_event(&mut holders, listener, state)?;
                }
            }
        }
        session.synchronize_holder_ticking(&mut holders)?;
        assert!(session.holder_block_ticking.contains(&center));
        assert_eq!(session.random_tick_revision, None);

        session.motion.position.x += 256.0;
        session.update_player_simulation();
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        pump_player(&mut session)?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        session.synchronize_holder_ticking(&mut holders)?;
        assert!(!session.holder_block_ticking.contains(&center));
        assert!(!session.holder_entity_ticking.contains(&center));
        assert!(
            !session
                .entity_ticking_chunks
                .as_ref()
                .unwrap()
                .contains(&center)
        );
        Ok(())
    }

    #[test]
    fn saved_structure_source_requires_current_holder_source_and_world_revision() -> Result<()> {
        let (_dir, reader, mut session) = player_loading_session_with_holders(true)?;
        let guard = reader.session_guard().context("session guard missing")?;
        let stamp = guard.read_stamp()?;
        let dimension = DimensionId::parse("overworld")?;
        let center = session.player_chunk().context("player chunk missing")?;
        let fingerprint = [42; 32];
        let structures = SavedChunkStructureSource::Encoded(Arc::from([10u8, 0, 0, 0]));
        let world = Arc::make_mut(&mut session.world);
        world.remember_saved_chunk_source(center, fingerprint);
        assert!(world.remember_saved_chunk_structure_source(
            center,
            fingerprint,
            structures.clone()
        ));

        pump_player(&mut session)?;
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        let required = Arc::clone(holders.required_full_positions());
        session.set_holder_dependencies(&stamp, &dimension, required)?;
        let mut requests = BTreeMap::new();
        while let Some(request) = holders.next_generation_request() {
            requests.insert(request.position(), request);
        }
        let request = requests
            .remove(&center)
            .context("center FULL request missing")?;
        let read = |session: &LoadedSession, holders: &LoadingHolders| {
            session.with_saved_full_structure_source(
                &stamp,
                &dimension,
                holders,
                center,
                Clone::clone,
            )
        };
        assert_eq!(read(&session, &holders)?, None);
        {
            let _lease = stamp.lock_current()?;
            assert!(holders.complete_saved_full_generation(request, &stamp, fingerprint)?);
        }
        assert_eq!(read(&session, &holders)?, Some(structures.clone()));
        let foreign = LoadingHolders::new()?;
        assert!(read(&session, &foreign).is_err());
        assert!(
            session
                .with_saved_full_structure_source(
                    &stamp,
                    &DimensionId::parse("the_nether")?,
                    &holders,
                    center,
                    Clone::clone,
                )
                .is_err()
        );
        Arc::make_mut(&mut session.world).remember_saved_chunk_source(center, [43; 32]);
        assert!(read(&session, &holders).is_err());
        let world = Arc::make_mut(&mut session.world);
        world.remember_saved_chunk_source(center, fingerprint);
        assert!(world.remember_saved_chunk_structure_source(
            center,
            fingerprint,
            structures.clone()
        ));
        assert_eq!(read(&session, &holders)?, Some(structures.clone()));

        session.motion.position.x += 256.0;
        session.update_player_simulation();
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        pump_player(&mut session)?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        let required = Arc::clone(holders.required_full_positions());
        session.set_holder_dependencies(&stamp, &dimension, required)?;
        assert_eq!(holders.saved_full_source(center, &stamp), None);
        assert_eq!(read(&session, &holders)?, None);

        session.motion.position.x -= 256.0;
        session.update_player_simulation();
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        pump_player(&mut session)?;
        while session.update_player_loading_holders(&mut updates, &mut holders)? {}
        let required = Arc::clone(holders.required_full_positions());
        session.set_holder_dependencies(&stamp, &dimension, required)?;
        assert_eq!(holders.saved_full_source(center, &stamp), Some(fingerprint));
        assert_eq!(read(&session, &holders)?, Some(structures));

        drop(guard.acquire_write()?);
        let new_stamp = guard.read_stamp()?;
        assert!(read(&session, &holders).is_err());
        assert_eq!(holders.saved_full_source(center, &new_stamp), None);
        assert_eq!(
            session.with_saved_full_structure_source(
                &new_stamp,
                &dimension,
                &holders,
                center,
                Clone::clone,
            )?,
            None
        );
        Ok(())
    }

    #[test]
    fn single_tick_budget_preserves_accumulated_time_and_player_input() {
        use crate::{GameSession, PlayerCommand};
        use std::time::Duration;

        let mut direct = super::super::tests::session();
        let mut stepped = super::super::tests::session();
        for session in [&mut direct, &mut stepped] {
            session.submit_command(PlayerCommand::Move {
                forward: 1.0,
                strafe: 0.25,
                jump: true,
            });
        }
        direct.update(Duration::from_millis(275));
        stepped.update_at_most_one_tick(Duration::from_millis(275));
        assert_eq!(stepped.snapshot().tick, 1);
        for expected in 2..=5 {
            stepped.update_at_most_one_tick(Duration::ZERO);
            assert_eq!(stepped.snapshot().tick, expected);
        }
        let direct = direct.snapshot();
        let stepped_snapshot = stepped.snapshot();
        assert_eq!(direct.tick, stepped_snapshot.tick);
        assert_eq!(direct.player.position, stepped_snapshot.player.position);
        assert_eq!(direct.game_time, stepped_snapshot.game_time);
        assert_eq!(stepped.partial_tick(), 0.5);
    }
}
