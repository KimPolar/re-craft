use super::*;
use native_resources::{
    heightmap_tags::HeightmapTags,
    packs::{ResourceProvider, ResourceStack},
};
use std::{path::PathBuf, process::Command};

struct SnowData(bool);

impl ResourceProvider for SnowData {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        if path != "data/minecraft/tags/block/snow.json" {
            return Ok(None);
        }
        let values = if self.0 {
            vec!["minecraft:stone", "minecraft:water", "minecraft:snow"]
        } else {
            Vec::new()
        };
        Ok(Some(serde_json::to_vec(
            &serde_json::json!({"values": values}),
        )?))
    }
}

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn template_snowy_edges_match_java_and_active_tags() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let mut resources = ResourceStack::open(&game)?;
    let registry = resources.vanilla_generated_block_registry()?;
    let ids = resources.vanilla_block_ids()?;
    let motion = HeightmapTags::load(&mut resources, &ids)?;
    let mut update_tags = PortalUpdateTags::load(&mut resources, &ids)?;
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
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
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
            )
        })
        .join("bin");
    let source = temp.path().join("GeneratedSnowyShapeOracle.java");
    std::fs::write(
        &source,
        include_str!("../../../tests/java/GeneratedSnowyShapeOracle.java"),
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
        .arg(&classpath)
        .arg("GeneratedSnowyShapeOracle")
        .output()?;
    ensure!(
        output.status.success(),
        "Java oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout)?;
    let mut lines = output
        .lines()
        .skip_while(|line| *line != "BEGIN_RESULT")
        .skip(1);
    let (mut terrain, tags, _, _) = super::super::tests::fixture();
    let writable = terrain.snapshot().chunks.keys().copied().collect();
    let mut region = terrain.decoration_region(&tags, &motion, writable)?;
    let mut cases = 0;
    let mut active = None;
    for line in lines.by_ref().take_while(|line| *line != "END_RESULT") {
        let fields: Vec<_> = line.split_whitespace().collect();
        ensure!(fields.len() == 7, "invalid Java snowy shape record");
        let tagged = fields[0].parse::<bool>()?;
        if active != Some(tagged) {
            update_tags.neighbor_tags = Arc::new(OreBlockTags::load(
                &mut SnowData(tagged),
                &ids,
                &BTreeSet::from([ResourceId::parse("minecraft:snow")?]),
            )?);
            active = Some(tagged);
        }
        let (name, mut properties) =
            registry.resolve(&serde_json::json!(format!("minecraft:{}", fields[1])))?;
        properties.insert("snowy".into(), fields[2].into());
        let state = BlockState { name, properties };
        let direction = match fields[3] {
            "down" => [0, -1, 0],
            "up" => [0, 1, 0],
            "north" => [0, 0, -1],
            "south" => [0, 0, 1],
            "west" => [-1, 0, 0],
            "east" => [1, 0, 0],
            _ => anyhow::bail!("invalid direction"),
        };
        let (name, properties) =
            registry.resolve(&serde_json::json!(format!("minecraft:{}", fields[4])))?;
        let neighbor = BlockState { name, properties };
        let pos = [4, 7, 4];
        region.set_proto_block(pos, &state)?;
        let mut world = PortalTemplateRegion {
            inner: super::super::jigsaw::JigsawRegion {
                region: &mut region,
                registry: &registry,
            },
            wall_tags: &update_tags,
            temporary_jigsaws: BTreeSet::new(),
        };
        let neighbor_pos = std::array::from_fn(|axis| pos[axis] + direction[axis]);
        let actual = ShapeEdgeWorld::update_shape(
            &mut world,
            pos,
            &state,
            direction,
            neighbor_pos,
            &neighbor,
        )?;
        assert_eq!(actual.properties["snowy"], fields[5], "{line}");
        if actual != state {
            ShapeEdgeWorld::set_block(
                &mut world,
                pos,
                &actual,
                if cases % 2 == 0 { 2 } else { 18 },
            )?;
            assert_eq!(
                JigsawPlacementWorld::block(&mut world, pos)?,
                actual,
                "{line}"
            );
        }
        cases += 1;
    }
    ensure!(cases == 216, "incomplete Java snowy shape results: {cases}");
    Ok(())
}
