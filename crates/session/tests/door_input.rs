use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use glam::{IVec3, Vec3};
use native_persistence::nbt::Tag;
use native_session::{
    GameMode, GameSession, PlayerCommand, PlayerPose, PlayerState,
    inventory::{ItemStack, PlayerInventory, PlayerSlot},
    loaded::{BuildBounds, LoadedSession},
};
use native_world::loaded::{BLOCK_COUNT, BlockState, Chunk, ChunkPos, Section, World};

fn session_with_open_trapdoor(name: &str) -> LoadedSession {
    let mut world = World::new("minecraft:overworld");
    let air = world.intern_state(BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    });
    let stone = world.intern_state(BlockState {
        name: "minecraft:stone".into(),
        properties: BTreeMap::new(),
    });
    let trapdoor = world.intern_state(BlockState {
        name: name.into(),
        properties: [
            ("facing", "north"),
            ("half", "bottom"),
            ("open", "true"),
            ("powered", "false"),
            ("waterlogged", "true"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect(),
    });
    let mut blocks = Box::new([air; BLOCK_COUNT]);
    for x in 0..16 {
        for z in 0..16 {
            blocks[x + z * 16] = stone;
        }
    }
    blocks[8 + 7 * 16 + 2 * 256] = trapdoor;
    let pos = ChunkPos { x: 0, z: 0 };
    world.chunks.insert(
        pos,
        Arc::new(Chunk {
            block_light_correct: false,
            position: pos,
            status: Some("minecraft:full".into()),
            sections: BTreeMap::from([(
                0,
                Arc::new(Section {
                    blocks: Some(blocks),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                }),
            )]),
        }),
    );
    let player = PlayerState {
        position: Vec3::new(8.5, 1.0, 8.5),
        yaw: 0.0,
        pitch: 0.0,
        vertical_velocity: 0.0,
        on_ground: true,
        pose: PlayerPose::Standing,
    };
    let mut session = LoadedSession::new(
        world,
        IVec3::ZERO,
        BuildBounds {
            min_y: 0,
            max_y: 16,
        },
        player,
    )
    .unwrap();
    session.set_game_mode(GameMode::Survival);
    session.set_random_tick_speed(0);
    session
}

#[test]
fn right_click_closes_waterlogged_wood_and_copper_but_not_iron() {
    for (name, should_close) in [
        ("minecraft:oak_trapdoor", true),
        ("minecraft:copper_trapdoor", true),
        ("minecraft:iron_trapdoor", false),
    ] {
        let mut session = session_with_open_trapdoor(name);
        let before = session.snapshot();
        session.submit_command(PlayerCommand::Place);
        session.update(Duration::from_millis(50));

        let after = session.snapshot();
        let block = after.world.loaded().unwrap().block(8, 2, 7).unwrap();
        assert_eq!(block.properties["open"] == "false", should_close, "{name}");
        assert_eq!(block.properties["waterlogged"], "true", "{name}");
        assert_eq!(
            before
                .world
                .loaded()
                .unwrap()
                .block(8, 2, 7)
                .unwrap()
                .properties["open"],
            "true",
            "{name}"
        );
        assert_eq!(session.take_door_sounds().len(), usize::from(should_close));
    }
}

#[test]
fn offhand_places_doors_and_waterlogged_trapdoors() {
    for name in [
        "minecraft:oak_door",
        "minecraft:copper_trapdoor",
        "minecraft:iron_trapdoor",
    ] {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        for x in 0..16 {
            for z in 0..16 {
                blocks[x + z * 16] = stone;
            }
        }
        blocks[8 + 7 * 16 + 256] = stone;
        blocks[8 + 6 * 16 + 2 * 256] = stone;
        if name.ends_with("_trapdoor") {
            blocks[8 + 7 * 16 + 2 * 256] = water;
        }
        let pos = ChunkPos { x: 0, z: 0 };
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                block_light_correct: false,
                position: pos,
                status: Some("minecraft:full".into()),
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: true,
            pose: PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            world,
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 16,
            },
            player,
        )
        .unwrap();
        session.set_game_mode(GameMode::Survival);
        session.set_random_tick_speed(0);
        session.set_vanilla_block_ids(Arc::new(BTreeSet::from([name.into()])));
        let mut inventory = PlayerInventory::default();
        assert!(inventory.set_slot(
            PlayerSlot::Storage(0),
            ItemStack::new("minecraft:stick".into(), 1, 64, Tag::Compound(vec![]))
        ));
        assert!(inventory.set_slot(
            PlayerSlot::Offhand,
            ItemStack::new(name.into(), 2, 64, Tag::Compound(vec![]))
        ));
        session.set_player_inventory(inventory);
        session.submit_command(PlayerCommand::Place);
        session.update(Duration::from_millis(50));
        let snapshot = session.snapshot();
        let placed = snapshot.world.loaded().unwrap().block(8, 2, 7).unwrap();
        assert_eq!(placed.name, name);
        if name.ends_with("_trapdoor") {
            assert_eq!(placed.properties["waterlogged"], "true");
        } else {
            assert_eq!(
                snapshot
                    .world
                    .loaded()
                    .unwrap()
                    .block(8, 3, 7)
                    .unwrap()
                    .properties["half"],
                "upper"
            );
        }
        assert_eq!(
            snapshot
                .inventory
                .slot(PlayerSlot::Offhand)
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            snapshot
                .inventory
                .slot(PlayerSlot::Storage(0))
                .unwrap()
                .id(),
            "minecraft:stick"
        );
    }
}
