//! Source-preserving 26.3 player statistics, independent of filesystem writes.
//!
//! Statistics are stored in `players/stats/<uuid>.json`. Unknown fields and
//! unrelated stat categories are retained as raw JSON. A caller must commit a
//! draft together with every gameplay effect that produced its changes.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use anyhow::{Context, Result, ensure};
use native_resources::packs::ResourceId;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::value::RawValue;

pub const MAX_STATISTICS_BYTES: usize = 16 * 1024 * 1024;

/// Java's built-in stat types. The value is an ID from the corresponding
/// item, block, entity or custom-stat registry.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum StatisticType {
    Mined,
    Crafted,
    Used,
    Broken,
    PickedUp,
    Dropped,
    Killed,
    KilledBy,
    Custom,
}

impl StatisticType {
    pub fn id(self) -> &'static str {
        match self {
            Self::Mined => "minecraft:mined",
            Self::Crafted => "minecraft:crafted",
            Self::Used => "minecraft:used",
            Self::Broken => "minecraft:broken",
            Self::PickedUp => "minecraft:picked_up",
            Self::Dropped => "minecraft:dropped",
            Self::Killed => "minecraft:killed",
            Self::KilledBy => "minecraft:killed_by",
            Self::Custom => "minecraft:custom",
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StatKey {
    kind: StatisticType,
    value: ResourceId,
}

/// Parsing only the objects that are edited retains arbitrary unknown JSON,
/// including values that cannot be represented as a Rust integer or float.
#[derive(Clone, Debug, Default)]
struct RawObject(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for RawObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = RawObject;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object without duplicate keys")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<RawObject, M::Error> {
                let mut entries = Vec::new();
                let mut seen = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if !seen.insert(key.clone()) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate JSON key {key}"
                        )));
                    }
                    entries.push((key, value));
                }
                Ok(RawObject(entries))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

impl Serialize for RawObject {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl RawObject {
    fn get(&self, key: &str) -> Option<&RawValue> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_ref())
    }

    fn put(&mut self, key: String, value: Box<RawValue>) {
        if let Some((_, current)) = self.0.iter_mut().find(|(name, _)| *name == key) {
            *current = value;
        } else {
            self.0.push((key, value));
        }
    }

    /// JSON may use the default namespace implicitly; aliases cannot safely
    /// be distinguished if both spellings exist in one object.
    fn matching_key(&self, expected: &ResourceId) -> Result<Option<&str>> {
        let mut matching = self.0.iter().filter_map(|(name, _)| {
            ResourceId::parse(name)
                .ok()
                .filter(|id| id == expected)
                .map(|_| name.as_str())
        });
        let first = matching.next();
        ensure!(matching.next().is_none(), "ambiguous statistic identifier");
        Ok(first)
    }
}

fn raw_object(value: &RawValue, label: &str) -> Result<RawObject> {
    serde_json::from_str(value.get()).with_context(|| format!("invalid {label} object"))
}

fn object_value(value: &RawObject) -> Result<Box<RawValue>> {
    Ok(RawValue::from_string(serde_json::to_string(value)?)?)
}

fn canonical(id: &ResourceId) -> String {
    format!("{}:{}", id.namespace, id.path)
}

/// A statistics document bound to the exact bytes read from disk. Unknown
/// fields remain unchanged; unsupported source versions are not converted.
#[derive(Clone, Debug)]
pub struct PlayerStatistics {
    source: Option<Vec<u8>>,
    root: RawObject,
    stats: RawObject,
    updates: BTreeMap<StatKey, i32>,
}

