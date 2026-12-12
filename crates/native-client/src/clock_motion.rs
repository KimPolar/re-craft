//! Numeric `minecraft:time` item properties in Java 26.3.

use native_core::random::LegacyRandom;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Environment {
    /// The `visual/sun_angle` attribute at the item's owner, in degrees.
    pub sun_angle: Option<f32>,
    /// The `visual/moon_phase` attribute's Java index, from zero through seven.
    pub moon_phase: Option<u8>,
}

/// The temporary demo world has no biome volume or saved clock registry. Its
/// overworld clock uses the installed default day and moon timelines instead.
pub(crate) struct DemoTime {
    sun: crate::preview_lighting::SkyTrack,
    moon: crate::moon_phase::Track,
}

impl DemoTime {
    pub(crate) fn load(
        provider: &mut impl native_resources::packs::ResourceProvider,
    ) -> anyhow::Result<Self> {
        use anyhow::{Context, ensure};
        let day: serde_json::Value = serde_json::from_slice(
            &provider
                .read_data("data/minecraft/timeline/day.json")?
                .context("missing demo day timeline")?,
        )?;
        let moon: serde_json::Value = serde_json::from_slice(
            &provider
                .read_data("data/minecraft/timeline/moon.json")?
                .context("missing demo moon timeline")?,
        )?;
        let clock = native_resources::packs::ResourceId::parse("minecraft:overworld")?;
        for definition in [&day, &moon] {
            let id = native_resources::packs::ResourceId::parse(
                definition
                    .get("clock")
                    .and_then(serde_json::Value::as_str)
                    .context("missing demo clock")?,
            )?;
            ensure!(id == clock, "unsupported demo clock");
        }
        Ok(Self {
            sun: crate::preview_lighting::SkyTrack::parse(
                &day,
                day.pointer("/tracks/minecraft:visual~1sun_angle")
                    .context("missing demo sun angle")?,
                true,
            )?,
            moon: crate::moon_phase::Track::parse(
                &moon,
                moon.pointer("/tracks/minecraft:visual~1moon_phase")
                    .context("missing demo moon phase")?,
            )?,
        })
    }

    pub(crate) fn sample(&self, game_time: i64) -> Environment {
        Environment {
            sun_angle: Some(self.sun.sample(game_time)[0]),
            moon_phase: self
                .moon
                .sample(|_| Some(game_time))
                .map(|phase| phase.index() as u8),
        }
    }
}

/// Reuse a location's immutable tick sample across render frames. Missing
/// data is retried so newly available terrain or clocks are not held stale.
#[derive(Default)]
pub(crate) struct SampleCache {
    stamp: Option<(u64, u64, i64)>,
    dimension: String,
    values: std::collections::HashMap<[u64; 3], Environment>,
}

impl SampleCache {
    pub(crate) fn sample(
        &mut self,
        stamp: (u64, u64, i64),
        dimension: &str,
        position: glam::DVec3,
        provider: &mut dyn FnMut(glam::DVec3) -> Environment,
    ) -> Environment {
        if self.stamp != Some(stamp) || self.dimension != dimension {
            self.stamp = Some(stamp);
            self.dimension.clear();
            self.dimension.push_str(dimension);
            self.values.clear();
        }
        let key = [
            position.x.to_bits(),
            position.y.to_bits(),
            position.z.to_bits(),
        ];
        if let Some(value) = self.values.get(&key) {
            return *value;
        }
        let value = provider(position);
        if value.sun_angle.is_some() && value.moon_phase.is_some() {
            if self.values.len() >= 512 {
                self.values.clear();
            }
            self.values.insert(key, value);
        }
        value
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Daytime,
    MoonPhase,
    Random,
}

impl Source {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "daytime" => Some(Self::Daytime),
            "moon_phase" => Some(Self::MoonPhase),
            "random" => Some(Self::Random),
            _ => None,
        }
    }
}

/// One baked time property has its own random generator and wobbler. Random
/// values are sampled on every evaluation, even when a repeated game tick
/// prevents the wobbler from advancing.
pub(crate) struct TimeProperty {
    rotation: f32,
    velocity: f32,
    last_tick: i64,
    random: LegacyRandom,
}

impl TimeProperty {
    fn with_seed(seed: i64) -> Self {
        Self {
            rotation: 0.0,
            velocity: 0.0,
            last_tick: 0,
            random: LegacyRandom::new(seed),
        }
    }

    pub(crate) fn sample(
        &mut self,
        source: Source,
        wobble: bool,
        game_time: i64,
        environment: Environment,
    ) -> Option<f32> {
        let target = match source {
            Source::Daytime => environment.sun_angle.filter(|v| v.is_finite())? / 360.0,
            Source::MoonPhase => f32::from(environment.moon_phase.filter(|&v| v < 8)?) / 8.0,
            Source::Random => self.random.next_float(),
        };
        if !wobble {
            return Some(target);
        }
        if self.last_tick != game_time {
            self.last_tick = game_time;
            let difference = positive_modulo(target - self.rotation + 0.5) - 0.5;
            self.velocity = (self.velocity + difference * 0.1) * 0.9;
            self.rotation = positive_modulo(self.rotation + self.velocity);
        }
        Some(self.rotation)
    }
}

impl Default for TimeProperty {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Self::with_seed((time ^ SEQUENCE.fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed)) as i64)
    }
}

