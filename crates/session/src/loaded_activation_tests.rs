use super::*;
use native_persistence::{
    nbt::{NamedTag, Tag, TagType},
    world::{ChunkArea, DimensionId, LoadedChunk, TARGET_DATA_VERSION},
};
use native_world::loaded::{SavedBlockEntities, SavedChunkActivation};

fn streamed_chunk(pos: ChunkPos, post: Tag) -> World {
    streamed_chunk_with_ticks(pos, post, vec![])
}

fn streamed_chunk_with_ticks(
    pos: ChunkPos,
    post: Tag,
    ticks: Vec<(native_persistence::nbt::JavaString, Tag)>,
) -> World {
    let saved_pos = native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
    let document = streamed_document(pos, post, ticks);
    let area = ChunkArea {
        center: saved_pos,
        radius: 0,
        chunks: BTreeMap::from([(
            saved_pos,
            Arc::new(LoadedChunk {
                position: saved_pos,
                data_version: TARGET_DATA_VERSION,
                status: Some("minecraft:full".into()),
                document: Arc::new(document),
                sections: vec![],
            }),
        )]),
        missing: vec![],
    };
    area.materialize(&DimensionId::parse("overworld").unwrap())
        .unwrap()
}

fn streamed_document(
    pos: ChunkPos,
    post: Tag,
    ticks: Vec<(native_persistence::nbt::JavaString, Tag)>,
) -> NamedTag {
    let mut fields = vec![
        ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
        ("xPos".into(), Tag::Int(pos.x)),
        ("zPos".into(), Tag::Int(pos.z)),
        ("Status".into(), Tag::String("minecraft:full".into())),
        ("PostProcessing".into(), post),
    ];
    fields.extend(ticks);
    NamedTag {
        name: "".into(),
        value: Tag::Compound(fields),
    }
}

fn captured_ticks(world: &World, pos: ChunkPos) -> SavedChunkActivation {
    let blocks = world
        .saved_block_ticks
        .get(&pos)
        .map_or(&[][..], Vec::as_slice);
    let fluids = world
        .saved_fluid_ticks
        .get(&pos)
        .map_or(&[][..], Vec::as_slice);
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            (
                "block_ticks".into(),
                native_persistence::generated_ticks::encode_level_block_ticks(pos, blocks, |_| {
                    true
                })
                .unwrap(),
            ),
            (
                "fluid_ticks".into(),
                native_persistence::generated_ticks::encode_level_fluid_ticks(pos, fluids).unwrap(),
            ),
        ]),
    };
    SavedChunkActivation::Encoded(native_persistence::nbt::write(&document).unwrap().into())
}

#[cfg(windows)]
#[test]
fn captured_save_proves_deferred_holder_data_is_unchanged() -> anyhow::Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::{nbt, world::WorldReader};
    use std::io::Write;

    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/session-save-test-temp");
    std::fs::create_dir_all(&parent)?;
    let directory = tempfile::Builder::new()
        .prefix("deferred-save-proof-")
        .tempdir_in(parent)?;
    let level = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
        )]),
    };
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&level)?)?;
    std::fs::write(directory.path().join("level.dat"), compressed.finish()?)?;

    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let target = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let saved = native_persistence::world::ChunkPos {
        x: target.x,
        z: target.z,
    };
    let post = Tag::List {
        element_type: TagType::List,
        values: vec![
            Tag::List {
                element_type: TagType::Short,
                values: vec![Tag::Short(0)],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        ],
    };
    let document = streamed_document(target, post, vec![]);
    let encoded = nbt::write(&document)?;
    assert!(encoded.len() + 5 <= 4096);
    let mut region = vec![0_u8; 3 * 4096];
    let index = (target.x.rem_euclid(32) + target.z.rem_euclid(32) * 32) as usize;
    region[index * 4..index * 4 + 4].copy_from_slice(&((2_u32 << 8) | 1).to_be_bytes());
    region[8192..8196].copy_from_slice(&((encoded.len() + 1) as u32).to_be_bytes());
    region[8196] = 3;
    region[8197..8197 + encoded.len()].copy_from_slice(&encoded);
    let dimension = DimensionId::parse("overworld")?;
    let region_dir = directory
        .path()
        .join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&region_dir)?;
    let path = region_dir.join(format!(
        "r.{}.{}.mca",
        target.x.div_euclid(32),
        target.z.div_euclid(32)
    ));
    std::fs::write(&path, &region)?;

    let mut reader = WorldReader::open_for_session(directory.path(), dimension.clone())?;
    let guard = reader.session_guard().unwrap();
    let source = reader.read_area(saved, 0)?.materialize(&dimension)?;
    let home_world = Arc::make_mut(&mut session.world);
    home_world.remember_saved_chunk_source_with_activation(
        home,
        [1; 32],
        SavedChunkActivation::Empty,
    );
    home_world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    session.bind_saved_world_session_with_loading(guard.clone())?;
    let mut player = crate::simulation_player::PlayerSimulation::new(
        crate::simulation_tickets::SimulationTickets::default(),
        5,
    );
    player.observe_player(session.player_section().unwrap(), false, true);
    player.run_updates();
    session.player_simulation = Some(PlayerSimulationState {
        player,
        spectators_generate_chunks: true,
        view_distance: 12,
    });
    session.holder_ticking_owner = Some(crate::loading_holders::LoadingHolders::new()?.owner());
    session.queue_chunk_window(home, 1);
    session.queue_streamed_chunk(
        target,
        Some(source),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        Some(guard.read_stamp()?),
    );
    session.apply_streaming();
    assert_eq!(session.deferred_saved_postprocessing.len(), 1);
    assert!(session.validate_saved_chunk_preparation().is_err());
    assert!(session.partial_save_source_positions()?.contains(&saved));

    // The clean, unstarted source can leave memory without rewriting the
    // region. Reading it again must recreate the same pending-work guard.
    session.queue_chunk_window(home, 0);
    session.apply_streaming();
    assert!(!session.world.chunks.contains_key(&target));
    assert!(!session.parked_chunks.contains_key(&target));
    assert!(session.deferred_saved_postprocessing.is_empty());
    assert!(session.validate_saved_chunk_preparation().is_ok());
    assert_eq!(std::fs::read(&path)?, region);
    let source = reader.read_area(saved, 0)?.materialize(&dimension)?;
    session.queue_chunk_window(home, 1);
    session.queue_streamed_chunk(
        target,
        Some(source),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        Some(guard.read_stamp()?),
    );
    session.apply_streaming();
    assert_eq!(session.deferred_saved_postprocessing.len(), 1);
    assert!(session.validate_saved_chunk_preparation().is_err());
    assert_eq!(std::fs::read(&path)?, region);

    let captured = reader.capture_generation_sources([saved])?;
    let proof = session.prove_deferred_saved_postprocessing(&captured)?;
    session.validate_saved_chunk_preparation_with(Some(&proof))?;
    let unrelated = reader.capture_generation_sources([native_persistence::world::ChunkPos {
        x: target.x + 1,
        z: target.z,
    }])?;
    assert!(
        session
            .prove_deferred_saved_postprocessing(&unrelated)
            .is_err()
    );

    session.tick_dirty_chunks.insert(target);
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.tick_dirty_chunks.remove(&target);
    let stray_order = (1, 0, 0, 0);
    session.sand_ticks.insert(
        stray_order,
        SandTickKey {
            x: target.x * 16,
            y: 0,
            z: target.z * 16,
            kind: FallingKind::Sand,
        },
    );
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.sand_ticks.remove(&stray_order);
    session.fluid_ticks.insert(
        stray_order,
        ScheduledFluid {
            key: FluidTickKey {
                x: target.x * 16,
                y: 0,
                z: target.z * 16,
                kind: FluidKind::Water,
                source: true,
            },
        },
    );
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.fluid_ticks.remove(&stray_order);
    session.holder_block_ticking = Arc::new(BTreeSet::from([target]));
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.holder_block_ticking = Arc::new(BTreeSet::new());
    session.holder_entity_ticking = Arc::new(BTreeSet::from([target]));
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.holder_entity_ticking = Arc::new(BTreeSet::new());
    let original = Arc::clone(&session.world.chunks[&target]);
    Arc::make_mut(
        Arc::make_mut(&mut session.world)
            .chunks
            .get_mut(&target)
            .unwrap(),
    )
    .block_light_correct = !original.block_light_correct;
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    Arc::make_mut(&mut session.world)
        .chunks
        .insert(target, original);
    session.prove_deferred_saved_postprocessing(&captured)?;

    let pending = session
        .pending_saved_tick_activation
        .get_mut(&target)
        .unwrap();
    pending.blocks.push(native_world::loaded::SavedBlockTick {
        block: "minecraft:sand".into(),
        position: [target.x * 16, 0, target.z * 16],
        delay: 1,
        priority: 0,
    });
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session
        .pending_saved_tick_activation
        .get_mut(&target)
        .unwrap()
        .blocks
        .clear();

    let pending = session
        .pending_saved_tick_activation
        .remove(&target)
        .unwrap();
    session.fluid_chunks_seen.remove(&target);
    session.prove_deferred_saved_postprocessing(&captured)?;
    session.tick_chunks_needing_dirty.insert(target);
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.tick_chunks_needing_dirty.remove(&target);
    session.fluid_chunks_seen.insert(target);
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session
        .pending_saved_tick_activation
        .insert(target, pending);

    session.set_initial_game_time(0).unwrap();
    let registration: Vec<_> = session.world.chunks.keys().copied().collect();
    assert_eq!(
        session.install_saved_tick_orders(&registration)?,
        (true, true)
    );
    session.prove_deferred_saved_postprocessing(&captured)?;
    let blocks = session.generated_block_order.as_mut().unwrap();
    let original = blocks.queue.container(target).unwrap().clone();
    Arc::make_mut(&mut blocks.queue).schedule(crate::worldgen::chunk_ticks::ScheduledTick {
        kind: "minecraft:sand".into(),
        position: [target.x * 16, 0, target.z * 16],
        trigger: 1,
        priority: 0,
        sub_tick: 0,
    })?;
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    let blocks = session.generated_block_order.as_mut().unwrap();
    Arc::make_mut(&mut blocks.queue).add_container(target, original)?;
    assert!(blocks.park(target));
    assert!(session.generated_fluid_order.as_mut().unwrap().park(target));
    session.prove_deferred_saved_postprocessing(&captured)?;
    assert!(
        session
            .generated_block_order
            .as_mut()
            .unwrap()
            .restore(target)
    );
    assert!(
        session
            .generated_fluid_order
            .as_mut()
            .unwrap()
            .restore(target)
    );

    // A neighboring change can schedule ticks here before the holder has
    // processed the saved marks. Preserve both queues and the original marks.
    session.tick = 4;
    session.game_time = 4;
    let sand = IVec3::new(target.x * 16 + 1, 0, target.z * 16 + 1);
    let water = IVec3::new(target.x * 16 + 2, 0, target.z * 16 + 1);
    session.schedule_sand(sand - session.origin, FallingKind::Sand);
    session.schedule_fluid(
        water - session.origin,
        FluidState {
            kind: FluidKind::Water,
            amount: 8,
            source: true,
            falling: false,
        },
        3,
    );
    assert!(session.draft_block_ticks(target).is_err());
    let proof = session.prove_deferred_saved_postprocessing(&captured)?;
    let block_ticks = session.draft_block_ticks_with_preparation(target, Some(&proof))?;
    let fluid_ticks = session.draft_fluid_ticks_with_preparation(target, Some(&proof))?;
    assert_eq!(block_ticks.len(), 1);
    assert_eq!(block_ticks[0].position, sand.to_array());
    assert_eq!(block_ticks[0].delay, 2);
    assert_eq!(fluid_ticks.len(), 1);
    assert_eq!(fluid_ticks[0].position, water.to_array());
    assert_eq!(fluid_ticks[0].delay, 3);
    let tags = super::tests::test_heightmap_tags();
    let draft = session.draft_dirty_chunk_with_heightmaps_and_preparation(
        target,
        &document,
        &tags,
        |_| unreachable!("tick-only saving must not rebuild terrain"),
        Some(&proof),
    )?;
    assert_eq!(
        draft.document().value.get("PostProcessing"),
        document.value.get("PostProcessing")
    );
    assert_eq!(
        draft.document().value.get("block_ticks"),
        Some(
            &native_persistence::generated_ticks::encode_level_block_ticks(
                target,
                &block_ticks,
                |_| true
            )?
        )
    );
    assert_eq!(
        draft.document().value.get("fluid_ticks"),
        Some(&native_persistence::generated_ticks::encode_level_fluid_ticks(target, &fluid_ticks)?)
    );
    let (&order, _) = session.sand_ticks.iter().next().unwrap();
    let missing_tick = session.sand_ticks.remove(&order).unwrap();
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.sand_ticks.insert(order, missing_tick);
    let chest = (sand.x, sand.y, sand.z);
    session.placed_chests.insert(chest);
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.placed_chests.remove(&chest);
    session.dirty_chunks.insert(target);
    assert!(
        session
            .prove_deferred_saved_postprocessing(&captured)
            .is_err()
    );
    session.dirty_chunks.remove(&target);

    // An external source change must be rejected even if the session's
    // in-memory terrain and holder state still appear unchanged.
    let mut changed = region.clone();
    changed[8197 + encoded.len() - 2] ^= 1;
    std::fs::write(&path, changed)?;
    match reader.capture_generation_sources([saved]) {
        Ok(changed) => assert!(
            session
                .prove_deferred_saved_postprocessing(&changed)
                .is_err()
        ),
        Err(_) => {} // A malformed replacement is rejected during capture.
    }
    Ok(())
}

