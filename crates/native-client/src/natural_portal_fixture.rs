//! Encode an isolated pre-portal world for the Java placement oracle.
use anyhow::{Context, Result, ensure};
use native_persistence::nbt::{self, Tag};
use native_resources::{
    ruined_portal::VerticalPlacement,
    structure_transform::{Mirror, Rotation},
};
use native_session::worldgen::{GeneratedMonsterRoomEntity, portal_oracle::PortalObservation};
use native_world::loaded::{BlockState, ChunkPos, SavedBlockTick, SavedFluidTick};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
};

fn block_text(state: &BlockState) -> Result<String> {
    ensure!(state.name.is_ascii(), "non-ASCII block identifier");
    let mut value = state.name.clone();
    if !state.properties.is_empty() {
        value.push('[');
        for (index, (key, property)) in state.properties.iter().enumerate() {
            ensure!(
                key.is_ascii() && property.is_ascii(),
                "non-ASCII block property"
            );
            if index != 0 {
                value.push(',');
            }
            value.push_str(key);
            value.push('=');
            value.push_str(property);
        }
        value.push(']');
    }
    Ok(value)
}

fn int(writer: &mut impl Write, value: i32) -> Result<()> {
    writer.write_all(&value.to_be_bytes())?;
    Ok(())
}

fn short(writer: &mut impl Write, value: u16) -> Result<()> {
    writer.write_all(&value.to_be_bytes())?;
    Ok(())
}

/// Include the writable region and any complete neighboring chunks needed for reads.
pub(super) fn write(
    observation: &PortalObservation,
    binary: &Path,
    metadata: &Path,
) -> Result<BTreeSet<ChunkPos>> {
    ensure!(
        observation.min_y % 16 == 0 && observation.height > 0 && observation.height % 16 == 0,
        "invalid captured world height"
    );
    let min_section = observation.min_y.div_euclid(16);
    let section_count = observation.height / 16;
    let mut candidates = BTreeSet::new();
    for position in &observation.writable {
        for dz in -1..=1 {
            for dx in -1..=1 {
                candidates.insert(ChunkPos {
                    x: position.x.checked_add(dx).context("chunk X overflow")?,
                    z: position.z.checked_add(dz).context("chunk Z overflow")?,
                });
            }
        }
    }
    let mut selected = BTreeSet::new();
    for position in candidates {
        let complete = observation
            .before
            .chunks
            .get(&position)
            .is_some_and(|chunk| {
                (min_section..min_section + section_count).all(|y| {
                    i8::try_from(y)
                        .ok()
                        .and_then(|y| chunk.sections.get(&y))
                        .is_some_and(|section| section.blocks.is_some())
                })
            });
        ensure!(
            complete || !observation.writable.contains(&position),
            "writable chunk is incomplete: {position:?}"
        );
        if complete {
            selected.insert(position);
        }
    }
    let mut indices = HashMap::<u32, u16>::new();
    let mut palette = Vec::new();
    for position in &selected {
        let chunk = &observation.before.chunks[position];
        for y in min_section..min_section + section_count {
            let section = &chunk.sections[&i8::try_from(y)?];
            for id in section
                .blocks
                .as_ref()
                .context("captured section missing")?
                .iter()
            {
                if !indices.contains_key(&id.0) {
                    let index =
                        u16::try_from(palette.len()).context("captured palette is too large")?;
                    let state = observation
                        .before
                        .state(*id)
                        .context("captured block state missing")?;
                    indices.insert(id.0, index);
                    palette.push(block_text(state)?);
                }
            }
        }
    }
    let mut writer = BufWriter::new(File::create(binary)?);
    int(&mut writer, 0x5052_5431)?;
    int(&mut writer, observation.min_y)?;
    int(&mut writer, observation.height)?;
    int(&mut writer, i32::try_from(palette.len())?)?;
    for state in &palette {
        short(&mut writer, u16::try_from(state.len())?)?;
        writer.write_all(state.as_bytes())?;
    }
    int(&mut writer, i32::try_from(selected.len())?)?;
    for position in &selected {
        int(&mut writer, position.x)?;
        int(&mut writer, position.z)?;
        int(&mut writer, section_count)?;
        let chunk = &observation.before.chunks[position];
        for y in min_section..min_section + section_count {
            int(&mut writer, y)?;
            let section = &chunk.sections[&i8::try_from(y)?];
            for id in section
                .blocks
                .as_ref()
                .context("captured section missing")?
                .iter()
            {
                short(
                    &mut writer,
                    *indices
                        .get(&id.0)
                        .context("captured palette entry missing")?,
                )?;
            }
        }
    }
    writer.flush()?;

    let heightmaps = |maps: &std::collections::BTreeMap<ChunkPos, std::sync::Arc<[i32; 256]>>| {
        maps.iter()
            .filter(|(pos, _)| selected.contains(pos))
            .map(|(pos, values)| json!([pos.x, pos.z, values.to_vec()]))
            .collect::<Vec<_>>()
    };
    let mut block_ticks = Vec::<Value>::new();
    for (position, ticks) in &observation.before.saved_block_ticks {
        if selected.contains(position) {
            for tick in ticks {
                block_ticks.push(json!([
                    tick.block,
                    tick.position[0],
                    tick.position[1],
                    tick.position[2],
                    tick.delay,
                    tick.priority
                ]));
            }
        }
    }
    let mut fluid_ticks = Vec::<Value>::new();
    for (position, ticks) in &observation.before.saved_fluid_ticks {
        if selected.contains(position) {
            for tick in ticks {
                fluid_ticks.push(json!([
                    tick.fluid,
                    tick.position[0],
                    tick.position[1],
                    tick.position[2],
                    tick.delay,
                    tick.priority
                ]));
            }
        }
    }
    let piece = &observation.start.piece;
    let placement = match piece.placement {
        VerticalPlacement::OnLandSurface => "ON_LAND_SURFACE",
        VerticalPlacement::PartlyBuried => "PARTLY_BURIED",
        VerticalPlacement::OnOceanFloor => "ON_OCEAN_FLOOR",
        VerticalPlacement::InMountain => "IN_MOUNTAIN",
        VerticalPlacement::Underground => "UNDERGROUND",
        VerticalPlacement::InNether => "IN_NETHER",
    };
    let rotation = match piece.rotation {
        Rotation::None => "NONE",
        Rotation::Clockwise90 => "CLOCKWISE_90",
        Rotation::Clockwise180 => "CLOCKWISE_180",
        Rotation::Counterclockwise90 => "COUNTERCLOCKWISE_90",
    };
    let mirror = match piece.mirror {
        Mirror::None => "NONE",
        Mirror::LeftRight => "LEFT_RIGHT",
        Mirror::FrontBack => "FRONT_BACK",
    };
    let clip = observation.clip;
    let document = json!({
        "template": format!("{}:{}", piece.template.namespace, piece.template.path),
        "position": piece.position,
        "placement": placement,
        "rotation": rotation,
        "mirror": mirror,
        "properties": {
            "cold": piece.properties.cold,
            "mossiness": piece.properties.mossiness,
            "air_pocket": piece.properties.air_pocket,
            "overgrown": piece.properties.overgrown,
            "vines": piece.properties.vines,
            "blackstone": piece.properties.replace_with_blackstone,
        },
        "clip": [clip.min[0], clip.min[1], clip.min[2], clip.max[0], clip.max[1], clip.max[2]],
        "seed": observation.random_seed,
        "writable": observation.writable.iter().map(|pos| [pos.x, pos.z]).collect::<Vec<_>>(),
        "surface_heights": heightmaps(&observation.surface_heights),
        "ocean_heights": heightmaps(&observation.ocean_heights),
        "block_ticks": block_ticks,
        "fluid_ticks": fluid_ticks,
    });
    let mut writer = BufWriter::new(File::create(metadata)?);
    serde_json::to_writer(&mut writer, &document)?;
    writer.flush()?;
    Ok(selected)
}

