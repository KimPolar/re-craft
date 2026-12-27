use super::*;
use native_persistence::nbt::{Tag, TagType};

fn record(kind: char, position: DVec3) -> Tag {
    let vector = |value: DVec3| Tag::List {
        element_type: TagType::Double,
        values: value.to_array().into_iter().map(Tag::Double).collect(),
    };
    let id = match kind {
        'I' => "minecraft:item",
        'O' => "minecraft:experience_orb",
        'F' => "minecraft:falling_block",
        _ => panic!("unexpected entity kind"),
    };
    let mut fields = vec![
        ("id".into(), Tag::String(id.into())),
        ("UUID".into(), Tag::IntArray(vec![0, 0, 0, kind as i32])),
        ("Pos".into(), vector(position)),
        ("Motion".into(), vector(DVec3::ZERO)),
    ];
    match kind {
        'I' => fields.push((
            "Item".into(),
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:stone".into())),
                ("count".into(), Tag::Int(1)),
            ]),
        )),
        'O' => fields.push(("Value".into(), Tag::Short(1))),
        'F' => fields.push(("BlockState".into(), Tag::String("minecraft:sand".into()))),
        _ => unreachable!(),
    }
    Tag::Compound(fields)
}

fn mixed_session() -> LoadedSession {
    let mut session = tests::session();
    let position = session.origin.as_dvec3() + DVec3::new(8.5, 5.0, 8.5);
    let chunk = session.player_chunk().unwrap();
    let records: Vec<_> = "IOF".chars().map(|kind| record(kind, position)).collect();
    session
        .set_initial_entity_chunk(
            chunk,
            SavedEntityData::from_generated(chunk, &records).unwrap(),
        )
        .unwrap();
    session
}

/// The live session does not yet have a single lookup for all entity kinds,
/// so observe each supported kind separately instead of inventing an order.
fn deferred_registration() -> (Vec<i32>, Vec<i32>, Vec<i32>, usize, i32) {
    let mut session = mixed_session();
    let chunk = session.player_chunk().unwrap();
    session.advancing_tick = true;
    session.apply_streaming();
    assert!(session.dropped_items.snapshot().is_empty());
    assert!(session.experience_orbs.snapshot().is_empty());
    assert!(session.falling_sand.is_empty());
    assert_eq!(session.entity_ids.last(), 4);
    assert!(
        session
            .draft_saved_item_entity([0, 0, 0, 'I' as i32])
            .is_err()
    );
    assert!(
        session
            .draft_saved_orb_entity([0, 0, 0, 'O' as i32])
            .is_err()
    );
    assert!(
        session
            .draft_saved_falling_entity([0, 0, 0, 'F' as i32])
            .is_err()
    );
    assert!(session.draft_existing_entity_chunk(chunk).is_err());
    assert!(session.draft_existing_falling_entity_chunk(chunk).is_err());
    assert!(session.draft_tracked_entity_chunks().is_err());

    let stack =
        crate::inventory::ItemStack::new("minecraft:stone".into(), 1, 64, Tag::Compound(vec![]))
            .unwrap();
    let position = session.origin.as_dvec3() + DVec3::new(8.5, 5.0, 8.5);
    session.dropped_items.spawn_from_entity(position, stack);
    let before = session
        .dropped_items
        .snapshot()
        .iter()
        .map(|item| item.entity_id)
        .collect();
    // A second load pass in the same tick must not construct duplicates.
    session.apply_streaming();
    assert_eq!(session.entity_ids.last(), 5);
    session.advancing_tick = false;
    session.publish_pending_saved_entities();
    let items = session
        .dropped_items
        .snapshot()
        .iter()
        .map(|item| item.entity_id)
        .collect();
    let orbs = session.experience_orbs.debug_entity_ids();
    assert!(session.prepared_saved_entities.is_empty());
    (
        before,
        items,
        orbs,
        session.falling_sand.len(),
        session.entity_ids.last(),
    )
}

