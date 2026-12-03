//! Developer-only, optimized timing of the undecorated terrain pipeline.
//!
//! Set `RECRAFT_RUN_TERRAIN_BENCH=1`, then run
//! `cargo bench -p native-session --bench terrain_generation --features terrain-benchmark`.
//! The client release does not compile or embed this benchmark.
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use native_resources::{
    block_registry::GeneratedBlockRegistry,
    carver::{schedule::CarverCache, tags::CarverBlockTags},
    density::DensityEvaluator,
    noise_stage::NoiseStageGenerator,
    packs::{ResourceProvider, ResourceStack},
    surface_pass::SurfaceBlockKind,
    surface_rules::{SeededSurfaceInputs, SurfaceRuleCompiler},
};
use native_session::worldgen::{
    CarvedTerrainWorld, CarverBlockState, FreshTerrainBatch, TerrainGenerator,
    materialize_carved_terrain, resolve_generated_terrain_state, schedule::GenerationStage,
};
use native_world::{
    biome_zoom::{BiomeZoomCache, obfuscate_seed},
    fluid::FluidState,
    loaded::ChunkPos,
};
use serde_json::Value;

const TARGETS: [ChunkPos; 3] = [
    ChunkPos { x: 20, z: 19 },
    ChunkPos { x: 21, z: 19 },
    ChunkPos { x: 21, z: 21 },
];
const MEASURED_SAMPLES: usize = 5;

#[derive(Default)]
struct StageTiming {
    steps: usize,
    elapsed: Duration,
}

struct Sample {
    setup: Duration,
    generation: Duration,
    stages: BTreeMap<GenerationStage, StageTiming>,
    fingerprint: u64,
}

#[derive(Default)]
struct PartTiming {
    biomes: Duration,
    density: Duration,
    noise: Duration,
    preliminary: Duration,
    surface_setup: Duration,
    surface: Duration,
    mask: Duration,
    carving: Duration,
    materialize: Duration,
    fingerprint: u64,
}

fn classify(value: &Value, registry: &GeneratedBlockRegistry) -> Result<CarverBlockState> {
    let state = resolve_generated_terrain_state(value, registry)?;
    Ok(CarverBlockState {
        is_air: matches!(
            state.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ),
        has_fluid: FluidState::from_block(&state)
            .map_err(anyhow::Error::msg)?
            .is_some(),
    })
}

/// Hash resolved block and biome values, along with ordered postprocessing
/// data, without depending on registry insertion order.
fn fingerprint(terrain: &CarvedTerrainWorld) -> Result<u64> {
    let world = terrain.snapshot();
    let mut hash = DefaultHasher::new();
    for pos in TARGETS {
        pos.x.hash(&mut hash);
        pos.z.hash(&mut hash);
        let chunk = world.chunks.get(&pos).context("target chunk missing")?;
        for y in -4..20 {
            let section = chunk.sections.get(&y).context("target section missing")?;
            for &id in section
                .blocks
                .as_ref()
                .context("block data missing")?
                .iter()
            {
                let state = world.state(id).context("block state missing")?;
                state.name.hash(&mut hash);
                for (name, value) in &state.properties {
                    name.hash(&mut hash);
                    value.hash(&mut hash);
                }
            }
            for &id in section
                .biomes
                .as_ref()
                .context("biome data missing")?
                .iter()
            {
                world
                    .biome_by_id(id)
                    .context("biome missing")?
                    .hash(&mut hash);
            }
        }
        terrain
            .fluid_postprocessing(pos)
            .context("fluid postprocessing missing")?
            .hash(&mut hash);
        for marks in [
            terrain.noise_postprocessing(pos),
            terrain.surface_postprocessing(pos),
            terrain.carver_postprocessing(pos),
        ] {
            marks
                .context("ordered postprocessing missing")?
                .sections()
                .hash(&mut hash);
        }
    }
    Ok(hash.finish())
}

fn sample(game: &Path) -> Result<Sample> {
    let setup_started = Instant::now();
    let mut resources = ResourceStack::open(game)?;
    let preset: Value = serde_json::from_slice(
        &resources
            .read_builtin_data("data/minecraft/worldgen/world_preset/normal.json")?
            .context("normal world preset missing")?,
    )?;
    let dimension = "minecraft:overworld";
    let definition = &preset["dimensions"][dimension]["generator"];
    let ids = resources.vanilla_block_ids()?;
    let tags = CarverBlockTags::load(&mut resources, &ids)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let generator =
        TerrainGenerator::without_terrain_adjustments(&mut resources, definition, -1, -64, 384)?;
    let mut batch = FreshTerrainBatch::new_without_structures(generator, tags, dimension)?;
    for pos in TARGETS {
        batch.request(pos)?;
    }
    let setup = setup_started.elapsed();
    let mut classify = |value: &Value| classify(value, &registry);
    let mut resolve = |value: &Value| resolve_generated_terrain_state(value, &registry);
    let mut stages = BTreeMap::<GenerationStage, StageTiming>::new();
    let generation_started = Instant::now();
    loop {
        let started = Instant::now();
        let next = batch.step(&mut resources, &mut classify, &mut resolve)?;
        let elapsed = started.elapsed();
        let Some((_, stage)) = next else { break };
        let timing = stages.entry(stage).or_default();
        timing.steps += 1;
        timing.elapsed += elapsed;
    }
    let generation = generation_started.elapsed();
    let (_, _, terrain, _) = batch.into_parts()?;
    Ok(Sample {
        setup,
        generation,
        stages,
        fingerprint: fingerprint(&terrain.context("generated terrain missing")?)?,
    })
}

