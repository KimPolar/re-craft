use std::{collections::BTreeMap, sync::Arc, time::Duration};

use glam::{IVec3, Vec3};
use native_session::{
    GameMode, GameSession, PlayerCommand, PlayerPose, PlayerState,
    loaded::{BuildBounds, LoadedSession},
};
use native_world::loaded::{BLOCK_COUNT, BlockState, Chunk, ChunkPos, Section, World};

fn state(name: &str, values: &[(&str, &str)]) -> BlockState {
    BlockState {
        name: name.into(),
        properties: values
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    }
}

fn session_with_signal(trapdoor: bool, button: bool) -> LoadedSession {
    let mut world = World::new("minecraft:overworld");
    let air = world.intern_state(state("minecraft:air", &[]));
    let stone = world.intern_state(state("minecraft:stone", &[]));
    let lever = world.intern_state(state(
        if button {
            "minecraft:stone_button"
        } else {
            "minecraft:lever"
        },
        &[("face", "wall"), ("facing", "south"), ("powered", "false")],
    ));
    let low = world.intern_state(state(
        "minecraft:iron_door",
        &[
            ("facing", "north"),
            ("half", "lower"),
            ("hinge", "left"),
            ("open", "false"),
            ("powered", "false"),
        ],
    ));
    let high = world.intern_state(state(
        "minecraft:iron_door",
        &[
            ("facing", "north"),
            ("half", "upper"),
            ("hinge", "left"),
            ("open", "false"),
            ("powered", "false"),
        ],
    ));
    let trap = world.intern_state(state(
        "minecraft:iron_trapdoor",
        &[
            ("facing", "north"),
            ("half", "bottom"),
            ("open", "false"),
            ("powered", "false"),
            ("waterlogged", "false"),
        ],
    ));
    let mut blocks = Box::new([air; BLOCK_COUNT]);
    for x in 0..16 {
        for z in 0..16 {
            blocks[x + z * 16] = stone;
        }
    }
    blocks[8 + 6 * 16 + 2 * 256] = stone;
    blocks[8 + 7 * 16 + 2 * 256] = lever;
    if trapdoor {
        blocks[9 + 7 * 16 + 2 * 256] = trap;
    } else {
        blocks[9 + 7 * 16 + 256] = low;
        blocks[9 + 7 * 16 + 2 * 256] = high;
    }
    let position = ChunkPos { x: 0, z: 0 };
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            block_light_correct: false,
            position,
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
fn clicking_a_lever_opens_and_closes_iron_doors_and_trapdoors() {
    for trapdoor in [false, true] {
        let mut session = session_with_signal(trapdoor, false);
        for powered in [true, false] {
            session.submit_command(PlayerCommand::Place);
            session.update(Duration::from_millis(50));
            let snapshot = session.snapshot();
            for y in if trapdoor { vec![2] } else { vec![1, 2] } {
                let block = snapshot.world.loaded().unwrap().block(9, y, 7).unwrap();
                assert_eq!(
                    block.properties["open"] == "true",
                    powered,
                    "trapdoor={trapdoor}"
                );
                assert_eq!(
                    block.properties["powered"] == "true",
                    powered,
                    "trapdoor={trapdoor}"
                );
            }
            assert_eq!(session.take_door_sounds().len(), 1);
            assert_eq!(session.take_lever_sounds().len(), 1);
            session.update(Duration::from_millis(250));
        }
    }
}

#[test]
fn stone_button_opens_iron_door_until_its_release_tick() {
    let mut session = session_with_signal(false, true);
    session.submit_command(PlayerCommand::Place);
    session.update(Duration::from_millis(50));
    let open = |session: &LoadedSession| {
        session
            .snapshot()
            .world
            .loaded()
            .unwrap()
            .block(9, 2, 7)
            .unwrap()
            .properties["open"]
            == "true"
    };
    assert!(open(&session));
    assert_eq!(session.take_door_sounds().len(), 1);
    for _ in 1..20 {
        session.update(Duration::from_millis(50));
    }
    assert!(open(&session));
    session.update(Duration::from_millis(50));
    assert!(!open(&session));
    assert_eq!(session.take_door_sounds().len(), 1);
}
