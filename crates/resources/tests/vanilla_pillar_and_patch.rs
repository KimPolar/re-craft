use anyhow::{Context, Result, bail};
use native_core::random::DecorationRandom;
use native_resources::{
    disk_feature::DiskWorld,
    ore_feature::OreWorld,
    packs::{ResourceId, ResourceProvider},
    pillar_feature::{PillarWorld, ProjectedPatch, SingleBlockPillar},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Command};

#[derive(Clone, Debug, Eq, PartialEq)]
struct State {
    name: String,
    properties: BTreeMap<String, String>,
}
fn state(id: &str) -> State {
    let properties = if id == "minecraft:basalt" {
        BTreeMap::from([("axis".into(), "y".into())])
    } else {
        BTreeMap::new()
    };
    State {
        name: id.into(),
        properties,
    }
}
fn resolve(value: &Value) -> Result<State> {
    Ok(state(
        value
            .as_str()
            .or_else(|| value.get("id").and_then(Value::as_str))
            .context("missing state")?,
    ))
}
fn key(state: &State) -> String {
    let mut result = format!("{}|", state.name);
    for (name, value) in &state.properties {
        result.push_str(&format!("{name}={value};"));
    }
    result
}
struct Data;
impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}
struct World {
    profile: i32,
    limited: bool,
    blocks: BTreeMap<[i32; 3], State>,
    events: Vec<String>,
}
impl World {
    fn initial(&self, [x, y, z]: [i32; 3]) -> State {
        state(if !(0..16).contains(&y) {
            "minecraft:void_air"
        } else if y <= 1
            || !(0..15).contains(&x)
            || !(0..15).contains(&z)
            || (self.profile == 1 && y == 5)
            || (self.profile == 2 && (x * 13 + y * 7 + z * 3).rem_euclid(11) == 0)
        {
            "minecraft:stone"
        } else {
            "minecraft:air"
        })
    }
}
impl OreWorld for World {
    type State = State;
    fn block(&mut self, pos: [i32; 3]) -> Result<State> {
        Ok(self
            .blocks
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| self.initial(pos)))
    }
    fn block_is(&mut self, s: &State, id: &ResourceId) -> Result<bool> {
        Ok(s.name == format!("{}:{}", id.namespace, id.path))
    }
    fn in_tag(&mut self, _: &State, _: &ResourceId) -> Result<bool> {
        bail!("unexpected tag")
    }
    fn is_air(&mut self, s: &State) -> Result<bool> {
        Ok(matches!(
            s.name.as_str(),
            "minecraft:air" | "minecraft:void_air"
        ))
    }
    fn set_block(&mut self, _: [i32; 3], _: &State, _: i32) -> Result<bool> {
        bail!("unexpected ore write")
    }
}
impl DiskWorld for World {
    fn inside_build_height(&mut self, y: i32) -> Result<bool> {
        Ok((0..16).contains(&y))
    }
    fn is_solid(&mut self, _: &State) -> Result<bool> {
        bail!("unexpected solid query")
    }
    fn fluid_is(&mut self, _: &State, _: &ResourceId) -> Result<bool> {
        bail!("unexpected fluid query")
    }
    fn set_disk_block(&mut self, _: [i32; 3], _: &State) -> Result<bool> {
        bail!("unexpected disk write")
    }
    fn mark_postprocessing(&mut self, _: [i32; 3]) -> Result<()> {
        bail!("unexpected mark")
    }
}
impl PillarWorld for World {
    fn write_pillar_block(&mut self, pos: [i32; 3], value: &State) -> Result<()> {
        let [x, y, z] = pos;
        let accepted =
            (0..16).contains(&y) && (!self.limited || ((x - 8).abs() <= 1 && (z - 8).abs() <= 1));
        self.events
            .push(format!("W {x} {y} {z} {} 2 {accepted}", key(value)));
        if accepted {
            self.blocks.insert(pos, value.clone());
        }
        Ok(())
    }
}
fn predicate(offset: Option<[i32; 3]>) -> Value {
    let mut value =
        json!({"type":"minecraft:matching_blocks","blocks":["minecraft:air","minecraft:void_air"]});
    if let Some(offset) = offset {
        value["offset"] = json!(offset)
    }
    value
}
fn pillar(direction: i32, chance: i32, cap: bool, rule: bool) -> SingleBlockPillar<State> {
    let block = if rule {
        json!({"type":"minecraft:rule_based","rules":[{"if_true":{"type":"minecraft:not","predicate":predicate(Some([0,-1,0]))},"then":{"id":"minecraft:basalt"}}]})
    } else {
        json!({"id":"minecraft:basalt"})
    };
    let direction = ["down", "up", "east"][direction as usize];
    let chance = [0.0, 0.5, 1.0][chance as usize];
    let value = json!({"type":"minecraft:single_block_pillar","block":{"id":"minecraft:basalt"},
      "can_replace":predicate(None),"direction":direction,
      "chance_to_continue":chance,
      "cap_feature":if cap {json!({"feature":"minecraft:test","placement":[]})} else {Value::Null}});
    let mut value = value;
    value["block"] = block;
    if !cap {
        value.as_object_mut().unwrap().remove("cap_feature");
    }
    SingleBlockPillar::decode(&mut Data, &value, &mut resolve).unwrap()
}
fn patch(size: i32, projection: i32, rule: bool) -> ProjectedPatch<State> {
    let size = match size {
        0 => json!(1),
        1 => json!(3),
        _ => json!({"type":"minecraft:uniform","min_inclusive":1,"max_inclusive":3}),
    };
    let block = if rule {
        json!({"type":"minecraft:rule_based","rules":[{"if_true":{"type":"minecraft:not","predicate":predicate(Some([0,-1,0]))},"then":{"id":"minecraft:basalt"}}]})
    } else {
        json!({"id":"minecraft:basalt"})
    };
    ProjectedPatch::decode(&mut Data,&json!({"type":"minecraft:projected_random_patchy_square",
        "block":block,"project_through":predicate(None),"size":size,"max_projection_height":projection}),&mut resolve).unwrap()
}