#[test]
fn parked_holder_defers_only_supported_unregistered_postprocessing() {
    for unsupported_tick in [false, true] {
        let mut session = super::tests::session();
        let home = session.player_chunk().unwrap();
        let target = ChunkPos {
            x: home.x + 2,
            z: home.z,
        };
        let world = Arc::make_mut(&mut session.world);
        world.remember_saved_chunk_source_with_activation(
            home,
            [1; 32],
            SavedChunkActivation::Empty,
        );
        world
            .saved_block_entities
            .insert(home, SavedBlockEntities::Empty);
        session.require_saved_chunk_sources_inner(true).unwrap();
        session.holder_dependencies = Arc::new(BTreeSet::from([target]));
        session.queue_chunk_window(home, 0);
        let post = Tag::List {
            element_type: TagType::List,
            values: vec![
                Tag::List {
                    element_type: TagType::Short,
                    values: vec![Tag::Short(0)],
                },
                Tag::List {
                    element_type: TagType::End,
                    values: vec![],
                },
            ],
        };
        let ticks = if unsupported_tick {
            vec![(
                "block_ticks".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![Tag::Compound(vec![
                        ("i".into(), Tag::String("minecraft:observer".into())),
                        ("x".into(), Tag::Int(target.x * 16)),
                        ("y".into(), Tag::Int(1)),
                        ("z".into(), Tag::Int(target.z * 16)),
                        ("t".into(), Tag::Int(1)),
                        ("p".into(), Tag::Int(0)),
                    ])],
                },
            )]
        } else {
            vec![]
        };
        session.queue_streamed_chunk(
            target,
            Some(streamed_chunk_with_ticks(target, post, ticks)),
            Some(SavedEntityData::Empty),
            Some(SavedPoiData::Missing),
            None,
            None,
        );
        session.apply_streaming();
        assert!(session.parked_chunks.contains_key(&target));
        assert!(!session.fluid_chunks_seen.contains(&target));
        assert!(!session.pending_saved_tick_activation.contains_key(&target));
        assert!(session.validate_saved_chunk_preparation().is_err());
        if unsupported_tick {
            assert!(session.deferred_saved_postprocessing.is_empty());
            assert!(
                session
                    .unresolved_chunk_preparation
                    .keys()
                    .any(|(position, _)| *position == target)
            );
        } else {
            assert_eq!(session.deferred_saved_postprocessing.len(), 1);
            assert!(session.unresolved_chunk_preparation.is_empty());
        }
    }
}

fn deferred_saved_streaming_fixture(
    initially_parked: bool,
    with_saved_tick: bool,
) -> (LoadedSession, ChunkPos, ChunkPos, World) {
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let target = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let world = Arc::make_mut(&mut session.world);
    world.remember_saved_chunk_source_with_activation(home, [1; 32], SavedChunkActivation::Empty);
    world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    session.require_saved_chunk_sources_inner(true).unwrap();
    let mut player = crate::simulation_player::PlayerSimulation::new(
        crate::simulation_tickets::SimulationTickets::default(),
        5,
    );
    player.observe_player(session.player_section().unwrap(), false, true);
    player.run_updates();
    session.player_simulation = Some(PlayerSimulationState {
        player,
        spectators_generate_chunks: true,
        view_distance: 12,
    });
    session.holder_ticking_owner = Some(
        crate::loading_holders::LoadingHolders::new()
            .unwrap()
            .owner(),
    );
    session.holder_dependencies = Arc::new(BTreeSet::from([target]));
    session.queue_chunk_window(home, u8::from(!initially_parked).into());
    let post = Tag::List {
        element_type: TagType::List,
        values: vec![
            Tag::List {
                element_type: TagType::Short,
                values: vec![Tag::Short(0)],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        ],
    };
    let ticks = if with_saved_tick {
        vec![(
            "block_ticks".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![Tag::Compound(vec![
                    ("i".into(), Tag::String("minecraft:sand".into())),
                    ("x".into(), Tag::Int(target.x * 16)),
                    ("y".into(), Tag::Int(1)),
                    ("z".into(), Tag::Int(target.z * 16)),
                    ("t".into(), Tag::Int(17)),
                    ("p".into(), Tag::Int(0)),
                ])],
            },
        )]
    } else {
        vec![]
    };
    let source = streamed_chunk_with_ticks(target, post, ticks);
    session.queue_streamed_chunk(
        target,
        Some(source.clone()),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        None,
    );
    session.apply_streaming();
    assert_eq!(
        session.parked_chunks.contains_key(&target),
        initially_parked
    );
    assert_eq!(
        session.fluid_chunks_seen.contains(&target),
        !initially_parked
    );
    assert_eq!(session.deferred_saved_postprocessing.len(), 1);
    assert!(session.validate_saved_chunk_preparation().is_err());
    (session, home, target, source)
}

