use super::*;
use native_resources::packs::{ResourceId, ResourceProvider};

struct SpikeTag(bool);
impl ResourceProvider for SpikeTag {
    fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data_stack(&mut self, _: &str) -> anyhow::Result<Vec<Vec<u8>>> {
        Ok(vec![if self.0 {
            br#"{"values":["minecraft:sulfur_spike"]}"#.to_vec()
        } else {
            br#"{"values":[]}"#.to_vec()
        }])
    }
}

#[cfg(target_os = "windows")]
struct MixedSpikeTag;
#[cfg(target_os = "windows")]
impl ResourceProvider for MixedSpikeTag {
    fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data_stack(&mut self, _: &str) -> anyhow::Result<Vec<Vec<u8>>> {
        Ok(vec![
            br#"{"values":["minecraft:sulfur_spike","minecraft:pointed_dripstone"]}"#.to_vec(),
        ])
    }
}

#[test]
fn sampled_sulfur_spike_grows_or_rejects_unsupported_neighbors() {
    let position_seed = (0_i32..100_000)
        .map(|value| value.wrapping_mul(1_000_003))
        .find(|&value| {
            let [x, y, z] =
                native_core::random::BlockRandomPosition::new(value).next_section_offset();
            (4..=11).contains(&x) && (4..=10).contains(&y) && (4..=11).contains(&z)
        })
        .unwrap();
    let relative = IVec3::from_array(
        native_core::random::BlockRandomPosition::new(position_seed).next_section_offset(),
    );
    let low_seed = (0_i64..100_000)
        .map(|value| value * 1_000_003)
        .find(|&value| {
            let mut random = native_core::random::LegacyRandom::new(value);
            random.next_float() < 0.011_377_778 && random.next_bool()
        })
        .unwrap();
    let ids: BTreeSet<_> = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:sulfur",
        "minecraft:sulfur_spike",
        "minecraft:stone_slab",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let tag = ResourceId::parse("minecraft:speleothems").unwrap();
    for (tagged, sulfur, blocked, unsupported, grows) in [
        (false, true, false, false, false),
        (true, false, false, false, false),
        (true, true, false, false, true),
        (true, true, true, false, false),
        (true, true, false, true, false),
    ] {
        let mut session = super::tests::session();
        session.set_vanilla_block_ids(Arc::new(ids.clone()));
        session.set_speleothem_tags(Arc::new(
            native_resources::ore_feature::OreBlockTags::load(
                &mut SpikeTag(tagged),
                &ids,
                &BTreeSet::from([tag.clone()]),
            )
            .unwrap(),
        ));
        let spike = session.intern_block(BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: BTreeMap::from([
                ("vertical_direction".into(), "down".into()),
                ("thickness".into(), "tip".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        });
        let support = session.intern_block(BlockState {
            name: if sulfur {
                "minecraft:sulfur"
            } else {
                "minecraft:stone"
            }
            .into(),
            properties: Default::default(),
        });
        let absolute = session.origin + relative;
        Arc::make_mut(&mut session.world)
            .set_block_id(absolute.x, absolute.y, absolute.z, spike)
            .unwrap();
        Arc::make_mut(&mut session.world)
            .set_block_id(absolute.x, absolute.y + 1, absolute.z, support)
            .unwrap();
        if blocked {
            let stone = session.intern_block(BlockState {
                name: "minecraft:stone".into(),
                properties: Default::default(),
            });
            Arc::make_mut(&mut session.world)
                .set_block_id(absolute.x, absolute.y - 1, absolute.z, stone)
                .unwrap();
        }
        if unsupported {
            let slab = session.intern_block(BlockState {
                name: "minecraft:stone_slab".into(),
                properties: BTreeMap::from([
                    ("type".into(), "bottom".into()),
                    ("waterlogged".into(), "false".into()),
                ]),
            });
            Arc::make_mut(&mut session.world)
                .set_block_id(absolute.x + 1, absolute.y - 1, absolute.z, slab)
                .unwrap();
        }
        session.random_block_position =
            native_core::random::BlockRandomPosition::new(position_seed);
        session.level_random = native_core::random::LegacyRandom::new(low_seed);
        let mut expected = session.level_random.clone();
        expected.next_float();
        if tagged && sulfur && !blocked {
            expected.next_bool();
        }
        session.set_random_tick_speed(1);
        session.advance_random_block_ticks();
        assert_eq!(
            session.unresolved_other_random_tick, unsupported,
            "tagged={tagged} sulfur={sulfur} blocked={blocked} unsupported={unsupported}"
        );
        assert_eq!(session.level_random.next_int(), expected.next_int());
        if unsupported {
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y - 1, absolute.z)
                    .unwrap()
                    .name,
                "minecraft:air",
                "unsupported neighbors must not leave a partially placed spike"
            );
            assert_eq!(
                session
                    .world
                    .block(absolute.x, absolute.y, absolute.z)
                    .unwrap()
                    .properties["thickness"],
                "tip"
            );
            assert!(
                session
                    .unresolved_other_random_tick_detail
                    .as_deref()
                    .unwrap()
                    .contains("unsupported sulfur growth neighbor")
            );
            assert!(
                session
                    .draft_block_ticks(session.player_chunk().unwrap())
                    .is_err()
            );
        } else if blocked || grows {
            assert!(
                session
                    .draft_block_ticks(session.player_chunk().unwrap())
                    .is_ok(),
                "a blocked spike must not by itself prevent a tick draft"
            );
        }
        if grows {
            let root = session
                .world
                .block(absolute.x, absolute.y, absolute.z)
                .unwrap();
            let tip = session
                .world
                .block(absolute.x, absolute.y - 1, absolute.z)
                .unwrap();
            assert_eq!(root.properties["thickness"], "frustum");
            assert_eq!(tip.name, "minecraft:sulfur_spike");
            assert_eq!(tip.properties["thickness"], "tip");
        }
    }
}

