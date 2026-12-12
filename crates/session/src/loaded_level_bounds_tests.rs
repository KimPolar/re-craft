//! Verify level-bound reads and writes against the actual 26.3 Level methods.
use super::*;
use native_world::loaded::{BLOCK_COUNT, Chunk, Section};

const BOUNDS: BuildBounds = BuildBounds {
    min_y: -64,
    max_y: 320,
};

fn session(world: World, origin: IVec3) -> LoadedSession {
    LoadedSession::new(
        world,
        origin,
        BOUNDS,
        PlayerState {
            position: glam::Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: crate::PlayerPose::Standing,
        },
    )
    .unwrap()
}

fn name_at(session: &LoadedSession, absolute: IVec3) -> Option<&str> {
    let relative = absolute - session.origin;
    match cell(
        &session.world,
        session.origin,
        session.bounds,
        relative,
        session.states[0],
    ) {
        Cell::Missing => None,
        Cell::State(id) => Some(&session.world.state(id).unwrap().name),
    }
}

fn fluid_at(session: &LoadedSession, absolute: IVec3) -> fluid::Cell {
    FluidView {
        world: &session.world,
        shapes: &session.shapes,
        fluids: &session.fluids,
        origin: session.origin,
        bounds: session.bounds,
        air: session.states[0],
    }
    .at(absolute - session.origin)
}

#[test]
fn outside_level_is_void_air_even_without_a_full_chunk() {
    let mut world = World::new("minecraft:overworld");
    for (x, status) in [(0, "minecraft:full"), (1, "minecraft:noise")] {
        let position = ChunkPos { x, z: 0 };
        world.chunks.insert(
            position,
            Arc::new(Chunk {
                position,
                status: Some(status.into()),
                block_light_correct: false,
                sections: BTreeMap::new(),
            }),
        );
    }
    let session = session(world, IVec3::new(-160, 20, 112));
    assert_ne!(
        session.world.block_state_id(void_air_state()),
        Some(session.states[0])
    );
    for x in [0, 16, 32] {
        assert_eq!(
            name_at(&session, IVec3::new(x, -65, 0)),
            Some("minecraft:void_air")
        );
        assert!(matches!(
            fluid_at(&session, IVec3::new(x, -65, 0)),
            fluid::Cell::Empty
        ));
        assert_eq!(
            name_at(&session, IVec3::new(x, 320, 0)),
            Some("minecraft:void_air")
        );
    }
    assert_eq!(
        name_at(&session, IVec3::new(0, -64, 0)),
        Some("minecraft:air")
    );
    assert_eq!(name_at(&session, IVec3::new(16, -64, 0)), None);
    assert_eq!(name_at(&session, IVec3::new(32, -64, 0)), None);
}

#[test]
fn out_of_bounds_writes_do_not_modify_even_a_loaded_chunk() {
    let outside = (crate::lava_fire::MAX_CHUNK_COORDINATE + 1) * 16;
    let position = ChunkPos {
        x: outside.div_euclid(16),
        z: 0,
    };
    let mut world = World::new("minecraft:overworld");
    let air = world.intern_state(state("minecraft:air", &[]));
    world.chunks.insert(
        position,
        Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: false,
            sections: BTreeMap::from([(
                0,
                Arc::new(Section {
                    blocks: Some(Box::new([air; BLOCK_COUNT])),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                }),
            )]),
        }),
    );
    let mut session = session(world, IVec3::ZERO);
    let stone = session.states[3];
    assert!(!session.set_with_notify(IVec3::new(outside, 0, 0), stone, false));
    assert_eq!(
        session.world.block(outside, 0, 0).unwrap().name,
        "minecraft:air"
    );
    assert_eq!(session.world.block_edits().count(), 0);
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft Java 26.3 and Java 25 JDK"]
fn level_bounds_match_java_without_loading_chunks() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{path::PathBuf, process::Command};

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let _verified = native_resources::packs::ResourceStack::open(&game)?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let temp = tempfile::tempdir()?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("libraries missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("LevelBoundsOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/LevelBoundsOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "level bounds oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("LevelBoundsOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "level bounds oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut rows = output.lines();
    assert_eq!(
        rows.next(),
        Some(format!("limit {}", crate::lava_fire::MAX_CHUNK_COORDINATE).as_str())
    );
    let mut checked = 0;
    let mut session = session(World::new("minecraft:overworld"), IVec3::ZERO);
    for row in rows {
        let fields: Vec<_> = row.split_whitespace().collect();
        ensure!(fields.len() == 6, "unexpected oracle row: {row}");
        let position = IVec3::new(fields[0].parse()?, fields[1].parse()?, fields[2].parse()?);
        match fields[3] {
            "void" => {
                assert_eq!(
                    name_at(&session, position),
                    Some("minecraft:void_air"),
                    "{row}"
                );
                assert_eq!(fields[4], "empty", "{row}");
                assert!(
                    matches!(fluid_at(&session, position), fluid::Cell::Empty),
                    "{row}"
                );
                assert_eq!(fields[5], "true", "{row}");
                let stone = session.states[3];
                assert!(!session.set_with_notify(position, stone, false), "{row}");
            }
            "missing" => {
                assert_eq!(name_at(&session, position), None, "{row}");
                assert_eq!(fields[4], "missing", "{row}");
                assert!(
                    matches!(fluid_at(&session, position), fluid::Cell::Missing),
                    "{row}"
                );
                assert_eq!(fields[5], "false", "{row}");
            }
            _ => anyhow::bail!("unexpected block result: {row}"),
        }
        checked += 1;
    }
    assert_eq!(checked, 55);
    Ok(())
}
