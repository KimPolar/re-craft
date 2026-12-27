//! Compare selecting a spawn-area view with cloning and filtering the world.
//! Run with `cargo bench -p native-world --bench chunk_view --features chunk-import-benchmark`.

use std::{
    collections::{BTreeMap, BTreeSet},
    hint::black_box,
    sync::Arc,
    time::{Duration, Instant},
};

use native_world::loaded::{Chunk, ChunkPos, SavedBlockEntities, SavedBlockTick, World};

const SAMPLES: usize = 7;
const ITERATIONS: usize = 200;

fn source(count: i32, sidecars: bool) -> World {
    let mut world = World::new("minecraft:overworld");
    for x in 0..count {
        let pos = ChunkPos { x, z: 0 };
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: BTreeMap::new(),
            }),
        );
        if sidecars && x % 4 == 0 {
            world.saved_block_ticks.insert(
                pos,
                vec![SavedBlockTick {
                    block: "minecraft:water".into(),
                    position: [x * 16, 0, 0],
                    delay: 1,
                    priority: 0,
                }],
            );
            world
                .saved_block_entities
                .insert(pos, SavedBlockEntities::Empty);
        }
    }
    world
}

fn clone_and_filter(source: &World, targets: &BTreeSet<ChunkPos>) -> World {
    let mut world = source.clone();
    world.chunks.retain(|pos, _| targets.contains(pos));
    world.missing_chunks.retain(|pos| targets.contains(pos));
    world
        .saved_block_ticks
        .retain(|pos, _| targets.contains(pos));
    world
        .saved_fluid_ticks
        .retain(|pos, _| targets.contains(pos));
    world
        .saved_block_entities
        .retain(|pos, _| targets.contains(pos));
    world
        .live_block_entities
        .retain(|pos, _| targets.contains(pos));
    world
}

fn measure(mut build: impl FnMut() -> World) -> Duration {
    let mut times = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            black_box(build());
        }
        times.push(started.elapsed());
    }
    times.sort();
    times[SAMPLES / 2]
}

fn main() {
    for (size, selected_count, sidecars) in [
        (96, 25, false),
        (96, 25, true),
        (96, 96, false),
        (96, 96, true),
        (1024, 25, false),
        (1024, 25, true),
    ] {
        let targets: BTreeSet<_> = (0..selected_count).map(|x| ChunkPos { x, z: 0 }).collect();
        let world = source(size, sidecars);
        let before = clone_and_filter(&world, &targets);
        let selected = world.selected_chunk_view(&targets);
        assert_eq!(
            before.chunks.keys().collect::<Vec<_>>(),
            selected.chunks.keys().collect::<Vec<_>>()
        );
        assert_eq!(before.saved_block_ticks, selected.saved_block_ticks);
        assert_eq!(before.saved_block_entities, selected.saved_block_entities);
        let baseline = measure(|| clone_and_filter(black_box(&world), black_box(&targets)));
        let selected = measure(|| black_box(&world).selected_chunk_view(black_box(&targets)));
        println!(
            "{size} source chunks, {selected_count} selected, sidecars={sidecars}: clone/filter {:.1} µs, selected view {:.1} µs",
            baseline.as_secs_f64() * 1_000_000.0 / ITERATIONS as f64,
            selected.as_secs_f64() * 1_000_000.0 / ITERATIONS as f64,
        );
    }
}