#[test]
fn sulfur_growth_does_not_walk_an_inactive_lava_pool() {
    let mut session = super::tests::session();
    let ids: BTreeSet<_> = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:sulfur",
        "minecraft:sulfur_spike",
        "minecraft:lava",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let tag = ResourceId::parse("minecraft:speleothems").unwrap();
    session.set_vanilla_block_ids(Arc::new(ids.clone()));
    session.set_speleothem_tags(Arc::new(
        native_resources::ore_feature::OreBlockTags::load(
            &mut SpikeTag(true),
            &ids,
            &BTreeSet::from([tag]),
        )
        .unwrap(),
    ));
    let spike = BlockState {
        name: "minecraft:sulfur_spike".into(),
        properties: BTreeMap::from([
            ("vertical_direction".into(), "down".into()),
            ("thickness".into(), "tip".into()),
            ("waterlogged".into(), "false".into()),
        ]),
    };
    let spike_id = session.intern_block(spike.clone());
    let sulfur = session.intern_block(BlockState {
        name: "minecraft:sulfur".into(),
        properties: BTreeMap::new(),
    });
    let lava = session.intern_block(BlockState {
        name: "minecraft:lava".into(),
        properties: BTreeMap::from([("level".into(), "0".into())]),
    });
    let root = session.origin + IVec3::new(8, 12, 8);
    for x in 1..=14 {
        for z in 1..=14 {
            for y in 10..=11 {
                let position = session.origin + IVec3::new(x, y, z);
                if position != root - IVec3::Y {
                    Arc::make_mut(&mut session.world)
                        .set_block_id(position.x, position.y, position.z, lava)
                        .unwrap();
                }
            }
        }
    }
    Arc::make_mut(&mut session.world)
        .set_block_id(root.x, root.y, root.z, spike_id)
        .unwrap();
    Arc::make_mut(&mut session.world)
        .set_block_id(root.x, root.y + 1, root.z, sulfur)
        .unwrap();
    let seed = (0_i64..100_000)
        .map(|value| value * 1_000_003)
        .find(|&seed| {
            let mut random = native_core::random::LegacyRandom::new(seed);
            random.next_float() < 0.011_377_778 && random.next_bool()
        })
        .unwrap();
    let mut random = native_core::random::LegacyRandom::new(seed);
    crate::sulfur_random_tick::random_tick(
        &mut SessionSulfur {
            session: &mut session,
        },
        &spike,
        root,
        &mut random,
    )
    .unwrap();
    assert!(session.unresolved_fluid_reaction.is_none());
    assert_eq!(
        session
            .world
            .block(root.x, root.y - 1, root.z)
            .unwrap()
            .name,
        "minecraft:sulfur_spike"
    );
}

