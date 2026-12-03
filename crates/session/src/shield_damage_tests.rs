use super::*;
use crate::{equipment_attributes::ArmorTracker, inventory::ItemStack, survival::ItemUse};
use glam::DVec3;
use native_core::random::LegacyRandom;

fn shield(damage: i32, extra: Vec<(native_persistence::nbt::JavaString, Tag)>) -> ItemStack {
    let mut components = vec![("minecraft:damage".into(), Tag::Int(damage))];
    components.extend(extra);
    ItemStack::new("minecraft:shield".into(), 1, 1, Tag::Compound(components)).unwrap()
}

fn raised(hand: PlayerSlot, damage: i32) -> (Arc<PlayerInventory>, PlayerVitals, ItemUse) {
    let mut inventory = PlayerInventory::default();
    inventory.set_slot(hand, Some(shield(damage, vec![])));
    let mut inventory = Arc::new(inventory);
    let mut vitals = PlayerVitals::default();
    let mut usage = ItemUse::default();
    assert!(usage.start_hand(&mut inventory, hand, &mut vitals, GameMode::Survival));
    for _ in 0..5 {
        usage.tick(&mut inventory, &mut vitals, GameMode::Survival);
    }
    (inventory, vitals, usage)
}

fn shield_damage(inventory: &PlayerInventory, hand: PlayerSlot) -> Option<i32> {
    inventory.slot(hand).map(|item| {
        item.components()
            .get("minecraft:damage")
            .and_then(Tag::as_java_int)
            .unwrap_or(0)
    })
}

#[test]
fn shield_wear_keeps_use_active_and_rejected_hits_still_wear() {
    for hand in [PlayerSlot::Storage(0), PlayerSlot::Offhand] {
        let (mut inventory, mut vitals, mut usage) = raised(hand, 0);
        let mut armor = ArmorTracker::default();
        armor.refresh(&inventory).unwrap();
        let mut cooldown = DamageCooldown::default();
        let mut random = LegacyRandom::new(45);
        let hit = ShieldHit {
            hand,
            source_offset: Some(DVec3::Z),
            yaw_degrees: 0.0,
        };
        for expected in [5, 10] {
            assert_eq!(usage.blocking_hand_in(&inventory), Some(hand));
            let outcome = FallTracker::default()
                .damage_with_shield(
                    4.0,
                    "minecraft:mob_attack",
                    hit,
                    Arc::make_mut(&mut inventory),
                    &mut armor,
                    &mut vitals,
                    GameMode::Survival,
                    SurvivalRules::default(),
                    &mut cooldown,
                    &mut random,
                    None,
                )
                .unwrap();
            assert!(outcome.shield_used);
            assert!(!outcome.accepted);
            assert_eq!(outcome.fresh_hit, expected == 5);
            assert_eq!(outcome.blocked_damage, 4.0);
            assert_eq!(shield_damage(&inventory, hand), Some(expected));
            usage.update_blocking_item(hand, &inventory);
            usage.prepare(&mut inventory, &mut vitals, GameMode::Survival);
            assert_eq!(usage.blocking_hand_in(&inventory), Some(hand));
            assert_eq!(vitals.health, 20.0);
        }
        let result = FallTracker::default()
            .damage_with_shield(
                400.0,
                "minecraft:mob_attack",
                hit,
                Arc::make_mut(&mut inventory),
                &mut armor,
                &mut vitals,
                GameMode::Survival,
                SurvivalRules::default(),
                &mut cooldown,
                &mut random,
                None,
            )
            .unwrap();
        assert!(!result.accepted);
        assert_eq!(shield_damage(&inventory, hand), None);
        usage.update_blocking_item(hand, &inventory);
        assert!(!usage.is_active());
    }
}

