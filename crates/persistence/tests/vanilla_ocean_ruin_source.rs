use anyhow::{Context, Result, ensure};
use native_persistence::{
    nbt::{self, Tag, TagType},
    ocean_ruin_source::{
        SavedOceanRuinMove, SavedOceanRuinPieceMove, draft_saved_ocean_ruin_start,
    },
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
fn saved_ocean_ruin_heights_match_repeated_java_postprocessing() -> Result<()> {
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
    let source = temp.path().join("SavedOceanRuinHeightOracle.java");
    std::fs::write(
        &source,
        include_str!("java/SavedOceanRuinHeightOracle.java"),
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
        .arg("SavedOceanRuinHeightOracle")
        .arg(temp.path())
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let sizes = [[7, 4, 5], [16, 3, 9]];
    for i in 0..32 {
        let read = |name: &str| -> Result<Tag> {
            Ok(nbt::read(&std::fs::read(temp.path().join(name))?)?.value)
        };
        let before = read(&format!("before-{i}.nbt"))?;
        let position = if i % 2 == 0 {
            ChunkPos { x: -2, z: 3 }
        } else {
            ChunkPos { x: 3, z: -4 }
        };
        let mut start = Tag::Compound(vec![
            ("id".into(), Tag::String("example:ruin".into())),
            ("ChunkX".into(), Tag::Int(position.x)),
            ("ChunkZ".into(), Tag::Int(position.z)),
            ("references".into(), Tag::Int(4)),
            ("future".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
            (
                "Children".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![before.clone(), before.clone()],
                },
            ),
        ]);
        for step in 0..3 {
            let after = read(&format!("step-{i}-{step}.nbt"))?;
            let Tag::Int(y) = after.get("TPY").context("Java height missing")? else {
                anyhow::bail!("Java height has the wrong type")
            };
            let old = start.clone();
            let change = SavedOceanRuinMove {
                structure_id: ResourceId::parse("example:ruin")?,
                pieces: vec![SavedOceanRuinPieceMove {
                    index: 0,
                    template_size: sizes[(i / 16) % sizes.len()],
                    new_y: *y,
                }],
            };
            start = draft_saved_ocean_ruin_start(&old, position, &change)?;
            let Some(Tag::List { values, .. }) = start.get("Children") else {
                anyhow::bail!("ruin pieces missing")
            };
            assert_eq!(
                canonical(values[0].clone()),
                canonical(after),
                "case {i} step {step}"
            );
            assert!(values[1].exact_eq(&before));
            assert!(
                matches!(start.get("future"), Some(Tag::Float(value)) if value.to_bits() == 0x7fc0_0001)
            );
        }
        let Some(Tag::List { values, .. }) = start.get("Children") else {
            unreachable!()
        };
        assert_eq!(
            canonical(values[0].clone()),
            canonical(before),
            "reverted case {i}"
        );
    }
    Ok(())
}
