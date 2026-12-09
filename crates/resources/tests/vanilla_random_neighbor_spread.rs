use std::{collections::BTreeMap, path::PathBuf, process::Command};

use anyhow::{Context, Result};
use native_core::random::DecorationRandom;
use native_resources::{
    disk_feature::DiskWorld,
    ore_feature::OreWorld,
    packs::{ResourceId, ResourceProvider},
    random_neighbor_spread::{NeighborSpreadWorld, RandomNeighborSpread},
};
use serde_json::{Value, json};

struct NoResources;
impl ResourceProvider for NoResources {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}
fn resolve(value: &Value) -> Result<String> {
    Ok(value["id"].as_str().context("missing block ID")?.to_owned())
}
fn config(accepted: Value) -> Value {
    json!({
        "type":"minecraft:random_neighbor_spread",
        "block":{"id":"minecraft:glowstone"},
        "accepted_neighbors":accepted,
        "can_replace":{"type":"minecraft:matching_blocks","blocks":"minecraft:air"},
        "attempts":1500,
        "xz_offset":{"type":"minecraft:trapezoid","min":-7,"max":7,"plateau":0},
        "y_offset":{"type":"minecraft:uniform","min_inclusive":-11,"max_inclusive":0}
    })
}

#[test]
fn spread_rejects_out_of_bounds_providers_and_resolves_dependencies() {
    let mut value = config(json!("#test:neighbors"));
    let feature = RandomNeighborSpread::decode(&mut NoResources, &value, &mut resolve).unwrap();
    assert!(
        feature
            .required_tags()
            .contains(&ResourceId::parse("test:neighbors").unwrap())
    );
    assert!(
        feature
            .required_blocks()
            .contains(&ResourceId::parse("minecraft:air").unwrap())
    );
    for (field, invalid) in [
        ("attempts", 0),
        ("attempts", 3001),
        ("xz_offset", 17),
        ("y_offset", -17),
    ] {
        value[field] = json!(invalid);
        assert!(RandomNeighborSpread::decode(&mut NoResources, &value, &mut resolve).is_err());
        value = config(json!("#test:neighbors"));
    }
}

fn initial(profile: i32, [x, y, z]: [i32; 3]) -> String {
    let value = (x * 3 + y * 7 + z * 11).rem_euclid(13);
    if profile > 0 && value == 0 {
        "minecraft:stone"
    } else if profile > 1 && value == 1 {
        "minecraft:glowstone"
    } else {
        "minecraft:air"
    }
    .into()
}
struct World {
    profile: i32,
    restricted: bool,
    changes: BTreeMap<[i32; 3], String>,
    writes: Vec<[i32; 3]>,
}
impl OreWorld for World {
    type State = String;
    fn block(&mut self, pos: [i32; 3]) -> Result<String> {
        Ok(self
            .changes
            .get(&pos)
            .cloned()
            .unwrap_or_else(|| initial(self.profile, pos)))
    }
    fn block_is(&mut self, state: &String, id: &ResourceId) -> Result<bool> {
        Ok(*state == format!("{}:{}", id.namespace, id.path))
    }
    fn in_tag(&mut self, state: &String, tag: &ResourceId) -> Result<bool> {
        anyhow::ensure!(
            tag == &ResourceId::parse("test:neighbors")?,
            "unexpected tag"
        );
        Ok(state == "minecraft:glowstone")
    }
    fn is_air(&mut self, state: &String) -> Result<bool> {
        Ok(state == "minecraft:air")
    }
    fn set_block(&mut self, _: [i32; 3], _: &String, _: i32) -> Result<bool> {
        unreachable!()
    }
}
impl DiskWorld for World {
    fn is_solid(&mut self, _: &String) -> Result<bool> {
        unreachable!()
    }
    fn fluid_is(&mut self, _: &String, _: &ResourceId) -> Result<bool> {
        unreachable!()
    }
    fn set_disk_block(&mut self, _: [i32; 3], _: &String) -> Result<bool> {
        unreachable!()
    }
    fn mark_postprocessing(&mut self, _: [i32; 3]) -> Result<()> {
        unreachable!()
    }
}
impl NeighborSpreadWorld for World {
    fn set_spread_block(&mut self, pos: [i32; 3], state: &String) -> Result<bool> {
        if !self.restricted {
            self.changes.insert(pos, state.clone());
            self.writes.push(pos);
        }
        Ok(!self.restricted)
    }
}