fn canonicalize(tag: &mut Tag) {
    match tag {
        Tag::Compound(fields) => {
            for (_, value) in fields.iter_mut() {
                canonicalize(value);
            }
            fields.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        }
        Tag::List { values, .. } => values.iter_mut().for_each(canonicalize),
        _ => {}
    }
}

fn position_chunk(pos: [i32; 3]) -> ChunkPos {
    ChunkPos {
        x: pos[0].div_euclid(16),
        z: pos[2].div_euclid(16),
    }
}

/// Run the real Java portal piece on the captured input and compare its result.
pub(super) fn compare(observation: &PortalObservation, game: &Path) -> Result<()> {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    std::fs::create_dir_all(&target)?;
    let temp = tempfile::Builder::new()
        .prefix("natural-portal-oracle-")
        .tempdir_in(target)?;
    let binary = temp.path().join("terrain.bin");
    let metadata = temp.path().join("input.json");
    let selected = write(observation, &binary, &metadata)?;
    ensure!(
        observation
            .before_block_entities
            .iter()
            .all(|(pos, value)| { !selected.contains(&position_chunk(*pos)) || value.is_none() }),
        "captured terrain contains an unsupported existing block entity"
    );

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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
        )).join("bin");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(temp.path())
        .arg(root.join("../session/tests/java/RuinedPortalPlacementOracle.java"))
        .arg(root.join("tests/java/NaturalPortalPlacementOracle.java"))
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("NaturalPortalPlacementOracle")
        .arg(version.join("26.3.jar"))
        .arg(&metadata)
        .arg(&binary)
        .arg(temp.path())
        .output()?;
    ensure!(
        output.status.success(),
        "Java portal replay failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let mut expected_blocks = BTreeMap::<[i32; 3], BlockState>::new();
    let mut expected_entities = BTreeMap::<[i32; 3], Tag>::new();
    let mut expected_block_ticks = BTreeMap::<ChunkPos, Vec<SavedBlockTick>>::new();
    let mut expected_fluid_ticks = BTreeMap::<ChunkPos, Vec<SavedFluidTick>>::new();
    let mut expected_random = None;
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        match fields.as_slice() {
            ["BLOCK", x, y, z, id, properties] => {
                let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                ensure!(
                    selected.contains(&position_chunk(pos)),
                    "Java changed an uncaptured chunk: {pos:?}"
                );
                ensure!(
                    expected_blocks
                        .insert(
                            pos,
                            BlockState {
                                name: (*id).into(),
                                properties: serde_json::from_str(properties)?
                            }
                        )
                        .is_none(),
                    "duplicate Java block"
                );
            }
            ["ENTITY", x, y, z, filename] => {
                let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                ensure!(
                    Path::new(filename).components().count() == 1,
                    "invalid Java entity filename"
                );
                let mut data = nbt::read(&std::fs::read(temp.path().join(filename))?)?.value;
                canonicalize(&mut data);
                ensure!(
                    expected_entities.insert(pos, data).is_none(),
                    "duplicate Java block entity"
                );
            }
            ["BTICK", x, y, z, id, delay, priority] => {
                let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                expected_block_ticks
                    .entry(position_chunk(pos))
                    .or_default()
                    .push(SavedBlockTick {
                        block: (*id).into(),
                        position: pos,
                        delay: delay.parse()?,
                        priority: priority.parse()?,
                    });
            }
            ["FTICK", x, y, z, id, delay, priority] => {
                let pos = [x.parse::<i32>()?, y.parse::<i32>()?, z.parse::<i32>()?];
                expected_fluid_ticks
                    .entry(position_chunk(pos))
                    .or_default()
                    .push(SavedFluidTick {
                        fluid: (*id).into(),
                        position: pos,
                        delay: delay.parse()?,
                        priority: priority.parse()?,
                    });
            }
            ["RANDOM", value] => ensure!(
                expected_random.replace(value.parse::<i64>()?).is_none(),
                "duplicate Java random"
            ),
            _ => {}
        }
    }
    ensure!(
        !expected_blocks.is_empty() && expected_random.is_some(),
        "incomplete Java portal replay"
    );

    let mut actual_blocks = BTreeMap::new();
    for pos in &selected {
        for y in observation.min_y..observation.min_y + observation.height {
            for z in pos.z * 16..pos.z * 16 + 16 {
                for x in pos.x * 16..pos.x * 16 + 16 {
                    let before = observation
                        .before
                        .block(x, y, z)
                        .context("source block missing")?;
                    let after = observation
                        .after
                        .block(x, y, z)
                        .context("output block missing")?;
                    if before != after {
                        actual_blocks.insert([x, y, z], after.clone());
                    }
                }
            }
        }
    }
    if actual_blocks != expected_blocks {
        let positions: BTreeSet<_> = actual_blocks
            .keys()
            .chain(expected_blocks.keys())
            .copied()
            .collect();
        let examples = positions
            .into_iter()
            .filter_map(|pos| {
                let actual = actual_blocks.get(&pos);
                let expected = expected_blocks.get(&pos);
                (actual != expected).then(|| (pos, actual.cloned(), expected.cloned()))
            })
            .take(12)
            .collect::<Vec<_>>();
        anyhow::bail!(
            "natural portal blocks differ: {} Rust changes, {} Java changes; examples: {examples:?}",
            actual_blocks.len(),
            expected_blocks.len()
        );
    }
    let mut actual_entities = BTreeMap::new();
    for (pos, entity) in observation.after_block_entities.iter() {
        if !selected.contains(&position_chunk(*pos)) {
            continue;
        }
        let Some(entity) = entity else { continue };
        let mut tag = match entity {
            GeneratedMonsterRoomEntity::Chest(chest) => chest.block_entity(),
            GeneratedMonsterRoomEntity::EmptyChest(chest) => chest.block_entity(),
            _ => anyhow::bail!("unsupported generated block entity at {pos:?}"),
        };
        canonicalize(&mut tag);
        ensure!(
            actual_entities.insert(*pos, tag).is_none(),
            "duplicate Rust block entity"
        );
    }
    assert_eq!(
        actual_entities, expected_entities,
        "natural portal block entities"
    );
    let block_ticks: BTreeMap<_, _> = observation
        .after
        .saved_block_ticks
        .iter()
        .filter(|(pos, ticks)| selected.contains(pos) && !ticks.is_empty())
        .map(|(pos, ticks)| (*pos, ticks.clone()))
        .collect();
    let fluid_ticks: BTreeMap<_, _> = observation
        .after
        .saved_fluid_ticks
        .iter()
        .filter(|(pos, ticks)| selected.contains(pos) && !ticks.is_empty())
        .map(|(pos, ticks)| (*pos, ticks.clone()))
        .collect();
    assert_eq!(
        block_ticks, expected_block_ticks,
        "natural portal block ticks"
    );
    assert_eq!(
        fluid_ticks, expected_fluid_ticks,
        "natural portal fluid ticks"
    );
    assert_eq!(
        Some(observation.random_after),
        expected_random,
        "natural portal random"
    );
    eprintln!(
        "Compared {} actual portal block changes, {} block entities and {} fluid ticks on {} captured chunks",
        actual_blocks.len(),
        actual_entities.len(),
        fluid_ticks.values().map(Vec::len).sum::<usize>(),
        selected.len()
    );
    Ok(())
}
