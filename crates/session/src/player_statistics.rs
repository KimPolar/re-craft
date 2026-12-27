//! Player statistics that remain bound to the loaded player's source file.

use anyhow::{Result, ensure};
use native_persistence::{
    scoreboard::{Scoreboard, StatisticScoreUpdate},
    statistics::{PlayerStatistics, StatisticType},
};

use crate::fall::DamageOutcome;

type Award = (StatisticType, &'static str, i32);

/// Ordered awards from ServerPlayer.doTick, after the player's own tick.
fn time_awards(alive: bool, sneaking: bool, sleeping: bool) -> ([Award; 5], usize) {
    let mut awards = [(StatisticType::Custom, "minecraft:play_time", 1); 5];
    awards[1] = (StatisticType::Custom, "minecraft:total_world_time", 1);
    let mut count = 2;
    if alive {
        awards[count] = (StatisticType::Custom, "minecraft:time_since_death", 1);
        count += 1;
    }
    if sneaking {
        awards[count] = (StatisticType::Custom, "minecraft:crouch_time", 1);
        count += 1;
    }
    if !sleeping {
        awards[count] = (StatisticType::Custom, "minecraft:time_since_rest", 1);
        count += 1;
    }
    (awards, count)
}

const DEATH_STATISTICS: [(StatisticType, &str, StatisticScoreUpdate); 3] = [
    (
        StatisticType::Custom,
        "minecraft:deaths",
        StatisticScoreUpdate::Add(1),
    ),
    (
        StatisticType::Custom,
        "minecraft:time_since_death",
        StatisticScoreUpdate::Reset,
    ),
    (
        StatisticType::Custom,
        "minecraft:time_since_rest",
        StatisticScoreUpdate::Reset,
    ),
];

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

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
    }

    pub(crate) fn player_tick(
        &mut self,
        uuid: Option<[i32; 4]>,
        alive: bool,
        sneaking: bool,
        sleeping: bool,
    ) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            let (awards, count) = time_awards(alive, sneaking, sleeping);
            self.data.award(self.owner.as_deref(), &awards[..count])
        });
        if result.is_err() {
            self.valid = false;
        }
        result
    }

    pub(crate) fn player_death(&mut self, uuid: Option<[i32; 4]>) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            self.data
                .update_statistics(self.owner.as_deref(), &DEATH_STATISTICS)
        });
        if result.is_err() {
            self.valid = false;
        }
        result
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

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
    }

    pub(crate) fn player_tick(
        &mut self,
        uuid: Option<[i32; 4]>,
        alive: bool,
        sneaking: bool,
        sleeping: bool,
    ) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            let (awards, count) = time_awards(alive, sneaking, sleeping);
            for &(kind, value, _) in &awards[..count] {
                self.data.value(kind, value)?;
            }
            for &(kind, value, amount) in &awards[..count] {
                self.data.increment(kind, value, amount)?;
            }
            Ok(())
        });
        if result.is_err() {
            self.valid = false;
        }
        result
    }

    pub(crate) fn player_death(&mut self, uuid: Option<[i32; 4]>) -> Result<()> {
        let result = self.validate(uuid).and_then(|()| {
            for &(kind, value, _) in &DEATH_STATISTICS {
                self.data.value(kind, value)?;
            }
            for &(kind, value, update) in &DEATH_STATISTICS {
                match update {
                    StatisticScoreUpdate::Add(amount) => {
                        self.data.increment(kind, value, amount)?;
                    }
                    StatisticScoreUpdate::Reset => self.data.set(kind, value, 0)?,
                }
            }
            Ok(())
        });
        if result.is_err() {
            self.valid = false;
        }
        result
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

    #[test]
    fn player_time_awards_cover_alive_crouching_and_sleeping_states() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        for alive in [false, true] {
            for sneaking in [false, true] {
                for sleeping in [false, true] {
                    let mut stats = SessionStatistics::new(uuid, PlayerStatistics::read(None)?)?;
                    stats.player_tick(Some(uuid), alive, sneaking, sleeping)?;
                    for (name, expected) in [
                        ("play_time", 1),
                        ("total_world_time", 1),
                        ("time_since_death", i32::from(alive)),
                        ("crouch_time", i32::from(sneaking)),
                        ("time_since_rest", i32::from(!sleeping)),
                    ] {
                        assert_eq!(
                            stats.data.value(StatisticType::Custom, name)?,
                            expected,
                            "{name}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn death_resets_time_statistics_atomically() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let source = br#"{"DataVersion":5023,"stats":{"minecraft:custom":{"minecraft:deaths":2,"minecraft:time_since_death":8,"minecraft:time_since_rest":12,"example:future":42}}}"#;
        let mut stats = SessionStatistics::new(uuid, PlayerStatistics::read(Some(source))?)?;
        stats.player_death(Some(uuid))?;
        assert_eq!(stats.data.value(StatisticType::Custom, "deaths")?, 3);
        assert_eq!(
            stats
                .data
                .value(StatisticType::Custom, "time_since_death")?,
            0
        );
        assert_eq!(
            stats.data.value(StatisticType::Custom, "time_since_rest")?,
            0
        );
        let draft = stats.data.draft()?.unwrap();
        assert!(std::str::from_utf8(&draft)?.contains("\"example:future\":42"));
        let mut bad = SessionStatistics::new(uuid, PlayerStatistics::read(Some(br#"{"DataVersion":5023,"stats":{"custom":{"deaths":2,"time_since_rest":"invalid"}}}"#))?)?;
        assert!(bad.player_death(Some(uuid)).is_err());
        assert!(!bad.data.is_dirty());
        assert_eq!(bad.data.value(StatisticType::Custom, "deaths")?, 2);
        assert!(!bad.is_valid());
        Ok(())
    }

    #[test]
    fn tick_statistics_reject_invalid_values_before_any_award() -> Result<()> {
        let uuid = [1, 2, 3, 4];
        let mut stats = SessionStatistics::new(uuid, PlayerStatistics::read(Some(br#"{"DataVersion":5023,"stats":{"custom":{"play_time":5,"time_since_rest":false}}}"#))?)?;
        assert!(stats.player_tick(Some(uuid), true, false, false).is_err());
        assert!(!stats.data.is_dirty());
        assert_eq!(stats.data.value(StatisticType::Custom, "play_time")?, 5);
        assert!(!stats.is_valid());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn player_time_awards_match_java_do_tick_branches() -> Result<()> {
        use anyhow::{Context, ensure};
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "wrong Minecraft version");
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
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let source = temp.path().join("PlayerTimeStatisticsOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/PlayerTimeStatisticsOracle.java"),
        )?;
        let agent_source = temp.path().join("PlayerTimeStatisticsAgent.java");
        std::fs::write(
            &agent_source,
            include_str!("../tests/java/PlayerTimeStatisticsAgent.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("-d")
            .arg(temp.path())
            .arg(&source)
            .arg(&agent_source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let agent_manifest = temp.path().join("manifest.mf");
        std::fs::write(
            &agent_manifest,
            "Premain-Class: PlayerTimeStatisticsAgent\n\n",
        )?;
        let agent = temp.path().join("agent.jar");
        let packed = Command::new(java.join("jar.exe"))
            .arg("--create")
            .arg("--file")
            .arg(&agent)
            .arg("--manifest")
            .arg(&agent_manifest)
            .arg("-C")
            .arg(temp.path())
            .arg("PlayerTimeStatisticsAgent.class")
            .arg("-C")
            .arg(temp.path())
            .arg("PlayerTimeStatisticsAgent$1.class")
            .arg("-C")
            .arg(temp.path())
            .arg("PlayerTimeStatisticsAgent$IsolateStatistics.class")
            .output()?;
        ensure!(
            packed.status.success(),
            "Java agent packaging failed: {}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg(format!("-javaagent:{}", agent.display()))
            .arg("-cp")
            .arg(&classpath)
            .arg("PlayerTimeStatisticsOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "Java oracle failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let text = std::str::from_utf8(&output.stdout)?;
        let names = [
            "play_time",
            "total_world_time",
            "time_since_death",
            "crouch_time",
            "time_since_rest",
        ];
        let mut cases = 0;
        for line in text.lines().filter(|line| line.starts_with("CASE ")) {
            let fields: Vec<_> = line.split_whitespace().collect();
            ensure!(fields.len() == 13, "unexpected Java case: {line}");
            let flag = |index| fields[index] == "1";
            let (spectator, touching, alive, sneaking, sleeping) =
                (flag(1), flag(2), flag(3), flag(4), flag(5));
            let initial: i32 = fields[6].parse()?;
            let mut stats = SessionStatistics::new([1, 2, 3, 4], PlayerStatistics::read(None)?)?;
            for name in names {
                stats.data.set(StatisticType::Custom, name, initial)?;
            }
            let mut order = String::new();
            if !spectator || !touching {
                let (awards, count) = time_awards(alive, sneaking, sleeping);
                for (_, name, _) in &awards[..count] {
                    order.push(match *name {
                        "minecraft:play_time" => 'P',
                        "minecraft:total_world_time" => 'W',
                        "minecraft:time_since_death" => 'D',
                        "minecraft:crouch_time" => 'C',
                        "minecraft:time_since_rest" => 'R',
                        _ => unreachable!(),
                    });
                }
                stats.player_tick(Some([1, 2, 3, 4]), alive, sneaking, sleeping)?;
            }
            if order.is_empty() {
                order.push('-');
            }
            assert_eq!(order, fields[12], "{line}");
            for (index, name) in names.into_iter().enumerate() {
                assert_eq!(
                    stats.data.value(StatisticType::Custom, name)?,
                    fields[7 + index].parse::<i32>()?,
                    "{line} {name}"
                );
            }
            cases += 1;
        }
        ensure!(cases == 128, "Java oracle returned {cases} cases");
        Ok(())
    }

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
