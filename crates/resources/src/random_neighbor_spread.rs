//! Data-driven 26.3 random neighbor spread with Java's draw and visit order.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use native_core::random::DecorationRandom;
use serde_json::Value;

use crate::{
    disk_feature::{BlockPredicate, DiskWorld, Provider},
    packs::{ResourceId, ResourceProvider},
    placed_feature::IntProvider,
};

/// The world must preserve setBlock effects or reject an unsupported write.
pub trait NeighborSpreadWorld: DiskWorld {
    fn set_spread_block(&mut self, pos: [i32; 3], state: &Self::State) -> Result<bool>;
}

enum AcceptedNeighbors {
    Blocks(Vec<ResourceId>),
    Tag(ResourceId),
}

pub struct RandomNeighborSpread<S> {
    block: Provider<S>,
    accepted: AcceptedNeighbors,
    can_replace: BlockPredicate,
    attempts: IntProvider,
    xz_offset: IntProvider,
    y_offset: IntProvider,
}

impl<S: Clone + Eq> RandomNeighborSpread<S> {
    pub fn decode(
        resources: &mut impl ResourceProvider,
        value: &Value,
        resolve: &mut impl FnMut(&Value) -> Result<S>,
    ) -> Result<Self> {
        let kind = ResourceId::parse(
            value
                .get("type")
                .and_then(Value::as_str)
                .context("missing spread type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "random_neighbor_spread",
            "wrong spread feature type"
        );
        let block = Provider::load(
            resources,
            value.get("block").context("missing block")?,
            resolve,
        )?;
        let raw = value
            .get("accepted_neighbors")
            .context("missing accepted neighbors")?;
        let accepted = if let Some(name) = raw.as_str().and_then(|name| name.strip_prefix('#')) {
            AcceptedNeighbors::Tag(ResourceId::parse(name)?)
        } else {
            let names = if let Some(name) = raw.as_str() {
                vec![name]
            } else {
                let entries = raw.as_array().context("invalid accepted neighbors")?;
                ensure!(entries.len() <= 4096, "too many accepted neighbors");
                entries
                    .iter()
                    .map(|entry| entry.as_str().context("invalid accepted neighbor"))
                    .collect::<Result<Vec<_>>>()?
            };
            AcceptedNeighbors::Blocks(
                names
                    .into_iter()
                    .map(ResourceId::parse)
                    .collect::<Result<_>>()?,
            )
        };
        let can_replace = BlockPredicate::decode(
            value
                .get("can_replace")
                .context("missing replacement predicate")?,
        )?;
        let parse = |name: &str, min: i32, max: i32| -> Result<IntProvider> {
            let provider = IntProvider::parse(
                value.get(name).with_context(|| format!("missing {name}"))?,
                0,
            )?;
            let (lo, hi) = provider.bounds();
            ensure!(min <= lo && lo <= hi && hi <= max, "invalid {name} range");
            Ok(provider)
        };
        Ok(Self {
            block,
            accepted,
            can_replace,
            attempts: parse("attempts", 1, 3000)?,
            xz_offset: parse("xz_offset", -16, 16)?,
            y_offset: parse("y_offset", -16, 16)?,
        })
    }

    pub fn required_tags(&self) -> BTreeSet<ResourceId> {
        let mut tags = self.can_replace.required_tags();
        self.block.tags(&mut tags);
        if let AcceptedNeighbors::Tag(tag) = &self.accepted {
            tags.insert(tag.clone());
        }
        tags
    }

    pub fn required_blocks(&self) -> BTreeSet<ResourceId> {
        let mut blocks = self.can_replace.required_blocks();
        self.block.blocks(&mut blocks);
        if let AcceptedNeighbors::Blocks(ids) = &self.accepted {
            blocks.extend(ids.iter().cloned());
        }
        blocks
    }

    pub fn needs_survival(&self, name: &str) -> bool {
        self.can_replace.needs_survival(name) || self.block.needs_survival(name)
    }

    pub fn place<W: NeighborSpreadWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
    ) -> Result<bool> {
        let state = self
            .block
            .state(world, random, origin)?
            .context("spread provider returned no state")?;
        world.set_spread_block(origin, &state)?;
        let attempts = self.attempts.sample(random);
        for _ in 0..attempts {
            let pos = [
                origin[0].wrapping_add(self.xz_offset.sample(random)),
                origin[1].wrapping_add(self.y_offset.sample(random)),
                origin[2].wrapping_add(self.xz_offset.sample(random)),
            ];
            if !self.can_replace.test(world, pos)? {
                continue;
            }
            let mut count = 0;
            for offset in [
                [0, -1, 0],
                [0, 1, 0],
                [0, 0, -1],
                [0, 0, 1],
                [-1, 0, 0],
                [1, 0, 0],
            ] {
                let neighbor = world.block([
                    pos[0].wrapping_add(offset[0]),
                    pos[1].wrapping_add(offset[1]),
                    pos[2].wrapping_add(offset[2]),
                ])?;
                let matches = match &self.accepted {
                    AcceptedNeighbors::Tag(tag) => world.in_tag(&neighbor, tag)?,
                    AcceptedNeighbors::Blocks(ids) => {
                        let mut found = false;
                        for id in ids {
                            if world.block_is(&neighbor, id)? {
                                found = true;
                                break;
                            }
                        }
                        found
                    }
                };
                if matches {
                    count += 1;
                    if count > 1 {
                        break;
                    }
                }
            }
            if count == 1 {
                let state = self
                    .block
                    .state(world, random, pos)?
                    .context("spread provider returned no state")?;
                world.set_spread_block(pos, &state)?;
            }
        }
        Ok(true)
    }
}
