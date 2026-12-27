use super::*;

fn uuid(token: i32) -> EntityUuid {
    [0, 0, if token < 0 { -1 } else { 0 }, token]
}

fn pos(x: i32, y: i32, z: i32) -> BlockPosition {
    BlockPosition { x, y, z }
}

fn entity(id: i32, token: i32, position: BlockPosition, always: bool) -> NewEntity<i32> {
    NewEntity {
        id,
        uuid: uuid(token),
        block_position: position,
        always_ticking: always,
        origin: EntityOrigin::Created,
        value: token,
    }
}

fn event_labels(events: &[EntityEvent]) -> Vec<(i32, EntityEventKind)> {
    events
        .iter()
        .map(|event| (event.uuid[3], event.kind))
        .collect()
}

#[test]
fn chunk_status_updates_follow_java_section_and_entity_order() {
    use EntityEventKind::*;
    let mut sections = EntitySections::default();
    let mut events = Vec::new();
    for (id, y, always) in [
        (1, -1, false),
        (2, 17, false),
        (3, 2, false),
        (4, 3, true),
        (5, 8, false),
    ] {
        assert!(sections.add(entity(id, id, pos(0, y, 0), always), |event| {
            events.push(event)
        }));
    }
    assert_eq!(
        sections
            .visible()
            .iter()
            .map(|e| e.uuid()[3])
            .collect::<Vec<_>>(),
        [4]
    );
    events.clear();
    sections
        .set_chunk_visibility(
            ChunkPos { x: 0, z: 0 },
            EntityVisibility::Ticking,
            |event| events.push(event),
        )
        .unwrap();
    assert_eq!(
        event_labels(&events),
        [
            (3, TrackingStart),
            (5, TrackingStart),
            (3, TickingStart),
            (5, TickingStart),
            (2, TrackingStart),
            (2, TickingStart),
            (1, TrackingStart),
            (1, TickingStart),
        ]
    );
    assert_eq!(
        sections
            .visible()
            .iter()
            .map(|e| e.uuid()[3])
            .collect::<Vec<_>>(),
        [4, 3, 5, 2, 1]
    );
    events.clear();
    sections
        .set_chunk_visibility(ChunkPos { x: 0, z: 0 }, EntityVisibility::Hidden, |event| {
            events.push(event)
        })
        .unwrap();
    assert_eq!(
        event_labels(&events),
        [
            (3, TickingEnd),
            (5, TickingEnd),
            (3, TrackingEnd),
            (5, TrackingEnd),
            (2, TickingEnd),
            (2, TrackingEnd),
            (1, TickingEnd),
            (1, TrackingEnd),
        ]
    );
    assert_eq!(
        sections
            .visible()
            .iter()
            .map(|e| e.uuid()[3])
            .collect::<Vec<_>>(),
        [4]
    );
}

#[test]
fn movement_and_removal_use_their_distinct_callback_orders() {
    use EntityEventKind::*;
    let mut sections = EntitySections::default();
    let mut events = Vec::new();
    sections
        .set_chunk_visibility(ChunkPos { x: 0, z: 0 }, EntityVisibility::Ticking, |_| {})
        .unwrap();
    sections
        .set_chunk_visibility(ChunkPos { x: 1, z: 0 }, EntityVisibility::Tracked, |_| {})
        .unwrap();
    assert!(sections.add(entity(1, 1, pos(0, 0, 0), false), |_| {}));
    sections
        .move_entity(uuid(1), pos(1, 2, 3), |event| events.push(event))
        .unwrap();
    assert!(events.is_empty());
    sections
        .move_entity(uuid(1), pos(32, 0, 0), |event| events.push(event))
        .unwrap();
    assert_eq!(event_labels(&events), [(1, TrackingEnd), (1, TickingEnd)]);
    events.clear();
    sections
        .move_entity(uuid(1), pos(16, 0, 0), |event| events.push(event))
        .unwrap();
    assert_eq!(
        event_labels(&events),
        [(1, TrackingStart), (1, SectionChange)]
    );
    events.clear();
    sections
        .move_entity(uuid(1), pos(0, 0, 0), |event| events.push(event))
        .unwrap();
    assert_eq!(
        event_labels(&events),
        [(1, TickingStart), (1, SectionChange)]
    );
    events.clear();
    assert_eq!(
        sections
            .remove(uuid(1), true, |event| events.push(event))
            .unwrap(),
        1
    );
    assert_eq!(
        event_labels(&events),
        [(1, TickingEnd), (1, TrackingEnd), (1, Destroyed)]
    );
    assert!(sections.move_entity(uuid(1), pos(0, 0, 0), |_| {}).is_err());
}