#[test]
fn spread_resolves_accepted_neighbor_tag_at_runtime() {
    let direct = RandomNeighborSpread::decode(
        &mut NoResources,
        &config(json!("minecraft:glowstone")),
        &mut resolve,
    )
    .unwrap();
    let tagged = RandomNeighborSpread::decode(
        &mut NoResources,
        &config(json!("#test:neighbors")),
        &mut resolve,
    )
    .unwrap();
    let mut direct_world = World {
        profile: 2,
        restricted: false,
        changes: BTreeMap::new(),
        writes: Vec::new(),
    };
    let mut tag_world = World {
        profile: 2,
        restricted: false,
        changes: BTreeMap::new(),
        writes: Vec::new(),
    };
    let mut direct_random = DecorationRandom::new(42);
    let mut tag_random = DecorationRandom::new(42);
    direct
        .place(&mut direct_world, &mut direct_random, [0, 0, 0])
        .unwrap();
    tagged
        .place(&mut tag_world, &mut tag_random, [0, 0, 0])
        .unwrap();
    assert_eq!(tag_world.writes, direct_world.writes);
    assert_eq!(tag_random.next_long(), direct_random.next_long());
}
fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[derive(Default)]
struct Case {
    profile: i32,
    kind: i32,
    restricted: bool,
    seed: i64,
    result: bool,
    next: i64,
    writes: Vec<[i32; 3]>,
}
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn random_neighbor_spread_matches_java() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
        .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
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
    let source = temp.path().join("RandomNeighborSpreadOracle.java");
    std::fs::write(
        &source,
        include_str!("java/RandomNeighborSpreadOracle.java"),
    )
    .unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("RandomNeighborSpreadOracle"));
    assert!(
        output.lines().any(|line| {
            line == "E true false false null net.minecraft.world.level.block.Block"
        })
    );
    let mut cases: Vec<Case> = Vec::new();
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["C", _, profile, kind, restricted, seed, result, next] => cases.push(Case {
                profile: profile.parse().unwrap(),
                kind: kind.parse().unwrap(),
                restricted: *restricted == "1",
                seed: seed.parse().unwrap(),
                result: result.parse().unwrap(),
                next: next.parse().unwrap(),
                writes: Vec::new(),
            }),
            ["B", x, y, z] => cases.last_mut().unwrap().writes.push([
                x.parse().unwrap(),
                y.parse().unwrap(),
                z.parse().unwrap(),
            ]),
            _ => {}
        }
    }
    assert_eq!(cases.len(), 36);
    for (index, case) in cases.iter().enumerate() {
        let accepted = if case.kind == 0 {
            json!("minecraft:glowstone")
        } else {
            json!(["minecraft:glowstone", "minecraft:stone"])
        };
        let feature =
            RandomNeighborSpread::decode(&mut NoResources, &config(accepted), &mut resolve)
                .unwrap();
        let mut world = World {
            profile: case.profile,
            restricted: case.restricted,
            changes: BTreeMap::new(),
            writes: Vec::new(),
        };
        let mut random = DecorationRandom::new(case.seed);
        assert_eq!(
            feature.place(&mut world, &mut random, [0, 0, 0]).unwrap(),
            case.result,
            "result {index}"
        );
        assert_eq!(world.writes, case.writes, "writes {index}");
        assert_eq!(random.next_long(), case.next, "random {index}");
    }
}
