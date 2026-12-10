//! Resumable execution of one Java 26.3 natural-spawn category attempt.
//!
//! The world supplies live player, biome, structure, placement, entity and
//! save-state operations. A failed callback leaves the attempt terminal: the
//! caller must not treat a partially executed attempt as a harmless miss.

use anyhow::{Result, bail};
use glam::{DVec3, IVec3};
use native_core::random::LegacyRandom;
use native_resources::{entity_category::EntityCategory, mob_spawns::MobSpawnEntry};
use native_world::loaded::ChunkPos;

/// World operations are called in Java's order and receive the shared level
/// RNG wherever the operation may draw from it. Implementations must not
/// return an ordinary rejection when required world or entity data is missing.
pub trait NaturalSpawnWorld {
    type Mob;
    type Group;

    fn prepare(&mut self, random: &mut LegacyRandom) -> Result<()>;
    fn initial_is_conductor(&mut self, position: IVec3, random: &mut LegacyRandom) -> Result<bool>;
    fn nearest_player_distance_squared(
        &mut self,
        center: DVec3,
        random: &mut LegacyRandom,
    ) -> Result<Option<f64>>;
    /// `None` means the world spawn belongs to a different dimension.
    fn world_spawn(&mut self, random: &mut LegacyRandom) -> Result<Option<IVec3>>;
    fn can_spawn_in_chunk(&mut self, chunk: ChunkPos, random: &mut LegacyRandom) -> Result<bool>;
    /// Select the actual biome/structure spawn entry, including any
    /// category-specific random checks, or return `None` for an empty choice.
    fn choose_spawn(
        &mut self,
        category: EntityCategory,
        position: IVec3,
        random: &mut LegacyRandom,
    ) -> Result<Option<MobSpawnEntry>>;
    /// Includes the entry's registry, structure, placement, spawn-rule and
    /// collision checks, in the same order as Java.
    fn can_spawn_type(
        &mut self,
        category: EntityCategory,
        entry: &MobSpawnEntry,
        position: IVec3,
        player_distance_squared: f64,
        random: &mut LegacyRandom,
    ) -> Result<bool>;
    fn can_spawn_cost(
        &mut self,
        entry: &MobSpawnEntry,
        position: IVec3,
        random: &mut LegacyRandom,
    ) -> Result<bool>;
    /// `None` represents Java's failed entity construction and ends the pass.
    /// Java catches constructor exceptions here; unsupported world state must
    /// instead be reported as an error so it cannot be silently discarded.
    fn create_mob(
        &mut self,
        entry: &MobSpawnEntry,
        random: &mut LegacyRandom,
    ) -> Result<Option<Self::Mob>>;
    fn place_mob(
        &mut self,
        mob: &mut Self::Mob,
        center: DVec3,
        yaw: f32,
        random: &mut LegacyRandom,
    ) -> Result<()>;
    fn can_spawn_mob(
        &mut self,
        mob: &mut Self::Mob,
        player_distance_squared: f64,
        random: &mut LegacyRandom,
    ) -> Result<bool>;
    fn finalize_mob(
        &mut self,
        mob: &mut Self::Mob,
        previous_group: Option<Self::Group>,
        random: &mut LegacyRandom,
    ) -> Result<Option<Self::Group>>;
    fn add_mob_with_passengers(
        &mut self,
        mob: &mut Self::Mob,
        random: &mut LegacyRandom,
    ) -> Result<()>;
    fn after_spawn(&mut self, mob: &mut Self::Mob, random: &mut LegacyRandom) -> Result<()>;
    fn max_cluster_size(&mut self, mob: &Self::Mob, random: &mut LegacyRandom) -> Result<i32>;
    fn max_group_size_reached(
        &mut self,
        mob: &Self::Mob,
        group_spawned: i32,
        random: &mut LegacyRandom,
    ) -> Result<bool>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NaturalSpawnProgress {
    Pending,
    Finished { spawned: i32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Prepare,
    Group,
    Attempt,
    Finished,
    Failed,
}

/// Owns the candidate and group state while the caller retains the level RNG
/// and all live world state. Other tick work must not interleave with a yield.
pub struct NaturalSpawnAttempt<G> {
    category: EntityCategory,
    source_chunk: ChunkPos,
    initial: IVec3,
    phase: Phase,
    groups_started: u8,
    x: i32,
    z: i32,
    attempts: i32,
    limit: i32,
    total_spawned: i32,
    group_spawned: i32,
    entry: Option<MobSpawnEntry>,
    group: Option<G>,
}

impl<G> NaturalSpawnAttempt<G> {
    pub fn new(category: EntityCategory, source_chunk: ChunkPos, initial: IVec3) -> Self {
        Self {
            category,
            source_chunk,
            initial,
            phase: Phase::Prepare,
            groups_started: 0,
            x: initial.x,
            z: initial.z,
            attempts: 0,
            limit: 0,
            total_spawned: 0,
            group_spawned: 0,
            entry: None,
            group: None,
        }
    }

    /// Execute at most `budget` bounded state transitions. The same world and
    /// RNG must be retained, without interleaved work, until completion.
    pub fn advance<W: NaturalSpawnWorld<Group = G>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
        budget: usize,
    ) -> Result<NaturalSpawnProgress> {
        if self.phase == Phase::Failed {
            bail!("natural spawn attempt has already failed");
        }
        for _ in 0..budget {
            if self.phase == Phase::Finished {
                break;
            }
            if let Err(error) = self.step(world, random) {
                self.phase = Phase::Failed;
                return Err(error);
            }
        }
        Ok(if self.phase == Phase::Finished {
            NaturalSpawnProgress::Finished {
                spawned: self.total_spawned,
            }
        } else {
            NaturalSpawnProgress::Pending
        })
    }

    fn step<W: NaturalSpawnWorld<Group = G>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
    ) -> Result<()> {
        match self.phase {
            Phase::Prepare => {
                world.prepare(random)?;
                self.phase = if world.initial_is_conductor(self.initial, random)? {
                    Phase::Finished
                } else {
                    Phase::Group
                };
            }
            Phase::Group => {
                if self.groups_started == 3 {
                    self.phase = Phase::Finished;
                    return Ok(());
                }
                self.groups_started += 1;
                self.x = self.initial.x;
                self.z = self.initial.z;
                self.limit = (random.next_float() * 4.0_f32).ceil() as i32;
                self.attempts = 0;
                self.group_spawned = 0;
                self.entry = None;
                self.group = None;
                self.phase = Phase::Attempt;
            }
            Phase::Attempt => {
                if self.attempts >= self.limit {
                    self.phase = Phase::Group;
                    return Ok(());
                }
                self.x = self
                    .x
                    .wrapping_add(random.next_int_bound(6).expect("positive bound"))
                    .wrapping_sub(random.next_int_bound(6).expect("positive bound"));
                self.z = self
                    .z
                    .wrapping_add(random.next_int_bound(6).expect("positive bound"))
                    .wrapping_sub(random.next_int_bound(6).expect("positive bound"));
                let position = IVec3::new(self.x, self.initial.y, self.z);
                let center = DVec3::new(
                    f64::from(self.x) + 0.5,
                    f64::from(self.initial.y),
                    f64::from(self.z) + 0.5,
                );
                let distance = world.nearest_player_distance_squared(center, random)?;
                if let Some(distance) = distance
                    // Java's `dcmpg` admits NaN here; a real player distance
                    // is normally finite, but the branch still has this order.
                    && (distance > 576.0 || distance.is_nan())
                    && !spawn_point_too_close(world.world_spawn(random)?, center)
                {
                    let chunk = ChunkPos {
                        x: self.x.div_euclid(16),
                        z: self.z.div_euclid(16),
                    };
                    if chunk == self.source_chunk || world.can_spawn_in_chunk(chunk, random)? {
                        self.attempt_spawn(world, random, position, center, distance)?;
                    }
                }
                self.attempts = self.attempts.wrapping_add(1);
            }
            Phase::Finished => {}
            Phase::Failed => bail!("natural spawn attempt has already failed"),
        }
        Ok(())
    }

