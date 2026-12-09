use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Context, Result, bail, ensure};
use native_core::random::DecorationRandom;
use native_resources::{
    disk_feature::DiskWorld,
    huge_fungus_feature::{FungusWorld, FungusWrite, HugeFungusFeature},
    ore_feature::OreWorld,
    packs::ResourceId,
};
use serde_json::{Value, json};

#[derive(Clone, Debug, Eq, PartialEq)]
struct State {
    id: String,
    properties: BTreeMap<String, String>,
}
fn state(id: &str) -> State {
    let mut properties = BTreeMap::new();
    match id {
        "minecraft:crimson_stem" | "minecraft:warped_stem" => {
            properties.insert("axis".into(), "y".into());
        }
        "minecraft:weeping_vines" => {
            properties.insert("age".into(), "0".into());
        }
        "minecraft:water" | "minecraft:lava" => {
            properties.insert("level".into(), "0".into());
        }
        _ => {}
    }
    State {
        id: id.into(),
        properties,
    }
}
fn resolve(value: &Value) -> Result<State> {
    Ok(state(
        value
            .as_str()
            .or_else(|| value.get("id").and_then(Value::as_str))
            .context("missing block ID")?,
    ))
}
fn key(state: &State) -> String {
    let mut result = format!("{}|", state.id);
    for (name, value) in &state.properties {
        result.push_str(&format!("{name}={value};"));
    }
    result
}
fn replaceable(state: &State) -> bool {
    matches!(
        state.id.as_str(),
        "minecraft:air"
            | "minecraft:void_air"
            | "minecraft:crimson_roots"
            | "minecraft:water"
            | "minecraft:lava"
    )
}
fn initial(profile: i32, crimson: bool, base_y: i32, [x, y, z]: [i32; 3]) -> State {
    if !(0..256).contains(&y) {
        return state("minecraft:void_air");
    }
    if x == 8 && y == base_y - 1 && z == 8 {
        return state(if profile == 1 {
            "minecraft:stone"
        } else if crimson {
            "minecraft:crimson_nylium"
        } else {
            "minecraft:warped_nylium"
        });
    }
    if profile == 2
        && (base_y..base_y + 30).contains(&y)
        && (x * 31 + y * 17 + z * 13).rem_euclid(31) == 0
    {
        return state("minecraft:stone");
    }
    if profile == 3 && (base_y..base_y + 30).contains(&y) {
        let id = match (x * 31 + y * 17 + z * 13).rem_euclid(37) {
            0 => "minecraft:netherrack",
            1 => "minecraft:crimson_roots",
            2 => "minecraft:water",
            3 => "minecraft:lava",
            _ => "minecraft:air",
        };
        return state(id);
    }
    state("minecraft:air")
}
struct World {
    crimson: bool,
    profile: i32,
    base_y: i32,
    limited: bool,
    changes: BTreeMap<[i32; 3], State>,
    events: Vec<String>,
}
impl World {
    fn writable(&self, [x, y, z]: [i32; 3]) -> bool {
        (0..256).contains(&y) && (!self.limited || ((8..=9).contains(&x) && (8..=9).contains(&z)))
    }
}
impl OreWorld for World {
    type State = State;
    fn block(&mut self, pos: [i32; 3]) -> Result<State> {
        Ok(self
            .changes
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| initial(self.profile, self.crimson, self.base_y, pos)))
    }
    fn block_is(&mut self, state: &State, id: &ResourceId) -> Result<bool> {
        Ok(state.id == format!("{}:{}", id.namespace, id.path))
    }
    fn in_tag(&mut self, _: &State, _: &ResourceId) -> Result<bool> {
        bail!("unexpected tag")
    }
    fn is_air(&mut self, state: &State) -> Result<bool> {
        Ok(matches!(
            state.id.as_str(),
            "minecraft:air" | "minecraft:void_air"
        ))
    }
    fn set_block(&mut self, _: [i32; 3], _: &State, _: i32) -> Result<bool> {
        bail!("unexpected ore write")
    }
}
impl DiskWorld for World {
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
    fn with_integer_property(&mut self, mut state: State, name: &str, value: i32) -> Result<State> {
        ensure!(
            state.id == "minecraft:weeping_vines" && name == "age" && (0..=25).contains(&value),
            "unexpected vine property"
        );
        state.properties.insert("age".into(), value.to_string());
        Ok(state)
    }
}
impl FungusWorld for World {
    fn fungus_same_block(&mut self, a: &State, b: &State) -> Result<bool> {
        Ok(a.id == b.id)
    }
    fn fungus_can_be_replaced(&mut self, state: &State) -> Result<bool> {
        Ok(replaceable(state))
    }
    fn fungus_write(
        &mut self,
        [x, y, z]: [i32; 3],
        state: &State,
        kind: FungusWrite,
    ) -> Result<()> {
        let pos = [x, y, z];
        let writable = self.writable(pos);
        let kind = match kind {
            FungusWrite::ClearOrigin => "clear",
            FungusWrite::Update => "update",
            FungusWrite::Vine => "vine",
        };
        self.events
            .push(format!("W {kind} {x} {y} {z} {} {writable}", key(state)));
        if writable {
            self.changes.insert(pos, state.clone());
        }
        Ok(())
    }
    fn fungus_destroy_with_drops(&mut self, [x, y, z]: [i32; 3]) -> Result<()> {
        let pos = [x, y, z];
        let writable = self.writable(pos);
        self.events.push(format!("D {x} {y} {z} {writable}"));
        if writable {
            self.changes.insert(pos, state("minecraft:air"));
        }
        Ok(())
    }
}
fn definition(crimson: bool, planted: bool) -> Value {
    json!({"type":"minecraft:huge_fungus", "valid_base_block":if crimson {"minecraft:crimson_nylium"} else {"minecraft:warped_nylium"},
        "stem_state":if crimson {"minecraft:crimson_stem"} else {"minecraft:warped_stem"},
        "hat_state":if crimson {"minecraft:nether_wart_block"} else {"minecraft:warped_wart_block"},
        "decor_state":"minecraft:shroomlight", "planted":planted,
        "replaceable_blocks":{"type":"minecraft:matching_blocks","blocks":["minecraft:stone","minecraft:netherrack"]}})
}

