use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};
use native_resources::{
    disk_feature::{BlockPredicate, DiskWorld},
    height_provider::HeightContext,
    ore_feature::OreWorld,
    packs::ResourceId,
};
use serde_json::{Value, json};

struct World(Option<HeightContext>);
impl OreWorld for World {
    type State = ();
    fn block(&mut self, _: [i32; 3]) -> Result<()> {
        bail!("unexpected block query")
    }
    fn block_is(&mut self, _: &(), _: &ResourceId) -> Result<bool> {
        bail!("unexpected block query")
    }
    fn in_tag(&mut self, _: &(), _: &ResourceId) -> Result<bool> {
        bail!("unexpected tag query")
    }
    fn is_air(&mut self, _: &()) -> Result<bool> {
        bail!("unexpected air query")
    }
    fn set_block(&mut self, _: [i32; 3], _: &(), _: i32) -> Result<bool> {
        bail!("unexpected write")
    }
}
impl DiskWorld for World {
    fn is_solid(&mut self, _: &()) -> Result<bool> {
        bail!("unexpected solid query")
    }
    fn fluid_is(&mut self, _: &(), _: &ResourceId) -> Result<bool> {
        bail!("unexpected fluid query")
    }
    fn set_disk_block(&mut self, _: [i32; 3], _: &()) -> Result<bool> {
        bail!("unexpected write")
    }
    fn mark_postprocessing(&mut self, _: [i32; 3]) -> Result<()> {
        bail!("unexpected mark")
    }
    fn generation_height_context(&mut self) -> Result<HeightContext> {
        self.0.context("missing generation height context")
    }
}

fn anchor(kind: usize, value: i32) -> Value {
    let key = [
        "absolute",
        "above_bottom",
        "below_top",
        "relative_to_sea_level",
    ][kind];
    let mut result = serde_json::Map::new();
    result.insert(key.into(), json!(value));
    Value::Object(result)
}

fn predicate(min_kind: usize, min_value: i32, max_kind: usize, max_value: i32) -> BlockPredicate {
    BlockPredicate::decode(
        &json!({"type":"minecraft:height_range", "offset":[99,99,99],
        "min_inclusive":anchor(min_kind, min_value), "max_inclusive":anchor(max_kind, max_value)}),
    )
    .unwrap()
}

#[test]
fn height_range_checks_context_and_boundaries() {
    let range = predicate(1, 0, 3, 0);
    assert!(!range.has_independent_identity());
    let mut world = World(Some(HeightContext {
        min_y: 0,
        height: 128,
        sea_level: 32,
    }));
    assert!(range.test(&mut world, [0, 0, 0]).unwrap());
    assert!(range.test(&mut world, [0, 32, 0]).unwrap());
    assert!(!range.test(&mut world, [0, 33, 0]).unwrap());
    assert!(range.test(&mut World(None), [0, 0, 0]).is_err());
    assert!(
        BlockPredicate::decode(&json!({"type":"minecraft:height_range",
        "min_inclusive":{"absolute":2032}, "max_inclusive":{"absolute":0}}))
        .is_err()
    );
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java height predicate oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn height_range_matches_java() {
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
    let source = temp.path().join("HeightRangeOracle.java");
    std::fs::write(&source, include_str!("java/HeightRangeOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("HeightRangeOracle"));
    let contexts = [
        HeightContext {
            min_y: -64,
            height: 384,
            sea_level: 63,
        },
        HeightContext {
            min_y: 0,
            height: 128,
            sea_level: 32,
        },
        HeightContext {
            min_y: -100,
            height: 80,
            sea_level: -5,
        },
    ];
    let mut count = 0;
    let mut java_generator = None;
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if let ["G", min, height, sea] = fields.as_slice() {
            java_generator = Some((
                min.parse::<i32>().unwrap(),
                height.parse::<i32>().unwrap(),
                sea.parse::<i32>().unwrap(),
            ));
        }
        if let [
            "C",
            min_kind,
            min_value,
            max_kind,
            max_value,
            context,
            y,
            expected,
        ] = fields.as_slice()
        {
            let min_kind = min_kind.parse().unwrap();
            let min_value = min_value.parse().unwrap();
            let max_kind = max_kind.parse().unwrap();
            let max_value = max_value.parse().unwrap();
            let context: usize = context.parse().unwrap();
            let y = y.parse().unwrap();
            let expected: bool = expected.parse().unwrap();
            let predicate = predicate(min_kind, min_value, max_kind, max_value);
            assert!(!predicate.has_independent_identity());
            assert_eq!(
                predicate
                    .test(&mut World(Some(contexts[context])), [5, y, 9])
                    .unwrap(),
                expected,
                "case {count}"
            );
            count += 1;
        }
    }
    assert_eq!(count, 5184);
    assert_eq!(java_generator, Some((0, 128, 32)));
    let range = predicate(1, 0, 2, 0);
    let mut world = World(Some(contexts[1]));
    assert!(range.test(&mut world, [0, 127, 0]).unwrap());
    assert!(!range.test(&mut world, [0, 128, 0]).unwrap());
}
