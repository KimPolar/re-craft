//! Compare independent vanilla and native terrain through one FEATURES step.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use native_session::worldgen::schedule::GenerationStage;
use native_world::loaded::{BlockState, ChunkPos};
use serde_json::Value;

use super::{FreshGenerationSettings, prepare};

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

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and a Java 25 JDK"]
fn independent_terrain_and_single_decoration_match_java() -> Result<()> {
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

    for (seed, center) in [
        (42, ChunkPos { x: 0, z: 0 }),
        (-1, ChunkPos { x: 20, z: 19 }),
        (0, ChunkPos { x: -3, z: 0 }),
    ] {
        compare(&game, &java, temp.path(), &classpath, seed, center)?;
    }
    Ok(())
}

fn compare(
    game: &Path,
    java: &Path,
    temp: &Path,
    classpath: &OsStr,
    seed: i64,
    center: ChunkPos,
) -> Result<()> {
    let java_output = run(Command::new(java.join("java.exe"))
        .arg("-Xmx2g")
        .arg("-classpath")
        .arg(classpath)
        .arg("IndependentDecorationOracle")
        .arg(temp)
        .arg(seed.to_string())
        .arg(center.x.to_string())
        .arg(center.z.to_string()))
    .with_context(|| format!("Java seed {seed} chunk {center:?}"))?;

    let (mut batch, mut resources, mut classify, mut resolve) = prepare(FreshGenerationSettings {
        minecraft_dir: game.to_path_buf(),
        preset: "minecraft:normal".into(),
        dimension: "minecraft:overworld".into(),
        seed,
        bonus_chest: false,
        structures_enabled: false,
        data_packs: None,
    })?
    .into_worker_inputs();
    batch.request_features(center)?;
    while batch.schedule().next_ready() != Some((center, GenerationStage::Features)) {
        batch
            .step(&mut resources, &mut classify, &mut resolve)?
            .context("features did not become ready")?;
    }
    let before = batch.snapshot().context("terrain snapshot missing")?;
    ensure!(
        batch.step(&mut resources, &mut classify, &mut resolve)?
            == Some((center, GenerationStage::Features)),
        "unexpected feature stage"
    );
    let after = batch.snapshot().context("decorated snapshot missing")?;
    ensure!(batch.is_complete(), "more generation work remains");
    let (_, _, terrain, _) = batch.into_parts()?;
    let terrain = terrain.context("generated terrain missing")?;
    let mut postprocessing = BTreeMap::new();
    for dz in -1..=1 {
        for dx in -1..=1 {
            let pos = ChunkPos {
                x: center.x + dx,
                z: center.z + dz,
            };
            postprocessing.insert(
                (0, pos),
                terrain
                    .carver_postprocessing(pos)
                    .context("carver history missing")?
                    .sections()
                    .to_vec(),
            );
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
                let cx: i32 = parts.next().context("chunk x")?.parse()?;
                let cz: i32 = parts.next().context("chunk z")?.parse()?;
                let x: i32 = parts.next().context("column x")?.parse()?;
                let z: i32 = parts.next().context("column z")?.parse()?;
                ensure!(
                    (center.x - 1..=center.x + 1).contains(&cx)
                        && (center.z - 1..=center.z + 1).contains(&cz)
                        && (0..16).contains(&x)
                        && (0..16).contains(&z)
                        && rows.insert((phase, cx, cz, x, z)),
                    "invalid or duplicate oracle column"
                );
                let indices = parts.next().context("column states")?;
                ensure!(parts.next().is_none(), "invalid oracle column");
                let world = if phase == 0 { &before } else { &after };
                let mut count = 0;
                for (offset, index) in indices.split(',').enumerate() {
                    ensure!(offset < 384, "oversized oracle column");
                    let expected = palette
                        .get(index.parse::<usize>()?)
                        .context("unknown palette state")?;
                    let y = -64 + i32::try_from(offset)?;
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
                ensure!(count == 384, "incomplete oracle column");
            }
            Some("Q") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid biome phase"),
                };
                let cx: i32 = parts.next().context("biome chunk x")?.parse()?;
                let cz: i32 = parts.next().context("biome chunk z")?.parse()?;
                let x: i32 = parts.next().context("biome x")?.parse()?;
                let z: i32 = parts.next().context("biome z")?.parse()?;
                ensure!(
                    (center.x - 1..=center.x + 1).contains(&cx)
                        && (center.z - 1..=center.z + 1).contains(&cz)
                        && (0..4).contains(&x)
                        && (0..4).contains(&z)
                        && biome_rows.insert((phase, cx, cz, x, z)),
                    "invalid biome column"
                );
                let values = parts.next().context("biome states")?;
                ensure!(parts.next().is_none(), "invalid biome column");
                let world = if phase == 0 { &before } else { &after };
                let mut count = 0;
                for (offset, expected) in values.split(',').enumerate() {
                    ensure!(offset < 96, "oversized biome column");
                    let y = -64 + i32::try_from(offset)? * 4;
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
                ensure!(count == 96, "incomplete biome column");
            }
            Some("M") => {
                let phase = match parts.next() {
                    Some("before") => 0,
                    Some("after") => 1,
                    _ => anyhow::bail!("invalid mark phase"),
                };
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
            _ => anyhow::bail!("unexpected oracle result: {line}"),
        }
    }
    ensure!(
        ended
            && !in_result
            && rows.len() == 2 * 9 * 256
            && biome_rows.len() == 2 * 9 * 16
            && mark_rows.len() == 2 * 9 * 24,
        "incomplete oracle result"
    );
    ensure!(
        mismatches == [0, 0],
        "terrain differences {mismatches:?}: {}",
        examples.join(", ")
    );
    let mut changed = 0usize;
    for phase in 0..2 {
        let world = if phase == 0 { &before } else { &after };
        for dz in -1..=1 {
            for dx in -1..=1 {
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
            }
        }
    }
    ensure!(ticks.is_empty(), "extra ticks");
    for z in (center.z - 1) * 16..(center.z + 2) * 16 {
        for x in (center.x - 1) * 16..(center.x + 2) * 16 {
            for y in -64..320 {
                changed += usize::from(before.block(x, y, z) != after.block(x, y, z));
            }
        }
    }
    ensure!(changed > 0, "features made no changes");
    eprintln!(
        "seed {seed} chunk {center:?}: compared 9 chunks before and after one feature pass; changed {changed} blocks"
    );
    Ok(())
}
