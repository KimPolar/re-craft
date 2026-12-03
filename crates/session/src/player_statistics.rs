//! Player statistics that remain bound to the loaded player's source file.

use anyhow::{Result, ensure};
use native_persistence::{
    scoreboard::Scoreboard,
    statistics::{PlayerStatistics, StatisticType},
};

use crate::fall::DamageOutcome;

type Award = (StatisticType, &'static str, i32);

fn shield_awards(outcome: DamageOutcome, broke: bool) -> Result<([Award; 3], usize)> {
    ensure!(outcome.shield_used, "shield was not used");
    let mut awards = [(StatisticType::Used, "minecraft:shield", 1); 3];
    let mut count = 1;
    if broke {
        awards[count] = (StatisticType::Broken, "minecraft:shield", 1);
        count += 1;
    }
    if (outcome.accepted || outcome.fresh_hit)
        && outcome.blocked_damage > 0.0
        && outcome.blocked_damage < 3.4028235e37_f32
    {
        awards[count] = (
            StatisticType::Custom,
            "minecraft:damage_blocked_by_shield",
            (outcome.blocked_damage * 10.0_f32).round() as i32,
        );
        count += 1;
    }
    Ok((awards, count))
}

/// `ItemStack.mineBlock` awards a tool-use statistic before the block's
/// `playerDestroy` callback awards its mined statistic.
fn mining_awards<'a>(
    block: &'a str,
    used_tool: Option<&'a str>,
) -> Vec<(StatisticType, &'a str, i32)> {
    let mut awards = Vec::with_capacity(2);
    if let Some(tool) = used_tool {
        awards.push((StatisticType::Used, tool, 1));
    }
    awards.push((StatisticType::Mined, block, 1));
    awards
}

#[derive(Clone)]
pub(crate) struct SessionScoreboard {
    uuid: [i32; 4],
    owner: Option<String>,
    pub(crate) data: Scoreboard,
    valid: bool,
}

impl SessionScoreboard {
    pub(crate) fn new(uuid: [i32; 4], owner: Option<String>, data: Scoreboard) -> Result<Self> {
        ensure!(
            !data.is_dirty(),
            "scoreboard source already contains changes"
        );
        ensure!(owner.as_deref() != Some(""), "scoreboard owner is empty");
        Ok(Self {
            uuid,
            owner,
            data,
            valid: true,
        })
    }

    pub(crate) fn validate(&self, uuid: Option<[i32; 4]>) -> Result<()> {
        ensure!(self.valid, "scoreboard statistics could not be tracked");
        ensure!(
            uuid == Some(self.uuid),
            "scoreboard belongs to another player"
        );
        Ok(())
    }

    pub(crate) fn is_valid(&self) -> bool {
        self.valid
    }

    pub(crate) fn shield_hit(
        &mut self,
        uuid: Option<[i32; 4]>,
        outcome: DamageOutcome,
        broke: bool,
    ) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            let (awards, count) = shield_awards(outcome, broke)?;
            self.data.award(self.owner.as_deref(), &awards[..count])
        });
        if result.is_err() {
            self.valid = false;
        }
        result
    }

    pub(crate) fn mined_block(
        &mut self,
        uuid: Option<[i32; 4]>,
        block: &str,
        used_tool: Option<&str>,
    ) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            self.data
                .award(self.owner.as_deref(), &mining_awards(block, used_tool))
        });
        if result.is_err() {
            self.valid = false;
        }
        result
    }
}

#[derive(Clone)]
pub(crate) struct SessionStatistics {
    pub(crate) uuid: [i32; 4],
    pub(crate) data: PlayerStatistics,
    valid: bool,
}

impl SessionStatistics {
    pub(crate) fn new(uuid: [i32; 4], data: PlayerStatistics) -> Result<Self> {
        ensure!(
            !data.is_dirty(),
            "statistics source already contains changes"
        );
        Ok(Self {
            uuid,
            data,
            valid: true,
        })
    }

    pub(crate) fn validate(&self, uuid: Option<[i32; 4]>) -> Result<()> {
        ensure!(self.valid, "player statistics could not be tracked");
        ensure!(
            uuid == Some(self.uuid),
            "statistics belong to another player"
        );
        Ok(())
    }

    pub(crate) fn is_valid(&self) -> bool {
        self.valid
    }

    /// In vanilla, shield use and break awards happen before the hurt cooldown
    /// check. Blocked damage is awarded only after that check accepts the hit.
    pub(crate) fn shield_hit(
        &mut self,
        uuid: Option<[i32; 4]>,
        outcome: DamageOutcome,
        broke: bool,
    ) -> Result<()> {
        let result = self.shield_hit_inner(uuid, outcome, broke);
        if result.is_err() {
            self.valid = false;
        }
        result
    }

