//! End-to-end save checks against a privately published generated world.
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use native_persistence::world::{DimensionId, RegionStore, SavedWorldBorder, WorldReader};
use native_session::{GameSession, PlayerCommand};
use native_world::{
    fluid::FluidState,
    loaded::{BlockPosition, BlockState, ChunkPos},
};

use crate::generation_pipeline::{InitialWorldOptions, InitialWorldPipeline, InitialWorldResult};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MiningScenario {
    None,
    Ground,
    PlacedOre,
}

/// Compare two privately generated copies of the same initial world. This
/// checks the deterministic terrain records, not entity UUIDs or vanilla parity.
#[test]
#[ignore = "requires two privately generated initial worlds"]
fn initial_world_terrain_matches_schedule_baseline() -> Result<()> {
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let world = |name: &str| -> Result<PathBuf> {
        let path = std::env::var_os(name).with_context(|| format!("{name} is not set"))?;
        let path = std::fs::canonicalize(path)?;
        ensure!(
            path != root && path.starts_with(&root),
            "test world is outside the private test directory"
        );
        Ok(path)
    };
    let baseline = world("RECRAFT_SCHEDULE_BASELINE_WORLD")?;
    let optimized = world("RECRAFT_SCHEDULE_OPTIMIZED_WORLD")?;
    ensure!(
        baseline != optimized,
        "comparison requires two separate worlds"
    );
    let mut baseline = WorldReader::open(&baseline, DimensionId::parse("overworld")?)?;
    let mut optimized = WorldReader::open(&optimized, DimensionId::parse("overworld")?)?;
    let baseline_player = baseline.read_player()?.context("baseline player missing")?;
    let optimized_player = optimized
        .read_player()?
        .context("optimized player missing")?;
    let baseline_position = native_session::player_data::read_saved_position(&baseline_player)?
        .context("baseline spawn position missing")?;
    let optimized_position = native_session::player_data::read_saved_position(&optimized_player)?
        .context("optimized spawn position missing")?;
    ensure!(
        baseline_position == optimized_position,
        "initial player positions differ"
    );
    let block = baseline_position.floor().as_ivec3();
    let center = ChunkPos {
        x: block.x.div_euclid(16),
        z: block.z.div_euclid(16),
    };
    for x in center.x - 2..=center.x + 2 {
        for z in center.z - 2..=center.z + 2 {
            let original = baseline
                .read_chunk(x, z)?
                .with_context(|| format!("baseline chunk {x},{z} missing"))?;
            let result = optimized
                .read_chunk(x, z)?
                .with_context(|| format!("optimized chunk {x},{z} missing"))?;
            ensure!(
                original.is_full() && result.is_full(),
                "chunk {x},{z} is not FULL"
            );
            for field in [
                "sections",
                "Heightmaps",
                "block_entities",
                "block_ticks",
                "fluid_ticks",
                "PostProcessing",
                "structures",
                "Status",
                "isLightOn",
            ] {
                ensure!(
                    original.document.value.get(field) == result.document.value.get(field),
                    "chunk {x},{z} differs in {field}"
                );
            }
            ensure!(
                original.document.value.get("sections").is_some(),
                "chunk {x},{z} has no sections"
            );
        }
    }
    Ok(())
}

