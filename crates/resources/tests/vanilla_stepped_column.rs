use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};
use native_core::random::DecorationRandom;
use native_resources::{
    disk_feature::DiskWorld,
    ore_feature::OreWorld,
    packs::{ResourceId, ResourceProvider},
    stepped_column_feature::{SteppedColumnCluster, SteppedColumnWorld},
};
use serde_json::{Value, json};

struct Data;
impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}
fn resolve(value: &Value) -> Result<String> {
    Ok(value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))
        .context("missing block state")?
        .into())
}

struct World {
    profile: i32,
    mode: i32,
    forbid_netherrack: bool,
    blocks: BTreeMap<[i32; 3], String>,
    events: Vec<String>,
}
impl World {
    fn new(profile: i32, mode: i32) -> Self {
        Self {
            profile,
            mode,
            forbid_netherrack: false,
            blocks: BTreeMap::new(),
            events: Vec::new(),
        }
    }
    fn initial(&self, [x, y, z]: [i32; 3]) -> String {
        let name = if !(0..16).contains(&y) {
            "void_air"
        } else if self.profile == 2 {
            "netherrack"
        } else {
            let floor = if self.profile == 0 {
                7
            } else {
                6 + (x * 13 + z * 7).rem_euclid(4)
            };
            let pattern = (x * 5 + z * 3).rem_euclid(17);
            if y == floor && pattern == 0 {
                "bedrock"
            } else if y == floor && pattern == 1 {
                "soul_sand"
            } else if y <= floor {
                "netherrack"
            } else if self.profile == 1 && y == floor + 1 && pattern == 2 {
                "basalt"
            } else if self.profile == 1 && y == floor + 1 && pattern == 3 {
                "lava"
            } else {
                "air"
            }
        };
        format!("minecraft:{name}")
    }
}
impl OreWorld for World {
    type State = String;
    fn block(&mut self, pos: [i32; 3]) -> Result<String> {
        Ok(self
            .blocks
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| self.initial(pos)))
    }
    fn block_is(&mut self, state: &String, id: &ResourceId) -> Result<bool> {
        Ok(*state == format!("{}:{}", id.namespace, id.path))
    }
    fn in_tag(&mut self, state: &String, tag: &ResourceId) -> Result<bool> {
        if tag.namespace == "minecraft" && tag.path == "cannot_place_basalt_pillar_on" {
            return Ok(
                matches!(state.as_str(), "minecraft:bedrock" | "minecraft:soul_sand")
                    || (self.forbid_netherrack && state == "minecraft:netherrack"),
            );
        }
        bail!("unexpected tag query")
    }
    fn is_air(&mut self, state: &String) -> Result<bool> {
        Ok(matches!(
            state.as_str(),
            "minecraft:air" | "minecraft:void_air" | "minecraft:cave_air"
        ))
    }
    fn set_block(&mut self, _: [i32; 3], _: &String, _: i32) -> Result<bool> {
        bail!("unexpected ore write")
    }
}
impl DiskWorld for World {
    fn is_solid(&mut self, _: &String) -> Result<bool> {
        bail!("unexpected solid query")
    }
    fn fluid_is(&mut self, _: &String, _: &ResourceId) -> Result<bool> {
        bail!("unexpected fluid query")
    }
    fn set_disk_block(&mut self, _: [i32; 3], _: &String) -> Result<bool> {
        bail!("unexpected disk write")
    }
    fn mark_postprocessing(&mut self, _: [i32; 3]) -> Result<()> {
        bail!("unexpected mark")
    }
}
impl SteppedColumnWorld for World {
    fn level_min_y(&mut self) -> Result<i32> {
        Ok(0)
    }
    fn level_max_y(&mut self) -> Result<i32> {
        Ok(15)
    }
    fn write_stepped_block(&mut self, [x, y, z]: [i32; 3], state: &String) -> Result<bool> {
        let accepted = (0..16).contains(&y)
            && self.mode != 2
            && (self.mode == 0 || ((x - 8).abs() <= 1 && (z - 8).abs() <= 1));
        self.events
            .push(format!("W {x} {y} {z} {state} 3 {accepted}"));
        if accepted {
            self.blocks.insert([x, y, z], state.clone());
        }
        Ok(accepted)
    }
}

