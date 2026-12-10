use super::*;
use std::{path::PathBuf, process::Command};

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "Java fungus oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn java_output(class: &str, source: &str) -> String {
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
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let cp = std::env::join_paths(paths).unwrap();
    let source_path = temp.path().join(format!("{class}.java"));
    std::fs::write(&source_path, source).unwrap();
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(source_path));
    run(Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(&cp)
        .arg(class))
}

fn parse_state(value: &str) -> BlockState {
    let (name, properties) = value.split_once('|').unwrap();
    BlockState {
        name: name.into(),
        properties: properties
            .split(';')
            .filter(|v| !v.is_empty())
            .map(|value| {
                let (name, value) = value.split_once('=').unwrap();
                (name.into(), value.into())
            })
            .collect(),
    }
}

fn key(state: &BlockState) -> String {
    let mut result = format!("{}|", state.name);
    for (name, value) in &state.properties {
        result.push_str(&format!("{name}={value};"));
    }
    result
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn fungus_block_states_match_java_effects() {
    let output = java_output(
        "HugeFungusStatesOracle",
        include_str!("../../../tests/java/HugeFungusStatesOracle.java"),
    );
    let mut count = 0;
    for line in output.lines().filter(|line| line.starts_with("S ")) {
        let parts: Vec<_> = line.split_whitespace().collect();
        assert_eq!(parts.len(), 6, "{line}");
        let state = parse_state(parts[1]);
        let replaceable: bool = parts[2].parse().unwrap();
        let entity: bool = parts[3].parse().unwrap();
        let poi: bool = parts[4].parse().unwrap();
        let post: bool = parts[5].parse().unwrap();
        assert_eq!(
            fungus_known_replaceable(&state).unwrap(),
            replaceable,
            "{line}"
        );
        assert!(!entity && !poi, "{line}");
        assert_eq!(fungus_inert_destination(&state), !post, "{line}");
        count += 1;
    }
    assert_eq!(count, 120);
}

#[derive(Default)]
struct Case {
    planted: bool,
    restricted: bool,
    seed: i64,
    placed: bool,
    next: i64,
    destroyed: usize,
    blocks: BTreeMap<[i32; 3], String>,
    heights: BTreeMap<[i32; 2], [i32; 4]>,
}

#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn fungus_protochunk_matches_java_blocks_heights_and_rng() {
    let output = java_output(
        "HugeFungusChunkOracle",
        include_str!("../../../tests/java/HugeFungusChunkOracle.java"),
    );
    let mut cases = Vec::<Case>::new();
    for line in output.lines() {
        let parts: Vec<_> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["C", planted, restricted, seed, placed, next, destroyed] => cases.push(Case {
                planted: planted.parse().unwrap(),
                restricted: restricted.parse().unwrap(),
                seed: seed.parse().unwrap(),
                placed: placed.parse().unwrap(),
                next: next.parse().unwrap(),
                destroyed: destroyed.parse().unwrap(),
                ..Default::default()
            }),
            ["B", x, y, z, block] => {
                cases.last_mut().unwrap().blocks.insert(
                    [x.parse().unwrap(), y.parse().unwrap(), z.parse().unwrap()],
                    (*block).into(),
                );
            }
            ["H", x, z, a, b, c, d] => {
                cases.last_mut().unwrap().heights.insert(
                    [x.parse().unwrap(), z.parse().unwrap()],
                    [
                        a.parse().unwrap(),
                        b.parse().unwrap(),
                        c.parse().unwrap(),
                        d.parse().unwrap(),
                    ],
                );
            }
            _ => {}
        }
    }
    assert_eq!(cases.len(), 20);
    assert!(cases.iter().any(|case| case.planted && case.destroyed > 0));
    assert!(
        cases
            .iter()
            .flat_map(|case| case.blocks.values())
            .any(|block| block.contains("weeping_vines"))
    );
    assert!(
        cases
            .iter()
            .flat_map(|case| case.blocks.values())
            .any(|block| block.contains("shroomlight"))
    );
    for case in cases {
        let (mut terrain, tags, _, _) = tests::fixture();
        prepare_origin(&mut terrain, 15, "air");
        if case.planted {
            let world = Arc::make_mut(&mut terrain.world);
            let roots = world.intern_state(state("crimson_roots"));
            world.set_block_id(15, 9, 8, roots).unwrap();
        }
        let writable = if case.restricted {
            BTreeSet::from([ChunkPos { x: 0, z: 0 }])
        } else {
            terrain.snapshot().chunks.keys().copied().collect()
        };
        let motion = fungus_motion();
        let mut region = terrain.decoration_region(&tags, &motion, writable).unwrap();
        let mut random = DecorationRandom::new(case.seed);
        assert_eq!(
            region
                .place_placed(
                    &placed(case.planted),
                    &mut random,
                    [15, 8, 8],
                    0,
                    128,
                    &mut EmptyPlacement
                )
                .unwrap(),
            case.placed,
            "seed {} restricted {}",
            case.seed,
            case.restricted
        );
        assert_eq!(
            random.next_long(),
            case.next,
            "seed {} restricted {}",
            case.seed,
            case.restricted
        );
        let mut blocks = BTreeMap::new();
        for x in 8..=22 {
            for z in 1..=15 {
                for y in 8..16 {
                    let state = OreWorld::block(&mut region, [x, y, z]).unwrap();
                    if !is_air(&state) {
                        blocks.insert([x, y, z], key(&state));
                    }
                }
            }
        }
        assert_eq!(
            blocks, case.blocks,
            "seed {} restricted {}",
            case.seed, case.restricted
        );
        assert_eq!(case.heights.len(), 225);
        for ([x, z], expected) in case.heights {
            let actual = std::array::from_fn(|kind| region.final_height(kind, x, z).unwrap());
            assert_eq!(
                actual, expected,
                "height ({x},{z}), seed {} restricted {}",
                case.seed, case.restricted
            );
        }
        region.finish().unwrap();
    }
}