/// Generate the normal initial player area and exercise the actual saved
/// holder executor. FULL neighbors alone do not complete an entity future.
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and long-running world generation"]
fn generated_world_prepares_initial_entity_ticking() -> Result<()> {
    use native_session::ticking_preparation::{
        TickingFutureState, entity_ticking_dependencies, ticking_dependencies,
    };

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
    std::fs::create_dir_all(&root)?;
    let parent = tempfile::Builder::new()
        .prefix("initial-entity-ticking-")
        .tempdir_in(&root)?;
    let mut settings = crate::world_creation::WorldCreationSettings::new("Test".into());
    settings.seed = crate::chat_input::ChatInput::field("-1");
    settings.game_rules.random_tick_speed = 0;
    let mut pipeline = InitialWorldPipeline::start(
        settings.freeze(game.clone(), None),
        InitialWorldOptions {
            staging_parent: parent.path().to_path_buf(),
            border: SavedWorldBorder::default(),
            player_random_seed: 1234,
            ceiling_spawn_height: None,
            mesh_revision: 1,
            biome_blend: 0,
            last_played_ms: 123,
            region_timestamp: 1,
        },
    )?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(1_200);
    let mut next_report = start + Duration::from_secs(30);
    let (generation, world) = loop {
        match pipeline.poll() {
            Some(InitialWorldResult::Ready {
                generation,
                world,
                player_area,
            }) => {
                let area = player_area?;
                ensure!(
                    area.missing.is_empty() && area.deferred.is_empty(),
                    "initial player area is incomplete: {area:?}"
                );
                break (generation, world);
            }
            Some(InitialWorldResult::Failed { error, .. }) => return Err(error),
            Some(InitialWorldResult::Cancelled { .. }) => {
                anyhow::bail!("initial generation was cancelled")
            }
            None => {}
        }
        let now = Instant::now();
        if now >= next_report {
            eprintln!(
                "initial entity area after {:?}: {:?}",
                now - start,
                pipeline.progress()
            );
            next_report = now + Duration::from_secs(30);
        }
        ensure!(now < deadline, "initial world generation timed out");
        std::thread::sleep(Duration::from_millis(20));
    };
    let spawn = generation
        .player_spawn
        .context("initial player spawn missing")?;
    let center = ChunkPos {
        x: spawn.x.div_euclid(16),
        z: spawn.z.div_euclid(16),
    };
    let processed = generation
        .postprocessed
        .as_ref()
        .context("initial postprocessing missing")?;
    for pos in entity_ticking_dependencies(center) {
        ensure!(
            processed.region.ticks().registration_order().contains(&pos),
            "missing FULL dependency {pos:?}"
        );
    }
    for pos in ticking_dependencies(center) {
        ensure!(
            processed.region.chunks.contains(&pos),
            "initial ticking chunk is not postprocessed: {pos:?}"
        );
    }
    let (initial, stage) = world.into_parts();
    crate::generation_staging::discard_async((initial, generation));
    let published = stage.publish(parent.path(), "Test", "New World")?;
    let path = published.path.clone();
    let lock = published.session().clone();
    if std::env::var_os("RECRAFT_KEEP_GENERATED_WORLD").is_some() {
        let fixture = tempfile::Builder::new()
            .prefix("initial-entity-fixture-")
            .tempdir_in(&root)?;
        copy_private_world(&path, &fixture.path().join("world"))?;
        let retained = fixture.keep();
        eprintln!("kept private entity test world: {}", retained.display());
    }
    equip_private_ore_mining_fixture(&path)?;
    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    for pos in entity_ticking_dependencies(center) {
        ensure!(
            reader
                .read_chunk(pos.x, pos.z)?
                .is_some_and(|chunk| chunk.is_full()),
            "saved FULL dependency missing: {pos:?}"
        );
    }
    drop(reader);
    let crate::PreparedWorld::Play(prepared) = crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 2,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock),
    )?
    else {
        anyhow::bail!("generated world did not open for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let mut runtime = holder_runtime.context("saved holder runtime was not installed")?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        let (_, holders) = runtime.generation_parts();
        if holders.entity_state(center)? == TickingFutureState::Available {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "initial entity holder did not become available: {:?}",
            holders.entity_state(center)?
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let before_xp = session.snapshot().experience.total;
    place_and_mine_survival_ore(&mut runtime, &mut session, &mut streamer, Some(center))?;
    let after = session.snapshot();
    ensure!(
        after.experience_orbs.iter().any(|orb| orb.age > 0) || after.experience.total > before_xp,
        "newly mined experience did not receive an entity tick"
    );
    eprintln!(
        "initial entity ticking became available after {:?}",
        start.elapsed()
    );
    Ok(())
}

/// Exercise saving and reopening entities after their real holder has ticked.
#[test]
#[ignore = "requires a private generated 5x5 FULL world and Java 25"]
fn existing_generated_world_saves_ticked_ore_entities() -> Result<()> {
    verify_ticked_ore_entities(false)
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 5x5 FULL world and Java 25"]
fn existing_generated_world_saves_ticked_ore_entities_with_random_ticks() -> Result<()> {
    verify_ticked_ore_entities(true)
}

fn verify_ticked_ore_entities(random_ticks: bool) -> Result<()> {
    use native_session::{inventory::PlayerSlot, ticking_preparation::TickingFutureState};

    let fixture = private_play_save_world()?;
    let original = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    #[cfg(debug_assertions)]
    if random_ticks {
        enable_default_random_ticks(&path)?;
    }
    #[cfg(not(debug_assertions))]
    ensure!(
        !random_ticks,
        "random tick probes require a development build"
    );
    equip_private_ore_mining_fixture(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == if random_ticks { 3 } else { 0 },
        "unexpected random tick speed"
    );
    let lock = reader
        .session_guard()
        .context("test world lock is missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 2,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    #[cfg(debug_assertions)]
    if random_ticks {
        session.debug_seed_random_ticks(42, 1234);
    }
    let spawn = session.snapshot();
    let position = (spawn.origin.as_vec3() + spawn.player.position)
        .floor()
        .as_ivec3();
    let center = ChunkPos {
        x: position.x.div_euclid(16),
        z: position.z.div_euclid(16),
    };
    let mut runtime = holder_runtime.context("saved holder runtime was not installed")?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        if runtime.generation_parts().1.entity_state(center)? == TickingFutureState::Available {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "initial entity holder did not become available"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    if random_ticks {
        for _ in 0..40 {
            advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        }
    }
    let mined =
        place_and_mine_survival_ore(&mut runtime, &mut session, &mut streamer, Some(center))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut next_tick = Instant::now() + Duration::from_millis(50);
    while !session.required_shape_update_chunks().is_empty() {
        ensure!(
            Instant::now() < deadline,
            "shape updates did not settle: {:?}",
            session.required_shape_update_chunks()
        );
        runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        if Instant::now() >= next_tick {
            advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
            next_tick += Duration::from_millis(50);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "saved holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let expected = session.snapshot();
    #[cfg(debug_assertions)]
    if random_ticks {
        let (_, samples) = session.debug_random_tick_samples();
        let samples = samples.context("random tick sampling was not enabled")?;
        ensure!(
            samples[1..].iter().sum::<u64>() > 0,
            "no randomly ticking block was sampled: {samples:?}"
        );
    }
    ensure!(
        expected.experience_orbs.iter().any(|orb| orb.age > 0),
        "mining did not leave a ticked experience orb to save"
    );
    drop(runtime);
    drop(streamer);

    save_private_play_session(&path, &lock, session, &mut resources, &expected, |_| {
        anyhow::bail!("unexpected POI change")
    })?;

    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    let player = reader.read_player()?.context("saved player missing")?;
    let inventory = native_session::player_data::read_saved_player(&player)?;
    for index in 0..36 {
        let slot = PlayerSlot::Storage(index);
        assert_eq!(inventory.slot(slot), expected.inventory.slot(slot));
    }
    assert_eq!(
        native_session::player_data::read_saved_experience(&player),
        expected.experience
    );
    let mut checked_items = Vec::new();
    for item in expected
        .dropped_items
        .iter()
        .filter(|item| item.stack.id() == "minecraft:diamond")
    {
        let at = item.position.floor().as_ivec3();
        let chunk = reader
            .read_entity_chunk(at.x.div_euclid(16), at.z.div_euclid(16))?
            .context("mined item entity chunk is missing")?;
        let mut found = None;
        for entry in chunk.entities() {
            if let Some(saved) = native_session::saved_item::read(entry)?
                && saved.position == item.position
                && saved.stack == item.stack
            {
                found = Some(entry.clone());
                break;
            }
        }
        checked_items.push(found.context("mined item was not retained")?);
    }
    ensure!(
        !checked_items.is_empty(),
        "no mined diamond remained to verify"
    );
    let mut checked_orbs = Vec::new();
    let mut orb_uuids = BTreeSet::new();
    for orb in expected.experience_orbs.iter() {
        let at = orb.position.floor().as_ivec3();
        let chunk = reader
            .read_entity_chunk(at.x.div_euclid(16), at.z.div_euclid(16))?
            .context("experience orb entity chunk is missing")?;
        let mut found = None;
        for entry in chunk.entities() {
            if let Some(saved) = native_session::saved_orb::read(entry)?
                && saved.position == orb.position
                && saved.value == orb.value
                && u32::try_from(saved.age).ok() == Some(orb.age)
                && saved.uuid.is_some_and(|uuid| orb_uuids.insert(uuid))
            {
                found = Some(entry.clone());
                break;
            }
        }
        checked_orbs.push(found.context("ticked experience orb was not retained")?);
    }
    let chunk = reader
        .read_chunk(mined.x.div_euclid(16), mined.z.div_euclid(16))?
        .context("mined block chunk is missing")?;
    verify_mined_data_with_java(&game, &chunk, mined, &checked_items, &checked_orbs, &player)?;
    drop(reader);
    let crate::PreparedWorld::Play(reopened) = crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 2,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock.clone()),
    )?
    else {
        anyhow::bail!("saved world did not reopen for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *reopened;
    #[cfg(debug_assertions)]
    if random_ticks {
        session.debug_seed_random_ticks(42, 1234);
    }
    let mut runtime = holder_runtime.context("reopened holder runtime is missing")?;
    // Initial saved entity sidecars become live during the first session tick.
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    let reopened = session.snapshot();
    for index in 0..36 {
        let slot = PlayerSlot::Storage(index);
        assert_eq!(reopened.inventory.slot(slot), expected.inventory.slot(slot));
    }
    assert_eq!(reopened.experience, expected.experience);
    let mut unmatched: Vec<_> = reopened.experience_orbs.iter().collect();
    for orb in expected.experience_orbs.iter() {
        let index = unmatched
            .iter()
            .position(|saved| saved.position == orb.position && saved.value == orb.value)
            .context("ticked experience orb was not restored to the session")?;
        unmatched.swap_remove(index);
    }
    ensure!(unmatched.is_empty(), "unexpected restored experience orb");
    // A visual tick counter starts again on load; the saved lifetime is a
    // separate field and must still be present in the live entity's draft.
    for entry in &checked_orbs {
        let saved = native_session::saved_orb::read(entry)?.context("saved orb missing")?;
        let uuid = saved.uuid.context("saved orb UUID missing")?;
        let draft = session
            .draft_saved_orb_entity(uuid)?
            .context("restored orb draft missing")?;
        let restored = native_session::saved_orb::read(&draft.document().value)?
            .context("restored orb draft invalid")?;
        assert_eq!(
            (
                restored.uuid,
                restored.position,
                restored.velocity,
                restored.age,
                restored.value,
                restored.count
            ),
            (
                saved.uuid,
                saved.position,
                saved.velocity,
                saved.age,
                saved.value,
                saved.count
            )
        );
        assert_eq!(
            (
                restored.on_ground,
                restored.no_gravity,
                restored.health,
                restored.fire_ticks,
                restored.invulnerable,
                restored.invulnerable_time
            ),
            (
                saved.on_ground,
                saved.no_gravity,
                saved.health,
                saved.fire_ticks,
                saved.invulnerable,
                saved.invulnerable_time
            )
        );
    }
    let mut unmatched: Vec<_> = reopened
        .dropped_items
        .iter()
        .filter(|item| item.stack.id() == "minecraft:diamond")
        .collect();
    for item in expected
        .dropped_items
        .iter()
        .filter(|item| item.stack.id() == "minecraft:diamond")
    {
        let index = unmatched
            .iter()
            .position(|saved| saved.position == item.position && saved.stack == item.stack)
            .context("mined diamond was not restored to the session")?;
        unmatched.swap_remove(index);
    }
    ensure!(unmatched.is_empty(), "unexpected restored diamond item");

    // Resume the restored world until its holder really ticks entities, then
    // walk to the mined drops and persist the resulting pickup and XP changes.
    let saved_items: Vec<_> = checked_items
        .iter()
        .map(|entry| native_session::saved_item::read(entry)?.context("saved item missing"))
        .collect::<Result<_>>()?;
    let saved_orbs: Vec<_> = checked_orbs
        .iter()
        .map(|entry| native_session::saved_orb::read(entry)?.context("saved orb missing"))
        .collect::<Result<_>>()?;
    let item_uuids: BTreeSet<_> = saved_items
        .iter()
        .map(|item| item.uuid.context("saved item UUID missing"))
        .collect::<Result<_>>()?;
    let orb_uuids: BTreeSet<_> = saved_orbs
        .iter()
        .map(|orb| orb.uuid.context("saved orb UUID missing"))
        .collect::<Result<_>>()?;
    let diamond_count = |snapshot: &native_session::WorldSnapshot| -> u32 {
        (0..36)
            .filter_map(|index| snapshot.inventory.slot(PlayerSlot::Storage(index)))
            .filter(|stack| stack.id() == "minecraft:diamond")
            .map(|stack| stack.count())
            .sum()
    };
    let expected_diamonds = diamond_count(&reopened)
        + saved_items
            .iter()
            .map(|item| item.stack.count())
            .sum::<u32>();
    let expected_experience = reopened.experience.total
        + saved_orbs
            .iter()
            .map(|orb| orb.value * orb.count)
            .sum::<i32>();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        if runtime.generation_parts().1.entity_state(center)? == TickingFutureState::Available {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "reopened entity holder did not become available"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..200 {
        let current = session.snapshot();
        if diamond_count(&current) == expected_diamonds
            && current.experience.total == expected_experience
        {
            break;
        }
        let target = if diamond_count(&current) < expected_diamonds {
            current
                .dropped_items
                .iter()
                .find(|item| item.stack.id() == "minecraft:diamond")
                .map(|item| item.position)
        } else {
            current.experience_orbs.first().map(|orb| orb.position)
        }
        .context("pickup target disappeared before its value reached the player")?;
        let position = current.origin.as_dvec3() + current.player.position.as_dvec3();
        let delta = target - position;
        let distance = (delta.x * delta.x + delta.z * delta.z).sqrt();
        session.submit_command(PlayerCommand::Look {
            yaw: (delta.x as f32).atan2(-(delta.z as f32)) - current.player.yaw,
            pitch: 0.0,
        });
        session.submit_command(PlayerCommand::Move {
            forward: if distance > 0.6 { 1.0 } else { 0.0 },
            strafe: 0.0,
            jump: delta.y > 1.0,
        });
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    }
    session.submit_command(PlayerCommand::Move {
        forward: 0.0,
        strafe: 0.0,
        jump: false,
    });
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    let current = session.snapshot();
    ensure!(
        diamond_count(&current) == expected_diamonds,
        "diamond pickup did not complete: player {:?}, drops {:?}",
        current.player,
        current.dropped_items
    );
    ensure!(
        current.experience.total == expected_experience,
        "experience pickup did not complete: player {:?}, orbs {:?}",
        current.player,
        current.experience_orbs
    );
    ensure!(
        current.experience_orbs.is_empty(),
        "collected orbs remain live"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut next_tick = Instant::now() + Duration::from_millis(50);
    while !session.required_shape_update_chunks().is_empty() {
        ensure!(
            Instant::now() < deadline,
            "pickup shape updates did not settle: {:?}",
            session.required_shape_update_chunks()
        );
        runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        if Instant::now() >= next_tick {
            advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
            next_tick += Duration::from_millis(50);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "reopened holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let collected = session.snapshot();
    drop(runtime);
    drop(streamer);
    save_private_play_session(&path, &lock, session, &mut resources, &collected, |_| {
        anyhow::bail!("unexpected POI change")
    })?;

    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    let player = reader
        .read_player()?
        .context("saved pickup player missing")?;
    let inventory = native_session::player_data::read_saved_player(&player)?;
    for index in 0..36 {
        let slot = PlayerSlot::Storage(index);
        assert_eq!(inventory.slot(slot), collected.inventory.slot(slot));
    }
    assert_eq!(
        native_session::player_data::read_saved_experience(&player),
        collected.experience
    );
    for position in reader.saved_chunk_positions(RegionStore::Entities)? {
        if let Some(chunk) = reader.read_entity_chunk(position.x, position.z)? {
            for entity in chunk.entities() {
                if let Some(item) = native_session::saved_item::read(entity)? {
                    ensure!(
                        !item.uuid.is_some_and(|uuid| item_uuids.contains(&uuid)),
                        "collected item was saved again"
                    );
                }
                if let Some(orb) = native_session::saved_orb::read(entity)? {
                    ensure!(
                        !orb.uuid.is_some_and(|uuid| orb_uuids.contains(&uuid)),
                        "collected orb was saved again"
                    );
                }
            }
        }
    }
    let chunk = reader
        .read_chunk(mined.x.div_euclid(16), mined.z.div_euclid(16))?
        .context("mined block chunk missing after pickup")?;
    verify_mined_data_with_java(&game, &chunk, mined, &checked_items, &checked_orbs, &player)?;
    drop(reader);
    let crate::PreparedWorld::Play(reopened) = crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 2,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock.clone()),
    )?
    else {
        anyhow::bail!("pickup world did not reopen for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        holder_runtime,
        ..
    } = *reopened;
    #[cfg(debug_assertions)]
    if random_ticks {
        session.debug_seed_random_ticks(42, 1234);
    }
    let mut runtime = holder_runtime.context("pickup holder runtime missing")?;
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    let reopened = session.snapshot();
    assert_eq!(diamond_count(&reopened), expected_diamonds);
    assert_eq!(reopened.experience, collected.experience);
    ensure!(
        reopened.experience_orbs.is_empty(),
        "collected orbs were restored"
    );
    ensure!(
        reopened
            .dropped_items
            .iter()
            .all(|item| item.stack.id() != "minecraft:diamond"),
        "collected diamond was restored"
    );

    let position = (reopened.origin.as_vec3() + reopened.player.position)
        .floor()
        .as_ivec3();
    let center = ChunkPos {
        x: position.x.div_euclid(16),
        z: position.z.div_euclid(16),
    };
    let deadline = Instant::now() + Duration::from_secs(90);
    while runtime.generation_parts().1.entity_state(center)? != TickingFutureState::Available {
        ensure!(
            Instant::now() < deadline,
            "landing entity holder did not become available"
        );
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        std::thread::sleep(Duration::from_millis(5));
    }

    // Make a persistent terrain edit, then drop the collected diamond and
    // wait for it to land before saving in the same play session.
    let mined_ground = mine_survival_ground(&mut runtime, &mut session, &mut streamer)?;
    ensure!(
        session
            .snapshot()
            .world
            .loaded()
            .context("loaded world missing")?
            .block_edits()
            .any(|edit| edit.position == mined_ground),
        "mined ground is not a pending block edit"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut next_tick = Instant::now() + Duration::from_millis(50);
    while !session.required_shape_update_chunks().is_empty() {
        ensure!(
            Instant::now() < deadline,
            "ground shape updates did not settle"
        );
        runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        if Instant::now() >= next_tick {
            advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
            next_tick += Duration::from_millis(50);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "ground holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let before_drop = session.snapshot();
    let diamond_slot = (0..9)
        .find(|&index| {
            before_drop
                .inventory
                .slot(PlayerSlot::Storage(index))
                .is_some_and(|stack| stack.id() == "minecraft:diamond")
        })
        .context("collected diamond is not in the hotbar")?;
    session.submit_command(PlayerCommand::SelectSlot(diamond_slot));
    session.submit_command(PlayerCommand::Look {
        yaw: 0.0,
        pitch: -before_drop.player.pitch,
    });
    session.submit_command(PlayerCommand::DropSelected { all: false });
    let mut descending = false;
    let mut landed = false;
    let mut motion = Vec::new();
    for _ in 0..35 {
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        let snapshot = session.snapshot();
        let item = snapshot
            .dropped_items
            .iter()
            .find(|item| item.stack.id() == "minecraft:diamond")
            .context("dropped diamond disappeared before landing")?;
        let vertical_motion = item.position.y - item.previous_position.y;
        motion.push((item.age, item.position, vertical_motion));
        if descending && vertical_motion >= -1e-9 {
            landed = true;
            break;
        }
        descending |= vertical_motion < -1e-9;
    }
    ensure!(
        landed,
        "dropped diamond did not land while terrain was edited: {motion:?}"
    );
    let landed_snapshot = session.snapshot();
    let diamond = landed_snapshot
        .dropped_items
        .iter()
        .find(|item| item.stack.id() == "minecraft:diamond")
        .context("landed diamond missing")?
        .clone();
    drop(runtime);
    drop(streamer);
    save_private_play_session(
        &path,
        &lock,
        session,
        &mut resources,
        &landed_snapshot,
        |_| anyhow::bail!("unexpected POI change"),
    )?;

    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    let player = reader
        .read_player()?
        .context("saved landing player missing")?;
    let inventory = native_session::player_data::read_saved_player(&player)?;
    for index in 0..36 {
        let slot = PlayerSlot::Storage(index);
        assert_eq!(inventory.slot(slot), landed_snapshot.inventory.slot(slot));
    }
    let at = diamond.position.floor().as_ivec3();
    let entities = reader
        .read_entity_chunk(at.x.div_euclid(16), at.z.div_euclid(16))?
        .context("landed item entity chunk missing")?;
    let saved_diamond = entities
        .entities()
        .iter()
        .find_map(|entry| match native_session::saved_item::read(entry) {
            Ok(Some(saved))
                if saved.position == diamond.position && saved.stack == diamond.stack =>
            {
                Some(Ok(entry.clone()))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .transpose()?
        .context("landed diamond was not saved")?;
    ensure!(
        native_session::saved_item::read(&saved_diamond)?
            .context("saved diamond is invalid")?
            .on_ground,
        "saved diamond was not on the ground"
    );
    let chunk = reader
        .read_chunk(mined_ground.x.div_euclid(16), mined_ground.z.div_euclid(16))?
        .context("mined ground chunk missing")?;
    verify_mined_data_with_java(&game, &chunk, mined_ground, &[saved_diamond], &[], &player)?;
    drop(reader);
    let crate::PreparedWorld::Play(reopened) = crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 2,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock),
    )?
    else {
        anyhow::bail!("landed-item world did not reopen for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        holder_runtime,
        ..
    } = *reopened;
    #[cfg(debug_assertions)]
    if random_ticks {
        session.debug_seed_random_ticks(42, 1234);
    }
    let mut runtime = holder_runtime.context("landed-item holder runtime missing")?;
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    let reopened = session.snapshot();
    ensure!(
        reopened
            .world
            .loaded()
            .and_then(|world| world.block(mined_ground.x, mined_ground.y, mined_ground.z))
            .is_some_and(|state| state.name == "minecraft:air"),
        "mined ground was not restored"
    );
    ensure!(
        reopened
            .dropped_items
            .iter()
            .any(|item| { item.position == diamond.position && item.stack == diamond.stack }),
        "landed diamond was not restored"
    );
    for index in 0..36 {
        let slot = PlayerSlot::Storage(index);
        assert_eq!(
            reopened.inventory.slot(slot),
            landed_snapshot.inventory.slot(slot)
        );
    }
    assert_eq!(
        private_world_files(&fixture)?,
        original,
        "source fixture was changed"
    );
    Ok(())
}

fn resolve_saved_play_state(
    registry: &native_resources::block_registry::GeneratedBlockRegistry,
    saved: &native_persistence::palette::BlockState,
) -> Result<BlockState> {
    let name = String::from_utf16(&saved.name.0)?;
    let mut supplied = std::collections::BTreeMap::new();
    for (key, value) in &saved.properties {
        ensure!(
            supplied
                .insert(String::from_utf16(&key.0)?, String::from_utf16(&value.0)?)
                .is_none(),
            "duplicate block property"
        );
    }
    let (name, properties) =
        registry.resolve(&serde_json::json!({"id": name, "properties": supplied}))?;
    ensure!(
        supplied
            .iter()
            .all(|(key, value)| properties.get(key) == Some(value)),
        "unsupported block property"
    );
    Ok(BlockState { name, properties })
}

/// Drive the client's prepared save adapter, retaining the frozen session
/// until a background write has either completed or failed.
fn save_prepared_private_session(
    context: &crate::world_save::WorldSaveContext,
    session: native_session::loaded::LoadedSession,
) -> Result<native_persistence::save::WorldSaveResult> {
    use crate::play_save::{PlaySave, PlaySavePoll};

    let mut flow = PlaySave::start(context, session, 1).map_err(|error| error.into_parts().1)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut timed_out = false;
    let saved = loop {
        match flow.poll() {
            PlaySavePoll::Pending(next) => {
                if let Some(error) = next.recovery_error() {
                    anyhow::bail!("save recovery was blocked: {error}");
                }
                flow = next;
            }
            PlaySavePoll::Saved(Some(saved)) => break saved,
            PlaySavePoll::Saved(None) => anyhow::bail!("save committed during recovery"),
            PlaySavePoll::Failed { error, .. } => anyhow::bail!("save failed: {error}"),
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            flow.cancel();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(!timed_out, "save exceeded its deadline");
    ensure!(saved.backup_directory.is_dir(), "save backup is missing");
    Ok(saved)
}

/// Freeze a private play session and write only changes whose captured source
/// and canonical block states are still known. Used for repeated save cycles.
fn save_private_play_session(
    path: &std::path::Path,
    lock: &native_persistence::save::WorldSessionGuard,
    session: native_session::loaded::LoadedSession,
    resources: &mut native_resources::packs::ResourceStack,
    expected: &native_session::WorldSnapshot,
    validate_poi_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()> + Send + 'static,
) -> Result<()> {
    let frozen = session
        .freeze_partial_save()
        .map_err(|error| error.into_parts().1)?;
    let block_ids = resources.vanilla_block_ids()?;
    let tags = native_resources::heightmap_tags::HeightmapTags::load(resources, &block_ids)?;
    let registry = std::sync::Arc::new(resources.vanilla_generated_block_registry()?);
    let planning_registry = std::sync::Arc::clone(&registry);
    let edits = std::sync::Arc::new(std::sync::Mutex::new(
        expected
            .world
            .loaded()
            .context("loaded world missing")?
            .block_edits()
            .map(|edit| (edit.position, edit.clone()))
            .collect::<std::collections::BTreeMap<_, _>>(),
    ));
    let worker_edits = std::sync::Arc::clone(&edits);
    let mut flow = native_session::save_flow::PartialSaveFlow::start(
        frozen,
        path.to_path_buf(),
        DimensionId::parse("overworld")?,
        lock.clone(),
        move |session, sources| {
            let resolve = |saved: &native_persistence::palette::BlockState| {
                resolve_saved_play_state(&planning_registry, saved)
            };
            session.draft_captured_partial_save(
                sources,
                &tags,
                |saved| {
                    let state = resolve(saved)?;
                    Ok((
                        matches!(
                            state.name.as_str(),
                            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                        ),
                        FluidState::from_block(&state)
                            .map_err(anyhow::Error::msg)?
                            .is_some(),
                    ))
                },
                &resolve,
                |state| {
                    ensure!(
                        planning_registry.is_canonical_state(&state.name, &state.properties),
                        "unsupported block state"
                    );
                    Ok(())
                },
                validate_poi_type,
                1,
            )
        },
        move |dimension, change| {
            ensure!(
                *dimension == DimensionId::parse("overworld")?,
                "wrong dimension"
            );
            let position = BlockPosition {
                x: change.x,
                y: change.y,
                z: change.z,
            };
            let edit = worker_edits
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&position)
                .context("unexpected saved block edit")?;
            ensure!(
                edit.original.as_ref()
                    == Some(&resolve_saved_play_state(&registry, &change.expected)?),
                "original block changed"
            );
            ensure!(
                edit.replacement == resolve_saved_play_state(&registry, &change.replacement)?,
                "saved block changed"
            );
            Ok(())
        },
    )
    .map_err(|error| error.into_parts().1)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut timed_out = false;
    let (_frozen, written) = loop {
        use native_session::save_flow::{SaveFlowOutcome, SaveFlowPoll};
        match flow.poll() {
            SaveFlowPoll::Pending(next) => flow = next,
            SaveFlowPoll::Ready { frozen, result } => {
                let written = match result? {
                    SaveFlowOutcome::Saved(written) => written,
                    SaveFlowOutcome::Cancelled => anyhow::bail!("save flow was cancelled"),
                    SaveFlowOutcome::UnsettledLighting {
                        lighting,
                        missing_sky_chunks,
                        pending_block_regions,
                    } => anyhow::bail!(
                        "saved-world lighting needs data: {lighting:?}, {missing_sky_chunks:?}, {pending_block_regions:?}"
                    ),
                };
                ensure!(!timed_out, "save write exceeded its deadline");
                break (frozen, written);
            }
        }
        if !timed_out && Instant::now() >= deadline {
            timed_out = true;
            flow.cancel();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(written.backup_directory.exists(), "save backup is missing");
    ensure!(
        edits
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "saved plan omitted block edits"
    );
    Ok(())
}

/// Keep this private test world separate from the user's actual saves.
#[test]
#[ignore = "requires Minecraft 26.3, Java 25 and long-running world generation"]
fn generated_portal_world_preserves_remote_chunks_after_play_save() -> Result<()> {
    verify_generated_portal_play_save(0, false)
}

#[test]
#[ignore = "requires Minecraft 26.3, Java 25 and long-running world generation"]
fn generated_portal_world_saves_after_forty_ticks_without_random_ticks() -> Result<()> {
    verify_generated_portal_play_save(40, false)
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires Minecraft 26.3, Java 25 and long-running world generation"]
fn generated_portal_world_saves_after_forty_ticks_with_random_ticks() -> Result<()> {
    verify_generated_portal_play_save_inner(40, false, false, false, Some((42, 1234)))
}

#[test]
#[ignore = "requires Minecraft 26.3, Java 25 and long-running world generation"]
fn generated_portal_world_saves_after_survival_mining() -> Result<()> {
    verify_generated_portal_play_save_inner(40, false, false, true, None)
}

/// Reuse an already generated private fixture to diagnose the gameplay and
/// save path without regenerating distant chunks. Only its private copy is
/// opened for the session and written by the test.
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_portal_world_saves_after_forty_ticks() -> Result<()> {
    let (_copy, path) = private_play_save_copy()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 0,
        "test world must have random ticks disabled"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    let pending = ChunkPos { x: 28, z: 24 };
    let saved = native_persistence::world::ChunkPos {
        x: pending.x,
        z: pending.z,
    };
    let dimension = DimensionId::parse("overworld")?;
    let before = reader.read_area(saved, 0)?.materialize(&dimension)?;
    let before_region =
        std::fs::read(path.join("dimensions/minecraft/overworld/region/r.0.0.mca"))?;
    let before_blocks = before
        .saved_block_ticks
        .get(&pending)
        .cloned()
        .unwrap_or_default();
    let before_fluids = before
        .saved_fluid_ticks
        .get(&pending)
        .cloned()
        .unwrap_or_default();
    drop(reader);
    verify_portal_play_save(&path, &game, lock.clone(), 40)?;
    let mut reader = WorldReader::open_with_session(&path, dimension.clone(), lock)?;
    let after = reader.read_area(saved, 0)?.materialize(&dimension)?;
    let after_blocks = after
        .saved_block_ticks
        .get(&pending)
        .map_or(&[][..], Vec::as_slice);
    let after_fluids = after
        .saved_fluid_ticks
        .get(&pending)
        .map_or(&[][..], Vec::as_slice);
    ensure!(
        after_blocks.starts_with(&before_blocks),
        "pending saved block ticks changed"
    );
    ensure!(
        after_fluids.starts_with(&before_fluids),
        "pending saved fluid ticks changed"
    );
    ensure!(
        after_blocks.len() + after_fluids.len() > before_blocks.len() + before_fluids.len(),
        "pending chunk has no newly saved ticks"
    );
    let mut original_region_backed_up = false;
    for transaction in std::fs::read_dir(path.join(".minecraft-native-backups"))? {
        let transaction = transaction?;
        if !transaction.file_type()?.is_dir() {
            continue;
        }
        for group in std::fs::read_dir(transaction.path())? {
            let region = group?.path().join("r.0.0.mca");
            if region.is_file() && std::fs::read(region)? == before_region {
                original_region_backed_up = true;
            }
        }
    }
    ensure!(
        original_region_backed_up,
        "original terrain region was not backed up"
    );
    let chunk = reader
        .read_chunk(saved.x, saved.z)?
        .context("pending tick chunk is missing after save")?;
    verify_pending_tick_nbt_with_java(&game, &chunk, after_blocks, after_fluids)?;
    eprintln!(
        "pending chunk saved {} block and {} fluid ticks (previously {} and {})",
        after_blocks.len(),
        after_fluids.len(),
        before_blocks.len(),
        before_fluids.len()
    );
    Ok(())
}

/// Drive a real survival mining command before the private play-save round trip.
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_world_saves_after_survival_mining() -> Result<()> {
    let fixture = private_play_save_world()?;
    let original = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 0,
        "test world must have random ticks disabled"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let result =
        verify_portal_play_save_scenario(&path, &game, lock, 40, None, MiningScenario::Ground);
    assert_eq!(private_world_files(&fixture)?, original);
    result
}

/// Place and mine diamond ore in survival on a private generated-world copy,
/// then save the resulting item, experience orbs and damaged pickaxe.
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_world_saves_after_ore_mining() -> Result<()> {
    let fixture = private_play_save_world()?;
    let original = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    equip_private_ore_mining_fixture(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 0,
        "test world must have random ticks disabled"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let result =
        verify_portal_play_save_scenario(&path, &game, lock, 40, None, MiningScenario::PlacedOre);
    assert_eq!(private_world_files(&fixture)?, original);
    result
}

/// Add the two test items before opening the copied world; never touch the
/// source fixture or overwrite an occupied inventory slot.
fn equip_private_ore_mining_fixture(path: &std::path::Path) -> Result<()> {
    equip_private_items(
        path,
        &[(0, "minecraft:diamond_ore"), (1, "minecraft:iron_pickaxe")],
    )
}

/// Prepare only an independently copied world before its session is opened.
fn equip_private_items(path: &std::path::Path, items: &[(u8, &str)]) -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{self, Tag, TagType};
    use native_session::inventory::PlayerSlot;
    use std::io::Write;

    let files: Vec<_> = std::fs::read_dir(path.join("players/data"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|file| file.extension().is_some_and(|extension| extension == "dat"))
        .collect();
    ensure!(files.len() == 1, "expected one private test player");
    let mut player = nbt::read_gzip(std::fs::File::open(&files[0])?)?;
    let inventory = native_session::player_data::read_saved_player(&player)?;
    let mut slots = BTreeSet::new();
    for &(slot, _) in items {
        ensure!(
            slot < 36 && slots.insert(slot) && inventory.slot(PlayerSlot::Storage(slot)).is_none(),
            "test inventory slot {slot} is invalid, repeated or occupied"
        );
    }
    let Tag::Compound(fields) = &mut player.value else {
        anyhow::bail!("test player is not a compound");
    };
    if !fields.iter().any(|(key, _)| key.matches("Inventory")) {
        fields.push((
            "Inventory".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: Vec::new(),
            },
        ));
    }
    let (
        _,
        Tag::List {
            element_type,
            values,
        },
    ) = fields
        .iter_mut()
        .find(|(key, _)| key.matches("Inventory"))
        .context("test inventory is missing")?
    else {
        anyhow::bail!("test inventory is not a list");
    };
    ensure!(
        *element_type == TagType::Compound || values.is_empty(),
        "invalid test inventory"
    );
    *element_type = TagType::Compound;
    for &(slot, id) in items {
        values.push(Tag::Compound(vec![
            ("Slot".into(), Tag::Byte(i8::try_from(slot)?)),
            ("id".into(), Tag::String(id.into())),
            ("count".into(), Tag::Int(1)),
        ]));
    }
    if let Some((_, selected)) = fields
        .iter_mut()
        .find(|(key, _)| key.matches("SelectedItemSlot"))
    {
        *selected = Tag::Int(0);
    }
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&player)?)?;
    std::fs::write(&files[0], compressed.finish()?)?;
    Ok(())
}

/// Exercise placement, POI reconciliation and transactional save on a private
/// copy. The caller can then let Java inspect and rewrite that copy.
pub(crate) fn play_and_save_lodestone(
    path: &std::path::Path,
    game: &std::path::Path,
) -> Result<(glam::IVec3, u64)> {
    let fixture = private_play_save_world()?;
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let copy = std::fs::canonicalize(path)?;
    ensure!(
        copy != fixture && copy != root && copy.starts_with(&root),
        "POI test must modify a private fixture copy"
    );
    equip_private_items(path, &[(0, "minecraft:lodestone")])?;
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(path, dimension.clone())?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    let crate::PreparedWorld::Play(prepared) = crate::prepare_world_with_session(
        path,
        game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 1,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock.clone()),
    )?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let mut runtime = holder_runtime.context("saved holder runtime was not installed")?;
    for _ in 0..20 {
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    }
    let target = place_survival_block(
        &mut runtime,
        &mut session,
        &mut streamer,
        "minecraft:lodestone",
        None,
    )?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !session.required_shape_update_chunks().is_empty() {
        for pos in session.required_shape_update_chunks() {
            if !session.has_resident_or_parked_chunk(pos) {
                ensure!(
                    reader
                        .read_chunk(pos.x, pos.z)?
                        .is_some_and(|chunk| chunk.is_full()),
                    "required shape dependency is not generated: {pos:?}"
                );
            }
        }
        ensure!(Instant::now() < deadline, "shape updates did not settle");
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "saved holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let snapshot = session.snapshot();
    drop(runtime);
    drop(streamer);
    drop(reader);
    let context = crate::world_save::WorldSaveContext::prepare(
        path.to_path_buf(),
        dimension.clone(),
        lock.clone(),
        &session,
        &mut resources,
    )?;
    save_prepared_private_session(&context, session)?;
    let mut reader = WorldReader::open_with_session(path, dimension, lock)?;
    let chunk = reader
        .read_chunk(target.x.div_euclid(16), target.z.div_euclid(16))?
        .context("saved lodestone terrain is missing")?;
    ensure!(
        chunk
            .block(target.x, target.y, target.z)
            .is_some_and(|state| state.name.matches("minecraft:lodestone")),
        "saved lodestone is missing"
    );
    let poi = reader
        .read_poi_chunk(target.x.div_euclid(16), target.z.div_euclid(16))?
        .context("saved lodestone POI chunk is missing")?;
    let section = poi
        .sections
        .get(&target.y.div_euclid(16))
        .context("lodestone POI section is missing")?;
    ensure!(section.valid, "lodestone POI section is invalid");
    ensure!(
        section.records.iter().any(|record| {
            record.position == target.to_array()
                && record.type_id.matches("minecraft:lodestone")
                && record.free_tickets == 0
        }),
        "saved lodestone POI record is missing"
    );
    Ok((target, snapshot.tick))
}

/// Run the same play/save path with the vanilla random-tick speed. The game
/// rule is changed only in a private copy, before the world lock is acquired.
#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_portal_world_saves_with_default_random_ticks() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    enable_default_random_ticks(&path)?;

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 3,
        "wrong test speed"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let result = verify_portal_play_save_with_random_seed(&path, &game, lock, 40, Some((42, 1234)));
    assert_eq!(private_world_files(&fixture)?, fixture_before);
    result
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_portal_world_saves_with_varied_random_ticks() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    for (seeds, ticks) in [
        ((0, 0), 100),
        ((1, 1), 100),
        ((-1, -1), 100),
        ((42, 1234), 1_000),
    ] {
        let (_copy, path) = private_play_save_copy()?;
        enable_default_random_ticks(&path)?;
        let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
        ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
        let lock = reader
            .session_guard()
            .context("test world session lock is missing")?;
        drop(reader);
        let result =
            verify_portal_play_save_with_random_seed(&path, &game, lock, ticks, Some(seeds));
        assert_eq!(private_world_files(&fixture)?, fixture_before);
        result.with_context(|| format!("random tick seeds {seeds:?} after {ticks} ticks"))?;
    }
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_world_blocks_save_after_enabled_mob_spawn_tick() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy_with_original_rules()?;
    let copy_before = private_world_files(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.spawn_mobs,
        "mob spawning must be enabled"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let crate::PreparedWorld::Play(prepared) = crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        crate::ViewOptions {
            dimension: None,
            chunk: None,
            radius: 1,
            smoke_test: false,
            block_report: None,
            play: true,
            video: crate::menu_settings::VideoSettings::default(),
        },
        None,
        Some(lock.clone()),
    )? else {
        anyhow::bail!("generated world did not open for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let mut runtime = holder_runtime.context("saved holder runtime was not installed")?;
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    drop(runtime);
    drop(streamer);
    let failure = match session.freeze_partial_save() {
        Ok(_) => anyhow::bail!("save accepted unmodeled natural mob spawning"),
        Err(failure) => failure,
    };
    let (session, error) = failure.into_parts();
    ensure!(
        format!("{error:#}").contains("natural mob spawning"),
        "unexpected freeze failure: {error:#}"
    );
    drop(session);
    drop(lock);
    assert_eq!(private_world_files(&path)?, copy_before);
    assert_eq!(private_world_files(&fixture)?, fixture_before);
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_world_saves_with_mob_spawning_disabled() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    enable_default_random_ticks(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let rules = reader.fluid_game_rules()?;
    ensure!(
        !rules.spawn_mobs && rules.random_tick_speed == 3,
        "wrong test rules"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let result = verify_portal_play_save_with_random_seed(&path, &game, lock, 40, Some((42, 1234)));
    assert_eq!(private_world_files(&fixture)?, fixture_before);
    result
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn existing_generated_world_saves_during_rain() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    enable_default_random_ticks(&path)?;
    set_private_rain(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(reader.weather_data()?.raining, "test world must be raining");
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let result = verify_portal_play_save_with_random_seed(
        &path,
        &game,
        lock.clone(),
        40,
        Some((42, 1234)),
    );
    assert_eq!(private_world_files(&fixture)?, fixture_before);
    result?;
    let reader = WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock)?;
    let weather = reader.weather_data()?;
    ensure!(
        weather.raining && weather.rain_time > 0,
        "rain was not preserved"
    );
    Ok(())
}

/// Change weather only in a private fixture copy before acquiring its lock.
#[cfg(debug_assertions)]
fn set_private_rain(path: &std::path::Path) -> Result<()> {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use native_persistence::{nbt, world::SavedWeather};

    let fixture = private_play_save_world()?;
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let copy = std::fs::canonicalize(path)?;
    ensure!(
        copy != fixture && copy != root && copy.starts_with(&root),
        "weather test requires a private copy"
    );
    let weather_path = copy.join("data/minecraft/weather.dat");
    let source = if weather_path.is_file() {
        Some(nbt::read_gzip(std::fs::File::open(&weather_path)?)?)
    } else {
        None
    };
    let weather = SavedWeather {
        clear_weather_time: 0,
        rain_time: 2_000,
        thunder_time: 2_000,
        raining: true,
        thundering: false,
    };
    let document = WorldReader::update_weather_document(source.as_ref(), weather)?;
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&document)?)?;
    std::fs::create_dir_all(weather_path.parent().context("weather directory missing")?)?;
    std::fs::write(weather_path, compressed.finish()?)?;
    Ok(())
}

/// Change only the copied fixture, before acquiring its session lock.
#[cfg(debug_assertions)]
pub(crate) fn enable_default_random_ticks(path: &std::path::Path) -> Result<()> {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{self, Tag};

    let rules_path = path.join("data/minecraft/game_rules.dat");
    let mut rules = nbt::read_gzip(std::fs::File::open(&rules_path)?)?;
    let Tag::Compound(root) = &mut rules.value else {
        anyhow::bail!("game rules root is not a compound")
    };
    let data = root
        .iter_mut()
        .find(|(name, _)| name.matches("data"))
        .context("game rules data missing")?;
    let Tag::Compound(entries) = &mut data.1 else {
        anyhow::bail!("game rules data is not a compound")
    };
    ensure!(
        entries
            .iter()
            .filter(|(name, _)| name.matches("minecraft:random_tick_speed"))
            .count()
            == 1,
        "expected one random tick speed"
    );
    let speed = entries
        .iter_mut()
        .find(|(name, _)| name.matches("minecraft:random_tick_speed"))
        .unwrap();
    ensure!(matches!(speed.1, Tag::Int(0)), "unexpected fixture speed");
    speed.1 = Tag::Int(3);
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&rules)?)?;
    std::fs::write(&rules_path, compressed.finish()?)?;
    Ok(())
}

/// Change only the copied fixture, before acquiring its session lock.
fn disable_mob_spawning(path: &std::path::Path) -> Result<()> {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{self, Tag};

    let rules_path = path.join("data/minecraft/game_rules.dat");
    let mut rules = nbt::read_gzip(std::fs::File::open(&rules_path)?)?;
    let Tag::Compound(root) = &mut rules.value else {
        anyhow::bail!("game rules root is not a compound")
    };
    let data = root
        .iter_mut()
        .find(|(name, _)| name.matches("data"))
        .context("game rules data missing")?;
    let Tag::Compound(entries) = &mut data.1 else {
        anyhow::bail!("game rules data is not a compound")
    };
    let count = entries
        .iter()
        .filter(|(name, _)| name.matches("minecraft:spawn_mobs"))
        .count();
    ensure!(count <= 1, "duplicate mob spawning rule");
    if let Some((_, value)) = entries
        .iter_mut()
        .find(|(name, _)| name.matches("minecraft:spawn_mobs"))
    {
        ensure!(matches!(value, Tag::Byte(0 | 1)), "invalid mob spawning rule");
        *value = Tag::Byte(0);
    } else {
        entries.push(("minecraft:spawn_mobs".into(), Tag::Byte(0)));
    }
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&rules)?)?;
    std::fs::write(&rules_path, compressed.finish()?)?;
    Ok(())
}

/// The Java oracle only writes temporary NBT, never the user's world.
fn verify_pending_tick_nbt_with_java(
    game: &std::path::Path,
    chunk: &native_persistence::world::LoadedChunk,
    expected_blocks: &[native_world::loaded::SavedBlockTick],
    expected_fluids: &[native_world::loaded::SavedFluidTick],
) -> Result<()> {
    use native_persistence::{
        nbt,
        world::{ChunkArea, LoadedChunk},
    };
    use std::{collections::BTreeMap, process::Command, sync::Arc};

    let temp = tempfile::tempdir()?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
    let source = temp.path().join("PendingSavedTickNbtOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/PendingSavedTickNbtOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java tick oracle failed to compile: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let input = temp.path().join("saved.nbt");
    let output = temp.path().join("java-roundtrip.nbt");
    std::fs::write(&input, nbt::write(&chunk.document)?)?;
    let result = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("PendingSavedTickNbtOracle")
        .arg(input)
        .arg(&output)
        .output()?;
    ensure!(
        result.status.success(),
        "Java tick oracle failed: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let report = format!("TICKS {} {}", expected_blocks.len(), expected_fluids.len());
    ensure!(
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .any(|line| line == report),
        "Java tick count differs (expected {report}): {}",
        String::from_utf8_lossy(&result.stdout)
    );
    let document = nbt::read(&std::fs::read(output)?)?;
    for field in ["xPos", "zPos", "Status", "PostProcessing"] {
        ensure!(
            document.value.get(field) == chunk.document.value.get(field),
            "Java round trip changed {field}"
        );
    }
    let pos = chunk.position;
    let area = ChunkArea {
        center: pos,
        radius: 0,
        chunks: BTreeMap::from([(
            pos,
            Arc::new(LoadedChunk {
                position: pos,
                data_version: chunk.data_version,
                status: chunk.status.clone(),
                document: Arc::new(document),
                sections: Vec::new(),
            }),
        )]),
        missing: vec![],
    };
    let roundtrip = area.materialize(&DimensionId::parse("overworld")?)?;
    let pos = ChunkPos { x: pos.x, z: pos.z };
    ensure!(
        roundtrip
            .saved_block_ticks
            .get(&pos)
            .map_or(&[][..], Vec::as_slice)
            == expected_blocks,
        "Java round trip changed block ticks"
    );
    ensure!(
        roundtrip
            .saved_fluid_ticks
            .get(&pos)
            .map_or(&[][..], Vec::as_slice)
            == expected_fluids,
        "Java round trip changed fluid ticks"
    );
    Ok(())
}

fn private_play_save_copy() -> Result<(tempfile::TempDir, PathBuf)> {
    let (copy, path) = private_play_save_copy_with_original_rules()?;
    // Partial-save fixtures do not model natural spawning. Preserve that
    // invariant in the private copy before any world session starts.
    disable_mob_spawning(&path)?;
    Ok((copy, path))
}

fn private_play_save_copy_with_original_rules() -> Result<(tempfile::TempDir, PathBuf)> {
    let fixture = private_play_save_world()?;
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let copy = tempfile::Builder::new()
        .prefix("played-save-copy-")
        .tempdir_in(root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    Ok((copy, path))
}

fn private_play_save_world() -> Result<PathBuf> {
    let path = std::env::var_os("RECRAFT_PLAY_SAVE_TEST_WORLD")
        .context("RECRAFT_PLAY_SAVE_TEST_WORLD is not set")?;
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let path = std::fs::canonicalize(path)?;
    ensure!(
        path != root && path.starts_with(&root),
        "test world is outside the private test directory"
    );
    Ok(path)
}

pub(crate) fn copy_private_world(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<()> {
    std::fs::create_dir(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_private_world(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        } else {
            anyhow::bail!("private test world contains an unsupported entry");
        }
    }
    Ok(())
}

/// Remove one terrain record from an already copied world for boundary tests.
fn omit_private_test_terrain_chunk(world: &std::path::Path, target: ChunkPos) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let path = world.join(format!(
        "dimensions/minecraft/overworld/region/r.{}.{}.mca",
        target.x.div_euclid(32),
        target.z.div_euclid(32)
    ));
    let mut region = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let index = target.x.rem_euclid(32) + 32 * target.z.rem_euclid(32);
    let offset = u64::try_from(index)? * 4;
    region.seek(SeekFrom::Start(offset))?;
    let mut location = [0; 4];
    region.read_exact(&mut location)?;
    ensure!(location != [0; 4], "test neighbor was already missing");
    region.seek(SeekFrom::Start(offset))?;
    region.write_all(&[0; 4])?;
    region.seek(SeekFrom::Start(4096 + offset))?;
    region.write_all(&[0; 4])?;
    Ok(())
}

#[test]
fn private_terrain_omission_preserves_the_source_and_other_records() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let source = parent.path().join("source");
    let directory = source.join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&directory)?;
    let source_region = directory.join("r.-1.1.mca");
    let mut bytes = vec![0; 12_288];
    let offset = (31 + 32 * 2) * 4;
    let neighbor = offset + 4;
    bytes[offset..offset + 4].copy_from_slice(&[0, 0, 2, 1]);
    bytes[4096 + offset..4100 + offset].copy_from_slice(&[1, 2, 3, 4]);
    bytes[neighbor..neighbor + 4].copy_from_slice(&[0, 0, 3, 1]);
    bytes[4096 + neighbor..4100 + neighbor].copy_from_slice(&[5, 6, 7, 8]);
    bytes[8192] = 42;
    std::fs::write(&source_region, &bytes)?;

    let copy = parent.path().join("copy");
    copy_private_world(&source, &copy)?;
    let target = ChunkPos { x: -1, z: 34 };
    omit_private_test_terrain_chunk(&copy, target)?;
    let copied_region = copy.join("dimensions/minecraft/overworld/region/r.-1.1.mca");
    assert_eq!(std::fs::read(&source_region)?, bytes);
    bytes[offset..offset + 4].fill(0);
    bytes[4096 + offset..4100 + offset].fill(0);
    assert_eq!(std::fs::read(&copied_region)?, bytes);
    assert!(omit_private_test_terrain_chunk(&copy, target).is_err());
    assert_eq!(std::fs::read(&copied_region)?, bytes);
    Ok(())
}

#[test]
fn private_world_copy_can_be_modified_without_changing_its_source() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let source = parent.path().join("source");
    let data = source.join("data").join("minecraft");
    std::fs::create_dir_all(&data)?;
    std::fs::write(source.join("level.dat"), b"original level")?;
    std::fs::write(data.join("game_rules.dat"), b"original rules")?;

    let destination = parent.path().join("copy");
    copy_private_world(&source, &destination)?;
    std::fs::write(destination.join("level.dat"), b"changed copy")?;
    std::fs::write(
        destination.join("data/minecraft/game_rules.dat"),
        b"changed rules",
    )?;

    assert_eq!(std::fs::read(source.join("level.dat"))?, b"original level");
    assert_eq!(
        std::fs::read(data.join("game_rules.dat"))?,
        b"original rules"
    );
    Ok(())
}

/// Capture persisted bytes, excluding the session lock that the reader owns.
fn private_world_files(
    root: &std::path::Path,
) -> Result<std::collections::BTreeMap<PathBuf, Vec<u8>>> {
    fn collect(
        root: &std::path::Path,
        directory: &std::path::Path,
        files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                collect(root, &path, files)?;
            } else if kind.is_file() {
                let relative = path.strip_prefix(root)?;
                if relative != std::path::Path::new("session.lock") {
                    files.insert(relative.to_path_buf(), std::fs::read(&path)?);
                }
            } else {
                anyhow::bail!("private test world contains an unsupported entry");
            }
        }
        Ok(())
    }
    let mut files = std::collections::BTreeMap::new();
    collect(root, root, &mut files)?;
    Ok(files)
}

#[test]
#[ignore = "requires a private generated 26.3 world"]
fn interrupted_save_keeps_session_until_packs_can_be_revalidated() -> Result<()> {
    use crate::play_save::{PlaySave, PlaySavePoll};

    let fixture = private_play_save_world()?;
    let original_fixture = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    let pack = path.join("datapacks/disabled-test.txt");
    std::fs::create_dir_all(pack.parent().unwrap())?;
    std::fs::write(&pack, b"original disabled pack")?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let reader = WorldReader::open_for_session(&path, dimension.clone())?;
    let lock = reader
        .session_guard()
        .context("test world lock is missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("test world did not open for play");
    };
    let crate::PreparedPlayWorld {
        session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let mut runtime = holder_runtime.context("saved holder runtime is missing")?;
    let context = crate::world_save::WorldSaveContext::prepare(
        path.clone(),
        dimension,
        lock,
        &session,
        &mut resources,
    )?;
    let snapshot = session.snapshot();
    let frozen = session
        .freeze_partial_save()
        .map_err(|error| error.into_parts().1)?;
    std::fs::write(&pack, b"changed disabled pack")?;
    let mut flow = PlaySave::recover_for_test(context.recovery_guard(), frozen, false);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match flow.poll() {
            PlaySavePoll::Pending(next) => {
                let blocked = next.recovery_error().is_some();
                flow = next;
                if blocked {
                    break;
                }
            }
            _ => anyhow::bail!("changed packs did not block recovery"),
        }
        ensure!(Instant::now() < deadline, "recovery timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::write(&pack, b"original disabled pack")?;
    flow = flow.retry_recovery();
    let mut session = loop {
        match flow.poll() {
            PlaySavePoll::Pending(next) => {
                ensure!(next.recovery_error().is_none(), "recovery remained blocked");
                flow = next;
            }
            PlaySavePoll::Failed { session, error } => {
                ensure!(error == "test write failure", "unexpected error: {error}");
                break session;
            }
            PlaySavePoll::Saved(_) => anyhow::bail!("failed write was reported as saved"),
        }
        ensure!(Instant::now() < deadline, "recovery retry timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(Arc::ptr_eq(&session.snapshot(), &snapshot));
    runtime.reopen_after_recovery(&session)?;
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "reopened holder runtime timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    assert!(session.snapshot().tick > snapshot.tick);
    let snapshot = session.snapshot();
    let mut flow = PlaySave::start(&context, session, 1).map_err(|error| error.into_parts().1)?;
    assert!(flow.cancel());
    let session = loop {
        match flow.poll() {
            PlaySavePoll::Pending(next) => flow = next,
            PlaySavePoll::Failed { session, .. } => {
                assert!(Arc::ptr_eq(&session.snapshot(), &snapshot));
                break session;
            }
            PlaySavePoll::Saved(_) => anyhow::bail!("cancelled save unexpectedly committed"),
        }
        ensure!(Instant::now() < deadline, "cancelled save timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let frozen = session
        .freeze_partial_save()
        .map_err(|error| error.into_parts().1)?;
    let mut flow = PlaySave::recover_for_test(context.recovery_guard(), frozen, true);
    for attempt in 0..2 {
        loop {
            match flow.poll() {
                PlaySavePoll::Pending(next) => {
                    let blocked = next.recovery_error().is_some();
                    flow = next;
                    if blocked {
                        break;
                    }
                }
                _ => anyhow::bail!("an unknown write outcome resumed or exited the session"),
            }
            ensure!(
                Instant::now() < deadline,
                "indeterminate recovery timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        ensure!(
            flow.recovery_error()
                .is_some_and(|error| error.contains("did not report")),
            "unexpected indeterminate recovery result"
        );
        if attempt == 0 {
            flow = flow.retry_recovery();
        }
    }
    assert!(flow.discard_blocked_recovery().is_ok());
    assert_eq!(private_world_files(&fixture)?, original_fixture);
    Ok(())
}

#[test]
#[ignore = "requires a private generated 26.3 world"]
fn shared_world_save_context_preserves_played_changes() -> Result<()> {
    let fixture = private_play_save_world()?;
    let original_fixture = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let reader = WorldReader::open_for_session(&path, dimension.clone())?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 0,
        "random ticks are enabled"
    );
    let lock = reader
        .session_guard()
        .context("test world lock is missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("test world did not open for play");
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let mut runtime = holder_runtime.context("saved holder runtime is missing")?;
    session.submit_command(PlayerCommand::Look {
        yaw: 0.25,
        pitch: -0.1,
    });
    session.submit_command(PlayerCommand::Move {
        forward: 1.0,
        strafe: 0.0,
        jump: false,
    });
    advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    session.submit_command(PlayerCommand::Move {
        forward: 0.0,
        strafe: 0.0,
        jump: false,
    });
    for _ in 0..40 {
        let next = Instant::now() + Duration::from_millis(50);
        while Instant::now() < next {
            runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
            std::thread::sleep(Duration::from_millis(2));
        }
        advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "saved holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let expected = session.snapshot();
    let edits: Vec<_> = expected
        .world
        .loaded()
        .context("loaded terrain missing")?
        .block_edits()
        .cloned()
        .collect();
    ensure!(
        !edits.is_empty(),
        "fixture produced no recorded block edits"
    );
    drop(runtime);
    drop(streamer);

    // Even an identical second capture is not the snapshot used by the live
    // session. Reject it before the frozen state or world can be changed.
    let copy_before_rejection = private_world_files(&path)?;
    let reader = WorldReader::open_with_session(&path, dimension.clone(), lock.clone())?;
    let other_packs = reader.capture_world_data_packs()?;
    let selection = other_packs.selection();
    let selection = native_resources::datapacks::DataPackSettings {
        enabled: selection.enabled.clone(),
        disabled: selection.disabled.clone(),
        enabled_features: selection.enabled_features.clone(),
    };
    let mut other_resources = native_resources::packs::ResourceStack::open(&game)?;
    other_resources
        .configure_snapshot_data(std::sync::Arc::clone(other_packs.packs()), &selection)?;
    let rejected = crate::world_save::WorldSaveContext::prepare(
        path.clone(),
        dimension.clone(),
        lock.clone(),
        &session,
        &mut other_resources,
    );
    ensure!(rejected.is_err(), "another data-pack capture was accepted");
    drop(reader);
    assert_eq!(private_world_files(&path)?, copy_before_rejection);

    let context = crate::world_save::WorldSaveContext::prepare(
        path.clone(),
        dimension.clone(),
        lock.clone(),
        &session,
        &mut resources,
    )?;
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(other) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("second test session did not open");
    };
    let crate::PreparedPlayWorld {
        session: other_session,
        streamer: other_streamer,
        holder_runtime: other_runtime,
        ..
    } = *other;
    drop(other_runtime);
    drop(other_streamer);
    let other_snapshot = other_session.snapshot();
    let (returned, error) = match crate::play_save::PlaySave::start(&context, other_session, 1) {
        Ok(_) => anyhow::bail!("save context accepted a different session snapshot"),
        Err(error) => error.into_parts(),
    };
    ensure!(
        format!("{error:#}").contains("data packs"),
        "unexpected rejection: {error:#}"
    );
    assert!(std::sync::Arc::ptr_eq(
        &returned.snapshot(),
        &other_snapshot
    ));
    drop(returned);
    save_prepared_private_session(&context, session)?;
    let mut reader = WorldReader::open_with_session(&path, dimension, lock)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let mut chunks = std::collections::BTreeMap::new();
    for edit in &edits {
        let pos = edit.position.chunk();
        if let std::collections::btree_map::Entry::Vacant(entry) = chunks.entry(pos) {
            entry.insert(
                reader
                    .read_chunk(pos.x, pos.z)?
                    .context("saved edited chunk missing")?,
            );
        }
        let saved = chunks[&pos]
            .block(edit.position.x, edit.position.y, edit.position.z)
            .context("saved block missing")?;
        ensure!(
            resolve_saved_play_state(&registry, saved)? == edit.replacement,
            "saved block differs at {:?}",
            edit.position
        );
    }
    verify_played_edits_with_java(&game, &chunks, &edits)?;
    ensure!(
        reader.game_time()? == expected.game_time as i64,
        "saved game time differs"
    );
    assert_eq!(private_world_files(&fixture)?, original_fixture);
    eprintln!("validated and reopened {} played block edits", edits.len());
    Ok(())
}

/// Compare every edited state and its containing chunk with Java's actual
/// 26.3 chunk codec. Inputs are temporary NBT copies, never the source world.
fn verify_played_edits_with_java(
    game: &std::path::Path,
    chunks: &std::collections::BTreeMap<ChunkPos, native_persistence::world::LoadedChunk>,
    edits: &[native_world::loaded::BlockEdit],
) -> Result<()> {
    use std::process::Command;

    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let source = temp.path().join("ResumedLightOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/ResumedLightOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java played-chunk oracle failed to compile: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let mut checked = 0;
    for (position, chunk) in chunks {
        let cases: Vec<_> = edits
            .iter()
            .filter(|edit| edit.position.chunk() == *position)
            .map(|edit| {
                serde_json::json!({
                    "x": edit.position.x, "y": edit.position.y, "z": edit.position.z,
                    "name": &edit.replacement.name, "properties": &edit.replacement.properties,
                })
            })
            .collect();
        ensure!(!cases.is_empty(), "edited chunk has no recorded edits");
        let chunk_file = temp
            .path()
            .join(format!("chunk-{}-{}.nbt", position.x, position.z));
        let cases_file = temp
            .path()
            .join(format!("edits-{}-{}.json", position.x, position.z));
        std::fs::write(
            &chunk_file,
            native_persistence::nbt::write(&chunk.document)?,
        )?;
        std::fs::write(&cases_file, serde_json::to_vec(&cases)?)?;
        let result = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("ResumedLightOracle")
            .arg(chunk_file)
            .args(["-64", "384", "status:full", "blocks"])
            .arg(cases_file)
            .output()?;
        ensure!(
            result.status.success(),
            "Java rejected played chunk {position:?}: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let stdout = std::str::from_utf8(&result.stdout)?;
        ensure!(
            stdout
                .lines()
                .any(|line| line == format!("VERIFIED_BLOCKS {}", cases.len())),
            "Java did not report every edited block at {position:?}: {stdout}"
        );
        checked += cases.len();
    }
    ensure!(
        checked == edits.len(),
        "some edited blocks were not checked by Java"
    );
    eprintln!(
        "Java 26.3 checked {checked} played block edits across {} chunks",
        chunks.len()
    );
    Ok(())
}

#[test]
#[ignore = "requires a private generated 26.3 test world and Java 25"]
fn saved_play_preserves_fixture_on_success_or_rejection() -> Result<()> {
    let fixture = private_play_save_world()?;
    let fixture_before = private_world_files(&fixture)?;
    let (_copy, path) = private_play_save_copy()?;
    let copy_before = private_world_files(&path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    ensure!(
        reader.fluid_game_rules()?.random_tick_speed == 0,
        "test world must have random ticks disabled"
    );
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);

    if let Err(error) = verify_portal_play_save(&path, &game, lock, 40) {
        let detail = format!("{error:#}");
        ensure!(
            detail.contains("saved chunk preparation could not be preserved")
                || detail.contains("saved postprocessing is still waiting for its holder")
                || detail.contains("saved chunk ticking callback has not completed"),
            "unexpected save rejection: {error:#}"
        );
        assert_eq!(private_world_files(&path)?, copy_before);
    }
    assert_eq!(private_world_files(&fixture)?, fixture_before);
    Ok(())
}

/// Add a synthetic biome-stage protochunk only to a private world copy, in an
/// otherwise empty region, so no user's saved chunk can be replaced by the test.
fn write_private_protochunk(world: &std::path::Path, position: ChunkPos) -> Result<PathBuf> {
    use std::io::Write;

    use flate2::{Compression, write::ZlibEncoder};
    use native_persistence::nbt::{self, NamedTag, Tag, TagType};

    ensure!(
        position.x.rem_euclid(32) == 0 && position.z.rem_euclid(32) == 0,
        "test protochunk must start a region"
    );
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("xPos".into(), Tag::Int(position.x)),
            ("zPos".into(), Tag::Int(position.z)),
            ("Status".into(), Tag::String("minecraft:biomes".into())),
            (
                "sections".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: (-4..20)
                        .map(|y| {
                            Tag::Compound(vec![
                                ("Y".into(), Tag::Byte(y)),
                                (
                                    "biomes".into(),
                                    Tag::Compound(vec![(
                                        "palette".into(),
                                        Tag::List {
                                            element_type: TagType::String,
                                            values: vec![Tag::String("minecraft:plains".into())],
                                        },
                                    )]),
                                ),
                            ])
                        })
                        .collect(),
                },
            ),
        ]),
    };
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&nbt::write(&document)?)?;
    let compressed = encoder.finish()?;
    let record_len = compressed.len() + 1;
    let sectors = (record_len + 4).div_ceil(4096);
    let sectors = u8::try_from(sectors).context("test protochunk is too large")?;
    let mut region = vec![0u8; 8192 + usize::from(sectors) * 4096];
    region[2] = 2;
    region[3] = sectors;
    region[8192..8196].copy_from_slice(&u32::try_from(record_len)?.to_be_bytes());
    region[8196] = 2;
    region[8197..8197 + compressed.len()].copy_from_slice(&compressed);
    let directory = world.join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!(
        "r.{}.{}.mca",
        position.x.div_euclid(32),
        position.z.div_euclid(32)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(&region)?;
    Ok(path)
}

/// Add an early saved chunk to a copied fixture without replacing its region.
fn append_private_structure_start(world: &std::path::Path, position: ChunkPos) -> Result<()> {
    use native_persistence::nbt::{NamedTag, Tag};

    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("xPos".into(), Tag::Int(position.x)),
            ("zPos".into(), Tag::Int(position.z)),
            (
                "Status".into(),
                Tag::String("minecraft:structure_starts".into()),
            ),
            (
                "structures".into(),
                Tag::Compound(vec![("starts".into(), Tag::Compound(vec![]))]),
            ),
            ("example:retain".into(), Tag::String("unchanged".into())),
        ]),
    };
    append_private_chunk(world, position, &document)
}

fn append_private_biome_stage(
    world: &std::path::Path,
    position: ChunkPos,
    include_biomes: bool,
) -> Result<()> {
    use native_persistence::nbt::{NamedTag, Tag, TagType};

    let mut fields = vec![
        ("DataVersion".into(), Tag::Int(5023)),
        ("xPos".into(), Tag::Int(position.x)),
        ("zPos".into(), Tag::Int(position.z)),
        (
            "Status".into(),
            Tag::String(if include_biomes {
                "minecraft:biomes".into()
            } else {
                "minecraft:structure_references".into()
            }),
        ),
        (
            "structures".into(),
            Tag::Compound(vec![
                ("starts".into(), Tag::Compound(vec![])),
                ("References".into(), Tag::Compound(vec![])),
            ]),
        ),
        ("example:retain".into(), Tag::String("unchanged".into())),
    ];
    if include_biomes {
        fields.push((
            "sections".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: (-4..20)
                    .map(|y| {
                        Tag::Compound(vec![
                            ("Y".into(), Tag::Byte(y)),
                            (
                                "biomes".into(),
                                Tag::Compound(vec![(
                                    "palette".into(),
                                    Tag::List {
                                        element_type: TagType::String,
                                        values: vec![Tag::String("minecraft:plains".into())],
                                    },
                                )]),
                            ),
                        ])
                    })
                    .collect(),
            },
        ));
    }
    append_private_chunk(
        world,
        position,
        &NamedTag {
            name: "".into(),
            value: Tag::Compound(fields),
        },
    )
}

/// Add a saved terrain-stage chunk with explicit air and biome palettes.
fn append_private_terrain_stage(world: &std::path::Path, position: ChunkPos) -> Result<()> {
    use native_persistence::nbt::{NamedTag, Tag, TagType};

    let palette = |name: &str| {
        Tag::Compound(vec![(
            "palette".into(),
            Tag::List {
                element_type: TagType::String,
                values: vec![Tag::String(name.into())],
            },
        )])
    };
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            ("xPos".into(), Tag::Int(position.x)),
            ("zPos".into(), Tag::Int(position.z)),
            ("Status".into(), Tag::String("minecraft:terrain".into())),
            (
                "structures".into(),
                Tag::Compound(vec![
                    ("starts".into(), Tag::Compound(vec![])),
                    ("References".into(), Tag::Compound(vec![])),
                ]),
            ),
            (
                "sections".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: (-4..20)
                        .map(|y| {
                            Tag::Compound(vec![
                                ("Y".into(), Tag::Byte(y)),
                                ("block_states".into(), palette("minecraft:air")),
                                ("biomes".into(), palette("minecraft:plains")),
                            ])
                        })
                        .collect(),
                },
            ),
            ("example:retain".into(), Tag::String("unchanged".into())),
        ]),
    };
    append_private_chunk(world, position, &document)
}

pub(crate) fn append_private_chunk(
    world: &std::path::Path,
    position: ChunkPos,
    document: &native_persistence::nbt::NamedTag,
) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};

    use flate2::{Compression, write::ZlibEncoder};
    use native_persistence::nbt;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&nbt::write(document)?)?;
    let compressed = encoder.finish()?;
    let length = compressed.len() + 1;
    let sectors = (length + 4).div_ceil(4096);
    let sectors = u8::try_from(sectors).context("test chunk is too large")?;
    let path = world.join(format!(
        "dimensions/minecraft/overworld/region/r.{}.{}.mca",
        position.x.div_euclid(32),
        position.z.div_euclid(32)
    ));
    let mut region = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let file_length = region.metadata()?.len();
    ensure!(
        file_length >= 8192 && file_length % 4096 == 0,
        "invalid test region"
    );
    let start = u32::try_from(file_length / 4096)?;
    ensure!(start <= 0x00ff_ffff, "test region is too large");
    let index = position.x.rem_euclid(32) + 32 * position.z.rem_euclid(32);
    let header_offset = u64::try_from(index)? * 4;
    region.seek(SeekFrom::Start(header_offset))?;
    let mut previous = [0; 4];
    region.read_exact(&mut previous)?;
    ensure!(previous == [0; 4], "test structure chunk already exists");
    let mut record = vec![0u8; usize::from(sectors) * 4096];
    record[..4].copy_from_slice(&u32::try_from(length)?.to_be_bytes());
    record[4] = 2;
    record[5..5 + compressed.len()].copy_from_slice(&compressed);
    region.seek(SeekFrom::End(0))?;
    region.write_all(&record)?;
    region.seek(SeekFrom::Start(header_offset))?;
    region.write_all(&((start << 8) | u32::from(sectors)).to_be_bytes())?;
    Ok(())
}

#[test]
fn private_structure_start_append_keeps_existing_region_chunks() -> Result<()> {
    use native_persistence::anvil::RegionReader;

    let directory = tempfile::tempdir()?;
    let original = ChunkPos { x: 0, z: 0 };
    let added = ChunkPos { x: 2, z: 20 };
    let path = write_private_protochunk(directory.path(), original)?;
    let before = RegionReader::open(&path)?
        .read_chunk(original.x, original.z)?
        .context("original private chunk missing")?;
    append_private_structure_start(directory.path(), added)?;
    let mut reader = RegionReader::open(&path)?;
    let after = reader
        .read_chunk(original.x, original.z)?
        .context("original chunk lost")?;
    assert_eq!(
        native_persistence::nbt::write(&before)?,
        native_persistence::nbt::write(&after)?
    );
    let chunk = reader
        .read_chunk(added.x, added.z)?
        .context("new test chunk missing")?;
    assert_eq!(
        chunk.value.get("xPos"),
        Some(&native_persistence::nbt::Tag::Int(added.x))
    );
    assert_eq!(
        chunk.value.get("zPos"),
        Some(&native_persistence::nbt::Tag::Int(added.z))
    );
    assert!(append_private_structure_start(directory.path(), added).is_err());
    Ok(())
}

#[test]
fn private_biome_protochunk_has_complete_saved_biomes() -> Result<()> {
    use native_persistence::{anvil::RegionReader, world::LoadedChunk};
    use std::sync::Arc;

    let directory = tempfile::tempdir()?;
    let position = ChunkPos { x: 0, z: 0 };
    let path = write_private_protochunk(directory.path(), position)?;
    let document = RegionReader::open(&path)?
        .read_chunk(position.x, position.z)?
        .context("test protochunk missing")?;
    let mut saved = LoadedChunk {
        position: native_persistence::world::ChunkPos { x: 0, z: 0 },
        data_version: 5023,
        status: Some("minecraft:biomes".into()),
        sections: native_persistence::palette::decode_sections(&document.value)?,
        document: Arc::new(document),
    };
    let restore = |saved: &LoadedChunk| {
        native_session::worldgen::QuartBiomeChunk::from_saved_chunk(saved, -1, -64, 384, |biome| {
            ensure!(
                biome.namespace == "minecraft" && biome.path == "plains",
                "unexpected test biome"
            );
            Ok(())
        })
    };
    assert!(!saved.is_full());
    assert_eq!(restore(&saved)?.values().len(), 1536);
    saved.sections.retain(|section| section.y != -4);
    let error = match restore(&saved) {
        Ok(_) => anyhow::bail!("a missing biome section was accepted"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("missing biome section -4"));
    Ok(())
}

#[test]
#[ignore = "requires a private generated 26.3 test world"]
fn existing_generated_world_uses_captured_data_packs() -> Result<()> {
    let path = private_play_save_world()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    let selection = reader.data_pack_settings()?;
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let snapshot = prepared
        .resources
        .data_pack_snapshot()
        .context("session pack snapshot missing")?;
    snapshot.verify()?;
    snapshot.verify_source(&path)?;
    let actual = prepared
        .resources
        .data_pack_snapshot_selection()
        .context("session pack selection missing")?;
    ensure!(
        actual.enabled == selection.enabled
            && actual.disabled == selection.disabled
            && actual.enabled_features == selection.enabled_features,
        "session pack selection changed"
    );
    Ok(())
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture with FULL ticking neighbors"]
fn generated_saved_ticking_worker_preserves_live_callback_and_handles_effects() -> Result<()> {
    use crate::saved_ticking_worker::{
        SavedTickingRequest, SavedTickingWorker, read_saved_full_area,
    };
    use native_session::{
        loaded::BuildBounds,
        ticking_preparation::{
            FullFuture, FullFutureId, FullFutureResult, TickingFutureState, TickingHolder,
            TickingHolderTransition, TickingPreparation, TickingPreparations, TickingRequestId,
            ticking_dependencies,
        },
        worldgen::GeneratedLavaRules,
    };
    use std::{cell::Cell, sync::Arc};

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-ticking-save-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(&path, dimension.clone())?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader.session_guard().context("test world lock missing")?;
    let center = ChunkPos { x: 20, z: 20 };
    let options = crate::ViewOptions {
        dimension: None,
        chunk: Some((center.x, center.z)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        streamer,
        ..
    } = *prepared;
    drop(streamer);
    let packs = resources
        .data_pack_snapshot()
        .context("session packs missing")?;
    let selection = resources
        .data_pack_snapshot_selection()
        .context("pack selection missing")?
        .clone();
    let rules = reader.fluid_game_rules()?;
    let make_request = || SavedTickingRequest {
        minecraft_dir: game.clone(),
        world_dir: path.clone(),
        world_session: lock.clone(),
        dimension: dimension.clone(),
        bounds: BuildBounds {
            min_y: -64,
            max_y: 320,
        },
        packs: Arc::clone(&packs),
        selection: selection.clone(),
        water_source_conversion: rules.water_source_conversion,
        lava_rules: GeneratedLavaRules {
            fast_lava: false,
            source_conversion: rules.lava_source_conversion,
        },
    };
    let dependencies = ticking_dependencies(center);
    let original = TickingPreparation::start(center, |position| {
        Some(FullFuture {
            id: FullFutureId(dependencies.iter().position(|&entry| entry == position)? as u64),
            result: Some(FullFutureResult::Full),
        })
    })?;
    let before = session.snapshot();
    let before_world = Arc::clone(before.world.loaded().context("live world missing")?);
    let before_chunk = reader
        .read_chunk(center.x, center.z)?
        .context("saved center missing")?;
    let before_nbt = native_persistence::nbt::fingerprint(&before_chunk.document)?;
    let before_sub_tick = session.capture_saved_tick_queues()?.next_sub_tick();

    // Cancellation must be observable during the 3x3 read, not only after all
    // nine saved chunks have been decoded.
    let checks = Cell::new(0);
    let cancelled_read = read_saved_full_area(&mut reader, center, || {
        checks.set(checks.get() + 1);
        ensure!(checks.get() < 5, "interrupted during chunk reads");
        Ok(())
    });
    ensure!(
        cancelled_read
            .err()
            .is_some_and(|error| error.to_string().contains("interrupted during chunk reads")),
        "chunk reading ignored cancellation"
    );

    let mut cancelled = SavedTickingWorker::start(&original, &session, make_request())?;
    cancelled.cancel();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match cancelled.try_result() {
            Err(error) => {
                ensure!(
                    error.to_string().contains("cancelled"),
                    "unexpected cancellation: {error:#}"
                );
                break;
            }
            Ok(None) => {}
            Ok(Some(_)) => anyhow::bail!("cancelled work returned a result"),
        }
        ensure!(
            Instant::now() < deadline,
            "cancelled saved ticking worker timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(original.state(), TickingFutureState::Waiting);
    assert!(original.has_queued_callback());

    let mut wrong_dimension = make_request();
    wrong_dimension.dimension = DimensionId::parse("the_nether")?;
    ensure!(
        SavedTickingWorker::start(&original, &session, wrong_dimension).is_err(),
        "another dimension was accepted"
    );
    let mut wrong_bounds = make_request();
    wrong_bounds.bounds.max_y += 16;
    ensure!(
        SavedTickingWorker::start(&original, &session, wrong_bounds).is_err(),
        "different build bounds were accepted"
    );
    assert!(original.has_queued_callback());

    // Opening and decoding the world happens on the worker. A bad path must
    // fail there without consuming the original holder callback.
    let mut invalid_request = make_request();
    invalid_request.world_dir = copy.path().join("missing-world");
    let mut invalid = SavedTickingWorker::start(&original, &session, invalid_request)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match invalid.try_result() {
            Err(error) => {
                ensure!(
                    format!("{error:#}").contains("cannot resolve world directory"),
                    "unexpected source error: {error:#}"
                );
                break;
            }
            Ok(None) => {}
            Ok(Some(_)) => anyhow::bail!("missing world unexpectedly produced a result"),
        }
        ensure!(
            Instant::now() < deadline,
            "invalid saved ticking source timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(original.state(), TickingFutureState::Waiting);
    assert!(original.has_queued_callback());

    // Disk contents cannot stand in for a missing FULL dependency, even if a
    // caller supplies a queued holder callback for that position.
    let missing_center = ChunkPos {
        x: 1_000_000,
        z: 1_000_000,
    };
    let missing_dependencies = ticking_dependencies(missing_center);
    let missing_callback = TickingPreparation::start(missing_center, |position| {
        Some(FullFuture {
            id: FullFutureId(
                missing_dependencies
                    .iter()
                    .position(|&entry| entry == position)? as u64,
            ),
            result: Some(FullFutureResult::Full),
        })
    })?;
    let mut missing = SavedTickingWorker::start(&missing_callback, &session, make_request())?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match missing.try_result() {
            Err(error) => {
                ensure!(
                    format!("{error:#}").contains("saved ticking FULL neighbor is missing"),
                    "unexpected missing-neighbor error: {error:#}"
                );
                break;
            }
            Ok(None) => {}
            Ok(Some(_)) => anyhow::bail!("missing neighbors unexpectedly produced a result"),
        }
        ensure!(Instant::now() < deadline, "missing-neighbor test timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(missing_callback.has_queued_callback());

    let first = TickingRequestId(1);
    let second = TickingRequestId(2);
    let mut queue = TickingPreparations::default();
    let mut holder = TickingHolder::new(center, 32, &queue);
    let full_future = |position| {
        Some(FullFuture {
            id: FullFutureId(dependencies.iter().position(|&entry| entry == position)? as u64),
            result: Some(FullFutureResult::Full),
        })
    };
    assert_eq!(
        holder.update(&mut queue, Some(first), full_future)?,
        TickingHolderTransition::Promoted(first)
    );
    let (expected, fork) = queue
        .fork_next_background()?
        .context("callback not queued")?;
    assert_eq!(expected, first);
    let mut worker = SavedTickingWorker::start(&fork, &session, make_request())?;
    let running = queue
        .begin_next_background(&fork)?
        .context("callback not queued")?;
    assert_eq!(running, first);
    holder.set_ticket_level(33);
    assert_eq!(
        holder.update(&mut queue, None, full_future)?,
        TickingHolderTransition::Demoted {
            previous: first,
            completed_as_unavailable: true,
        }
    );
    assert_eq!(holder.state(&queue)?, TickingFutureState::Unavailable);
    holder.set_ticket_level(32);
    assert_eq!(
        holder.update(&mut queue, Some(second), full_future)?,
        TickingHolderTransition::Promoted(second)
    );
    assert_eq!(holder.state(&queue)?, TickingFutureState::Waiting);
    holder.set_ticket_level(33);
    assert_eq!(
        holder.update(&mut queue, None, full_future)?,
        TickingHolderTransition::Demoted {
            previous: second,
            completed_as_unavailable: true,
        }
    );
    assert!(queue.dispatch_next(|_| Ok(())).is_err());
    assert_eq!(queue.running_id(), Some(first));
    assert_eq!(queue.queued_len(), 1);
    let deadline = Instant::now() + Duration::from_secs(120);
    let completed = loop {
        if let Some(result) = worker.try_result()? {
            break result;
        }
        ensure!(Instant::now() < deadline, "saved ticking worker timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(completed.result().region.chunks, BTreeSet::from([center]));
    let edits = completed.result().region.edits.len();
    let checks = completed.result().region.light_checks.len();
    let after_sub_tick = completed.result().region.ticks().next_sub_tick();
    eprintln!(
        "saved ticking worker prepared {center:?}: {edits} edits, {checks} light checks, sub-tick {before_sub_tick} -> {after_sub_tick}"
    );
    assert_eq!(edits, 0);
    assert_eq!(checks, 0);
    assert_eq!(after_sub_tick.wrapping_sub(before_sub_tick), 12);
    assert!(Arc::ptr_eq(
        session.snapshot().world.loaded().unwrap(),
        &before_world
    ));
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));
    let failure = match queue
        .finish_background(|callback| Ok(completed.apply_no_effect(&mut session, callback)))?
    {
        Some((id, Err(failure))) if id == first => failure,
        _ => anyhow::bail!("scheduled callback was accepted as a no-effect callback"),
    };
    let message = format!("{:#}", failure.error);
    ensure!(
        message.contains("postprocessing tick queues need live reconciliation"),
        "unexpected rejection: {message}"
    );
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));
    assert_eq!(queue.running_id(), Some(first));
    assert!(Arc::ptr_eq(
        session.snapshot().world.loaded().unwrap(),
        &before_world
    ));
    let retry = match queue.finish_background(|callback| {
        Ok(failure.prepared.apply_no_effect(&mut session, callback))
    })? {
        Some((id, Err(retry))) if id == first => retry,
        _ => anyhow::bail!("unchanged callback unexpectedly succeeded on retry"),
    };
    assert_eq!(format!("{:#}", retry.error), message);
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));
    assert_eq!(queue.running_id(), Some(first));
    let applied = queue
        .finish_background(|callback| Ok(retry.prepared.apply_scheduled(&mut session, callback)))?
        .context("running callback missing")?;
    assert_eq!(applied.0, first);
    if let Err(failure) = applied.1 {
        let error = failure.error;
        crate::generation_staging::discard_async(failure.prepared);
        return Err(error.context("could not apply generated saved ticking schedules"));
    }
    eprintln!("applied scheduled saved ticking callback to the live session");
    assert_eq!(queue.state(first), Some(TickingFutureState::Unavailable));
    assert_eq!(queue.running_id(), None);
    assert_eq!(holder.state(&queue)?, TickingFutureState::Unavailable);
    let drained = queue
        .dispatch_next(|callback| {
            callback.dispatch(
                |_| anyhow::bail!("cancelled callback postprocessed"),
                |_| anyhow::bail!("cancelled callback unpacked"),
                |_| anyhow::bail!("cancelled callback notified"),
            )
        })?
        .context("second callback missing")?;
    assert_eq!(drained.0, second);
    assert_eq!(queue.state(second), Some(TickingFutureState::Unavailable));
    assert_eq!(queue.queued_len(), 0);
    assert_eq!(
        session.capture_saved_tick_queues()?.next_sub_tick(),
        after_sub_tick
    );
    assert!(Arc::ptr_eq(
        session.snapshot().world.loaded().unwrap(),
        &before_world
    ));
    assert_eq!(
        native_persistence::nbt::fingerprint(
            &reader
                .read_chunk(center.x, center.z)?
                .context("saved center missing")?
                .document
        )?,
        before_nbt
    );

    save_reconciled_ticking_chunk(
        session,
        reader,
        &mut resources,
        lock,
        &path,
        dimension,
        center,
        &before_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
fn save_reconciled_ticking_chunk(
    session: native_session::loaded::LoadedSession,
    mut reader: WorldReader,
    resources: &mut native_resources::packs::ResourceStack,
    lock: native_persistence::save::WorldSessionGuard,
    path: &std::path::Path,
    dimension: DimensionId,
    center: ChunkPos,
    before_chunk: &native_persistence::world::LoadedChunk,
) -> Result<()> {
    let blocks = session.draft_block_ticks(center)?;
    let fluids = session.draft_fluid_ticks(center)?;
    let mut expected = native_persistence::edit::draft_chunk_blocks(
        &before_chunk.document,
        native_persistence::world::ChunkPos {
            x: center.x,
            z: center.z,
        },
        &[],
    )?;
    expected.replace_block_ticks(&blocks)?;
    expected.replace_fluid_ticks(&fluids)?;
    expected.stage_completed_postprocessing(
        -64,
        384,
        before_chunk.document.value.get("PostProcessing"),
    )?;
    let mut frozen = session
        .freeze_partial_save()
        .map_err(|error| error.into_parts().1)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !frozen.poll_lighting().is_settled() {
        ensure!(Instant::now() < deadline, "saved light did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
    let sources = reader.capture_session_save_sources(frozen.source_positions().iter().copied())?;
    let ids = resources.vanilla_block_ids()?;
    let tags = native_resources::heightmap_tags::HeightmapTags::load(resources, &ids)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let resolve = |saved: &native_persistence::palette::BlockState| -> Result<BlockState> {
        let name = String::from_utf16(&saved.name.0)?;
        let mut supplied = std::collections::BTreeMap::new();
        for (key, value) in &saved.properties {
            ensure!(
                supplied
                    .insert(String::from_utf16(&key.0)?, String::from_utf16(&value.0)?)
                    .is_none(),
                "duplicate block property"
            );
        }
        let (name, properties) =
            registry.resolve(&serde_json::json!({"id": name, "properties": supplied}))?;
        ensure!(
            supplied
                .iter()
                .all(|(key, value)| properties.get(key) == Some(value)),
            "unsupported block property"
        );
        Ok(BlockState { name, properties })
    };
    let plan = frozen.session().draft_captured_partial_save(
        &sources,
        &tags,
        |state| {
            let state = resolve(state)?;
            Ok((
                matches!(
                    state.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                ),
                FluidState::from_block(&state)
                    .map_err(anyhow::Error::msg)?
                    .is_some(),
            ))
        },
        &resolve,
        |state| {
            ensure!(
                registry.is_canonical_state(&state.name, &state.properties),
                "unsupported block state"
            );
            Ok(())
        },
        |_| anyhow::bail!("unexpected POI change"),
        1,
    )?;
    drop(reader);
    let mut writer = lock.acquire_write()?;
    let written = writer.write_plan(plan, |_, _| anyhow::bail!("unexpected block edit"))?;
    assert!(written.backup_directory.exists());
    drop(writer);
    let mut reopened = WorldReader::open_with_session(path, dimension, lock)?;
    let saved = reopened
        .read_chunk(center.x, center.z)?
        .context("saved center missing")?;
    for field in ["PostProcessing", "block_ticks", "fluid_ticks", "sections"] {
        assert_eq!(
            saved.document.value.get(field),
            expected.document().value.get(field)
        );
    }
    eprintln!("saved reconciled postprocessing to a private generated-world copy");
    Ok(())
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture with FULL ticking neighbors"]
fn saved_holder_stream_runs_a_real_ticking_callback() -> Result<()> {
    verify_saved_holder_callback(false, false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture with FULL ticking neighbors"]
fn saved_holder_stream_rebases_a_real_callback_after_game_ticks() -> Result<()> {
    verify_saved_holder_callback(true, false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture with FULL ticking neighbors"]
fn saved_holder_stream_ticks_with_neighbors_outside_the_render_window() -> Result<()> {
    verify_saved_holder_callback(false, true)
}

fn verify_saved_holder_callback(advance_ticks: bool, park_neighbors: bool) -> Result<()> {
    use crate::{
        saved_full_stream::{SavedFullStream, SavedFullUnavailable},
        saved_ticking_worker::{SavedTickingRequest, SavedTickingWorker},
    };
    use native_persistence::chunk_tickets::TicketKind;
    use native_session::{
        distance_updates::DistanceUpdates,
        loaded::BuildBounds,
        loading_holders::LoadingHolders,
        simulation_player::PlayerSimulation,
        simulation_tickets::SimulationTickets,
        ticking_preparation::{TickingExecutorEvent, TickingFutureState},
        worldgen::GeneratedLavaRules,
    };
    use std::sync::Arc;

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-holder-stream-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(&path, dimension.clone())?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader.session_guard().context("test world lock missing")?;
    let center = ChunkPos { x: 20, z: 20 };
    let absent = ChunkPos {
        x: 1_000_000,
        z: 1_000_000,
    };
    let options = || crate::ViewOptions {
        dimension: None,
        chunk: Some((center.x, center.z)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options(), None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        resources,
        mut streamer,
        ..
    } = *prepared;
    let rules = reader.fluid_game_rules()?;

    let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
    player.add_ticket(center, TicketKind::Forced, 32);
    player.add_ticket(absent, TicketKind::Forced, 32);
    let mut updates = DistanceUpdates::default();
    let mut holders = LoadingHolders::new()?;
    assert!(updates.run(&mut player, &mut holders)?);
    assert!(!updates.run(&mut player, &mut holders)?);
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    let mut broken = SavedFullStream::start(
        copy.path().join("missing-world"),
        dimension.clone(),
        lock.clone(),
        &session,
        &holders,
    )?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Err(error) = broken.service(&mut holders, &mut streamer, &mut session) {
            ensure!(
                format!("{error:#}").contains("cannot resolve world directory"),
                "unexpected saved FULL reader error: {error:#}"
            );
            break;
        }
        ensure!(Instant::now() < deadline, "missing world read timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(broken.retry_failed() > 0);
    broken.return_pending(&mut holders)?;
    drop(broken);
    let mut bridge = SavedFullStream::start(
        path.clone(),
        dimension.clone(),
        lock.clone(),
        &session,
        &holders,
    )?;
    let mut other = LoadingHolders::new()?;
    assert!(
        bridge
            .service(&mut other, &mut streamer, &mut session)
            .is_err()
    );
    bridge.service(&mut holders, &mut streamer, &mut session)?;
    // A save invalidates the outstanding reads even when it changes no file.
    drop(lock.acquire_write()?);
    assert!(
        bridge
            .service(&mut holders, &mut streamer, &mut session)
            .is_err()
    );
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    bridge.return_pending(&mut holders)?;
    drop(bridge);
    drop(streamer);
    drop(session);
    drop(resources);
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options(), None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not reopen after the write epoch changed")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        ..
    } = *prepared;
    let packs = resources
        .data_pack_snapshot()
        .context("session packs missing")?;
    let selection = resources
        .data_pack_snapshot_selection()
        .context("session pack selection missing")?
        .clone();
    let before_chunk = reader
        .read_chunk(center.x, center.z)?
        .context("saved center missing")?;
    let mut bridge = SavedFullStream::start(
        path.clone(),
        dimension.clone(),
        lock.clone(),
        &session,
        &holders,
    )?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        if holders.peek_executor_event().is_some()
            && bridge.unavailable_positions().next().is_some()
        {
            break;
        }
        ensure!(Instant::now() < deadline, "saved holder reads timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (missing, reason) = bridge
        .take_unavailable()
        .context("missing request not retained")?;
    assert_eq!(reason, SavedFullUnavailable::Missing);
    holders.defer_generation_request(missing)?;
    assert_eq!(holders.block_state(absent)?, TickingFutureState::Waiting);
    let event = holders
        .peek_executor_event()
        .context("ticking event missing")?;
    let TickingExecutorEvent::BlockQueued(expected) = event else {
        anyhow::bail!("unexpected holder event")
    };
    let (id, fork) = holders
        .preparations_mut()
        .fork_next_background()?
        .context("saved callback missing")?;
    assert_eq!(id, expected);
    if park_neighbors {
        // Keep the queued holder and its FULL dependencies while the
        // rendering window no longer includes the neighboring chunks.
        session.queue_chunk_window(center, 0);
        session.update(Duration::from_millis(50));
        let visible = session.snapshot();
        let visible = visible.world.loaded().context("live world missing")?;
        for position in native_session::ticking_preparation::ticking_dependencies(center) {
            if position != center {
                assert!(!visible.chunks.contains_key(&position));
                assert!(session.has_resident_or_parked_chunk(position));
            }
        }
    }
    let before_worker = session.capture_saved_tick_queues()?;
    let before_sub_tick = before_worker.next_sub_tick();
    let mut worker = SavedTickingWorker::start(
        &fork,
        &session,
        SavedTickingRequest {
            minecraft_dir: game.clone(),
            world_dir: path.clone(),
            world_session: lock.clone(),
            dimension: dimension.clone(),
            bounds: BuildBounds {
                min_y: -64,
                max_y: 320,
            },
            packs: Arc::clone(&packs),
            selection,
            water_source_conversion: rules.water_source_conversion,
            lava_rules: GeneratedLavaRules {
                fast_lava: false,
                source_conversion: rules.lava_source_conversion,
            },
        },
    )?;
    assert_eq!(holders.next_executor_event(), Some(event));
    assert_eq!(
        holders.preparations_mut().begin_next_background(&fork)?,
        Some(expected)
    );
    if advance_ticks {
        // The callback was prepared against the old clock while the game kept
        // running. Applying it must use the current clock and shared tick order.
        session.update(Duration::from_millis(150));
    }
    let before_apply = session.capture_saved_tick_queues()?;
    assert_eq!(
        before_apply.game_time(),
        before_worker
            .game_time()
            .wrapping_add(if advance_ticks { 3 } else { 0 })
    );
    let deadline = Instant::now() + Duration::from_secs(120);
    let prepared = loop {
        if let Some(result) = worker.try_result()? {
            break result;
        }
        ensure!(Instant::now() < deadline, "saved ticking worker timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(prepared.result().region.edits.len(), 0);
    assert_eq!(
        prepared
            .result()
            .region
            .ticks()
            .next_sub_tick()
            .wrapping_sub(before_sub_tick),
        12
    );
    let (applied_id, applied) = holders
        .preparations_mut()
        .finish_background(|callback| Ok(prepared.apply_scheduled(&mut session, callback)))?
        .context("running callback missing")?;
    assert_eq!(applied_id, expected);
    if let Err(failure) = applied {
        crate::generation_staging::discard_async(failure.prepared);
        return Err(failure
            .error
            .context("could not apply the real saved callback"));
    }
    assert_eq!(holders.block_state(center)?, TickingFutureState::Available);
    assert_eq!(
        session
            .capture_saved_tick_queues()?
            .next_sub_tick()
            .wrapping_sub(before_apply.next_sub_tick()),
        12
    );
    bridge.return_pending(&mut holders)?;
    drop(bridge);
    drop(holders);
    drop(streamer);
    drop(worker);
    if advance_ticks {
        // Other loaded chunks still require their own saved postprocessing.
        // Never bypass that independent save guard to make this test pass.
        let error = session.draft_block_ticks(center).unwrap_err();
        let detail = format!("{error:#}");
        ensure!(
            detail.contains("saved chunk preparation could not be preserved")
                || detail.contains("saved postprocessing is still waiting for its holder"),
            "unexpected save guard failure: {error:#}"
        );
    }
    if advance_ticks || park_neighbors {
        let unchanged = reader
            .read_chunk(center.x, center.z)?
            .context("saved center missing")?;
        assert_eq!(
            native_persistence::nbt::fingerprint(&unchanged.document)?,
            native_persistence::nbt::fingerprint(&before_chunk.document)?
        );
        return Ok(());
    }
    save_reconciled_ticking_chunk(
        session,
        reader,
        &mut resources,
        lock,
        &path,
        dimension,
        center,
        &before_chunk,
    )
}

#[test]
#[ignore = "requires a private generated 26.3 test world"]
fn saved_holder_stream_waits_for_an_actual_outside_chunk() -> Result<()> {
    use crate::saved_full_stream::SavedFullStream;
    use native_persistence::chunk_tickets::TicketKind;
    use native_session::{
        distance_updates::DistanceUpdates,
        loading_holders::LoadingHolders,
        simulation_player::PlayerSimulation,
        simulation_tickets::SimulationTickets,
        ticking_preparation::{FullFutureResult, TickingFutureState},
    };

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-holder-outside-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(&path, dimension.clone())?;
    let lock = reader.session_guard().context("test world lock missing")?;
    let target = ChunkPos { x: 22, z: 20 };
    let center = ChunkPos { x: 21, z: 20 };
    ensure!(
        reader
            .read_chunk(target.x, target.z)?
            .is_some_and(|chunk| chunk.is_full()),
        "outside FULL fixture is missing"
    );
    let options = crate::ViewOptions {
        dimension: None,
        chunk: Some((20, 20)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        ..
    } = *prepared;
    assert!(!session.has_resident_or_parked_chunk(target));
    let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
    player.add_ticket(center, TicketKind::Forced, 32);
    let mut updates = DistanceUpdates::default();
    let mut holders = LoadingHolders::new()?;
    assert!(updates.run(&mut player, &mut holders)?);
    assert!(!updates.run(&mut player, &mut holders)?);
    let mut bridge = SavedFullStream::start(path, dimension, lock, &session, &holders)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        if !session.has_resident_or_parked_chunk(target) {
            assert_ne!(holders.full_result(target), Some(FullFutureResult::Full));
        }
        if holders.full_result(target) == Some(FullFutureResult::Full)
            && bridge.unavailable_positions().next().is_some()
        {
            break;
        }
        session.update(Duration::from_millis(50));
        ensure!(Instant::now() < deadline, "outside FULL stream timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(session.has_resident_or_parked_chunk(target));
    assert!(
        !session
            .snapshot()
            .world
            .loaded()
            .context("live world missing")?
            .chunks
            .contains_key(&target)
    );
    let queues = session.capture_saved_tick_queues()?;
    assert!(queues.registration_order().contains(&target));
    assert_eq!(holders.block_state(center)?, TickingFutureState::Waiting);
    bridge.return_pending(&mut holders)?;
    Ok(())
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture with FULL ticking neighbors"]
fn live_saved_holder_runtime_processes_real_ticking_callbacks() -> Result<()> {
    verify_live_saved_holder_runtime(false, None, None, false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture, Minecraft 26.3 and Java 25"]
fn live_saved_holder_runtime_prepares_missing_terrain_after_play() -> Result<()> {
    verify_live_saved_holder_runtime(true, None, None, false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture, Minecraft 26.3 and Java 25"]
fn live_saved_holder_runtime_prepares_ocean_neighbor_after_play() -> Result<()> {
    verify_live_saved_holder_runtime(true, Some(ChunkPos { x: 22, z: 20 }), None, false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture, Minecraft 26.3 and Java 25"]
fn live_saved_holder_runtime_spawns_without_mobs_with_observed_light() -> Result<()> {
    verify_live_saved_holder_runtime(true, Some(ChunkPos { x: 22, z: 20 }), Some(false), false)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture, Minecraft 26.3 and Java 25"]
fn live_saved_holder_runtime_restores_neighbor_structure_source() -> Result<()> {
    verify_live_saved_holder_runtime(true, Some(ChunkPos { x: 22, z: 20 }), None, true)
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture and Minecraft 26.3"]
fn saved_world_initial_light_reconstructs_the_chosen_load_sequence() -> Result<()> {
    use native_session::worldgen::{QueuedGenerationLightEngine, SavedLightLoadOrder};
    use native_world::loaded::ChunkPos as LiveChunkPos;

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("initial-saved-light-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let area = reader.read_area(native_persistence::world::ChunkPos { x: 20, z: 20 }, 1)?;
    ensure!(
        area.chunks.len() == 9 && area.missing.is_empty(),
        "initial test area is incomplete"
    );
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let world = std::sync::Arc::new(
        area.materialize_with_defaults(reader.dimension(), &registry.default_states())?,
    );
    let loads: Vec<_> = world
        .chunks
        .keys()
        .copied()
        .map(|position| (position, SavedLightLoadOrder::SeparateDrains))
        .collect();
    let engine = QueuedGenerationLightEngine::from_saved_load_sequence(
        std::sync::Arc::clone(&world),
        -1,
        native_session::loaded::BuildBounds {
            min_y: -64,
            max_y: 320,
        },
        true,
        &loads,
        |state| native_session::worldgen::generated_state_is_air(&registry, state),
        || Ok(()),
    )?;
    ensure!(
        engine.registered_positions().count() == 9,
        "saved light registrations are incomplete"
    );
    ensure!(
        engine.tracker().active_chunks().len() == 9,
        "saved light activation is incomplete"
    );
    let visible = engine.tracker().snapshot();
    let mut compared = 0;
    let mut missing = 0;
    let mut differences = Vec::new();
    for LiveChunkPos { x, z } in world.chunks.keys().copied() {
        for y in (-64..320).step_by(16) {
            for dy in [0, 7, 15] {
                for dx in [0, 8, 15] {
                    for dz in [0, 8, 15] {
                        let position = [x * 16 + dx, y + dy, z * 16 + dz];
                        for sky in [false, true] {
                            let Some(saved) =
                                world.light(position[0], position[1], position[2], sky)
                            else {
                                missing += 1;
                                continue;
                            };
                            let actual = if sky {
                                visible.sky_light(position)
                            } else {
                                visible.block_light(position)
                            };
                            compared += 1;
                            if actual != Some(saved) && differences.len() < 8 {
                                differences.push((position, sky, saved, actual));
                            }
                        }
                    }
                }
            }
        }
    }
    ensure!(
        differences.is_empty(),
        "saved light differs from the reconstructed engine: {differences:?}"
    );
    ensure!(
        compared == 11_664 && missing == 0,
        "saved light samples are incomplete: compared {compared}, missing {missing}"
    );
    eprintln!("compared {compared} saved light samples; {missing} samples had no stored light");
    Ok(())
}

fn verify_live_saved_holder_runtime(
    generate_after_ticks: bool,
    required_target: Option<ChunkPos>,
    spawn_mobs_override: Option<bool>,
    extra_saved_source: bool,
) -> Result<()> {
    use native_persistence::nbt::{self, NamedTag, Tag, TagType};
    use native_session::ticking_preparation::TickingFutureState;

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("live-saved-holders-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    if let Some(target) = required_target {
        omit_private_test_terrain_chunk(&path, target)?;
    }
    let added_source = ChunkPos { x: 34, z: 20 };
    let saved_biome_source = ChunkPos { x: 26, z: 20 };
    let saved_reference_source = ChunkPos { x: 26, z: 21 };
    let saved_terrain_source = ChunkPos { x: 25, z: 20 };
    let complete_terrain_source = ChunkPos { x: 25, z: 22 };
    if extra_saved_source {
        append_private_structure_start(&path, added_source)?;
        append_private_biome_stage(&path, saved_biome_source, true)?;
        append_private_biome_stage(&path, saved_reference_source, false)?;
        append_private_biome_stage(&path, saved_terrain_source, true)?;
        append_private_terrain_stage(&path, complete_terrain_source)?;
    }
    let center = ChunkPos { x: 20, z: 20 };
    let absent = ChunkPos {
        x: 1_000_000,
        z: 1_000_000,
    };
    let proto = ChunkPos {
        x: 1_000_128,
        z: 1_000_128,
    };
    let proto_region = write_private_protochunk(&path, proto)?;
    let proto_bytes = std::fs::read(&proto_region)?;
    let tickets = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(5023)),
            (
                "data".into(),
                Tag::Compound(vec![(
                    "tickets".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: [center, absent, proto]
                            .into_iter()
                            .chain(required_target.map(|_| ChunkPos { x: 21, z: 20 }))
                            .map(|position| {
                                Tag::Compound(vec![
                                    (
                                        "chunk_pos".into(),
                                        Tag::IntArray(vec![position.x, position.z]),
                                    ),
                                    ("type".into(), Tag::String("minecraft:forced".into())),
                                    ("level".into(), Tag::Int(32)),
                                    ("ticks_left".into(), Tag::Long(0)),
                                ])
                            })
                            .collect(),
                    },
                )]),
            ),
        ]),
    };
    let ticket_path = path.join("dimensions/minecraft/overworld/data/minecraft/chunk_tickets.dat");
    std::fs::create_dir_all(ticket_path.parent().context("ticket directory missing")?)?;
    std::fs::write(ticket_path, nbt::write(&tickets)?)?;

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    let lock = reader.session_guard().context("test world lock missing")?;
    let before = reader
        .read_chunk(center.x, center.z)?
        .context("saved center missing")?;
    let added_before = if extra_saved_source {
        Some(nbt::fingerprint(
            &reader
                .read_chunk(added_source.x, added_source.z)?
                .context("saved structure source missing")?
                .document,
        )?)
    } else {
        None
    };
    let neighbor_sources_before = if extra_saved_source {
        [
            saved_biome_source,
            saved_reference_source,
            saved_terrain_source,
            complete_terrain_source,
        ]
        .into_iter()
        .map(|position| {
            Ok((
                position,
                nbt::fingerprint(
                    &reader
                        .read_chunk(position.x, position.z)?
                        .context("saved biome-stage source missing")?
                        .document,
                )?,
            ))
        })
        .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let saved_proto = reader
        .read_chunk(proto.x, proto.z)?
        .context("saved protochunk missing")?;
    assert!(!saved_proto.is_full());
    let saved_biomes = native_session::worldgen::QuartBiomeChunk::from_saved_chunk(
        &saved_proto,
        -1,
        -64,
        384,
        |biome| {
            ensure!(
                biome.namespace == "minecraft" && biome.path == "plains",
                "unexpected test biome"
            );
            Ok(())
        },
    )?;
    assert_eq!(saved_biomes.values().len(), 1536);
    let proto_options = crate::ViewOptions {
        dimension: None,
        chunk: Some((proto.x, proto.z)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let error = match crate::prepare_world_with_session(
        &path,
        &game,
        &[],
        proto_options,
        None,
        Some(lock.clone()),
    ) {
        Ok(_) => anyhow::bail!("the initial area treated a protochunk as playable"),
        Err(error) => error,
    };
    ensure!(
        format!("{error:#}").contains("have not finished generation"),
        "unexpected protochunk error: {error:#}"
    );
    let options = crate::ViewOptions {
        dimension: None,
        chunk: Some((center.x, center.z)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    let initial_inputs =
        crate::chunk_stream::MissingGenerationPostprocessingInputs::capture(&session)?;
    let saved_rules = reader.fluid_game_rules()?;
    assert_eq!(initial_inputs.spawn.spawn_mobs, saved_rules.spawn_mobs);
    assert_eq!(
        initial_inputs.water_source_conversion,
        saved_rules.water_source_conversion
    );
    assert_eq!(initial_inputs.game_time, reader.game_time()?);
    assert_eq!(initial_inputs.spawn.last_update, initial_inputs.game_time);
    assert_eq!(
        initial_inputs.spawn.border,
        native_session::respawn::RespawnBorder::from_saved(reader.world_border()?, 0)?
    );
    for (id, clock) in session.world_clocks() {
        let resource = native_resources::packs::ResourceId {
            namespace: id.namespace,
            path: id.path,
        };
        assert_eq!(
            initial_inputs.spawn.clocks.get(&resource),
            Some(&clock.total_ticks)
        );
    }
    let mut runtime = holder_runtime.context("saved holder runtime was not installed")?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut observed_center_worker = false;
    let mut observed_wait_without_tick = false;
    let mut max_update = Duration::ZERO;
    let mut supplied_elapsed = Duration::ZERO;
    let mut budget_yields = 0;
    loop {
        let running_before = runtime.running_position();
        observed_center_worker |= running_before == Some(center);
        let ready = runtime.service_with_limit(&mut session, &mut streamer, 1)?;
        if running_before.is_some() && runtime.running_position() == running_before {
            observed_wait_without_tick = true;
        }
        assert_eq!(session.snapshot().tick, 0);
        if ready {
            assert!(
                !session.step_player_loading_dispatcher()?,
                "the executor reported ready while dispatcher work remained"
            );
            assert!(
                !session.step_player_loading_main()?,
                "the executor reported ready while main work remained"
            );
            break;
        }
        budget_yields += 1;
        ensure!(Instant::now() < deadline, "bounded executor did not settle");
        if runtime.running_position().is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(budget_yields > 0, "the bounded executor did not yield");
    loop {
        let running_before = runtime.running_position();
        observed_center_worker |= running_before == Some(center);
        let tick_before = session.snapshot().tick;
        let started = Instant::now();
        runtime.update(&mut session, &mut streamer, Duration::from_millis(10))?;
        supplied_elapsed += Duration::from_millis(10);
        max_update = max_update.max(started.elapsed());
        let tick_after = session.snapshot().tick;
        assert!(tick_after - tick_before <= 5);
        assert!(Duration::from_millis(tick_after * 50) <= supplied_elapsed);
        if running_before.is_some() && runtime.running_position() == running_before {
            assert_eq!(session.snapshot().tick, tick_before);
            observed_wait_without_tick = true;
        }
        match runtime.block_state(center)? {
            TickingFutureState::Available
                if runtime.is_unavailable(absent)
                    && runtime.is_unavailable(proto)
                    && streamer.is_incomplete(proto) =>
            {
                assert_eq!(runtime.block_state(absent)?, TickingFutureState::Waiting);
                assert_eq!(runtime.block_state(proto)?, TickingFutureState::Waiting);
                break;
            }
            TickingFutureState::Exceptional => anyhow::bail!("real holder callback failed"),
            _ => {}
        }
        ensure!(Instant::now() < deadline, "live holder runtime timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        observed_center_worker,
        "real postprocessing worker was not started"
    );
    assert!(
        observed_wait_without_tick,
        "worker wait did not preserve the tick boundary"
    );
    assert!(!session.has_resident_or_parked_chunk(proto));
    let (bridge, _) = runtime.generation_parts();
    assert_eq!(
        bridge.unavailable_kind(proto),
        Some(crate::saved_full_stream::SavedFullUnavailable::Incomplete)
    );
    eprintln!("largest debug runtime update in this fixture: {max_update:?}");
    if generate_after_ticks {
        let before = crate::chunk_stream::MissingGenerationPostprocessingInputs::capture(&session)?;
        for _ in 0..20 {
            advance_saved_play_tick(&mut runtime, &mut session, &mut streamer)?;
        }
        let after = crate::chunk_stream::MissingGenerationPostprocessingInputs::capture(&session)?;
        assert_eq!(after.game_time, before.game_time.wrapping_add(20));
        assert_eq!(after.spawn.last_update, after.game_time);
        assert_eq!(after.spawn.spawn_mobs, before.spawn.spawn_mobs);
        assert_eq!(
            after.water_source_conversion,
            before.water_source_conversion
        );
        assert_ne!(after, before);
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut other_assignments = Vec::new();
    let assignment = loop {
        runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        let (bridge, holders) = runtime.generation_parts();
        let deferred: BTreeSet<_> = bridge.deferred_positions().collect();
        if let Some(assignment) = bridge.begin_missing_generation(holders, &streamer, &session)? {
            assert!(deferred.contains(&assignment.position()));
            if required_target.is_some_and(|target| target != assignment.position()) {
                other_assignments.push(assignment);
                continue;
            }
            break assignment;
        }
        ensure!(
            Instant::now() < deadline,
            "live generation request timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let generated_position = assignment.position();
    eprintln!("assigned missing generation target {generated_position:?}");
    assert_ne!(generated_position, proto);
    let (bridge, holders) = runtime.generation_parts();
    assert_ne!(
        holders.full_result(generated_position),
        Some(native_session::ticking_preparation::FullFutureResult::Full)
    );
    let mut capture = bridge
        .start_missing_capture(assignment, holders, &streamer, &session)
        .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let captured = loop {
        runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        let (bridge, holders) = runtime.generation_parts();
        if let Some(captured) = capture.try_result(bridge, holders, &streamer, &session)? {
            break captured;
        }
        ensure!(
            Instant::now() < deadline,
            "live generation capture timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(captured.targets(), &[generated_position]);
    let assignment = capture.into_generation();
    if generate_after_ticks {
        if let Some(spawn_mobs) = spawn_mobs_override {
            session.set_generation_spawn_mobs(spawn_mobs)?;
        }
        verify_live_missing_terrain(
            &mut runtime,
            &mut streamer,
            &mut session,
            &assignment,
            captured,
            &game,
            &path,
            reader.session_guard().context("test world lock missing")?,
            required_target.is_some(),
            extra_saved_source.then_some(added_source),
        )?;
    } else {
        crate::generation_staging::discard_async(captured);
    }
    let (bridge, holders) = runtime.generation_parts();
    assert_ne!(
        holders.full_result(generated_position),
        Some(native_session::ticking_preparation::FullFutureResult::Full)
    );
    assert!(bridge.end_missing_generation(assignment, false)?);
    for assignment in other_assignments {
        bridge.end_missing_generation(assignment, false)?;
    }
    bridge.defer_unavailable(4_096);
    assert!(
        bridge
            .deferred_positions()
            .any(|position| position == generated_position)
    );
    drop(runtime);
    drop(streamer);
    let after = reader
        .read_chunk(center.x, center.z)?
        .context("saved center missing")?;
    assert_eq!(
        nbt::fingerprint(&before.document)?,
        nbt::fingerprint(&after.document)?
    );
    assert_eq!(std::fs::read(proto_region)?, proto_bytes);
    if let Some(before) = added_before {
        let after = reader
            .read_chunk(added_source.x, added_source.z)?
            .context("saved structure source disappeared")?;
        assert_eq!(nbt::fingerprint(&after.document)?, before);
    }
    for (position, before) in neighbor_sources_before {
        let after = reader
            .read_chunk(position.x, position.z)?
            .context("saved biome-stage source disappeared")?;
        assert_eq!(nbt::fingerprint(&after.document)?, before);
    }
    Ok(())
}

/// Bind a reconstructed saved-light engine to real staged generation. The
/// chosen load sequence is simulated, not captured from a Java session.
fn bind_test_observed_light(
    staged: crate::chunk_stream::StagedMissingTerrain,
    streamer: &crate::chunk_stream::ChunkStreamer,
    session: &mut native_session::loaded::LoadedSession,
) -> Result<(
    crate::chunk_stream::StagedMissingTerrain,
    native_session::observed_terrain::TerrainObservation,
    bool,
)> {
    use crate::chunk_stream::{
        MissingGenerationObservedLightResult, MissingGenerationObservedLightWorker,
    };

    let make_replay = |observation: &native_session::observed_terrain::TerrainObservation,
                       initial: std::sync::Arc<native_world::loaded::World>|
     -> Result<_> {
        let tracker =
            native_world::generation_light::QueuedSectionLightTracker::fresh(true, true, [])
                .context("synthetic light tracker is unavailable")?;
        let engine = native_session::worldgen::QueuedGenerationLightEngine::new_from_world(
            std::sync::Arc::clone(&initial),
            -1,
            native_session::loaded::BuildBounds {
                min_y: -64,
                max_y: 320,
            },
            tracker,
            [],
            Default::default(),
            true,
            |_| None,
        )?;
        native_session::observed_terrain::SessionLightReplay::new(observation, initial, engine)
    };
    let (stale_observation, initial) = session.begin_terrain_observation()?;
    let stale_replay = make_replay(&stale_observation, initial)?;
    session.end_terrain_observation(&stale_observation)?;
    let rejected = match MissingGenerationObservedLightWorker::start(
        staged,
        streamer,
        session,
        &stale_observation,
        &stale_replay,
    ) {
        Ok(_) => anyhow::bail!("a stale light observation started binding"),
        Err(rejected) => rejected,
    };
    ensure!(
        rejected.error.to_string().contains("stale"),
        "unexpected error"
    );
    let (observation, initial) = session.begin_terrain_observation()?;
    ensure!(!initial.chunks.is_empty(), "test needs loaded chunks");
    let incomplete = make_replay(&observation, std::sync::Arc::clone(&initial))?;
    let mut rejected_binding = MissingGenerationObservedLightWorker::start(
        rejected.terrain,
        streamer,
        session,
        &observation,
        &incomplete,
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let staged = loop {
        if let Some(result) = rejected_binding.try_result(streamer, session)? {
            match result {
                MissingGenerationObservedLightResult::Completed(_) => {
                    anyhow::bail!("an empty engine covered loaded chunks")
                }
                MissingGenerationObservedLightResult::Failed { terrain, error } => {
                    ensure!(
                        error.to_string().contains("does not cover"),
                        "unexpected incomplete engine error: {error:#}"
                    );
                    break terrain;
                }
            }
        }
        ensure!(
            Instant::now() < deadline,
            "incomplete light binding timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let loads: Vec<_> = initial
        .chunks
        .keys()
        .copied()
        .map(|position| {
            (
                position,
                native_session::worldgen::SavedLightLoadOrder::SeparateDrains,
            )
        })
        .collect();
    let engine = native_session::worldgen::QueuedGenerationLightEngine::from_saved_load_sequence(
        std::sync::Arc::clone(&initial),
        -1,
        native_session::loaded::BuildBounds {
            min_y: -64,
            max_y: 320,
        },
        true,
        &loads,
        |state| native_session::worldgen::generated_state_is_air(&registry, state),
        || Ok(()),
    )?;
    let replay =
        native_session::observed_terrain::SessionLightReplay::new(&observation, initial, engine)?;
    let previous_terrain = staged.snapshot();
    let mut binding = MissingGenerationObservedLightWorker::start(
        staged,
        streamer,
        session,
        &observation,
        &replay,
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let (staged, bound) = loop {
        if let Some(result) = binding.try_result(streamer, session)? {
            match result {
                MissingGenerationObservedLightResult::Completed(terrain) => break (terrain, true),
                MissingGenerationObservedLightResult::Failed { terrain, error } => {
                    let message = format!("{error:#}");
                    ensure!(
                        message.contains("generation light neighborhood differs")
                            || message.contains("generation light blocks changed")
                            || message.contains("generation light storage changed"),
                        "unexpected observed light binding failure: {message}"
                    );
                    ensure!(
                        std::sync::Arc::ptr_eq(&previous_terrain, &terrain.snapshot()),
                        "failed light binding changed the staged terrain"
                    );
                    eprintln!("observed light binding safely deferred: {message}");
                    break (terrain, false);
                }
            }
        }
        ensure!(
            Instant::now() < deadline,
            "observed light binding timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    if !bound {
        return Ok((staged, observation, false));
    }
    let duplicate = match MissingGenerationObservedLightWorker::start(
        staged,
        streamer,
        session,
        &observation,
        &replay,
    ) {
        Ok(_) => anyhow::bail!("observed light was bound twice"),
        Err(rejected) => rejected,
    };
    ensure!(
        duplicate.error.to_string().contains("already bound"),
        "unexpected error"
    );
    Ok((duplicate.terrain, observation, true))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn verify_expanded_neighbor_terrain(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
    session: &mut native_session::loaded::LoadedSession,
    check: &impl Fn(
        &mut crate::saved_holder_runtime::SavedHolderRuntime,
        &crate::chunk_stream::ChunkStreamer,
        &native_session::loaded::LoadedSession,
    ) -> Result<()>,
    prepared: crate::chunk_stream::PreparedMissingNeighborStarts,
    post_inputs: crate::chunk_stream::MissingGenerationPostprocessingInputs,
    advanced_tick: bool,
    expected_saved_source: Option<ChunkPos>,
    game: &std::path::Path,
) -> Result<(
    crate::chunk_stream::PreparedMissingNeighborStarts,
    crate::chunk_stream::MissingGenerationPostprocessingInputs,
)> {
    use crate::chunk_stream::{
        MissingGenerationPausedTickReplayResult, MissingGenerationPausedTickReplayWorker,
        MissingGenerationPostprocessingInputs, MissingNeighborStartPreparationResult,
        MissingNeighborTerrainJoinResult, MissingNeighborTerrainJoinWorker,
        MissingNeighborTerrainWorker,
    };
    use native_persistence::heightmap::SavedGenerationHeightmapKind as SavedMap;
    use native_resources::mob_spawn_placement::MobSpawnHeightmap as MobMap;
    let before_terrain = prepared.terrain_snapshot();
    let failure = match MissingNeighborTerrainJoinWorker::start(
        prepared,
        streamer,
        session,
        post_inputs.clone(),
    ) {
        Ok(_) => anyhow::bail!("unprepared neighbor terrain was joined"),
        Err(failure) => failure,
    };
    let failure = match MissingNeighborTerrainWorker::start(
        failure.prepared,
        streamer,
        session,
        post_inputs.clone(),
        0,
        std::collections::BTreeMap::new(),
    ) {
        Ok(_) => anyhow::bail!("zero-sized neighbor terrain batch was accepted"),
        Err(failure) => failure,
    };
    let mut prepared = failure.prepared;
    let mut post_inputs = post_inputs;
    let mut before_count = 0;
    let mut batches = 0;
    loop {
        let mut terrain_worker = MissingNeighborTerrainWorker::start(
            prepared,
            streamer,
            session,
            post_inputs.clone(),
            2,
            std::collections::BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        if advanced_tick && batches == 0 {
            advance_saved_play_tick(runtime, session, streamer)?;
            post_inputs = MissingGenerationPostprocessingInputs::capture(session)?;
        }
        let deadline = Instant::now() + Duration::from_secs(180);
        let (result, needs_replay) = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(result) = terrain_worker.try_result(streamer, session, &post_inputs)? {
                match result {
                    MissingNeighborStartPreparationResult::Completed(result) => {
                        break (result, false);
                    }
                    MissingNeighborStartPreparationResult::NeedsTickReplay(result) => {
                        break (result, true);
                    }
                }
            }
            ensure!(
                Instant::now() < deadline,
                "neighbor terrain preparation timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        ensure!(
            needs_replay == (advanced_tick && batches == 0),
            "wrong neighbor terrain timing result"
        );
        prepared = if needs_replay {
            let (paused, live) = result.into_replay_parts(streamer, session, &post_inputs)?;
            let mut replay = MissingGenerationPausedTickReplayWorker::start(
                paused,
                streamer,
                session,
                post_inputs.clone(),
            )
            .map_err(|failure| failure.error)?;
            let deadline = Instant::now() + Duration::from_secs(180);
            let replayed = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingGenerationPausedTickReplayResult::Completed(replayed) => {
                            break replayed;
                        }
                        MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                            return Err(error);
                        }
                        _ => anyhow::bail!("neighbor terrain tick replay returned another result"),
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "neighbor terrain tick replay timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            let (paused, replayed_ticks) = replayed
                .into_checked_parts(streamer, session, &post_inputs)
                .map_err(|failure| failure.error)?;
            crate::generation_staging::discard_async(replayed_ticks);
            live.bind_replayed(paused, streamer, session, post_inputs.clone())?
        } else {
            result
        };
        ensure!(
            Arc::ptr_eq(&before_terrain, &prepared.terrain_snapshot()),
            "neighbor terrain replaced the completed snapshot"
        );
        let terrain = prepared
            .prepared_terrain()
            .context("neighbor terrain draft missing")?;
        let count = terrain.generated().len() + terrain.resumed().len();
        ensure!(
            count > before_count && count - before_count <= 2,
            "neighbor terrain batch did not respect its limit"
        );
        before_count = count;
        batches += 1;
        if terrain.remaining() == 0 {
            break;
        }
    }
    let terrain = prepared
        .prepared_terrain()
        .context("neighbor terrain draft missing")?;
    ensure!(
        batches > 1 && !terrain.generated().is_empty(),
        "neighbor terrain did not resume in bounded batches"
    );
    if expected_saved_source.is_some() {
        let resumed = ChunkPos { x: 25, z: 20 };
        ensure!(
            terrain.resumed().contains(&resumed) && terrain.resumed_terrain(resumed).is_some(),
            "saved biome-stage terrain was not resumed"
        );
        let saved = ChunkPos { x: 25, z: 22 };
        ensure!(
            terrain
                .saved()
                .iter()
                .any(|&(position, stage)| position == saved
                    && stage == native_session::worldgen::schedule::GenerationStage::Terrain),
            "saved completed terrain was not retained"
        );
    }
    let unstructured = *terrain
        .unstructured()
        .iter()
        .find(|position| position.z <= 18)
        .context("no independent unstructured neighbor terrain")?;
    let generated = terrain
        .new_terrain(unstructured)
        .context("new neighbor terrain missing")?;
    compare_private_generated_terrain_with_java(game, unstructured, generated)?;
    let expected_world = generated.world().clone();
    let expected_flags = generated.fluid_postprocessing().to_vec();
    let expected_marks = generated.carver_postprocessing().cloned();
    let expected_generated = terrain.generated().to_vec();
    let expected_resumed = terrain.resumed().to_vec();
    let expected_saved = terrain.saved().to_vec();
    let before_ticks = prepared.postprocessing_ticks();
    let restored = prepared.restored_terrain();
    let mut expected_saved_world = restored.world().clone();
    let mut saved_checks = Vec::new();
    for &(position, status) in &expected_saved {
        ensure!(
            !session.has_resident_or_parked_chunk(position),
            "saved terrain comparison requires an unedited source"
        );
        let chunk = Arc::make_mut(
            expected_saved_world
                .chunks
                .get_mut(&position)
                .context("saved terrain source is missing")?,
        );
        chunk.block_light_correct = false;
        for section in chunk.sections.values_mut() {
            let section = Arc::make_mut(section);
            section.block_light = None;
            section.sky_light = None;
        }
        let maps = restored
            .heightmaps()
            .get(&position)
            .context("saved maps missing")?;
        let mut heights = Vec::new();
        for (saved_kind, mob_kind) in [
            (SavedMap::WorldSurface, MobMap::WorldSurface),
            (SavedMap::OceanFloor, MobMap::OceanFloor),
            (SavedMap::MotionBlocking, MobMap::MotionBlocking),
            (
                SavedMap::MotionBlockingNoLeaves,
                MobMap::MotionBlockingNoLeaves,
            ),
        ] {
            for z in 0..16 {
                for x in 0..16 {
                    heights.push((mob_kind, x, z, maps.first_available(saved_kind, x, z)));
                }
            }
        }
        let marks = restored
            .postprocessing()
            .get(&position)
            .context("saved marks missing")?
            .clone();
        saved_checks.push((position, status, heights, marks));
    }
    eprintln!(
        "prepared {} new, {} resumed and {} saved neighbor terrain chunks in {batches} batches; unstructured {unstructured:?}",
        terrain.generated().len(),
        terrain.resumed().len(),
        terrain.saved().len()
    );
    let failure = match MissingNeighborTerrainWorker::start(
        prepared,
        streamer,
        session,
        post_inputs.clone(),
        2,
        std::collections::BTreeMap::new(),
    ) {
        Ok(_) => anyhow::bail!("completed neighbor terrain was prepared twice"),
        Err(failure) => failure,
    };
    let mut prepared = failure.prepared;
    if expected_saved.is_empty() {
        prepared.reject_neighbor_join_after_preparation()?;
        ensure!(
            !prepared.terrain_joined()
                && prepared.expanded_live_guard_count() == 0
                && prepared.prepared_terrain().is_some()
                && Arc::ptr_eq(&before_terrain, &prepared.terrain_snapshot())
                && prepared.postprocessing_ticks() == before_ticks
                && prepared.is_current(streamer, session, &post_inputs),
            "cancelled neighbor join changed the paused generation"
        );
    }
    let mut join =
        MissingNeighborTerrainJoinWorker::start(prepared, streamer, session, post_inputs.clone())
            .map_err(|failure| failure.error)?;
    if advanced_tick {
        advance_saved_play_tick(runtime, session, streamer)?;
        post_inputs = MissingGenerationPostprocessingInputs::capture(session)?;
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    let (joined, needs_replay) = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(result) = join.try_result(streamer, session, &post_inputs)? {
            match result {
                MissingNeighborTerrainJoinResult::Completed(joined) => break (joined, false),
                MissingNeighborTerrainJoinResult::NeedsTickReplay(joined) => break (joined, true),
                MissingNeighborTerrainJoinResult::Failed {
                    error, prepared, ..
                } => {
                    ensure!(
                        Arc::ptr_eq(&before_terrain, &prepared.terrain_snapshot()),
                        "failed join replaced the original terrain"
                    );
                    return Err(error.context("neighbor terrain join failed"));
                }
            }
        }
        ensure!(Instant::now() < deadline, "neighbor terrain join timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        needs_replay == advanced_tick,
        "wrong neighbor join timing result"
    );
    let prepared = if needs_replay {
        let (paused, live) = joined.into_replay_parts(streamer, session, &post_inputs)?;
        let mut replay = MissingGenerationPausedTickReplayWorker::start(
            paused,
            streamer,
            session,
            post_inputs.clone(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let replayed = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                match result {
                    MissingGenerationPausedTickReplayResult::Completed(replayed) => break replayed,
                    MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                        return Err(error);
                    }
                    _ => anyhow::bail!("neighbor join tick replay returned another result"),
                }
            }
            ensure!(
                Instant::now() < deadline,
                "neighbor join tick replay timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let (paused, replayed_ticks) = replayed
            .into_checked_parts(streamer, session, &post_inputs)
            .map_err(|failure| failure.error)?;
        crate::generation_staging::discard_async(replayed_ticks);
        live.bind_replayed(paused, streamer, session, post_inputs.clone())?
    } else {
        joined
    };
    ensure!(prepared.terrain_joined(), "neighbor terrain was not joined");
    ensure!(
        prepared.expanded_live_guard_count() == 1,
        "joined terrain lost its expanded live guards"
    );
    ensure!(
        prepared.is_current(streamer, session, &post_inputs),
        "joined terrain lost its live or spawn proofs"
    );
    if !advanced_tick {
        ensure!(
            prepared.postprocessing_ticks() == before_ticks,
            "join changed prior ticks"
        );
    }
    let expanded = prepared.terrain_snapshot();
    ensure!(
        before_terrain.chunks.iter().all(|(position, old)| {
            expanded
                .chunks
                .get(position)
                .is_some_and(|new| Arc::ptr_eq(old, new))
        }),
        "join replaced a previously captured chunk"
    );
    ensure!(
        expected_generated
            .iter()
            .chain(&expected_resumed)
            .chain(expected_saved.iter().map(|(position, _)| position))
            .all(|position| expanded.chunks.contains_key(position)),
        "joined terrain is missing a prepared chunk"
    );
    for (position, status, heights, marks) in saved_checks {
        let expected = expanded
            .chunk_fingerprint(&expected_saved_world, position)
            .context("saved terrain registry is missing")?;
        let actual = expanded
            .chunk_fingerprint(&expanded, position)
            .context("joined saved terrain is missing")?;
        ensure!(expected == actual, "joined saved terrain changed");
        ensure!(
            prepared.saved_stage(position) == Some(status),
            "saved stage changed"
        );
        for (kind, x, z, expected) in heights {
            let actual = prepared.terrain().primed_mob_spawn_height(
                position.x * 16 + x,
                position.z * 16 + z,
                kind,
            )?;
            ensure!(
                actual == expected,
                "saved heightmap changed at {position:?} {x},{z}"
            );
        }
        ensure!(
            match (
                marks.as_ref(),
                prepared.terrain().carver_postprocessing(position)
            ) {
                (Some(expected), Some(actual)) => expected.sections() == actual.sections(),
                (None, None) => true,
                _ => false,
            },
            "joined saved postprocessing marks changed"
        );
    }
    let expected_fingerprint = expanded
        .chunk_fingerprint(&expected_world, unstructured)
        .context("Java-checked terrain registry is missing")?;
    let joined_fingerprint = expanded
        .chunk_fingerprint(&expanded, unstructured)
        .context("joined terrain fingerprint is missing")?;
    ensure!(
        expected_fingerprint == joined_fingerprint,
        "joined chunk differs from the Java-checked terrain"
    );
    ensure!(
        prepared.terrain().fluid_postprocessing(unstructured) == Some(expected_flags.as_slice())
            && match (
                expected_marks.as_ref(),
                prepared.terrain().carver_postprocessing(unstructured)
            ) {
                (Some(expected), Some(actual)) => expected.sections() == actual.sections(),
                (None, None) => true,
                _ => false,
            },
        "joined terrain changed fluid postprocessing"
    );
    let mut prepared = prepared;
    let mut attempted = std::collections::BTreeSet::new();
    loop {
        let ready = prepared.ready_features();
        let Some(position) = ready
            .iter()
            .copied()
            .find(|position| *position == prepared.neighbor())
            .or_else(|| ready.first().copied())
        else {
            if attempted.is_empty() {
                eprintln!("no neighbor feature is ready after joining terrain");
            }
            break;
        };
        ensure!(
            attempted.insert(position),
            "completed neighbor feature remained ready"
        );
        use crate::chunk_stream::feature_worker::{
            MissingNeighborFeatureResult, MissingNeighborFeatureWorker,
        };
        let before_feature = prepared.terrain_snapshot();
        let before_feature_ticks = prepared.postprocessing_ticks();
        let mut worker = MissingNeighborFeatureWorker::start(
            prepared,
            streamer,
            session,
            post_inputs.clone(),
            position,
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let (result, needs_replay, completed) = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(result) = worker.try_result(streamer, session, &post_inputs)? {
                break match result {
                    MissingNeighborFeatureResult::Completed {
                        prepared,
                        placements,
                    } => {
                        eprintln!(
                            "neighbor {position:?} completed {} feature placements",
                            placements.len()
                        );
                        (prepared, false, true)
                    }
                    MissingNeighborFeatureResult::NeedsTickReplay {
                        prepared,
                        placements,
                    } => {
                        eprintln!(
                            "neighbor {position:?} completed {} feature placements before tick replay",
                            placements.len()
                        );
                        (prepared, true, true)
                    }
                    MissingNeighborFeatureResult::Failed {
                        prepared,
                        error,
                        needs_tick_replay,
                    } => {
                        ensure!(
                            Arc::ptr_eq(&before_feature, &prepared.terrain_snapshot())
                                && prepared.postprocessing_ticks() == before_feature_ticks,
                            "failed neighbor features changed the paused pass"
                        );
                        eprintln!("neighbor {position:?} features remain incomplete: {error:#}");
                        (prepared, needs_tick_replay, false)
                    }
                };
            }
            ensure!(
                Instant::now() < deadline,
                "neighbor feature worker timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        prepared = if needs_replay {
            let (paused, live) = result.into_replay_parts(streamer, session, &post_inputs)?;
            let mut replay = MissingGenerationPausedTickReplayWorker::start(
                paused,
                streamer,
                session,
                post_inputs.clone(),
            )
            .map_err(|failure| failure.error)?;
            let deadline = Instant::now() + Duration::from_secs(180);
            let replayed = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingGenerationPausedTickReplayResult::Completed(replayed) => {
                            break replayed;
                        }
                        MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                            return Err(error);
                        }
                        _ => anyhow::bail!("neighbor feature replay returned another result"),
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "neighbor feature tick replay timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            let (paused, replayed_ticks) = replayed
                .into_checked_parts(streamer, session, &post_inputs)
                .map_err(|failure| failure.error)?;
            crate::generation_staging::discard_async(replayed_ticks);
            live.bind_replayed(paused, streamer, session, post_inputs.clone())?
        } else {
            result
        };
        ensure!(
            prepared.is_current(streamer, session, &post_inputs),
            "neighbor feature worker lost its live inputs"
        );
        if !completed {
            break;
        }
    }
    let duplicate = match MissingNeighborTerrainJoinWorker::start(
        prepared,
        streamer,
        session,
        post_inputs.clone(),
    ) {
        Ok(_) => anyhow::bail!("neighbor terrain was joined twice"),
        Err(failure) => failure,
    };
    let prepared = duplicate.prepared;
    Ok((prepared, post_inputs))
}

/// Exercise the same holder assignment and tick executor used by gameplay;
/// intermediate generation must not complete a holder or modify the world.
fn verify_live_missing_terrain(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
    session: &mut native_session::loaded::LoadedSession,
    assignment: &crate::saved_full_stream::MissingHolderGeneration,
    captured: crate::chunk_stream::CapturedMissingGeneration,
    game: &std::path::Path,
    world_dir: &std::path::Path,
    world_guard: native_persistence::save::WorldSessionGuard,
    through_features: bool,
    expected_saved_source: Option<ChunkPos>,
) -> Result<()> {
    use crate::chunk_stream::{
        CapturedMissingNeighborDependencies, MissingGenerationBiomeWorker,
        MissingGenerationNeighborCaptureResult, MissingGenerationNeighborCaptureWorker,
        MissingGenerationObservedDraftWorker, MissingGenerationObservedSpawnWorker,
        MissingGenerationPausedTickReplayResult, MissingGenerationPausedTickReplayWorker,
        MissingGenerationPostprocessingInputs, MissingGenerationPostprocessingResult,
        MissingGenerationPostprocessingWorker, MissingGenerationPrepareWorker,
        MissingGenerationSaveWorker, MissingGenerationSpawnInputs,
        MissingGenerationStagedAssemblyWorker, MissingGenerationStagedFeatureWorker,
        MissingGenerationStagedLightWorker, MissingGenerationTerrainWorker,
        MissingNeighborBiomeWorker, MissingNeighborStartPreparationResult,
        MissingNeighborStartPreparationWorker, StagedLightOperation, StagedMissingFeatureResult,
        StagedMissingLightResult, StagedMissingObservedDraftResult,
    };
    use native_session::ticking_preparation::FullFutureResult;

    let target = assignment.position();
    let check = |runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
                 streamer: &crate::chunk_stream::ChunkStreamer,
                 session: &native_session::loaded::LoadedSession|
     -> Result<()> {
        let (bridge, holders) = runtime.generation_parts();
        ensure!(
            bridge.missing_generation_is_current(assignment, holders, streamer, session)?,
            "live generation assignment changed"
        );
        ensure!(
            holders.full_result(target) != Some(FullFutureResult::Full),
            "unfinished generation completed the holder"
        );
        Ok(())
    };
    check(runtime, streamer, session)?;
    let mut prepare =
        MissingGenerationPrepareWorker::start(captured, streamer, session, game.to_path_buf())
            .map_err(|failure| failure.error)?;
    let before = session.snapshot().tick;
    advance_saved_play_tick(runtime, session, streamer)?;
    ensure!(
        session.snapshot().tick == before + 1,
        "gameplay did not advance while generation inputs were prepared"
    );
    check(runtime, streamer, session)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut prepared = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(prepared) = prepare.try_result(streamer, session)? {
            break prepared;
        }
        ensure!(Instant::now() < deadline, "live generation setup timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut biomes = loop {
        match MissingGenerationBiomeWorker::start(prepared, streamer, session) {
            Ok(worker) => break worker,
            Err(failure) if failure.pending().is_some() => {
                ensure!(
                    Instant::now() < deadline,
                    "live terrain did not settle: {:#}",
                    failure.error
                );
                prepared = failure.prepared;
                advance_saved_play_tick(runtime, session, streamer)?;
                check(runtime, streamer, session)?;
            }
            Err(failure) => return Err(failure.error),
        }
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let biomed = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(biomed) = biomes.try_result(streamer, session)? {
            break biomed;
        }
        ensure!(Instant::now() < deadline, "live biome generation timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let biome = biomed
        .biome_chunk(target)
        .context("generated biome missing")?;
    compare_private_generated_biomes_with_java(game, target, &biome)?;
    let mut terrain = MissingGenerationTerrainWorker::start(
        biomed,
        streamer,
        session,
        1,
        std::collections::BTreeMap::new(),
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let generated = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(generated) = terrain.try_result(streamer, session)? {
            break generated;
        }
        ensure!(
            Instant::now() < deadline,
            "live terrain generation timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        generated.generated() == [target],
        "requested terrain was not generated"
    );
    check(runtime, streamer, session)?;
    ensure!(
        !session.has_resident_or_parked_chunk(target),
        "partial terrain entered the session"
    );
    if !through_features {
        crate::generation_staging::discard_async(generated);
        return Ok(());
    }
    let mut generated = generated;
    while generated.remaining() > 0 {
        let remaining = generated.remaining();
        eprintln!("preparing {remaining} live terrain dependencies");
        let state = generated.into_checked_state(streamer, session)?;
        let mut worker = MissingGenerationTerrainWorker::start(
            state,
            streamer,
            session,
            4,
            std::collections::BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        generated = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(generated) = worker.try_result(streamer, session)? {
                break generated;
            }
            ensure!(Instant::now() < deadline, "live neighbor terrain timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        ensure!(
            generated.remaining() < remaining,
            "live terrain made no progress"
        );
    }
    let mut worker = MissingGenerationStagedAssemblyWorker::start(generated, streamer, session)
        .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let staged = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(staged) = worker.try_result(streamer, session)? {
            break staged;
        }
        ensure!(Instant::now() < deadline, "live staged assembly timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        staged.unfinished_features().contains(&target),
        "target features were not pending"
    );
    let (mut staged, observation, bound) = bind_test_observed_light(staged, streamer, session)?;
    ensure!(bound, "saved light could not be bound before features");
    let mut completed = Vec::new();
    while let Some(position) = staged.ready_features().first().copied() {
        let mut worker =
            MissingGenerationStagedFeatureWorker::start(staged, streamer, session, position)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let result = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(result) = worker.try_result(streamer, session)? {
                break result;
            }
            ensure!(
                Instant::now() < deadline,
                "live feature generation timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        match result {
            StagedMissingFeatureResult::Completed {
                terrain,
                position: finished,
                ..
            } => {
                ensure!(
                    finished == position,
                    "live feature worker returned another chunk"
                );
                staged = terrain;
                completed.push(position);
                ensure!(
                    staged.feature_order() == completed,
                    "live feature order changed"
                );
            }
            StagedMissingFeatureResult::Failed { error, .. } => {
                return Err(error.context(format!("live features failed for {position:?}")));
            }
        }
    }
    ensure!(
        staged.unfinished_features().is_empty(),
        "live features could not advance"
    );
    ensure!(completed.contains(&target), "target features did not run");
    eprintln!("prepared live features for {} chunks", completed.len());
    let mut initialized = Vec::new();
    loop {
        let next = staged
            .snapshot()
            .chunks
            .keys()
            .copied()
            .find(|&pos| staged.ready_queued_light(pos, StagedLightOperation::Initialize));
        let Some(position) = next else { break };
        let mut worker = MissingGenerationStagedLightWorker::start(
            staged,
            streamer,
            session,
            position,
            StagedLightOperation::Initialize,
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        staged = loop {
            runtime.update(session, streamer, Duration::ZERO)?;
            check(runtime, streamer, session)?;
            if let Some(result) = worker.try_result(streamer, session)? {
                match result {
                    StagedMissingLightResult::Completed {
                        terrain,
                        position: finished,
                        operation,
                        visible,
                    } => {
                        ensure!(
                            finished == position
                                && operation == StagedLightOperation::Initialize
                                && visible.is_none(),
                            "unexpected live light initialization result"
                        );
                        break terrain;
                    }
                    StagedMissingLightResult::Failed { error, .. } => {
                        return Err(error.context(format!(
                            "live light initialization failed for {position:?}"
                        )));
                    }
                }
            }
            ensure!(
                Instant::now() < deadline,
                "live light initialization timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        initialized.push(position);
    }
    ensure!(
        initialized.contains(&target),
        "target light was not initialized"
    );
    eprintln!(
        "initialized live light for {} generated chunks",
        initialized.len()
    );
    ensure!(
        staged.ready_queued_light(target, StagedLightOperation::Propagate),
        "target light dependencies are incomplete"
    );
    let mut worker = MissingGenerationStagedLightWorker::start(
        staged,
        streamer,
        session,
        target,
        StagedLightOperation::Propagate,
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let (staged, propagated) = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(result) = worker.try_result(streamer, session)? {
            match result {
                StagedMissingLightResult::Completed {
                    terrain,
                    position,
                    operation,
                    visible,
                } => {
                    ensure!(
                        position == target && operation == StagedLightOperation::Propagate,
                        "unexpected live light propagation result"
                    );
                    let visible = visible.context("propagated light is missing")?;
                    ensure!(
                        visible.complete_column(target).is_some(),
                        "light column is missing"
                    );
                    break (terrain, visible);
                }
                StagedMissingLightResult::Failed { error, .. } => {
                    return Err(error.context("live light propagation failed"));
                }
            }
        }
        ensure!(
            Instant::now() < deadline,
            "live light propagation timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    eprintln!("propagated private live light for {target:?}");
    let mut worker =
        MissingGenerationObservedDraftWorker::start(staged, streamer, session, target, 0)
            .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let (staged, draft) = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(result) = worker.try_result(streamer, session)? {
            match result {
                StagedMissingObservedDraftResult::Completed {
                    terrain,
                    position,
                    draft,
                } => {
                    ensure!(position == target, "draft worker returned another chunk");
                    break (terrain, draft);
                }
                StagedMissingObservedDraftResult::Failed { error, .. } => return Err(error),
            }
        }
        ensure!(Instant::now() < deadline, "observed light draft timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    let document = draft.document();
    ensure!(
        matches!(document.value.get("Status"), Some(native_persistence::nbt::Tag::String(value)) if value.matches("minecraft:light")),
        "draft has wrong status"
    );
    let Some(native_persistence::nbt::Tag::List { values, .. }) = document.value.get("sections")
    else {
        anyhow::bail!("draft sections are missing")
    };
    let column = propagated
        .complete_column(target)
        .context("propagated column is missing")?;
    for (name, layers) in [
        ("BlockLight", column.block_layers()),
        ("SkyLight", column.sky_layers()),
    ] {
        for (&y, layer) in layers {
            let section = values
                .iter()
                .find(|value| value.get("Y") == Some(&native_persistence::nbt::Tag::Byte(y as i8)))
                .context("draft light section missing")?;
            ensure!(
                matches!(section.get(name), Some(native_persistence::nbt::Tag::ByteArray(bytes)) if bytes.as_slice() == layer.as_ref().as_slice()),
                "draft light differs from propagated engine"
            );
        }
    }
    eprintln!("drafted observed light for {target:?}");
    check(runtime, streamer, session)?;
    ensure!(
        !session.has_resident_or_parked_chunk(target),
        "partial features entered the session"
    );
    ensure!(
        staged.is_current(streamer, session),
        "bound light was stale"
    );
    let inputs = MissingGenerationSpawnInputs::capture(session)?;
    let player_uuid = inputs.player_uuid.context("test player UUID is missing")?;
    ensure!(
        session.player_uuid() == Some(player_uuid),
        "spawn input captured a different player"
    );
    let duplicate = match MissingGenerationObservedSpawnWorker::start(
        staged,
        streamer,
        session,
        vec![target, target],
        inputs.clone(),
    ) {
        Ok(_) => anyhow::bail!("duplicate observed spawn positions were accepted"),
        Err(failure) => failure,
    };
    ensure!(
        duplicate.error.to_string().contains("distinct"),
        "unexpected duplicate spawn error"
    );
    let mut changed_inputs = inputs.clone();
    changed_inputs.spawn_mobs = !changed_inputs.spawn_mobs;
    let stale = match MissingGenerationObservedSpawnWorker::start(
        duplicate.terrain,
        streamer,
        session,
        vec![target],
        changed_inputs,
    ) {
        Ok(_) => anyhow::bail!("stale observed spawn inputs were accepted"),
        Err(failure) => failure,
    };
    ensure!(
        stale.error.to_string().contains("stale"),
        "unexpected stale error"
    );
    let mut worker = MissingGenerationObservedSpawnWorker::start(
        stale.terrain,
        streamer,
        session,
        vec![target],
        inputs.clone(),
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let spawned = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(spawned) = worker.try_result(streamer, session, &inputs)? {
            break spawned;
        }
        ensure!(
            Instant::now() < deadline,
            "observed spawn generation timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    ensure!(
        spawned.is_current(streamer, session, &inputs),
        "observed spawn was stale"
    );
    ensure!(
        spawned.reserves_uuid(player_uuid),
        "observed spawn did not reserve the player UUID"
    );
    let [spawn] = spawned.spawns() else {
        anyhow::bail!("observed spawn worker returned the wrong number of chunks")
    };
    ensure!(
        spawn.position() == target,
        "observed spawn returned another chunk"
    );
    if inputs.spawn_mobs {
        ensure!(
            matches!(
                spawn,
                crate::fresh_generation::existing::CapturedCompletedSpawn::Planned(_)
            ),
            "enabled world generation skipped creature planning"
        );
    } else {
        ensure!(
            matches!(
                spawn,
                crate::fresh_generation::existing::CapturedCompletedSpawn::Empty(_)
            ),
            "disabled world generation produced a creature plan"
        );
    }
    ensure!(
        matches!(spawn.document().value.get("Status"), Some(native_persistence::nbt::Tag::String(value)) if value.matches("minecraft:spawn")),
        "spawn draft has wrong status"
    );
    ensure!(
        spawn.document().value.get("structures") == document.value.get("structures"),
        "spawn draft lost structure data"
    );
    eprintln!(
        "completed observed spawn for {target:?}, mobs enabled: {}",
        inputs.spawn_mobs
    );
    check(runtime, streamer, session)?;
    ensure!(
        !session.has_resident_or_parked_chunk(target),
        "private spawn entered the session"
    );
    let mut changed_inputs = inputs.clone();
    changed_inputs.spawn_mobs = !changed_inputs.spawn_mobs;
    ensure!(
        !spawned.is_current(streamer, session, &changed_inputs),
        "changed spawn rules retained an observed result"
    );
    let (spawned, error) = match spawned.into_postprocessing(streamer, session, &changed_inputs) {
        Ok(_) => anyhow::bail!("stale observed spawn was accepted for postprocessing"),
        Err(failure) => failure,
    };
    ensure!(
        error.to_string().contains("stale"),
        "unexpected transition error"
    );
    let mut spawned = spawned
        .into_postprocessing(streamer, session, &inputs)
        .map_err(|(_, error)| error)?;
    let mut changed_player = player_uuid;
    changed_player[0] ^= 1;
    session.set_player_uuid(Some(changed_player));
    let changed_player_inputs = MissingGenerationSpawnInputs::capture(session)?;
    ensure!(
        spawned
            .rebase_inputs(streamer, session, &changed_player_inputs)
            .is_err(),
        "spawn was rebased after the player identity changed"
    );
    session.set_player_uuid(Some(player_uuid));
    ensure!(
        spawned.is_current(streamer, session, &inputs),
        "restoring the player invalidated the spawn"
    );
    let spawned = spawned.verify_observed_fresh_workers_rejected(streamer, session, target)?;
    let post_inputs = MissingGenerationPostprocessingInputs::capture(session)?;
    ensure!(post_inputs.spawn == inputs, "postprocessing inputs differ");
    let failure = match MissingGenerationPostprocessingWorker::start(
        spawned,
        streamer,
        session,
        vec![target, target],
        post_inputs.clone(),
    ) {
        Ok(_) => anyhow::bail!("duplicate postprocessing target was accepted"),
        Err(failure) => failure,
    };
    ensure!(
        failure.error.to_string().contains("distinct"),
        "unexpected postprocessing error"
    );
    let mut worker = MissingGenerationPostprocessingWorker::start(
        failure.spawned,
        streamer,
        session,
        vec![target],
        post_inputs.clone(),
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let result = loop {
        runtime.update(session, streamer, Duration::ZERO)?;
        check(runtime, streamer, session)?;
        if let Some(result) = worker.try_result(streamer, session, &post_inputs)? {
            break result;
        }
        ensure!(
            Instant::now() < deadline,
            "observed postprocessing timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    match result {
        MissingGenerationPostprocessingResult::Completed(completed) => {
            ensure!(
                completed.is_current(streamer, session, &post_inputs),
                "postprocessing was stale"
            );
            ensure!(
                completed.targets() == [target],
                "postprocessing target differs"
            );
            let failure = match MissingGenerationSaveWorker::start(
                completed,
                streamer,
                session,
                post_inputs.clone(),
                0,
                |_| Ok(()),
            ) {
                Ok(_) => anyhow::bail!("unreconciled observed generation was accepted for saving"),
                Err(failure) => failure,
            };
            ensure!(
                failure.error.to_string().contains("reconciliation"),
                "unexpected save error"
            );
            session.end_terrain_observation(&observation)?;
            ensure!(
                failure
                    .postprocessed
                    .is_current(streamer, session, &post_inputs)
                    != bound,
                "ended observation invalidated the wrong postprocessed terrain"
            );
            crate::generation_staging::discard_async(failure.postprocessed);
            eprintln!("completed observed postprocessing for {target:?}");
        }
        MissingGenerationPostprocessingResult::NeedsChunk { paused, position } => {
            ensure!(
                paused.waiting_neighbor() == Some(position),
                "waiting neighbor differs"
            );
            ensure!(
                paused.is_current(streamer, session, &post_inputs),
                "paused postprocessing was stale"
            );
            eprintln!(
                "waiting neighbor generation stages: {:?}",
                paused.waiting_neighbor_progress()
            );
            let mut stale_inputs = post_inputs.clone();
            stale_inputs.next_sub_tick += 1;
            let stale = match MissingGenerationPostprocessingWorker::resume(
                paused,
                streamer,
                session,
                stale_inputs,
            ) {
                Ok(_) => anyhow::bail!("stale paused postprocessing was resumed"),
                Err(failure) => failure,
            };
            ensure!(
                stale.error.to_string().contains("stale"),
                "unexpected stale retry error"
            );
            let incomplete = match MissingGenerationPostprocessingWorker::resume(
                stale.paused,
                streamer,
                session,
                post_inputs.clone(),
            ) {
                Ok(_) => anyhow::bail!("unprepared neighbor was accepted"),
                Err(failure) => failure,
            };
            ensure!(
                incomplete
                    .error
                    .to_string()
                    .contains("dependencies are incomplete"),
                "unexpected neighbor retry error"
            );
            let paused = incomplete.paused;
            ensure!(
                paused.waiting_neighbor() == Some(position)
                    && paused.is_current(streamer, session, &post_inputs),
                "failed retry changed the paused pass"
            );
            let wrong_dimension = match MissingGenerationNeighborCaptureWorker::start_opening(
                paused,
                streamer,
                session,
                post_inputs.clone(),
                world_dir.to_path_buf(),
                DimensionId::parse("the_nether")?,
                world_guard.clone(),
            ) {
                Ok(_) => anyhow::bail!("neighbor capture accepted another dimension"),
                Err(failure) => failure,
            };
            ensure!(
                wrong_dimension.error.to_string().contains("dimension"),
                "unexpected dimension error"
            );
            let mut cancelled = MissingGenerationNeighborCaptureWorker::start_opening(
                wrong_dimension.paused,
                streamer,
                session,
                post_inputs.clone(),
                world_dir.to_path_buf(),
                DimensionId::parse("overworld")?,
                world_guard.clone(),
            )
            .map_err(|failure| failure.error)?;
            cancelled.cancel();
            let deadline = Instant::now() + Duration::from_secs(180);
            let paused = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = cancelled.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingGenerationNeighborCaptureResult::Cancelled { paused } => {
                            break paused;
                        }
                        _ => anyhow::bail!("cancelled neighbor capture returned another result"),
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "neighbor capture cancellation timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            ensure!(
                paused.is_current(streamer, session, &post_inputs),
                "cancelled capture lost the paused pass"
            );
            let mut capture = MissingGenerationNeighborCaptureWorker::start_opening(
                paused,
                streamer,
                session,
                post_inputs.clone(),
                world_dir.to_path_buf(),
                DimensionId::parse("overworld")?,
                world_guard,
            )
            .map_err(|failure| failure.error)?;
            // With mob spawning disabled, the completed empty spawn has no
            // clock-dependent plan. Advance the live session while the disk
            // capture runs and retain its result across a tick replay.
            let advanced_tick = !post_inputs.spawn.spawn_mobs;
            let post_inputs = if advanced_tick {
                advance_saved_play_tick(runtime, session, streamer)?;
                MissingGenerationPostprocessingInputs::capture(session)?
            } else {
                post_inputs
            };
            let deadline = Instant::now() + Duration::from_secs(180);
            let (captured, needs_replay) = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = capture.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingGenerationNeighborCaptureResult::Completed(captured) => {
                            break (captured, false);
                        }
                        MissingGenerationNeighborCaptureResult::NeedsTickReplay(captured) => {
                            break (captured, true);
                        }
                        MissingGenerationNeighborCaptureResult::Failed { error, .. } => {
                            return Err(error);
                        }
                        _ => anyhow::bail!("neighbor capture returned another result"),
                    }
                }
                ensure!(Instant::now() < deadline, "neighbor capture timed out");
                std::thread::sleep(Duration::from_millis(5));
            };
            ensure!(
                needs_replay == advanced_tick,
                "wrong neighbor capture timing result"
            );
            ensure!(captured.neighbor() == position, "captured another neighbor");
            let added = captured.added_positions().count();
            ensure!(added > 0, "expanded neighbor sources were not captured");
            let (paused, schedule, extension) = if needs_replay {
                let (paused, schedule, extension) =
                    captured.into_replay_parts(streamer, session, &post_inputs)?;
                let mut replay = MissingGenerationPausedTickReplayWorker::start(
                    paused,
                    streamer,
                    session,
                    post_inputs.clone(),
                )
                .map_err(|failure| failure.error)?;
                let deadline = Instant::now() + Duration::from_secs(180);
                let replayed = loop {
                    runtime.update(session, streamer, Duration::ZERO)?;
                    check(runtime, streamer, session)?;
                    if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                        match result {
                            MissingGenerationPausedTickReplayResult::Completed(replayed) => {
                                break replayed;
                            }
                            MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                                return Err(error);
                            }
                            _ => anyhow::bail!("paused tick replay returned another result"),
                        }
                    }
                    ensure!(Instant::now() < deadline, "paused tick replay timed out");
                    std::thread::sleep(Duration::from_millis(5));
                };
                let (paused, replayed_ticks) = replayed
                    .into_checked_parts(streamer, session, &post_inputs)
                    .map_err(|failure| failure.error)?;
                crate::generation_staging::discard_async(replayed_ticks);
                eprintln!("retained {added} neighbor dependencies through live tick replay");
                (paused, schedule, extension)
            } else {
                ensure!(
                    captured.is_current(streamer, session, &post_inputs),
                    "neighbor capture was stale"
                );
                captured.into_checked_parts(streamer, session, &post_inputs)?
            };
            ensure!(
                schedule.required(position)
                    == Some(native_session::worldgen::schedule::GenerationStage::Spawn),
                "neighbor spawn stage was not requested"
            );
            ensure!(
                extension.additions().len() == added,
                "neighbor capture coverage changed"
            );
            ensure!(
                paused.waiting_neighbor() == Some(position),
                "capture changed the paused callback"
            );
            eprintln!("captured {added} additional dependencies for {position:?}");
            let captured = CapturedMissingNeighborDependencies::bind_replayed_parts(
                paused,
                schedule,
                extension,
                streamer,
                session,
                post_inputs.clone(),
            )?;
            let begin = Instant::now();
            let mut prepare = MissingNeighborStartPreparationWorker::start(
                captured,
                streamer,
                session,
                post_inputs.clone(),
            )
            .map_err(|failure| failure.error)?;
            eprintln!("captured expanded live inputs in {:?}", begin.elapsed());
            let post_inputs = if advanced_tick {
                advance_saved_play_tick(runtime, session, streamer)?;
                MissingGenerationPostprocessingInputs::capture(session)?
            } else {
                post_inputs
            };
            let deadline = Instant::now() + Duration::from_secs(180);
            let (prepared, needs_replay) = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = prepare.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingNeighborStartPreparationResult::Completed(prepared) => {
                            break (prepared, false);
                        }
                        MissingNeighborStartPreparationResult::NeedsTickReplay(prepared) => {
                            break (prepared, true);
                        }
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "neighbor structure starts timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            ensure!(
                needs_replay == advanced_tick,
                "wrong prepared start timing result"
            );
            ensure!(prepared.neighbor() == position, "prepared another neighbor");
            ensure!(
                prepared.added_positions().len() == added,
                "source coverage changed"
            );
            if let Some(saved) = expected_saved_source {
                ensure!(
                    prepared
                        .saved_positions()
                        .contains(&native_persistence::world::ChunkPos {
                            x: saved.x,
                            z: saved.z,
                        }),
                    "saved neighbor source was not restored"
                );
            }
            let start_count = prepared.prepared_starts().len();
            ensure!(
                start_count >= added,
                "additional structure starts are missing"
            );
            let prepared = if needs_replay {
                let (paused, live) = prepared.into_replay_parts(streamer, session, &post_inputs)?;
                let mut replay = MissingGenerationPausedTickReplayWorker::start(
                    paused,
                    streamer,
                    session,
                    post_inputs.clone(),
                )
                .map_err(|failure| failure.error)?;
                let deadline = Instant::now() + Duration::from_secs(180);
                let replayed = loop {
                    runtime.update(session, streamer, Duration::ZERO)?;
                    check(runtime, streamer, session)?;
                    if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                        match result {
                            MissingGenerationPausedTickReplayResult::Completed(replayed) => {
                                break replayed;
                            }
                            MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                                return Err(error);
                            }
                            _ => {
                                anyhow::bail!("expanded paused tick replay returned another result")
                            }
                        }
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "expanded paused tick replay timed out"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                };
                let (paused, replayed_ticks) = replayed
                    .into_checked_parts(streamer, session, &post_inputs)
                    .map_err(|failure| failure.error)?;
                crate::generation_staging::discard_async(replayed_ticks);
                live.bind_replayed(paused, streamer, session, post_inputs.clone())?
            } else {
                prepared
            };
            ensure!(
                prepared.is_current(streamer, session, &post_inputs),
                "prepared starts are stale"
            );
            let previous_biome = prepared
                .biome_chunk(target)
                .context("completed target biome missing")?;
            let mut stale_inputs = post_inputs.clone();
            stale_inputs.next_sub_tick += 1;
            let failure = match MissingNeighborBiomeWorker::start(
                prepared,
                streamer,
                session,
                stale_inputs,
            ) {
                Ok(_) => anyhow::bail!("stale neighbor biome inputs were accepted"),
                Err(failure) => failure,
            };
            ensure!(
                failure.error.to_string().contains("stale"),
                "unexpected biome error"
            );
            let mut biome_worker = MissingNeighborBiomeWorker::start(
                failure.prepared,
                streamer,
                session,
                post_inputs.clone(),
            )
            .map_err(|failure| failure.error)?;
            let post_inputs = if advanced_tick {
                advance_saved_play_tick(runtime, session, streamer)?;
                MissingGenerationPostprocessingInputs::capture(session)?
            } else {
                post_inputs
            };
            let deadline = Instant::now() + Duration::from_secs(180);
            let (prepared, needs_replay) = loop {
                runtime.update(session, streamer, Duration::ZERO)?;
                check(runtime, streamer, session)?;
                if let Some(result) = biome_worker.try_result(streamer, session, &post_inputs)? {
                    match result {
                        MissingNeighborStartPreparationResult::Completed(prepared) => {
                            break (prepared, false);
                        }
                        MissingNeighborStartPreparationResult::NeedsTickReplay(prepared) => {
                            break (prepared, true);
                        }
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "neighbor biome preparation timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            ensure!(
                needs_replay == advanced_tick,
                "wrong neighbor biome timing result"
            );
            let prepared = if needs_replay {
                let (paused, live) = prepared.into_replay_parts(streamer, session, &post_inputs)?;
                let mut replay = MissingGenerationPausedTickReplayWorker::start(
                    paused,
                    streamer,
                    session,
                    post_inputs.clone(),
                )
                .map_err(|failure| failure.error)?;
                let deadline = Instant::now() + Duration::from_secs(180);
                let replayed = loop {
                    runtime.update(session, streamer, Duration::ZERO)?;
                    check(runtime, streamer, session)?;
                    if let Some(result) = replay.try_result(streamer, session, &post_inputs)? {
                        match result {
                            MissingGenerationPausedTickReplayResult::Completed(replayed) => {
                                break replayed;
                            }
                            MissingGenerationPausedTickReplayResult::Failed { error, .. } => {
                                return Err(error);
                            }
                            _ => {
                                anyhow::bail!("neighbor biome tick replay returned another result")
                            }
                        }
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "neighbor biome tick replay timed out"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                };
                let (paused, replayed_ticks) = replayed
                    .into_checked_parts(streamer, session, &post_inputs)
                    .map_err(|failure| failure.error)?;
                crate::generation_staging::discard_async(replayed_ticks);
                live.bind_replayed(paused, streamer, session, post_inputs.clone())?
            } else {
                prepared
            };
            ensure!(
                Arc::ptr_eq(
                    &previous_biome,
                    &prepared
                        .biome_chunk(target)
                        .context("completed target biome disappeared")?
                ),
                "completed target biome was replaced"
            );
            let work = prepared
                .prepared_biomes()
                .context("neighbor biomes missing")?;
            ensure!(
                !work.references.is_empty() && !work.generated.is_empty(),
                "neighbor references or generated biomes missing"
            );
            let generated_position = if expected_saved_source.is_some() {
                let restored = ChunkPos { x: 26, z: 20 };
                let generated = ChunkPos { x: 26, z: 21 };
                ensure!(
                    work.restored.contains(&restored) && work.generated.contains(&generated),
                    "saved biome and reference stages were not resumed correctly"
                );
                let biome = prepared
                    .biome_chunk(restored)
                    .context("saved biome missing")?;
                ensure!(
                    biome
                        .values()
                        .iter()
                        .all(|id| id.namespace == "minecraft" && id.path == "plains"),
                    "saved biome palette changed"
                );
                generated
            } else {
                work.generated[0]
            };
            let generated_biome = prepared
                .biome_chunk(generated_position)
                .context("generated neighbor biome missing")?;
            compare_private_generated_biomes_with_java(game, generated_position, &generated_biome)?;
            eprintln!(
                "prepared {} neighbor references, {} generated and {} restored biomes",
                work.references.len(),
                work.generated.len(),
                work.restored.len()
            );
            let failure = match MissingNeighborBiomeWorker::start(
                prepared,
                streamer,
                session,
                post_inputs.clone(),
            ) {
                Ok(_) => anyhow::bail!("completed neighbor biomes were prepared twice"),
                Err(failure) => failure,
            };
            let prepared = failure.prepared;
            let (prepared, post_inputs) = verify_expanded_neighbor_terrain(
                runtime,
                streamer,
                session,
                &check,
                prepared,
                post_inputs,
                advanced_tick,
                expected_saved_source,
                game,
            )?;
            let guard_probe = prepared
                .added_positions()
                .iter()
                .find(|pos| {
                    (i64::from(pos.x) - i64::from(target.x)).abs() > 3
                        || (i64::from(pos.z) - i64::from(target.z)).abs() > 3
                })
                .map(|pos| ChunkPos { x: pos.x, z: pos.z })
                .context("no added source outside the original biome radius")?;
            let (paused, live) = prepared.into_checked_parts(streamer, session, &post_inputs)?;
            ensure!(
                paused.expanded_live_guard_count() == 1,
                "paused generation lost its expanded live guards"
            );
            ensure!(
                paused.waiting_neighbor() == Some(position),
                "preparation changed the paused callback"
            );
            ensure!(
                paused
                    .waiting_neighbor_progress()
                    .is_some_and(|(required, completed, _)| {
                        required == Some(native_session::worldgen::schedule::GenerationStage::Spawn)
                            && completed.is_some_and(|stage| {
                                stage < native_session::worldgen::schedule::GenerationStage::Spawn
                            })
                    }),
                "unfinished neighbor was marked spawn-complete"
            );
            let prepared = live.bind_replayed(paused, streamer, session, post_inputs.clone())?;
            eprintln!("prepared {start_count} additional structure starts for {position:?}");
            let (mut paused, live) =
                prepared.into_checked_parts(streamer, session, &post_inputs)?;
            crate::generation_staging::discard_async(live);
            session.queue_poi_chunk(guard_probe, native_session::loaded::SavedPoiData::Missing);
            ensure!(
                paused.original_inputs_current_without_expansion(streamer, session, &post_inputs),
                "guard test unexpectedly invalidated the original capture"
            );
            ensure!(
                !paused.is_current(streamer, session, &post_inputs),
                "joined generation ignored changed expanded inputs"
            );
            session.end_terrain_observation(&observation)?;
            ensure!(
                !paused.original_inputs_current_without_expansion(streamer, session, &post_inputs),
                "ended observation did not invalidate the original capture"
            );
            crate::generation_staging::discard_async(paused);
            eprintln!("observed postprocessing for {target:?} waits for {position:?}");
        }
        MissingGenerationPostprocessingResult::Failed { error, .. } => return Err(error),
        _ => anyhow::bail!("unexpected observed postprocessing result"),
    }
    check(runtime, streamer, session)?;
    ensure!(
        !session.has_resident_or_parked_chunk(target),
        "private postprocessing entered the session"
    );
    Ok(())
}

#[test]
#[ignore = "requires the generated seed -1 portal fixture and Minecraft 26.3"]
fn saved_holder_missing_chunk_starts_real_generation_without_completing_early() -> Result<()> {
    verify_saved_holder_missing_generation(false, None)
}

#[test]
#[ignore = "requires the private seed -1 portal fixture; kelp and bubble fluid ticks remain incomplete"]
fn saved_holder_missing_chunk_generates_after_play_ticks() -> Result<()> {
    verify_saved_holder_missing_generation(true, None)
}

#[test]
#[ignore = "requires the private seed -1 portal fixture and missing-neighbor generation"]
fn saved_holder_generates_specific_ocean_neighbor_after_play_ticks() -> Result<()> {
    verify_saved_holder_missing_generation(true, Some(ChunkPos { x: 22, z: 20 }))
}

fn verify_saved_holder_missing_generation(
    advance_ticks: bool,
    required_target: Option<ChunkPos>,
) -> Result<()> {
    use crate::{
        chunk_stream::{
            MissingGenerationBiomeWorker, MissingGenerationPrepareWorker,
            MissingGenerationTerrainWorker,
        },
        saved_full_stream::SavedFullStream,
    };
    use native_persistence::chunk_tickets::TicketKind;
    use native_session::{
        distance_updates::DistanceUpdates, loading_holders::LoadingHolders,
        simulation_player::PlayerSimulation, simulation_tickets::SimulationTickets,
        ticking_preparation::FullFutureResult,
    };

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let fixture = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        fixture != root && fixture.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("saved-holder-generation-")
        .tempdir_in(&root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    if let Some(target) = required_target {
        omit_private_test_terrain_chunk(&path, target)?;
    }
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let dimension = DimensionId::parse("overworld")?;
    let reader = WorldReader::open_for_session(&path, dimension.clone())?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader.session_guard().context("test world lock missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: Some((20, 20)),
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        ..
    } = *prepared;
    let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
    let center = if advance_ticks {
        ChunkPos { x: 21, z: 20 }
    } else {
        // The no-tick case exercises a fully missing generation area.
        ChunkPos { x: 1_000, z: 1_000 }
    };
    player.add_ticket(center, TicketKind::Forced, 32);
    let mut updates = DistanceUpdates::default();
    let mut holders = LoadingHolders::new()?;
    assert!(updates.run(&mut player, &mut holders)?);
    assert!(!updates.run(&mut player, &mut holders)?);
    let mut bridge = SavedFullStream::start(path, dimension, lock, &session, &holders)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut play_ticks = 0;
    let mut next_tick = Instant::now();
    let mut other_assignments = Vec::new();
    let generation = loop {
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        bridge.defer_unavailable(4_096);
        bridge.retire_deferred(&mut holders, 32)?;
        if advance_ticks
            && (required_target.is_none() || play_ticks < 20 || Instant::now() >= next_tick)
        {
            session.update(Duration::from_millis(50));
            play_ticks += 1;
            if required_target.is_some() && play_ticks >= 20 {
                next_tick = Instant::now() + Duration::from_millis(50);
            }
        }
        let deferred: BTreeSet<_> = bridge.deferred_positions().collect();
        if (!advance_ticks || play_ticks >= 20)
            && let Some(generation) =
                bridge.begin_missing_generation(&holders, &streamer, &session)?
        {
            assert!(
                deferred.contains(&generation.position()),
                "generation did not take the request retained by the play queue"
            );
            if required_target.is_some_and(|target| target != generation.position()) {
                other_assignments.push(generation);
                continue;
            }
            break generation;
        }
        ensure!(
            Instant::now() < deadline,
            "missing holder request timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let target = generation.position();
    eprintln!("generating holder-requested missing chunk {target:?} after {play_ticks} ticks");
    assert_ne!(holders.full_result(target), Some(FullFutureResult::Full));
    let mut capture = bridge
        .start_missing_capture(generation, &holders, &streamer, &session)
        .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let captured = loop {
        // The event loop keeps servicing other holder requests while the
        // generation worker temporarily reserves the world's disk reads.
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        if let Some(captured) = capture.try_result(&bridge, &holders, &streamer, &session)? {
            break captured;
        }
        ensure!(Instant::now() < deadline, "holder capture timed out");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(captured.targets(), &[target]);
    let generation = capture.into_generation();
    assert!(bridge.missing_generation_is_current(&generation, &holders, &streamer, &session)?);
    let mut prepare =
        MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
            .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let prepared = loop {
        if let Some(prepared) = prepare.try_result(&streamer, &session)? {
            break prepared;
        }
        ensure!(
            Instant::now() < deadline,
            "holder generation setup timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(bridge.missing_generation_is_current(&generation, &holders, &streamer, &session)?);
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut prepared = prepared;
    let mut pending_retries = 0;
    let mut biomes = loop {
        match MissingGenerationBiomeWorker::start(prepared, &streamer, &session) {
            Ok(worker) => break worker,
            Err(failure) if advance_ticks && failure.pending().is_some() => {
                ensure!(
                    Instant::now() < deadline,
                    "pending streamed terrain did not settle: {:#}",
                    failure.error
                );
                prepared = failure.prepared;
                pending_retries += 1;
                bridge.service(&mut holders, &mut streamer, &mut session)?;
                session.update(Duration::from_millis(50));
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(failure) => return Err(failure.error),
        }
    };
    if pending_retries > 0 {
        eprintln!("retried biome capture after {pending_retries} pending tick(s)");
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    let biomed = loop {
        if let Some(biomed) = biomes.try_result(&streamer, &session)? {
            break biomed;
        }
        ensure!(
            Instant::now() < deadline,
            "holder biome generation timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(bridge.missing_generation_is_current(&generation, &holders, &streamer, &session)?);
    let biome = biomed
        .biome_chunk(target)
        .context("generated biome missing")?;
    compare_private_generated_biomes_with_java(&game, target, &biome)?;
    let mut terrain = MissingGenerationTerrainWorker::start(
        biomed,
        &streamer,
        &session,
        1,
        std::collections::BTreeMap::new(),
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let generated = loop {
        if let Some(generated) = terrain.try_result(&streamer, &session)? {
            break generated;
        }
        ensure!(
            Instant::now() < deadline,
            "holder terrain generation timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(generated.generated(), &[target]);
    assert!(bridge.missing_generation_is_current(&generation, &holders, &streamer, &session)?);
    assert!(!session.has_resident_or_parked_chunk(target));
    assert_ne!(holders.full_result(target), Some(FullFutureResult::Full));
    crate::generation_staging::discard_async(generated);
    assert!(bridge.end_missing_generation(generation, true)?);
    for assignment in other_assignments {
        bridge.end_missing_generation(assignment, false)?;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        bridge.defer_unavailable(4_096);
        bridge.retire_deferred(&mut holders, 32)?;
        if bridge
            .unavailable_positions()
            .any(|position| position == target)
        {
            break;
        }
        ensure!(Instant::now() < deadline, "missing chunk rescan timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_ne!(holders.full_result(target), Some(FullFutureResult::Full));
    assert!(
        bridge
            .deferred_positions()
            .any(|position| position == target)
    );
    assert!(player.remove_ticket(center, TicketKind::Forced, 32));
    while updates.run(&mut player, &mut holders)? {}
    bridge.retire_deferred(&mut holders, 4_096)?;
    assert!(
        !bridge
            .deferred_positions()
            .any(|position| position == target),
        "a demoted holder retained its missing generation request"
    );
    bridge.return_pending(&mut holders)?;
    Ok(())
}

#[test]
#[ignore = "requires a private generated 26.3 test world"]
fn generated_world_prepares_missing_terrain_while_saved_chunks_wait() -> Result<()> {
    check_generated_world_with_waiting_saved_chunks(false, None)
}

#[test]
#[ignore = "requires a private generated 26.3 test world"]
fn generated_world_tracks_light_before_features_while_saved_chunks_wait() -> Result<()> {
    check_generated_world_with_waiting_saved_chunks(true, None)
}

#[test]
#[ignore = "requires a private generated 26.3 test world"]
fn generated_world_tracks_light_for_geode_neighbor() -> Result<()> {
    check_generated_world_with_waiting_saved_chunks(true, Some(ChunkPos { x: 27, z: 24 }))
}

fn check_generated_world_with_waiting_saved_chunks(
    bind_light_early: bool,
    selected_holder: Option<ChunkPos>,
) -> Result<()> {
    use crate::chunk_stream::{
        ChunkStreamer, MissingGenerationAssemblyWorker, MissingGenerationBiomeWorker,
        MissingGenerationCaptureWorker, MissingGenerationPrepareWorker,
        MissingGenerationStagedAssemblyWorker, MissingGenerationStagedFeatureWorker,
        MissingGenerationStagedLightWorker, MissingGenerationTargets,
        MissingGenerationTerrainWorker, PreparedMissingGeneration, StagedLightOperation,
        StagedMissingFeatureResult, StagedMissingLightResult,
    };

    fn prepare_missing(
        path: &std::path::Path,
        game: &std::path::Path,
        lock: &native_persistence::save::WorldSessionGuard,
        targets: MissingGenerationTargets,
        streamer: &ChunkStreamer,
        session: &native_session::loaded::LoadedSession,
    ) -> Result<PreparedMissingGeneration> {
        let reader =
            WorldReader::open_with_session(path, DimensionId::parse("overworld")?, lock.clone())?;
        let mut capture =
            MissingGenerationCaptureWorker::start(targets, streamer, session, reader)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let captured = loop {
            if let Some(result) = capture
                .try_result(streamer, session)
                .context("missing generation capture failed")?
            {
                break result;
            }
            ensure!(
                Instant::now() < deadline,
                "missing generation capture timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        let mut prepare =
            MissingGenerationPrepareWorker::start(captured, streamer, session, game.to_path_buf())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if let Some(result) = prepare
                .try_result(streamer, session)
                .context("missing generation preparation failed")?
            {
                return Ok(result);
            }
            ensure!(
                Instant::now() < deadline,
                "missing generation setup timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let fixture = private_play_save_world()?;
    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let copy = tempfile::Builder::new()
        .prefix("observed-light-binding-")
        .tempdir_in(root)?;
    let path = copy.path().join("world");
    copy_private_world(&fixture, &path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader
        .session_guard()
        .context("test world session lock is missing")?;
    drop(reader);
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut streamer,
        ..
    } = *prepared;
    if let Some(position) = selected_holder {
        let mut dependencies = session.holder_dependencies().as_ref().clone();
        dependencies.insert(position);
        session.set_holder_dependencies(
            &lock.read_stamp()?,
            &DimensionId::parse("overworld")?,
            Arc::new(dependencies),
        )?;
    }
    let select_targets =
        |streamer: &ChunkStreamer, session: &native_session::loaded::LoadedSession| {
            if let Some(position) = selected_holder {
                streamer.first_missing_holder_generation_target(session, [position])
            } else {
                streamer.missing_generation_targets(session, 1)
            }
        };
    let deadline = Instant::now() + Duration::from_secs(20);
    let targets = loop {
        streamer.service(&mut session)?;
        session.update(Duration::from_millis(50));
        streamer.service(&mut session)?;
        let snapshot = session.snapshot();
        let world = std::sync::Arc::clone(snapshot.world.loaded().context("world missing")?);
        let center = session.player_chunk().context("player chunk missing")?;
        let capture_error = session.capture_generation_terrain(&world, [center]).err();
        let blocked = capture_error.as_ref().is_some_and(|error| {
            let detail = format!("{error:#}");
            detail.contains("saved chunk preparation could not be preserved")
                || detail.contains("saved postprocessing is still waiting for its holder")
        });
        if blocked
            && session.pending_stream_data_positions().is_empty()
            && let Some(targets) = select_targets(&streamer, &session)
            && !targets.targets().is_empty()
        {
            break targets;
        }
        if Instant::now() >= deadline {
            let targets =
                select_targets(&streamer, &session).map(|targets| targets.targets().to_vec());
            anyhow::bail!(
                "saved preparation or missing target not observed: center={center:?}, \
                 tick={}, capture_error={:?}, pending_data={:?}, pending_stream={:?}, targets={targets:?}",
                snapshot.tick,
                capture_error.map(|error| format!("{error:#}")),
                session.pending_stream_data_positions(),
                session.pending_stream_positions(),
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let mut target = targets.targets()[0];
    eprintln!("preparing missing chunk {target:?} beside the generated world");
    let mut prepared = prepare_missing(&path, &game, &lock, targets, &streamer, &session)?;
    // A nearby streamed miss can arrive after selection. Retry the prepared
    // inputs after a tick, or recapture when that tick changes the selection.
    let pending_neighbor = {
        use native_session::worldgen::schedule::GenerationStage;
        let snapshot = session.snapshot();
        let world = snapshot.world.loaded().context("world missing")?;
        world
            .chunks
            .keys()
            .copied()
            .find(|pos| {
                let distance = (i64::from(pos.x) - i64::from(target.x))
                    .abs()
                    .max((i64::from(pos.z) - i64::from(target.z)).abs());
                distance != 0
                    && usize::try_from(distance)
                        .ok()
                        .and_then(|radius| GenerationStage::Full.accumulated().get(radius))
                        .is_some_and(|stage| *stage >= GenerationStage::Biomes)
            })
            .context("no resident biome dependency for pending-stream test")?
    };
    session.queue_missing_chunk(pending_neighbor);
    let mut pending_retries = 0;
    let mut stale_restarts = 0;
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut biomes = loop {
        match MissingGenerationBiomeWorker::start(prepared, &streamer, &session) {
            Ok(worker) => break worker,
            Err(failure) if failure.pending().is_some() => {
                ensure!(
                    Instant::now() < deadline,
                    "streamed terrain did not settle: {:#}",
                    failure.error
                );
                prepared = failure.prepared;
                pending_retries += 1;
                session.update(Duration::from_millis(50));
                streamer.service(&mut session)?;
            }
            Err(failure)
                if pending_retries > 0
                    && failure.error.to_string() == "prepared missing generation is stale"
                    && !failure.prepared.is_current(&streamer, &session) =>
            {
                ensure!(
                    Instant::now() < deadline,
                    "stale capture retry timed out after {stale_restarts} recaptures"
                );
                stale_restarts += 1;
                let observed = failure.prepared.targets().to_vec();
                crate::generation_staging::discard_async(failure.prepared);
                let targets = select_targets(&streamer, &session)
                    .context("no current missing generation observation")?;
                target = *targets
                    .targets()
                    .first()
                    .context("no current missing target")?;
                eprintln!("discarded stale targets {observed:?}, recapturing {target:?}");
                prepared = prepare_missing(&path, &game, &lock, targets, &streamer, &session)?;
            }
            Err(failure) => {
                let observed = failure.prepared.targets().to_vec();
                let current =
                    select_targets(&streamer, &session).map(|targets| targets.targets().to_vec());
                return Err(failure.error.context(format!(
                    "biome start failed after {pending_retries} retries: observed={observed:?}, \
                     current={current:?}, pending={:?}",
                    session.pending_stream_positions()
                )));
            }
        }
    };
    if pending_retries > 0 {
        eprintln!("retried biome capture after {pending_retries} pending tick(s)");
    }
    ensure!(
        pending_retries > 0,
        "pending streamed dependency was not retried"
    );
    let deadline = Instant::now() + Duration::from_secs(120);
    let biomed = loop {
        if let Some(result) = biomes
            .try_result(&streamer, &session)
            .context("missing biome generation failed")?
        {
            break result;
        }
        ensure!(
            Instant::now() < deadline,
            "missing biome generation timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(biomed.targets(), &[target]);
    let mut terrain = MissingGenerationTerrainWorker::start(
        biomed,
        &streamer,
        &session,
        1,
        std::collections::BTreeMap::new(),
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut generated = loop {
        if let Some(result) = terrain.try_result(&streamer, &session)? {
            break result;
        }
        ensure!(
            Instant::now() < deadline,
            "missing terrain generation timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(generated.generated(), &[target]);
    while generated.remaining() > 0 {
        let remaining = generated.remaining();
        eprintln!("preparing {remaining} additional terrain chunks");
        let state = generated.into_checked_state(&streamer, &session)?;
        let mut worker = MissingGenerationTerrainWorker::start(
            state,
            &streamer,
            &session,
            4,
            std::collections::BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        generated = loop {
            if let Some(result) = worker.try_result(&streamer, &session)? {
                break result;
            }
            ensure!(
                Instant::now() < deadline,
                "neighbor terrain generation timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        ensure!(
            generated.remaining() < remaining,
            "terrain generation made no progress"
        );
    }
    let rejected = match MissingGenerationAssemblyWorker::start(generated, &streamer, &session) {
        Ok(_) => anyhow::bail!("pending saved preparation unexpectedly passed the complete guard"),
        Err(failure) => failure,
    };
    let detail = format!("{:#}", rejected.error);
    ensure!(
        detail.contains("saved chunk preparation could not be preserved")
            || detail.contains("saved postprocessing is still waiting for its holder"),
        "unexpected complete-guard error: {detail}"
    );
    let mut assembly =
        MissingGenerationStagedAssemblyWorker::start(rejected.terrain, &streamer, &session)
            .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut staged = loop {
        if let Some(result) = assembly.try_result(&streamer, &session)? {
            break result;
        }
        ensure!(
            Instant::now() < deadline,
            "staged terrain assembly timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(staged.snapshot().chunks.contains_key(&target));
    let biomes = staged
        .biome_chunk(target)
        .context("generated biomes missing")?;
    compare_private_generated_biomes_with_java(&game, target, &biomes)?;
    let live = session.snapshot();
    let live_world = std::sync::Arc::clone(live.world.loaded().context("world missing")?);
    let mut early_observation = None;
    if bind_light_early {
        let (terrain, observation, bound) =
            bind_test_observed_light(staged, &streamer, &mut session)?;
        ensure!(bound, "early observed light binding was deferred");
        staged = terrain;
        early_observation = Some(observation);
        eprintln!("bound observed light before staged features");
    }
    let unfinished = staged.unfinished_features();
    ensure!(
        unfinished.contains(&target),
        "target features are not pending"
    );
    let mut completed = Vec::new();
    let mut placed = 0;
    while let Some(position) = staged.ready_features().first().copied() {
        let mut worker =
            MissingGenerationStagedFeatureWorker::start(staged, &streamer, &session, position)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let result = loop {
            if let Some(result) = worker.try_result(&streamer, &session)? {
                break result;
            }
            ensure!(
                Instant::now() < deadline,
                "staged feature generation timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        match result {
            StagedMissingFeatureResult::Completed {
                terrain,
                position: finished,
                placements,
            } => {
                assert_eq!(finished, position);
                assert!(!placements.is_empty());
                placed += placements.iter().filter(|&&result| result).count();
                completed.push(position);
                staged = terrain;
                assert_eq!(staged.feature_order(), completed);
                assert_eq!(
                    staged.completed_stage(position),
                    Some(native_session::worldgen::schedule::GenerationStage::Features)
                );
            }
            StagedMissingFeatureResult::Failed { error, .. } => {
                return Err(error.context(format!("staged features failed for {position:?}")));
            }
        }
    }
    assert_eq!(completed.len(), unfinished.len());
    assert!(staged.unfinished_features().is_empty());
    assert!(completed.contains(&target));
    assert!(placed > 0, "no selected feature returned success");
    let mut cart_ids = BTreeSet::new();
    for position in staged.snapshot().chunks.keys() {
        for entity in staged.recorded_generated_entities(*position)? {
            use native_persistence::nbt::Tag;
            if !matches!(entity.get("id"), Some(Tag::String(id)) if id.matches("minecraft:chest_minecart"))
            {
                continue;
            }
            let Some(Tag::IntArray(uuid)) = entity.get("UUID") else {
                anyhow::bail!("generated mineshaft minecart has no UUID")
            };
            let uuid: [i32; 4] = uuid.as_slice().try_into()?;
            ensure!(uuid[1] as u32 & 0xf000 == 0x4000, "wrong UUID version");
            ensure!(
                uuid[2] as u32 & 0xc000_0000 == 0x8000_0000,
                "wrong UUID variant"
            );
            ensure!(cart_ids.insert(uuid), "duplicate generated minecart UUID");
            ensure!(
                matches!(entity.get("LootTable"), Some(Tag::String(id)) if id.matches("minecraft:chests/abandoned_mineshaft")),
                "generated mineshaft minecart has the wrong loot table"
            );
        }
    }
    eprintln!(
        "prepared features for {} chunks; {placed} selected features returned success; {} mineshaft minecarts recorded",
        completed.len(),
        cart_ids.len()
    );
    // A synthetic empty engine must not be accepted for a loaded world.
    let (staged, observation, bound) = if let Some(observation) = early_observation {
        (staged, observation, true)
    } else {
        let failure = match MissingGenerationStagedLightWorker::start(
            staged,
            &streamer,
            &session,
            target,
            StagedLightOperation::Initialize,
        ) {
            Ok(_) => anyhow::bail!("light initialization accepted an unbound engine"),
            Err(failure) => failure,
        };
        ensure!(
            failure.error.to_string().contains("not bound"),
            "unexpected light error"
        );
        bind_test_observed_light(failure.terrain, &streamer, &mut session)?
    };
    if !bound {
        let snapshot = session.snapshot();
        let world = std::sync::Arc::clone(snapshot.world.loaded().context("world missing")?);
        assert!(std::sync::Arc::ptr_eq(&live_world, &world));
        assert!(
            session
                .capture_generation_terrain(&world, [target])
                .is_err()
        );
        session.end_terrain_observation(&observation)?;
        crate::generation_staging::discard_async(staged);
        return Ok(());
    }
    let failure = match MissingGenerationStagedLightWorker::start(
        staged,
        &streamer,
        &session,
        target,
        StagedLightOperation::Propagate,
    ) {
        Ok(_) => anyhow::bail!("uninitialized light propagation was accepted"),
        Err(failure) => failure,
    };
    ensure!(
        failure.error.to_string().contains("incomplete"),
        "unexpected light dependency error"
    );
    let mut worker = MissingGenerationStagedLightWorker::start(
        failure.terrain,
        &streamer,
        &session,
        target,
        StagedLightOperation::Initialize,
    )
    .map_err(|failure| failure.error)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let staged = loop {
        if let Some(result) = worker.try_result(&streamer, &session)? {
            match result {
                StagedMissingLightResult::Completed {
                    terrain,
                    position,
                    operation,
                    visible,
                } => {
                    assert_eq!(position, target);
                    assert_eq!(operation, StagedLightOperation::Initialize);
                    assert!(visible.is_none());
                    break terrain;
                }
                StagedMissingLightResult::Failed { error, .. } => return Err(error),
            }
        }
        ensure!(
            Instant::now() < deadline,
            "staged light initialization timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(
        staged.completed_stage(target),
        Some(native_session::worldgen::schedule::GenerationStage::InitializeLight)
    );
    let failure = match MissingGenerationStagedLightWorker::start(
        staged,
        &streamer,
        &session,
        target,
        StagedLightOperation::Propagate,
    ) {
        Ok(_) => anyhow::bail!("light propagation accepted uninitialized neighbors"),
        Err(failure) => failure,
    };
    ensure!(
        failure.error.to_string().contains("incomplete"),
        "unexpected neighbor light error"
    );
    let staged = failure.terrain;
    let snapshot = session.snapshot();
    let world = std::sync::Arc::clone(snapshot.world.loaded().context("world missing")?);
    assert!(std::sync::Arc::ptr_eq(&live_world, &world));
    assert!(
        session
            .capture_generation_terrain(&world, [target])
            .is_err()
    );
    if let Some(next) = completed.into_iter().find(|&position| {
        position != target && staged.ready_queued_light(position, StagedLightOperation::Initialize)
    }) {
        let mut cancelled = MissingGenerationStagedLightWorker::start(
            staged,
            &streamer,
            &session,
            next,
            StagedLightOperation::Initialize,
        )
        .map_err(|failure| failure.error)?;
        cancelled.cancel();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match cancelled.try_result(&streamer, &session) {
                Err(error) => {
                    ensure!(
                        error.to_string().contains("cancelled"),
                        "unexpected cancellation error"
                    );
                    eprintln!("cancelled staged light initialization for {next:?}");
                    break;
                }
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("cancelled light work returned a result"),
            }
            ensure!(
                Instant::now() < deadline,
                "cancelled light work did not finish"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

fn compare_private_generated_terrain_with_java(
    game: &std::path::Path,
    target: ChunkPos,
    actual: &native_session::worldgen::MaterializedTerrain,
) -> Result<()> {
    use std::{collections::BTreeMap, process::Command};

    let oracle = tempfile::tempdir()?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
        )).join("bin");
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let mut paths = vec![version.join("26.3.jar"), oracle.path().to_path_buf()];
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
    let source = oracle.path().join("TerrainChunkOracle.java");
    std::fs::write(
        &source,
        include_str!("../../session/tests/java/TerrainChunkOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java terrain oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("TerrainChunkOracle")
        .args([
            "overworld".to_owned(),
            "-1".to_owned(),
            target.x.to_string(),
            target.z.to_string(),
        ])
        .output()?;
    ensure!(
        output.status.success(),
        "Java terrain oracle failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let output = std::str::from_utf8(&output.stdout)?;
    let mut palette = Vec::new();
    let mut columns = BTreeMap::new();
    let mut marks = None;
    let mut ordered = BTreeMap::new();
    let mut carvers = false;
    for line in output.lines() {
        if let Some(stage) = line.strip_prefix("S ") {
            carvers = stage == "carvers";
        } else if let Some(line) = line.strip_prefix("L ") {
            let (index, value) = line.split_once(' ').context("invalid Java block palette")?;
            ensure!(
                index.parse::<usize>()? == palette.len(),
                "invalid Java palette index"
            );
            let (name, properties) = value.split_once('|').context("invalid Java block state")?;
            let properties = properties
                .split(';')
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    let (key, value) = entry
                        .split_once('=')
                        .context("invalid Java block property")?;
                    Ok((key.to_owned(), value.to_owned()))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            palette.push(BlockState {
                name: name.to_owned(),
                properties,
            });
        } else if carvers {
            if let Some(line) = line.strip_prefix("P ") {
                let mut fields = line.splitn(3, ' ');
                let x: i32 = fields.next().context("Java column X missing")?.parse()?;
                let z: i32 = fields.next().context("Java column Z missing")?.parse()?;
                let values = fields
                    .next()
                    .context("Java column data missing")?
                    .split(',')
                    .map(str::parse)
                    .collect::<std::result::Result<Vec<usize>, _>>()?;
                ensure!(
                    (0..16).contains(&x)
                        && (0..16).contains(&z)
                        && columns.insert((x, z), values).is_none(),
                    "invalid Java terrain column"
                );
            } else if line == "F" || line.starts_with("F ") {
                let words = line
                    .split_whitespace()
                    .skip(1)
                    .map(|word| u64::from_str_radix(word, 16))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    marks.replace(words).is_none(),
                    "duplicate Java terrain marks"
                );
            } else if let Some(line) = line.strip_prefix("O ") {
                let mut fields = line.split_whitespace();
                let section: usize = fields
                    .next()
                    .context("Java mark section missing")?
                    .parse()?;
                let values = fields
                    .map(|value| value.parse::<u16>().map(|value| value as i16))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    ordered.insert(section, values).is_none(),
                    "duplicate Java mark section"
                );
            }
        }
    }
    ensure!(
        actual.min_y() == -64 && actual.height() == 384 && columns.len() == 256,
        "Java terrain dimensions or columns differ"
    );
    let marks = marks.context("Java terrain marks missing")?;
    let height = actual.height() as usize;
    for z in 0..16i32 {
        for x in 0..16i32 {
            let column = columns
                .get(&(x, z))
                .context("Java terrain column missing")?;
            ensure!(column.len() == height, "Java terrain column height differs");
            for (y, &index) in column.iter().enumerate() {
                let block = actual
                    .world()
                    .block(
                        target.x * 16 + x,
                        actual.min_y() + y as i32,
                        target.z * 16 + z,
                    )
                    .context("generated terrain block missing")?;
                ensure!(
                    Some(block) == palette.get(index),
                    "terrain differs at {target:?} ({x}, {}, {z}): Rust {block:?}, Java {:?}",
                    actual.min_y() + y as i32,
                    palette.get(index)
                );
                let index = ((z as usize * 16 + x as usize) * height) + y;
                let marked = marks
                    .get(index / 64)
                    .is_some_and(|word| word & (1u64 << (index % 64)) != 0);
                ensure!(
                    actual.fluid_postprocessing().get(index) == Some(&marked),
                    "terrain fluid mark differs at {target:?} ({x}, {}, {z})",
                    actual.min_y() + y as i32
                );
            }
        }
    }
    let sections = actual
        .carver_postprocessing()
        .context("ordered carver marks missing")?
        .sections();
    for (index, section) in sections.iter().enumerate() {
        ensure!(
            section.as_slice() == ordered.get(&index).map(Vec::as_slice).unwrap_or(&[]),
            "ordered terrain marks differ in section {index}"
        );
    }
    ensure!(
        ordered.keys().all(|&index| index < sections.len()),
        "unexpected Java mark section"
    );
    eprintln!(
        "compared {} terrain blocks and fluid marks with Java for {target:?}",
        256 * height
    );
    Ok(())
}

fn compare_private_generated_biomes_with_java(
    game: &std::path::Path,
    target: ChunkPos,
    actual: &native_session::worldgen::QuartBiomeChunk,
) -> Result<()> {
    use std::process::Command;
    let oracle = tempfile::tempdir()?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let mut paths = vec![version.join("26.3.jar"), oracle.path().to_path_buf()];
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
    let source = oracle.path().join("GeneratedMissingBiomeOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/GeneratedMissingBiomeOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java biome oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("GeneratedMissingBiomeOracle")
        .args(["-1".to_owned(), target.x.to_string(), target.z.to_string()])
        .output()?;
    ensure!(
        output.status.success(),
        "Java biome oracle failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let output = std::str::from_utf8(&output.stdout)?;
    let header = output
        .lines()
        .find_map(|line| line.strip_prefix("V "))
        .context("Java biome height missing")?;
    let mut bounds = header.split_whitespace();
    let min_y: i32 = bounds.next().context("minimum height missing")?.parse()?;
    let height: i32 = bounds.next().context("height missing")?.parse()?;
    ensure!(
        height > 0 && height % 4 == 0 && bounds.next().is_none(),
        "invalid Java biome height"
    );
    ensure!(
        actual.chunk_position() == [target.x, target.z]
            && actual.min_y() == min_y
            && actual.height() == height,
        "generated biome bounds differ"
    );
    let mut columns = BTreeSet::new();
    let quart_height = (height / 4) as usize;
    for row in output.lines().filter_map(|line| line.strip_prefix("B ")) {
        let mut fields = row.split_whitespace();
        let x: usize = fields.next().context("biome X missing")?.parse()?;
        let z: usize = fields.next().context("biome Z missing")?.parse()?;
        ensure!(
            x < 4 && z < 4 && columns.insert((x, z)),
            "invalid biome column"
        );
        for y in 0..quart_height {
            let expected = fields.next().context("Java biome missing")?;
            let biome = &actual.values()[(z * 4 + x) * quart_height + y];
            ensure!(
                format!("{}:{}", biome.namespace, biome.path) == expected,
                "biome differs at {target:?}, local ({x}, {y}, {z})"
            );
        }
        ensure!(fields.next().is_none(), "extra Java biome values");
    }
    ensure!(columns.len() == 16, "Java biome columns are incomplete");
    eprintln!(
        "compared {} generated biome samples with Java for {target:?}",
        16 * quart_height
    );
    Ok(())
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and long-running world generation"]
fn generated_world_saved_full_chunk_can_resume_postprocessing() -> Result<()> {
    verify_generated_portal_play_save(0, true)
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and long-running world generation"]
fn generated_world_saved_ticking_future_uses_full_neighbors() -> Result<()> {
    if let Some(path) = std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD") {
        let root = std::fs::canonicalize(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
        )?;
        let path = std::fs::canonicalize(path)?;
        ensure!(
            path.starts_with(&root),
            "test world is outside the private test directory"
        );
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let reader = WorldReader::open_for_session(&path, DimensionId::parse("overworld")?)?;
        let lock = reader
            .session_guard()
            .context("test world session lock is missing")?;
        drop(reader);
        return verify_saved_ticking(&path, &game, lock);
    }
    verify_generated_portal_play_save_inner(0, false, true, false, None)
}

fn verify_generated_portal_play_save(
    additional_ticks: u64,
    check_saved_postprocessing: bool,
) -> Result<()> {
    verify_generated_portal_play_save_inner(
        additional_ticks,
        check_saved_postprocessing,
        false,
        false,
        None,
    )
}

fn verify_generated_portal_play_save_inner(
    additional_ticks: u64,
    check_saved_postprocessing: bool,
    check_saved_ticking: bool,
    mine_ground: bool,
    random_seed: Option<(i32, i64)>,
) -> Result<()> {
    ensure!(
        !mine_ground || (!check_saved_postprocessing && !check_saved_ticking),
        "mining requires a playable world"
    );
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let test_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
    std::fs::create_dir_all(&test_root)?;
    let parent = tempfile::Builder::new()
        .prefix("portal-play-save-")
        .tempdir_in(test_root)?;
    let parent_path = parent.path().to_path_buf();
    let mut settings = crate::world_creation::WorldCreationSettings::new("Test".into());
    settings.seed = crate::chat_input::ChatInput::field("-1");
    if additional_ticks != 0 && random_seed.is_none() {
        // Keep this test focused on scheduled fluid and block ticks. Default
        // random ticks still need complete sky-light and neighboring chunks.
        settings.game_rules.random_tick_speed = 0;
    }
    let mut targets = BTreeSet::from([
        ChunkPos { x: 20, z: 19 },
        ChunkPos { x: 21, z: 19 },
        ChunkPos { x: 28, z: 24 },
    ]);
    if check_saved_ticking {
        // Complete the eight surrounding chunks while leaving the center
        // deferred. Unrequested generated neighbors are not necessarily FULL.
        targets.clear();
        for dz in -1..=1 {
            for dx in -1..=1 {
                if dx != 0 || dz != 0 {
                    targets.insert(ChunkPos {
                        x: 20 + dx,
                        z: 20 + dz,
                    });
                }
            }
        }
    }
    let options = InitialWorldOptions {
        staging_parent: parent_path.clone(),
        border: SavedWorldBorder::default(),
        player_random_seed: 1234,
        ceiling_spawn_height: None,
        mesh_revision: 1,
        biome_blend: 0,
        last_played_ms: 123,
        region_timestamp: 1,
    };
    let mut pipeline = InitialWorldPipeline::start_with_additional_targets(
        settings.freeze(game.clone(), None),
        options,
        targets.clone(),
    )?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(900);
    let mut next_report = start + Duration::from_secs(30);
    let world = loop {
        match pipeline.poll() {
            Some(InitialWorldResult::Ready {
                generation,
                world,
                player_area,
            }) => {
                let area = player_area?;
                ensure!(
                    area.missing.is_empty() && area.deferred.is_empty(),
                    "initial player area is incomplete"
                );
                let processed = generation
                    .postprocessed
                    .as_ref()
                    .context("postprocessing missing")?;
                ensure!(
                    targets.is_subset(&processed.region.chunks),
                    "required chunks were not postprocessed"
                );
                break world;
            }
            Some(InitialWorldResult::Failed { error, .. }) => return Err(error),
            Some(InitialWorldResult::Cancelled { .. }) => {
                anyhow::bail!("initial generation cancelled")
            }
            None => {}
        }
        let now = Instant::now();
        if now >= next_report {
            eprintln!(
                "portal play-save after {:?}: {:?}",
                now - start,
                pipeline.progress()
            );
            next_report = now + Duration::from_secs(30);
        }
        ensure!(now < deadline, "initial world generation timed out");
        std::thread::sleep(Duration::from_millis(20));
    };
    let (_, stage) = world.into_parts();
    let published = stage.publish(&parent_path, "Test", "New World")?;
    let path = published.path.clone();
    let lock = published.session().clone();
    if check_saved_postprocessing {
        return verify_saved_postprocessing(&path, &game, lock);
    }
    if check_saved_ticking {
        let result = verify_saved_ticking(&path, &game, lock);
        if result.is_err() || std::env::var_os("RECRAFT_KEEP_GENERATED_WORLD").is_some() {
            let kept = parent.keep();
            eprintln!("kept private ticking test world: {}", kept.display());
        }
        return result;
    }
    let mining = if mine_ground {
        MiningScenario::Ground
    } else {
        MiningScenario::None
    };
    let result =
        verify_portal_play_save_scenario(&path, &game, lock, additional_ticks, random_seed, mining);
    if result.is_err() && std::env::var_os("RECRAFT_KEEP_FAILED_GENERATED_WORLD").is_some() {
        let kept = parent.keep();
        eprintln!("kept private failed test world: {}", kept.display());
    }
    result
}

fn verify_saved_ticking(
    path: &std::path::Path,
    game: &std::path::Path,
    lock: native_persistence::save::WorldSessionGuard,
) -> Result<()> {
    use native_session::{
        loaded::BuildBounds,
        ticking_preparation::{
            FullFuture, FullFutureId, FullFutureResult, TickingFutureState, TickingPreparation,
            ticking_dependencies,
        },
        worldgen::{
            GeneratedLavaRules,
            saved_postprocessing::{SavedPostprocessingInputs, dispatch_saved_ticking},
        },
    };
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_with_session(path, dimension.clone(), lock)?;
    let mut resources = native_resources::packs::ResourceStack::open(game)?;
    let ids = resources.vanilla_block_ids()?;
    let registry = resources.vanilla_generated_block_registry()?;
    let defaults = registry.default_states();
    let game_time = reader.game_time()?;
    let rules = reader.fluid_game_rules()?;
    let mut failures = Vec::new();
    let mut marked = 0;
    let mut incomplete = 0;
    for saved in reader.saved_chunk_positions(RegionStore::Terrain)? {
        let Some(chunk) = reader.read_chunk(saved.x, saved.z)? else {
            continue;
        };
        if !chunk.is_full() {
            continue;
        }
        let Some(post) = chunk.document.value.get("PostProcessing") else {
            continue;
        };
        if matches!(post, native_persistence::nbt::Tag::List { values, .. } if values.is_empty()) {
            continue;
        }
        let marks = native_persistence::postprocessing::decode(post, -64, 384)?;
        if marks.sections().iter().all(Vec::is_empty) {
            continue;
        }
        marked += 1;
        let area = reader.read_area(saved, 1)?;
        if area.chunks.len() != 9 || area.chunks.values().any(|chunk| !chunk.is_full()) {
            incomplete += 1;
            if failures.len() < 8 {
                let full = area.chunks.values().filter(|chunk| chunk.is_full()).count();
                failures.push(format!(
                    "{saved:?}: {full}/9 FULL, {} absent",
                    area.missing.len()
                ));
            }
            continue;
        }
        let pos = ChunkPos {
            x: saved.x,
            z: saved.z,
        };
        let registration = ticking_dependencies(pos);
        let fingerprints = area
            .chunks
            .iter()
            .map(|(position, chunk)| {
                Ok((
                    *position,
                    native_persistence::nbt::fingerprint(&chunk.document)?,
                ))
            })
            .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
        let mut future = TickingPreparation::start(pos, |position| {
            Some(FullFuture {
                id: FullFutureId(
                    registration
                        .iter()
                        .position(|&entry| entry == position)
                        .unwrap() as u64,
                ),
                result: Some(FullFutureResult::Full),
            })
        })?;
        let result = dispatch_saved_ticking(
            &mut future,
            &mut resources,
            SavedPostprocessingInputs {
                area: &area,
                dimension: &dimension,
                defaults: &defaults,
                block_ids: &ids,
                bounds: BuildBounds {
                    min_y: -64,
                    max_y: 320,
                },
                registration: &registration,
                game_time,
                next_sub_tick: 0,
                light: None,
            },
            |state| {
                ensure!(
                    registry.is_canonical_state(&state.name, &state.properties),
                    "unknown block state: {state:?}"
                );
                Ok(())
            },
            |stage| {
                stage.set_water_source_conversion(rules.water_source_conversion)?;
                stage.set_lava_rules(GeneratedLavaRules {
                    fast_lava: false,
                    source_conversion: rules.lava_source_conversion,
                })?;
                Ok(())
            },
        );
        let completed = match result {
            Ok(Some(completed)) => completed,
            Ok(None) => {
                failures.push(format!("{pos:?}: ticking callback did not run"));
                continue;
            }
            Err(error) => {
                failures.push(format!("{pos:?}: {error:#}"));
                continue;
            }
        };
        ensure!(
            future.state() == TickingFutureState::Available,
            "ticking future did not complete"
        );
        ensure!(
            completed.region.chunks == BTreeSet::from([pos]),
            "wrong postprocessed chunk"
        );
        ensure!(
            completed.block_ticks.container(pos).is_some()
                && completed.fluid_ticks.container(pos).is_some(),
            "ticking queues are missing"
        );
        for (position, expected) in fingerprints {
            let source = reader
                .read_chunk(position.x, position.z)?
                .context("saved chunk disappeared")?;
            ensure!(
                native_persistence::nbt::fingerprint(&source.document)? == expected,
                "isolated ticking preparation modified its source"
            );
        }
        eprintln!("prepared generated saved chunk {pos:?} with its 3x3 FULL neighbors");
        return Ok(());
    }
    anyhow::bail!(
        "no generated saved chunk could complete 3x3 ticking preparation ({marked} marked, {incomplete} incomplete): {}",
        failures.join("; ")
    )
}

fn verify_saved_postprocessing(
    path: &std::path::Path,
    game: &std::path::Path,
    lock: native_persistence::save::WorldSessionGuard,
) -> Result<()> {
    use native_session::{
        loaded::BuildBounds,
        worldgen::{
            GeneratedLavaRules, PostprocessingAttempt,
            saved_postprocessing::{SavedPostprocessingInputs, begin_saved_postprocessing},
        },
    };
    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_with_session(path, dimension.clone(), lock)?;
    let mut resources = native_resources::packs::ResourceStack::open(game)?;
    let ids = resources.vanilla_block_ids()?;
    let registry = resources.vanilla_generated_block_registry()?;
    let defaults = registry.default_states();
    let game_time = reader.game_time()?;
    let rules = reader.fluid_game_rules()?;
    let mut failures = Vec::new();
    for saved_pos in reader.saved_chunk_positions(RegionStore::Terrain)? {
        let Some(chunk) = reader.read_chunk(saved_pos.x, saved_pos.z)? else {
            continue;
        };
        if !chunk.is_full() {
            continue;
        }
        let Some(post) = chunk.document.value.get("PostProcessing") else {
            continue;
        };
        if matches!(post, native_persistence::nbt::Tag::List { values, .. } if values.is_empty()) {
            continue;
        }
        let marks = native_persistence::postprocessing::decode(post, -64, 384)?;
        if marks.sections().iter().all(Vec::is_empty) {
            continue;
        }
        let before = native_persistence::nbt::fingerprint(&chunk.document)?;
        let mut area = reader.read_area(saved_pos, 0)?;
        let pos = ChunkPos {
            x: saved_pos.x,
            z: saved_pos.z,
        };
        let mut registration = vec![pos];
        let mut fingerprints = std::collections::BTreeMap::from([(pos, before)]);
        loop {
            let mut stage = match begin_saved_postprocessing(
                &mut resources,
                SavedPostprocessingInputs {
                    area: &area,
                    dimension: &dimension,
                    defaults: &defaults,
                    block_ids: &ids,
                    bounds: BuildBounds {
                        min_y: -64,
                        max_y: 320,
                    },
                    registration: &registration,
                    game_time,
                    next_sub_tick: 0,
                    light: None,
                },
                |state| {
                    ensure!(
                        registry.is_canonical_state(&state.name, &state.properties),
                        "unknown block state: {state:?}"
                    );
                    Ok(())
                },
            ) {
                Ok(stage) => stage,
                Err(error) => {
                    failures.push(format!("{pos:?}: {error:#}"));
                    break;
                }
            };
            stage.select_initial_targets(BTreeSet::from([pos]))?;
            stage.set_water_source_conversion(rules.water_source_conversion)?;
            stage.set_lava_rules(GeneratedLavaRules {
                fast_lava: false,
                source_conversion: rules.lava_source_conversion,
            })?;
            let outcome = loop {
                match stage.try_poll(pos, 256) {
                    Ok(PostprocessingAttempt::Progress { complete: false }) => {}
                    other => break other,
                }
            };
            match outcome {
                Ok(PostprocessingAttempt::Progress { complete: true }) => {
                    let completed = stage.finish()?;
                    ensure!(
                        completed.chunks.contains(&pos),
                        "target was not postprocessed"
                    );
                    for (source_pos, expected) in &fingerprints {
                        let after = reader
                            .read_chunk(source_pos.x, source_pos.z)?
                            .context("saved chunk disappeared")?;
                        ensure!(
                            native_persistence::nbt::fingerprint(&after.document)? == *expected,
                            "isolated postprocessing changed the source chunk"
                        );
                    }
                    eprintln!("finished saved postprocessing for generated chunk {pos:?}");
                    return Ok(());
                }
                Ok(PostprocessingAttempt::NeedsChunk(missing)) => {
                    if registration.len() >= 32 || registration.contains(&missing) {
                        failures.push(format!("{pos:?}: cannot add neighbor {missing:?}"));
                        break;
                    }
                    let Some(neighbor) = reader.read_chunk(missing.x, missing.z)? else {
                        failures.push(format!("{pos:?}: missing neighbor {missing:?}"));
                        break;
                    };
                    if !neighbor.is_full() {
                        failures.push(format!("{pos:?}: neighbor {missing:?} is not FULL"));
                        break;
                    }
                    let fingerprint = native_persistence::nbt::fingerprint(&neighbor.document)?;
                    let saved = native_persistence::world::ChunkPos {
                        x: missing.x,
                        z: missing.z,
                    };
                    area.chunks.insert(saved, std::sync::Arc::new(neighbor));
                    fingerprints.insert(missing, fingerprint);
                    registration.push(missing);
                }
                Ok(PostprocessingAttempt::Progress { complete: false }) => unreachable!(),
                Err(error) => {
                    failures.push(format!("{pos:?}: {error:#}"));
                    break;
                }
            }
        }
    }
    anyhow::bail!(
        "no generated FULL chunk could resume postprocessing: {}",
        failures.join("; ")
    )
}

fn verify_portal_play_save(
    path: &std::path::Path,
    game: &std::path::Path,
    lock: native_persistence::save::WorldSessionGuard,
    additional_ticks: u64,
) -> Result<()> {
    verify_portal_play_save_with_random_seed(path, game, lock, additional_ticks, None)
}

pub(crate) fn verify_portal_play_save_with_random_seed(
    path: &std::path::Path,
    game: &std::path::Path,
    lock: native_persistence::save::WorldSessionGuard,
    additional_ticks: u64,
    random_seed: Option<(i32, i64)>,
) -> Result<()> {
    verify_portal_play_save_scenario(
        path,
        game,
        lock,
        additional_ticks,
        random_seed,
        MiningScenario::None,
    )
}

fn verify_portal_play_save_scenario(
    path: &std::path::Path,
    game: &std::path::Path,
    lock: native_persistence::save::WorldSessionGuard,
    additional_ticks: u64,
    random_seed: Option<(i32, i64)>,
    mining: MiningScenario,
) -> Result<()> {
    let options = crate::ViewOptions {
        dimension: None,
        chunk: None,
        radius: 1,
        smoke_test: false,
        block_report: None,
        play: true,
        video: crate::menu_settings::VideoSettings::default(),
    };
    let crate::PreparedWorld::Play(prepared) =
        crate::prepare_world_with_session(&path, &game, &[], options, None, Some(lock.clone()))?
    else {
        anyhow::bail!("generated world did not open for play")
    };
    let crate::PreparedPlayWorld {
        mut session,
        mut resources,
        mut streamer,
        holder_runtime,
        ..
    } = *prepared;
    #[cfg(debug_assertions)]
    let random_before = random_seed.map(|(position, level)| {
        session.debug_seed_random_ticks(position, level);
        session.debug_random_tick_samples().0
    });
    #[cfg(not(debug_assertions))]
    ensure!(
        random_seed.is_none(),
        "random tick probes require a development build"
    );
    let mut holder_runtime = holder_runtime.context("saved holder runtime was not installed")?;
    #[cfg(debug_assertions)]
    let mut random_readiness_trace = std::env::var_os("RECRAFT_TRACE_RANDOM_TICK_READY")
        .is_some()
        .then_some(None);
    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    let portal = reader
        .read_chunk(20, 19)?
        .context("portal start chunk missing")?;
    let Some(native_persistence::nbt::Tag::Compound(starts)) = portal
        .document
        .value
        .get("structures")
        .and_then(|structures| structures.get("starts"))
    else {
        anyhow::bail!("portal structure starts missing")
    };
    ensure!(
        starts.iter().any(|(name, start)| {
            name.to_string_lossy().starts_with("minecraft:ruined_portal")
                && matches!(start.get("Children"), Some(native_persistence::nbt::Tag::List { values, .. }) if !values.is_empty())
        }),
        "generated portal start is missing or has no pieces"
    );
    let portal_before = native_persistence::nbt::write(&portal.document)?;
    let mut remote_entities_before = std::collections::BTreeMap::new();
    // Entity regions can include neighbors outside the postprocessed set.
    for saved in reader.saved_chunk_positions(RegionStore::Entities)? {
        let pos = ChunkPos {
            x: saved.x,
            z: saved.z,
        };
        if !session.has_resident_or_parked_chunk(pos)
            && let Some(chunk) = reader.read_entity_chunk(pos.x, pos.z)?
            && !chunk.entities().is_empty()
        {
            remote_entities_before.insert(pos, native_persistence::nbt::write(&chunk.document)?);
        }
    }
    ensure!(
        !remote_entities_before.is_empty(),
        "no distant entity chunk was available to verify"
    );
    eprintln!(
        "checking {} distant entity chunks",
        remote_entities_before.len()
    );

    // Drive the same holder executor as the playable window. Advancing the
    // session directly would skip saved postprocessing and tick activation.
    let before = session.snapshot();
    session.submit_command(PlayerCommand::Look {
        yaw: 0.25,
        pitch: -0.1,
    });
    session.submit_command(PlayerCommand::Move {
        forward: 1.0,
        strafe: 0.0,
        jump: false,
    });
    advance_saved_play_tick(&mut holder_runtime, &mut session, &mut streamer)?;
    session.submit_command(PlayerCommand::Move {
        forward: 0.0,
        strafe: 0.0,
        jump: false,
    });
    advance_saved_play_tick(&mut holder_runtime, &mut session, &mut streamer)?;
    #[cfg(debug_assertions)]
    if let Some(last) = &mut random_readiness_trace {
        trace_random_tick_holders(&mut holder_runtime, &session, last)?;
    }
    for _ in 0..additional_ticks {
        // Keep disk streaming responsive without advancing simulation faster
        // than the game's 20 TPS while waiting for its next tick.
        let next_tick = Instant::now() + Duration::from_millis(50);
        loop {
            holder_runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
            let now = Instant::now();
            if now >= next_tick {
                break;
            }
            std::thread::sleep((next_tick - now).min(Duration::from_millis(5)));
        }
        advance_saved_play_tick(&mut holder_runtime, &mut session, &mut streamer)?;
        #[cfg(debug_assertions)]
        if let Some(last) = &mut random_readiness_trace {
            trace_random_tick_holders(&mut holder_runtime, &session, last)?;
        }
    }
    let mined = match mining {
        MiningScenario::Ground => Some(mine_survival_ground(
            &mut holder_runtime,
            &mut session,
            &mut streamer,
        )?),
        MiningScenario::PlacedOre => Some(place_and_mine_survival_ore(
            &mut holder_runtime,
            &mut session,
            &mut streamer,
            None,
        )?),
        MiningScenario::None => None,
    };
    #[cfg(debug_assertions)]
    if let Some(before) = random_before {
        let (after, samples) = session.debug_random_tick_samples();
        let samples = samples.context("random tick sampling was not enabled")?;
        if before == after {
            let snapshot = session.snapshot();
            let world = snapshot.world.loaded().context("loaded world missing")?;
            let (_, holders) = holder_runtime.generation_parts();
            for (&position, chunk) in &world.chunks {
                let neighbors = native_session::ticking_preparation::ticking_dependencies(position)
                    .into_iter()
                    .filter(|neighbor| session.has_resident_or_parked_chunk(*neighbor))
                    .count();
                eprintln!(
                    "{position:?}: status={:?} block={:?} entity={:?} resident={neighbors}/9",
                    chunk.status,
                    holders.block_state(position)?,
                    holders.entity_state(position)?,
                );
            }
        }
        ensure!(before != after, "random tick position did not advance");
        let ticking_samples: u64 = samples[1..].iter().sum();
        ensure!(
            ticking_samples > 0,
            "no randomly ticking block was sampled: {samples:?}"
        );
        eprintln!("sampled {ticking_samples} randomly ticking blocks: {samples:?}");
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut next_tick = Instant::now() + Duration::from_millis(50);
    while !session.required_shape_update_chunks().is_empty() {
        let required = session.required_shape_update_chunks();
        for pos in required
            .iter()
            .filter(|pos| !session.has_resident_or_parked_chunk(**pos))
        {
            ensure!(
                reader
                    .read_chunk(pos.x, pos.z)?
                    .is_some_and(|chunk| chunk.is_full()),
                "required shape dependency is not generated: {pos:?}"
            );
        }
        ensure!(
            Instant::now() < deadline,
            "shape updates did not settle: {required:?}"
        );
        holder_runtime.update(&mut session, &mut streamer, Duration::ZERO)?;
        if Instant::now() >= next_tick {
            advance_saved_play_tick(&mut holder_runtime, &mut session, &mut streamer)?;
            next_tick += Duration::from_millis(50);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !holder_runtime.service_with_limit(&mut session, &mut streamer, 64)? {
        ensure!(
            Instant::now() < deadline,
            "saved holder executor did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut holder_states = std::collections::BTreeMap::new();
    if mining == MiningScenario::PlacedOre {
        let snapshot = session.snapshot();
        let (_, holders) = holder_runtime.generation_parts();
        for orb in snapshot.experience_orbs.iter() {
            ensure!(orb.age == 0, "expected an orb that has not ticked");
            let pos = orb.position.floor().as_ivec3();
            let chunk = ChunkPos {
                x: pos.x.div_euclid(16),
                z: pos.z.div_euclid(16),
            };
            eprintln!(
                "mined orb {orb:?}; block holder {:?}; entity holder {:?}",
                holders.block_state(chunk)?,
                holders.entity_state(chunk)?
            );
        }
    }
    for saved in reader.saved_chunk_positions(RegionStore::Terrain)? {
        let position = ChunkPos {
            x: saved.x,
            z: saved.z,
        };
        if session.has_resident_or_parked_chunk(position) {
            holder_states.insert(position, holder_runtime.block_state(position)?);
        }
    }
    #[cfg(debug_assertions)]
    let inhabited_times = {
        use native_persistence::nbt::Tag;
        let mut times = std::collections::BTreeMap::new();
        for position in session.dirty_chunk_positions() {
            let Some(delta) = session.debug_inhabited_time_delta(position) else {
                continue;
            };
            let source = reader
                .read_chunk(position.x, position.z)?
                .context("inhabited chunk source missing")?;
            let initial = match source.document.value.get("InhabitedTime") {
                None => 0,
                Some(Tag::Long(value)) => *value,
                _ => anyhow::bail!("unexpected inhabited-time fixture format"),
            };
            times.insert(position, initial.wrapping_add(delta));
        }
        if random_seed == Some((42, 1234))
            && additional_ticks == 40
            && mining == MiningScenario::None
        {
            ensure!(
                !times.is_empty(),
                "no dirty spawning chunk was available to verify inhabited time"
            );
        }
        times
    };
    drop(holder_runtime);
    drop(streamer);
    let expected = session.snapshot();
    if let (MiningScenario::Ground, Some(position)) = (mining, mined) {
        let world = expected.world.loaded().context("loaded world missing")?;
        ensure!(
            world.block_edits().any(|edit| {
                edit.position == position
                    && matches!(
                        edit.original.as_ref().map(|state| state.name.as_str()),
                        Some("minecraft:dirt" | "minecraft:grass_block")
                    )
                    && edit.replacement.name == "minecraft:air"
            }),
            "mined block is not recorded for saving at {position:?}"
        );
    }
    ensure!(
        expected.tick >= before.tick + 2 + additional_ticks,
        "not all requested gameplay ticks were processed"
    );
    let before_position = before.origin.as_vec3() + before.player.position;
    let expected_position = expected.origin.as_vec3() + expected.player.position;
    ensure!(
        (expected_position - before_position).length() > 0.0001,
        "the player did not move"
    );
    ensure!(
        expected.player.yaw != before.player.yaw || expected.player.pitch != before.player.pitch,
        "the player's look did not change"
    );
    let mut frozen = session
        .freeze_partial_save()
        .map_err(|error| error.into_parts().1)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !frozen.poll_lighting().is_settled() {
        ensure!(
            Instant::now() < deadline,
            "saved-world lighting did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let sources = reader.capture_session_save_sources(frozen.source_positions().iter().copied())?;
    let block_ids = resources.vanilla_block_ids()?;
    let tags = native_resources::heightmap_tags::HeightmapTags::load(&mut resources, &block_ids)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let resolve = |saved: &native_persistence::palette::BlockState| -> Result<BlockState> {
        let name = String::from_utf16(&saved.name.0)?;
        let mut supplied = std::collections::BTreeMap::new();
        for (key, value) in &saved.properties {
            ensure!(
                supplied
                    .insert(String::from_utf16(&key.0)?, String::from_utf16(&value.0)?)
                    .is_none(),
                "duplicate block property"
            );
        }
        let (name, properties) =
            registry.resolve(&serde_json::json!({"id": name, "properties": supplied}))?;
        ensure!(
            supplied
                .iter()
                .all(|(key, value)| properties.get(key) == Some(value)),
            "unsupported block property"
        );
        Ok(BlockState { name, properties })
    };
    let plan = frozen.session().draft_captured_partial_save(
        &sources,
        &tags,
        |saved| {
            let state = resolve(saved)?;
            Ok((
                matches!(
                    state.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                ),
                FluidState::from_block(&state)
                    .map_err(anyhow::Error::msg)?
                    .is_some(),
            ))
        },
        &resolve,
        |state| {
            ensure!(
                registry.is_canonical_state(&state.name, &state.properties),
                "unsupported block state"
            );
            Ok(())
        },
        |_| anyhow::bail!("unexpected POI change"),
        1,
    );
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => {
            if let Err(diagnostic) =
                report_pending_postprocessing(&mut reader, frozen.session(), &holder_states)
            {
                eprintln!("could not inspect saved postprocessing: {diagnostic:#}");
            }
            return Err(error.context("cannot draft the played generated world"));
        }
    };
    let mut edits: std::collections::BTreeMap<_, _> = expected
        .world
        .loaded()
        .context("loaded world missing")?
        .block_edits()
        .map(|edit| (edit.position, edit.clone()))
        .collect();
    let mut written_edits = Vec::new();
    drop(reader);
    let mut writer = lock.acquire_write()?;
    writer.write_plan(plan, |dimension, change| {
        ensure!(
            *dimension == DimensionId::parse("overworld")?,
            "wrong dimension"
        );
        let pos = BlockPosition {
            x: change.x,
            y: change.y,
            z: change.z,
        };
        let edit = edits.remove(&pos).context("unexpected saved block edit")?;
        ensure!(
            edit.original.as_ref() == Some(&resolve(&change.expected)?),
            "original block changed"
        );
        ensure!(
            edit.replacement == resolve(&change.replacement)?,
            "saved block changed"
        );
        written_edits.push(edit);
        Ok(())
    })?;
    ensure!(edits.is_empty(), "saved plan omitted block edits");
    drop(writer);
    drop(frozen);
    let mut reader =
        WorldReader::open_with_session(&path, DimensionId::parse("overworld")?, lock.clone())?;
    #[cfg(debug_assertions)]
    for (position, expected_time) in &inhabited_times {
        let chunk = reader
            .read_chunk(position.x, position.z)?
            .context("saved inhabited chunk missing")?;
        ensure!(
            chunk.document.value.get("InhabitedTime")
                == Some(&native_persistence::nbt::Tag::Long(*expected_time)),
            "saved inhabited time differs at {position:?}"
        );
    }
    let portal_after = reader.read_chunk(20, 19)?.context("portal chunk lost")?;
    assert_eq!(
        native_persistence::nbt::write(&portal_after.document)?,
        portal_before
    );
    for (pos, before) in remote_entities_before {
        let after = reader
            .read_entity_chunk(pos.x, pos.z)?
            .context("distant entity chunk was lost")?;
        assert_eq!(
            native_persistence::nbt::write(&after.document)?,
            before,
            "distant entity chunk changed at {pos:?}"
        );
    }
    let mut edited_chunks = std::collections::BTreeMap::new();
    for edit in &written_edits {
        let position = &edit.position;
        let pos = ChunkPos {
            x: position.x.div_euclid(16),
            z: position.z.div_euclid(16),
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = edited_chunks.entry(pos) {
            entry.insert(
                reader
                    .read_chunk(pos.x, pos.z)?
                    .context("saved edited chunk missing")?,
            );
        }
        let actual = edited_chunks[&pos]
            .block(position.x, position.y, position.z)
            .context("saved edited block missing")?;
        ensure!(
            resolve(actual)? == edit.replacement,
            "saved block differs at {position:?}"
        );
    }
    eprintln!("reopened {} edited blocks", written_edits.len());
    if !written_edits.is_empty() {
        verify_played_edits_with_java(game, &edited_chunks, &written_edits)?;
    }
    let player = reader.read_player()?.context("saved player missing")?;
    if mining != MiningScenario::None {
        let actual = native_session::player_data::read_saved_player(&player)?;
        for index in 0..36 {
            let slot = native_session::inventory::PlayerSlot::Storage(index);
            assert_eq!(actual.slot(slot), expected.inventory.slot(slot));
        }
        let expected_item = match mining {
            MiningScenario::Ground => "minecraft:dirt",
            MiningScenario::PlacedOre => "minecraft:diamond",
            MiningScenario::None => unreachable!(),
        };
        let mut checked = Vec::new();
        for item in expected
            .dropped_items
            .iter()
            .filter(|item| item.stack.id() == expected_item)
        {
            let at = item.position.floor().as_ivec3();
            let chunk = reader
                .read_entity_chunk(at.x.div_euclid(16), at.z.div_euclid(16))?
                .context("mined item entity chunk is missing")?;
            let mut found = false;
            for entry in chunk.entities() {
                if let Some(saved) = native_session::saved_item::read(entry)?
                    && saved.position == item.position
                    && saved.stack == item.stack
                {
                    found = true;
                    checked.push(entry.clone());
                    break;
                }
            }
            ensure!(found, "mined item was not retained at {:?}", item.position);
        }
        ensure!(
            !checked.is_empty(),
            "no mined {expected_item} item remained to verify"
        );
        let mut checked_orbs = Vec::new();
        let mut checked_orb_uuids = BTreeSet::new();
        if mining == MiningScenario::PlacedOre {
            ensure!(
                !expected.experience_orbs.is_empty(),
                "mining did not produce an experience orb"
            );
            for orb in expected.experience_orbs.iter() {
                let at = orb.position.floor().as_ivec3();
                let chunk = reader
                    .read_entity_chunk(at.x.div_euclid(16), at.z.div_euclid(16))?
                    .context("experience orb entity chunk is missing")?;
                let mut found = false;
                for entry in chunk.entities() {
                    if let Some(saved) = native_session::saved_orb::read(entry)?
                        && saved.position == orb.position
                        && saved.value == orb.value
                        && u32::try_from(saved.age).ok() == Some(orb.age)
                        && saved
                            .uuid
                            .is_some_and(|uuid| checked_orb_uuids.insert(uuid))
                    {
                        found = true;
                        checked_orbs.push(entry.clone());
                        break;
                    }
                }
                ensure!(
                    found,
                    "experience orb was not retained at {:?}",
                    orb.position
                );
            }
            let pickaxe = actual
                .slot(native_session::inventory::PlayerSlot::Storage(1))
                .context("saved iron pickaxe is missing")?;
            ensure!(pickaxe.id() == "minecraft:iron_pickaxe", "wrong saved tool");
            ensure!(
                pickaxe.components().get("minecraft:damage")
                    == Some(&native_persistence::nbt::Tag::Int(1)),
                "pickaxe durability was not saved"
            );
            assert_eq!(
                native_session::player_data::read_saved_experience(&player),
                expected.experience
            );
        }
        let position = mined.context("mined block position is missing")?;
        let chunk = reader
            .read_chunk(position.x.div_euclid(16), position.z.div_euclid(16))?
            .context("mined block chunk is missing")?;
        verify_mined_data_with_java(game, &chunk, position, &checked, &checked_orbs, &player)?;
    }
    let camera = crate::saved_camera(&player)?.context("saved player position missing")?;
    for (actual, expected) in camera
        .position
        .into_iter()
        .zip(expected_position.to_array())
    {
        assert!((actual - f64::from(expected)).abs() < 0.0001);
    }
    assert_eq!(camera.yaw, expected.player.yaw.to_degrees() - 180.0);
    assert_eq!(camera.pitch, -expected.player.pitch.to_degrees());
    assert_eq!(reader.game_time()?, expected.game_time as i64);
    if mining == MiningScenario::PlacedOre {
        drop(reader);
        let crate::PreparedWorld::Play(reopened) = crate::prepare_world_with_session(
            path,
            game,
            &[],
            crate::ViewOptions {
                dimension: None,
                chunk: None,
                radius: 1,
                smoke_test: false,
                block_report: None,
                play: true,
                video: crate::menu_settings::VideoSettings::default(),
            },
            None,
            Some(lock),
        )?
        else {
            anyhow::bail!("saved ore world did not reopen for play");
        };
        let crate::PreparedPlayWorld {
            mut session,
            mut streamer,
            holder_runtime,
            ..
        } = *reopened;
        let mut holder_runtime = holder_runtime.context("reopened holder runtime is missing")?;
        // Initial entity sidecars become live on the first session tick.
        advance_saved_play_tick(&mut holder_runtime, &mut session, &mut streamer)?;
        let restored = session.snapshot();
        assert_eq!(restored.experience, expected.experience);
        assert_eq!(
            restored.experience_orbs.len(),
            expected.experience_orbs.len()
        );
        let mut unmatched: Vec<_> = restored.experience_orbs.iter().collect();
        for orb in expected.experience_orbs.iter() {
            let index = unmatched
                .iter()
                .position(|other| other.position == orb.position && other.value == orb.value)
                .context("experience orb was not restored into the session")?;
            unmatched.swap_remove(index);
        }
        assert!(unmatched.is_empty());
        let mut unmatched: Vec<_> = restored
            .dropped_items
            .iter()
            .filter(|item| item.stack.id() == "minecraft:diamond")
            .collect();
        for item in expected
            .dropped_items
            .iter()
            .filter(|item| item.stack.id() == "minecraft:diamond")
        {
            let index = unmatched
                .iter()
                .position(|other| other.position == item.position && other.stack == item.stack)
                .context("mined diamond was not restored into the session")?;
            unmatched.swap_remove(index);
        }
        assert!(unmatched.is_empty());
        for index in 0..36 {
            let slot = native_session::inventory::PlayerSlot::Storage(index);
            assert_eq!(restored.inventory.slot(slot), expected.inventory.slot(slot));
        }
    }
    Ok(())
}

/// Read the saved block, item/orb entities and player through the installed 26.3
/// Java codecs. The Java processes receive only temporary NBT copies.
fn verify_mined_data_with_java(
    game: &std::path::Path,
    chunk: &native_persistence::world::LoadedChunk,
    position: BlockPosition,
    items: &[native_persistence::nbt::Tag],
    orbs: &[native_persistence::nbt::Tag],
    player: &native_persistence::nbt::NamedTag,
) -> Result<()> {
    use native_persistence::nbt::{self, NamedTag, Tag, TagType};
    use std::process::Command;

    let temp = tempfile::tempdir()?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
    let light_source = temp.path().join("ResumedLightOracle.java");
    let entity_source = temp.path().join("GeneratedWorldJavaOracle.java");
    std::fs::write(
        &light_source,
        include_str!("../tests/java/ResumedLightOracle.java"),
    )?;
    std::fs::write(
        &entity_source,
        include_str!("../tests/java/GeneratedWorldJavaOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(light_source)
        .arg(entity_source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java mining oracle failed to compile: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let chunk_file = temp.path().join("chunk.nbt");
    let item_file = temp.path().join("items.nbt");
    let player_file = temp.path().join("player.nbt");
    std::fs::write(&chunk_file, nbt::write(&chunk.document)?)?;
    let original = NamedTag {
        name: "".into(),
        value: items.first().context("no mined item")?.clone(),
    };
    let sample = native_session::saved_item::read(&original.value)?
        .context("mined item cannot be decoded")?;
    let mut item_cases = items.to_vec();
    item_cases.extend_from_slice(orbs);
    for (index, (no_gravity, invulnerable_time)) in [(false, 0), (true, 0), (false, 3), (true, 3)]
        .into_iter()
        .enumerate()
    {
        let state = || native_session::saved_item::ItemSaveState {
            position: sample.position,
            velocity: sample.velocity,
            on_ground: sample.on_ground,
            no_gravity,
            age: sample.age,
            pickup_delay: sample.pickup_delay,
            health: sample.health,
            fire_ticks: sample.fire_ticks,
            invulnerable: sample.invulnerable,
            invulnerable_time,
            stack: &sample.stack,
        };
        let created = native_session::saved_item::draft_created(
            [1, 2, 3, index as i32 + 1],
            None,
            None,
            native_session::saved_item::CreatedItemBase {
                rotation: [0.0, 0.0],
                fall_distance: 0.0,
                air: 300,
                portal_cooldown: 0,
            },
            state(),
        )?;
        item_cases.push(created.document().value.clone());
        let updated = native_session::saved_item::draft(&original, state())?;
        item_cases.push(updated.document().value.clone());
    }
    std::fs::write(
        &item_file,
        nbt::write(&NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "entities".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: item_cases,
                },
            )]),
        })?,
    )?;
    std::fs::write(&player_file, nbt::write(player)?)?;
    let checked = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("ResumedLightOracle")
        .arg(chunk_file)
        .args(["-64", "384", "status:full", "block"])
        .arg(position.x.to_string())
        .arg(position.y.to_string())
        .arg(position.z.to_string())
        .arg("minecraft:air")
        .output()?;
    ensure!(
        checked.status.success(),
        "Java could not round-trip mined block: {}\n{}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    for (kind, input) in [("--proto-entities", item_file), ("--player", player_file)] {
        let checked = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("GeneratedWorldJavaOracle")
            .arg(kind)
            .arg(input)
            .output()?;
        ensure!(
            checked.status.success(),
            "Java could not round-trip {kind}: {}\n{}",
            String::from_utf8_lossy(&checked.stdout),
            String::from_utf8_lossy(&checked.stderr)
        );
    }
    Ok(())
}

/// Place a supported block through the same input path as a player.
fn place_survival_block(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    session: &mut native_session::loaded::LoadedSession,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
    expected: &str,
    required_chunk: Option<ChunkPos>,
) -> Result<glam::IVec3> {
    use native_session::{GameMode, inventory::PlayerSlot};
    use native_world::{collision, raycast::raycast_shapes};

    let before = session.snapshot();
    ensure!(
        before.game_mode == GameMode::Survival,
        "fixture is not survival"
    );
    ensure!(
        before
            .inventory
            .slot(PlayerSlot::Storage(0))
            .is_some_and(|item| item.id() == expected),
        "placement item is missing"
    );
    let world = before.world.loaded().context("loaded world missing")?;
    let outlines: Vec<_> = world
        .states()
        .map(|(_, state)| {
            collision::block_outline(state).unwrap_or_else(|| collision::unknown_barrier().to_vec())
        })
        .collect();
    let eye = before.player.eye();
    let feet = before.player.position.floor().as_ivec3();
    let mut target = None;
    'search: for distance in (2_i32..=3).rev() {
        for dx in -distance..=distance {
            for dz in -distance..=distance {
                if dx.abs().max(dz.abs()) != distance {
                    continue;
                }
                for dy in [-1, -2, -3] {
                    let relative = feet + glam::IVec3::new(dx, dy, dz);
                    let absolute = before.origin + relative;
                    let Some(block) = world.block(absolute.x, absolute.y, absolute.z) else {
                        continue;
                    };
                    if !matches!(
                        block.name.as_str(),
                        "minecraft:dirt" | "minecraft:grass_block"
                    ) {
                        continue;
                    }
                    let above = absolute + glam::IVec3::Y;
                    if required_chunk.is_some_and(|chunk| {
                        above.x.div_euclid(16) != chunk.x || above.z.div_euclid(16) != chunk.z
                    }) {
                        continue;
                    }
                    if !world
                        .block(above.x, above.y, above.z)
                        .is_some_and(|state| state.name == "minecraft:air")
                    {
                        continue;
                    }
                    let vector = relative.as_vec3() + glam::Vec3::new(0.5, 0.8, 0.5) - eye;
                    if vector.length_squared() > 4.4_f32.powi(2) {
                        continue;
                    }
                    let direction = vector.normalize();
                    let hit = raycast_shapes(eye, direction, 4.5, |position| {
                        let absolute = before.origin + position;
                        let id = world.block_id(absolute.x, absolute.y, absolute.z)?;
                        outlines.get(id.0 as usize).map(Vec::as_slice)
                    });
                    if hit.is_some_and(|hit| hit.position == relative && hit.face == glam::IVec3::Y)
                    {
                        target = Some((above, direction.x.atan2(-direction.z), direction.y.asin()));
                        break 'search;
                    }
                }
            }
        }
    }
    let (target, yaw, pitch) = target.context("no reachable support for placement")?;
    session.submit_command(PlayerCommand::SelectSlot(0));
    session.submit_command(PlayerCommand::Look {
        yaw: yaw - before.player.yaw,
        pitch: pitch - before.player.pitch,
    });
    advance_saved_play_tick(runtime, session, streamer)?;
    session.submit_command(PlayerCommand::Place);
    advance_saved_play_tick(runtime, session, streamer)?;
    let placed = session.snapshot();
    ensure!(
        placed
            .world
            .loaded()
            .and_then(|world| world.block(target.x, target.y, target.z))
            .is_some_and(|state| state.name == expected),
        "{expected} placement failed at {target:?}"
    );
    Ok(target)
}

fn place_and_mine_survival_ore(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    session: &mut native_session::loaded::LoadedSession,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
    required_chunk: Option<ChunkPos>,
) -> Result<BlockPosition> {
    use native_session::inventory::PlayerSlot;

    let before = session.snapshot();
    ensure!(
        before.experience_orbs.is_empty(),
        "fixture already contains experience orbs"
    );
    ensure!(
        before
            .inventory
            .slot(PlayerSlot::Storage(1))
            .is_some_and(|item| item.id() == "minecraft:iron_pickaxe"),
        "pickaxe is missing"
    );
    let target = place_survival_block(
        runtime,
        session,
        streamer,
        "minecraft:diamond_ore",
        required_chunk,
    )?;
    let placed = session.snapshot();
    let vector = (target - placed.origin).as_vec3() + glam::Vec3::splat(0.5) - placed.player.eye();
    let direction = vector.normalize();
    session.submit_command(PlayerCommand::SelectSlot(1));
    session.submit_command(PlayerCommand::Look {
        yaw: direction.x.atan2(-direction.z) - placed.player.yaw,
        pitch: direction.y.asin() - placed.player.pitch,
    });
    advance_saved_play_tick(runtime, session, streamer)?;
    session.submit_command(PlayerCommand::Break);
    let mut broken = false;
    for _ in 0..100 {
        advance_saved_play_tick(runtime, session, streamer)?;
        if session
            .snapshot()
            .world
            .loaded()
            .and_then(|world| world.block(target.x, target.y, target.z))
            .is_some_and(|state| state.name == "minecraft:air")
        {
            broken = true;
            break;
        }
    }
    session.submit_command(PlayerCommand::StopBreak);
    advance_saved_play_tick(runtime, session, streamer)?;
    ensure!(broken, "survival ore mining did not finish at {target:?}");
    Ok(BlockPosition {
        x: target.x,
        y: target.y,
        z: target.z,
    })
}

fn mine_survival_ground(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    session: &mut native_session::loaded::LoadedSession,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
) -> Result<BlockPosition> {
    use native_session::{GameMode, inventory::PlayerSlot};
    use native_world::{collision, raycast::raycast_shapes};

    fn dirt_total(snapshot: &native_session::WorldSnapshot) -> u32 {
        let inventory = (0..36)
            .filter_map(|index| snapshot.inventory.slot(PlayerSlot::Storage(index)))
            .filter(|item| item.id() == "minecraft:dirt")
            .map(|item| item.count())
            .sum::<u32>();
        inventory
            + snapshot
                .dropped_items
                .iter()
                .filter(|item| item.stack.id() == "minecraft:dirt")
                .map(|item| item.stack.count())
                .sum::<u32>()
    }

    let before = session.snapshot();
    ensure!(
        before.game_mode == GameMode::Survival,
        "fixture is not survival"
    );
    let world = before.world.loaded().context("loaded world missing")?;
    let outlines: Vec<_> = world
        .states()
        .map(|(_, state)| {
            collision::block_outline(state).unwrap_or_else(|| collision::unknown_barrier().to_vec())
        })
        .collect();
    let eye = before.player.eye();
    let feet = before.player.position.floor().as_ivec3();
    let mut target = None;
    'search: for distance in 1_i32..=3 {
        for dx in -distance..=distance {
            for dz in -distance..=distance {
                if dx.abs().max(dz.abs()) != distance {
                    continue;
                }
                for dy in [-1, -2, -3] {
                    let relative = feet + glam::IVec3::new(dx, dy, dz);
                    let absolute = before.origin + relative;
                    let Some(block) = world.block(absolute.x, absolute.y, absolute.z) else {
                        continue;
                    };
                    if !matches!(
                        block.name.as_str(),
                        "minecraft:dirt" | "minecraft:grass_block"
                    ) {
                        continue;
                    }
                    let center = relative.as_vec3() + glam::Vec3::new(0.5, 0.8, 0.5);
                    let vector = center - eye;
                    if vector.length_squared() > 4.4_f32.powi(2) {
                        continue;
                    }
                    let direction = vector.normalize();
                    let hit = raycast_shapes(eye, direction, 4.5, |position| {
                        let absolute = before.origin + position;
                        let id = world.block_id(absolute.x, absolute.y, absolute.z)?;
                        outlines.get(id.0 as usize).map(Vec::as_slice)
                    });
                    if hit.is_some_and(|hit| hit.position == relative) {
                        target = Some((
                            BlockPosition {
                                x: absolute.x,
                                y: absolute.y,
                                z: absolute.z,
                            },
                            direction.x.atan2(-direction.z),
                            direction.y.asin(),
                        ));
                        break 'search;
                    }
                }
            }
        }
    }
    let (target, yaw, pitch) = target.context("no reachable survival ground block")?;
    let dirt_before = dirt_total(&before);
    session.submit_command(PlayerCommand::Look {
        yaw: yaw - before.player.yaw,
        pitch: pitch - before.player.pitch,
    });
    advance_saved_play_tick(runtime, session, streamer)?;
    session.submit_command(PlayerCommand::Break);
    let mut broken = false;
    for _ in 0..100 {
        advance_saved_play_tick(runtime, session, streamer)?;
        let snapshot = session.snapshot();
        if snapshot
            .world
            .loaded()
            .and_then(|world| world.block(target.x, target.y, target.z))
            .is_some_and(|state| state.name == "minecraft:air")
        {
            broken = true;
            break;
        }
    }
    session.submit_command(PlayerCommand::StopBreak);
    advance_saved_play_tick(runtime, session, streamer)?;
    ensure!(broken, "survival mining did not break {target:?}");
    ensure!(
        dirt_total(&session.snapshot()) > dirt_before,
        "mined ground did not produce a dirt item"
    );
    Ok(target)
}

#[cfg(debug_assertions)]
fn trace_random_tick_holders(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    session: &native_session::loaded::LoadedSession,
    last: &mut Option<(BTreeSet<ChunkPos>, BTreeSet<ChunkPos>, Vec<(ChunkPos, i8)>)>,
) -> Result<()> {
    let (_, holders) = runtime.generation_parts();
    let (blocks, entities) = holders.ticking_ready_positions()?;
    let current = (
        (*blocks).clone(),
        (*entities).clone(),
        session.debug_random_tick_sections(),
    );
    if last.as_ref() != Some(&current) {
        eprintln!(
            "tick {}: block holders {:?}; entity holders {:?}; random sections {:?}",
            session.snapshot().tick,
            current.0,
            current.1,
            current.2
        );
        *last = Some(current);
    }
    Ok(())
}

/// Supply exactly one simulation tick even when saved-holder work yields to a
/// later frame. The elapsed time is submitted once and remains queued in the
/// runtime until its executor can safely advance the session.
fn advance_saved_play_tick(
    runtime: &mut crate::saved_holder_runtime::SavedHolderRuntime,
    session: &mut native_session::loaded::LoadedSession,
    streamer: &mut crate::chunk_stream::ChunkStreamer,
) -> Result<()> {
    let target = session.snapshot().tick + 1;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut elapsed = Duration::from_millis(50);
    loop {
        runtime.update(session, streamer, std::mem::take(&mut elapsed))?;
        let actual = session.snapshot().tick;
        ensure!(actual <= target, "saved play advanced more than one tick");
        if actual == target {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "saved play tick did not advance");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Report actual saved marks and nearby chunk coverage when an end-to-end
/// save fails. This inspects only the private world created by the test.
fn report_pending_postprocessing(
    reader: &mut WorldReader,
    session: &native_session::loaded::LoadedSession,
    holders: &std::collections::BTreeMap<
        ChunkPos,
        native_session::ticking_preparation::TickingFutureState,
    >,
) -> Result<()> {
    for position in reader.saved_chunk_positions(RegionStore::Terrain)? {
        let position = ChunkPos {
            x: position.x,
            z: position.z,
        };
        if !session.has_resident_or_parked_chunk(position) {
            continue;
        }
        let Some(chunk) = reader.read_chunk(position.x, position.z)? else {
            continue;
        };
        let Some(tag) = chunk.document.value.get("PostProcessing") else {
            continue;
        };
        if matches!(
            tag,
            native_persistence::nbt::Tag::List {
                element_type: native_persistence::nbt::TagType::End
                    | native_persistence::nbt::TagType::List,
                values,
            } if values.is_empty()
        ) {
            continue;
        }
        let marks = native_persistence::postprocessing::decode(tag, -64, 384)?;
        let count: usize = marks.sections().iter().map(Vec::len).sum();
        if count == 0 {
            continue;
        }
        let mut disk_full = 0;
        let mut session_full = 0;
        let mut missing = Vec::new();
        let mut incomplete = Vec::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let neighbor = ChunkPos {
                    x: position.x + dx,
                    z: position.z + dz,
                };
                match reader.read_chunk(neighbor.x, neighbor.z)? {
                    Some(chunk) if chunk.is_full() => disk_full += 1,
                    Some(_) => incomplete.push(neighbor),
                    None => missing.push(neighbor),
                }
                session_full += usize::from(session.has_resident_or_parked_chunk(neighbor));
            }
        }
        let marks_ref = &marks;
        let samples: Vec<_> = marks
            .sections()
            .iter()
            .enumerate()
            .flat_map(|(section, values)| {
                values.iter().filter_map(move |&packed| {
                    marks_ref.unpack(section, packed, position.x, position.z)
                })
            })
            .take(8)
            .map(|[x, y, z]| {
                let state = chunk
                    .block(x, y, z)
                    .map(|state| state.name.to_string_lossy())
                    .unwrap_or_else(|| "<missing>".into());
                ((x, y, z), state)
            })
            .collect();
        eprintln!(
            "pending postprocessing {position:?}: {count} marks, holder={:?}, 3x3 disk FULL={disk_full}, session loaded={session_full}, missing={missing:?}, incomplete={incomplete:?}, samples={samples:?}",
            holders.get(&position)
        );
    }
    Ok(())
}
