use anyhow::{Context, Result, ensure};
use native_persistence::{
    game_rules::{RULES, RuleKind, RuleValue},
    nbt,
    world::FluidGameRules,
};
use std::{path::PathBuf, process::Command};

#[test]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn definitions_and_edited_values_match_java_26_3() -> Result<()> {
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
    ensure!(manifest["id"] == "26.3", "unexpected Minecraft version");
    let temp = tempfile::tempdir()?;
    let mut rules = FluidGameRules::default();
    let mut entries = Vec::new();
    for rule in RULES {
        let mut entry = serde_json::json!({
            "name": rule.name,
            "category": rule.category,
            "feature": rule.required_feature,
        });
        let changed = match rule.kind {
            RuleKind::Boolean { default } => {
                entry["kind"] = "boolean".into();
                entry["default"] = default.into();
                entry["changed"] = (!default).into();
                RuleValue::Boolean(!default)
            }
            RuleKind::Integer { default, min, max } => {
                let changed = if default < max { default + 1 } else { min };
                entry["kind"] = "integer".into();
                entry["default"] = default.into();
                entry["changed"] = changed.into();
                entry["min"] = min.into();
                entry["max"] = max.into();
                let examples = [
                    "".to_owned(),
                    "-".to_owned(),
                    "+1".to_owned(),
                    "01".to_owned(),
                    "-0".to_owned(),
                    "1.0".to_owned(),
                    " 1".to_owned(),
                    "1 ".to_owned(),
                    "2147483648".to_owned(),
                    "-2147483649".to_owned(),
                    min.to_string(),
                    max.to_string(),
                    default.to_string(),
                ];
                entry["examples"] = examples.into_iter().map(|text| {
                    serde_json::json!({"value": rule.parse_integer(&text), "text": text})
                }).collect();
                RuleValue::Integer(changed)
            }
        };
        rules.set_value(rule.name, changed)?;
        entries.push(entry);
    }
    let definitions = temp.path().join("rules.json");
    let data = temp.path().join("rules.nbt");
    std::fs::write(&definitions, serde_json::to_vec(&entries)?)?;
    std::fs::write(&data, nbt::write(&rules.new_world_document()?)?)?;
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
    let source = temp.path().join("AllGameRulesOracle.java");
    std::fs::write(&source, include_str!("java/AllGameRulesOracle.java"))?;
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()?;
    ensure!(
        compiled.status.success(),
        "Java compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let checked = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("AllGameRulesOracle")
        .arg(definitions)
        .arg(data)
        .output()?;
    ensure!(
        checked.status.success(),
        "Java game-rule comparison failed: {}\n{}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    Ok(())
}
