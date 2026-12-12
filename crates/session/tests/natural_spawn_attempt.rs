use anyhow::{Result, bail};
use glam::{DVec3, IVec3};
use native_core::random::LegacyRandom;
use native_resources::{
    entity_category::EntityCategory,
    mob_spawns::{MobSpawnEntry, NaturalMobSpawnLayer, NaturalMobSpawns},
};
use native_session::natural_spawn_attempt::{
    NaturalSpawnAttempt, NaturalSpawnProgress, NaturalSpawnWorld,
};
use native_session::natural_spawn_chunk::{
    NaturalSpawnChunk, NaturalSpawnChunkProgress, NaturalSpawnChunkWorld,
};
use native_session::spawning_chunks::{
    SpawningChunks, SpawningChunksProgress, SpawningChunksWorld,
};
use native_world::loaded::ChunkPos;
use serde_json::{Value, json};

fn baseline(seed: i64) -> Value {
    json!({
        "seed":seed, "initial":[8,64,8], "source":[0,0],
        "conductor":false, "player":true, "distance":1024.0, "spawn":null,
        "neighbor":true, "type_ok":true, "cost_ok":true, "create":true,
        "rules":true, "obstruction":true, "cluster":4, "group_max":2,
        "empty":false, "count":{"constant":3},
        "draw_list":false, "draw_create":false, "draw_rules":false, "draw_finalize":false, "draw_after":false,
        "fail_cost":false, "min_y":-64, "height":64, "vary_height":false,
        "allowed":["monster", "creature", "ambient"], "max_total":-1,
        "fail_local":false, "fail_height":false,
        "phase_chunks":[[-2,3],[0,0],[5,-7],[-1,-1]],
        "phase_ticking":15, "phase_spawnable":15,
        "phase_thunder_draw":false, "phase_fail_thunder":false
    })
}

fn vec3(value: &Value) -> IVec3 {
    IVec3::new(
        value[0].as_i64().unwrap() as i32,
        value[1].as_i64().unwrap() as i32,
        value[2].as_i64().unwrap() as i32,
    )
}

struct ProbeWorld {
    config: Value,
    spawns: NaturalMobSpawns,
    events: Vec<String>,
}

impl ProbeWorld {
    fn new(config: Value) -> Self {
        let count = &config["count"];
        let provider = if let Some(constant) = count.get("constant") {
            constant.clone()
        } else {
            json!({"type":"minecraft:uniform", "min_inclusive":count["min"], "max_inclusive":count["max"]})
        };
        let entries = if config["empty"].as_bool().unwrap() {
            json!([])
        } else {
            json!([{"type":"minecraft:pig", "weight":1, "count":provider}])
        };
        let attributes = json!({"gameplay/natural_mob_spawns":{
            "spawns_by_category":{"creature":entries}, "spawn_costs":{}
        }});
        let mut spawns = NaturalMobSpawns::default();
        spawns.apply(
            NaturalMobSpawnLayer::from_attributes(&attributes, |_| Some(false))
                .unwrap()
                .unwrap(),
        );
        Self {
            config,
            spawns,
            events: Vec::new(),
        }
    }

    fn enabled(&self, key: &str) -> bool {
        self.config[key].as_bool().unwrap()
    }

    fn draw_if_enabled(&self, key: &str, random: &mut LegacyRandom) {
        if self.enabled(key) {
            random.next_int();
        }
    }
}

impl NaturalSpawnWorld for ProbeWorld {
    type Mob = ();
    type Group = i32;

    fn prepare(&mut self, _: &mut LegacyRandom) -> Result<()> {
        Ok(())
    }

    fn initial_is_conductor(&mut self, _: IVec3, _: &mut LegacyRandom) -> Result<bool> {
        self.events.push("I".into());
        Ok(self.enabled("conductor"))
    }

    fn nearest_player_distance_squared(
        &mut self,
        center: DVec3,
        _: &mut LegacyRandom,
    ) -> Result<Option<f64>> {
        self.events.push(format!(
            "P:{},{},{}",
            center.x.floor() as i32,
            center.y.floor() as i32,
            center.z.floor() as i32
        ));
        Ok(self.enabled("player").then(|| {
            self.config["distance"]
                .as_f64()
                .unwrap_or_else(|| self.config["distance"].as_str().unwrap().parse().unwrap())
        }))
    }