#[test]
fn fungus_validates_configuration_and_collects_predicate_dependencies() {
    let value = definition(true, false);
    let feature = HugeFungusFeature::decode(&value, &mut resolve).unwrap();
    assert!(
        feature
            .required_blocks()
            .contains(&ResourceId::parse("minecraft:stone").unwrap())
    );
    assert!(
        feature
            .required_blocks()
            .contains(&ResourceId::parse("minecraft:weeping_vines").unwrap())
    );
    let mut invalid = value.clone();
    invalid["planted"] = json!("true");
    assert!(HugeFungusFeature::decode(&invalid, &mut resolve).is_err());
    invalid = value;
    invalid
        .as_object_mut()
        .unwrap()
        .remove("replaceable_blocks");
    assert!(HugeFungusFeature::decode(&invalid, &mut resolve).is_err());
}
fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java fungus oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .rev()
            .take(15)
            .collect::<Vec<_>>()
            .join("\n")
    );
    String::from_utf8(output.stdout).unwrap()
}
#[derive(Default)]
struct Case {
    crimson: bool,
    planted: bool,
    profile: i32,
    limited: bool,
    seed: i64,
    result: bool,
    next: i64,
    events: Vec<String>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn huge_fungus_matches_java_placement_and_randomness() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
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
    let source = temp.path().join("HugeFungusOracle.java");
    std::fs::write(&source, include_str!("java/HugeFungusOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("HugeFungusOracle"));
    assert!(output.lines().any(|line| line == "DEPTH 128"));
    let mut cases: Vec<Case> = Vec::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["R", id, result] => assert_eq!(
                replaceable(&state(id)),
                result.parse::<bool>().unwrap(),
                "replaceable {id}"
            ),
            ["C", crimson, planted, profile, limited, seed, result, next] => cases.push(Case {
                crimson: crimson.parse().unwrap(),
                planted: planted.parse().unwrap(),
                profile: profile.parse().unwrap(),
                limited: limited.parse().unwrap(),
                seed: seed.parse().unwrap(),
                result: result.parse().unwrap(),
                next: next.parse().unwrap(),
                events: Vec::new(),
            }),
            ["W", ..] | ["D", ..] => cases.last_mut().unwrap().events.push(line.to_owned()),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 240);
    assert!(cases.iter().any(|case| !case.result));
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.starts_with("D "))
    );
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.starts_with("W vine "))
    );
    assert!(
        cases
            .iter()
            .flat_map(|case| &case.events)
            .any(|event| event.contains("minecraft:shroomlight|"))
    );
    assert!(cases.iter().any(|case| {
        case.crimson
            && !case.planted
            && case.profile == 0
            && !case.limited
            && case.seed == 8
            && case.events.iter().any(|event| {
                event.starts_with("W update 7 ") && event.contains("minecraft:crimson_stem|")
            })
    }));
    for (index, case) in cases.iter().enumerate() {
        let feature =
            HugeFungusFeature::decode(&definition(case.crimson, case.planted), &mut resolve)
                .unwrap();
        let base_y = if case.profile == 4 { 252 } else { 64 };
        let mut world = World {
            crimson: case.crimson,
            profile: case.profile,
            base_y,
            limited: case.limited,
            changes: BTreeMap::new(),
            events: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        assert_eq!(
            feature
                .place(&mut world, &mut random, [8, base_y, 8], 128)
                .unwrap(),
            case.result,
            "result {index}"
        );
        assert_eq!(world.events, case.events, "events {index}");
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
