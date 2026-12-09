//! Synthetic chunk-import timing, excluded from the client release.
//!
//! Run with `RECRAFT_RUN_CHUNK_IMPORT_BENCH=1 cargo bench -p native-world
//! --bench chunk_import --features chunk-import-benchmark`.
use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    hint::black_box,
    sync::Arc,
    time::{Duration, Instant},
};

use native_world::loaded::{BiomeId, BlockState, BlockStateId, Chunk, ChunkPos, Section, World};

const CHUNKS: i32 = 96;
const SAMPLES: usize = 7;

fn block(index: usize) -> BlockState {
    BlockState {
        name: format!("minecraft:benchmark_block_{index:04}"),
        properties: BTreeMap::from([("variant".into(), (index % 8).to_string())]),
    }
}

fn biome(index: usize) -> String {
    format!("minecraft:benchmark_biome_{index:03}")
}

fn source(states: usize, biomes: usize) -> World {
    let mut world = World::new("minecraft:overworld");
    for index in 0..states {
        world.intern_state(block(index));
    }
    for index in 0..biomes {
        world.intern_biome(biome(index));
    }
    let sections: BTreeMap<_, _> = (-4i8..20)
        .map(|y| {
            let blocks = Box::new(std::array::from_fn(|i| {
                BlockStateId(((i * 17 + usize::from((y + 4) as u8) * 19) % states) as u32)
            }));
            let biomes = Box::new(std::array::from_fn(|i| {
                BiomeId(((i * 3 + usize::from((y + 4) as u8)) % biomes) as u32)
            }));
            (
                y,
                Arc::new(Section {
                    blocks: Some(blocks),
                    biomes: Some(biomes),
                    block_light: None,
                    sky_light: None,
                }),
            )
        })
        .collect();
    for x in 0..CHUNKS {
        let position = ChunkPos { x, z: -1 };
        world.chunks.insert(
            position,
            Arc::new(Chunk {
                position,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: sections.clone(),
            }),
        );
    }
    world
}

fn fingerprint(world: &World) -> u64 {
    let mut hash = DefaultHasher::new();
    for (id, state) in world.states() {
        id.0.hash(&mut hash);
        state.name.hash(&mut hash);
        for (key, value) in &state.properties {
            key.hash(&mut hash);
            value.hash(&mut hash);
        }
    }
    for name in world.biomes() {
        name.hash(&mut hash);
    }
    for (position, chunk) in &world.chunks {
        position.x.hash(&mut hash);
        position.z.hash(&mut hash);
        chunk.status.hash(&mut hash);
        chunk.block_light_correct.hash(&mut hash);
        for (y, section) in &chunk.sections {
            y.hash(&mut hash);
            let blocks = section.blocks.as_ref().unwrap();
            let biomes = section.biomes.as_ref().unwrap();
            for index in [0, 15, 255, 4095] {
                world.state(blocks[index]).unwrap().name.hash(&mut hash);
            }
            for index in [0, 7, 63] {
                world.biome_by_id(biomes[index]).unwrap().hash(&mut hash);
            }
        }
    }
    hash.finish()
}

fn sample(source: &World, initial: &World) -> (Duration, u64) {
    let mut world = initial.clone();
    let started = Instant::now();
    for position in source.chunks.keys() {
        assert!(world.import_chunk(black_box(source), *position).unwrap());
    }
    let elapsed = started.elapsed();
    assert_eq!(world.chunks.len(), CHUNKS as usize);
    (elapsed, fingerprint(&world))
}

fn measure(label: &str, source: &World, initial: &World) {
    let (_, expected) = sample(source, initial);
    let mut times = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let (elapsed, actual) = sample(source, initial);
        assert_eq!(actual, expected, "{label} changed between runs");
        times.push(elapsed);
    }
    times.sort();
    println!(
        "{label}: {:.3} ms / {CHUNKS} chunks, fingerprint {expected:016x}",
        times[SAMPLES / 2].as_secs_f64() * 1000.0
    );
}

fn main() {
    if std::env::var_os("RECRAFT_RUN_CHUNK_IMPORT_BENCH").as_deref()
        != Some(std::ffi::OsStr::new("1"))
    {
        eprintln!("Set RECRAFT_RUN_CHUNK_IMPORT_BENCH=1 to run the benchmark");
        return;
    }
    let large = source(2048, 64);
    let mut shared = World::new("minecraft:overworld");
    assert!(shared.adopt_registries_snapshot(&large.registries_snapshot()));
    measure("shared_registry", &large, &shared);

    let mut larger = shared.clone();
    larger.intern_state(block(2048));
    larger.intern_biome(biome(64));
    measure("source_is_prefix", &large, &larger);

    let mut smaller = World::new("minecraft:overworld");
    for index in 0..1024 {
        smaller.intern_state(block(index));
    }
    for index in 0..32 {
        smaller.intern_biome(biome(index));
    }
    measure("destination_is_prefix", &large, &smaller);

    let local = source(192, 24);
    let mut reordered = World::new("minecraft:overworld");
    for index in (0..1024).rev() {
        reordered.intern_state(block(index));
    }
    for index in (0..64).rev() {
        reordered.intern_biome(biome(index));
    }
    measure("independent_palette", &local, &reordered);
}
