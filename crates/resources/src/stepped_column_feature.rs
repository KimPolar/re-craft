//! Java 26.3 stepped column clusters, including ordered random candidates.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use native_core::random::DecorationRandom;
use serde_json::Value;

use crate::{
    disk_feature::{BlockPredicate, DiskWorld, Provider},
    packs::{ResourceId, ResourceProvider},
    placed_feature::IntProvider,
};

/// The caller must apply the generation region's flag-3 block effects.
pub trait SteppedColumnWorld: DiskWorld {
    fn level_min_y(&mut self) -> Result<i32>;
    fn level_max_y(&mut self) -> Result<i32>;
    fn write_stepped_block(&mut self, pos: [i32; 3], state: &Self::State) -> Result<bool>;
}

enum BlockSet {
    Tag(ResourceId),
    Blocks(Vec<ResourceId>),
}

impl BlockSet {
    fn decode(value: &Value) -> Result<Self> {
        if let Some(value) = value.as_str() {
            return if let Some(tag) = value.strip_prefix('#') {
                Ok(Self::Tag(ResourceId::parse(tag)?))
            } else {
                Ok(Self::Blocks(vec![ResourceId::parse(value)?]))
            };
        }
        let values = value
            .as_array()
            .context("invalid column support block set")?;
        ensure!(values.len() <= 4096, "too many column support blocks");
        Ok(Self::Blocks(
            values
                .iter()
                .map(|value| {
                    ResourceId::parse(value.as_str().context("invalid column support block")?)
                })
                .collect::<Result<_>>()?,
        ))
    }

