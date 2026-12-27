//! Source-preserving 26.3 scoreboard statistic updates.
//!
//! This prepares changes only. A caller must commit them atomically with the
//! player statistics and all other effects of the same gameplay event.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use native_resources::packs::ResourceId;

use crate::{
    nbt::{self, JavaString, NamedTag, Tag, TagType},
    statistics::StatisticType,
    world::TARGET_DATA_VERSION,
};

fn unique<'a>(value: &'a Tag, key: &str) -> Result<Option<&'a Tag>> {
    let Tag::Compound(fields) = value else {
        bail!("scoreboard value is not a compound")
    };
    let mut matches = fields.iter().filter(|(name, _)| name.matches(key));
    let result = matches.next().map(|(_, value)| value);
    ensure!(matches.next().is_none(), "duplicate scoreboard {key} field");
    Ok(result)
}

fn string(value: Option<&Tag>, label: &str) -> Result<String> {
    let Some(Tag::String(value)) = value else {
        bail!("scoreboard {label} is missing or invalid")
    };
    String::from_utf16(&value.0).with_context(|| format!("invalid scoreboard {label}"))
}

fn list<'a>(value: Option<&'a Tag>, label: &str) -> Result<&'a [Tag]> {
    match value {
        None => Ok(&[]),
        Some(Tag::List {
            element_type: TagType::Compound,
            values,
        }) => Ok(values),
        Some(Tag::List {
            element_type: TagType::End,
            values,
        }) if values.is_empty() => Ok(values),
        _ => bail!("invalid scoreboard {label} list"),
    }
}

fn criterion(kind: StatisticType, value: &str) -> Result<String> {
    let value = ResourceId::parse(value)?;
    Ok(format!(
        "{}:{}.{}",
        kind.id().replace(':', "."),
        value.namespace,
        value.path
    ))
}

fn set_field(fields: &mut Vec<(JavaString, Tag)>, key: &str, value: Tag) {
    if let Some((_, current)) = fields.iter_mut().find(|(name, _)| name.matches(key)) {
        *current = value;
    } else {
        fields.push((key.into(), value));
    }
}

/// A shared scoreboard bound to the exact saved-data document that was read.
#[derive(Clone, Debug)]
pub struct Scoreboard {
    source: Option<NamedTag>,
    objectives: BTreeMap<String, Vec<String>>,
    scores: BTreeMap<(String, String), i32>,
    changes: BTreeMap<(String, String), i32>,
}

/// A statistic's corresponding scoreboard operation in Java's ScoreAccess.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatisticScoreUpdate {
    Add(i32),
    Reset,
}

impl Scoreboard {
    pub fn read(source: Option<NamedTag>) -> Result<Self> {
        let mut board = Self {
            source: None,
            objectives: BTreeMap::new(),
            scores: BTreeMap::new(),
            changes: BTreeMap::new(),
        };
        let Some(document) = source else {
            return Ok(board);
        };
        ensure!(
            matches!(
                unique(&document.value, "DataVersion")?,
                Some(Tag::Int(TARGET_DATA_VERSION))
            ),
            "unsupported scoreboard DataVersion"
        );
        let data = unique(&document.value, "data")?.context("scoreboard data is missing")?;
        let mut names = BTreeSet::new();
        for objective in list(unique(data, "Objectives")?, "Objectives")? {
            let name = string(unique(objective, "Name")?, "objective name")?;
            ensure!(names.insert(name.clone()), "duplicate scoreboard objective");
            let criterion = match unique(objective, "CriteriaName")? {
                Some(value) => string(Some(value), "objective criterion")?,
                None => "dummy".to_owned(),
            };
            board.objectives.entry(criterion).or_default().push(name);
        }
        for score in list(unique(data, "PlayerScores")?, "PlayerScores")? {
            let owner = string(unique(score, "Name")?, "score owner")?;
            let objective = string(unique(score, "Objective")?, "score objective")?;
            ensure!(
                names.contains(&objective),
                "score refers to an unknown objective"
            );
            let value = match unique(score, "Score")? {
                None => 0,
                Some(Tag::Int(value)) => *value,
                _ => bail!("unsupported scoreboard score value"),
            };
            match unique(score, "Locked")? {
                None | Some(Tag::Byte(0 | 1)) => {}
                _ => bail!("invalid scoreboard lock flag"),
            }
            ensure!(
                board.scores.insert((owner, objective), value).is_none(),
                "duplicate scoreboard score"
            );
        }
        if let Some(value) = unique(data, "Teams")? {
            list(Some(value), "Teams")?;
        }
        if let Some(value) = unique(data, "DisplaySlots")? {
            ensure!(
                matches!(value, Tag::Compound(_)),
                "invalid scoreboard display slots"
            );
        }
        board.source = Some(document);
        Ok(board)
    }