#[test]
fn duplicate_uuid_is_rejected_and_empty_sections_are_reclaimed() {
    let mut sections = EntitySections::default();
    assert!(sections.add(entity(1, 7, pos(0, 0, 0), false), |_| {}));
    assert!(
        !sections.add(entity(2, 7, pos(16, 0, 0), false), |_| panic!(
            "duplicate callback"
        ))
    );
    assert_eq!(sections.entity(uuid(7)), Some(&7));
    sections.remove(uuid(7), false, |_| {}).unwrap();
    assert!(sections.sections.is_empty());
    assert!(!sections.is_known(uuid(7)));
}

#[test]
fn java_overflow_column_is_rejected_without_publishing_visibility() {
    let mut sections: EntitySections<()> = EntitySections::default();
    let chunk = ChunkPos {
        x: 2_097_151,
        z: -1,
    };
    assert_eq!(
        sections.set_chunk_visibility(chunk, EntityVisibility::Tracked, |_| {}),
        Err(SectionRangeOverflow)
    );
    assert_eq!(sections.chunk_visibility(chunk), EntityVisibility::Hidden);
}

#[cfg(windows)]
#[test]
#[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
fn section_lifecycle_matches_java_26_3() -> anyhow::Result<()> {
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
    let source = temp.path().join("EntitySectionsOracle.java");
    std::fs::write(
        &source,
        include_str!("../tests/java/EntitySectionsOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-classpath")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "entity sections oracle compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-classpath")
        .arg(classpath)
        .arg("EntitySectionsOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "entity sections oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut sections = EntitySections::default();
    let mut rows = 0;
    for row in output.lines().filter(|line| line.starts_with("S ")) {
        let fields: Vec<_> = row.split_whitespace().collect();
        let mut events = Vec::new();
        match fields.get(1).copied() {
            Some("A") => {
                ensure!(fields.len() == 12, "invalid add row: {row}");
                let id: i32 = fields[2].parse()?;
                let token: i32 = fields[3].parse()?;
                let x = fields[4].parse()?;
                let y = fields[5].parse()?;
                let z = fields[6].parse()?;
                let always = fields[7].parse()?;
                let origin = if fields[8].parse()? {
                    EntityOrigin::Created
                } else {
                    EntityOrigin::Loaded
                };
                let expected: bool = fields[9].parse()?;
                let added = sections.add(
                    NewEntity {
                        id,
                        uuid: uuid(token),
                        block_position: pos(x, y, z),
                        always_ticking: always,
                        origin,
                        value: token,
                    },
                    |event| events.push(event),
                );
                assert_eq!(added, expected, "{row}");
            }
            Some("V") => {
                ensure!(fields.len() == 7, "invalid status row: {row}");
                let position = ChunkPos {
                    x: fields[2].parse()?,
                    z: fields[3].parse()?,
                };
                let status = match fields[4] {
                    "0" => EntityVisibility::Hidden,
                    "1" => EntityVisibility::Tracked,
                    "2" => EntityVisibility::Ticking,
                    _ => anyhow::bail!("invalid visibility: {row}"),
                };
                sections.set_chunk_visibility(position, status, |event| events.push(event))?;
            }
            Some("M") => {
                ensure!(fields.len() == 8, "invalid movement row: {row}");
                sections.move_entity(
                    uuid(fields[2].parse()?),
                    pos(fields[3].parse()?, fields[4].parse()?, fields[5].parse()?),
                    |event| events.push(event),
                )?;
            }
            Some("R") => {
                ensure!(fields.len() == 6, "invalid removal row: {row}");
                sections.remove(uuid(fields[2].parse()?), fields[3].parse()?, |event| {
                    events.push(event)
                })?;
            }
            _ => anyhow::bail!("invalid oracle operation: {row}"),
        }
        let encoded = events
            .iter()
            .map(|event| {
                let kind = match event.kind {
                    EntityEventKind::Created => "C",
                    EntityEventKind::Destroyed => "D",
                    EntityEventKind::TrackingStart => "V+",
                    EntityEventKind::TrackingEnd => "V-",
                    EntityEventKind::TickingStart => "T+",
                    EntityEventKind::TickingEnd => "T-",
                    EntityEventKind::SectionChange => "S",
                };
                format!("{kind}{}", event.uuid[3])
            })
            .collect::<Vec<_>>()
            .join(",");
        let visible = sections
            .visible()
            .iter()
            .map(|entity| format!("{}:{}", entity.id(), entity.uuid()[3]))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            if encoded.is_empty() { "-" } else { &encoded },
            fields[fields.len() - 2],
            "{row}"
        );
        assert_eq!(
            if visible.is_empty() { "-" } else { &visible },
            fields[fields.len() - 1],
            "{row}"
        );
        rows += 1;
    }
    ensure!(rows == 1_217, "unexpected Java section trace count: {rows}");
    Ok(())
}