fn positive_modulo(value: f32) -> f32 {
    (value % 1.0 + 1.0) % 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_is_consumed_even_when_the_wobbler_does_not_advance() {
        let mut property = TimeProperty::with_seed(31);
        let mut random = LegacyRandom::new(31);
        let first = random.next_float();
        random.next_float();
        let third = random.next_float();
        let delta = positive_modulo(first + 0.5) - 0.5;
        let expected = positive_modulo((delta * 0.1) * 0.9);
        assert_eq!(
            property.sample(Source::Random, true, 1, Environment::default()),
            Some(expected)
        );
        let rotation = property.rotation;
        assert_eq!(
            property.sample(Source::Random, true, 1, Environment::default()),
            Some(rotation)
        );
        assert_eq!(
            property.sample(Source::Random, false, 1, Environment::default()),
            Some(third)
        );
    }

    #[test]
    fn missing_environment_does_not_guess_or_advance() {
        let mut property = TimeProperty::with_seed(1);
        assert_eq!(
            property.sample(Source::Daytime, true, 1, Environment::default()),
            None
        );
        assert_eq!(
            property.sample(
                Source::MoonPhase,
                true,
                1,
                Environment {
                    sun_angle: None,
                    moon_phase: Some(8)
                }
            ),
            None
        );
        assert_eq!(property.last_tick, 0);
        assert_eq!(
            property.sample(
                Source::Daytime,
                false,
                0,
                Environment {
                    sun_angle: Some(540.0),
                    moon_phase: None
                }
            ),
            Some(1.5)
        );
    }

    #[test]
    fn environment_samples_are_shared_only_for_matching_world_state() {
        let mut cache = SampleCache::default();
        let mut calls = 0;
        let mut provider = |_| {
            calls += 1;
            Environment {
                sun_angle: Some(90.0),
                moon_phase: Some(3),
            }
        };
        let position = glam::DVec3::new(1.0, 2.0, 3.0);
        for _ in 0..10 {
            cache.sample((1, 2, 3), "minecraft:overworld", position, &mut provider);
        }
        cache.sample(
            (1, 2, 3),
            "minecraft:overworld",
            position + glam::DVec3::X,
            &mut provider,
        );
        cache.sample((2, 2, 4), "minecraft:overworld", position, &mut provider);
        cache.sample((2, 2, 4), "minecraft:the_nether", position, &mut provider);
        drop(provider);
        assert_eq!(calls, 4);

        let mut calls = 0;
        let mut missing = |_| {
            calls += 1;
            Environment::default()
        };
        cache.sample((3, 2, 5), "minecraft:overworld", position, &mut missing);
        cache.sample((3, 2, 5), "minecraft:overworld", position, &mut missing);
        drop(missing);
        assert_eq!(calls, 2);
    }

    #[test]
    fn demo_clock_reads_the_day_and_moon_timelines() {
        use native_resources::packs::ResourceProvider;
        struct Pack;
        impl ResourceProvider for Pack {
            fn read_asset(&mut self, _: &str) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
                let value = match path {
                    "data/minecraft/timeline/day.json" => {
                        serde_json::json!({"clock":"minecraft:overworld","period_ticks":24000,"tracks":{"minecraft:visual/sun_angle":{"keyframes":[{"ticks":0,"value":180.0}]}}})
                    }
                    "data/minecraft/timeline/moon.json" => {
                        serde_json::json!({"clock":"minecraft:overworld","period_ticks":192000,"tracks":{"minecraft:visual/moon_phase":{"keyframes":[{"ticks":0,"value":"new_moon"}]}}})
                    }
                    _ => return Ok(None),
                };
                Ok(Some(serde_json::to_vec(&value)?))
            }
        }
        let time = DemoTime::load(&mut Pack).unwrap();
        assert_eq!(
            time.sample(5),
            Environment {
                sun_angle: Some(180.0),
                moon_phase: Some(4)
            }
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn time_property_matches_java_with_repeated_ticks_and_all_sources() -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        use std::{path::PathBuf, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game)?;
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(metadata["id"] == "26.3", "unexpected Minecraft version");
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .context("set MINECRAFT_JAVA_HOME to the Java 25 JDK")?
            .join("bin");
        let temp = tempfile::tempdir()?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"]
            .as_array()
            .context("missing libraries")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths)?;
        let source = temp.path().join("ClockTimeOracle.java");
        std::fs::write(&source, include_str!("../tests/java/ClockTimeOracle.java"))?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "clock oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg("ClockTimeOracle")
            .output()?;
        ensure!(
            output.status.success(),
            "clock oracle failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout)?;
        let maximum = output
            .lines()
            .find_map(|line| line.strip_prefix("I "))
            .context("missing Java clock stack size")?
            .parse::<u32>()?;
        assert_eq!(
            native_session::inventory::ordinary_item_default_max("minecraft:clock"),
            Some(maximum)
        );
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("C "))
            .collect();
        ensure!(rows.len() == 1_440, "unexpected Java clock result count");
        let mut property = TimeProperty::with_seed(1_234_567);
        for (index, row) in rows.iter().enumerate() {
            if index % 240 == 0 {
                property = TimeProperty::with_seed(1_234_567);
            }
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() == 8, "invalid clock result: {row}");
            let source = Source::parse(fields[1]).context("unknown clock source")?;
            let wobble: bool = fields[2].parse()?;
            let tick: i64 = fields[3].parse()?;
            let environment = Environment {
                sun_angle: Some(f32::from_bits(fields[4].parse::<i32>()? as u32)),
                moon_phase: Some(fields[5].parse()?),
            };
            let expected = fields[6].parse::<i32>()? as u32;
            assert_eq!(
                property
                    .sample(source, wobble, tick, environment)
                    .unwrap()
                    .to_bits(),
                expected,
                "{row}"
            );
            assert_eq!(
                property.random.next_int(),
                fields[7].parse::<i32>()?,
                "{row}"
            );
        }
        Ok(())
    }
}