#[test]
fn unknown_liquid_reaction_inputs_block_tick_drafts() {
    for missing in ["lava_tag", "water_tag", "neighbor"] {
        let mut session = super::tests::session();
        let relative = if missing == "neighbor" {
            IVec3::new(15, 5, 8)
        } else {
            IVec3::new(8, 5, 8)
        };
        let lava = session.intern_block(BlockState {
            name: "minecraft:lava".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let absolute = session.origin + relative;
        Arc::make_mut(&mut session.world)
            .set_block_id(absolute.x, absolute.y, absolute.z, lava)
            .unwrap();
        if missing == "lava_tag" {
            session.lava_fluid_tag = None;
        }
        if missing == "water_tag" {
            session.farmland_water_tag = None;
        }
        assert!(!session.react_liquid(relative), "{missing}");
        assert!(session.unresolved_fluid_reaction.is_some(), "{missing}");
        assert_eq!(
            session
                .world
                .block(absolute.x, absolute.y, absolute.z)
                .unwrap()
                .name,
            "minecraft:lava"
        );
        assert!(
            session
                .draft_block_ticks(session.player_chunk().unwrap())
                .is_err()
        );
        assert!(
            session
                .draft_fluid_ticks(session.player_chunk().unwrap())
                .is_err()
        );
    }
}

#[test]
fn sulfur_growth_chunk_draft_round_trips_blocks_and_fluid_ticks() {
    use native_persistence::{
        edit::{BlockChange, draft_chunk_blocks},
        nbt::Tag,
        palette::BlockState as SavedState,
        world::{ChunkArea, ChunkPos as SavedChunkPos, DimensionId, LoadedChunk},
    };
    let mut session = super::tests::session();
    let home = session.player_chunk().unwrap();
    let saved_pos = SavedChunkPos {
        x: home.x,
        z: home.z,
    };
    let ids: BTreeSet<_> = [
        "minecraft:air",
        "minecraft:stone",
        "minecraft:sulfur",
        "minecraft:sulfur_spike",
        "minecraft:water",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let tag = ResourceId::parse("minecraft:speleothems").unwrap();
    session.set_vanilla_block_ids(Arc::new(ids.clone()));
    session.set_speleothem_tags(Arc::new(
        native_resources::ore_feature::OreBlockTags::load(
            &mut SpikeTag(true),
            &ids,
            &BTreeSet::from([tag]),
        )
        .unwrap(),
    ));
    let root = session.origin + IVec3::new(8, 12, 8);
    let spike = BlockState {
        name: "minecraft:sulfur_spike".into(),
        properties: BTreeMap::from([
            ("vertical_direction".into(), "down".into()),
            ("thickness".into(), "tip".into()),
            ("waterlogged".into(), "false".into()),
        ]),
    };
    let sulfur = BlockState {
        name: "minecraft:sulfur".into(),
        properties: BTreeMap::new(),
    };
    let water = BlockState {
        name: "minecraft:water".into(),
        properties: BTreeMap::from([("level".into(), "0".into())]),
    };
    let saved = |state: &BlockState| SavedState {
        name: state.name.as_str().into(),
        properties: state
            .properties
            .iter()
            .map(|(key, value)| (key.as_str().into(), value.as_str().into()))
            .collect(),
    };
    let air = BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    };
    let mut changes = Vec::new();
    for (position, state) in [
        (root, spike.clone()),
        (root + IVec3::Y, sulfur),
        (root - IVec3::Y + IVec3::X, water),
    ] {
        let id = session.intern_block(state.clone());
        Arc::make_mut(&mut session.world)
            .set_block_id(position.x, position.y, position.z, id)
            .unwrap();
        changes.push(BlockChange {
            x: position.x,
            y: position.y,
            z: position.z,
            expected: saved(&air),
            replacement: saved(&state),
        });
    }
    let source = draft_chunk_blocks(
        &super::tests::fixture_chunk_document(home),
        saved_pos,
        &changes,
    )
    .unwrap()
    .document()
    .clone();
    let seed = (0_i64..100_000)
        .map(|value| value * 1_000_003)
        .find(|&seed| {
            let mut random = native_core::random::LegacyRandom::new(seed);
            random.next_float() < 0.011_377_778 && random.next_bool()
        })
        .unwrap();
    let mut random = native_core::random::LegacyRandom::new(seed);
    crate::sulfur_random_tick::random_tick(
        &mut SessionSulfur {
            session: &mut session,
        },
        &spike,
        root,
        &mut random,
    )
    .unwrap();
    session.level_random = random;
    let ticks = session.draft_fluid_ticks(home).unwrap();
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].position, (root - IVec3::Y + IVec3::X).to_array());
    assert_eq!(ticks[0].delay, 5);
    let draft = session
        .draft_changed_chunk_with_simulated_ticks(home, &source)
        .unwrap();
    assert!(draft.matches_source(&source).unwrap());
    assert_eq!(
        draft.document().value.get("unknown_chunk_data"),
        Some(&Tag::Long(42))
    );
    let document =
        native_persistence::nbt::read(&native_persistence::nbt::write(draft.document()).unwrap())
            .unwrap();
    let chunk = LoadedChunk {
        position: saved_pos,
        data_version: 5023,
        status: Some("minecraft:full".into()),
        sections: native_persistence::palette::decode_sections(&document.value).unwrap(),
        document: Arc::new(document),
    };
    let area = ChunkArea {
        center: saved_pos,
        radius: 0,
        chunks: BTreeMap::from([(saved_pos, Arc::new(chunk))]),
        missing: Vec::new(),
    };
    let world = area
        .materialize(&DimensionId::parse("overworld").unwrap())
        .unwrap();
    let reopened =
        LoadedSession::new(world, session.origin, session.bounds, session.player).unwrap();
    assert_eq!(
        reopened
            .world
            .block(root.x, root.y, root.z)
            .unwrap()
            .properties["thickness"],
        "frustum"
    );
    let tip = reopened.world.block(root.x, root.y - 1, root.z).unwrap();
    assert_eq!(tip.name, "minecraft:sulfur_spike");
    assert_eq!(tip.properties["thickness"], "tip");
    assert_eq!(reopened.draft_fluid_ticks(home).unwrap(), ticks);
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn sulfur_growth_and_neighbor_updates_match_java() {
    let rows = crate::worldgen::postprocessing_java_results(
        "GeneratedWaterSpreadPostprocessingOracle",
        include_str!("../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
        &["sulfur_growth"],
    );
    assert_eq!(rows.len(), 264);
    let mut outcomes = BTreeSet::new();
    for row in rows {
        let fields: Vec<_> = row.split_whitespace().collect();
        assert_eq!(fields.len(), 10, "{row}");
        let mode: usize = fields[0].parse().unwrap();
        let seed: i64 = fields[1].parse().unwrap();
        let mut session = super::tests::session();
        let ids: BTreeSet<_> = [
            "minecraft:air",
            "minecraft:stone",
            "minecraft:sulfur",
            "minecraft:sulfur_spike",
            "minecraft:pointed_dripstone",
            "minecraft:water",
            "minecraft:lava",
            "minecraft:obsidian",
            "minecraft:cobblestone",
            "minecraft:basalt",
            "minecraft:blue_ice",
            "minecraft:soul_soil",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let tag = ResourceId::parse("minecraft:speleothems").unwrap();
        session.set_vanilla_block_ids(Arc::new(ids.clone()));
        session.set_speleothem_tags(Arc::new(
            native_resources::ore_feature::OreBlockTags::load(
                &mut MixedSpikeTag,
                &ids,
                &BTreeSet::from([tag]),
            )
            .unwrap(),
        ));
        if matches!(mode, 11 | 12) {
            session.set_farmland_water_tag(Arc::new(BTreeSet::from([
                "minecraft:empty".into(),
                "minecraft:water".into(),
                "minecraft:flowing_water".into(),
            ])));
        }
        if mode == 13 {
            session.set_lava_fluid_tag(Arc::new(BTreeSet::new()));
        }
        if matches!(mode, 14 | 16) {
            session.set_farmland_water_tag(Arc::new(BTreeSet::from([
                "minecraft:flowing_water".into()
            ])));
        }
        if mode == 15 {
            session.set_lava_fluid_tag(Arc::new(BTreeSet::from([
                "minecraft:water".into(),
                "minecraft:lava".into(),
                "minecraft:flowing_lava".into(),
            ])));
        }
        if mode == 17 {
            session.set_lava_fluid_tag(Arc::new(BTreeSet::from(["minecraft:lava".into()])));
        }
        if mode == 18 {
            session.set_lava_fluid_tag(Arc::new(BTreeSet::from(["minecraft:flowing_lava".into()])));
        }
        if mode == 19 {
            session.set_lava_fluid_tag(Arc::new(BTreeSet::from([
                "minecraft:flowing_water".into(),
                "minecraft:lava".into(),
                "minecraft:flowing_lava".into(),
            ])));
        }
        let spike = |direction: &str, thickness: &str| BlockState {
            name: "minecraft:sulfur_spike".into(),
            properties: BTreeMap::from([
                ("vertical_direction".into(), direction.into()),
                ("thickness".into(), thickness.into()),
                ("waterlogged".into(), "false".into()),
            ]),
        };
        let root_state = spike(
            "down",
            if matches!(mode, 1 | 20) {
                "frustum"
            } else {
                "tip"
            },
        );
        let down = session.intern_block(spike("down", "tip"));
        let up = session.intern_block(spike("up", "tip"));
        let mut pointed_down_state = spike("down", "tip");
        pointed_down_state.name = "minecraft:pointed_dripstone".into();
        let pointed_down = session.intern_block(pointed_down_state);
        let mut pointed_up_state = spike("up", "tip");
        pointed_up_state.name = "minecraft:pointed_dripstone".into();
        let pointed_up = session.intern_block(pointed_up_state);
        let mut wet_up_state = spike("up", "tip");
        wet_up_state
            .properties
            .insert("waterlogged".into(), "true".into());
        let wet_up = session.intern_block(wet_up_state);
        let mut wet_down_state = spike("down", "tip");
        wet_down_state
            .properties
            .insert("waterlogged".into(), "true".into());
        let wet_down = session.intern_block(wet_down_state);
        let root_id = session.intern_block(root_state.clone());
        let sulfur = session.intern_block(BlockState {
            name: "minecraft:sulfur".into(),
            properties: BTreeMap::new(),
        });
        let stone = session.intern_block(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let water = session.intern_block(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let lava = session.intern_block(BlockState {
            name: "minecraft:lava".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let flowing_water = session.intern_block(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "1".into())]),
        });
        let flowing_lava = session.intern_block(BlockState {
            name: "minecraft:lava".into(),
            properties: BTreeMap::from([("level".into(), "3".into())]),
        });
        let blue_ice = session.intern_block(BlockState {
            name: "minecraft:blue_ice".into(),
            properties: BTreeMap::new(),
        });
        let soul_soil = session.intern_block(BlockState {
            name: "minecraft:soul_soil".into(),
            properties: BTreeMap::new(),
        });
        let root = session.origin + IVec3::new(8, 12, 8);
        let mut set = |position: IVec3, id| {
            Arc::make_mut(&mut session.world)
                .set_block_id(position.x, position.y, position.z, id)
                .unwrap();
        };
        set(root, root_id);
        set(root + IVec3::Y, sulfur);
        match mode {
            1 => set(root - IVec3::Y, down),
            2 => {
                set(root - IVec3::Y, up);
                set(root - IVec3::Y * 2, stone);
            }
            3 | 11 => set(root - IVec3::Y * 4, stone),
            4 => {
                set(root - IVec3::Y * 3, up);
                set(root - IVec3::Y * 4, stone);
            }
            5 => set(root - IVec3::Y + IVec3::X, water),
            6 => set(root - IVec3::Y + IVec3::X, wet_up),
            7 => set(root - IVec3::Y * 2, wet_down),
            8 => set(root - IVec3::Y + IVec3::X, lava),
            9 => {
                set(root - IVec3::Y + IVec3::X, lava);
                set(root + IVec3::X, water);
            }
            10 => {
                set(root - IVec3::Y + IVec3::X, lava);
                set(root - IVec3::Y + IVec3::X * 2, blue_ice);
                set(root - IVec3::Y * 2 + IVec3::X, soul_soil);
            }
            12 => set(root - IVec3::Y + IVec3::X, lava),
            13 | 14 => {
                set(root - IVec3::Y + IVec3::X, lava);
                set(root + IVec3::X, water);
            }
            15 => {
                set(root - IVec3::Y + IVec3::X, water);
                set(root + IVec3::X, water);
            }
            16 => {
                set(root - IVec3::Y + IVec3::X, lava);
                set(root + IVec3::X, flowing_water);
            }
            17 | 18 => {
                set(root - IVec3::Y + IVec3::X, flowing_lava);
                set(root + IVec3::X, water);
            }
            19 => {
                set(root - IVec3::Y + IVec3::X, flowing_water);
                set(root + IVec3::X, water);
            }
            20 => set(root - IVec3::Y, pointed_down),
            21 => {
                set(root - IVec3::Y, pointed_up);
                set(root - IVec3::Y * 2, stone);
            }
            _ => {}
        }
        let mut random = native_core::random::LegacyRandom::new(seed);
        crate::sulfur_random_tick::random_tick(
            &mut SessionSulfur {
                session: &mut session,
            },
            &root_state,
            root,
            &mut random,
        )
        .unwrap_or_else(|error| panic!("{row}: {error:#}"));
        assert!(!session.unresolved_speleothem_shape, "{row}");
        assert_eq!(
            random.next_int(),
            fields[2].parse::<i32>().unwrap(),
            "{row}"
        );
        let block_ticks = session
            .draft_block_ticks(session.player_chunk().unwrap())
            .unwrap();
        assert_eq!(
            block_ticks.len(),
            fields[3].parse::<usize>().unwrap(),
            "{row}"
        );
        let fluid_ticks = session
            .draft_fluid_ticks(session.player_chunk().unwrap())
            .unwrap();
        assert_eq!(
            fluid_ticks.len(),
            fields[4].parse::<usize>().unwrap(),
            "{row}"
        );
        let actual = (1..=14)
            .map(|y| {
                let position = IVec3::new(8, y, 8);
                let Cell::State(id) = cell(
                    &session.world,
                    session.origin,
                    session.bounds,
                    position,
                    session.states[0],
                ) else {
                    panic!("missing cell");
                };
                let state = session.world.state(id).unwrap();
                if matches!(
                    state.name.as_str(),
                    "minecraft:sulfur_spike" | "minecraft:pointed_dripstone"
                ) {
                    format!(
                        "{}{}:{}:{}",
                        if state.name == "minecraft:pointed_dripstone" {
                            "pointed:"
                        } else {
                            ""
                        },
                        state.properties["vertical_direction"],
                        state.properties["thickness"],
                        state.properties["waterlogged"]
                    )
                } else {
                    state.name.strip_prefix("minecraft:").unwrap().to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(actual, fields[5], "{row}");
        let side = session.world.block(root.x + 1, root.y - 1, root.z).unwrap();
        let side = if side.name == "minecraft:sulfur_spike" {
            format!(
                "{}:{}:{}",
                side.properties["vertical_direction"],
                side.properties["thickness"],
                side.properties["waterlogged"]
            )
        } else if side.name == "minecraft:basalt" {
            format!("basalt:{}", side.properties["axis"])
        } else {
            side.name.strip_prefix("minecraft:").unwrap().to_owned()
        };
        assert_eq!(side, fields[6], "{row}");
        outcomes.insert((mode, side));
        let actual_fluids = if fluid_ticks.is_empty() {
            "-".into()
        } else {
            fluid_ticks
                .iter()
                .map(|tick| {
                    format!(
                        "{}:{}:{}:{}:{}:{}",
                        tick.fluid.strip_prefix("minecraft:").unwrap(),
                        tick.position[0] - root.x,
                        tick.position[1],
                        tick.position[2] - root.z,
                        tick.delay,
                        tick.priority,
                    )
                })
                .collect::<Vec<_>>()
                .join(";")
        };
        assert_eq!(actual_fluids, fields[7], "{row}");
        assert_eq!(
            session.lava_fizz.len(),
            fields[8].parse::<usize>().unwrap(),
            "{row}"
        );
        let actual_blocks = if block_ticks.is_empty() {
            "-".into()
        } else {
            block_ticks
                .iter()
                .map(|tick| {
                    format!(
                        "{}:{}:{}:{}:{}:{}",
                        tick.block.strip_prefix("minecraft:").unwrap(),
                        tick.position[0] - root.x,
                        tick.position[1],
                        tick.position[2] - root.z,
                        tick.delay,
                        tick.priority,
                    )
                })
                .collect::<Vec<_>>()
                .join(";")
        };
        assert_eq!(actual_blocks, fields[9], "{row}");
    }
    for (mode, state) in [
        (9, "obsidian"),
        (10, "basalt:y"),
        (12, "obsidian"),
        (13, "lava"),
        (14, "lava"),
        (15, "obsidian"),
        (16, "obsidian"),
        (17, "cobblestone"),
        (18, "lava"),
        (19, "water"),
    ] {
        assert!(
            outcomes.contains(&(mode, state.to_owned())),
            "mode {mode} never produced {state}"
        );
    }
}