#[test]
fn unchanged_deferred_chunks_release_and_recreate_their_saved_work() {
    for (initially_parked, indexed_ticks) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let (mut session, home, target, source) =
            deferred_saved_streaming_fixture(initially_parked, false);
        if indexed_ticks {
            session.set_initial_game_time(0).unwrap();
            let registration: Vec<_> = session.world.chunks.keys().copied().collect();
            assert_eq!(
                session.install_saved_tick_orders(&registration).unwrap(),
                (true, true)
            );
        }
        let fingerprint = source.saved_chunk_source(target).unwrap();
        session.holder_dependencies = Arc::new(BTreeSet::new());
        session.queue_chunk_window(home, 0);
        session.apply_streaming();
        assert!(!session.world.chunks.contains_key(&target));
        assert!(!session.parked_chunks.contains_key(&target));
        assert!(session.world.saved_chunk_source(target).is_none());
        assert!(session.deferred_saved_postprocessing.is_empty());
        assert!(session.validate_saved_chunk_preparation().is_ok());
        assert!(!session.partial_save_source_positions().unwrap().contains(
            &native_persistence::world::ChunkPos {
                x: target.x,
                z: target.z
            }
        ));

        session.holder_dependencies = Arc::new(BTreeSet::from([target]));
        session.queue_streamed_chunk(
            target,
            Some(source),
            Some(SavedEntityData::Empty),
            Some(SavedPoiData::Missing),
            None,
            None,
        );
        session.apply_streaming();
        assert_eq!(session.world.saved_chunk_source(target), Some(fingerprint));
        assert!(session.parked_chunks.contains_key(&target));
        assert_eq!(session.deferred_saved_postprocessing.len(), 1);
        assert!(session.validate_saved_chunk_preparation().is_err());
    }
}

#[test]
fn changed_deferred_chunks_remain_parked_and_guarded() {
    for initially_parked in [false, true] {
        for condition in 0..12 {
            let (mut session, home, target, _) =
                deferred_saved_streaming_fixture(initially_parked, false);
            match condition {
                0 => {
                    let chunk = if initially_parked {
                        session.parked_chunks.get_mut(&target).unwrap()
                    } else {
                        Arc::make_mut(&mut session.world)
                            .chunks
                            .get_mut(&target)
                            .unwrap()
                    };
                    let chunk = Arc::make_mut(chunk);
                    chunk.block_light_correct = !chunk.block_light_correct;
                }
                1 => session.holder_block_ticking = Arc::new(BTreeSet::from([target])),
                2 => session.holder_entity_ticking = Arc::new(BTreeSet::from([target])),
                3 => {
                    session.sand_ticks.insert(
                        (1, 0, 0, 0),
                        SandTickKey {
                            x: target.x * 16,
                            y: 0,
                            z: target.z * 16,
                            kind: FallingKind::Sand,
                        },
                    );
                }
                4 => {
                    session.fluid_ticks.insert(
                        (1, 0, 0, 0),
                        ScheduledFluid {
                            key: FluidTickKey {
                                x: target.x * 16,
                                y: 0,
                                z: target.z * 16,
                                kind: FluidKind::Water,
                                source: true,
                            },
                        },
                    );
                }
                5 => Arc::make_mut(&mut session.world).remember_saved_chunk_source_with_activation(
                    target,
                    [7; 32],
                    SavedChunkActivation::Empty,
                ),
                6 => {
                    session.tick_dirty_chunks.insert(target);
                }
                7 => session.holder_ticking_owner = None,
                8 => {
                    let missing = BlockPosition {
                        x: (target.x + 10) * 16,
                        y: 1,
                        z: target.z * 16,
                    };
                    session
                        .pending_stair_updates
                        .insert(target, BTreeSet::from([missing]));
                }
                9 => {
                    Arc::make_mut(&mut session.world)
                        .saved_block_ticks
                        .entry(target)
                        .or_default()
                        .push(native_world::loaded::SavedBlockTick {
                            block: "minecraft:sand".into(),
                            position: [target.x * 16, 0, target.z * 16],
                            delay: 1,
                            priority: 0,
                        });
                }
                10 => {
                    session
                        .entity_chunks
                        .insert(target, SavedEntityData::Unavailable);
                }
                11 => {
                    session.poi_chunks.insert(target, SavedPoiData::Unavailable);
                }
                _ => unreachable!(),
            }
            session.holder_dependencies = Arc::new(BTreeSet::new());
            session.queue_chunk_window(home, 0);
            session.apply_streaming();
            assert!(
                session.parked_chunks.contains_key(&target),
                "condition {condition}, initially parked {initially_parked}"
            );
            assert!(!session.deferred_saved_postprocessing.is_empty());
            assert!(session.validate_saved_chunk_preparation().is_err());
        }
    }
}

#[test]
fn deferred_source_ticks_survive_eviction_or_remain_parked() {
    for initially_parked in [false, true] {
        let (mut session, home, target, source) =
            deferred_saved_streaming_fixture(initially_parked, true);
        let original = source.saved_block_ticks[&target].clone();
        assert_eq!(original.len(), 1);
        assert_eq!(original[0].delay, 17);
        session.holder_dependencies = Arc::new(BTreeSet::new());
        session.queue_chunk_window(home, 0);
        session.apply_streaming();
        if initially_parked {
            assert!(!session.parked_chunks.contains_key(&target));
            assert!(session.deferred_saved_postprocessing.is_empty());
            session.holder_dependencies = Arc::new(BTreeSet::from([target]));
            session.queue_streamed_chunk(
                target,
                Some(source),
                Some(SavedEntityData::Empty),
                Some(SavedPoiData::Missing),
                None,
                None,
            );
            session.apply_streaming();
            assert_eq!(session.world.saved_block_ticks[&target], original);
            assert!(!session.fluid_chunks_seen.contains(&target));
        } else {
            assert!(session.parked_chunks.contains_key(&target));
            assert_eq!(session.world.saved_block_ticks[&target], original);
            assert_eq!(
                session.pending_saved_tick_activation[&target].blocks,
                original
            );
        }
        assert_eq!(session.deferred_saved_postprocessing.len(), 1);
        assert!(session.validate_saved_chunk_preparation().is_err());
    }
}