#[test]
fn shield_wear_rolls_back_when_enchantment_is_unavailable() {
    let hand = PlayerSlot::Offhand;
    let mut inventory = PlayerInventory::default();
    let mut armor = ArmorTracker::default();
    armor.refresh(&inventory).unwrap();
    inventory.set_slot(
        hand,
        Some(shield(
            4,
            vec![(
                "minecraft:enchantments".into(),
                Tag::Compound(vec![("example:missing".into(), Tag::Int(1))]),
            )],
        )),
    );
    let original = inventory.clone();
    let mut vitals = PlayerVitals::default();
    let mut cooldown = DamageCooldown::default();
    let mut random = LegacyRandom::new(19);
    let random_state = random.state();
    let result = FallTracker::default().damage_with_shield(
        4.0,
        "minecraft:mob_attack",
        ShieldHit {
            hand,
            source_offset: Some(DVec3::Z),
            yaw_degrees: 0.0,
        },
        &mut inventory,
        &mut armor,
        &mut vitals,
        GameMode::Survival,
        SurvivalRules::default(),
        &mut cooldown,
        &mut random,
        None,
    );
    assert!(result.is_err());
    assert_eq!(inventory, original);
    assert_eq!(vitals, PlayerVitals::default());
    assert_eq!(cooldown, DamageCooldown::default());
    assert_eq!(random.state(), random_state);
}