fn config(rule: bool, varying: bool) -> Value {
    let block = if rule {
        json!({"type":"minecraft:rule_based","rules":[{"if_true":{"type":"minecraft:matching_blocks",
            "offset":[0,-1,0],"blocks":["minecraft:netherrack"]},"then":{"id":"minecraft:basalt"}}]})
    } else {
        json!({"id":"minecraft:basalt"})
    };
    let uniform =
        |min, max| json!({"type":"minecraft:uniform", "min_inclusive":min,"max_inclusive":max});
    json!({"type":"minecraft:stepped_column_cluster", "block":block,
        "continue_through":{"type":"minecraft:matching_blocks","blocks":["minecraft:basalt"]},
        "can_replace":{"type":"minecraft:matching_blocks","blocks":["minecraft:air","minecraft:void_air","minecraft:lava"]},
        "cannot_place_on":["minecraft:bedrock","minecraft:soul_sand"],
        "cluster_reach":if varying {uniform(0,3)} else {json!(2)},
        "column_count":if varying {uniform(2,5)} else {json!(4)},
        "column_reach":if varying {uniform(0,2)} else {json!(1)},
        "height":if varying {uniform(1,4)} else {json!(3)}})
}
fn feature(rule: bool, varying: bool) -> SteppedColumnCluster<String> {
    SteppedColumnCluster::decode(&mut Data, &config(rule, varying), &mut resolve).unwrap()
}

#[test]
fn column_cluster_validates_inputs_and_preserves_random_when_blocked() {
    let mut world = World::new(2, 0);
    let mut random = DecorationRandom::new(42);
    assert!(
        !feature(false, true)
            .place(&mut world, &mut random, [8, 8, 8])
            .unwrap()
    );
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
    let mut invalid = config(false, false);
    invalid["column_count"] = json!(0);
    assert!(SteppedColumnCluster::decode(&mut Data, &invalid, &mut resolve).is_err());
    let mut tagged = config(false, false);
    tagged["cannot_place_on"] = json!("#minecraft:cannot_place_basalt_pillar_on");
    let decoded = SteppedColumnCluster::decode(&mut Data, &tagged, &mut resolve).unwrap();
    assert!(
        decoded
            .required_tags()
            .contains(&ResourceId::parse("minecraft:cannot_place_basalt_pillar_on").unwrap())
    );
    let mut tagged_world = World::new(0, 0);
    tagged_world.forbid_netherrack = true;
    let mut random = DecorationRandom::new(42);
    assert!(
        !decoded
            .place(&mut tagged_world, &mut random, [8, 8, 8])
            .unwrap()
    );
    assert_eq!(random.next_long(), DecorationRandom::new(42).next_long());
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java stepped column oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}
#[derive(Default)]
struct Case {
    profile: i32,
    rule: bool,
    varying: bool,
    mode: i32,
    seed: i64,
    placed: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn stepped_columns_match_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let version = game.join("versions/26.3");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let temp = tempfile::tempdir().unwrap();
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for lib in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("SteppedColumnOracle.java");
    std::fs::write(&source, include_str!("java/SteppedColumnOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("SteppedColumnOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", profile, rule, varying, mode, seed, placed, next] => cases.push(Case {
                profile: profile.parse().unwrap(),
                rule: rule.parse().unwrap(),
                varying: varying.parse().unwrap(),
                mode: mode.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 216);
    assert!(
        cases
            .iter()
            .any(|case| case.mode == 2 && case.placed && !case.events.is_empty())
    );
    assert!(cases.iter().any(|case| {
        case.rule
            && case
                .events
                .iter()
                .any(|event| event.contains("minecraft:air"))
    }));
    for (index, case) in cases.iter().enumerate() {
        for tagged in [false, true] {
            let mut config = config(case.rule, case.varying);
            if tagged {
                config["cannot_place_on"] = json!("#minecraft:cannot_place_basalt_pillar_on");
            }
            let feature = SteppedColumnCluster::decode(&mut Data, &config, &mut resolve).unwrap();
            let mut world = World::new(case.profile, case.mode);
            let mut random = DecorationRandom::new(case.seed);
            let result = feature.place(&mut world, &mut random, [8, 8, 8]).unwrap();
            assert_eq!(result, case.placed, "case {index}, tagged {tagged}");
            assert_eq!(world.events, case.events, "case {index}, tagged {tagged}");
            assert_eq!(
                random.next_long(),
                case.next,
                "case {index}, tagged {tagged}"
            );
        }
    }
}