#[test]
fn loaded_entities_register_after_the_tick_without_reallocating_ids() {
    let (before, items, orbs, falling_count, last_id) = deferred_registration();
    assert_eq!(before, [5]);
    assert_eq!(items, [5, 2]);
    assert_eq!(orbs, [3]);
    assert_eq!(falling_count, 1);
    assert_eq!(last_id, 5);
}

#[test]
fn loaded_entities_first_tick_on_the_following_session_tick() {
    let mut session = mixed_session();
    session.update(TICK);
    assert_eq!(session.dropped_items.snapshot()[0].item_age, 0);
    assert_eq!(session.experience_orbs.snapshot()[0].age, 0);
    assert_eq!(session.falling_sand[0].motion.age, 0);
    session.update(TICK);
    assert_eq!(session.dropped_items.snapshot()[0].item_age, 1);
    assert_eq!(session.experience_orbs.snapshot()[0].age, 1);
    assert_eq!(session.falling_sand[0].motion.age, 1);

    let mut faster_frames = mixed_session();
    for _ in 0..4 {
        faster_frames.update(TICK / 2);
    }
    let items = session.dropped_items.snapshot();
    let faster_items = faster_frames.dropped_items.snapshot();
    let item = &items[0];
    let faster_item = &faster_items[0];
    assert_eq!(item.entity_id, faster_item.entity_id);
    assert_eq!(item.item_age, faster_item.item_age);
    assert_eq!(item.position, faster_item.position);
    let orbs = session.experience_orbs.snapshot();
    let faster_orbs = faster_frames.experience_orbs.snapshot();
    let orb = &orbs[0];
    let faster_orb = &faster_orbs[0];
    assert_eq!(orb.age, faster_orb.age);
    assert_eq!(orb.position, faster_orb.position);
    assert_eq!(
        session.falling_sand[0].motion.age,
        faster_frames.falling_sand[0].motion.age
    );
    assert_eq!(
        session.falling_sand[0].motion.position,
        faster_frames.falling_sand[0].motion.position
    );
}

fn loaded_ids(order: &str) -> [i32; 3] {
    let mut session = tests::session();
    let position = session.origin.as_dvec3() + DVec3::new(8.5, 5.0, 8.5);
    let chunk = session.player_chunk().unwrap();
    let records: Vec<_> = order.chars().map(|kind| record(kind, position)).collect();
    session
        .set_initial_entity_chunk(
            chunk,
            SavedEntityData::from_generated(chunk, &records).unwrap(),
        )
        .unwrap();
    session.apply_streaming();
    let items = session.dropped_items.snapshot();
    let orbs = session.experience_orbs.debug_entity_ids();
    assert_eq!(items.len(), 1, "{order}");
    assert_eq!(orbs.len(), 1, "{order}");
    assert_eq!(session.falling_sand.len(), 1, "{order}");
    assert_eq!(session.entity_ids.last(), 4, "{order}");
    let item = items[0].entity_id;
    let orb = orbs[0];
    // The falling-block representation currently advances the counter but
    // does not retain its ID. The remaining value is uniquely determined.
    let falling = 2 + 3 + 4 - item - orb;
    [item, orb, falling]
}

#[test]
fn mixed_saved_entity_kinds_follow_the_chunk_list() {
    for order in ["IOF", "IFO", "OIF", "OFI", "FIO", "FOI"] {
        let mut expected = [0; 3];
        for (index, kind) in order.chars().enumerate() {
            expected["IOF".find(kind).unwrap()] = index as i32 + 2;
        }
        assert_eq!(loaded_ids(order), expected, "{order}");
    }
}