#[test]
fn deferred_work_does_not_accumulate_across_chunk_visits() {
    let (mut session, home, _, _) = deferred_saved_streaming_fixture(true, false);
    let post = Tag::List {
        element_type: TagType::List,
        values: vec![
            Tag::List {
                element_type: TagType::Short,
                values: vec![Tag::Short(0)],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        ],
    };
    session.holder_dependencies = Arc::new(BTreeSet::new());
    session.apply_streaming();
    assert!(session.deferred_saved_postprocessing.is_empty());
    for offset in 1..=96 {
        let target = ChunkPos {
            x: home.x + offset,
            z: home.z,
        };
        session.holder_dependencies = Arc::new(BTreeSet::from([target]));
        session.queue_streamed_chunk(
            target,
            Some(streamed_chunk(target, post.clone())),
            Some(SavedEntityData::Empty),
            Some(SavedPoiData::Missing),
            None,
            None,
        );
        session.apply_streaming();
        assert_eq!(session.deferred_saved_postprocessing.len(), 1);
        session.holder_dependencies = Arc::new(BTreeSet::new());
        session.apply_streaming();
        assert!(session.deferred_saved_postprocessing.is_empty());
        assert!(!session.parked_chunks.contains_key(&target));
    }
    assert!(session.validate_saved_chunk_preparation().is_ok());
}

#[test]
fn captured_tick_indexes_are_shared_and_detect_changes_without_clock_changes() {
    use crate::worldgen::chunk_ticks::{ScheduleOutcome, ScheduledTick};
    for fluid in [false, true] {
        let mut session = super::tests::session();
        let home = session.player_chunk().unwrap();
        let world = Arc::make_mut(&mut session.world);
        world.remember_saved_chunk_source_with_activation(
            home,
            [1; 32],
            SavedChunkActivation::Empty,
        );
        world
            .saved_block_entities
            .insert(home, SavedBlockEntities::Empty);
        session.set_initial_game_time(300).unwrap();
        session.require_saved_chunk_sources().unwrap();
        assert_eq!(
            session.install_saved_tick_orders(&[home]).unwrap(),
            (true, true)
        );
        let captured = session.capture_saved_tick_queues().unwrap();
        session.verify_saved_tick_queues(&captured).unwrap();
        let order = if fluid {
            session.generated_fluid_order.as_mut().unwrap()
        } else {
            session.generated_block_order.as_mut().unwrap()
        };
        let tick = ScheduledTick {
            kind: if fluid {
                "minecraft:water"
            } else {
                "minecraft:sand"
            }
            .into(),
            position: [home.x * 16 + 1, 1, home.z * 16 + 1],
            trigger: 305,
            priority: 0,
            sub_tick: 0,
        };
        assert_eq!(
            Arc::make_mut(&mut order.queue).schedule(tick).unwrap(),
            ScheduleOutcome::Added
        );
        assert!(
            session
                .verify_saved_tick_queues(&captured)
                .unwrap_err()
                .to_string()
                .contains("queues changed")
        );
        let unchanged = captured.isolated_region_ticks().unwrap();
        let chunk = unchanged.chunk(home).unwrap();
        assert!(chunk.blocks.pack(300).is_empty());
        assert!(chunk.fluids.pack(300).is_empty());
    }
}

#[test]
fn streamed_pending_work_blocks_save_even_after_clean_chunk_is_evicted() {
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let neighbor = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let world = Arc::make_mut(&mut session.world);
    world.remember_saved_chunk_source_with_activation(home, [1; 32], SavedChunkActivation::Empty);
    world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    session.require_saved_chunk_sources().unwrap();
    session.queue_chunk_window(home, 1);
    session.update(TICK);
    assert!(session.validate_saved_chunk_preparation().is_ok());
    assert_eq!(session.checked_chunk_preparation.get(&home), Some(&[1; 32]));

    let pending = Tag::List {
        element_type: TagType::List,
        values: vec![
            Tag::List {
                element_type: TagType::Short,
                values: vec![Tag::Short(0)],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        ],
    };
    session.queue_streamed_chunk(
        neighbor,
        Some(streamed_chunk(neighbor, pending)),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        None,
    );
    session.update(TICK);
    assert!(session.world.chunks.contains_key(&neighbor));
    let error = session
        .validate_saved_chunk_preparation()
        .unwrap_err()
        .to_string();
    assert!(error.contains("postprocessing"), "{error}");
    assert!(
        session
            .draft_block_ticks(home)
            .unwrap_err()
            .to_string()
            .contains("postprocessing")
    );
    assert!(session.validate_generation_block_readiness().is_err());

    let later = ChunkPos {
        x: home.x,
        z: home.z + 1,
    };
    let empty = Tag::List {
        element_type: TagType::List,
        values: vec![
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        ],
    };
    session.queue_streamed_chunk(
        later,
        Some(streamed_chunk(later, empty)),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        None,
    );
    session.update(TICK);
    assert!(session.saved_chunk_preparation_verified(later));
    assert!(session.validate_saved_chunk_preparation().is_err());

    session.queue_chunk_window(home, 0);
    session.update(TICK);
    assert!(!session.world.chunks.contains_key(&neighbor));
    assert!(session.world.saved_chunk_source(neighbor).is_none());
    assert!(session.validate_saved_chunk_preparation().is_err());
}

#[test]
fn streamed_unsupported_or_dropped_ticks_block_the_session_save() {
    for (field, malformed) in [("block_ticks", false), ("fluid_ticks", true)] {
        let mut session = super::tests::session();
        let home = session.player_chunk().unwrap();
        let neighbor = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let world = Arc::make_mut(&mut session.world);
        world.remember_saved_chunk_source_with_activation(
            home,
            [1; 32],
            SavedChunkActivation::Empty,
        );
        world
            .saved_block_entities
            .insert(home, SavedBlockEntities::Empty);
        session.require_saved_chunk_sources().unwrap();
        session.queue_chunk_window(home, 1);
        session.update(TICK);
        assert!(session.saved_chunk_preparation_verified(home));

        let mut fields = vec![
            (
                "i".into(),
                Tag::String(
                    if malformed {
                        "minecraft:water"
                    } else {
                        "minecraft:observer"
                    }
                    .into(),
                ),
            ),
            ("x".into(), Tag::Int(neighbor.x * 16)),
            ("y".into(), Tag::Int(1)),
            ("z".into(), Tag::Int(neighbor.z * 16)),
            ("p".into(), Tag::Int(0)),
        ];
        if !malformed {
            fields.push(("t".into(), Tag::Int(0)));
        }
        let raw_ticks = Tag::List {
            element_type: TagType::Compound,
            values: vec![Tag::Compound(fields)],
        };
        let empty_post = Tag::List {
            element_type: TagType::End,
            values: vec![],
        };
        let incoming =
            streamed_chunk_with_ticks(neighbor, empty_post, vec![(field.into(), raw_ticks)]);
        if malformed {
            assert!(!incoming.saved_fluid_ticks.contains_key(&neighbor));
        } else {
            assert_eq!(incoming.saved_block_ticks[&neighbor].len(), 1);
        }
        session.queue_streamed_chunk(
            neighbor,
            Some(incoming),
            Some(SavedEntityData::Empty),
            Some(SavedPoiData::Missing),
            None,
            None,
        );
        session.update(TICK);
        assert!(!session.saved_chunk_preparation_verified(neighbor));
        assert!(session.saved_chunk_preparation_verified(home));
        let error = session
            .validate_saved_chunk_preparation()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(if malformed {
                "fluid ticks"
            } else {
                "block ticks"
            }),
            "{error}"
        );
        assert!(session.draft_block_ticks(home).is_err());

        session.queue_chunk_window(home, 0);
        session.update(TICK);
        assert!(!session.world.chunks.contains_key(&neighbor));
        assert!(session.validate_saved_chunk_preparation().is_err());
    }
}

#[test]
fn uncaptured_preparation_is_rejected_only_after_a_tick() {
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    Arc::make_mut(&mut session.world).remember_saved_chunk_source(home, [2; 32]);
    session.require_saved_chunk_sources().unwrap();
    assert!(session.validate_saved_chunk_preparation().is_ok());
    session.update(TICK);
    let error = session
        .validate_saved_chunk_preparation()
        .unwrap_err()
        .to_string();
    assert!(error.contains("was not captured"), "{error}");
}

#[test]
fn intermediate_terrain_can_be_captured_with_pending_saved_preparation() {
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let pending = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let world = Arc::make_mut(&mut session.world);
    world.remember_saved_chunk_source_with_activation(home, [1; 32], SavedChunkActivation::Empty);
    world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    session.require_saved_chunk_sources().unwrap();
    session.queue_chunk_window(home, 1);
    session.queue_streamed_chunk(
        pending,
        Some(streamed_chunk(
            pending,
            Tag::List {
                element_type: TagType::List,
                values: vec![
                    Tag::List {
                        element_type: TagType::Short,
                        values: vec![Tag::Short(0)],
                    },
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ],
            },
        )),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        None,
    );
    session.update(TICK);
    assert!(!session.saved_chunk_preparation_verified(pending));
    assert!(session.validate_saved_chunk_preparation().is_err());
    let source = Arc::clone(&session.world);
    let stage = session
        .capture_generation_terrain_stage(Arc::clone(&source), [home, pending])
        .expect("unchanged block and biome inputs should remain available");
    session.verify_generation_terrain_stage(&stage).unwrap();
    assert!(
        session
            .capture_generation_terrain(&source, [home, pending])
            .is_err()
    );
    assert!(session.validate_saved_chunk_preparation().is_err());

    session.unresolved_other_random_tick = true;
    assert!(session.verify_generation_terrain_stage(&stage).is_err());
    assert!(
        session
            .capture_generation_terrain_stage(Arc::clone(&source), [home, pending])
            .is_err()
    );
    session.unresolved_other_random_tick = false;
    session.unresolved_brushable_lifecycle = true;
    assert!(session.verify_generation_terrain_stage(&stage).is_err());
    session.unresolved_brushable_lifecycle = false;

    Arc::make_mut(&mut session.world).remember_saved_chunk_source(pending, [9; 32]);
    assert!(session.verify_generation_terrain_stage(&stage).is_err());
}

#[test]
fn pending_saved_preparation_defers_ticks_without_stopping_other_chunks() {
    for indexed in [false, true] {
        let template = super::tests::session();
        let home = template.player_chunk().unwrap();
        // Sort the unresolved chunk before the valid chunk so inspection must
        // continue after reporting the first failure.
        let pending = ChunkPos {
            x: home.x - 1,
            z: home.z,
        };
        let mut world = template.world.as_ref().clone();
        let ore = world.intern_state(state("minecraft:redstone_ore", &[("lit", "true")]));
        let sand = world.intern_state(state("minecraft:sand", &[]));
        for position in [pending, home] {
            let mut chunk = world.chunks[&home].as_ref().clone();
            chunk.position = position;
            let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
            section.blocks = Some(Box::new([ore; BLOCK_COUNT]));
            world.chunks.insert(position, Arc::new(chunk));
            let target = [position.x * 16 + 3, 2, position.z * 16 + 4];
            world
                .set_block_id(target[0], target[1], target[2], sand)
                .unwrap();
            world.saved_block_ticks.insert(
                position,
                vec![SavedBlockTick {
                    block: "minecraft:sand".into(),
                    position: target,
                    delay: 0,
                    priority: 0,
                }],
            );
            world.saved_fluid_ticks.insert(
                position,
                vec![SavedFluidTick {
                    fluid: "minecraft:water".into(),
                    position: target,
                    delay: 0,
                    priority: 0,
                }],
            );
            world
                .saved_block_entities
                .insert(position, SavedBlockEntities::Empty);
        }
        let mut marks = native_core::postprocessing::PostProcessing::new(0, 32).unwrap();
        assert!(marks.mark(pending.x * 16, 1, pending.z * 16));
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "PostProcessing".into(),
                native_persistence::postprocessing::encode(&marks),
            )]),
        };
        let activation = SavedChunkActivation::Encoded(
            native_persistence::nbt::write(&document).unwrap().into(),
        );
        world.remember_saved_chunk_source_with_activation(pending, [1; 32], activation);
        let home_ticks = captured_ticks(&world, home);
        let pending_ticks = captured_ticks(&world, pending);
        world.remember_saved_chunk_source_with_activation(home, [2; 32], home_ticks);
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player).unwrap();
        session.set_initial_game_time(42).unwrap();
        if indexed {
            assert_eq!(
                session.install_saved_tick_orders(&[pending, home]).unwrap(),
                (true, true)
            );
        }
        session.require_saved_chunk_sources().unwrap();
        assert!(!session.simulation_allows_block_ticks(pending));
        assert!(!session.simulation_allows_block_ticks(home));
        session.inspect_saved_chunk_preparation();
        assert!(!session.simulation_allows_block_ticks(pending));
        assert!(session.simulation_allows_block_ticks(home));
        assert!(session.validate_saved_chunk_preparation().is_err());

        let fluids = session.collect_due_fluid_ticks();
        assert_eq!(fluids.len(), 1);
        assert_eq!(fluids[0].1.key.x.div_euclid(16), home.x);
        session.advance_block_ticks();
        assert_eq!(session.sand_ticks.len(), 1);
        assert_eq!(
            session
                .sand_ticks
                .first_key_value()
                .unwrap()
                .1
                .x
                .div_euclid(16),
            pending.x
        );
        session.set_random_tick_speed(1);
        session.refresh_random_tick_sections();
        assert_eq!(session.active_random_tick_sections.len(), 1);
        assert_eq!(session.active_random_tick_sections[0].0, home);
        let mut expected_random = native_core::random::BlockRandomPosition::new(123);
        expected_random.next_section_offset();
        session.random_block_position = native_core::random::BlockRandomPosition::new(123);
        session.advance_random_block_ticks();
        assert_eq!(
            session.random_block_position.next_section_offset(),
            expected_random.next_section_offset()
        );

        // Simulate replacing the source with a separately verified clean one.
        // The earlier unresolved effects still prevent saving this session.
        Arc::make_mut(&mut session.world).remember_saved_chunk_source_with_activation(
            pending,
            [3; 32],
            pending_ticks,
        );
        session.inspect_saved_chunk_preparation();
        assert!(session.simulation_allows_block_ticks(pending));
        assert!(session.validate_saved_chunk_preparation().is_err());
        session.refresh_random_tick_sections();
        assert_eq!(session.active_random_tick_sections.len(), 2);
        assert_eq!(session.collect_due_fluid_ticks().len(), 1);
        session.advance_block_ticks();
        assert!(session.sand_ticks.is_empty());
    }
}

