use std::{collections::BTreeMap, path::PathBuf, process::Command};

use native_resources::{
    packs::ResourceStack,
    structure_transform::{Mirror, Rotation},
};
use serde_json::{Value, json};

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java chorus registry oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn parse_properties(raw: &str) -> BTreeMap<String, String> {
    if raw == "-" {
        return BTreeMap::new();
    }
    raw.split(';')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap();
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn chorus_and_gateway_registry_matches_java_states() {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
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
    let source = temp.path().join("ChorusRegistryOracle.java");
    std::fs::write(&source, include_str!("java/ChorusRegistryOracle.java")).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source));
    let output = run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg("ChorusRegistryOracle"));
    let registry = ResourceStack::open(&game)
        .unwrap()
        .vanilla_generated_block_registry()
        .unwrap();
    let mut defaults = 0;
    let mut states = 0;
    let mut transforms = 0;
    for line in output.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if let ["T", id, mirror, rotation, input, expected] = fields.as_slice() {
            let mirror = match *mirror {
                "0" => Mirror::None,
                "1" => Mirror::LeftRight,
                "2" => Mirror::FrontBack,
                _ => panic!("unknown mirror: {mirror}"),
            };
            let rotation = match *rotation {
                "0" => Rotation::None,
                "1" => Rotation::Clockwise90,
                "2" => Rotation::Clockwise180,
                "3" => Rotation::Counterclockwise90,
                _ => panic!("unknown rotation: {rotation}"),
            };
            let actual = registry
                .transform_template_state(id, &parse_properties(input), mirror, rotation)
                .unwrap_or_else(|error| panic!("{line}: {error:#}"));
            assert_eq!(actual, parse_properties(expected), "{line}");
            transforms += 1;
            continue;
        }
        let [kind @ ("D" | "S"), id, raw, entity] = fields.as_slice() else {
            continue;
        };
        let properties = parse_properties(raw);
        assert_eq!(
            registry.has_block_entity(id),
            Some(entity.parse().unwrap()),
            "{id}"
        );
        if *kind == "D" {
            defaults += 1;
            assert_eq!(registry.default_properties(id), Some(properties));
        } else {
            states += 1;
            assert!(
                registry.is_canonical_state(id, &properties),
                "{id} {properties:?}"
            );
            let resolved = registry
                .resolve(&json!({"id":id,"properties":properties}))
                .unwrap();
            assert_eq!(resolved, ((*id).to_owned(), properties));
        }
    }
    assert_eq!((defaults, states, transforms), (3, 71, 852));
    let mut bad = registry
        .default_properties("minecraft:chorus_plant")
        .unwrap();
    bad.remove("up");
    assert!(!registry.is_canonical_state("minecraft:chorus_plant", &bad));
    assert!(
        registry
            .transform_template_state(
                "minecraft:chorus_plant",
                &bad,
                Mirror::FrontBack,
                Rotation::Clockwise90,
            )
            .is_err()
    );
    assert!(!registry.is_canonical_state(
        "minecraft:chorus_flower",
        &BTreeMap::from([("age".into(), "6".into())])
    ));
}
