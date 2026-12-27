use super::*;
use native_resources::carver::tags::CarverBlockTags;
use native_session::worldgen::TerrainGenerator;
use native_world::loaded::World;
use serde_json::json;
use std::time::{Duration, Instant};

struct Fixture;

impl ResourceProvider for Fixture {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path == "data/minecraft/worldgen/biome/plains.json" {
            return Ok(Some(br#"{"has_precipitation":true,"temperature":0.8,"downfall":0.4,"carvers":[],"features":[]}"#.to_vec()));
        }
        Ok(path
            .starts_with("data/minecraft/tags/")
            .then(|| br#"{"values":[]}"#.to_vec()))
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        if folder == "worldgen/biome" {
            Ok(vec![ResourceId::parse("minecraft:plains")?])
        } else {
            Ok(Vec::new())
        }
    }
}

fn synthetic_ready() -> Result<GenerationReady> {
    let mut resources = Fixture;
    let blocks = ["minecraft:air", "minecraft:stone", "minecraft:water"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let tags = CarverBlockTags::load(&mut resources, &blocks)?;
    let definition = json!({
        "type":"noise",
        "biome_source":{"type":"fixed","biome":"minecraft:plains"},
        "settings":{
            "noise":{"min_y":0,"height":16},"legacy_random_source":false,"sea_level":8,
            "default_block":"minecraft:stone","default_fluid":"minecraft:water",
            "disable_mob_generation":true,"spawn_target":[],
            "material_rule":{"type":"block","result_state":"minecraft:stone"},
            "noise_router":{"final_density":1,"temperature":0,"vegetation":0,
                "continents":0,"erosion":0,"depth":0,"ridges":0,"chunk_surface_level":8}
        }
    });
    let generator =
        TerrainGenerator::without_terrain_adjustments(&mut resources, &definition, 42, 0, 16)?;
    let batch = FreshTerrainBatch::new_without_structures(generator, tags, "minecraft:overworld")?;
    Ok(GenerationReady {
        batch,
        mesh: MeshJob {
            revision: 7,
            biome_blend: 0,
            origin: IVec3::ZERO,
            world: Arc::new(World::new("minecraft:overworld")),
            targets: Some(Arc::new(BTreeSet::new())),
        },
        worldgen_settings_draft: None,
        spawn_origin: None,
        suggested_spawn: None,
        player_spawn: None,
        initial_clocks: None,
        hut_generation: None,
        entity_collision_registry: None,
        level_settings: None,
        pack_snapshot: None,
        initial_respawn: None,
        postprocessed: None,
    })
}

/// Stop the worker at its final return so cancellation wins that exact race.
pub(crate) fn completed_during_cancellation() -> Result<(GenerationWorker, Arc<World>)> {
    let ready = synthetic_ready()?;
    let world = Arc::clone(&ready.mesh.world);
    let (entered_send, entered) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let worker = GenerationWorker::spawn_owned(
        ready,
        move |ready, _, progress| {
            note_step(progress, ChunkPos { x: 4, z: -2 }, GenerationStage::Light);
            entered_send.send(())?;
            released.recv()?;
            Ok(Some(ready))
        },
        |task| thread::Builder::new().spawn(task).map(|_| ()),
    )
    .map_err(|(_, error)| error)?;
    entered.recv_timeout(Duration::from_secs(10))?;
    worker.cancel();
    release.send(())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while worker.progress().phase != GenerationPhase::Cancelled {
        ensure!(Instant::now() < deadline, "cancelled worker did not finish");
        thread::yield_now();
    }
    Ok((worker, world))
}

#[test]
fn completed_generation_survives_cancellation_at_worker_return() -> Result<()> {
    let (worker, world) = completed_during_cancellation()?;
    assert!(matches!(
        worker.result.recv_timeout(Duration::from_secs(10))?,
        GenerationResult::Cancelled
    ));
    let retained = worker
        .take_cancelled_ready()
        .context("completed generation was discarded")?;
    assert!(Arc::ptr_eq(&retained.mesh.world, &world));
    assert_eq!(retained.mesh.revision, 7);
    assert!(worker.take_cancelled_ready().is_none());
    Ok(())
}

#[test]
fn ordinary_completion_closes_the_optional_cancelled_result() -> Result<()> {
    let ready = synthetic_ready()?;
    let world = Arc::clone(&ready.mesh.world);
    let worker = GenerationWorker::spawn_owned(
        ready,
        |ready, _, _| Ok(Some(ready)),
        |task| thread::Builder::new().spawn(task).map(|_| ()),
    )
    .map_err(|(_, error)| error)?;
    let returned = match worker.result.recv_timeout(Duration::from_secs(10))? {
        GenerationResult::Ready(ready) => ready,
        _ => anyhow::bail!("completed generation was not returned"),
    };
    assert!(Arc::ptr_eq(&returned.mesh.world, &world));
    assert!(matches!(
        worker.cancelled_ready.try_recv(),
        Err(TryRecvError::Disconnected)
    ));
    Ok(())
}
