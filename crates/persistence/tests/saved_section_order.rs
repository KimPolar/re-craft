#![cfg(target_os = "windows")]

use std::{collections::BTreeMap, path::PathBuf, process::Command, sync::Arc};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    nbt::{self, NamedTag, Tag, TagType},
    palette,
    world::{ChunkArea, ChunkPos, DimensionId, LoadedChunk, TARGET_DATA_VERSION},
};
use native_world::{
    block_light::LightBounds,
    generation_light::{LightChannel, QueuedLightEvent, QueuedSectionLightTracker},
    loaded::ChunkPos as RuntimePos,
};

fn document(order: &[i8]) -> NamedTag {
    let sections = order
        .iter()
        .map(|&y| {
            let mut fields = vec![("Y".into(), Tag::Byte(y))];
            if y == 1 || y == 2 {
                fields.push((
                    "BlockLight".into(),
                    Tag::ByteArray(vec![if y == 1 { 0x33 } else { 0x77 }; 2048]),
                ));
            }
            if y == -1 || y == 1 {
                fields.push((
                    "SkyLight".into(),
                    Tag::ByteArray(vec![if y == -1 { 0x11 } else { 0x55 }; 2048]),
                ));
            }
            Tag::Compound(fields)
        })
        .collect();
    NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("xPos".into(), Tag::Int(0)),
            ("zPos".into(), Tag::Int(0)),
            ("Status".into(), Tag::String("minecraft:full".into())),
            ("isLightOn".into(), Tag::Byte(1)),
            (
                "sections".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: sections,
                },
            ),
        ]),
    }
}

fn rust_trace(document: NamedTag, sky: bool) -> Result<String> {
    let position = ChunkPos { x: 0, z: 0 };
    let chunk = LoadedChunk {
        position,
        data_version: TARGET_DATA_VERSION,
        status: Some("minecraft:full".into()),
        sections: palette::decode_sections(&document.value)?,
        document: Arc::new(document),
    };
    let bounds = LightBounds::new(0, 32).context("light bounds invalid")?;
    let direct = event_trace(chunk.saved_light_events(bounds, sky)?)?;
    let area = ChunkArea {
        center: position,
        radius: 0,
        chunks: BTreeMap::from([(position, Arc::new(chunk))]),
        missing: Vec::new(),
    };
    let world = area.materialize(&DimensionId::parse("overworld")?)?;
    let events = QueuedSectionLightTracker::saved_chunk_events(
        &world,
        RuntimePos { x: 0, z: 0 },
        bounds,
        sky,
    )
    .context("saved light events unavailable")?;
    assert_eq!(direct, event_trace(events)?);
    Ok(direct)
}

fn event_trace(events: Vec<QueuedLightEvent>) -> Result<String> {
    events
        .into_iter()
        .map(|event| match event {
            QueuedLightEvent::Retain { retain: true, .. } => Ok("R".to_owned()),
            QueuedLightEvent::Queue {
                channel,
                section_y,
                bytes: Some(bytes),
                ..
            } => Ok(format!(
                "{}:{section_y}:{}",
                match channel {
                    LightChannel::Block => "B",
                    LightChannel::Sky => "S",
                },
                bytes[0]
            )),
            _ => anyhow::bail!("unexpected saved light event"),
        })
        .collect::<Result<Vec<_>>>()
        .map(|events| events.join(","))
}

#[test]
fn saved_section_order_survives_materialization_and_rejects_duplicates() -> Result<()> {
    let doc = document(&[1, -1, 0, 2]);
    assert_eq!(
        rust_trace(doc.clone(), true)?,
        "R,B:1:51,S:1:85,S:-1:17,B:2:119"
    );
    assert_eq!(rust_trace(doc.clone(), false)?, "R,B:1:51,B:2:119");
    let position = ChunkPos { x: 0, z: 0 };
    for wrong_position in [true, false] {
        let mut chunk = LoadedChunk {
            position,
            data_version: TARGET_DATA_VERSION,
            status: Some("minecraft:full".into()),
            sections: palette::decode_sections(&doc.value)?,
            document: Arc::new(doc.clone()),
        };
        if wrong_position {
            chunk.position.x += 1;
        } else {
            chunk.data_version -= 1;
        }
        assert!(
            chunk
                .saved_light_events(LightBounds::new(0, 32).unwrap(), true)
                .is_err()
        );
    }
    for changed_order in [true, false] {
        let mut sections = palette::decode_sections(&doc.value)?;
        if changed_order {
            sections.swap(0, 1);
        } else {
            sections[0].block_light.as_mut().unwrap()[0] ^= 1;
        }
        let mismatch = LoadedChunk {
            position,
            data_version: TARGET_DATA_VERSION,
            status: Some("minecraft:full".into()),
            sections,
            document: Arc::new(doc.clone()),
        };
        assert!(
            mismatch
                .saved_light_events(LightBounds::new(0, 32).unwrap(), true)
                .is_err()
        );
        let area = ChunkArea {
            center: position,
            radius: 0,
            chunks: BTreeMap::from([(position, Arc::new(mismatch))]),
            missing: Vec::new(),
        };
        let world = area.materialize(&DimensionId::parse("overworld")?)?;
        let runtime = RuntimePos { x: 0, z: 0 };
        assert!(world.saved_chunk_source(runtime).is_some());
        assert!(world.saved_section_order(runtime).is_none());
        assert!(
            QueuedSectionLightTracker::saved_chunk_events(
                &world,
                runtime,
                LightBounds::new(0, 32).context("light bounds invalid")?,
                true,
            )
            .is_none()
        );
    }
    let mut sections = palette::decode_sections(&doc.value)?;
    sections.push(sections[0].clone());
    let chunk = LoadedChunk {
        position,
        data_version: TARGET_DATA_VERSION,
        status: Some("minecraft:full".into()),
        sections,
        document: Arc::new(doc),
    };
    assert!(
        chunk
            .saved_light_events(LightBounds::new(0, 32).unwrap(), true)
            .is_err()
    );
    let area = ChunkArea {
        center: position,
        radius: 0,
        chunks: BTreeMap::from([(position, Arc::new(chunk))]),
        missing: Vec::new(),
    };
    assert!(area.materialize(&DimensionId::parse("overworld")?).is_err());
    Ok(())
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn saved_section_order_matches_java_26_3() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(native_resources::default_minecraft_dir)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .context("Java 25 home is missing")?
        .join("bin");
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_owned()];
    for library in manifest["libraries"]
        .as_array()
        .context("library list missing")?
    {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths)?;
    let source = temp.path().join("SavedSectionOrderOracle.java");
    std::fs::write(&source, include_str!("java/SavedSectionOrderOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    let mut inputs = Vec::new();
    let mut expected = Vec::new();
    let values = [-1, 0, 1, 2];
    for &a in &values {
        for &b in &values {
            for &c in &values {
                for &d in &values {
                    if [a, b, c, d]
                        .iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        != 4
                    {
                        continue;
                    }
                    let doc = document(&[a, b, c, d]);
                    let index = inputs.len();
                    let path = temp.path().join(format!("chunk-{index}.nbt"));
                    std::fs::write(&path, nbt::write(&doc)?)?;
                    inputs.push(path);
                    for sky in [false, true] {
                        expected.push(format!(
                            "TRACE|{index}|{sky}|{}",
                            rust_trace(doc.clone(), sky)?
                        ));
                    }
                }
            }
        }
    }
    assert_eq!(inputs.len(), 24);
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("SavedSectionOrderOracle")
        .args(&inputs)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let actual: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("TRACE|"))
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "Java output: {stdout}"
    );
    Ok(())
}