    fn world_spawn(&mut self, _: &mut LegacyRandom) -> Result<Option<IVec3>> {
        self.events.push("S".into());
        Ok((!self.config["spawn"].is_null()).then(|| vec3(&self.config["spawn"])))
    }

    fn can_spawn_in_chunk(&mut self, chunk: ChunkPos, _: &mut LegacyRandom) -> Result<bool> {
        self.events.push(format!("C:{},{}", chunk.x, chunk.z));
        Ok(self.enabled("neighbor"))
    }

    fn choose_spawn(
        &mut self,
        category: EntityCategory,
        _: IVec3,
        random: &mut LegacyRandom,
    ) -> Result<Option<MobSpawnEntry>> {
        self.events.push("B".into());
        self.events.push("M".into());
        self.draw_if_enabled("draw_list", random);
        Ok(self
            .spawns
            .category(category)
            .and_then(|list| list.choose_entry(random))
            .cloned())
    }

    fn can_spawn_type(
        &mut self,
        _: EntityCategory,
        _: &MobSpawnEntry,
        _: IVec3,
        _: f64,
        random: &mut LegacyRandom,
    ) -> Result<bool> {
        self.events.push("M".into());
        self.draw_if_enabled("draw_list", random);
        self.events.push("N".into());
        Ok(self.enabled("type_ok"))
    }

    fn can_spawn_cost(
        &mut self,
        _: &MobSpawnEntry,
        _: IVec3,
        _: &mut LegacyRandom,
    ) -> Result<bool> {
        self.events.push("K".into());
        if self.enabled("fail_cost") {
            bail!("injected spawn cost failure");
        }
        Ok(self.enabled("cost_ok"))
    }

    fn create_mob(&mut self, _: &MobSpawnEntry, random: &mut LegacyRandom) -> Result<Option<()>> {
        self.events.push("E".into());
        self.draw_if_enabled("draw_create", random);
        Ok(self.enabled("create").then_some(()))
    }

    fn place_mob(
        &mut self,
        _: &mut (),
        center: DVec3,
        yaw: f32,
        _: &mut LegacyRandom,
    ) -> Result<()> {
        self.events.push(format!(
            "T:{},{},{}:{}",
            center.x.floor() as i32,
            center.y.floor() as i32,
            center.z.floor() as i32,
            yaw.to_bits() as i32
        ));
        Ok(())
    }

    fn can_spawn_mob(&mut self, _: &mut (), _: f64, random: &mut LegacyRandom) -> Result<bool> {
        self.events.push("R".into());
        self.draw_if_enabled("draw_rules", random);
        if !self.enabled("rules") {
            return Ok(false);
        }
        self.events.push("O".into());
        Ok(self.enabled("obstruction"))
    }

    fn finalize_mob(
        &mut self,
        _: &mut (),
        previous: Option<i32>,
        random: &mut LegacyRandom,
    ) -> Result<Option<i32>> {
        self.events.push("U".into());
        let previous = previous.unwrap_or(0);
        self.events.push(format!("F:{previous}"));
        self.draw_if_enabled("draw_finalize", random);
        Ok(Some(previous + 1))
    }

    fn add_mob_with_passengers(&mut self, _: &mut (), _: &mut LegacyRandom) -> Result<()> {
        self.events.push("A".into());
        Ok(())
    }

    fn after_spawn(&mut self, _: &mut (), random: &mut LegacyRandom) -> Result<()> {
        self.events.push("D".into());
        self.draw_if_enabled("draw_after", random);
        Ok(())
    }

    fn max_cluster_size(&mut self, _: &(), _: &mut LegacyRandom) -> Result<i32> {
        self.events.push("L".into());
        Ok(self.config["cluster"].as_i64().unwrap() as i32)
    }

