//! Compare independent vanilla and native terrain through one FEATURES step.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use native_persistence::nbt::{JavaString, Tag};
use native_session::worldgen::{CarvedTerrainWorld, schedule::GenerationStage};
use native_world::loaded::{BlockState, ChunkPos, World};
use serde_json::Value;

use super::{FreshGenerationSettings, prepare};

#[derive(Clone, Copy)]
struct Dimension {
    native: &'static str,
    java: &'static str,
    min_y: i32,
    height: i32,
}

const OVERWORLD: Dimension = Dimension {
    native: "minecraft:overworld",
    java: "overworld",
    min_y: -64,
    height: 384,
};

const NETHER: Dimension = Dimension {
    native: "minecraft:the_nether",
    java: "nether",
    min_y: 0,
    height: 256,
};
const END: Dimension = Dimension {
    native: "minecraft:the_end",
    java: "end",
    min_y: 0,
    height: 256,
};

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_crimson_forest_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (42, ChunkPos { x: 0, z: 0 }),
        (0, ChunkPos { x: 2, z: 2 }),
        (-1, ChunkPos { x: 0, z: 0 }),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            NETHER,
            seed,
            center,
            Some("minecraft:crimson_stem"),
            None,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_warped_forest_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    compare(
        &game,
        &java,
        temp.path(),
        &classpath,
        NETHER,
        0,
        ChunkPos { x: 16, z: 15 },
        Some("minecraft:warped_stem"),
        None,
    )
    .map(|_| ())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_soul_valley_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center, expected) in [
        (0, ChunkPos { x: -5, z: 4 }, None),
        (0, ChunkPos { x: -9, z: 1 }, Some("minecraft:basalt")),
        (-1, ChunkPos { x: -8, z: -8 }, None),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            NETHER,
            seed,
            center,
            expected,
            None,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_basalt_deltas_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (0, ChunkPos { x: -40, z: 32 }),
        (42, ChunkPos { x: -40, z: -16 }),
        (-1, ChunkPos { x: -25, z: 28 }),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            NETHER,
            seed,
            center,
            Some("minecraft:basalt"),
            Some(("minecraft:basalt_deltas", 64)),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_small_end_island_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (0, ChunkPos { x: 65, z: -65 }),
        (-1, ChunkPos { x: 65, z: -94 }),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            center,
            Some("minecraft:end_stone"),
            Some(("minecraft:small_end_islands", 64)),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_end_platform_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for seed in [0, 42] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            ChunkPos { x: 6, z: 0 },
            Some("minecraft:obsidian"),
            Some(("minecraft:the_end", 64)),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_end_gateway_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (0, ChunkPos { x: 238, z: -169 }),
        (42, ChunkPos { x: 151, z: -213 }),
        (-1, ChunkPos { x: 66, z: -146 }),
    ] {
        compare_with_block_entities(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            center,
            Some("minecraft:end_gateway"),
            Some(("minecraft:end_highlands", 64)),
            true,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_end_gateway_neighbor_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (0, ChunkPos { x: 238, z: -169 }),
        (42, ChunkPos { x: 151, z: -213 }),
        (-1, ChunkPos { x: 66, z: -146 }),
    ] {
        compare_neighbors(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            center,
            Some(("minecraft:end_highlands", 64)),
            true,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_end_highlands_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (0, ChunkPos { x: 78, z: -80 }),
        (42, ChunkPos { x: 70, z: -80 }),
        (-1, ChunkPos { x: 66, z: -77 }),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            center,
            Some("minecraft:chorus_plant"),
            Some(("minecraft:end_highlands", 64)),
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_end_spike_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for seed in [0, 42, -1, 2] {
        let count = compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            END,
            seed,
            ChunkPos { x: 2, z: 0 },
            Some(if seed == 2 {
                "minecraft:iron_bars"
            } else {
                "minecraft:obsidian"
            }),
            Some(("minecraft:the_end", 64)),
        )?;
        ensure!(
            count == 1,
            "expected one End crystal for seed {seed}, found {count}"
        );
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<String> {
    let output = command.output().context("start Java oracle")?;
    ensure!(
        output.status.success(),
        "Java oracle failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout[output.stdout.len().saturating_sub(8000)..])
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn key(state: &BlockState) -> String {
    let mut key = format!("{}|", state.name);
    for (name, value) in &state.properties {
        key.push_str(&format!("{name}={value};"));
    }
    key
}

fn compare_generated_entity(actual: &Tag, expected: &Tag) -> Result<()> {
    let (Tag::Compound(actual), Tag::Compound(expected)) = (actual, expected) else {
        anyhow::bail!("generated entity is not a compound");
    };
    let uuid = actual
        .iter()
        .find(|(name, _)| name.matches("UUID"))
        .context("generated entity UUID is missing")?;
    let Tag::IntArray(uuid) = &uuid.1 else {
        anyhow::bail!("generated entity UUID is invalid");
    };
    ensure!(
        uuid.len() == 4
            && (uuid[1] as u32) & 0x0000_f000 == 0x0000_4000
            && (uuid[2] as u32) & 0xc000_0000 == 0x8000_0000,
        "generated entity UUID is not version 4"
    );
    ensure!(
        actual.len() == expected.len() + 1,
        "generated entity field count differs"
    );
    for (name, expected) in expected {
        let actual = &actual
            .iter()
            .find(|(key, _)| key == name)
            .with_context(|| {
                format!(
                    "generated entity field {} is missing",
                    name.to_string_lossy()
                )
            })?
            .1;
        ensure!(
            actual.exact_eq(expected),
            "generated entity field {} differs: {actual:?} versus {expected:?}",
            name.to_string_lossy()
        );
    }
    Ok(())
}

fn compare_generated_block_entity(actual: &Tag, expected: &Tag) -> Result<()> {
    let (Tag::Compound(actual), Tag::Compound(expected)) = (actual, expected) else {
        anyhow::bail!("generated block entity is not a compound");
    };
    ensure!(
        actual.len() == expected.len(),
        "block entity field count differs"
    );
    for (name, expected) in expected {
        let actual = &actual
            .iter()
            .find(|(key, _)| key == name)
            .with_context(|| {
                format!("block entity field {} is missing", name.to_string_lossy())
            })?
            .1;
        ensure!(
            actual.exact_eq(expected),
            "block entity field {} differs: {actual:?} versus {expected:?}",
            name.to_string_lossy()
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_terrain_and_single_decoration_match_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (42, ChunkPos { x: 0, z: 0 }),
        (-1, ChunkPos { x: 20, z: 19 }),
        (0, ChunkPos { x: -3, z: 0 }),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            OVERWORLD,
            seed,
            center,
            None,
            None,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_neighbor_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center) in [
        (42, ChunkPos { x: 0, z: 0 }),
        (0, ChunkPos { x: -3, z: 0 }),
        (-1, ChunkPos { x: 20, z: 19 }),
    ] {
        compare_neighbors(
            &game,
            &java,
            temp.path(),
            &classpath,
            OVERWORLD,
            seed,
            center,
            None,
            false,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_basalt_deltas_neighbor_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    compare_neighbors(
        &game,
        &java,
        temp.path(),
        &classpath,
        NETHER,
        0,
        ChunkPos { x: -40, z: 32 },
        Some(("minecraft:basalt_deltas", 64)),
        false,
    )
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_nether_decoration_matches_java() -> Result<()> {
    let (game, java, temp, classpath) = prepare_java()?;
    for (seed, center, expected) in [
        (42, ChunkPos { x: -64, z: -64 }, Some("minecraft:fire")),
        (
            42,
            ChunkPos { x: -60, z: -64 },
            Some("minecraft:glowstone"),
        ),
        (
            0,
            ChunkPos { x: -20, z: -64 },
            Some("minecraft:glowstone"),
        ),
        (-1, ChunkPos { x: -64, z: -64 }, None),
    ] {
        compare(
            &game,
            &java,
            temp.path(),
            &classpath,
            NETHER,
            seed,
            center,
            expected,
            None,
        )?;
    }
    Ok(())
}

fn compare_neighbors(
    game: &Path,
    java: &Path,
    temp: &Path,
    classpath: &OsStr,
    dimension: Dimension,
    seed: i64,
    center: ChunkPos,
    expected_biome: Option<(&str, i32)>,
    check_block_entities: bool,
) -> Result<()> {
    let (mut batch, mut resources, mut classify, mut resolve) = prepare(FreshGenerationSettings {
        minecraft_dir: game.to_path_buf(),
        preset: "minecraft:normal".into(),
        dimension: dimension.native.into(),
        seed,
        bonus_chest: false,
        structures_enabled: false,
        data_packs: None,
    })?
    .into_worker_inputs();
    let block_registry = if check_block_entities {
        Some(resources.vanilla_generated_block_registry()?)
    } else {
        None
    };
    ensure!(
        batch.build_bounds()? == (dimension.min_y, dimension.min_y + dimension.height),
        "dimension bounds differ"
    );
    let mut targets = BTreeSet::new();
    for dz in -1..=1 {
        for dx in -1..=1 {
            let pos = ChunkPos {
                x: center.x + dx,
                z: center.z + dz,
            };
            targets.insert(pos);
            batch.request_features(pos)?;
        }
    }
    let mut feature_order = Vec::new();
    let mut biome_order = Vec::new();
    let edge = ChunkPos {
        x: center.x + 2,
        z: center.z,
    };
    let mut edge_before = None;
    while !batch.is_complete() {
        let (pos, stage) = batch
            .step(&mut resources, &mut classify, &mut resolve)?
            .context("neighbor feature generation stopped early")?;
        if stage == GenerationStage::Features {
            feature_order.push(pos);
        }
        if stage == GenerationStage::Biomes {
            biome_order.push(pos);
        }
        if stage == GenerationStage::Terrain && pos == edge {
            edge_before = batch.snapshot();
        }
    }
    ensure!(
        feature_order.len() == 9
            && feature_order.iter().copied().collect::<BTreeSet<_>>() == targets,
        "unexpected neighbor feature order"
    );
    ensure!(biome_order.len() == 49, "unexpected neighbor biome order");
    let after = batch.snapshot().context("decorated snapshot missing")?;
    if let Some((biome, y)) = expected_biome {
        let actual = after.biome(center.x * 16 + 8, y, center.z * 16 + 8);
        ensure!(
            actual == Some(biome),
            "center biome at Y={y} was {actual:?}, expected {biome}"
        );
    }
    let (_, _, terrain, _) = batch.into_parts()?;
    let terrain = terrain.context("generated terrain missing")?;

    // Only the pass order is shared. Java independently generates all 25
    // terrain chunks, biome palettes and decoration inputs.
    let java_output = run_java(
        java,
        temp,
        classpath,
        dimension,
        seed,
        center,
        &biome_order,
        &feature_order,
    )
    .with_context(|| format!("Java neighbor decoration seed {seed} chunk {center:?}"))?;
    compare_baseline_chunk(
        &java_output,
        edge,
        edge_before.as_deref().context("edge terrain missing")?,
        dimension,
    )?;
    compare_output(
        &java_output,
        center,
        2,
        None,
        &after,
        &terrain,
        dimension,
        block_registry.as_ref(),
    )?;
    eprintln!(
        "seed {seed} chunk {center:?}: compared 25 independently generated chunks after 9 feature passes in order {feature_order:?}"
    );
    Ok(())
}

fn compare_baseline_chunk(
    output: &str,
    pos: ChunkPos,
    world: &World,
    dimension: Dimension,
) -> Result<()> {
    let mut palette = Vec::new();
    let mut rows = BTreeSet::new();
    let mut in_result = false;
    let mut differences = Vec::new();
    let mut mismatch_count = 0usize;
    for line in output.lines() {
        if line == "RESULT_BEGIN" {
            in_result = true;
            continue;
        }
        if line == "RESULT_END" {
            break;
        }
        if !in_result {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("L") => {
                let index: usize = parts.next().context("baseline palette index")?.parse()?;
                ensure!(index == palette.len(), "baseline palette order differs");
                palette.push(parts.next().context("baseline palette state")?.to_owned());
            }
            Some("P") => {
                if parts.next() != Some("before") {
                    continue;
                }
                let cx: i32 = parts.next().context("baseline chunk x")?.parse()?;
                let cz: i32 = parts.next().context("baseline chunk z")?.parse()?;
                if (cx, cz) != (pos.x, pos.z) {
                    continue;
                }
                let x: i32 = parts.next().context("baseline x")?.parse()?;
                let z: i32 = parts.next().context("baseline z")?.parse()?;
                ensure!(
                    (0..16).contains(&x) && (0..16).contains(&z) && rows.insert((x, z)),
                    "invalid baseline column"
                );
                let indices = parts.next().context("baseline states")?;
                let mut count = 0;
                for (offset, index) in indices.split(',').enumerate() {
                    ensure!(
                        offset < usize::try_from(dimension.height)?,
                        "oversized baseline column"
                    );
                    let expected = palette
                        .get(index.parse::<usize>()?)
                        .context("baseline palette missing")?;
                    let y = dimension.min_y + i32::try_from(offset)?;
                    let actual = world
                        .block(cx * 16 + x, y, cz * 16 + z)
                        .context("baseline block missing")?;
                    let actual = key(actual);
                    if &actual != expected {
                        mismatch_count += 1;
                        if differences.len() < 10 {
                            differences.push(format!(
                                "({},{y},{}) native={actual} java={expected}",
                                cx * 16 + x,
                                cz * 16 + z
                            ));
                        }
                    }
                    count += 1;
                }
                ensure!(
                    count == usize::try_from(dimension.height)?,
                    "incomplete baseline column"
                );
            }
            _ => {}
        }
    }
    ensure!(rows.len() == 256, "baseline chunk was incomplete");
    ensure!(
        mismatch_count == 0,
        "baseline differs at {mismatch_count} blocks: {}",
        differences.join(", ")
    );
    Ok(())
}

fn prepare_java() -> Result<(PathBuf, PathBuf, tempfile::TempDir, OsString)> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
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
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"]
        .as_array()
        .context("missing libraries")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("IndependentDecorationOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/IndependentDecorationOracle.java"),
    )?;
    run(Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source))?;

    Ok((game, java, temp, classpath))
}

fn compare(
    game: &Path,
    java: &Path,
    temp: &Path,
    classpath: &OsStr,
    dimension: Dimension,
    seed: i64,
    center: ChunkPos,
    expected: Option<&str>,
    expected_biome: Option<(&str, i32)>,
) -> Result<usize> {
    compare_with_block_entities(
        game, java, temp, classpath, dimension, seed, center, expected, expected_biome, false,
    )
}

fn compare_with_block_entities(
    game: &Path,
    java: &Path,
    temp: &Path,
    classpath: &OsStr,
    dimension: Dimension,
    seed: i64,
    center: ChunkPos,
    expected: Option<&str>,
    expected_biome: Option<(&str, i32)>,
    check_block_entities: bool,
) -> Result<usize> {
    let (mut batch, mut resources, mut classify, mut resolve) = prepare(FreshGenerationSettings {
        minecraft_dir: game.to_path_buf(),
        preset: "minecraft:normal".into(),
        dimension: dimension.native.into(),
        seed,
        bonus_chest: false,
        structures_enabled: false,
        data_packs: None,
    })?
    .into_worker_inputs();
    let block_registry = if check_block_entities {
        Some(resources.vanilla_generated_block_registry()?)
    } else {
        None
    };
    ensure!(
        batch.build_bounds()? == (dimension.min_y, dimension.min_y + dimension.height),
        "dimension bounds differ"
    );
    batch.request_features(center)?;
    let mut biome_order = Vec::new();
    while batch.schedule().next_ready() != Some((center, GenerationStage::Features)) {
        let (pos, stage) = batch
            .step(&mut resources, &mut classify, &mut resolve)?
            .context("features did not become ready")?;
        if stage == GenerationStage::Biomes {
            biome_order.push(pos);
        }
    }
    ensure!(biome_order.len() == 25, "unexpected biome generation order");
    let before = batch.snapshot().context("terrain snapshot missing")?;
    ensure!(
        batch.step(&mut resources, &mut classify, &mut resolve)?
            == Some((center, GenerationStage::Features)),
        "unexpected feature stage"
    );
    let after = batch.snapshot().context("decorated snapshot missing")?;
    ensure!(batch.is_complete(), "more generation work remains");
    if let Some((biome, y)) = expected_biome {
        let actual = after.biome(center.x * 16 + 8, y, center.z * 16 + 8);
        ensure!(
            actual == Some(biome),
            "center biome at Y={y} was {actual:?}, expected {biome}"
        );
    }
    let (_, _, terrain, _) = batch.into_parts()?;
    let terrain = terrain.context("generated terrain missing")?;
    let java_output = run_java(
        java,
        temp,
        classpath,
        dimension,
        seed,
        center,
        &biome_order,
        &[center],
    )
    .with_context(|| format!("Java seed {seed} chunk {center:?}"))?;
    compare_output(
        &java_output,
        center,
        1,
        Some(&before),
        &after,
        &terrain,
        dimension,
        block_registry.as_ref(),
    )?;
    let mut changed = 0usize;
    let mut expected_found = expected.is_none();
    for z in (center.z - 1) * 16..(center.z + 2) * 16 {
        for x in (center.x - 1) * 16..(center.x + 2) * 16 {
            for y in dimension.min_y..dimension.min_y + dimension.height {
                let block = after.block(x, y, z);
                let block_changed = before.block(x, y, z) != block;
                changed += usize::from(block_changed);
                if !expected_found {
                    expected_found = block_changed
                        && block.is_some_and(|block| Some(block.name.as_str()) == expected);
                }
            }
        }
    }
    ensure!(changed > 0, "features made no changes");
    ensure!(
        expected_found,
        "expected feature block {expected:?} was not generated"
    );
    eprintln!(
        "{} seed {seed} chunk {center:?}: compared 9 chunks before and after one feature pass; changed {changed} blocks",
        dimension.native
    );
    Ok(terrain.recorded_generated_entities(center)?.len())
}

fn run_java(
    java: &Path,
    temp: &Path,
    classpath: &OsStr,
    dimension: Dimension,
    seed: i64,
    center: ChunkPos,
    biomes: &[ChunkPos],
    features: &[ChunkPos],
) -> Result<String> {
    let mut command = Command::new(java.join("java.exe"));
    command
        .arg("-Xmx2g")
        .arg("-classpath")
        .arg(classpath)
        .arg("IndependentDecorationOracle")
        .arg(temp)
        .arg(dimension.java)
        .arg(seed.to_string())
        .arg(center.x.to_string())
        .arg(center.z.to_string())
        .arg(biomes.len().to_string());
    for pos in biomes {
        command.arg(pos.x.to_string()).arg(pos.z.to_string());
    }
    command.arg(features.len().to_string());
    for pos in features {
        command.arg(pos.x.to_string()).arg(pos.z.to_string());
    }
    run(&mut command)
}

fn compare_output(
    java_output: &str,
    center: ChunkPos,
    radius: i32,
    before: Option<&World>,
    after: &World,
    terrain: &CarvedTerrainWorld,
    dimension: Dimension,
    block_registry: Option<&native_resources::block_registry::GeneratedBlockRegistry>,
) -> Result<()> {
    let mut postprocessing = BTreeMap::new();
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            let pos = ChunkPos {
                x: center.x + dx,
                z: center.z + dz,
            };
            if before.is_some() {
                postprocessing.insert(
                    (0, pos),
                    terrain
                        .carver_postprocessing(pos)
                        .context("carver history missing")?
                        .sections()
                        .to_vec(),
                );
            }
            postprocessing.insert(
                (1, pos),
                terrain
                    .postprocessing_marks_to_date(pos)
                    .context("feature history missing")?
                    .sections()
                    .to_vec(),
            );
        }
    }

    let mut palette = Vec::<String>::new();
    let mut cached = BTreeMap::<BlockState, String>::new();
    let mut rows = BTreeSet::new();
    let mut biome_rows = BTreeSet::new();
    let mut mark_rows = BTreeSet::new();
    let mut ticks = BTreeMap::<(usize, ChunkPos, bool), Vec<(String, [i32; 3], i32, i32)>>::new();
    let mut entities = BTreeMap::<(usize, ChunkPos), Vec<Tag>>::new();
    let mut block_entities = BTreeMap::<(usize, ChunkPos), Vec<Tag>>::new();
    let mut mismatches = [0usize; 2];
    let mut examples = Vec::new();
    let mut in_result = false;
    let mut ended = false;
    for line in java_output.lines() {
        if line == "RESULT_BEGIN" {
            ensure!(!in_result && !ended, "duplicate oracle result");
            in_result = true;
            continue;
        }
        if line == "RESULT_END" {
            ensure!(in_result, "missing result start");
            in_result = false;
            ended = true;
            continue;
        }
        if !in_result {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("L") => {
                let index: usize = parts.next().context("palette index")?.parse()?;
                ensure!(index == palette.len(), "non-contiguous Java palette");
                palette.push(parts.next().context("palette state")?.to_owned());
                ensure!(parts.next().is_none(), "invalid Java palette");
            }
            Some("P") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid oracle phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let cx: i32 = parts.next().context("chunk x")?.parse()?;
                let cz: i32 = parts.next().context("chunk z")?.parse()?;
                let x: i32 = parts.next().context("column x")?.parse()?;
                let z: i32 = parts.next().context("column z")?.parse()?;
                ensure!(
                    (center.x - radius..=center.x + radius).contains(&cx)
                        && (center.z - radius..=center.z + radius).contains(&cz)
                        && (0..16).contains(&x)
                        && (0..16).contains(&z)
                        && rows.insert((phase, cx, cz, x, z)),
                    "invalid or duplicate oracle column"
                );
                let indices = parts.next().context("column states")?;
                ensure!(parts.next().is_none(), "invalid oracle column");
                let world = if phase == 0 {
                    before.context("missing before world")?
                } else {
                    after
                };
                let mut count = 0;
                for (offset, index) in indices.split(',').enumerate() {
                    ensure!(
                        offset < usize::try_from(dimension.height)?,
                        "oversized oracle column"
                    );
                    let expected = palette
                        .get(index.parse::<usize>()?)
                        .context("unknown palette state")?;
                    let y = dimension.min_y + i32::try_from(offset)?;
                    let actual = world
                        .block(cx * 16 + x, y, cz * 16 + z)
                        .context("native block missing")?;
                    if !cached.contains_key(actual) {
                        cached.insert(actual.clone(), key(actual));
                    }
                    let actual = &cached[actual];
                    if actual != expected {
                        mismatches[phase] += 1;
                        if examples.len() < 20 {
                            examples.push(format!(
                                "{phase} ({},{y},{}) native={actual} java={expected}",
                                cx * 16 + x,
                                cz * 16 + z
                            ));
                        }
                    }
                    count += 1;
                }
                ensure!(
                    count == usize::try_from(dimension.height)?,
                    "incomplete oracle column"
                );
            }
            Some("Q") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid biome phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let cx: i32 = parts.next().context("biome chunk x")?.parse()?;
                let cz: i32 = parts.next().context("biome chunk z")?.parse()?;
                let x: i32 = parts.next().context("biome x")?.parse()?;
                let z: i32 = parts.next().context("biome z")?.parse()?;
                ensure!(
                    (center.x - radius..=center.x + radius).contains(&cx)
                        && (center.z - radius..=center.z + radius).contains(&cz)
                        && (0..4).contains(&x)
                        && (0..4).contains(&z)
                        && biome_rows.insert((phase, cx, cz, x, z)),
                    "invalid biome column"
                );
                let values = parts.next().context("biome states")?;
                ensure!(parts.next().is_none(), "invalid biome column");
                let world = if phase == 0 {
                    before.context("missing before world")?
                } else {
                    after
                };
                let mut count = 0;
                for (offset, expected) in values.split(',').enumerate() {
                    ensure!(
                        offset < usize::try_from(dimension.height / 4)?,
                        "oversized biome column"
                    );
                    let y = dimension.min_y + i32::try_from(offset)? * 4;
                    let actual = world
                        .biome(cx * 16 + x * 4, y, cz * 16 + z * 4)
                        .context("native biome missing")?;
                    ensure!(
                        actual == expected,
                        "biome differs at ({},{y},{}): native={actual} java={expected}",
                        cx * 16 + x * 4,
                        cz * 16 + z * 4
                    );
                    count += 1;
                }
                ensure!(
                    count == usize::try_from(dimension.height / 4)?,
                    "incomplete biome column"
                );
            }
            Some("M") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid mark phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let pos = ChunkPos {
                    x: parts.next().context("mark chunk x")?.parse()?,
                    z: parts.next().context("mark chunk z")?.parse()?,
                };
                let section: usize = parts.next().context("mark section")?.parse()?;
                ensure!(
                    mark_rows.insert((phase, pos, section)),
                    "duplicate mark section"
                );
                let actual = postprocessing
                    .get(&(phase, pos))
                    .context("unexpected mark chunk")?
                    .get(section)
                    .context("unexpected mark section")?;
                let expected = parts
                    .map(str::parse::<i16>)
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                ensure!(
                    *actual == expected,
                    "postprocessing differs in phase {phase} chunk {pos:?} section {section}: native={actual:?}, java={expected:?}"
                );
            }
            Some("T") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid tick phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let pos = ChunkPos {
                    x: parts.next().context("tick chunk x")?.parse()?,
                    z: parts.next().context("tick chunk z")?.parse()?,
                };
                let fluid = match parts.next() {
                    Some("B") => false,
                    Some("F") => true,
                    _ => anyhow::bail!("invalid tick type"),
                };
                ensure!(
                    postprocessing.contains_key(&(phase, pos)),
                    "unexpected tick chunk"
                );
                let id = parts.next().context("tick id")?.to_owned();
                let x = parts.next().context("tick x")?.parse()?;
                let y = parts.next().context("tick y")?.parse()?;
                let z = parts.next().context("tick z")?.parse()?;
                let delay = parts.next().context("tick delay")?.parse()?;
                let priority = parts.next().context("tick priority")?.parse()?;
                ensure!(parts.next().is_none(), "invalid tick");
                ticks.entry((phase, pos, fluid)).or_default().push((
                    id,
                    [x, y, z],
                    delay,
                    priority,
                ));
            }
            Some("E") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid entity phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let pos = ChunkPos {
                    x: parts.next().context("entity chunk x")?.parse()?,
                    z: parts.next().context("entity chunk z")?.parse()?,
                };
                ensure!(
                    postprocessing.contains_key(&(phase, pos)),
                    "unexpected entity chunk"
                );
                let value = parts.next().context("entity NBT")?;
                ensure!(parts.next().is_none(), "invalid entity NBT");
                let value = native_persistence::snbt::parse_compound(&JavaString::from(value))?;
                entities.entry((phase, pos)).or_default().push(value);
            }
            Some("G") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid block entity phase"),
                };
                if phase == 0 && before.is_none() {
                    continue;
                }
                let pos = ChunkPos {
                    x: parts.next().context("block entity chunk x")?.parse()?,
                    z: parts.next().context("block entity chunk z")?.parse()?,
                };
                ensure!(
                    postprocessing.contains_key(&(phase, pos)),
                    "unexpected block entity chunk"
                );
                let value = parts.next().context("block entity NBT")?;
                ensure!(parts.next().is_none(), "invalid block entity NBT");
                let value = native_persistence::snbt::parse_compound(&JavaString::from(value))?;
                block_entities.entry((phase, pos)).or_default().push(value);
            }
            _ => anyhow::bail!("unexpected oracle result: {line}"),
        }
    }
    let width = usize::try_from(radius * 2 + 1)?;
    let phases = if before.is_some() { 2 } else { 1 };
    let chunks = width * width;
    ensure!(
        ended
            && !in_result
            && rows.len() == phases * chunks * 256
            && biome_rows.len() == phases * chunks * 16
            && mark_rows.len() == phases * chunks * usize::try_from(dimension.height / 16)?,
        "incomplete oracle result"
    );
    ensure!(
        mismatches == [0, 0],
        "terrain differences {mismatches:?}: {}",
        examples.join(", ")
    );
    let mut compared_block_entities = 0;
    for phase in 0..2 {
        let world = if phase == 0 {
            let Some(world) = before else { continue };
            world
        } else {
            after
        };
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let pos = ChunkPos {
                    x: center.x + dx,
                    z: center.z + dz,
                };
                let blocks = world
                    .saved_block_ticks
                    .get(&pos)
                    .into_iter()
                    .flatten()
                    .map(|tick| (tick.block.clone(), tick.position, tick.delay, tick.priority))
                    .collect::<Vec<_>>();
                let fluids = world
                    .saved_fluid_ticks
                    .get(&pos)
                    .into_iter()
                    .flatten()
                    .map(|tick| (tick.fluid.clone(), tick.position, tick.delay, tick.priority))
                    .collect::<Vec<_>>();
                ensure!(
                    ticks.remove(&(phase, pos, false)).unwrap_or_default() == blocks,
                    "block ticks differ in phase {phase} chunk {pos:?}"
                );
                ensure!(
                    ticks.remove(&(phase, pos, true)).unwrap_or_default() == fluids,
                    "fluid ticks differ in phase {phase} chunk {pos:?}"
                );
                let expected = entities.remove(&(phase, pos)).unwrap_or_default();
                if phase == 0 {
                    ensure!(expected.is_empty(), "unexpected terrain-stage entities");
                } else {
                    let actual = terrain.recorded_generated_entities(pos)?;
                    ensure!(
                        actual.len() == expected.len(),
                        "entity count differs in chunk {pos:?}"
                    );
                    for (actual, expected) in actual.iter().zip(&expected) {
                        compare_generated_entity(actual, expected)?;
                    }
                }
                let expected = block_entities.remove(&(phase, pos)).unwrap_or_default();
                if phase == 0 {
                    ensure!(expected.is_empty(), "unexpected terrain-stage block entities");
                } else if let Some(registry) = block_registry {
                    let Tag::List { values, .. } = terrain.generated_block_entity_data(pos, registry)?
                    else {
                        anyhow::bail!("generated block entity data is not a list");
                    };
                    ensure!(
                        values.len() == expected.len(),
                        "block entity count differs in {pos:?}"
                    );
                    for (actual, expected) in values.iter().zip(&expected) {
                        compare_generated_block_entity(actual, expected)?;
                        compared_block_entities += 1;
                    }
                } else {
                    ensure!(expected.is_empty(), "uncompared Java block entities in {pos:?}");
                }
            }
        }
    }
    ensure!(ticks.is_empty(), "extra ticks");
    ensure!(entities.is_empty(), "extra entities");
    ensure!(block_entities.is_empty(), "extra block entities");
    ensure!(
        block_registry.is_none() || compared_block_entities > 0,
        "no block entity was compared"
    );
    Ok(())
}