    fn attempt_spawn<W: NaturalSpawnWorld<Group = G>>(
        &mut self,
        world: &mut W,
        random: &mut LegacyRandom,
        position: IVec3,
        center: DVec3,
        distance: f64,
    ) -> Result<()> {
        if self.entry.is_none() {
            let Some(entry) = world.choose_spawn(self.category, position, random)? else {
                self.phase = Phase::Group;
                return Ok(());
            };
            self.limit = entry.sample_count(random);
            self.entry = Some(entry);
        }
        let entry = self.entry.as_ref().expect("selected spawn entry");
        if !world.can_spawn_type(self.category, entry, position, distance, random)?
            || !world.can_spawn_cost(entry, position, random)?
        {
            return Ok(());
        }
        let Some(mut mob) = world.create_mob(entry, random)? else {
            self.phase = Phase::Finished;
            return Ok(());
        };
        let yaw = random.next_float() * 360.0_f32;
        world.place_mob(&mut mob, center, yaw, random)?;
        if !world.can_spawn_mob(&mut mob, distance, random)? {
            return Ok(());
        }
        self.group = world.finalize_mob(&mut mob, self.group.take(), random)?;
        self.total_spawned = self.total_spawned.wrapping_add(1);
        self.group_spawned = self.group_spawned.wrapping_add(1);
        world.add_mob_with_passengers(&mut mob, random)?;
        world.after_spawn(&mut mob, random)?;
        if self.total_spawned >= world.max_cluster_size(&mob, random)? {
            self.phase = Phase::Finished;
        } else if world.max_group_size_reached(&mob, self.group_spawned, random)? {
            self.phase = Phase::Group;
        }
        Ok(())
    }
}

fn spawn_point_too_close(spawn: Option<IVec3>, candidate: DVec3) -> bool {
    let Some(spawn) = spawn else { return false };
    let dx = f64::from(spawn.x) + 0.5 - candidate.x;
    let dy = f64::from(spawn.y) + 0.5 - candidate.y;
    let dz = f64::from(spawn.z) + 0.5 - candidate.z;
    (dx * dx + dy * dy) + dz * dz < 576.0
}
