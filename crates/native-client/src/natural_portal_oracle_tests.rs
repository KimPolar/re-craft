//! Capture actual generated terrain at the portal placement boundary.
use anyhow::{Context, Result, ensure};
use native_session::worldgen::portal_oracle;
use native_world::loaded::ChunkPos;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::generation_worker::{GenerationResult, GenerationWorker};

#[path = "natural_portal_fixture.rs"]
mod fixture;

#[test]
#[ignore = "requires Minecraft Java Edition 26.3, Java 25 and structured terrain generation"]
fn generated_portal_matches_java_on_natural_terrain() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut settings = crate::world_creation::WorldCreationSettings::new("Test".into());
    settings.seed = crate::chat_input::ChatInput::field("-1");
    settings.generate_structures = true;
    let frozen = settings.freeze(game.clone(), None);
    let source = ChunkPos { x: 20, z: 19 };
    let targets = BTreeSet::from([source, ChunkPos { x: 21, z: 19 }, ChunkPos { x: 21, z: 21 }]);
    let (sender, receiver) = mpsc::channel();
    let worker = GenerationWorker::start_with_structures(
        move || {
            portal_oracle::capture_on_current_thread(source, sender)?;
            crate::fresh_generation::prepare_with_structures_and_difficulty(
                frozen.generation,
                Some(native_persistence::world::Difficulty::Normal),
            )
        },
        targets.clone(),
        1,
        0,
        glam::IVec3::new(source.x * 16, 0, source.z * 16),
    )?;
    let started = Instant::now();
    let mut next_report = started + Duration::from_secs(30);
    loop {
        match worker.try_result()? {
            Some(GenerationResult::Ready(ready)) => {
                ensure!(
                    ready
                        .mesh
                        .targets
                        .as_ref()
                        .is_some_and(|actual| targets.is_subset(actual)),
                    "portal chunks missing"
                );
                break;
            }
            Some(GenerationResult::Failed(error)) => return Err(error.context("portal generation")),
            Some(GenerationResult::Cancelled) => anyhow::bail!("portal generation cancelled"),
            None => {}
        }
        let now = Instant::now();
        if now >= next_report {
            eprintln!(
                "portal generation after {:?}: {:?}",
                now - started,
                worker.progress()
            );
            next_report = now + Duration::from_secs(30);
        }
        ensure!(
            now.duration_since(started) < Duration::from_secs(900),
            "portal generation timed out"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let observation = receiver
        .try_recv()
        .context("portal capture missing")?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        observation.start.chunk == [source.x, source.z],
        "wrong portal captured"
    );
    ensure!(
        observation.min_y == -64 && observation.height == 384,
        "unexpected world height"
    );
    let mut changed = 0;
    for position in &observation.writable {
        for y in observation.min_y..observation.min_y + observation.height {
            for z in position.z * 16..position.z * 16 + 16 {
                for x in position.x * 16..position.x * 16 + 16 {
                    let before = observation
                        .before
                        .block(x, y, z)
                        .context("captured source block missing")?;
                    let after = observation
                        .after
                        .block(x, y, z)
                        .context("captured output block missing")?;
                    changed += usize::from(before != after);
                }
            }
        }
    }
    ensure!(changed > 0, "portal did not change captured terrain");
    eprintln!(
        "captured {} changed blocks for {:?} at {:?}, clip {:?}, seed {}",
        changed,
        observation.start.piece.template,
        observation.start.piece.position,
        observation.clip,
        observation.random_seed
    );
    fixture::compare(&observation, &game)?;
    Ok(())
}
