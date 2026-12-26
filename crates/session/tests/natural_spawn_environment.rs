//! Connect world biome selection and current clocks to natural-spawn data.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::Result;
use glam::{IVec3, Vec3};
use native_core::random::LegacyRandom;
use native_persistence::world::{DimensionId, SavedClock};
use native_resources::{
    entity_category::EntityCategory,
    natural_spawn_environment::NaturalSpawnEnvironmentRegistry,
    packs::{ResourceId, ResourceProvider, ResourceStack},
};
use native_session::{
    PlayerPose, PlayerState,
    loaded::{BuildBounds, LoadedSession},
};
use native_world::loaded::{BIOME_COUNT, Chunk, ChunkPos, Section, World};
use serde_json::{Value, json};

struct Data(BTreeMap<String, Value>);

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        self.0
            .get(path)
            .map(serde_json::to_vec)
            .transpose()
            .map_err(Into::into)
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        anyhow::ensure!(folder == "worldgen/biome", "unexpected registry");
        Ok(vec![ResourceId::parse("minecraft:plains")?])
    }
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3"]
fn loaded_world_uses_biome_and_current_clock_for_natural_spawns() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game)?;
    let categories = Arc::new(resources.vanilla_entity_category_registry()?);
    let layer = |mob: &str| {
        json!({"spawns_by_category":{"monster":[{"type":mob,"weight":1,"count":1}]},
               "spawn_costs":{}})
    };
    let mut data = Data(BTreeMap::from([
        (
            "data/minecraft/worldgen/biome/plains.json".into(),
            json!({"attributes":{"gameplay/natural_mob_spawns":{
                "spawns_by_category":{"creature":[{"type":"minecraft:pig","weight":1,"count":1}]},
                "spawn_costs":{}
            }}}),
        ),
        (
            "data/example/timeline/cycle.json".into(),
            json!({"clock":"example:clock","period_ticks":20,"tracks":{
                "gameplay/natural_mob_spawns":{"modifier":"overlay","keyframes":[
                    {"ticks":0,"value":layer("minecraft:zombie")},
                    {"ticks":10,"value":layer("minecraft:skeleton")}
                ]}
            }}),
        ),
    ]));
    let environment = Arc::new(NaturalSpawnEnvironmentRegistry::from_definition(
        &mut data,
        &json!({"timelines":["example:cycle"]}),
        categories,
    )?);

    let mut world = World::new("minecraft:overworld");
    let plains = world.intern_biome("minecraft:plains".into());
    world.set_biome_world_seed(Some(42));
    let chunk = ChunkPos { x: 0, z: 0 };
    world.chunks.insert(
        chunk,
        Arc::new(Chunk {
            position: chunk,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::from([(
                0,
                Arc::new(Section {
                    blocks: None,
                    biomes: Some(Box::new([plains; BIOME_COUNT])),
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
        on_ground: false,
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
    .map_err(anyhow::Error::msg)?;
    let position = IVec3::new(8, 8, 8);
    assert!(session.natural_spawn_settings_at(position).is_err());
    session.set_natural_spawn_environment(Arc::clone(&environment))?;
    assert!(session.set_natural_spawn_environment(environment).is_err());
    assert!(session.natural_spawn_settings_at(position).is_err());

    for (ticks, expected) in [(0, "zombie"), (10, "skeleton"), (20, "zombie")] {
        session.set_world_clocks(
            BTreeMap::from([(
                DimensionId::parse("example:clock")?,
                SavedClock {
                    total_ticks: ticks,
                    ..Default::default()
                },
            )]),
            true,
        );
        let settings = session.natural_spawn_settings_at(position)?;
        let choice = |category| {
            settings
                .category(category)
                .unwrap()
                .choose(&mut LegacyRandom::new(42))
                .unwrap()
                .0
        };
        assert_eq!(choice(EntityCategory::Creature), ResourceId::parse("pig")?);
        assert_eq!(
            choice(EntityCategory::Monster),
            ResourceId::parse(expected)?
        );
    }
    assert!(
        session
            .natural_spawn_settings_at(IVec3::new(1000, 8, 8))
            .is_err()
    );
    Ok(())
}
