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
        "fail_cost":false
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