#[test]
fn saved_ticks_keep_their_delay_while_postprocessing_is_pending() {
    for indexed in [false, true] {
        let template = super::tests::session();
        let home = template.player_chunk().unwrap();
        let pending = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let mut world = template.world.as_ref().clone();
        let mut chunk = world.chunks[&home].as_ref().clone();
        chunk.position = pending;
        world.chunks.insert(pending, Arc::new(chunk));
        let sand = world.intern_state(state("minecraft:sand", &[]));
        let saved = [pending.x * 16 + 3, 2, pending.z * 16 + 4];
        let new = [pending.x * 16 + 4, 2, pending.z * 16 + 4];
        world
            .set_block_id(saved[0], saved[1], saved[2], sand)
            .unwrap();
        world.set_block_id(new[0], new[1], new[2], sand).unwrap();
        world.saved_block_ticks.insert(
            pending,
            [4, 6]
                .into_iter()
                .map(|delay| SavedBlockTick {
                    block: "minecraft:sand".into(),
                    position: saved,
                    delay,
                    priority: 0,
                })
                .collect(),
        );
        world.saved_fluid_ticks.insert(
            pending,
            vec![SavedFluidTick {
                fluid: "minecraft:water".into(),
                position: saved,
                delay: 4,
                priority: 0,
            }],
        );
        for pos in [home, pending] {
            world
                .saved_block_entities
                .insert(pos, SavedBlockEntities::Empty);
        }
        world.remember_saved_chunk_source_with_activation(
            home,
            [1; 32],
            captured_ticks(&world, home),
        );
        let clean = captured_ticks(&world, pending);
        let mut marks = native_core::postprocessing::PostProcessing::new(0, 32).unwrap();
        assert!(marks.mark(saved[0], saved[1], saved[2]));
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                (
                    "PostProcessing".into(),
                    native_persistence::postprocessing::encode(&marks),
                ),
                (
                    "block_ticks".into(),
                    native_persistence::generated_ticks::encode_level_block_ticks(
                        pending,
                        &world.saved_block_ticks[&pending],
                        |_| true,
                    )
                    .unwrap(),
                ),
                (
                    "fluid_ticks".into(),
                    native_persistence::generated_ticks::encode_level_fluid_ticks(
                        pending,
                        &world.saved_fluid_ticks[&pending],
                    )
                    .unwrap(),
                ),
            ]),
        };
        world.remember_saved_chunk_source_with_activation(
            pending,
            [2; 32],
            SavedChunkActivation::Encoded(
                native_persistence::nbt::write(&document).unwrap().into(),
            ),
        );
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player).unwrap();
        session.require_saved_chunk_sources().unwrap();
        session.set_initial_game_time(42).unwrap();
        if indexed {
            assert_eq!(
                session.install_saved_tick_orders(&[home, pending]).unwrap(),
                (true, true)
            );
        }
        session.inspect_saved_chunk_preparation();
        assert!(!session.saved_chunk_preparation_verified(pending));
        session.tick = 10;
        session.mark_advanced_saved_tick_chunks_dirty();
        assert!(session.tick_chunks_needing_dirty.contains(&pending));
        assert!(!session.tick_dirty_chunks.contains(&pending));
        let saved_relative = IVec3::from_array(saved) - session.origin;
        let new_relative = IVec3::from_array(new) - session.origin;
        session.schedule_sand(saved_relative, FallingKind::Sand);
        session.schedule_sand(new_relative, FallingKind::Sand);
        let water = FluidState {
            kind: FluidKind::Water,
            amount: 8,
            source: true,
            falling: false,
        };
        session.schedule_fluid(saved_relative, water, 3);
        session.schedule_fluid(new_relative, water, 3);
        assert_eq!(session.sand_ticks.len(), 3);
        assert_eq!(session.fluid_ticks.len(), 2);
        assert!(session.collect_due_fluid_ticks().is_empty());
        session.tick = 20;
        let old_blocks: Vec<_> = session
            .sand_ticks
            .iter()
            .map(|(order, key)| (*order, *key))
            .collect();
        let old_fluids: Vec<_> = session
            .fluid_ticks
            .iter()
            .map(|(order, tick)| (*order, tick.key))
            .collect();
        let changed = {
            let world = Arc::make_mut(&mut session.world);
            world.saved_block_ticks.get_mut(&pending).unwrap()[0].delay += 1;
            captured_ticks(world, pending)
        };
        Arc::make_mut(&mut session.world)
            .remember_saved_chunk_source_with_activation(pending, [4; 32], changed);
        session.inspect_saved_chunk_preparation();
        assert!(!session.saved_chunk_preparation_verified(pending));
        assert_eq!(
            old_blocks,
            session
                .sand_ticks
                .iter()
                .map(|(order, key)| (*order, *key))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            old_fluids,
            session
                .fluid_ticks
                .iter()
                .map(|(order, tick)| (*order, tick.key))
                .collect::<Vec<_>>()
        );
        Arc::make_mut(&mut session.world)
            .saved_block_ticks
            .get_mut(&pending)
            .unwrap()[0]
            .delay -= 1;
        let saved_fluid_order = session
            .fluid_ticks
            .iter()
            .find_map(|(order, tick)| (tick.key.x == saved[0]).then_some(*order))
            .unwrap();
        let saved_fluid = session.fluid_ticks.remove(&saved_fluid_order).unwrap();
        Arc::make_mut(&mut session.world).remember_saved_chunk_source_with_activation(
            pending,
            [5; 32],
            clean.clone(),
        );
        session.inspect_saved_chunk_preparation();
        assert!(!session.saved_chunk_preparation_verified(pending));
        assert_eq!(
            old_blocks,
            session
                .sand_ticks
                .iter()
                .map(|(order, key)| (*order, *key))
                .collect::<Vec<_>>()
        );
        if indexed {
            assert!(
                session
                    .generated_block_order
                    .as_ref()
                    .unwrap()
                    .queue
                    .container(pending)
                    .unwrap()
                    .pending_saved()
                    .is_some()
            );
        }
        session.fluid_ticks.insert(saved_fluid_order, saved_fluid);
        // This substitutes a separately confirmed clean source only to test
        // tick timing. It is not proof of actual holder readiness or safe save.
        Arc::make_mut(&mut session.world)
            .remember_saved_chunk_source_with_activation(pending, [3; 32], clean);
        session.inspect_saved_chunk_preparation();
        assert!(session.saved_chunk_preparation_verified(pending));
        assert!(session.validate_saved_chunk_preparation().is_err());
        let block_times: Vec<_> = session
            .sand_ticks
            .iter()
            .map(|(order, key)| (order.0, key.x))
            .collect();
        assert_eq!(
            block_times,
            [(12, new[0]), (24, saved[0]), (26, saved[0])],
            "indexed={indexed}"
        );
        let fluid_times: Vec<_> = session
            .fluid_ticks
            .iter()
            .map(|(order, tick)| (order.0, tick.key.x))
            .collect();
        assert_eq!(
            fluid_times,
            [(13, new[0]), (24, saved[0])],
            "indexed={indexed}"
        );
        let trace: Vec<_> = block_times
            .iter()
            .map(|(due, x)| format!("B {due} {}", x.rem_euclid(16)))
            .chain(
                fluid_times
                    .iter()
                    .map(|(due, x)| format!("F {due} {}", x.rem_euclid(16))),
            )
            .collect();
        assert_eq!(trace, expected_pending_tick_trace());
        if indexed {
            let first = session.collect_generated_block_ticks().unwrap();
            assert_eq!(first.len(), 1);
            assert_eq!(first[0].1.identity().1, new);
        }
        let first = session.collect_due_fluid_ticks();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1.key.x, new[0]);
        session.tick = 23;
        assert!(session.collect_due_fluid_ticks().is_empty());
        session.tick = 24;
        let next = session.collect_due_fluid_ticks();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].1.key.x, saved[0]);
        if indexed {
            let next = session.collect_generated_block_ticks().unwrap();
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].1.identity().1, saved);
            session.tick = 26;
            let next = session.collect_generated_block_ticks().unwrap();
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].1.identity().1, saved);
        }
    }
}