    fn contains<W: DiskWorld>(&self, world: &mut W, state: &W::State) -> Result<bool> {
        match self {
            Self::Tag(tag) => world.in_tag(state, tag),
            Self::Blocks(blocks) => {
                for block in blocks {
                    if world.block_is(state, block)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }
}

pub struct SteppedColumnCluster<S> {
    block: Provider<S>,
    continue_through: BlockPredicate,
    can_replace: BlockPredicate,
    cannot_place_on: BlockSet,
    cluster_reach: IntProvider,
    column_count: IntProvider,
    column_reach: IntProvider,
    height: IntProvider,
}

impl<S: Clone + Eq> SteppedColumnCluster<S> {
    pub fn decode(
        resources: &mut impl ResourceProvider,
        value: &Value,
        resolve: &mut impl FnMut(&Value) -> Result<S>,
    ) -> Result<Self> {
        let kind = ResourceId::parse(
            value
                .get("type")
                .and_then(Value::as_str)
                .context("missing feature type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "stepped_column_cluster",
            "invalid column cluster type"
        );
        let integer = |name: &str, low: i32, high: i32| -> Result<IntProvider> {
            let provider = IntProvider::parse(
                value.get(name).with_context(|| format!("missing {name}"))?,
                0,
            )?;
            let (min, max) = provider.bounds();
            ensure!(min >= low && max <= high && min <= max, "invalid {name}");
            Ok(provider)
        };
        Ok(Self {
            block: Provider::load(
                resources,
                value.get("block").context("missing column block")?,
                resolve,
            )?,
            continue_through: BlockPredicate::decode(
                value
                    .get("continue_through")
                    .context("missing continuation predicate")?,
            )?,
            can_replace: BlockPredicate::decode(
                value
                    .get("can_replace")
                    .context("missing replacement predicate")?,
            )?,
            cannot_place_on: BlockSet::decode(
                value
                    .get("cannot_place_on")
                    .context("missing support blocks")?,
            )?,
            cluster_reach: integer("cluster_reach", 0, 13)?,
            column_count: integer("column_count", 1, 150)?,
            column_reach: integer("column_reach", 0, 3)?,
            height: integer("height", 1, 10)?,
        })
    }

    pub fn required_tags(&self) -> BTreeSet<ResourceId> {
        let mut tags = self.can_replace.required_tags();
        tags.extend(self.continue_through.required_tags());
        self.block.tags(&mut tags);
        if let BlockSet::Tag(tag) = &self.cannot_place_on {
            tags.insert(tag.clone());
        }
        tags
    }

    pub fn required_blocks(&self) -> BTreeSet<ResourceId> {
        let mut blocks = self.can_replace.required_blocks();
        blocks.extend(self.continue_through.required_blocks());
        self.block.blocks(&mut blocks);
        if let BlockSet::Blocks(values) = &self.cannot_place_on {
            blocks.extend(values.iter().cloned());
        }
        blocks
    }

    pub fn needs_survival(&self, name: &str) -> bool {
        self.can_replace.needs_survival(name)
            || self.continue_through.needs_survival(name)
            || self.block.needs_survival(name)
    }

    fn can_place<W: SteppedColumnWorld<State = S>>(
        &self,
        world: &mut W,
        pos: [i32; 3],
    ) -> Result<bool> {
        if !self.can_replace.test(world, pos)? {
            return Ok(false);
        }
        let below = world.block([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
        Ok(!world.is_air(&below)? && !self.cannot_place_on.contains(world, &below)?)
    }

    fn find_surface<W: SteppedColumnWorld<State = S>>(
        &self,
        world: &mut W,
        mut pos: [i32; 3],
        mut distance: i32,
    ) -> Result<Option<[i32; 3]>> {
        let min_y = world.level_min_y()?.wrapping_add(1);
        while pos[1] > min_y && distance > 0 {
            distance -= 1;
            if self.can_place(world, pos)? {
                return Ok(Some(pos));
            }
            pos[1] = pos[1].wrapping_sub(1);
        }
        Ok(None)
    }

    fn find_air<W: SteppedColumnWorld<State = S>>(
        &self,
        world: &mut W,
        mut pos: [i32; 3],
        mut distance: i32,
    ) -> Result<Option<[i32; 3]>> {
        let max_y = world.level_max_y()?;
        while pos[1] <= max_y && distance > 0 {
            distance -= 1;
            let state = world.block(pos)?;
            if self.cannot_place_on.contains(world, &state)? {
                return Ok(None);
            }
            if world.is_air(&state)? {
                return Ok(Some(pos));
            }
            pos[1] = pos[1].wrapping_add(1);
        }
        Ok(None)
    }

    fn place_column<W: SteppedColumnWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        center: [i32; 3],
        height: i32,
        reach: i32,
    ) -> Result<bool> {
        let mut placed = false;
        // BlockPos.betweenClosed advances X before Z.
        for dz in -reach..=reach {
            for dx in -reach..=reach {
                let pos = [
                    center[0].wrapping_add(dx),
                    center[1],
                    center[2].wrapping_add(dz),
                ];
                let distance = dx.abs() + dz.abs();
                let start = if self.can_replace.test(world, pos)? {
                    self.find_surface(world, pos, distance)?
                } else {
                    self.find_air(world, pos, distance)?
                };
                let Some(mut cursor) = start else {
                    continue;
                };
                let mut remaining = height - distance / 2;
                while remaining >= 0 {
                    if self.can_replace.test(world, cursor)? {
                        let block = match self.block.state(world, random, cursor)? {
                            Some(block) => block,
                            None => world.block(cursor)?,
                        };
                        world.write_stepped_block(cursor, &block)?;
                        cursor[1] = cursor[1].wrapping_add(1);
                        placed = true;
                    } else if self.continue_through.test(world, cursor)? {
                        cursor[1] = cursor[1].wrapping_add(1);
                    } else {
                        break;
                    }
                    remaining -= 1;
                }
            }
        }
        Ok(placed)
    }

    pub fn place<W: SteppedColumnWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
    ) -> Result<bool> {
        if !self.can_place(world, origin)? {
            return Ok(false);
        }
        let height = self.height.sample(random);
        let reach = height.min(self.cluster_reach.sample(random));
        let count = self.column_count.sample(random);
        let width = reach * 2 + 1;
        let mut placed = false;
        for _ in 0..count {
            let x = random
                .next_int_bound(width)
                .context("invalid column candidate width")?;
            // Java samples the fixed Y range as well, consuming one random value.
            random
                .next_int_bound(1)
                .context("invalid column candidate height")?;
            let z = random
                .next_int_bound(width)
                .context("invalid column candidate depth")?;
            let candidate = [
                origin[0].wrapping_sub(reach).wrapping_add(x),
                origin[1],
                origin[2].wrapping_sub(reach).wrapping_add(z),
            ];
            let distance = x.abs_diff(reach) as i32 + z.abs_diff(reach) as i32;
            let candidate_height = height - distance;
            if candidate_height >= 0 {
                let column_reach = self.column_reach.sample(random);
                placed |=
                    self.place_column(world, random, candidate, candidate_height, column_reach)?;
            }
        }
        Ok(placed)
    }
}
