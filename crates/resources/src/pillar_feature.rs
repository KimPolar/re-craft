//! Java 26.3 single-block pillars and projected patchy squares.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use native_core::random::DecorationRandom;
use serde_json::Value;

use crate::{
    disk_feature::{BlockPredicate, DiskWorld, Provider},
    packs::{ResourceId, ResourceProvider},
    placed_feature::IntProvider,
};

/// The caller owns block effects and must reject states it cannot preserve.
pub trait PillarWorld: DiskWorld {
    /// Apply WorldGenLevel.setBlock with flag 2, or fail transactionally.
    fn write_pillar_block(&mut self, pos: [i32; 3], state: &Self::State) -> Result<()>;
}

pub struct SingleBlockPillar<S> {
    block: Provider<S>,
    can_replace: BlockPredicate,
    direction: [i32; 3],
    chance: f32,
    cap: Option<Value>,
}

impl<S: Clone + Eq> SingleBlockPillar<S> {
    pub fn decode(
        resources: &mut impl ResourceProvider,
        value: &Value,
        resolve: &mut impl FnMut(&Value) -> Result<S>,
    ) -> Result<Self> {
        check_type(value, "single_block_pillar")?;
        let direction = match value
            .get("direction")
            .and_then(Value::as_str)
            .context("missing pillar direction")?
        {
            "down" => [0, -1, 0],
            "up" => [0, 1, 0],
            "north" => [0, 0, -1],
            "south" => [0, 0, 1],
            "west" => [-1, 0, 0],
            "east" => [1, 0, 0],
            _ => bail!("invalid pillar direction"),
        };
        let chance = match value.get("chance_to_continue") {
            Some(chance) => chance.as_f64().context("invalid pillar chance")? as f32,
            None => 1.0,
        };
        ensure!(
            chance.is_finite() && (0.0..=1.0).contains(&chance),
            "invalid pillar chance"
        );
        Ok(Self {
            block: Provider::load(
                resources,
                value.get("block").context("missing pillar block")?,
                resolve,
            )?,
            can_replace: BlockPredicate::decode(
                value
                    .get("can_replace")
                    .context("missing pillar predicate")?,
            )?,
            direction,
            chance,
            cap: value.get("cap_feature").cloned(),
        })
    }
    pub fn cap_feature(&self) -> Option<&Value> {
        self.cap.as_ref()
    }
    pub fn required_tags(&self) -> BTreeSet<ResourceId> {
        let mut result = self.can_replace.required_tags();
        self.block.tags(&mut result);
        result
    }
    pub fn required_blocks(&self) -> BTreeSet<ResourceId> {
        let mut result = self.can_replace.required_blocks();
        self.block.blocks(&mut result);
        result
    }
    pub fn needs_survival(&self, name: &str) -> bool {
        self.can_replace.needs_survival(name) || self.block.needs_survival(name)
    }
    pub fn place<W: PillarWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
        mut cap: impl FnMut(&mut W, &mut DecorationRandom, [i32; 3]) -> Result<bool>,
    ) -> Result<bool> {
        let mut pos = origin;
        while self.can_replace.test(world, pos)? && random.next_float() < self.chance {
            if !world.inside_build_height(pos[1])? {
                break;
            }
            // getState falls back to the current block when a rule-based
            // provider has no matching optional result.
            let block = match self.block.state(world, random, pos)? {
                Some(block) => block,
                None => world.block(pos)?,
            };
            world.write_pillar_block(pos, &block)?;
            pos = offset(pos, self.direction);
        }
        pos = offset(pos, self.direction.map(i32::wrapping_neg));
        if self.cap.is_some() {
            cap(world, random, pos)?;
        }
        Ok(true)
    }
}

pub struct ProjectedPatch<S> {
    block: Provider<S>,
    project_through: BlockPredicate,
    size: IntProvider,
    max_projection: i32,
}

impl<S: Clone + Eq> ProjectedPatch<S> {
    pub fn decode(
        resources: &mut impl ResourceProvider,
        value: &Value,
        resolve: &mut impl FnMut(&Value) -> Result<S>,
    ) -> Result<Self> {
        check_type(value, "projected_random_patchy_square")?;
        let size = IntProvider::parse(value.get("size").context("missing patch size")?, 0)?;
        let (min, max) = size.bounds();
        ensure!(min >= 1 && max <= 16, "invalid patch size");
        let max_projection = value
            .get("max_projection_height")
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .context("invalid projection height")?;
        ensure!(max_projection >= 0, "invalid projection height");
        Ok(Self {
            block: Provider::load(
                resources,
                value.get("block").context("missing patch block")?,
                resolve,
            )?,
            project_through: BlockPredicate::decode(
                value
                    .get("project_through")
                    .context("missing projection predicate")?,
            )?,
            size,
            max_projection,
        })
    }
    pub fn required_tags(&self) -> BTreeSet<ResourceId> {
        let mut result = self.project_through.required_tags();
        self.block.tags(&mut result);
        result
    }
    pub fn required_blocks(&self) -> BTreeSet<ResourceId> {
        let mut result = self.project_through.required_blocks();
        self.block.blocks(&mut result);
        result
    }
    pub fn needs_survival(&self, name: &str) -> bool {
        self.project_through.needs_survival(name) || self.block.needs_survival(name)
    }
    pub fn place<W: PillarWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
    ) -> Result<bool> {
        let size = self.size.sample(random);
        let bound = size * size + 1;
        for x in -size..=size {
            for z in -size..=size {
                if random
                    .next_int_bound(bound)
                    .context("invalid patch random bound")?
                    >= bound - x.abs() * z.abs()
                {
                    continue;
                }
                let mut pos = offset(origin, [x, 0, z]);
                let mut remaining = self.max_projection;
                while self.project_through.test(world, offset(pos, [0, -1, 0]))? {
                    pos = offset(pos, [0, -1, 0]);
                    remaining = remaining.wrapping_sub(1);
                    if remaining <= 0 {
                        break;
                    }
                }
                if let Some(state) = self.block.state(world, random, pos)? {
                    world.write_pillar_block(pos, &state)?;
                }
            }
        }
        Ok(true)
    }
}

fn check_type(value: &Value, expected: &str) -> Result<()> {
    let id = ResourceId::parse(
        value
            .get("type")
            .and_then(Value::as_str)
            .context("missing feature type")?,
    )?;
    ensure!(
        id.namespace == "minecraft" && id.path == expected,
        "wrong feature type"
    );
    Ok(())
}
fn offset(pos: [i32; 3], delta: [i32; 3]) -> [i32; 3] {
    std::array::from_fn(|index| pos[index].wrapping_add(delta[index]))
}
