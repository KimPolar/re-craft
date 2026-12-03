//! Round-trip a private generated world without changing the original fixture.
use super::*;
use std::path::Path;

fn copy_world(source: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let destination = target.join(entry.file_name());
        if kind.is_dir() {
            copy_world(&entry.path(), &destination)?;
        } else {
            ensure!(kind.is_file(), "fixture contains a link or special file");
            std::fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

/// A private copy is essential: the Java serializer rewrites region files.
fn private_fixture_copy() -> Result<(tempfile::TempDir, PathBuf)> {
    let test_root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let source = std::fs::canonicalize(PathBuf::from(
        std::env::var_os("RECRAFT_PLAY_SAVE_TEST_WORLD")
            .context("RECRAFT_PLAY_SAVE_TEST_WORLD is not set")?,
    ))?;
    ensure!(
        source != test_root && source.starts_with(&test_root),
        "fixture is outside the private test directory"
    );
    let temp = tempfile::Builder::new()
        .prefix("portal-java-roundtrip-")
        .tempdir_in(&test_root)?;
    let world_path = temp.path().join("world");
    copy_world(&source, &world_path)?;
    Ok((temp, world_path))
}

/// Exercise actual stored structures, blocks, light and entities with the
/// installed Java serializers. This fixture remains private to target/.
#[test]
#[ignore = "requires a private generated 26.3 world, Minecraft 26.3 and Java 25 JDK"]
fn generated_portal_fixture_round_trips_through_java() -> Result<()> {
    let (temp, world_path) = private_fixture_copy()?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    round_trip_world(&world_path, temp.path(), &game, false)
}

/// Save a played private copy with vanilla random ticks, then let Java rewrite
/// every saved chunk and compare it with the state immediately before Java.
#[cfg(debug_assertions)]
#[test]
#[ignore = "requires a private generated 26.3 world, Minecraft 26.3 and Java 25 JDK"]
fn played_portal_world_round_trips_through_java() -> Result<()> {
    use crate::generated_save_integration_tests::{
        enable_default_random_ticks, verify_portal_play_save_with_random_seed,
    };

    let (temp, world_path) = private_fixture_copy()?;
    enable_default_random_ticks(&world_path)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let reader = native_persistence::world::WorldReader::open_for_session(
        &world_path,
        native_persistence::world::DimensionId::parse("overworld")?,
    )?;
    ensure!(reader.saved_world_seed()? == Some(-1), "wrong test seed");
    let lock = reader.session_guard().context("test world lock missing")?;
    drop(reader);
    verify_portal_play_save_with_random_seed(&world_path, &game, lock, 40, Some((42, 1234)))?;
    round_trip_world(&world_path, temp.path(), &game, true)
}

/// Exercise an actual block interaction that creates a POI, then verify its
/// region alongside all saved terrain and entities with the Java codecs.
#[test]
#[ignore = "requires a private generated 26.3 world, Minecraft 26.3 and Java 25 JDK"]
fn played_lodestone_poi_round_trips_through_java() -> Result<()> {
    let (temp, world_path) = private_fixture_copy()?;
    set_private_player_hurt_time(&world_path, 30_000)?;
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let (first_target, first_ticks) =
        crate::generated_save_integration_tests::play_and_save_lodestone(&world_path, &game)?;
    // Reopen the save and add another POI, exercising validation of the
    // existing lodestone record as well as creation of a new one.
    let (second_target, second_ticks) =
        crate::generated_save_integration_tests::play_and_save_lodestone(&world_path, &game)?;
    ensure!(
        first_target != second_target,
        "the second placement replaced the first"
    );
    ensure!(
        (first_target.x.div_euclid(16), first_target.z.div_euclid(16))
            == (
                second_target.x.div_euclid(16),
                second_target.z.div_euclid(16)
            ),
        "the second placement did not revisit the first POI chunk"
    );
    round_trip_world(&world_path, temp.path(), &game, true)?;
    let mut reader = native_persistence::world::WorldReader::open(
        &world_path,
        native_persistence::world::DimensionId::parse("overworld")?,
    )?;
    for target in [first_target, second_target] {
        let poi = reader
            .read_poi_chunk(target.x.div_euclid(16), target.z.div_euclid(16))?
            .context("rewritten lodestone POI chunk is missing")?;
        ensure!(
            poi.sections
                .get(&target.y.div_euclid(16))
                .is_some_and(|section| section.valid
                    && section.records.iter().any(|record| {
                        record.position == target.to_array()
                            && record.type_id.matches("minecraft:lodestone")
                            && record.free_tickets == 0
                    })),
            "Java did not preserve the lodestone POI"
        );
    }
    let player = reader.read_player()?.context("saved player is missing")?;
    let expected_hurt = 30_000_i16
        .checked_sub(i16::try_from(first_ticks + second_ticks)?)
        .context("too many test ticks")?;
    ensure!(
        player.value.get("HurtTime") == Some(&native_persistence::nbt::Tag::Short(expected_hurt)),
        "saved player hurt time did not advance and survive Java reload"
    );
    Ok(())
}

/// Set an initial counter only in a private copy, before opening its session.
fn set_private_player_hurt_time(world: &Path, hurt: i16) -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{self, Tag};
    use std::io::Write;

    let root = std::fs::canonicalize(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let source = std::fs::canonicalize(PathBuf::from(
        std::env::var_os("RECRAFT_PLAY_SAVE_TEST_WORLD")
            .context("RECRAFT_PLAY_SAVE_TEST_WORLD is not set")?,
    ))?;
    let world = std::fs::canonicalize(world)?;
    ensure!(
        world != root && world != source && world.starts_with(&root),
        "not a private test copy"
    );
    let players = std::fs::read_dir(world.join("players/data"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "dat"))
        .collect::<Vec<_>>();
    ensure!(players.len() == 1, "expected one private test player");
    let mut player = nbt::read_gzip(std::fs::File::open(&players[0])?)?;
    let Tag::Compound(fields) = &mut player.value else {
        anyhow::bail!("test player is not a compound");
    };
    ensure!(
        fields
            .iter()
            .filter(|(key, _)| key.matches("HurtTime"))
            .count()
            <= 1,
        "duplicate hurt time"
    );
    if let Some((_, value)) = fields.iter_mut().find(|(key, _)| key.matches("HurtTime")) {
        ensure!(matches!(value, Tag::Short(_)), "invalid saved hurt time");
        *value = Tag::Short(hurt);
    } else {
        fields.push(("HurtTime".into(), Tag::Short(hurt)));
    }
    let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
    compressed.write_all(&nbt::write(&player)?)?;
    std::fs::write(&players[0], compressed.finish()?)?;
    Ok(())
}

fn round_trip_world(world_path: &Path, temp: &Path, game: &Path, played: bool) -> Result<()> {
    let dimension = native_persistence::world::DimensionId::parse("overworld")?;
    let sidecars = world_path.join("dimensions/minecraft/overworld");
    let positions = saved_terrain_positions(&sidecars.join("region"))?;
    let entity_positions = saved_region_positions(&sidecars.join("entities"))?;
    let poi_positions = saved_region_positions(&sidecars.join("poi"))?;
    ensure!(
        entity_positions.is_subset(&positions) && poi_positions.is_subset(&positions),
        "sidecar is missing its terrain chunk"
    );
    let reader = &mut native_persistence::world::WorldReader::open(&world_path, dimension.clone())?;
    let seed = reader.saved_world_seed()?.context("world seed missing")?;
    let spawn = reader.world_spawn()?;
    let player = reader.read_player()?.context("player missing")?;
    let player_position = native_session::player_data::read_saved_position(&player)?
        .context("player position missing")?;
    let player_block = player_position.floor().as_ivec3();
    if !played {
        ensure!(
            player_position == player_block.as_dvec3() + glam::DVec3::new(0.5, 0.0, 0.5),
            "fixture is not at its initial player spawn"
        );
    }
    let game_time = reader.game_time()?;
    let clocks = reader.world_clocks()?;
    let rules = reader.fluid_game_rules()?;
    let random_sequences = reader.random_sequences()?.source().cloned();
    let mut chunks = BTreeMap::new();
    for &pos in &positions {
        chunks.insert(
            pos,
            reader.read_chunk(pos.x, pos.z)?.context("chunk missing")?,
        );
    }
    let mut entities = BTreeMap::new();
    for &pos in &entity_positions {
        let chunk = reader
            .read_entity_chunk(pos.x, pos.z)?
            .context("entity chunk missing")?;
        entities.insert(pos, chunk.document);
    }
    let mut pois = BTreeMap::new();
    for &pos in &poi_positions {
        let chunk = reader
            .read_poi_chunk(pos.x, pos.z)?
            .context("POI chunk missing")?;
        pois.insert(pos, chunk.document);
    }

    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
    let mut paths = vec![version.join("26.3.jar"), temp.to_path_buf()];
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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let java_source = temp.join("GeneratedWorldJavaOracle.java");
    std::fs::write(&java_source, include_str!("GeneratedWorldJavaOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&java_source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let files = ["terrain.txt", "entities.txt", "poi.txt"].map(|name| temp.join(name));
    for (file, positions) in files
        .iter()
        .zip([&positions, &entity_positions, &poi_positions])
    {
        std::fs::write(
            file,
            positions
                .iter()
                .map(|pos| format!("{} {}\n", pos.x, pos.z))
                .collect::<String>(),
        )?;
    }
    let mut command = Command::new(java.join("java.exe"));
    command
        .arg("-classpath")
        .arg(classpath)
        .arg("GeneratedWorldJavaOracle")
        .arg(world_path)
        .arg(seed.to_string())
        .args(spawn.position.map(|value| value.to_string()))
        .args(player_block.to_array().map(|value| value.to_string()))
        .args(&files)
        .arg(rules.random_tick_speed.to_string());
    if played {
        command
            .arg("--played")
            .arg(game_time.to_string())
            .args(player_position.to_array().map(|value| value.to_string()));
    }
    let checked = command.output()?;
    ensure!(
        checked.status.success(),
        "Java world check failed: {} {}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    let output = std::str::from_utf8(&checked.stdout)?;
    ensure!(
        output.lines().any(|line| line
            == format!(
                "OK {} {} {}",
                positions.len(),
                entity_positions.len(),
                poi_positions.len()
            )),
        "Java world check returned no result"
    );
    ensure!(
        output
            .lines()
            .any(|line| line == format!("RANDOM_SEQUENCES {}", random_sequences.is_some() as u8)),
        "Java random-sequence verification returned no result"
    );
    let counts = output
        .lines()
        .find_map(|line| line.strip_prefix("STRUCTURES "))
        .context("Java structure counts missing")?
        .split_whitespace()
        .map(str::parse::<usize>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        counts.len() == 4 && counts[0] > 0 && counts[1] > 0,
        "fixture did not exercise a portal and reference: {counts:?}"
    );

    let mut resources = native_resources::packs::ResourceStack::open(&game)?;
    let defaults = crate::vanilla_world_block_defaults(&mut resources)?;
    let materialize = |position, chunk: native_persistence::world::LoadedChunk| {
        native_persistence::world::ChunkArea {
            center: position,
            radius: 0,
            chunks: BTreeMap::from([(position, Arc::new(chunk))]),
            missing: Vec::new(),
        }
        .materialize_with_defaults(&dimension, &defaults)
    };
    let reader = &mut native_persistence::world::WorldReader::open(&world_path, dimension.clone())?;
    let rewritten_sequences = reader.random_sequences()?.source().cloned();
    ensure!(
        same_optional_document(random_sequences.as_ref(), rewritten_sequences.as_ref()),
        "random sequences changed on Java round trip"
    );
    ensure!(
        reader.saved_world_seed()? == Some(seed)
            && reader.read_player()?.as_ref() == Some(&player)
            && reader.world_clocks()? == clocks
            && reader.fluid_game_rules()? == rules,
        "world settings or player changed"
    );
    ensure!(
        saved_terrain_positions(&sidecars.join("region"))? == positions
            && saved_region_positions(&sidecars.join("entities"))? == entity_positions
            && saved_region_positions(&sidecars.join("poi"))? == poi_positions,
        "saved chunk set changed"
    );
    for (pos, original) in entities {
        let after = reader
            .read_entity_chunk(pos.x, pos.z)?
            .context("rewritten entity chunk missing")?
            .document;
        ensure!(
            original.name == after.name
                && same_entity_chunk_after_java(&original.value, &after.value),
            "entity chunk {pos:?} changed"
        );
    }
    for (pos, original) in pois {
        let after = reader
            .read_poi_chunk(pos.x, pos.z)?
            .context("rewritten POI chunk missing")?
            .document;
        ensure!(
            original.name == after.name && same_nbt(&original.value, &after.value),
            "POI chunk {pos:?} changed"
        );
    }
    for (pos, before) in chunks {
        let after = reader
            .read_chunk(pos.x, pos.z)?
            .context("rewritten chunk missing")?;
        if !same_chunk_after_java(&before.document.value, &after.document.value, pos)
            && let (
                native_persistence::nbt::Tag::Compound(original),
                native_persistence::nbt::Tag::Compound(rewritten),
            ) = (&before.document.value, &after.document.value)
        {
            let mut reported = Vec::new();
            for (name, _) in original.iter().chain(rewritten) {
                if name.matches("sections") || reported.contains(name) {
                    continue;
                }
                reported.push(name.clone());
                let first = original
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value);
                let second = rewritten
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value);
                if !same_optional_nbt(first, second) {
                    let first: String = format!("{first:?}").chars().take(800).collect();
                    let second: String = format!("{second:?}").chars().take(800).collect();
                    eprintln!(
                        "chunk {pos:?} field {} changed: {first} -> {second}",
                        name.to_string_lossy()
                    );
                }
            }
        }
        ensure!(
            before.status == after.status
                && before.document.name == after.document.name
                && same_chunk_after_java(&before.document.value, &after.document.value, pos)
                && before.block_light_correct() == after.block_light_correct(),
            "chunk {pos:?} metadata changed"
        );
        let before_world = materialize(pos, before.clone())?;
        let after_world = materialize(pos, after.clone())?;
        for y in -80..336 {
            for z in pos.z * 16..pos.z * 16 + 16 {
                for x in pos.x * 16..pos.x * 16 + 16 {
                    ensure!(
                        before_world.block(x, y, z) == after_world.block(x, y, z),
                        "block changed at {x} {y} {z}"
                    );
                    ensure!(
                        before.biome(x, y, z) == after.biome(x, y, z),
                        "biome changed at {x} {y} {z}"
                    );
                    for sky in [false, true] {
                        ensure!(
                            before.light(x, y, z, sky) == after.light(x, y, z, sky),
                            "light changed at {x} {y} {z}, sky={sky}"
                        );
                    }
                }
            }
        }
    }
    eprintln!(
        "Java round-tripped {} terrain, {} entity and {} POI chunks; portal counts {counts:?}",
        positions.len(),
        entity_positions.len(),
        poi_positions.len()
    );
    Ok(())
}