fn expected_pending_tick_trace() -> Vec<String> {
    ["B 12 4", "B 24 3", "B 26 3", "F 13 4", "F 24 3"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[cfg(windows)]
fn deferred_pending_save_trace() -> anyhow::Result<Vec<String>> {
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::{nbt, world::WorldReader};
    use std::io::Write;

    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/session-save-test-temp");
    std::fs::create_dir_all(&parent)?;
    let directory = tempfile::Builder::new()
        .prefix("deferred-tick-proof-")
        .tempdir_in(parent)?;
    let uuid = [0, 0, 0, 1];
    let level = Arc::new(NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Time".into(), Tag::Long(42)),
                ("singleplayer_uuid".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        )]),
    });
    let player_data = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("UUID".into(), Tag::IntArray(uuid.to_vec())),
        ]),
    };
    let clock = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("data".into(), Tag::Compound(vec![])),
        ]),
    };
    let write_gzip = |path: &std::path::Path, tag: &NamedTag| -> anyhow::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
        compressed.write_all(&nbt::write(tag)?)?;
        std::fs::write(path, compressed.finish()?)?;
        Ok(())
    };
    write_gzip(&directory.path().join("level.dat"), &level)?;
    write_gzip(
        &directory
            .path()
            .join("players/data/00000000-0000-0000-0000-000000000001.dat"),
        &player_data,
    )?;
    write_gzip(
        &directory.path().join("data/minecraft/world_clocks.dat"),
        &clock,
    )?;

    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let target = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let saved_pos = native_persistence::world::ChunkPos {
        x: target.x,
        z: target.z,
    };
    let saved = [target.x * 16 + 3, 2, target.z * 16 + 4];
    let fresh = [target.x * 16 + 4, 2, target.z * 16 + 4];
    let saved_blocks: Vec<_> = [4, 6]
        .into_iter()
        .map(|delay| SavedBlockTick {
            block: "minecraft:sand".into(),
            position: saved,
            delay,
            priority: 0,
        })
        .collect();
    let saved_fluids = vec![SavedFluidTick {
        fluid: "minecraft:water".into(),
        position: saved,
        delay: 4,
        priority: 0,
    }];
    let mut marks = native_core::postprocessing::PostProcessing::new(
        session.bounds.min_y,
        session.bounds.max_y - session.bounds.min_y,
    )
    .ok_or_else(|| anyhow::anyhow!("invalid test postprocessing bounds"))?;
    marks.mark(saved[0], saved[1], saved[2]);
    let document = streamed_document(
        target,
        native_persistence::postprocessing::encode(&marks),
        vec![
            (
                "block_ticks".into(),
                native_persistence::generated_ticks::encode_level_block_ticks(
                    target,
                    &saved_blocks,
                    |_| true,
                )?,
            ),
            (
                "fluid_ticks".into(),
                native_persistence::generated_ticks::encode_level_fluid_ticks(
                    target,
                    &saved_fluids,
                )?,
            ),
            ("example:unknown".into(), Tag::Int(73)),
        ],
    );
    let encoded = nbt::write(&document)?;
    anyhow::ensure!(encoded.len() + 5 <= 4096, "test chunk is too large");
    let mut region = vec![0_u8; 3 * 4096];
    let index = (target.x.rem_euclid(32) + target.z.rem_euclid(32) * 32) as usize;
    region[index * 4..index * 4 + 4].copy_from_slice(&((2_u32 << 8) | 1).to_be_bytes());
    region[8192..8196].copy_from_slice(&((encoded.len() + 1) as u32).to_be_bytes());
    region[8196] = 3;
    region[8197..8197 + encoded.len()].copy_from_slice(&encoded);
    let region_dir = directory
        .path()
        .join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&region_dir)?;
    let region_path = region_dir.join(format!(
        "r.{}.{}.mca",
        target.x.div_euclid(32),
        target.z.div_euclid(32)
    ));
    std::fs::write(&region_path, &region)?;

    let dimension = DimensionId::parse("overworld")?;
    let mut reader = WorldReader::open_for_session(directory.path(), dimension.clone())?;
    let guard = reader.session_guard().unwrap();
    let source = reader.read_area(saved_pos, 0)?.materialize(&dimension)?;
    let home_world = Arc::make_mut(&mut session.world);
    home_world.remember_saved_chunk_source_with_activation(
        home,
        [1; 32],
        SavedChunkActivation::Empty,
    );
    home_world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    session.set_initial_game_time(42).unwrap();
    session.bind_saved_world_session_with_loading(guard.clone())?;
    session.set_player_uuid(Some(uuid));
    session.restore_saved_player_inventory(&player_data)?;
    session.capture_level_time_source(Arc::clone(&level))?;
    session.restore_saved_world_clocks(&clock, BTreeMap::new(), true)?;
    let mut player = crate::simulation_player::PlayerSimulation::new(
        crate::simulation_tickets::SimulationTickets::default(),
        5,
    );
    player.observe_player(session.player_section().unwrap(), false, true);
    player.run_updates();
    session.player_simulation = Some(PlayerSimulationState {
        player,
        spectators_generate_chunks: true,
        view_distance: 12,
    });
    session.holder_ticking_owner = Some(crate::loading_holders::LoadingHolders::new()?.owner());
    session.queue_chunk_window(home, 1);
    session.queue_streamed_chunk(
        target,
        Some(source),
        Some(SavedEntityData::Empty),
        Some(SavedPoiData::Missing),
        None,
        Some(guard.read_stamp()?),
    );
    session.apply_streaming();
    assert_eq!(session.deferred_saved_postprocessing.len(), 1);
    let registration: Vec<_> = session.world.chunks.keys().copied().collect();
    assert_eq!(
        session.install_saved_tick_orders(&registration)?,
        (true, true)
    );
    session.tick = 10;
    session.game_time = 52;
    let saved_relative = IVec3::from_array(saved) - session.origin;
    let fresh_relative = IVec3::from_array(fresh) - session.origin;
    session.schedule_sand(saved_relative, FallingKind::Sand);
    session.schedule_sand(fresh_relative, FallingKind::Sand);
    let water = FluidState {
        kind: FluidKind::Water,
        amount: 8,
        source: true,
        falling: false,
    };
    session.schedule_fluid(saved_relative, water, 3);
    session.schedule_fluid(fresh_relative, water, 3);
    session.tick = 20;
    session.game_time = 62;

    let captured = reader.capture_generation_sources([saved_pos])?;
    let proof = session.prove_deferred_saved_postprocessing(&captured)?;
    let blocks = session.draft_block_ticks_with_preparation(target, Some(&proof))?;
    let fluids = session.draft_fluid_ticks_with_preparation(target, Some(&proof))?;
    let tags = super::tests::test_heightmap_tags();
    let draft = session.draft_dirty_chunk_with_heightmaps_and_preparation(
        target,
        &document,
        &tags,
        |_| unreachable!("tick-only saving must not rebuild terrain"),
        Some(&proof),
    )?;
    assert_eq!(
        draft.document().value.get("PostProcessing"),
        document.value.get("PostProcessing")
    );
    assert_eq!(
        draft.document().value.get("example:unknown"),
        Some(&Tag::Int(73))
    );
    assert_eq!(
        draft.document().value.get("block_ticks"),
        Some(
            &native_persistence::generated_ticks::encode_level_block_ticks(
                target,
                &blocks,
                |_| true
            )?
        )
    );
    assert_eq!(
        draft.document().value.get("fluid_ticks"),
        Some(&native_persistence::generated_ticks::encode_level_fluid_ticks(target, &fluids)?)
    );
    // Exercise the complete captured partial-save boundary in this synthetic
    // world, including the player and clock sources under the same lock.
    let sources = reader.capture_session_save_sources(session.partial_save_source_positions()?)?;
    let plan = session.draft_captured_partial_save(
        &sources,
        &tags,
        |_| unreachable!("tick-only saving must not rebuild terrain"),
        |_| unreachable!("tick-only saving must not decode block states"),
        |_| Ok(()),
        |_| Ok(()),
        1,
    )?;
    drop(reader);
    let mut writer = guard.acquire_write()?;
    let result = writer.write_plan(plan, |_, _| {
        unreachable!("tick-only saving must not change blocks")
    })?;
    let mut original_backed_up = false;
    for group in std::fs::read_dir(&result.backup_directory)? {
        let backup = group?.path().join(region_path.file_name().unwrap());
        if backup.is_file() && std::fs::read(backup)? == region {
            original_backed_up = true;
        }
    }
    assert!(original_backed_up, "original region backup is missing");
    drop(writer);
    let mut reopened = WorldReader::open_with_session(directory.path(), dimension, guard)?;
    let saved_chunk = reopened
        .read_chunk(target.x, target.z)?
        .ok_or_else(|| anyhow::anyhow!("saved test chunk is missing"))?;
    assert_eq!(
        saved_chunk.document.value.get("PostProcessing"),
        document.value.get("PostProcessing")
    );
    assert_eq!(
        saved_chunk.document.value.get("example:unknown"),
        Some(&Tag::Int(73))
    );
    assert_eq!(
        saved_chunk.document.value.get("block_ticks"),
        Some(
            &native_persistence::generated_ticks::encode_level_block_ticks(
                target,
                &blocks,
                |_| true
            )?
        )
    );
    assert_eq!(
        saved_chunk.document.value.get("fluid_ticks"),
        Some(&native_persistence::generated_ticks::encode_level_fluid_ticks(target, &fluids)?)
    );
    Ok(blocks
        .into_iter()
        .map(|tick| {
            format!(
                "SB {} {} {} {} {} {}",
                tick.block,
                tick.position[0].rem_euclid(16),
                tick.position[1],
                tick.position[2].rem_euclid(16),
                tick.delay,
                tick.priority,
            )
        })
        .chain(fluids.into_iter().map(|tick| {
            format!(
                "SF {} {} {} {} {} {}",
                tick.fluid,
                tick.position[0].rem_euclid(16),
                tick.position[1],
                tick.position[2].rem_euclid(16),
                tick.delay,
                tick.priority,
            )
        }))
        .collect())
}