    fn max_group_size_reached(&mut self, _: &(), count: i32, _: &mut LegacyRandom) -> Result<bool> {
        self.events.push(format!("G:{count}"));
        Ok(count >= self.config["group_max"].as_i64().unwrap() as i32)
    }
}

impl NaturalSpawnChunkWorld for ProbeWorld {
    fn local_cap_allows(&mut self, category: EntityCategory, _: ChunkPos) -> Result<bool> {
        self.events.push(format!("Q:{}", category.as_str()));
        if self.enabled("fail_local") {
            bail!("injected local cap failure");
        }
        let allowed = self.config["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some(category.as_str()));
        let max = self.config["max_total"].as_i64().unwrap();
        let added = self.events.iter().filter(|event| *event == "A").count() as i64;
        Ok(allowed && (max < 0 || added < max))
    }

    fn min_y(&self) -> i32 {
        self.config["min_y"].as_i64().unwrap() as i32
    }

    fn world_surface_height(&mut self, _: ChunkPos, x: i32, z: i32) -> Result<i32> {
        self.events.push(format!("H:{x},{z}"));
        if self.enabled("fail_height") {
            bail!("injected heightmap failure");
        }
        let base = self.config["height"].as_i64().unwrap() as i32;
        Ok(if self.enabled("vary_height") {
            base + x.rem_euclid(3) + z.rem_euclid(5)
        } else {
            base
        })
    }
}

impl ProbeWorld {
    fn phase_chunk_index(&self, chunk: ChunkPos) -> usize {
        self.config["phase_chunks"]
            .as_array()
            .unwrap()
            .iter()
            .position(|value| {
                value[0].as_i64() == Some(i64::from(chunk.x))
                    && value[1].as_i64() == Some(i64::from(chunk.z))
            })
            .unwrap()
    }
}

impl SpawningChunksWorld for ProbeWorld {
    type Attempt = NaturalSpawnChunk<i32>;

    fn enter_chunk(&mut self, chunk: ChunkPos) -> Result<()> {
        self.events
            .push(format!("V:{}", self.phase_chunk_index(chunk)));
        Ok(())
    }

    fn in_entity_ticking_range(&mut self, chunk: ChunkPos) -> Result<bool> {
        Ok(
            self.config["phase_ticking"].as_u64().unwrap() & (1 << self.phase_chunk_index(chunk))
                != 0,
        )
    }

    fn tick_thunder(
        &mut self,
        chunk: ChunkPos,
        random: &mut LegacyRandom,
        _: &mut native_core::random::BlockRandomPosition,
    ) -> Result<()> {
        self.events
            .push(format!("T:{}", self.phase_chunk_index(chunk)));
        self.draw_if_enabled("phase_thunder_draw", random);
        if self.enabled("phase_fail_thunder") {
            bail!("injected thunder failure");
        }
        Ok(())
    }

    fn can_spawn_entities_in_chunk(&mut self, chunk: ChunkPos) -> Result<bool> {
        self.events.push(format!("C:{},{}", chunk.x, chunk.z));
        Ok(
            self.config["phase_spawnable"].as_u64().unwrap() & (1 << self.phase_chunk_index(chunk))
                != 0,
        )
    }

    fn start_natural_spawn(
        &mut self,
        chunk: ChunkPos,
        categories: &[EntityCategory],
    ) -> Result<Self::Attempt> {
        NaturalSpawnChunk::new(chunk, categories)
    }

    fn advance_natural_spawn(
        &mut self,
        attempt: &mut Self::Attempt,
        random: &mut LegacyRandom,
    ) -> Result<bool> {
        Ok(matches!(
            attempt.advance(self, random, 1)?,
            NaturalSpawnChunkProgress::Finished { .. }
        ))
    }
}

fn phase_chunks(config: &Value) -> Vec<ChunkPos> {
    config["phase_chunks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| ChunkPos {
            x: value[0].as_i64().unwrap() as i32,
            z: value[1].as_i64().unwrap() as i32,
        })
        .collect()
}

