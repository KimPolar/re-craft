//! Java 26.3 huge fungus generation, with world-owned block effects.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use native_core::random::DecorationRandom;
use serde_json::{Value, json};

use crate::{
    disk_feature::{BlockPredicate, DiskWorld},
    packs::ResourceId,
};

/// Distinct write paths used by the Java feature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FungusWrite {
    ClearOrigin,
    Update,
    Vine,
}

/// The world must apply the actual write and destruction effects, or fail.
pub trait FungusWorld: DiskWorld {
    fn fungus_same_block(&mut self, a: &Self::State, b: &Self::State) -> Result<bool>;
    fn fungus_can_be_replaced(&mut self, state: &Self::State) -> Result<bool>;
    fn fungus_write(&mut self, pos: [i32; 3], state: &Self::State, kind: FungusWrite)
    -> Result<()>;
    fn fungus_destroy_with_drops(&mut self, pos: [i32; 3]) -> Result<()>;
}

pub struct HugeFungusFeature<S> {
    base: S,
    stem: S,
    hat: S,
    decor: S,
    air: S,
    vine: S,
    vine_plant: S,
    replaceable: BlockPredicate,
    planted: bool,
}

impl<S: Clone + Eq> HugeFungusFeature<S> {
    pub fn decode(value: &Value, resolve: &mut impl FnMut(&Value) -> Result<S>) -> Result<Self> {
        let kind = ResourceId::parse(
            value
                .get("type")
                .and_then(Value::as_str)
                .context("missing fungus type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "huge_fungus",
            "wrong fungus feature type"
        );
        let get = |name: &str| {
            value
                .get(name)
                .with_context(|| format!("missing fungus {name}"))
        };
        let planted = value
            .get("planted")
            .map(|v| v.as_bool().context("invalid planted flag"))
            .transpose()?
            .unwrap_or(false);
        Ok(Self {
            base: resolve(get("valid_base_block")?)?,
            stem: resolve(get("stem_state")?)?,
            hat: resolve(get("hat_state")?)?,
            decor: resolve(get("decor_state")?)?,
            air: resolve(&json!("minecraft:air"))?,
            vine: resolve(&json!("minecraft:weeping_vines"))?,
            vine_plant: resolve(&json!("minecraft:weeping_vines_plant"))?,
            replaceable: BlockPredicate::decode(get("replaceable_blocks")?)?,
            planted,
        })
    }

    pub fn required_tags(&self) -> BTreeSet<ResourceId> {
        self.replaceable.required_tags()
    }
    pub fn required_blocks(&self) -> BTreeSet<ResourceId> {
        let mut blocks = self.replaceable.required_blocks();
        blocks.extend(
            [
                "minecraft:air",
                "minecraft:nether_wart_block",
                "minecraft:weeping_vines",
                "minecraft:weeping_vines_plant",
            ]
            .into_iter()
            .map(|id| ResourceId::parse(id).expect("constant block ID")),
        );
        blocks
    }
    pub fn needs_survival(&self, name: &str) -> bool {
        self.replaceable.needs_survival(name)
    }

    pub fn place<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
        generator_depth: i32,
    ) -> Result<bool> {
        let below = world.block(offset(origin, 0, -1, 0))?;
        if !world.fungus_same_block(&below, &self.base)? {
            return Ok(false);
        }
        let mut height = random.next_int_bound(10).context("fungus height bound")? + 4;
        if random.next_int_bound(12).context("fungus height bound")? == 0 {
            height *= 2;
        }
        if !self.planted && origin[1].wrapping_add(height).wrapping_add(1) >= generator_depth {
            return Ok(false);
        }
        let huge = !self.planted && random.next_float() < 0.06f32;
        world.fungus_write(origin, &self.air, FungusWrite::ClearOrigin)?;
        self.stem(world, random, origin, height, huge)?;
        self.hat(world, random, origin, height, huge)?;
        Ok(true)
    }