#[test]
fn streamed_entity_chunks_are_activated_in_arrival_order() {
    let mut session = tests::session();
    let home = session.player_chunk().unwrap();
    let east = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let mut terrain = (**session.world.chunks.get(&home).unwrap()).clone();
    terrain.position = east;
    Arc::make_mut(&mut session.world)
        .chunks
        .insert(east, Arc::new(terrain));

    let home_position = session.origin.as_dvec3() + DVec3::new(8.5, 5.0, 8.5);
    let east_position = home_position + DVec3::new(16.0, 0.0, 0.0);
    let item = SavedEntityData::from_generated(east, &[record('I', east_position)]).unwrap();
    let orb = SavedEntityData::from_generated(home, &[record('O', home_position)]).unwrap();

    // These responses arrive in the opposite order from the chunk map.
    session.queue_entity_chunk(east, item);
    session.queue_entity_chunk(home, orb);
    session.apply_streaming();
    assert_eq!(session.dropped_items.snapshot()[0].entity_id, 2);
    assert_eq!(session.experience_orbs.debug_entity_ids(), [3]);
    assert!(session.pending_entity_activation.is_empty());
}

#[test]
fn parked_chunk_keeps_its_pending_entity_load_until_restored() {
    let mut session = tests::session();
    let home = session.player_chunk().unwrap();
    let east = ChunkPos {
        x: home.x + 1,
        z: home.z,
    };
    let mut terrain = (**session.world.chunks.get(&home).unwrap()).clone();
    terrain.position = east;
    Arc::make_mut(&mut session.world)
        .chunks
        .insert(east, Arc::new(terrain));
    let position = session.origin.as_dvec3() + DVec3::new(24.5, 5.0, 8.5);
    session
        .set_initial_entity_chunk(
            east,
            SavedEntityData::from_generated(east, &[record('I', position)]).unwrap(),
        )
        .unwrap();
    session.dirty_chunks.insert(east);

    session.queue_chunk_window(home, 0);
    session.apply_streaming();
    assert!(session.parked_chunks.contains_key(&east));
    assert!(session.dropped_items.snapshot().is_empty());
    assert_eq!(session.pending_entity_activation.front(), Some(&east));

    session.queue_chunk_window(home, 1);
    session.apply_streaming();
    assert_eq!(session.dropped_items.snapshot()[0].entity_id, 2);
    assert!(session.pending_entity_activation.is_empty());
    session.apply_streaming();
    assert_eq!(session.dropped_items.snapshot().len(), 1);
    assert_eq!(session.entity_ids.last(), 2);
}

#[cfg(windows)]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn mixed_saved_entity_order_matches_java_26_3() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{path::PathBuf, process::Command};

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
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
    let source = temp.path().join("SavedEntityOrderOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/SavedEntityOrderOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "entity-order oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("SavedEntityOrderOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "entity-order oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let mut count = 0;
    for row in stdout.lines().filter(|row| row.starts_with("O ")) {
        let fields: Vec<_> = row.split_whitespace().collect();
        ensure!(fields.len() == 5, "invalid entity-order row: {row}");
        let expected: [i32; 3] = [fields[2].parse()?, fields[3].parse()?, fields[4].parse()?];
        assert_eq!(loaded_ids(fields[1]), expected, "{row}");
        count += 1;
    }
    ensure!(
        count == 6,
        "unexpected Java entity-order row count: {count}"
    );
    let timing = stdout
        .lines()
        .find(|row| row.starts_with("T "))
        .context("missing Java entity-registration timing")?;
    let fields: Vec<_> = timing.split_whitespace().collect();
    ensure!(fields.len() == 4, "invalid entity timing row: {timing}");
    assert_eq!(fields[1], "-");
    assert_eq!(fields[2], "5");
    assert_eq!(fields[3], "5,2,3,4");
    let (before, items, orbs, falling_count, last_id) = deferred_registration();
    assert_eq!(before, [5]);
    assert_eq!(items, [5, 2]);
    assert_eq!(orbs, [3]);
    assert_eq!((falling_count, last_id), (1, 5));
    Ok(())
}