#[cfg(windows)]
#[test]
fn deferred_postprocessing_keeps_original_and_new_ticks() {
    assert_eq!(
        deferred_pending_save_trace().unwrap(),
        pending_save_trace().unwrap()
    );
}

fn pending_save_trace() -> anyhow::Result<Vec<String>> {
    let template = super::tests::session();
    let target = template.player_chunk().unwrap();
    let mut world = template.world.as_ref().clone();
    let saved = [target.x * 16 + 3, 2, target.z * 16 + 4];
    let fresh = [target.x * 16 + 4, 2, target.z * 16 + 4];
    world.saved_block_ticks.insert(
        target,
        [4, 6]
            .into_iter()
            .map(|delay| SavedBlockTick {
                block: "minecraft:sand".into(),
                position: saved,
                delay,
                priority: 0,
            })
            .collect(),
    );
    world.saved_fluid_ticks.insert(
        target,
        vec![SavedFluidTick {
            fluid: "minecraft:water".into(),
            position: saved,
            delay: 4,
            priority: 0,
        }],
    );
    world
        .saved_block_entities
        .insert(target, SavedBlockEntities::Empty);
    let activation = captured_ticks(&world, target);
    world.remember_saved_chunk_source_with_activation(target, [1; 32], activation.clone());
    let mut session = LoadedSession::new(world, template.origin, template.bounds, template.player)
        .map_err(anyhow::Error::msg)?;
    session.set_initial_game_time(42).unwrap();
    session.require_saved_chunk_sources_inner(true)?;
    assert_eq!(session.install_saved_tick_orders(&[target])?, (true, true));
    session.inspect_saved_chunk_preparation();
    let mut player = crate::simulation_player::PlayerSimulation::new(
        crate::simulation_tickets::SimulationTickets::default(),
        5,
    );
    player.observe_player(session.player_section().unwrap(), false, true);
    player.run_updates();
    session.player_simulation = Some(PlayerSimulationState {
        player,
        spectators_generate_chunks: true,
        view_distance: 12,
    });
    session.holder_ticking_owner = Some(crate::loading_holders::LoadingHolders::new()?.owner());

    session.tick = 10;
    session.game_time = 52;
    let saved_relative = IVec3::from_array(saved) - session.origin;
    let fresh_relative = IVec3::from_array(fresh) - session.origin;
    session.schedule_sand(saved_relative, FallingKind::Sand);
    session.schedule_sand(fresh_relative, FallingKind::Sand);
    let water = FluidState {
        kind: FluidKind::Water,
        amount: 8,
        source: true,
        falling: false,
    };
    session.schedule_fluid(saved_relative, water, 3);
    session.schedule_fluid(fresh_relative, water, 3);
    session.tick = 20;
    session.game_time = 62;
    let proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };
    assert!(session.draft_block_ticks(target).is_err());
    assert!(session.draft_fluid_ticks(target).is_err());
    let unrelated = DeferredSavedPostprocessingProof {
        session: Arc::new(()),
        sources: BTreeSet::new(),
        pending_tick_queues: None,
    };
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&unrelated))
            .is_err()
    );
    let blocks = session.draft_block_ticks_with_preparation(target, Some(&proof))?;
    let fluids = session.draft_fluid_ticks_with_preparation(target, Some(&proof))?;

    let block_order = session
        .sand_ticks
        .iter()
        .find_map(|(order, tick)| (tick.x == fresh[0]).then_some(*order))
        .unwrap();
    let block = session.sand_ticks.remove(&block_order).unwrap();
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    session.sand_ticks.insert(block_order, block);
    let fluid_order = session
        .fluid_ticks
        .iter()
        .find_map(|(order, tick)| (tick.key.x == fresh[0]).then_some(*order))
        .unwrap();
    let fluid = session.fluid_ticks.remove(&fluid_order).unwrap();
    assert!(
        session
            .draft_fluid_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    session.fluid_ticks.insert(fluid_order, fluid);

    let block_index = Arc::clone(&session.generated_block_order.as_ref().unwrap().queue);
    Arc::make_mut(&mut session.generated_block_order.as_mut().unwrap().queue).schedule(
        crate::worldgen::chunk_ticks::ScheduledTick {
            kind: "minecraft:sand".into(),
            position: [fresh[0] + 1, fresh[1], fresh[2]],
            trigger: 55,
            priority: 0,
            sub_tick: 4,
        },
    )?;
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    let mismatched_proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&mismatched_proof))
            .is_err()
    );
    session.generated_block_order.as_mut().unwrap().queue = block_index;

    // NBT narrows the delay to i32, so an index differing by 2^32 ticks
    // produces the same saved delay. It must still be rejected.
    let block_index = Arc::clone(&session.generated_block_order.as_ref().unwrap().queue);
    let mut wrapped = crate::worldgen::chunk_ticks::ChunkTicks::from_saved(
        target,
        session.world.saved_block_ticks[&target]
            .iter()
            .map(|tick| crate::worldgen::chunk_ticks::SavedTick {
                kind: tick.block.clone(),
                position: tick.position,
                delay: tick.delay,
                priority: tick.priority,
            })
            .collect(),
    )?;
    assert!(
        wrapped.schedule(crate::worldgen::chunk_ticks::ScheduledTick {
            kind: "minecraft:sand".into(),
            position: fresh,
            trigger: 54 + (1_i64 << 32),
            priority: 0,
            sub_tick: 1,
        })?
    );
    assert_eq!(wrapped.pack(session.game_time)[2].delay, -8);
    Arc::make_mut(&mut session.generated_block_order.as_mut().unwrap().queue)
        .add_container(target, wrapped)?;
    let wrapped_proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };
    let error = session
        .draft_block_ticks_with_preparation(target, Some(&wrapped_proof))
        .unwrap_err();
    assert!(format!("{error:#}").contains("pending tick schedule differs"));
    session.generated_block_order.as_mut().unwrap().queue = block_index;

    let fluid_index = Arc::clone(&session.generated_fluid_order.as_ref().unwrap().queue);
    let mut wrapped = crate::worldgen::chunk_ticks::ChunkTicks::from_saved(
        target,
        session.world.saved_fluid_ticks[&target]
            .iter()
            .map(|tick| crate::worldgen::chunk_ticks::SavedTick {
                kind: tick.fluid.clone(),
                position: tick.position,
                delay: tick.delay,
                priority: tick.priority,
            })
            .collect(),
    )?;
    assert!(
        wrapped.schedule(crate::worldgen::chunk_ticks::ScheduledTick {
            kind: "minecraft:water".into(),
            position: fresh,
            trigger: 55 + (1_i64 << 32),
            priority: 0,
            sub_tick: 3,
        })?
    );
    assert_eq!(wrapped.pack(session.game_time)[1].delay, -7);
    Arc::make_mut(&mut session.generated_fluid_order.as_mut().unwrap().queue)
        .add_container(target, wrapped)?;
    let wrapped_proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };
    let error = session
        .draft_fluid_ticks_with_preparation(target, Some(&wrapped_proof))
        .unwrap_err();
    assert!(format!("{error:#}").contains("pending tick schedule differs"));
    session.generated_fluid_order.as_mut().unwrap().queue = fluid_index;

    session.game_time += 1;
    assert!(
        session
            .draft_fluid_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    session.game_time -= 1;
    session.holder_block_ticking = Arc::new(BTreeSet::from([target]));
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    session.holder_block_ticking = Arc::new(BTreeSet::new());

    assert!(session.generated_block_order.as_mut().unwrap().park(target));
    assert!(session.generated_fluid_order.as_mut().unwrap().park(target));
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    let parked_proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };
    assert_eq!(
        session.draft_block_ticks_with_preparation(target, Some(&parked_proof))?,
        blocks
    );
    assert_eq!(
        session.draft_fluid_ticks_with_preparation(target, Some(&parked_proof))?,
        fluids
    );
    assert!(
        session
            .generated_block_order
            .as_mut()
            .unwrap()
            .restore(target)
    );
    assert!(
        session
            .generated_fluid_order
            .as_mut()
            .unwrap()
            .restore(target)
    );
    let proof = DeferredSavedPostprocessingProof {
        session: Arc::clone(&session.generation_identity),
        sources: BTreeSet::new(),
        pending_tick_queues: Some(session.capture_saved_tick_queues()?),
    };

    session.checked_chunk_preparation.remove(&target);
    let mut marks = native_core::postprocessing::PostProcessing::new(0, 32).unwrap();
    marks.mark(saved[0], saved[1], saved[2]);
    let bad = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![(
            "PostProcessing".into(),
            native_persistence::postprocessing::encode(&marks),
        )]),
    };
    Arc::make_mut(&mut session.world).remember_saved_chunk_source_with_activation(
        target,
        [1; 32],
        SavedChunkActivation::Encoded(native_persistence::nbt::write(&bad)?.into()),
    );
    assert!(
        session
            .draft_block_ticks_with_preparation(target, Some(&proof))
            .is_err()
    );
    Arc::make_mut(&mut session.world)
        .remember_saved_chunk_source_with_activation(target, [1; 32], activation);

    Ok(blocks
        .into_iter()
        .map(|tick| {
            format!(
                "SB {} {} {} {} {} {}",
                tick.block,
                tick.position[0].rem_euclid(16),
                tick.position[1],
                tick.position[2].rem_euclid(16),
                tick.delay,
                tick.priority,
            )
        })
        .chain(fluids.into_iter().map(|tick| {
            format!(
                "SF {} {} {} {} {} {}",
                tick.fluid,
                tick.position[0].rem_euclid(16),
                tick.position[1],
                tick.position[2].rem_euclid(16),
                tick.delay,
                tick.priority,
            )
        }))
        .collect())
}