    fn replaceable<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        pos: [i32; 3],
        predicate: bool,
    ) -> Result<bool> {
        let current = world.block(pos)?;
        if world.fungus_can_be_replaced(&current)? {
            return Ok(true);
        }
        if predicate {
            self.replaceable.test(world, pos)
        } else {
            Ok(false)
        }
    }

    fn stem<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
        height: i32,
        huge: bool,
    ) -> Result<()> {
        let radius: i32 = i32::from(huge);
        for x in -radius..=radius {
            for z in -radius..=radius {
                let corner = huge && x.abs() == radius && z.abs() == radius;
                for y in 0..height {
                    let pos = offset(origin, x, y, z);
                    if !self.replaceable(world, pos, true)? {
                        continue;
                    }
                    if self.planted {
                        let below = world.block(offset(pos, 0, -1, 0))?;
                        if !world.is_air(&below)? {
                            world.fungus_destroy_with_drops(pos)?;
                        }
                        world.fungus_write(pos, &self.stem, FungusWrite::Update)?;
                    } else if !corner || random.next_float() < 0.1f32 {
                        world.fungus_write(pos, &self.stem, FungusWrite::Update)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn hat<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
        height: i32,
        huge: bool,
    ) -> Result<()> {
        let crimson = world.block_is(
            &self.hat,
            &ResourceId::parse("minecraft:nether_wart_block")?,
        )?;
        let hat_height = (random
            .next_int_bound(1 + height / 3)
            .context("fungus hat bound")?
            + 5)
        .min(height);
        let start = height - hat_height;
        for y in start..=height {
            let mut radius =
                if y < height - random.next_int_bound(3).context("fungus hat radius")? {
                    2
                } else {
                    1
                };
            if hat_height > 8 && y < start + 4 {
                radius = 3;
            }
            if huge {
                radius += 1;
            }
            for x in -radius..=radius {
                for z in -radius..=radius {
                    let x_edge = x == -radius || x == radius;
                    let z_edge = z == -radius || z == radius;
                    let interior = !x_edge && !z_edge && y != height;
                    let corner = x_edge && z_edge;
                    let drop = y < start + 3;
                    let pos = offset(origin, x, y, z);
                    if !self.replaceable(world, pos, false)? {
                        continue;
                    }
                    if self.planted {
                        let below = world.block(offset(pos, 0, -1, 0))?;
                        if !world.is_air(&below)? {
                            world.fungus_destroy_with_drops(pos)?;
                        }
                    }
                    if drop {
                        if !interior {
                            self.hat_drop(world, random, pos, crimson)?;
                        }
                    } else if interior {
                        self.hat_block(
                            world,
                            random,
                            pos,
                            0.1,
                            0.2,
                            if crimson { 0.1 } else { 0.0 },
                        )?;
                    } else if corner {
                        self.hat_block(
                            world,
                            random,
                            pos,
                            0.01,
                            0.7,
                            if crimson { 0.083 } else { 0.0 },
                        )?;
                    } else {
                        self.hat_block(
                            world,
                            random,
                            pos,
                            0.0005,
                            0.98,
                            if crimson { 0.07 } else { 0.0 },
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn hat_block<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        pos: [i32; 3],
        decor: f32,
        hat: f32,
        vine: f32,
    ) -> Result<()> {
        if random.next_float() < decor {
            world.fungus_write(pos, &self.decor, FungusWrite::Update)?;
        } else if random.next_float() < hat {
            world.fungus_write(pos, &self.hat, FungusWrite::Update)?;
            if random.next_float() < vine {
                self.try_vines(world, random, pos)?;
            }
        }
        Ok(())
    }

    fn hat_drop<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        pos: [i32; 3],
        crimson: bool,
    ) -> Result<()> {
        let below = world.block(offset(pos, 0, -1, 0))?;
        if world.fungus_same_block(&below, &self.hat)? {
            world.fungus_write(pos, &self.hat, FungusWrite::Update)?;
        } else if f64::from(random.next_float()) < 0.15f64 {
            world.fungus_write(pos, &self.hat, FungusWrite::Update)?;
            if crimson && random.next_int_bound(11).context("fungus vine chance")? == 0 {
                self.try_vines(world, random, pos)?;
            }
        }
        Ok(())
    }

    fn try_vines<W: FungusWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        pos: [i32; 3],
    ) -> Result<()> {
        let mut current = offset(pos, 0, -1, 0);
        let state = world.block(current)?;
        if !world.is_air(&state)? {
            return Ok(());
        }
        let mut length = random.next_int_bound(5).context("vine length")? + 1;
        if random.next_int_bound(7).context("vine length")? == 0 {
            length *= 2;
        }
        for index in 0..=length {
            let state = world.block(current)?;
            if world.is_air(&state)? {
                let end = if index == length {
                    true
                } else {
                    let next = world.block(offset(current, 0, -1, 0))?;
                    !world.is_air(&next)?
                };
                if end {
                    let age = random.next_int_bound(3).context("vine age")? + 23;
                    let state = world.with_integer_property(self.vine.clone(), "age", age)?;
                    world.fungus_write(current, &state, FungusWrite::Vine)?;
                    break;
                }
                world.fungus_write(current, &self.vine_plant, FungusWrite::Vine)?;
            }
            current = offset(current, 0, -1, 0);
        }
        Ok(())
    }
}

fn offset(pos: [i32; 3], x: i32, y: i32, z: i32) -> [i32; 3] {
    [
        pos[0].wrapping_add(x),
        pos[1].wrapping_add(y),
        pos[2].wrapping_add(z),
    ]
}