/// Time the constituent terrain operations separately. Noise is a subset of
/// surface generation, so its time must not be added to the other timings.
fn parts(game: &Path) -> Result<PartTiming> {
    let mut resources = ResourceStack::open(game)?;
    let preset: Value = serde_json::from_slice(
        &resources
            .read_builtin_data("data/minecraft/worldgen/world_preset/normal.json")?
            .context("normal world preset missing")?,
    )?;
    let dimension = "minecraft:overworld";
    let definition = &preset["dimensions"][dimension]["generator"];
    let ids = resources.vanilla_block_ids()?;
    let tags = CarverBlockTags::load(&mut resources, &ids)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let mut generator =
        TerrainGenerator::without_terrain_adjustments(&mut resources, definition, -1, -64, 384)?;
    let noise_stage = NoiseStageGenerator::load_without_terrain_adjustments(
        &mut resources,
        "minecraft:overworld",
        -1,
    )?;
    let settings: Value = serde_json::from_slice(
        &resources
            .read_data("data/minecraft/worldgen/noise_settings/overworld.json")?
            .context("overworld noise settings missing")?,
    )?;
    let rule = SurfaceRuleCompiler::new(&mut resources).compile(
        settings
            .get("material_rule")
            .context("surface material rule missing")?,
    )?;
    let mut evaluator = DensityEvaluator::default();
    let mut noise_evaluator = DensityEvaluator::default();
    let mut density_evaluator = DensityEvaluator::default();
    let mut preliminary_evaluator = DensityEvaluator::default();
    let mut carvers = CarverCache::default();
    let mut neighborhood = generator.biome_neighborhood()?;
    let mut required = BTreeSet::new();
    for pos in TARGETS {
        for dx in -1..=1 {
            for dz in -1..=1 {
                required.insert([pos.x + dx, pos.z + dz]);
            }
        }
    }
    let mut result = PartTiming::default();
    let started = Instant::now();
    for pos in required {
        neighborhood.insert(std::sync::Arc::new(
            generator.generate_biomes(pos, &mut evaluator)?,
        ))?;
    }
    result.biomes = started.elapsed();
    let mut assembled: Option<CarvedTerrainWorld> = None;
    for pos in TARGETS {
        let chunk_pos = [pos.x, pos.z];
        let started = Instant::now();
        std::hint::black_box(noise_stage.router().sample_chunk_density(
            &mut density_evaluator,
            pos.x,
            pos.z,
        )?);
        result.density += started.elapsed();
        let started = Instant::now();
        std::hint::black_box(generator.generate_noise(&mut noise_evaluator, chunk_pos)?);
        result.noise += started.elapsed();
        let started = Instant::now();
        std::hint::black_box(noise_stage.preliminary_surface(
            &mut preliminary_evaluator,
            pos.x,
            pos.z,
        )?);
        result.preliminary += started.elapsed();
        let started = Instant::now();
        std::hint::black_box(SeededSurfaceInputs::without_terrain_adjustments(
            &mut resources,
            &rule,
            -1,
            noise_stage.random_algorithm(),
            [pos.x * 16, -64, pos.z * 16],
            [16, 384, 16],
        )?);
        result.surface_setup += started.elapsed();
        let started = Instant::now();
        let mut chunk = generator.generate_surface(
            &mut resources,
            &mut evaluator,
            chunk_pos,
            &neighborhood,
            |value| {
                let block = classify(value, &registry)?;
                Ok(if block.is_air {
                    SurfaceBlockKind::Air
                } else if block.has_fluid {
                    SurfaceBlockKind::Fluid
                } else {
                    SurfaceBlockKind::Solid
                })
            },
        )?;
        result.surface += started.elapsed();
        let started = Instant::now();
        let mask = generator.generate_carving_mask(
            &mut resources,
            &mut evaluator,
            &mut carvers,
            chunk_pos,
        )?;
        result.mask += started.elapsed();
        let started = Instant::now();
        generator.apply_carving_to_surface(
            &mut resources,
            &mut evaluator,
            &mut chunk,
            &mask,
            &tags,
            |value| classify(value, &registry),
        )?;
        result.carving += started.elapsed();
        let started = Instant::now();
        let biome = neighborhood
            .chunk(chunk_pos)
            .context("biome chunk missing")?;
        let terrain = materialize_carved_terrain(chunk, biome, dimension, |value| {
            resolve_generated_terrain_state(value, &registry)
        })?;
        match &mut assembled {
            Some(world) => world.insert(&terrain)?,
            None => assembled = Some(CarvedTerrainWorld::new(terrain)),
        }
        result.materialize += started.elapsed();
    }
    result.fingerprint = fingerprint(&assembled.context("generated terrain missing")?)?;
    Ok(result)
}

