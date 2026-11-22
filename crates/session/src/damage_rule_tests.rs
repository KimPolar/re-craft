use super::*;
use native_resources::packs::{ResourceId, ResourceProvider};

const TAGS: [&str; 4] = ["is_drowning", "is_fall", "is_fire", "is_freezing"];

struct MaskedTags(u8);

impl ResourceProvider for MaskedTags {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
        if folder == "tags/damage_type" {
            TAGS.iter().map(|tag| ResourceId::parse(tag)).collect()
        } else {
            Ok(Vec::new())
        }
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        for (index, tag) in TAGS.iter().enumerate() {
            if path == format!("data/minecraft/tags/damage_type/{tag}.json") {
                let value = if self.0 & (1 << index) != 0 {
                    br#"{"values":["minecraft:magic"]}"#.as_slice()
                } else {
                    br#"{"values":[]}"#.as_slice()
                };
                return Ok(Some(value.to_vec()));
            }
        }
        Ok(None)
    }
}

fn rules(enabled: u8) -> SurvivalRules {
    SurvivalRules {
        drowning_damage: enabled & 1 != 0,
        fall_damage: enabled & 2 != 0,
        fire_damage: enabled & 4 != 0,
        freeze_damage: enabled & 8 != 0,
        ..Default::default()
    }
}

fn tracker(tags: u8) -> FallTracker {
    let mut tracker = FallTracker::default();
    tracker.set_enchantments(Arc::new(
        OxygenEnchantments::load(&mut MaskedTags(tags)).unwrap(),
    ));
    tracker
}

#[test]
fn world_damage_rules_and_default_tags_are_respected() {
    let mut saved = native_persistence::world::FluidGameRules::default();
    use native_persistence::game_rules::RuleValue;
    for name in ["drowning_damage", "fire_damage", "freeze_damage"] {
        saved.set_value(name, RuleValue::Boolean(false)).unwrap();
    }
    saved.fall_damage = false;
    let rules = SurvivalRules::from_game_rules(native_persistence::world::Difficulty::Hard, &saved);
    let tracker = FallTracker::default();
    for damage in [
        "minecraft:drown",
        "minecraft:fall",
        "minecraft:ender_pearl",
        "minecraft:stalagmite",
        "minecraft:lava",
        "minecraft:in_fire",
        "minecraft:on_fire",
        "minecraft:hot_floor",
        "minecraft:freeze",
    ] {
        assert!(
            tracker.rule_prevents_damage(damage, rules).unwrap(),
            "{damage}"
        );
    }
    assert!(
        !tracker
            .rule_prevents_damage("minecraft:cactus", rules)
            .unwrap()
    );
}

#[test]
fn rejected_fire_damage_does_not_change_cooldown_health_equipment_or_random() {
    let mut inventory = PlayerInventory::default();
    let before_inventory = inventory.clone();
    let mut armor = crate::equipment_attributes::ArmorTracker::default();
    armor.refresh(&inventory).unwrap();
    let mut vitals = PlayerVitals::default();
    let mut cooldown = DamageCooldown::default();
    let mut random = native_core::random::LegacyRandom::new(42);
    let before_random = random.state();
    let outcome = FallTracker::default()
        .damage_with_equipment(
            4.0,
            "minecraft:lava",
            &mut inventory,
            &mut armor,
            &mut vitals,
            GameMode::Survival,
            SurvivalRules {
                fire_damage: false,
                ..Default::default()
            },
            &mut cooldown,
            &mut random,
            None,
        )
        .unwrap();
    assert_eq!(outcome, DamageOutcome::default());
    assert_eq!(vitals, PlayerVitals::default());
    assert_eq!(inventory, before_inventory);
    assert_eq!(cooldown, DamageCooldown::default());
    assert_eq!(random.state(), before_random);
}

#[test]
fn missing_damage_tags_are_empty_but_malformed_tags_are_rejected() {
    struct Tags(bool);
    impl ResourceProvider for Tags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            if self.0 && folder == "tags/damage_type" {
                Ok(vec![ResourceId::parse("is_drowning")?])
            } else {
                Ok(Vec::new())
            }
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(
                (self.0 && path.ends_with("tags/damage_type/is_drowning.json"))
                    .then(|| br#"{"values":[false]}"#.to_vec()),
            )
        }
    }
    let mut tracker = FallTracker::default();
    tracker.set_enchantments(Arc::new(
        OxygenEnchantments::load(&mut Tags(false)).unwrap(),
    ));
    assert!(
        !tracker
            .rule_prevents_damage("minecraft:magic", rules(0))
            .unwrap()
    );
    tracker.set_enchantments(Arc::new(OxygenEnchantments::load(&mut Tags(true)).unwrap()));
    assert!(
        tracker
            .rule_prevents_damage("minecraft:magic", rules(0))
            .is_err()
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn overlapping_damage_tags_match_java_player_rules() {
    use std::{path::PathBuf, process::Command};
    let game = std::env::var_os("MINECRAFT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
    let version = game.join("versions/26.3");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
    assert_eq!(manifest["id"], "26.3");
    let temp = tempfile::tempdir().unwrap();
    let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
    for library in manifest["libraries"].as_array().unwrap() {
        if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
            let path = game.join("libraries").join(path);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    let classpath = std::env::join_paths(paths).unwrap();
    let java = std::env::var_os("MINECRAFT_JAVA_HOME")
        .or_else(|| std::env::var_os("JAVA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
            "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"
        )).join("bin");
    let source = temp.path().join("PlayerDamageRulesOracle.java");
    let output = temp.path().join("rules.json");
    std::fs::write(
        &source,
        include_str!("../tests/java/PlayerDamageRulesOracle.java"),
    )
    .unwrap();
    let run = |command: &mut Command| {
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    };
    run(Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source));
    run(Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg("PlayerDamageRulesOracle")
        .arg(&output));
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    assert_eq!(rows.len(), 256);
    for row in rows {
        let tags = row["tags"].as_u64().unwrap() as u8;
        let enabled = row["enabled"].as_u64().unwrap() as u8;
        assert_eq!(
            tracker(tags)
                .rule_prevents_damage("minecraft:magic", rules(enabled))
                .unwrap(),
            row["blocked"].as_bool().unwrap(),
            "tags={tags} enabled={enabled}"
        );
    }
}
