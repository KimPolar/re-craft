//! Seed-dependent End spike layout in Java 26.3.
use anyhow::{Context, Result, ensure};
use native_core::random::{DecorationRandom, LegacyRandom};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndSpike {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}

impl EndSpike {
    pub fn is_center_within_chunk(&self, origin: [i32; 3]) -> bool {
        origin[0].div_euclid(16) == self.center_x.div_euclid(16)
            && origin[2].div_euclid(16) == self.center_z.div_euclid(16)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EndSpikeFeature {
    pub spikes: Vec<EndSpike>,
    pub crystal_invulnerable: bool,
    pub beam_target: Option<[i32; 3]>,
}

impl EndSpikeFeature {
    pub fn decode(value: &Value) -> Result<Self> {
        fn integer(value: &Value) -> Result<i32> {
            // Java's integer codec narrows integral JSON numbers to 32 bits.
            value
                .as_i64()
                .map(|number| number as i32)
                .or_else(|| value.as_u64().map(|number| number as i32))
                .context("unsupported End spike integer")
        }
        fn optional_integer(value: &Value, name: &str) -> Result<i32> {
            value
                .get(name)
                .map(integer)
                .transpose()
                .map(|v| v.unwrap_or(0))
        }
        fn optional_boolean(value: &Value, name: &str) -> Result<bool> {
            value
                .get(name)
                .map(|v| v.as_bool().context("invalid End spike boolean"))
                .transpose()
                .map(|v| v.unwrap_or(false))
        }
        let entries = value
            .get("spikes")
            .and_then(Value::as_array)
            .context("missing End spikes")?;
        let mut spikes = Vec::with_capacity(entries.len());
        for entry in entries {
            ensure!(entry.is_object(), "invalid End spike entry");
            spikes.push(EndSpike {
                center_x: optional_integer(entry, "centerX")?,
                center_z: optional_integer(entry, "centerZ")?,
                radius: optional_integer(entry, "radius")?,
                height: optional_integer(entry, "height")?,
                guarded: optional_boolean(entry, "guarded")?,
            });
        }
        let beam_target = value
            .get("crystal_beam_target")
            .map(|value| -> Result<[i32; 3]> {
                let values = value
                    .as_array()
                    .context("invalid End crystal beam target")?;
                ensure!(values.len() == 3, "invalid End crystal beam target length");
                Ok([
                    integer(&values[0])?,
                    integer(&values[1])?,
                    integer(&values[2])?,
                ])
            })
            .transpose()?;
        Ok(Self {
            spikes,
            crystal_invulnerable: optional_boolean(value, "crystal_invulnerable")?,
            beam_target,
        })
    }

    pub fn has_spike_in_chunk(&self, world_seed: i64, origin: [i32; 3]) -> bool {
        if self.spikes.is_empty() {
            end_spikes_for_seed(world_seed)
                .iter()
                .any(|spike| spike.is_center_within_chunk(origin))
        } else {
            self.spikes
                .iter()
                .any(|spike| spike.is_center_within_chunk(origin))
        }
    }

    pub fn place(
        &self,
        world: &mut impl EndSpikeWorld,
        random: &mut DecorationRandom,
        world_seed: i64,
        origin: [i32; 3],
    ) -> Result<bool> {
        place_end_spikes(
            world,
            random,
            origin,
            world_seed,
            &self.spikes,
            self.crystal_invulnerable,
            self.beam_target,
        )
    }
}

/// Java derives a 16-bit layout key from the world seed and shuffles ten
/// indices with a separate legacy random source. No heap allocation is needed.
pub fn end_spikes_for_seed(world_seed: i64) -> [EndSpike; 10] {
    // These are Java 26.3's floored circle coordinates. Keeping the resulting
    // integers avoids platform-dependent trigonometry, especially near zero.
    const CENTERS: [(i32, i32); 10] = [
        (42, 0),
        (33, 24),
        (12, 39),
        (-13, 39),
        (-34, 24),
        (-42, -1),
        (-34, -25),
        (-13, -40),
        (12, -40),
        (33, -25),
    ];
    let key = (LegacyRandom::new(world_seed).next_long() as u64 & 0xffff) as i64;
    let mut random = LegacyRandom::new(key);
    let mut order = [0_i32, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    for len in (2..=order.len()).rev() {
        let other = random
            .next_int_bound(len as i32)
            .expect("positive spike shuffle bound") as usize;
        order.swap(len - 1, other);
    }
    std::array::from_fn(|index| {
        let value = order[index];
        EndSpike {
            center_x: CENTERS[index].0,
            center_z: CENTERS[index].1,
            radius: 2 + value / 3,
            height: 76 + value * 3,
            guarded: value == 1 || value == 2,
        }
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndSpikeBlock {
    Air,
    Obsidian,
    Bedrock,
    IronBars {
        north: bool,
        south: bool,
        west: bool,
        east: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EndSpikeCrystal {
    pub position: [f64; 3],
    pub yaw: f32,
    pub invulnerable: bool,
    pub beam_target: Option<[i32; 3]>,
}

/// The caller must apply generation-region flag-3 block and entity effects.
pub trait EndSpikeWorld {
    fn min_y(&self) -> i32;
    fn write_spike_block(&mut self, pos: [i32; 3], block: EndSpikeBlock) -> Result<bool>;
    /// Java can refuse to construct the crystal when its entity type is disabled.
    fn create_end_crystal(&mut self) -> Result<bool>;
    fn add_end_crystal(&mut self, crystal: EndSpikeCrystal) -> Result<bool>;
    /// Compute the actual fire state from the current world and write it.
    fn write_spike_fire(&mut self, pos: [i32; 3]) -> Result<bool>;
}

/// Execute configured spikes whose centers lie in the origin chunk. Empty
/// configurations use the seed-derived vanilla layout. Java reports success
/// even when no spike matches or the region rejects all writes.
pub fn place_end_spikes(
    world: &mut impl EndSpikeWorld,
    random: &mut DecorationRandom,
    origin: [i32; 3],
    world_seed: i64,
    configured: &[EndSpike],
    crystal_invulnerable: bool,
    beam_target: Option<[i32; 3]>,
) -> Result<bool> {
    let vanilla;
    let spikes = if configured.is_empty() {
        vanilla = end_spikes_for_seed(world_seed);
        &vanilla[..]
    } else {
        configured
    };
    for spike in spikes {
        if !spike.is_center_within_chunk(origin) {
            continue;
        }
        ensure!(
            spike.radius >= 0,
            "negative End spike radius is unsupported"
        );
        let min_x = spike
            .center_x
            .checked_sub(spike.radius)
            .context("End spike X overflow")?;
        let max_x = spike
            .center_x
            .checked_add(spike.radius)
            .context("End spike X overflow")?;
        let min_z = spike
            .center_z
            .checked_sub(spike.radius)
            .context("End spike Z overflow")?;
        let max_z = spike
            .center_z
            .checked_add(spike.radius)
            .context("End spike Z overflow")?;
        let top = spike
            .height
            .checked_add(10)
            .context("End spike height overflow")?;
        let min_y = world.min_y().min(top);
        let max_y = world.min_y().max(top);
        let width = i64::from(spike.radius) * 2 + 1;
        let height = i64::from(max_y) - i64::from(min_y) + 1;
        ensure!(
            width
                .checked_mul(width)
                .and_then(|area| area.checked_mul(height))
                .is_some_and(|volume| volume <= 4_194_304),
            "End spike volume is unsupported"
        );
        let distance_limit = i64::from(spike.radius) * i64::from(spike.radius) + 1;
        // BlockPos.betweenClosed visits X first, then Y, then Z.
        for z in min_z..=max_z {
            for y in min_y..=max_y {
                for x in min_x..=max_x {
                    let dx = i64::from(x) - i64::from(spike.center_x);
                    let dz = i64::from(z) - i64::from(spike.center_z);
                    let block = if dx * dx + dz * dz <= distance_limit && y < spike.height {
                        Some(EndSpikeBlock::Obsidian)
                    } else if y > 65 {
                        Some(EndSpikeBlock::Air)
                    } else {
                        None
                    };
                    if let Some(block) = block {
                        world.write_spike_block([x, y, z], block)?;
                    }
                }
            }
        }
        if spike.guarded {
            for x in -2_i32..=2 {
                for z in -2_i32..=2 {
                    for y in 0_i32..=3 {
                        let roof = y == 3;
                        if x.abs() != 2 && z.abs() != 2 && !roof {
                            continue;
                        }
                        let along_z = x.abs() == 2 || roof;
                        let along_x = z.abs() == 2 || roof;
                        world.write_spike_block(
                            [
                                spike.center_x.wrapping_add(x),
                                spike.height.wrapping_add(y),
                                spike.center_z.wrapping_add(z),
                            ],
                            EndSpikeBlock::IronBars {
                                north: along_z && z != -2,
                                south: along_z && z != 2,
                                west: along_x && x != -2,
                                east: along_x && x != 2,
                            },
                        )?;
                    }
                }
            }
        }
        if world.create_end_crystal()? {
            let crystal_y = spike.height + 1;
            world.add_end_crystal(EndSpikeCrystal {
                position: [
                    f64::from(spike.center_x) + 0.5,
                    f64::from(crystal_y),
                    f64::from(spike.center_z) + 0.5,
                ],
                yaw: random.next_float() * 360.0,
                invulnerable: crystal_invulnerable,
                beam_target,
            })?;
            world.write_spike_block(
                [spike.center_x, spike.height, spike.center_z],
                EndSpikeBlock::Bedrock,
            )?;
            world.write_spike_fire([spike.center_x, crystal_y, spike.center_z])?;
        }
    }
    Ok(true)
}
