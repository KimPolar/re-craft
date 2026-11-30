use super::{tests::session, *};
use crate::inventory::{ItemStack, PlayerSlot};
use native_persistence::nbt::Tag;
use native_resources::{loot::BlockLootTables, packs::ResourceProvider};

struct Loot {
    unsupported: bool,
}

impl ResourceProvider for Loot {
    fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let name = ["oak_trapdoor", "iron_trapdoor", "copper_trapdoor"]
            .into_iter()
            .find(|name| path.ends_with(&format!("/{name}.json")));
        let Some(name) = name else { return Ok(None) };
        if self.unsupported {
            return Ok(Some(br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:alternatives","children":[{"type":"minecraft:item","name":"minecraft:diamond"},{"type":"minecraft:item","name":"minecraft:stick","condition":{"type":"minecraft:location_check","predicate":{}}}]}]}]}"#.to_vec()));
        }
        // A data pack can test the original block state after the block is
        // removed. This makes a waterlogged drop distinguishable from a dry one.
        Ok(Some(format!(r#"{{"type":"minecraft:block","pools":[{{"rolls":1,"entries":[{{"type":"minecraft:item","name":"minecraft:{name}","modifier":[{{"type":"minecraft:set_count","count":2,"condition":{{"type":"minecraft:match_block","blocks":"minecraft:{name}","state":{{"waterlogged":"true"}}}}}}]}}]}}]}}"#).into_bytes()))
    }
}

fn block(name: &str, wet: bool) -> BlockState {
    state(
        name,
        &[
            ("facing", "north"),
            ("half", "bottom"),
            ("open", "false"),
            ("powered", "false"),
            ("waterlogged", if wet { "true" } else { "false" }),
        ],
    )
}

#[test]
fn trapdoor_break_uses_original_loot_state_and_preserves_water() {
    for (name, tool, harvest) in [
        ("oak_trapdoor", None, true),
        ("oak_trapdoor", Some("iron_axe"), true),
        ("iron_trapdoor", None, false),
        ("iron_trapdoor", Some("wooden_pickaxe"), true),
        ("copper_trapdoor", Some("wooden_pickaxe"), false),
        ("copper_trapdoor", Some("stone_pickaxe"), true),
    ] {
        for wet in [false, true] {
            for creative in [false, true] {
                let mut session = session();
                session.set_block_loot(Arc::new(
                    BlockLootTables::load(&mut Loot { unsupported: false }).unwrap(),
                ));
                session.set_vanilla_block_ids(Arc::new(BTreeSet::from([
                    "minecraft:air".into(),
                    "minecraft:water".into(),
                    "minecraft:stone".into(),
                    format!("minecraft:{name}"),
                ])));
                if creative {
                    session.set_game_mode(GameMode::Creative);
                }
                if let Some(tool) = tool {
                    let stack =
                        ItemStack::new(format!("minecraft:{tool}"), 1, 1, Tag::Compound(vec![]))
                            .unwrap();
                    assert!(
                        Arc::make_mut(&mut session.inventory)
                            .set_slot(PlayerSlot::Storage(0), Some(stack))
                    );
                }
                let pos = IVec3::new(4, 2, 4);
                let id = session.intern_block(block(&format!("minecraft:{name}"), wet));
                assert!(session.set_with_notify(pos, id, false));
                session.finish_breaking(session.origin + pos);
                let after = session
                    .world
                    .block(session.origin.x + pos.x, pos.y, session.origin.z + pos.z)
                    .unwrap();
                assert_eq!(
                    after.name,
                    if wet {
                        "minecraft:water"
                    } else {
                        "minecraft:air"
                    },
                    "{name} tool={tool:?} wet={wet} creative={creative}"
                );
                if wet {
                    assert_eq!(after.properties.get("level").map(String::as_str), Some("0"));
                }
                let drops = session.dropped_items.snapshot();
                assert_eq!(
                    drops.len(),
                    usize::from(harvest && !creative),
                    "{name} tool={tool:?} wet={wet} creative={creative}"
                );
                if let Some(drop) = drops.first() {
                    assert_eq!(drop.stack.id(), format!("minecraft:{name}"));
                    assert_eq!(drop.stack.count(), if wet { 2 } else { 1 });
                }
                if tool.is_some() {
                    assert_eq!(
                        session
                            .inventory
                            .slot(PlayerSlot::Storage(0))
                            .unwrap()
                            .components()
                            .get("minecraft:damage"),
                        (!creative).then_some(&Tag::Int(1)),
                        "{name} tool={tool:?} wet={wet} creative={creative}"
                    );
                }
            }
        }
    }
}

#[test]
fn trapdoor_break_rejects_unknown_state_or_unsupported_loot_before_mutation() {
    for invalid_state in [false, true] {
        let mut session = session();
        session.set_block_loot(Arc::new(
            BlockLootTables::load(&mut Loot { unsupported: true }).unwrap(),
        ));
        let pos = IVec3::new(4, 2, 4);
        let mut trapdoor = block("minecraft:oak_trapdoor", true);
        if invalid_state {
            trapdoor.properties.remove("facing");
            session.set_game_mode(GameMode::Creative);
        }
        let id = session.intern_block(trapdoor);
        assert!(session.set_with_notify(pos, id, false));
        session.finish_breaking(session.origin + pos);
        assert!(
            matches!(cell(&session.world, session.origin, session.bounds, pos, session.states[0]), Cell::State(after) if after == id)
        );
        assert!(session.dropped_items.snapshot().is_empty());
    }
}

#[test]
fn held_trapdoor_mining_uses_fixed_ticks_across_frame_rates() {
    for split_frames in [false, true] {
        let mut session = session();
        session.set_block_loot(Arc::new(
            BlockLootTables::load(&mut Loot { unsupported: false }).unwrap(),
        ));
        session.set_vanilla_block_ids(Arc::new(BTreeSet::from([
            "minecraft:air".into(),
            "minecraft:stone".into(),
            "minecraft:oak_trapdoor".into(),
        ])));
        let tool =
            ItemStack::new("minecraft:iron_axe".into(), 1, 1, Tag::Compound(vec![])).unwrap();
        assert!(Arc::make_mut(&mut session.inventory).set_slot(PlayerSlot::Storage(0), Some(tool)));
        let pos = IVec3::new(8, 2, 6);
        let mut trapdoor = block("minecraft:oak_trapdoor", false);
        trapdoor.properties.insert("open".into(), "true".into());
        let id = session.intern_block(trapdoor);
        assert!(session.set_with_notify(pos, id, false));
        session.update(TICK * 3);
        assert!(session.player.on_ground);
        session.submit_command(PlayerCommand::Break);
        for tick in 1..=15 {
            if split_frames {
                session.update(TICK / 2);
                session.update(TICK / 2);
            } else {
                session.update(TICK);
            }
            let after = session
                .world
                .block(session.origin.x + pos.x, pos.y, session.origin.z + pos.z)
                .unwrap();
            assert_eq!(
                after.name,
                if tick == 15 {
                    "minecraft:air"
                } else {
                    "minecraft:oak_trapdoor"
                },
                "tick={tick} split={split_frames}"
            );
        }
        assert_eq!(session.dropped_items.snapshot().len(), 1);
        assert_eq!(
            session
                .inventory
                .slot(PlayerSlot::Storage(0))
                .unwrap()
                .components()
                .get("minecraft:damage"),
            Some(&Tag::Int(1))
        );
    }
}

#[test]
#[ignore = "requires the locally installed Minecraft 26.3 assets"]
fn trapdoor_mining_drops_all_vanilla_items_and_keeps_water() {
    use crate::mining::{Material, StairTool};
    use native_resources::packs::ResourceStack;

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game).unwrap();
    let loot = Arc::new(BlockLootTables::load(&mut resources).unwrap());
    let mut ids: BTreeSet<String> = native_core::wood::Planks::ALL
        .into_iter()
        .map(|wood| wood.id().replace("_planks", "_trapdoor"))
        .collect();
    ids.extend(
        [
            "minecraft:iron_trapdoor",
            "minecraft:copper_trapdoor",
            "minecraft:exposed_copper_trapdoor",
            "minecraft:weathered_copper_trapdoor",
            "minecraft:oxidized_copper_trapdoor",
            "minecraft:waxed_copper_trapdoor",
            "minecraft:waxed_exposed_copper_trapdoor",
            "minecraft:waxed_weathered_copper_trapdoor",
            "minecraft:waxed_oxidized_copper_trapdoor",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    assert_eq!(ids.len(), 22);
    let names = ids.clone();
    ids.extend([
        "minecraft:air".into(),
        "minecraft:water".into(),
        "minecraft:stone".into(),
    ]);
    let ids = Arc::new(ids);
    for name in names {
        let Material::Trapdoor { tool, .. } = Material::from_block_name(&name).unwrap() else {
            panic!("missing trapdoor material: {name}");
        };
        let tool = match tool {
            StairTool::Axe => "minecraft:iron_axe",
            StairTool::Pickaxe | StairTool::StonePickaxe => "minecraft:iron_pickaxe",
            StairTool::Shears => panic!("unexpected trapdoor tool"),
        };
        for wet in [false, true] {
            let mut session = session();
            session.set_vanilla_block_ids(Arc::clone(&ids));
            session.set_block_loot(Arc::clone(&loot));
            session
                .set_random_sequences(
                    0,
                    native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                )
                .unwrap();
            let stack = ItemStack::new(tool.into(), 1, 1, Tag::Compound(vec![])).unwrap();
            assert!(
                Arc::make_mut(&mut session.inventory).set_slot(PlayerSlot::Storage(0), Some(stack))
            );
            let pos = IVec3::new(4, 2, 4);
            let id = session.intern_block(block(&name, wet));
            assert!(session.set_with_notify(pos, id, false));
            session.finish_breaking(session.origin + pos);
            let after = session
                .world
                .block(session.origin.x + pos.x, pos.y, session.origin.z + pos.z)
                .unwrap();
            assert_eq!(
                after.name,
                if wet {
                    "minecraft:water"
                } else {
                    "minecraft:air"
                },
                "{name} wet={wet}"
            );
            let drops = session.dropped_items.snapshot();
            assert_eq!(drops.len(), 1, "{name} wet={wet}");
            assert_eq!(drops[0].stack.id(), name, "wet={wet}");
            assert_eq!(drops[0].stack.count(), 1, "{name} wet={wet}");
        }
    }
}
