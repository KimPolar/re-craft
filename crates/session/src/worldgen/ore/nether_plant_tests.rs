use super::{tests, *};
use serde_json::json;
use std::{path::PathBuf, process::Command};

const TAGS: [&str; 5] = [
    "supports_crimson_roots",
    "supports_warped_roots",
    "supports_nether_sprouts",
    "supports_crimson_fungus",
    "supports_warped_fungus",
];

struct Data {
    support: String,
    mask: u32,
}
impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        for (index, tag) in TAGS.iter().enumerate() {
            if path == format!("data/minecraft/tags/block/{tag}.json") {
                let values = if self.mask & (1 << index) != 0 {
                    vec![&self.support]
                } else {
                    vec![]
                };
                return Ok(Some(serde_json::to_vec(&json!({"values":values}))?));
            }
        }
        tests::Data.read_data(path)
    }
}

fn state(name: &str) -> BlockState {
    BlockState {
        name: format!("minecraft:{name}"),
        properties: BTreeMap::new(),
    }
}
fn registry() -> BTreeSet<String> {
    let mut result = tests::batch_registry();
    result.extend(
        [
            "netherrack",
            "crimson_nylium",
            "warped_nylium",
            "soul_soil",
            "crimson_roots",
            "warped_roots",
            "nether_sprouts",
            "crimson_fungus",
            "warped_fungus",
            "basalt",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}")),
    );
    result
}
fn placed(data: &mut Data, plant: &str) -> PlacedDecorationFeature {
    let definition = json!({"feature":{"type":"minecraft:simple_block",
        "to_place":{"id":format!("minecraft:{plant}")}},"placement":[]});
    PlacedDecorationFeature::from_placement(
        data,
        PlacedFeature::decode(&definition).unwrap(),
        &mut |value| {
            let mut result = tests::resolve_test(value)?;
            if result.name == "minecraft:basalt" {
                result.properties.insert("axis".into(), "y".into());
            }
            Ok(result)
        },
    )
    .unwrap()
}
struct EmptyPlacement;
impl PlacementEnvironment for EmptyPlacement {
    fn min_y(&self) -> i32 {
        0
    }
    fn heightmap(&mut self, _: &str, _: i32, _: i32) -> Result<i32> {
        bail!("unexpected heightmap")
    }
    fn biome_allows(&mut self, _: [i32; 3]) -> Result<bool> {
        bail!("unexpected biome check")
    }
}

#[test]
fn nether_plants_request_their_own_support_tags() {
    for (plant, tag) in [
        ("crimson_roots", TAGS[0]),
        ("warped_roots", TAGS[1]),
        ("nether_sprouts", TAGS[2]),
        ("crimson_fungus", TAGS[3]),
        ("warped_fungus", TAGS[4]),
    ] {
        let mut data = Data {
            support: "minecraft:stone".into(),
            mask: 0,
        };
        let feature = placed(&mut data, plant);
        assert!(
            feature
                .required_tags()
                .contains(&ResourceId::parse(&format!("minecraft:{tag}")).unwrap())
        );
        let mut invalid = state(plant);
        invalid.properties.insert("invalid".into(), "true".into());
        assert!(simple_plant_kind(&invalid).is_err());
    }
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java nether-plant oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn nether_plants_match_java_support_tags_and_writes() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from).unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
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
                paths.push(path)
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source = temp.path().join("NetherPlantOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/NetherPlantOracle.java"),
    )
    .unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("NetherPlantOracle"));
    let mut count = 0;
    for line in output.lines() {
        let parts: Vec<_> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["E", _, entity, poi, post] => assert_eq!(
                (*entity, *poi, *post),
                ("false", "false", "false"),
                "{line}"
            ),
            ["C", plant, support, mask, expected, write, next] => {
                let plant = plant.strip_prefix("minecraft:").unwrap();
                let support = support.strip_prefix("minecraft:").unwrap();
                let mut data = Data {
                    support: format!("minecraft:{support}"),
                    mask: mask.parse().unwrap(),
                };
                let feature = placed(&mut data, plant);
                let registry = registry();
                let tags =
                    OreBlockTags::load(&mut data, &registry, &feature.required_tags()).unwrap();
                let motion = HeightmapTags::load(&mut data, &registry).unwrap();
                let (mut terrain, _, _, _) = tests::fixture();
                let world = Arc::make_mut(&mut terrain.world);
                let id = world.intern_state(state(support));
                world.set_block_id(8, 7, 8, id).unwrap();
                let mut region = terrain
                    .decoration_region(&tags, &motion, BTreeSet::from([ChunkPos { x: 0, z: 0 }]))
                    .unwrap();
                let mut random = DecorationRandom::new(42);
                let result = region
                    .place_placed(&feature, &mut random, [8, 8, 8], 0, 16, &mut EmptyPlacement)
                    .unwrap();
                assert_eq!(result, expected.parse::<bool>().unwrap(), "{line}");
                assert_eq!(random.next_long(), next.parse::<i64>().unwrap(), "{line}");
                region.finish().unwrap();
                let actual = terrain.snapshot().block(8, 8, 8).unwrap().name.clone();
                assert_eq!(
                    actual,
                    if *write == "-" {
                        "minecraft:air".to_owned()
                    } else {
                        format!("minecraft:{plant}")
                    },
                    "{line}"
                );
                if *write != "-" {
                    assert_eq!(*write, format!("minecraft:{plant}:2"), "{line}");
                }
                count += 1;
            }
            _ => {}
        }
    }
    assert_eq!(count, 252);
}