#[test]
fn shield_bypass_uses_the_active_damage_type_tag() {
    use native_resources::packs::{ResourceId, ResourceProvider};
    struct Tags(Option<bool>);
    impl ResourceProvider for Tags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
            if folder == "tags/damage_type" && self.0.is_some() {
                Ok(vec![ResourceId::parse("minecraft:bypasses_shield")?])
            } else {
                Ok(vec![])
            }
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path == "data/minecraft/tags/damage_type/bypasses_shield.json" {
                Ok(self.0.map(|present| {
                    if present {
                        br#"{"values":["minecraft:cactus"]}"#.to_vec()
                    } else {
                        br#"{"values":[]}"#.to_vec()
                    }
                }))
            } else {
                Ok(None)
            }
        }
    }
    assert!(
        FallTracker::default()
            .shield_bypassed("minecraft:cactus")
            .unwrap()
    );
    assert!(
        FallTracker::default()
            .shield_bypassed("minecraft:on_fire")
            .unwrap()
    );
    assert!(
        !FallTracker::default()
            .shield_bypassed("minecraft:mob_attack")
            .unwrap()
    );
    for (tag, expected) in [(None, false), (Some(false), false), (Some(true), true)] {
        let mut tracker = FallTracker::default();
        tracker.set_enchantments(Arc::new(OxygenEnchantments::load(&mut Tags(tag)).unwrap()));
        assert_eq!(
            tracker.shield_bypassed("minecraft:cactus").unwrap(),
            expected
        );
    }
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn shield_damage_and_cooldown_match_java() {
    compare_shield_damage_oracle(
        include_str!("../tests/java/ShieldDamageOracle.java"),
        "ShieldDamageOracle",
        false,
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
fn shield_statistics_match_java_server() {
    compare_shield_damage_oracle(
        include_str!("../tests/java/ShieldStatisticsOracle.java"),
        "ShieldStatisticsOracle",
        true,
    );
}

#[cfg(target_os = "windows")]
fn compare_shield_damage_oracle(oracle: &str, class_name: &str, statistics: bool) {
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
    let source = temp.path().join(format!("{class_name}.java"));
    std::fs::write(&source, oracle).unwrap();
    let compiled = Command::new(java.join("javac.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let run = Command::new(java.join("java.exe"))
        .arg("-cp")
        .arg(&classpath)
        .arg(class_name)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let output = String::from_utf8(run.stdout).unwrap();
    let mut count = 0;
    for line in output.lines().filter(|line| line.starts_with("D ")) {
        let row: Vec<_> = line.split_whitespace().collect();
        assert_eq!(row.len(), if statistics { 26 } else { 22 }, "{line}");
        let elapsed: i32 = row[1].parse().unwrap();
        let yaw: f32 = row[2].parse().unwrap();
        let direction: usize = row[3].parse().unwrap();
        let amount: f32 = row[4].parse().unwrap();
        let initial: i32 = row[5].parse().unwrap();
        let initial_cooldown: i32 = row[6].parse().unwrap();
        let bypass: bool = row[7].parse().unwrap();
        let expected_accepted: bool = row[8].parse().unwrap();
        let expected_blocked: f32 = row[9].parse().unwrap();
        let expected_applied: f32 = row[10].parse().unwrap();
        let source = if bypass {
            "minecraft:cactus"
        } else {
            "minecraft:mob_attack"
        };
        let offset = [
            Some(DVec3::Z),
            Some(DVec3::X),
            Some(-DVec3::Z),
            Some(-DVec3::X),
            Some(DVec3::Y * 5.0),
            None,
        ][direction];
        let hand = PlayerSlot::Offhand;
        let mut inventory = PlayerInventory::default();
        inventory.set_slot(hand, Some(shield(initial, vec![])));
        let mut inventory = Arc::new(inventory);
        let mut vitals = PlayerVitals::default();
        let mut usage = ItemUse::default();
        assert!(usage.start_hand(&mut inventory, hand, &mut vitals, GameMode::Survival));
        for _ in 0..elapsed {
            usage.tick(&mut inventory, &mut vitals, GameMode::Survival);
        }
        let mut armor = ArmorTracker::default();
        armor.refresh(&inventory).unwrap();
        let mut cooldown = DamageCooldown {
            ticks: initial_cooldown,
            last_damage: 2.0,
        };
        let mut random = LegacyRandom::new(1234);
        let outcome = if let Some(hand) = usage.blocking_hand_in(&inventory) {
            FallTracker::default().damage_with_shield(
                amount,
                source,
                ShieldHit {
                    hand,
                    source_offset: offset,
                    yaw_degrees: yaw,
                },
                Arc::make_mut(&mut inventory),
                &mut armor,
                &mut vitals,
                GameMode::Survival,
                SurvivalRules::default(),
                &mut cooldown,
                &mut random,
                None,
            )
        } else {
            FallTracker::default().damage_with_equipment(
                amount,
                source,
                Arc::make_mut(&mut inventory),
                &mut armor,
                &mut vitals,
                GameMode::Survival,
                SurvivalRules::default(),
                &mut cooldown,
                &mut random,
                None,
            )
        }
        .unwrap();
        assert_eq!(outcome.accepted, expected_accepted, "{line}");
        assert!(
            (outcome.blocked_damage - expected_blocked).abs() < 0.0001,
            "{line}"
        );
        let processed = expected_applied >= 0.0;
        assert_eq!(outcome.fresh_hit || outcome.accepted, processed, "{line}");
        if processed {
            assert!(
                (outcome.health_damage - expected_applied).abs() < 0.0001,
                "{line}"
            );
        }
        assert_eq!(cooldown.ticks, row[11].parse::<i32>().unwrap(), "{line}");
        assert!(
            (cooldown.last_damage - row[12].parse::<f32>().unwrap()).abs() < 0.0001,
            "{line}"
        );
        assert_eq!(outcome.fresh_hit, row[13] == "10", "{line}");
        assert_eq!(
            shield_damage(&inventory, hand).unwrap_or(-1),
            row[14].parse::<i32>().unwrap(),
            "{line}"
        );
        assert_eq!(outcome.shield_used, row[15] == "1", "{line}");
        assert_eq!(inventory.slot(hand).is_none(), row[16] == "1", "{line}");
        if statistics {
            use native_persistence::statistics::{PlayerStatistics, StatisticType};
            let uuid = [1, 2, 3, 4];
            let mut tracked = crate::player_statistics::SessionStatistics::new(
                uuid,
                PlayerStatistics::read(None).unwrap(),
            )
            .unwrap();
            if outcome.shield_used {
                tracked
                    .shield_hit(Some(uuid), outcome, inventory.slot(hand).is_none())
                    .unwrap();
            }
            for (index, kind, id) in [
                (22, StatisticType::Used, "shield"),
                (23, StatisticType::Broken, "shield"),
                (24, StatisticType::Custom, "damage_blocked_by_shield"),
            ] {
                assert_eq!(
                    tracked.data.value(kind, id).unwrap(),
                    row[index].parse::<i32>().unwrap(),
                    "{line}"
                );
            }
            let draft = tracked.data.draft().unwrap().unwrap_or_default();
            assert_eq!(
                String::from_utf8_lossy(&draft).contains("minecraft:damage_blocked_by_shield"),
                row[25] == "1",
                "{line}"
            );
        }
        count += 1;
    }
    assert_eq!(count, if statistics { 8448 } else { 3840 });
}
