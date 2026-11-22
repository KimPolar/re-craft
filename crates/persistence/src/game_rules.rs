//! Java 26.3 game-rule definitions and values used by world creation.
//!
//! The rules consumed by the current simulation remain in `FluidGameRules`.
//! Other values are retained here so a new world's settings are not lost.

use anyhow::{Result, bail, ensure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleValue {
    Boolean(bool),
    Integer(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleKind {
    Boolean { default: bool },
    Integer { default: i32, min: i32, max: i32 },
}

impl RuleKind {
    pub const fn default_value(self) -> RuleValue {
        match self {
            Self::Boolean { default } => RuleValue::Boolean(default),
            Self::Integer { default, .. } => RuleValue::Integer(default),
        }
    }

    pub const fn accepts(self, value: RuleValue) -> bool {
        match (self, value) {
            (Self::Boolean { .. }, RuleValue::Boolean(_)) => true,
            (Self::Integer { min, max, .. }, RuleValue::Integer(value)) => {
                value >= min && value <= max
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuleDefinition {
    pub name: &'static str,
    pub category: &'static str,
    pub kind: RuleKind,
    /// Additional vanilla feature required to make this rule available.
    pub required_feature: Option<&'static str>,
}

impl RuleDefinition {
    /// Parse a complete integer using the same token characters and bounds as
    /// Java's Brigadier-backed game-rule editor.
    pub fn parse_integer(&self, text: &str) -> Option<i32> {
        if !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-')
        {
            return None;
        }
        let value = text.parse::<i32>().ok()?;
        self.kind
            .accepts(RuleValue::Integer(value))
            .then_some(value)
    }
}

macro_rules! boolean {
    ($name:literal, $category:literal, $default:literal) => {
        RuleDefinition {
            name: $name,
            category: $category,
            kind: RuleKind::Boolean { default: $default },
            required_feature: None,
        }
    };
}

macro_rules! integer {
    ($name:literal, $category:literal, $default:literal, $min:literal, $max:expr) => {
        RuleDefinition {
            name: $name,
            category: $category,
            kind: RuleKind::Integer {
                default: $default,
                min: $min,
                max: $max,
            },
            required_feature: None,
        }
    };
}

/// The built-in registry, including rules gated by vanilla experiment flags.
/// UI descriptions and translations are read from the installed game assets.
pub const RULES: &[RuleDefinition] = &[
    boolean!("advance_time", "updates", true),
    boolean!("advance_weather", "updates", true),
    boolean!("allow_entering_nether_using_portals", "misc", true),
    boolean!("block_drops", "drops", true),
    boolean!("block_explosion_drop_decay", "drops", true),
    boolean!("command_block_output", "chat", true),
    boolean!("command_blocks_work", "misc", true),
    boolean!("drowning_damage", "player", true),
    boolean!("elytra_movement_check", "player", true),
    boolean!("ender_pearls_vanish_on_death", "player", true),
    boolean!("entity_drops", "drops", true),
    boolean!("fall_damage", "player", true),
    boolean!("fire_damage", "player", true),
    integer!(
        "fire_spread_radius_around_player",
        "updates",
        128,
        -1,
        i32::MAX
    ),
    boolean!("forgive_dead_players", "mobs", true),
    boolean!("freeze_damage", "player", true),
    boolean!("global_sound_events", "misc", true),
    boolean!("immediate_respawn", "player", false),
    boolean!("keep_inventory", "player", false),
    boolean!("lava_source_conversion", "updates", false),
    boolean!("limited_crafting", "player", false),
    boolean!("locator_bar", "player", true),
    boolean!("log_admin_commands", "chat", true),
    integer!("max_block_modifications", "misc", 32768, 1, i32::MAX),
    integer!("max_command_forks", "misc", 65536, 0, i32::MAX),
    integer!("max_command_sequence_length", "misc", 65536, 0, i32::MAX),
    integer!("max_entity_cramming", "mobs", 24, 0, i32::MAX),
    RuleDefinition {
        name: "max_minecart_speed",
        category: "misc",
        kind: RuleKind::Integer {
            default: 8,
            min: 1,
            max: 1000,
        },
        required_feature: Some("minecraft:minecart_improvements"),
    },
    integer!("max_snow_accumulation_height", "updates", 1, 0, 8),
    boolean!("mob_drops", "drops", true),
    boolean!("mob_explosion_drop_decay", "drops", true),
    boolean!("mob_griefing", "mobs", true),
    boolean!("natural_health_regeneration", "player", true),
    boolean!("player_movement_check", "player", true),
    integer!(
        "players_nether_portal_creative_delay",
        "player",
        0,
        0,
        i32::MAX
    ),
    integer!(
        "players_nether_portal_default_delay",
        "player",
        80,
        0,
        i32::MAX
    ),
    integer!("players_sleeping_percentage", "player", 100, 0, i32::MAX),
    boolean!("projectiles_can_break_blocks", "drops", true),
    boolean!("pvp", "player", true),
    boolean!("raids", "mobs", true),
    integer!("random_tick_speed", "updates", 3, 0, i32::MAX),
    boolean!("reduced_debug_info", "misc", false),
    integer!("respawn_radius", "player", 10, 0, i32::MAX),
    boolean!("send_command_feedback", "chat", true),
    boolean!("show_advancement_messages", "chat", true),
    boolean!("show_death_messages", "chat", true),
    boolean!("spawn_mobs", "spawning", true),
    boolean!("spawn_monsters", "spawning", true),
    boolean!("spawn_patrols", "spawning", true),
    boolean!("spawn_phantoms", "spawning", true),
    boolean!("spawn_wandering_traders", "spawning", true),
    boolean!("spawn_wardens", "spawning", true),
    boolean!("spawner_blocks_work", "misc", true),
    boolean!("spectators_generate_chunks", "player", true),
    boolean!("spread_vines", "updates", true),
    boolean!("tnt_explodes", "misc", true),
    boolean!("tnt_explosion_drop_decay", "drops", false),
    boolean!("universal_anger", "mobs", false),
    boolean!("water_source_conversion", "updates", true),
];

pub fn definition(name: &str) -> Option<(usize, &'static RuleDefinition)> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    RULES.iter().enumerate().find(|(_, rule)| rule.name == name)
}

/// Values not yet represented by a dedicated simulation field. Only changed
/// values are written, leaving all other rules at Java's defaults.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdditionalRules {
    changed: u64,
    values: [i32; RULES.len()],
}

impl Default for AdditionalRules {
    fn default() -> Self {
        Self {
            changed: 0,
            values: [0; RULES.len()],
        }
    }
}

impl AdditionalRules {
    pub(crate) fn get(&self, index: usize, rule: &RuleDefinition) -> RuleValue {
        if self.changed & (1_u64 << index) == 0 {
            return rule.kind.default_value();
        }
        match rule.kind {
            RuleKind::Boolean { .. } => RuleValue::Boolean(self.values[index] != 0),
            RuleKind::Integer { .. } => RuleValue::Integer(self.values[index]),
        }
    }

    pub(crate) fn set(
        &mut self,
        index: usize,
        rule: &RuleDefinition,
        value: RuleValue,
    ) -> Result<()> {
        ensure!(
            index < self.values.len() && index < u64::BITS as usize,
            "too many game rules"
        );
        ensure!(
            rule.kind.accepts(value),
            "invalid value for game rule {}",
            rule.name
        );
        let bit = 1_u64 << index;
        if value == rule.kind.default_value() {
            self.changed &= !bit;
            self.values[index] = 0;
        } else {
            self.changed |= bit;
            self.values[index] = match value {
                RuleValue::Boolean(value) => i32::from(value),
                RuleValue::Integer(value) => value,
            };
        }
        Ok(())
    }

    pub(crate) fn changed(&self, index: usize) -> bool {
        index < self.values.len() && self.changed & (1_u64 << index) != 0
    }
}

impl crate::world::FluidGameRules {
    pub fn value(&self, name: &str) -> Option<RuleValue> {
        let (index, rule) = definition(name)?;
        use RuleValue::{Boolean as B, Integer as I};
        Some(match rule.name {
            "advance_time" => B(self.advance_time),
            "advance_weather" => B(self.advance_weather),
            "block_drops" => B(self.block_drops),
            "entity_drops" => B(self.entity_drops),
            "fall_damage" => B(self.fall_damage),
            "fire_spread_radius_around_player" => I(self.fire_spread_radius_around_player),
            "immediate_respawn" => B(self.immediate_respawn),
            "keep_inventory" => B(self.keep_inventory),
            "lava_source_conversion" => B(self.lava_source_conversion),
            "natural_health_regeneration" => B(self.natural_health_regeneration),
            "random_tick_speed" => I(self.random_tick_speed),
            "respawn_radius" => I(self.respawn_radius),
            "show_death_messages" => B(self.show_death_messages),
            "spawn_mobs" => B(self.spawn_mobs),
            "spectators_generate_chunks" => B(self.spectators_generate_chunks),
            "water_source_conversion" => B(self.water_source_conversion),
            _ => self.additional.get(index, rule),
        })
    }

    /// Apply one known rule only after validating its type and Java command range.
    pub fn set_value(&mut self, name: &str, value: RuleValue) -> Result<()> {
        let (index, rule) =
            definition(name).ok_or_else(|| anyhow::anyhow!("unknown game rule {name}"))?;
        ensure!(
            rule.kind.accepts(value),
            "invalid value for game rule {}",
            rule.name
        );
        use RuleValue::{Boolean as B, Integer as I};
        match (rule.name, value) {
            ("advance_time", B(v)) => self.advance_time = v,
            ("advance_weather", B(v)) => self.advance_weather = v,
            ("block_drops", B(v)) => self.block_drops = v,
            ("entity_drops", B(v)) => self.entity_drops = v,
            ("fall_damage", B(v)) => self.fall_damage = v,
            ("fire_spread_radius_around_player", I(v)) => self.fire_spread_radius_around_player = v,
            ("immediate_respawn", B(v)) => self.immediate_respawn = v,
            ("keep_inventory", B(v)) => self.keep_inventory = v,
            ("lava_source_conversion", B(v)) => self.lava_source_conversion = v,
            ("natural_health_regeneration", B(v)) => self.natural_health_regeneration = v,
            ("random_tick_speed", I(v)) => self.random_tick_speed = v,
            ("respawn_radius", I(v)) => self.respawn_radius = v,
            ("show_death_messages", B(v)) => self.show_death_messages = v,
            ("spawn_mobs", B(v)) => self.spawn_mobs = v,
            ("spectators_generate_chunks", B(v)) => self.spectators_generate_chunks = v,
            ("water_source_conversion", B(v)) => self.water_source_conversion = v,
            _ => self.additional.set(index, rule, value)?,
        }
        Ok(())
    }

    /// Check that edited experimental rules are available in the selected pack stack.
    pub fn validate_features(&self, enabled_features: &[String]) -> Result<()> {
        for (index, rule) in RULES.iter().enumerate() {
            if self.additional.changed(index)
                && let Some(feature) = rule.required_feature
                && !enabled_features.iter().any(|enabled| enabled == feature)
            {
                bail!("game rule {} requires feature {feature}", rule.name);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::FluidGameRules;
    use std::collections::BTreeSet;

    #[test]
    fn definitions_are_unique_and_default_values_match_the_session() {
        assert_eq!(RULES.len(), 59);
        assert!(RULES.len() <= u64::BITS as usize);
        let mut names = BTreeSet::new();
        let rules = FluidGameRules::default();
        for rule in RULES {
            assert!(names.insert(rule.name), "duplicate rule {}", rule.name);
            assert!(rule.kind.accepts(rule.kind.default_value()));
            assert_eq!(rules.value(rule.name), Some(rule.kind.default_value()));
        }
    }

    #[test]
    fn edited_values_are_validated_and_restoring_defaults_clears_overrides() {
        let mut rules = FluidGameRules::default();
        for rule in RULES {
            let changed = match rule.kind {
                RuleKind::Boolean { default } => RuleValue::Boolean(!default),
                RuleKind::Integer { default, min, max } => {
                    RuleValue::Integer(if default < max { default + 1 } else { min })
                }
            };
            rules.set_value(rule.name, changed).unwrap();
            assert_eq!(rules.value(rule.name), Some(changed));
            let before = rules;
            let wrong_type = match rule.kind {
                RuleKind::Boolean { .. } => RuleValue::Integer(0),
                RuleKind::Integer { .. } => RuleValue::Boolean(false),
            };
            assert!(rules.set_value(rule.name, wrong_type).is_err());
            assert_eq!(rules, before);
            rules
                .set_value(rule.name, rule.kind.default_value())
                .unwrap();
        }
        assert_eq!(rules, FluidGameRules::default());
        assert!(
            rules
                .set_value("example:unknown", RuleValue::Boolean(true))
                .is_err()
        );
        assert!(
            rules
                .set_value("max_snow_accumulation_height", RuleValue::Integer(9))
                .is_err()
        );
    }

    #[test]
    fn experimental_overrides_require_their_feature() {
        let mut rules = FluidGameRules::default();
        rules
            .set_value("max_minecart_speed", RuleValue::Integer(9))
            .unwrap();
        assert!(rules.validate_features(&[]).is_err());
        assert!(
            rules
                .validate_features(&["minecraft:minecart_improvements".into()])
                .is_ok()
        );
        rules
            .set_value("max_minecart_speed", RuleValue::Integer(8))
            .unwrap();
        assert!(rules.validate_features(&[]).is_ok());
    }
}