    pub(crate) fn mined_block(
        &mut self,
        uuid: Option<[i32; 4]>,
        block: &str,
        used_tool: Option<&str>,
    ) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            let awards = mining_awards(block, used_tool);
            for &(kind, value, _) in &awards {
                self.data.value(kind, value)?;
            }
            for (kind, value, amount) in awards {
                self.data.increment(kind, value, amount)?;
            }
            Ok(())
        });
        if result.is_err() {
            self.valid = false;
        }
        result
    }

    fn shield_hit_inner(
        &mut self,
        uuid: Option<[i32; 4]>,
        outcome: DamageOutcome,
        broke: bool,
    ) -> Result<()> {
        self.validate(uuid)?;
        let (awards, count) = shield_awards(outcome, broke)?;
        // Validate every source value before changing any of these distinct
        // statistics, so an unsupported value cannot leave a partial event.
        for &(kind, value, _) in &awards[..count] {
            self.data.value(kind, value)?;
        }
        for &(kind, value, amount) in &awards[..count] {
            self.data.increment(kind, value, amount)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(blocked_damage: f32, processed: bool) -> DamageOutcome {
        DamageOutcome {
            shield_used: true,
            blocked_damage,
            fresh_hit: processed,
            ..DamageOutcome::default()
        }
    }

    #[test]
    fn missing_scoreboard_name_is_safe_when_no_objective_matches() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let mut scoreboard = SessionScoreboard::new(uuid, None, Scoreboard::read(None)?)?;
        scoreboard.shield_hit(Some(uuid), hit(4.0, true), true)?;
        assert!(scoreboard.is_valid());
        assert!(!scoreboard.data.is_dirty());
        assert!(
            scoreboard
                .shield_hit(Some([9; 4]), hit(4.0, true), false)
                .is_err()
        );
        assert!(scoreboard.validate(Some(uuid)).is_err());
        Ok(())
    }

    #[test]
    fn shield_statistics_follow_cooldown_and_break_order() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let source = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":7},"minecraft:broken":{"minecraft:shield":2},"minecraft:custom":{"minecraft:damage_blocked_by_shield":9}}}"#;
        let mut statistics = SessionStatistics::new(uuid, PlayerStatistics::read(Some(source))?)?;
        statistics.shield_hit(Some(uuid), hit(0.0, true), false)?;
        statistics.shield_hit(Some(uuid), hit(0.05, true), false)?;
        statistics.shield_hit(Some(uuid), hit(4.0, false), true)?;
        assert_eq!(statistics.data.value(StatisticType::Used, "shield")?, 10);
        assert_eq!(statistics.data.value(StatisticType::Broken, "shield")?, 3);
        assert_eq!(
            statistics
                .data
                .value(StatisticType::Custom, "damage_blocked_by_shield")?,
            10
        );
        Ok(())
    }

    #[test]
    fn invalid_source_or_identity_never_partially_records_an_event() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let source = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":7},"minecraft:broken":{"minecraft:shield":"unsupported"}}}"#;
        let mut statistics = SessionStatistics::new(uuid, PlayerStatistics::read(Some(source))?)?;
        assert!(
            statistics
                .shield_hit(Some(uuid), hit(4.0, true), true)
                .is_err()
        );
        assert_eq!(statistics.data.value(StatisticType::Used, "shield")?, 7);
        assert!(!statistics.data.is_dirty());
        assert!(statistics.validate(Some(uuid)).is_err());

        let mut other = SessionStatistics::new(uuid, PlayerStatistics::read(None)?)?;
        assert!(
            other
                .shield_hit(Some([9; 4]), hit(4.0, true), false)
                .is_err()
        );
        assert!(!other.data.is_dirty());
        assert!(other.validate(Some(uuid)).is_err());
        Ok(())
    }

    #[test]
    fn blocked_damage_respects_java_threshold_and_records_zero() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let limit = 3.4028235e37_f32;
        let mut at_limit = SessionStatistics::new(uuid, PlayerStatistics::read(None)?)?;
        at_limit.shield_hit(Some(uuid), hit(limit, true), false)?;
        let draft = String::from_utf8(at_limit.data.draft()?.unwrap())?;
        assert!(!draft.contains("damage_blocked_by_shield"));

        let mut tiny = SessionStatistics::new(uuid, PlayerStatistics::read(None)?)?;
        tiny.shield_hit(Some(uuid), hit(f32::MIN_POSITIVE, true), false)?;
        let draft = String::from_utf8(tiny.data.draft()?.unwrap())?;
        assert!(draft.contains("\"minecraft:damage_blocked_by_shield\":0"));

        let mut below_limit = SessionStatistics::new(uuid, PlayerStatistics::read(None)?)?;
        below_limit.shield_hit(
            Some(uuid),
            hit(f32::from_bits(limit.to_bits() - 1), true),
            false,
        )?;
        assert_eq!(
            below_limit
                .data
                .value(StatisticType::Custom, "damage_blocked_by_shield")?,
            i32::MAX
        );
        Ok(())
    }
}