#[test]
fn spawning_chunks_resume_without_skipping_spawns_outside_entity_tick_range() {
    use native_core::random::BlockRandomPosition;

    let mut config = baseline(42);
    config["phase_ticking"] = json!(0);
    config["conductor"] = json!(true);
    let categories = [EntityCategory::Creature];
    let mut expected = None;
    for budget in [1, 2, 7, 1_000] {
        let mut world = ProbeWorld::new(config.clone());
        let mut random = LegacyRandom::new(42);
        let mut positions = BlockRandomPosition::new(123);
        let mut pass = SpawningChunks::new(phase_chunks(&config), &categories).unwrap();
        let original = random.state();
        assert_eq!(
            pass.advance(&mut world, &mut random, &mut positions, 0)
                .unwrap(),
            SpawningChunksProgress::Pending
        );
        assert_eq!(random.state(), original);
        assert!(world.events.is_empty());
        while pass
            .advance(&mut world, &mut random, &mut positions, budget)
            .unwrap()
            == SpawningChunksProgress::Pending
        {}
        assert_eq!(
            world
                .events
                .iter()
                .filter(|event| *event == "Q:creature")
                .count(),
            4
        );
        assert!(!world.events.iter().any(|event| event.starts_with("T:")));
        let result = (world.events, random.state(), positions);
        if let Some(expected) = &expected {
            assert_eq!(&result, expected);
        } else {
            expected = Some(result);
        }
    }
}