#[test]
fn captured_pending_save_keeps_saved_and_new_tick_times() {
    assert_eq!(
        pending_save_trace().unwrap(),
        [
            "SB minecraft:sand 3 2 4 4 0",
            "SB minecraft:sand 3 2 4 6 0",
            "SB minecraft:sand 4 2 4 -8 0",
            "SF minecraft:water 3 2 4 4 0",
            "SF minecraft:water 4 2 4 -7 0",
        ]
    );
}

#[test]
fn pending_activation_retimes_each_supported_block_tick_queue() {
    let kinds = [
        "minecraft:air",
        "minecraft:sand",
        "minecraft:oak_button",
        "minecraft:farmland",
        "minecraft:redstone_lamp",
        "minecraft:frosted_ice",
        "minecraft:sculk_sensor",
        "minecraft:water",
        "minecraft:oak_leaves",
        "minecraft:pointed_dripstone",
    ];
    for indexed in [false, true] {
        let template = super::tests::session();
        let home = template.player_chunk().unwrap();
        let mut world = template.world.as_ref().clone();
        let ticks: Vec<_> = kinds
            .iter()
            .enumerate()
            .map(|(index, kind)| SavedBlockTick {
                block: (*kind).into(),
                position: [home.x * 16 + index as i32 + 1, 2, home.z * 16 + 1],
                delay: 3,
                priority: 0,
            })
            .collect();
        world.saved_block_ticks.insert(home, ticks.clone());
        let mut session =
            LoadedSession::new(world, template.origin, template.bounds, template.player).unwrap();
        session.pending_saved_tick_activation.insert(
            home,
            PendingSavedTickActivation {
                registered_at: 0,
                blocks: ticks,
                fluids: vec![],
                source: None,
            },
        );
        session.set_initial_game_time(42).unwrap();
        if indexed {
            assert_eq!(
                session.install_saved_tick_orders(&[home]).unwrap(),
                (true, true)
            );
        }
        session.tick = 10;
        session.activate_pending_saved_ticks(home).unwrap();
        assert!(!session.pending_saved_tick_activation.contains_key(&home));
        let times = [
            session.inert_block_ticks.first_key_value().unwrap().0.0,
            session.sand_ticks.first_key_value().unwrap().0.0,
            session.button_ticks.first_key_value().unwrap().0.0,
            session.soil_ticks.first_key_value().unwrap().0.0,
            session.lamp_ticks.first_key_value().unwrap().0.0,
            session.ice_ticks.first_key_value().unwrap().0.0,
            session.sensor_ticks.first_key_value().unwrap().0.0,
            session.bubble_ticks.first_key_value().unwrap().0.0,
            session.leaf_ticks.first_key_value().unwrap().0.0,
            session.speleothem_ticks.first_key_value().unwrap().0.0,
        ];
        assert_eq!(times, [13; 10], "indexed={indexed}");
        if indexed {
            let container = session
                .generated_block_order
                .as_ref()
                .unwrap()
                .queue
                .container(home)
                .unwrap();
            assert!(container.pending_saved().is_none());
            assert_eq!(container.peek().unwrap().trigger, 55);
        }
    }
}

#[test]
fn source_tracking_preserves_already_activated_generated_ticks() {
    use crate::worldgen::chunk_ticks::{
        ChunkTicks, ConvertedChunkTicks, RegionTicks, SavedTick, TickRegistry,
    };
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let world = Arc::make_mut(&mut session.world);
    world.remember_saved_chunk_source_with_activation(home, [7; 32], SavedChunkActivation::Empty);
    world
        .saved_block_entities
        .insert(home, SavedBlockEntities::Empty);
    let region = RegionTicks::new(
        BTreeMap::from([(
            home,
            ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(
                    home,
                    vec![SavedTick {
                        kind: "minecraft:sand".into(),
                        position: [home.x * 16 + 1, 2, home.z * 16 + 1],
                        delay: 3,
                        priority: 0,
                    }],
                )
                .unwrap(),
                fluids: ChunkTicks::from_saved(home, vec![]).unwrap(),
            },
        )]),
        42,
        7,
    )
    .unwrap();
    let snapshot = region.activated_snapshot();
    session.install_generated_ticks(&snapshot).unwrap();
    session
        .install_generated_block_order(
            &snapshot,
            region
                .captured_indexed_queue(TickRegistry::Block, &[home])
                .unwrap(),
        )
        .unwrap();
    session
        .install_generated_fluid_order(
            &snapshot,
            region
                .captured_indexed_queue(TickRegistry::Fluid, &[home])
                .unwrap(),
        )
        .unwrap();
    session.require_saved_chunk_sources().unwrap();
    assert!(session.pending_saved_tick_activation.is_empty());
    assert!(session.generated_block_order.is_some());
    assert!(session.generated_fluid_order.is_some());
    session.inspect_saved_chunk_preparation();
    assert!(session.saved_chunk_preparation_verified(home));
    assert_eq!(session.sand_ticks.first_key_value().unwrap().0.0, 3);
    assert_eq!(session.next_sub_tick, 7);
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn saved_pending_tick_timing_matches_java_26_3() {
    use std::{path::PathBuf, process::Command};
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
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
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let temp = tempfile::tempdir().unwrap();
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("SavedPendingTickOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/SavedPendingTickOracle.java"),
    )
    .unwrap();
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(source)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("SavedPendingTickOracle")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual = String::from_utf8(output.stdout).unwrap();
    let saved: Vec<_> = actual
        .lines()
        .filter(|line| line.starts_with("SB ") || line.starts_with("SF "))
        .map(str::to_owned)
        .collect();
    assert_eq!(saved, pending_save_trace().unwrap());
    #[cfg(windows)]
    assert_eq!(saved, deferred_pending_save_trace().unwrap());
    let actual: Vec<_> = actual
        .lines()
        .filter(|line| line.starts_with("B ") || line.starts_with("F "))
        .map(str::to_owned)
        .collect();
    assert_eq!(actual, expected_pending_tick_trace());
}