impl PlayerStatistics {
    pub fn read(source: Option<&[u8]>) -> Result<Self> {
        let root = match source {
            Some(bytes) => {
                ensure!(
                    bytes.len() <= MAX_STATISTICS_BYTES,
                    "statistics file exceeds size limit"
                );
                serde_json::from_slice::<RawObject>(bytes).context("invalid statistics JSON")?
            }
            None => serde_json::from_str::<RawObject>(r#"{"stats":{},"DataVersion":5023}"#)?,
        };
        let version = root
            .get("DataVersion")
            .context("statistics DataVersion is missing")?;
        ensure!(
            serde_json::from_str::<i32>(version.get()).ok()
                == Some(crate::world::TARGET_DATA_VERSION),
            "statistics are not Minecraft 26.3 data"
        );
        let stats = match root.get("stats") {
            Some(value) => raw_object(value, "statistics")?,
            None => RawObject::default(),
        };
        Ok(Self {
            source: source.map(<[u8]>::to_vec),
            root,
            stats,
            updates: BTreeMap::new(),
        })
    }

    pub fn source(&self) -> Option<&[u8]> {
        self.source.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        !self.updates.is_empty()
    }

    pub fn value(&self, kind: StatisticType, value: &str) -> Result<i32> {
        let key = StatKey {
            kind,
            value: ResourceId::parse(value)?,
        };
        if let Some(value) = self.updates.get(&key) {
            return Ok(*value);
        }
        let kind_id = ResourceId::parse(kind.id())?;
        let Some(category) = self.stats.matching_key(&kind_id)? else {
            return Ok(0);
        };
        let values = raw_object(
            self.stats.get(category).expect("matched category exists"),
            "statistic type",
        )?;
        let Some(name) = values.matching_key(&key.value)? else {
            return Ok(0);
        };
        serde_json::from_str(values.get(name).expect("matched statistic exists").get())
            .context("statistic value is not a 32-bit integer")
    }

    /// Match StatsCounter.increment: clamp only at i32::MAX, then perform
    /// Java's narrowing conversion for a negative underflow.
    pub fn increment(&mut self, kind: StatisticType, value: &str, amount: i32) -> Result<i32> {
        let key = StatKey {
            kind,
            value: ResourceId::parse(value)?,
        };
        let current = self.value(kind, &canonical(&key.value))?;
        let next = (i64::from(current) + i64::from(amount)).min(i64::from(i32::MAX)) as i32;
        self.updates.insert(key, next);
        Ok(next)
    }

    /// Set a statistic while still validating its original representation.
    /// This retains the source document's spelling and unrelated fields.
    pub fn set(&mut self, kind: StatisticType, value: &str, next: i32) -> Result<()> {
        let key = StatKey {
            kind,
            value: ResourceId::parse(value)?,
        };
        self.value(kind, &canonical(&key.value))?;
        self.updates.insert(key, next);
        Ok(())
    }

    /// Return the unchanged original bytes until there are updates. A missing
    /// untouched file remains absent instead of creating an empty stats file.
    pub fn draft(&self) -> Result<Option<Vec<u8>>> {
        if !self.is_dirty() {
            return Ok(self.source.clone());
        }
        let mut root = self.root.clone();
        let mut stats = self.stats.clone();
        let mut groups: BTreeMap<StatisticType, Vec<(&ResourceId, i32)>> = BTreeMap::new();
        for (key, value) in &self.updates {
            groups
                .entry(key.kind)
                .or_default()
                .push((&key.value, *value));
        }
        for (kind, updates) in &groups {
            let kind_id = ResourceId::parse(kind.id())?;
            let category = stats
                .matching_key(&kind_id)?
                .map(str::to_owned)
                .unwrap_or_else(|| canonical(&kind_id));
            let mut values = match stats.get(&category) {
                Some(raw) => raw_object(raw, "statistic type")?,
                None => RawObject::default(),
            };
            for (key, value) in updates {
                let name = values
                    .matching_key(key)?
                    .map(str::to_owned)
                    .unwrap_or_else(|| canonical(key));
                values.put(name, RawValue::from_string(value.to_string())?);
            }
            stats.put(category, object_value(&values)?);
        }
        root.put("stats".into(), object_value(&stats)?);
        let output = serde_json::to_vec(&root)?;
        ensure!(
            output.len() <= MAX_STATISTICS_BYTES,
            "statistics draft exceeds size limit"
        );
        let verified = Self::read(Some(&output)).context("cannot reopen statistics draft")?;
        for (kind, updates) in groups {
            let category = verified
                .stats
                .matching_key(&ResourceId::parse(kind.id())?)?
                .context("statistics draft omitted a category")?;
            let values = raw_object(verified.stats.get(category).unwrap(), "statistic type")?;
            for (key, expected) in updates {
                let name = values
                    .matching_key(key)?
                    .context("statistics draft omitted a value")?;
                ensure!(
                    serde_json::from_str::<i32>(values.get(name).unwrap().get())? == expected,
                    "statistics draft changed a recorded value"
                );
            }
        }
        Ok(Some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_preserves_source_fields_and_rejects_ambiguous_values() -> Result<()> {
        let source = br#"{"DataVersion":5023,"future":{"value":9},"stats":{"custom":{"time_since_rest":24,"other":11}}}"#;
        let mut stats = PlayerStatistics::read(Some(source))?;
        stats.set(StatisticType::Custom, "minecraft:time_since_rest", 0)?;
        let draft = stats.draft()?.unwrap();
        let output = std::str::from_utf8(&draft)?;
        assert!(output.contains(r#""future":{"value":9}"#));
        assert!(output.contains(r#""time_since_rest":0"#));
        assert!(output.contains(r#""other":11"#));
        let reopened = PlayerStatistics::read(Some(&draft))?;
        assert_eq!(reopened.value(StatisticType::Custom, "time_since_rest")?, 0);

        let source = br#"{"DataVersion":5023,"stats":{"custom":{"time_since_rest":2,"minecraft:time_since_rest":3}}}"#;
        let mut ambiguous = PlayerStatistics::read(Some(source))?;
        assert!(
            ambiguous
                .set(StatisticType::Custom, "time_since_rest", 0)
                .is_err()
        );
        assert!(!ambiguous.is_dirty());
        Ok(())
    }

    #[test]
    fn increments_preserve_unknown_values_and_default_namespace_aliases() -> Result<()> {
        let source = br#"{"DataVersion":5023,"future":{"huge":1e1000,"duplicate":1,"duplicate":2},"stats":{"used":{"shield":4,"example:other":7},"example:future":{"payload":[1,2]}}}"#;
        let mut stats = PlayerStatistics::read(Some(source))?;
        assert_eq!(stats.value(StatisticType::Used, "minecraft:shield")?, 4);
        assert_eq!(stats.increment(StatisticType::Used, "shield", 3)?, 7);
        assert_eq!(stats.increment(StatisticType::Used, "example:other", 2)?, 9);
        assert_eq!(
            stats.increment(StatisticType::Custom, "damage_blocked_by_shield", 40)?,
            40
        );
        let output = stats.draft()?.unwrap();
        let text = std::str::from_utf8(&output)?;
        assert!(text.contains(r#"{"huge":1e1000,"duplicate":1,"duplicate":2}"#));
        assert!(text.contains(r#"{"payload":[1,2]}"#));
        let reopened = PlayerStatistics::read(Some(&output))?;
        assert_eq!(reopened.value(StatisticType::Used, "shield")?, 7);
        assert_eq!(reopened.value(StatisticType::Used, "example:other")?, 9);
        assert_eq!(
            reopened.value(StatisticType::Custom, "damage_blocked_by_shield")?,
            40
        );
        Ok(())
    }

    #[test]
    fn missing_and_unsupported_statistics_are_not_silently_overwritten() -> Result<()> {
        let mut empty = PlayerStatistics::read(None)?;
        assert!(empty.draft()?.is_none());
        assert_eq!(empty.increment(StatisticType::Used, "shield", 0)?, 0);
        assert!(empty.draft()?.is_some());
        for source in [
            r#"{"DataVersion":5022,"stats":{}}"#,
            r#"{"stats":{}}"#,
            r#"{"DataVersion":5023,"DataVersion":5023}"#,
            r#"{"DataVersion":5023,"stats":{"used":{},"used":{}}}"#,
        ] {
            assert!(
                PlayerStatistics::read(Some(source.as_bytes())).is_err(),
                "{source}"
            );
        }
        let mut aliases = PlayerStatistics::read(Some(
            br#"{"DataVersion":5023,"stats":{"used":{"shield":1,"minecraft:shield":2}}}"#,
        ))?;
        assert!(aliases.increment(StatisticType::Used, "shield", 1).is_err());
        assert!(!aliases.is_dirty());
        let mut malformed = PlayerStatistics::read(Some(
            br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":1.5}}}"#,
        ))?;
        assert!(
            malformed
                .increment(StatisticType::Used, "shield", 1)
                .is_err()
        );
        assert!(!malformed.is_dirty());
        Ok(())
    }

    #[test]
    fn increment_uses_java_upper_clamp_and_narrowing() -> Result<()> {
        let source = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":2147483646},"minecraft:custom":{"minecraft:jump":-2147483648}}}"#;
        let mut stats = PlayerStatistics::read(Some(source))?;
        assert_eq!(
            stats.increment(StatisticType::Used, "shield", 42)?,
            i32::MAX
        );
        assert_eq!(stats.increment(StatisticType::Used, "shield", 1)?, i32::MAX);
        assert_eq!(
            stats.increment(StatisticType::Custom, "jump", -1)?,
            i32::MAX
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn statistics_codec_and_increment_match_java() -> Result<()> {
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
        let source = temp.path().join("StatisticsOracle.java");
        std::fs::write(&source, include_str!("../tests/java/StatisticsOracle.java"))?;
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
        let produce = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("StatisticsOracle")
            .arg("produce")
            .arg(temp.path())
            .output()?;
        ensure!(
            produce.status.success(),
            "Java statistics failed: {} {}",
            String::from_utf8_lossy(&produce.stdout),
            String::from_utf8_lossy(&produce.stderr)
        );
        let output = std::str::from_utf8(&produce.stdout)?;
        let mut count = 0;
        for row in output.lines().filter_map(|line| line.strip_prefix("S ")) {
            let values = row
                .split_whitespace()
                .map(str::parse::<i32>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(values.len() == 3, "invalid Java statistics result");
            let mut stats = PlayerStatistics::read(None)?;
            stats.increment(StatisticType::Used, "shield", values[0])?;
            assert_eq!(
                stats.increment(StatisticType::Used, "shield", values[1])?,
                values[2],
                "{row}"
            );
            count += 1;
        }
        assert_eq!(count, 42);
        ensure!(
            output.lines().any(|line| line == "JAVA_STATS_OK"),
            "Java did not write stats"
        );
        let java_stats =
            PlayerStatistics::read(Some(&std::fs::read(temp.path().join("java_stats.json"))?))?;
        assert_eq!(java_stats.value(StatisticType::Used, "shield")?, 7);
        assert_eq!(java_stats.value(StatisticType::Used, "apple")?, 5);
        assert_eq!(
            java_stats.value(StatisticType::Custom, "damage_blocked_by_shield")?,
            40
        );
        let input = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":4,"minecraft:apple":5},"minecraft:custom":{"minecraft:jump":3}}}"#;
        let mut rust_stats = PlayerStatistics::read(Some(input))?;
        rust_stats.increment(StatisticType::Used, "shield", 3)?;
        rust_stats.increment(StatisticType::Custom, "damage_blocked_by_shield", 40)?;
        std::fs::write(
            temp.path().join("rust_stats.json"),
            rust_stats.draft()?.unwrap(),
        )?;
        let verify = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("StatisticsOracle")
            .arg("verify")
            .arg(temp.path())
            .output()?;
        ensure!(
            verify.status.success(),
            "Java stats read failed: {} {}",
            String::from_utf8_lossy(&verify.stdout),
            String::from_utf8_lossy(&verify.stderr)
        );
        ensure!(
            String::from_utf8_lossy(&verify.stdout)
                .lines()
                .any(|line| line == "VALUES 7 5 40"),
            "Java returned unexpected statistic values"
        );
        Ok(())
    }
}