    pub fn source(&self) -> Option<&NamedTag> {
        self.source.as_ref()
    }
    pub fn is_dirty(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn score(&self, owner: &str, objective: &str) -> Option<i32> {
        let key = (owner.to_owned(), objective.to_owned());
        self.changes
            .get(&key)
            .or_else(|| self.scores.get(&key))
            .copied()
    }

    /// Apply an ordered group of Java statistic awards without partial writes.
    /// A name is required only when an objective actually matches an award.
    pub fn award(
        &mut self,
        owner: Option<&str>,
        awards: &[(StatisticType, &str, i32)],
    ) -> Result<()> {
        self.apply_statistics(
            owner,
            awards
                .iter()
                .map(|&(kind, value, amount)| (kind, value, StatisticScoreUpdate::Add(amount))),
        )
    }

    /// Apply additions and resets in order, after validating the entire event.
    pub fn update_statistics(
        &mut self,
        owner: Option<&str>,
        updates: &[(StatisticType, &str, StatisticScoreUpdate)],
    ) -> Result<()> {
        self.apply_statistics(owner, updates.iter().copied())
    }

    fn apply_statistics<'a>(
        &mut self,
        owner: Option<&str>,
        updates: impl Iterator<Item = (StatisticType, &'a str, StatisticScoreUpdate)>,
    ) -> Result<()> {
        let mut selected = Vec::new();
        for (kind, value, update) in updates {
            let id = criterion(kind, value)?;
            if let Some(objectives) = self.objectives.get(&id) {
                selected.push((objectives, update));
            }
        }
        if selected.is_empty() {
            return Ok(());
        }
        let owner = owner.context("the player's scoreboard name is unavailable")?;
        ensure!(!owner.is_empty(), "the player's scoreboard name is empty");
        for (objectives, update) in selected {
            for objective in objectives {
                let key = (owner.to_owned(), objective.clone());
                let prior = self
                    .changes
                    .get(&key)
                    .or_else(|| self.scores.get(&key))
                    .copied();
                let next = match update {
                    StatisticScoreUpdate::Add(amount) => prior.unwrap_or(0).wrapping_add(amount),
                    StatisticScoreUpdate::Reset => 0,
                };
                if prior.is_none()
                    || prior.is_some_and(|value| value != next)
                    || self.changes.contains_key(&key)
                {
                    self.changes.insert(key, next);
                }
            }
        }
        Ok(())
    }

    /// Keep all unrelated fields and entries, including display and team data.
    pub fn draft(&self) -> Result<Option<NamedTag>> {
        if !self.is_dirty() {
            return Ok(self.source.clone());
        }
        let mut document = self
            .source
            .clone()
            .context("scoreboard objectives have no source")?;
        let Tag::Compound(root) = &mut document.value else {
            bail!("invalid scoreboard root")
        };
        let Tag::Compound(data) = &mut root
            .iter_mut()
            .find(|(name, _)| name.matches("data"))
            .context("scoreboard data missing")?
            .1
        else {
            bail!("invalid scoreboard data")
        };
        if !data.iter().any(|(name, _)| name.matches("PlayerScores")) {
            data.push((
                "PlayerScores".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: Vec::new(),
                },
            ));
        }
        let Tag::List {
            element_type,
            values,
        } = &mut data
            .iter_mut()
            .find(|(name, _)| name.matches("PlayerScores"))
            .unwrap()
            .1
        else {
            bail!("invalid scoreboard scores")
        };
        if *element_type == TagType::End && values.is_empty() {
            *element_type = TagType::Compound;
        }
        for ((owner, objective), next) in &self.changes {
            let found = values.iter().position(|entry| {
                matches!(entry.get("Name"), Some(Tag::String(name)) if name.matches(owner))
                    && matches!(entry.get("Objective"), Some(Tag::String(name)) if name.matches(objective))
            });
            if let Some(index) = found {
                let Tag::Compound(fields) = &mut values[index] else {
                    bail!("invalid scoreboard score")
                };
                set_field(fields, "Score", Tag::Int(*next));
            } else {
                let mut fields = vec![
                    ("Name".into(), Tag::String(owner.as_str().into())),
                    ("Objective".into(), Tag::String(objective.as_str().into())),
                    ("Locked".into(), Tag::Byte(1)),
                ];
                if *next != 0 {
                    fields.push(("Score".into(), Tag::Int(*next)));
                }
                values.push(Tag::Compound(fields));
            }
        }
        nbt::write(&document)?;
        let verified = Self::read(Some(document.clone()))?;
        for ((owner, objective), expected) in &self.changes {
            ensure!(
                verified.score(owner, objective) == Some(*expected),
                "scoreboard draft changed a score"
            );
        }
        Ok(Some(document))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn statistic_reset_creates_zero_entries_and_preserves_other_fields() -> Result<()> {
        use StatisticScoreUpdate::{Add, Reset};
        let source = fixture();
        let mut board = Scoreboard::read(Some(source.clone()))?;
        board.update_statistics(
            Some("Alex"),
            &[
                (StatisticType::Used, "shield", Add(1)),
                (StatisticType::Used, "shield", Reset),
                (StatisticType::Broken, "shield", Reset),
            ],
        )?;
        assert_eq!(board.score("Alex", "used"), Some(0));
        assert_eq!(board.score("Alex", "broken"), Some(0));
        let draft = board.draft()?.unwrap();
        let entries = list(
            draft.value.get("data").unwrap().get("PlayerScores"),
            "PlayerScores",
        )?;
        assert_eq!(entries[0].get("Locked"), Some(&Tag::Byte(0)));
        assert_eq!(entries[0].get("future_score"), Some(&Tag::Int(7)));
        assert_eq!(entries[1].get("Locked"), Some(&Tag::Byte(1)));
        assert_eq!(
            Scoreboard::read(Some(draft))?.score("Alex", "broken"),
            Some(0)
        );
        assert_eq!(source.value.get("future_root"), Some(&Tag::Long(42)));

        let mut invalid = Scoreboard::read(Some(source))?;
        assert!(
            invalid
                .update_statistics(
                    Some("Alex"),
                    &[
                        (StatisticType::Used, "shield", Add(1)),
                        (StatisticType::Custom, "bad name", Reset),
                    ]
                )
                .is_err()
        );
        assert!(!invalid.is_dirty());
        assert!(
            invalid
                .update_statistics(None, &[(StatisticType::Used, "shield", Reset),])
                .is_err()
        );
        assert!(!invalid.is_dirty());
        Ok(())
    }

    fn text(value: &str) -> Tag {
        Tag::String(value.into())
    }

    pub(crate) fn fixture() -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("future_root".into(), Tag::Long(42)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        (
                            "Objectives".into(),
                            Tag::List {
                                element_type: TagType::Compound,
                                values: vec![
                                    Tag::Compound(vec![
                                        ("Name".into(), text("used")),
                                        (
                                            "CriteriaName".into(),
                                            text("minecraft.used:minecraft.shield"),
                                        ),
                                        ("DisplayName".into(), text("Use")),
                                        ("future_objective".into(), Tag::Int(11)),
                                    ]),
                                    Tag::Compound(vec![
                                        ("Name".into(), text("broken")),
                                        (
                                            "CriteriaName".into(),
                                            text("minecraft.broken:minecraft.shield"),
                                        ),
                                        ("DisplayName".into(), text("Broken")),
                                    ]),
                                ],
                            },
                        ),
                        (
                            "PlayerScores".into(),
                            Tag::List {
                                element_type: TagType::Compound,
                                values: vec![Tag::Compound(vec![
                                    ("Name".into(), text("Alex")),
                                    ("Objective".into(), text("used")),
                                    ("Score".into(), Tag::Int(i32::MAX)),
                                    ("Locked".into(), Tag::Byte(0)),
                                    ("future_score".into(), Tag::Int(7)),
                                ])],
                            },
                        ),
                        (
                            "DisplaySlots".into(),
                            Tag::Compound(vec![("sidebar".into(), text("used"))]),
                        ),
                        (
                            "Teams".into(),
                            Tag::List {
                                element_type: TagType::Compound,
                                values: vec![Tag::Compound(vec![("Name".into(), text("blue"))])],
                            },
                        ),
                        ("future_data".into(), Tag::ByteArray(vec![1, 2, 3])),
                    ]),
                ),
            ]),
        }
    }

    #[test]
    fn updates_wrap_and_preserve_unrelated_data_and_zero_entries() -> Result<()> {
        let source = fixture();
        let mut board = Scoreboard::read(Some(source.clone()))?;
        board.award(Some("Alex"), &[(StatisticType::Used, "shield", 1)])?;
        board.award(Some("Steve"), &[(StatisticType::Broken, "shield", 0)])?;
        assert_eq!(board.score("Alex", "used"), Some(i32::MIN));
        assert_eq!(board.score("Steve", "broken"), Some(0));
        let draft = board.draft()?.unwrap();
        assert_eq!(board.source(), Some(&source));
        let old = source.value.get("data").unwrap();
        let new = draft.value.get("data").unwrap();
        for field in ["Objectives", "DisplaySlots", "Teams", "future_data"] {
            assert_eq!(old.get(field), new.get(field));
        }
        assert_eq!(draft.value.get("future_root"), Some(&Tag::Long(42)));
        let entries = list(new.get("PlayerScores"), "PlayerScores")?;
        assert_eq!(entries[0].get("future_score"), Some(&Tag::Int(7)));
        assert_eq!(entries[0].get("Locked"), Some(&Tag::Byte(0)));
        assert_eq!(entries[1].get("Locked"), Some(&Tag::Byte(1)));
        assert_eq!(entries[1].get("Score"), None);
        assert_eq!(
            Scoreboard::read(Some(draft))?.score("Steve", "broken"),
            Some(0)
        );
        Ok(())
    }

    #[test]
    fn player_identity_and_input_errors_do_not_partially_change_the_board() -> Result<()> {
        let mut board = Scoreboard::read(Some(fixture()))?;
        board.award(None, &[(StatisticType::Used, "apple", 1)])?;
        assert!(!board.is_dirty());
        assert!(
            board
                .award(None, &[(StatisticType::Used, "shield", 1)])
                .is_err()
        );
        assert!(
            board
                .award(Some(""), &[(StatisticType::Used, "shield", 1)])
                .is_err()
        );
        assert!(
            board
                .award(
                    Some("Alex"),
                    &[
                        (StatisticType::Used, "shield", 1),
                        (StatisticType::Used, "invalid name", 1),
                    ]
                )
                .is_err()
        );
        assert!(!board.is_dirty());
        assert_eq!(board.score("Alex", "used"), Some(i32::MAX));
        Ok(())
    }

    #[test]
    fn malformed_or_ambiguous_scoreboards_are_rejected() {
        let mut wrong_version = fixture();
        let Tag::Compound(root) = &mut wrong_version.value else {
            unreachable!()
        };
        root[0].1 = Tag::Int(TARGET_DATA_VERSION - 1);
        assert!(Scoreboard::read(Some(wrong_version)).is_err());
        for name in ["Objectives", "PlayerScores"] {
            let mut source = fixture();
            let Tag::Compound(root) = &mut source.value else {
                unreachable!()
            };
            let Tag::Compound(data) = &mut root[2].1 else {
                unreachable!()
            };
            let Tag::List { values, .. } = &mut data
                .iter_mut()
                .find(|(key, _)| key.matches(name))
                .unwrap()
                .1
            else {
                unreachable!()
            };
            values.push(values[0].clone());
            assert!(Scoreboard::read(Some(source)).is_err(), "{name}");
        }
        let mut source = fixture();
        let Tag::Compound(root) = &mut source.value else {
            unreachable!()
        };
        root.push(("data".into(), Tag::Compound(vec![])));
        assert!(Scoreboard::read(Some(source)).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn scoreboard_stat_updates_match_java_codec() -> Result<()> {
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
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("ScoreboardStatOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/ScoreboardStatOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let invoke = |extra: Option<&std::path::Path>| -> Result<std::process::Output> {
            let mut command = Command::new(java.join("java.exe"));
            command
                .arg("-cp")
                .arg(&classpath)
                .arg("ScoreboardStatOracle")
                .arg(temp.path());
            if let Some(path) = extra {
                command.arg(path);
            }
            let result = command.output()?;
            ensure!(
                result.status.success(),
                "Java scoreboard failed: {} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(result)
        };
        invoke(None)?;
        let before = nbt::read(&std::fs::read(temp.path().join("scoreboard-before.nbt"))?)?;
        let mut board = Scoreboard::read(Some(before))?;
        board.award(
            Some("Alex"),
            &[
                (StatisticType::Used, "shield", 1),
                (StatisticType::Broken, "shield", 1),
                (StatisticType::Custom, "damage_blocked_by_shield", 40),
            ],
        )?;
        board.award(
            Some("Steve"),
            &[(StatisticType::Custom, "damage_blocked_by_shield", 0)],
        )?;
        board.update_statistics(
            Some("Alex"),
            &[
                (
                    StatisticType::Custom,
                    "play_time",
                    StatisticScoreUpdate::Add(1),
                ),
                (
                    StatisticType::Custom,
                    "deaths",
                    StatisticScoreUpdate::Add(1),
                ),
                (
                    StatisticType::Custom,
                    "time_since_rest",
                    StatisticScoreUpdate::Reset,
                ),
            ],
        )?;
        board.update_statistics(
            Some("Steve"),
            &[(
                StatisticType::Custom,
                "time_since_rest",
                StatisticScoreUpdate::Reset,
            )],
        )?;
        let java_after = Scoreboard::read(Some(nbt::read(&std::fs::read(
            temp.path().join("scoreboard-after.nbt"),
        )?)?))?;
        assert_eq!(board.scores.len() + 4, java_after.scores.len());
        for ((owner, objective), value) in &java_after.scores {
            assert_eq!(
                board.score(owner, objective),
                Some(*value),
                "{owner} {objective}"
            );
        }
        let output = temp.path().join("rust-scoreboard.nbt");
        std::fs::write(&output, nbt::write(&board.draft()?.unwrap())?)?;
        ensure!(
            String::from_utf8_lossy(&invoke(Some(&output))?.stdout)
                .lines()
                .any(|line| line == "VERIFIED"),
            "Java did not verify the draft"
        );
        Ok(())
    }
}
