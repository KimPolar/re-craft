use anyhow::{Context, Result, ensure};
use native_persistence::{
    nbt::{self, Tag, TagType},
    shipwreck_source::{SavedShipwreckMove, draft_saved_shipwreck_start},
    world::ChunkPos,
};
use native_resources::packs::ResourceId;
use serde_json::Value;
use std::{path::PathBuf, process::Command};

fn canonical(tag: Tag) -> Tag {
    match tag {
        Tag::Compound(fields) => {
            let mut fields: Vec<_> = fields
                .into_iter()
                .map(|(key, value)| (key, canonical(value)))
                .collect();
            fields.sort_by(|a, b| a.0.0.cmp(&b.0.0));
            Tag::Compound(fields)
        }
        Tag::List {
            element_type,
            values,
        } => Tag::List {
            element_type,
            values: values.into_iter().map(canonical).collect(),
        },
        value => value,
    }
}

#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn saved_shipwreck_height_draft_matches_java() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let _verified = native_resources::packs::ResourceStack::open(&game)?;
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
        .join("bin");
    let temp = tempfile::tempdir()?;
    let version = game.join("versions/26.3");
    let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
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
    let source = temp.path().join("SavedShipwreckHeightOracle.java");
    std::fs::write(
        &source,
        include_str!("java/SavedShipwreckHeightOracle.java"),
    )?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let output = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(classpath)
        .arg("SavedShipwreckHeightOracle")
        .arg(temp.path())
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let sizes = [[7, 4, 5], [16, 8, 18], [32, 4, 5], [5, 32, 3]];
    for i in 0..64 {
        let read = |name: &str| -> Result<Tag> {
            Ok(nbt::read(&std::fs::read(temp.path().join(format!("{name}-{i}.nbt")))?)?.value)
        };
        let before = read("before")?;
        let after = read("after")?;
        let again = read("after2")?;
        assert_eq!(
            canonical(after.clone()),
            canonical(again),
            "second pass {i}"
        );
        let Tag::Int(y) = after.get("TPY").context("Java height missing")? else {
            anyhow::bail!("Java height has the wrong type")
        };
        let position = if i % 2 == 0 {
            ChunkPos { x: -2, z: 3 }
        } else {
            ChunkPos { x: 3, z: -4 }
        };
        let start = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:shipwreck".into())),
            ("ChunkX".into(), Tag::Int(position.x)),
            ("ChunkZ".into(), Tag::Int(position.z)),
            ("references".into(), Tag::Int(4)),
            ("future".into(), Tag::String("preserve".into())),
            (
                "Children".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![before],
                },
            ),
        ]);
        let original = start.clone();
        let change = SavedShipwreckMove {
            structure_id: ResourceId::parse("minecraft:shipwreck")?,
            template_size: sizes[(i / 8) % sizes.len()],
            new_y: *y,
        };
        let draft = draft_saved_shipwreck_start(&start, position, &change)?;
        assert_eq!(start, original);
        assert_eq!(draft.get("future"), Some(&Tag::String("preserve".into())));
        let Some(Tag::List { values, .. }) = draft.get("Children") else {
            anyhow::bail!("shipwreck pieces missing")
        };
        assert_eq!(canonical(values[0].clone()), canonical(after), "case {i}");
        assert!(draft_saved_shipwreck_start(&draft, position, &change).is_err());
    }
    Ok(())
}