#[test]
fn spawning_chunks_do_not_retry_failed_work_or_consume_more_random() {
    use native_core::random::BlockRandomPosition;

    let mut config = baseline(42);
    config["phase_thunder_draw"] = json!(true);
    config["phase_fail_thunder"] = json!(true);
    let mut world = ProbeWorld::new(config.clone());
    let mut random = LegacyRandom::new(42);
    let mut positions = BlockRandomPosition::new(123);
    let mut pass = SpawningChunks::<_, NaturalSpawnChunk<i32>>::new(
        phase_chunks(&config),
        &[EntityCategory::Creature],
    )
    .unwrap();
    assert!(
        pass.advance(&mut world, &mut random, &mut positions, 1_000)
            .is_err()
    );
    let events = world.events.clone();
    let state = random.state();
    assert!(
        pass.advance(&mut world, &mut random, &mut positions, 0)
            .is_err()
    );
    assert_eq!(world.events, events);
    assert_eq!(random.state(), state);

    config["phase_fail_thunder"] = json!(false);
    config["phase_ticking"] = json!(0);
    config["fail_cost"] = json!(true);
    let mut world = ProbeWorld::new(config.clone());
    let mut random = LegacyRandom::new(42);
    let mut positions = BlockRandomPosition::new(123);
    let mut pass = SpawningChunks::<_, NaturalSpawnChunk<i32>>::new(
        phase_chunks(&config),
        &[EntityCategory::Creature],
    )
    .unwrap();
    assert!(
        pass.advance(&mut world, &mut random, &mut positions, 1_000)
            .is_err()
    );
    assert_eq!(world.events.last().unwrap(), "K");
    let events = world.events.clone();
    let state = random.state();
    assert!(
        pass.advance(&mut world, &mut random, &mut positions, 1_000)
            .is_err()
    );
    assert_eq!(world.events, events);
    assert_eq!(random.state(), state);

    assert!(
        SpawningChunks::<_, ()>::new(Vec::<ChunkPos>::new(), &[EntityCategory::Creature; 8])
            .is_err()
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn spawning_chunk_pass_and_rng_match_java() {
    use native_core::random::BlockRandomPosition;
    use native_resources::packs::ResourceStack;
    use std::{path::PathBuf, process::Command};

    fn run(command: &mut Command) {
        let output = command.output().expect("cannot run Java 25");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut cases = Vec::new();
    for seed in [0, 1, 42, -1, 123456, i64::MIN, i64::MAX] {
        let mut base = baseline(seed);
        base["categories"] = json!(["monster", "creature", "ambient"]);
        base["player"] = json!(false);
        for ticking in [0, 5, 15] {
            for spawnable in [0, 5, 15] {
                let mut case = base.clone();
                case["phase_ticking"] = json!(ticking);
                case["phase_spawnable"] = json!(spawnable);
                case["phase_thunder_draw"] = json!(true);
                cases.push(case);
            }
        }
        for (field, value) in [
            ("categories", json!([])),
            ("allowed", json!([])),
            ("allowed", json!(["creature"])),
            ("conductor", json!(true)),
            ("height", json!(-65)),
            ("vary_height", json!(true)),
        ] {
            let mut case = base.clone();
            case[field] = value;
            cases.push(case);
        }
        for (max_total, thunder_draw) in [(-1, false), (1, false), (1, true)] {
            let mut case = baseline(seed);
            case["categories"] = json!(["creature"]);
            case["phase_ticking"] = json!(5);
            case["max_total"] = json!(max_total);
            case["phase_thunder_draw"] = json!(thunder_draw);
            cases.push(case);
        }
    }

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
        )).join("bin");
    let _resources = ResourceStack::open(&game).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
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
    let sources = [
        (
            "NaturalSpawnAttemptOracle.java",
            include_str!("java/NaturalSpawnAttemptOracle.java"),
        ),
        (
            "NaturalSpawnChunkOracle.java",
            include_str!("java/NaturalSpawnChunkOracle.java"),
        ),
        (
            "SpawningChunksOracle.java",
            include_str!("java/SpawningChunksOracle.java"),
        ),
    ];
    let mut compile = Command::new(java.join("javac.exe"));
    compile.arg("-cp").arg(&classpath);
    for (name, source) in sources {
        let path = temp.path().join(name);
        std::fs::write(&path, source).unwrap();
        compile.arg(path);
    }
    run(&mut compile);
    let input = temp.path().join("input.json");
    let output = temp.path().join("output.json");
    std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("SpawningChunksOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(expected.len(), cases.len());
    let successful = expected
        .iter()
        .filter(|result| {
            result["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event == "A")
        })
        .count();
    let outside_range = cases
        .iter()
        .zip(&expected)
        .filter(|(case, result)| {
            case["phase_ticking"] == 0
                && result["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event == "Q:creature")
        })
        .count();
    assert!(successful > 0, "Java did not execute a successful spawn");
    assert!(
        outside_range > 0,
        "Java did not spawn-check outside entity tick range"
    );
    for (case, expected) in cases.iter().zip(expected) {
        let categories: Vec<_> = case["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| match value.as_str().unwrap() {
                "monster" => EntityCategory::Monster,
                "creature" => EntityCategory::Creature,
                "ambient" => EntityCategory::Ambient,
                other => panic!("unexpected category {other}"),
            })
            .collect();
        for budget in [1, 2, 7, 1_000] {
            let mut world = ProbeWorld::new(case.clone());
            let mut random = LegacyRandom::new(case["seed"].as_i64().unwrap());
            let mut positions = BlockRandomPosition::new(123);
            let mut pass = SpawningChunks::new(phase_chunks(case), &categories).unwrap();
            let mut outcome = SpawningChunksProgress::Pending;
            for _ in 0..10_000 {
                outcome = pass
                    .advance(&mut world, &mut random, &mut positions, budget)
                    .unwrap();
                if outcome == SpawningChunksProgress::Finished {
                    break;
                }
            }
            assert_eq!(outcome, SpawningChunksProgress::Finished, "case={case}");
            assert_eq!(positions, BlockRandomPosition::new(123));
            let actual = json!({"events":world.events, "next":random.next_int()});
            assert_eq!(actual, expected, "case={case}, budget={budget}");
        }
    }
    eprintln!(
        "matched {} Java spawning passes with four budgets each ({successful} successes, {outside_range} outside entity tick range)",
        cases.len()
    );
}

fn chunk_attempt(config: &Value, categories: &[EntityCategory]) -> NaturalSpawnChunk<i32> {
    let source = &config["source"];
    NaturalSpawnChunk::new(
        ChunkPos {
            x: source[0].as_i64().unwrap() as i32,
            z: source[1].as_i64().unwrap() as i32,
        },
        categories,
    )
    .unwrap()
}

#[test]
fn chunk_attempt_handles_local_caps_and_terminal_errors() {
    let mut config = baseline(42);
    config["allowed"] = json!([]);
    let mut world = ProbeWorld::new(config.clone());
    let categories = [EntityCategory::Creature, EntityCategory::Monster];
    let mut chunk = chunk_attempt(&config, &categories);
    let mut random = LegacyRandom::new(42);
    let original = random.state();
    assert_eq!(
        chunk.advance(&mut world, &mut random, 0).unwrap(),
        NaturalSpawnChunkProgress::Pending
    );
    assert!(world.events.is_empty());
    assert_eq!(
        chunk.advance(&mut world, &mut random, 10).unwrap(),
        NaturalSpawnChunkProgress::Finished { spawned: 0 }
    );
    assert_eq!(world.events, ["Q:creature", "Q:monster"]);
    assert_eq!(random.state(), original);

    config["allowed"] = json!(["creature"]);
    config["fail_height"] = json!(true);
    let mut world = ProbeWorld::new(config.clone());
    let categories = [EntityCategory::Creature];
    let mut chunk = chunk_attempt(&config, &categories);
    let mut random = LegacyRandom::new(42);
    assert!(chunk.advance(&mut world, &mut random, 10).is_err());
    assert_ne!(random.state(), original);
    let events = world.events.clone();
    let state = random.state();
    assert!(chunk.advance(&mut world, &mut random, 0).is_err());
    assert_eq!(world.events, events);
    assert_eq!(random.state(), state);

    config["fail_height"] = json!(false);
    config["fail_cost"] = json!(true);
    let mut world = ProbeWorld::new(config.clone());
    let mut chunk = chunk_attempt(&config, &categories);
    let mut random = LegacyRandom::new(42);
    assert!(chunk.advance(&mut world, &mut random, 1_000).is_err());
    assert_eq!(world.events.last().unwrap(), "K");
    let events = world.events.clone();
    let state = random.state();
    assert!(chunk.advance(&mut world, &mut random, 1_000).is_err());
    assert_eq!(world.events, events);
    assert_eq!(random.state(), state);

    assert!(
        NaturalSpawnChunk::<i32>::new(ChunkPos { x: 0, z: 0 }, &[EntityCategory::Creature; 8])
            .is_err()
    );
}

#[test]
fn chunk_attempt_rechecks_caps_after_a_successful_spawn() {
    let mut config = baseline(42);
    config["max_total"] = json!(1);
    let mut world = ProbeWorld::new(config.clone());
    let categories = [EntityCategory::Creature, EntityCategory::Creature];
    let mut chunk = chunk_attempt(&config, &categories);
    let mut random = LegacyRandom::new(42);
    assert!(matches!(
        chunk.advance(&mut world, &mut random, 1_000).unwrap(),
        NaturalSpawnChunkProgress::Finished { spawned: 1.. }
    ));
    assert_eq!(
        world
            .events
            .iter()
            .filter(|event| *event == "Q:creature")
            .count(),
        2
    );
    assert_eq!(
        world
            .events
            .iter()
            .filter(|event| event.starts_with("H:"))
            .count(),
        1
    );
}

fn attempt(config: &Value) -> NaturalSpawnAttempt<i32> {
    let source = &config["source"];
    NaturalSpawnAttempt::new(
        EntityCategory::Creature,
        ChunkPos {
            x: source[0].as_i64().unwrap() as i32,
            z: source[1].as_i64().unwrap() as i32,
        },
        vec3(&config["initial"]),
    )
}

#[test]
fn callback_failure_is_terminal_and_zero_budget_does_no_work() {
    let mut config = baseline(42);
    config["fail_cost"] = json!(true);
    let mut world = ProbeWorld::new(config.clone());
    let mut spawn = attempt(&config);
    let mut random = LegacyRandom::new(42);
    let original = random.state();
    assert_eq!(
        spawn.advance(&mut world, &mut random, 0).unwrap(),
        NaturalSpawnProgress::Pending
    );
    assert!(world.events.is_empty());
    assert_eq!(random.state(), original);
    assert!(spawn.advance(&mut world, &mut random, 100).is_err());
    assert_eq!(world.events.last().unwrap(), "K");
    let events = world.events.clone();
    let state = random.state();
    assert!(spawn.advance(&mut world, &mut random, 100).is_err());
    assert_eq!(world.events, events);
    assert_eq!(random.state(), state);
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn chunk_categories_and_resumption_match_java() {
    use native_resources::packs::ResourceStack;
    use std::{path::PathBuf, process::Command};

    fn run(command: &mut Command) {
        let output = command.output().expect("cannot run Java 25");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut cases = Vec::new();
    for seed in [0, 1, 42, -1, 123456, i64::MIN, i64::MAX] {
        let mut base = baseline(seed);
        base["categories"] = json!(["monster", "creature", "ambient"]);
        base["player"] = json!(false);
        cases.push(base.clone());
        for (field, value) in [
            ("categories", json!([])),
            ("allowed", json!([])),
            ("allowed", json!(["creature"])),
            ("conductor", json!(true)),
            ("source", json!([-1, -1])),
            ("source", json!([-31, 45])),
            ("height", json!(-65)),
            ("height", json!(-64)),
            ("vary_height", json!(true)),
        ] {
            let mut case = base.clone();
            case[field] = value;
            cases.push(case);
        }
        for (max_total, draw_after) in [(-1, false), (1, false), (1, true)] {
            let mut case = baseline(seed);
            case["source"] = json!([-1, -1]);
            case["categories"] = json!(["creature", "creature"]);
            case["max_total"] = json!(max_total);
            case["draw_after"] = json!(draw_after);
            cases.push(case);
        }
    }

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
        )).join("bin");
    let _resources = ResourceStack::open(&game).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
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
    let attempt_source = temp.path().join("NaturalSpawnAttemptOracle.java");
    let chunk_source = temp.path().join("NaturalSpawnChunkOracle.java");
    std::fs::write(
        &attempt_source,
        include_str!("java/NaturalSpawnAttemptOracle.java"),
    )
    .unwrap();
    std::fs::write(
        &chunk_source,
        include_str!("java/NaturalSpawnChunkOracle.java"),
    )
    .unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&attempt_source)
        .arg(&chunk_source));
    let input = temp.path().join("input.json");
    let output = temp.path().join("output.json");
    std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("NaturalSpawnChunkOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(expected.len(), cases.len());
    let successes = expected
        .iter()
        .filter(|result| {
            result["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event == "A")
        })
        .count();
    let capped_after_spawn = cases
        .iter()
        .zip(&expected)
        .filter(|(case, result)| {
            let events = result["events"].as_array().unwrap();
            case["max_total"] == 1
                && events.iter().any(|event| event == "A")
                && events.iter().filter(|event| *event == "Q:creature").count() == 2
                && events
                    .iter()
                    .filter(|event| event.as_str().unwrap().starts_with("H:"))
                    .count()
                    == 1
        })
        .count();
    assert!(successes > 0, "Java did not execute a successful spawn");
    assert!(
        capped_after_spawn > 0,
        "Java did not recheck an updated cap"
    );
    for (case, expected) in cases.iter().zip(expected) {
        let categories: Vec<_> = case["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| match value.as_str().unwrap() {
                "monster" => EntityCategory::Monster,
                "creature" => EntityCategory::Creature,
                "ambient" => EntityCategory::Ambient,
                other => panic!("unexpected category {other}"),
            })
            .collect();
        for budget in [1, 2, 7, 1_000] {
            let mut world = ProbeWorld::new(case.clone());
            let mut chunk = chunk_attempt(case, &categories);
            let mut random = LegacyRandom::new(case["seed"].as_i64().unwrap());
            let mut outcome = NaturalSpawnChunkProgress::Pending;
            for _ in 0..1_000 {
                outcome = chunk.advance(&mut world, &mut random, budget).unwrap();
                if matches!(outcome, NaturalSpawnChunkProgress::Finished { .. }) {
                    break;
                }
            }
            let NaturalSpawnChunkProgress::Finished { spawned } = outcome else {
                panic!("chunk did not finish: {case}")
            };
            assert_eq!(
                spawned,
                world.events.iter().filter(|event| *event == "A").count()
            );
            let actual = json!({"events":world.events, "next":random.next_int()});
            assert_eq!(actual, expected, "case={case}, budget={budget}");
        }
    }
    eprintln!(
        "matched {} Java chunk spawn passes with four budgets each ({successes} successes, {capped_after_spawn} updated caps)",
        cases.len(),
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn candidate_groups_and_resumption_match_java() {
    use native_resources::packs::ResourceStack;
    use std::{path::PathBuf, process::Command};

    fn run(command: &mut Command) {
        let output = command.output().expect("cannot run Java 25");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut cases = Vec::new();
    // The last seed makes the first Java nextFloat() exactly zero.
    for seed in [
        0,
        1,
        42,
        -1,
        123456,
        i64::MIN,
        i64::MAX,
        107_038_380_838_084,
    ] {
        let base = baseline(seed);
        cases.push(base.clone());
        for (field, value) in [
            ("conductor", json!(true)),
            ("player", json!(false)),
            ("distance", json!(576.0)),
            ("distance", json!(576.01)),
            ("distance", json!("NaN")),
            ("spawn", json!([8, 64, 8])),
            ("spawn", json!([32, 64, 8])),
            ("spawn", json!([100, 64, 100])),
            ("empty", json!(true)),
            ("type_ok", json!(false)),
            ("cost_ok", json!(false)),
            ("create", json!(false)),
            ("rules", json!(false)),
            ("obstruction", json!(false)),
            ("cluster", json!(1)),
            ("cluster", json!(99)),
            ("group_max", json!(1)),
            ("group_max", json!(99)),
            ("count", json!({"constant":0})),
            ("count", json!({"constant":1})),
            ("count", json!({"constant":4})),
            ("count", json!({"min":1,"max":4})),
        ] {
            let mut case = base.clone();
            case[field] = value;
            cases.push(case);
        }
        for (initial, source, neighbor) in [
            ([15, 64, 15], [0, 0], false),
            ([-1, 64, -1], [-1, -1], false),
            ([15, 64, 15], [0, 0], true),
        ] {
            let mut case = base.clone();
            case["initial"] = json!(initial);
            case["source"] = json!(source);
            case["neighbor"] = json!(neighbor);
            cases.push(case);
        }
        let mut case = base;
        for field in [
            "draw_list",
            "draw_create",
            "draw_rules",
            "draw_finalize",
            "draw_after",
        ] {
            case[field] = json!(true);
        }
        cases.push(case);
    }
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
        )).join("bin");
    let _resources = ResourceStack::open(&game).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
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
    let source = temp.path().join("NaturalSpawnAttemptOracle.java");
    std::fs::write(&source, include_str!("java/NaturalSpawnAttemptOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source));
    let input = temp.path().join("input.json");
    let output = temp.path().join("output.json");
    std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("NaturalSpawnAttemptOracle")
        .arg(input)
        .arg(&output));
    let expected: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(expected.len(), cases.len());
    for (case, expected) in cases.iter().zip(expected) {
        for budget in [1, 2, 7, 1_000] {
            let mut world = ProbeWorld::new(case.clone());
            let mut spawn = attempt(case);
            let mut random = LegacyRandom::new(case["seed"].as_i64().unwrap());
            let mut outcome = NaturalSpawnProgress::Pending;
            for _ in 0..1_000 {
                outcome = spawn.advance(&mut world, &mut random, budget).unwrap();
                if matches!(outcome, NaturalSpawnProgress::Finished { .. }) {
                    break;
                }
            }
            let NaturalSpawnProgress::Finished { spawned } = outcome else {
                panic!("attempt did not finish: {case}")
            };
            assert_eq!(
                spawned as usize,
                world.events.iter().filter(|event| *event == "A").count()
            );
            let actual = json!({"events":world.events, "next":random.next_int()});
            assert_eq!(actual, expected, "case={case}, budget={budget}");
        }
    }
    eprintln!(
        "matched {} real Java spawn attempts with four budgets each",
        cases.len()
    );
}