#[test]
fn pillar_and_patch_reject_invalid_parameters() {
    let mut data = Data;
    for value in [-0.1, 1.1] {
        assert!(SingleBlockPillar::decode(&mut data,&json!({"type":"minecraft:single_block_pillar",
            "block":{"id":"minecraft:basalt"},"can_replace":predicate(None),"direction":"down","chance_to_continue":value}),&mut resolve).is_err());
    }
    for value in [0, 17] {
        assert!(ProjectedPatch::decode(&mut data,&json!({"type":"minecraft:projected_random_patchy_square",
            "block":{"id":"minecraft:basalt"},"project_through":predicate(None),"size":value,"max_projection_height":1}),&mut resolve).is_err());
    }
}

fn run(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "Java pillar oracle failed: {}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8(out.stdout).unwrap()
}
#[derive(Default)]
struct Case {
    kind: String,
    first: i32,
    second: i32,
    flag: bool,
    profile: i32,
    limited: bool,
    seed: i64,
    result: bool,
    next: i64,
    rule: bool,
    events: Vec<String>,
}
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn pillar_and_projected_patch_match_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME")).map(PathBuf::from)
        .unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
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
                paths.push(path)
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("PillarAndPatchOracle.java");
    std::fs::write(&source, include_str!("java/PillarAndPatchOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("PillarAndPatchOracle"));
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let parts: Vec<_> = line.split_whitespace().collect();
        match parts.as_slice() {
            [
                "C",
                kind,
                first,
                second,
                flag,
                profile,
                limited,
                seed,
                result,
                next,
                rule,
            ] => cases.push(Case {
                kind: (*kind).into(),
                first: first.parse().unwrap(),
                second: second.parse().unwrap(),
                flag: flag.parse().unwrap(),
                profile: profile.parse().unwrap(),
                limited: limited.parse().unwrap(),
                seed: seed.parse().unwrap(),
                result: result.parse().unwrap(),
                next: next.parse().unwrap(),
                rule: rule.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W", ..] | ["K", ..] => cases.last_mut().unwrap().events.push(line.into()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 972);
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.starts_with("K "))
    );
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.ends_with(" false"))
    );
    for (index, case) in cases.iter().enumerate() {
        let mut world = World {
            profile: case.profile,
            limited: case.limited,
            blocks: BTreeMap::new(),
            events: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        let result = match case.kind.as_str() {
            "P" => pillar(case.first, case.second, case.flag, case.rule)
                .place(
                    &mut world,
                    &mut random,
                    [8, 8, 8],
                    |world, random, [x, y, z]| {
                        world.events.push(format!(
                            "K {x} {y} {z} {}",
                            random.next_int_bound(101).context("cap random")?
                        ));
                        Ok(true)
                    },
                )
                .unwrap(),
            "S" => patch(case.first, case.second, case.flag)
                .place(&mut world, &mut random, [8, 8, 8])
                .unwrap(),
            _ => panic!("unexpected case"),
        };
        assert_eq!(result, case.result, "case {index}");
        assert_eq!(world.events, case.events, "case {index}");
        assert_eq!(random.next_long(), case.next, "case {index}");
    }
}