fn median(mut durations: Vec<Duration>) -> Duration {
    durations.sort_unstable();
    durations[durations.len() / 2]
}

/// Reproduce the surface pass's X/Z columns and descending Y lookups.
fn biome_zoom() -> (Duration, u64) {
    let mut hash = DefaultHasher::new();
    let seed = obfuscate_seed(-1);
    let started = Instant::now();
    for pos in TARGETS {
        let mut cache = BiomeZoomCache::new(seed);
        for x in 0..16 {
            for z in 0..16 {
                for y in (-64..320).rev() {
                    let quart =
                        cache.quart_position(glam::IVec3::new(pos.x * 16 + x, y, pos.z * 16 + z));
                    quart.x.hash(&mut hash);
                    quart.y.hash(&mut hash);
                    quart.z.hash(&mut hash);
                }
            }
        }
    }
    (started.elapsed(), hash.finish())
}

fn main() -> Result<()> {
    if std::env::var_os("RECRAFT_RUN_TERRAIN_BENCH").is_none() {
        eprintln!("Set RECRAFT_RUN_TERRAIN_BENCH to run the local terrain benchmark");
        return Ok(());
    }
    let game = match std::env::var_os("MINECRAFT_DIR") {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            native_resources::default_minecraft_dir().context("Minecraft directory unavailable")?
        }
    };
    let warmup = sample(&game)?;
    let mut samples = Vec::with_capacity(MEASURED_SAMPLES);
    for _ in 0..MEASURED_SAMPLES {
        let next = sample(&game)?;
        ensure!(
            next.fingerprint == warmup.fingerprint,
            "generated terrain changed between samples"
        );
        ensure!(
            next.stages.len() == warmup.stages.len(),
            "generation stages changed"
        );
        for (stage, timing) in &warmup.stages {
            ensure!(
                next.stages
                    .get(stage)
                    .is_some_and(|next| next.steps == timing.steps),
                "generation step count changed at {stage:?}"
            );
        }
        samples.push(next);
    }
    let mut detail = Vec::with_capacity(MEASURED_SAMPLES);
    for _ in 0..MEASURED_SAMPLES {
        let next = parts(&game)?;
        ensure!(
            next.fingerprint == warmup.fingerprint,
            "direct terrain differs from the batch"
        );
        detail.push(next);
    }
    let zoom_warmup = biome_zoom();
    let mut zoom_samples = Vec::with_capacity(MEASURED_SAMPLES);
    for _ in 0..MEASURED_SAMPLES {
        let next = biome_zoom();
        ensure!(
            next.1 == zoom_warmup.1,
            "biome zoom changed between samples"
        );
        zoom_samples.push(next.0);
    }
    println!("Minecraft 26.3, overworld seed -1, three undecorated portal-area chunks");
    println!(
        "warmup + {MEASURED_SAMPLES} samples; resolved terrain fingerprint {:016x}",
        warmup.fingerprint
    );
    println!(
        "setup median: {:.3} ms",
        median(samples.iter().map(|s| s.setup).collect()).as_secs_f64() * 1000.0
    );
    println!(
        "generation median: {:.3} ms",
        median(samples.iter().map(|s| s.generation).collect()).as_secs_f64() * 1000.0
    );
    for (stage, timing) in &warmup.stages {
        let duration = median(samples.iter().map(|s| s.stages[stage].elapsed).collect());
        println!(
            "{stage:?}: {} steps, {:.3} ms median",
            timing.steps,
            duration.as_secs_f64() * 1000.0
        );
    }
    println!(
        "terrain detail for three chunks (density is included in noise; noise, preliminary and setup in surface):"
    );
    let components: [(&str, fn(&PartTiming) -> Duration); 9] = [
        ("biomes", |timing: &PartTiming| timing.biomes),
        ("density only", |timing: &PartTiming| timing.density),
        ("noise only", |timing: &PartTiming| timing.noise),
        ("preliminary surface", |timing: &PartTiming| {
            timing.preliminary
        }),
        ("surface input setup", |timing: &PartTiming| {
            timing.surface_setup
        }),
        ("surface including noise", |timing: &PartTiming| {
            timing.surface
        }),
        ("carving mask", |timing: &PartTiming| timing.mask),
        ("apply carving", |timing: &PartTiming| timing.carving),
        ("materialize", |timing: &PartTiming| timing.materialize),
    ];
    for (name, get) in components {
        let duration = median(detail.iter().map(get).collect());
        println!("{name}: {:.3} ms median", duration.as_secs_f64() * 1000.0);
    }
    println!(
        "biome zoom: {:.3} ms median, fingerprint {:016x}",
        median(zoom_samples).as_secs_f64() * 1000.0,
        zoom_warmup.1
    );
    Ok(())
}
