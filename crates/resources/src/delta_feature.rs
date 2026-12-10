//! Java 26.3 delta pools and their rims.
use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use native_core::random::DecorationRandom;
use serde_json::Value;

use crate::{manhattan, ore_feature::OreWorld, packs::ResourceId, placed_feature::IntProvider};

/// The caller must apply the generation region's flag-3 block effects.
pub trait DeltaWorld: OreWorld {
    fn write_delta_block(&mut self, pos: [i32; 3], state: &Self::State) -> Result<bool>;
}

pub struct DeltaFeature<S> {
    contents: S,
    contents_block: ResourceId,
    rim: S,
    size: IntProvider,
    rim_size: IntProvider,
}

impl<S: Clone + Eq> DeltaFeature<S> {
    pub fn decode(value: &Value, resolve: &mut impl FnMut(&Value) -> Result<S>) -> Result<Self> {
        let kind = ResourceId::parse(
            value
                .get("type")
                .and_then(Value::as_str)
                .context("missing feature type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "delta_feature",
            "invalid delta feature type"
        );
        let contents_value = value.get("contents").context("missing delta contents")?;
        let contents = resolve(contents_value)?;
        let contents_block = ResourceId::parse(
            contents_value
                .as_str()
                .or_else(|| contents_value.get("id").and_then(Value::as_str))
                .context("missing delta contents block id")?,
        )?;
        let rim = resolve(value.get("rim").context("missing delta rim")?)?;
        let size = IntProvider::parse(value.get("size").context("missing delta size")?, 0)?;
        let rim_size =
            IntProvider::parse(value.get("rim_size").context("missing delta rim size")?, 0)?;
        for provider in [&size, &rim_size] {
            let (min, max) = provider.bounds();
            ensure!(min >= 0 && max <= 16 && min <= max, "invalid delta size");
        }
        Ok(Self {
            contents,
            contents_block,
            rim,
            size,
            rim_size,
        })
    }

    fn is_clear<W: DeltaWorld<State = S>>(&self, world: &mut W, pos: [i32; 3]) -> Result<bool> {
        let state = world.block(pos)?;
        if world.block_is(&state, &self.contents_block)? {
            return Ok(false);
        }
        static CANNOT: OnceLock<[ResourceId; 7]> = OnceLock::new();
        let cannot = CANNOT.get_or_init(|| {
            [
                "bedrock",
                "nether_bricks",
                "nether_brick_fence",
                "nether_brick_stairs",
                "nether_wart",
                "chest",
                "spawner",
            ]
            .map(|name| ResourceId::parse(&format!("minecraft:{name}")).unwrap())
        });
        for block in cannot {
            if world.block_is(&state, block)? {
                return Ok(false);
            }
        }
        for direction in [
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, -1],
            [0, 0, 1],
            [-1, 0, 0],
            [1, 0, 0],
        ] {
            let neighbor = [
                pos[0].wrapping_add(direction[0]),
                pos[1].wrapping_add(direction[1]),
                pos[2].wrapping_add(direction[2]),
            ];
            let state = world.block(neighbor)?;
            if world.is_air(&state)? != (direction == [0, 1, 0]) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn place<W: DeltaWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
    ) -> Result<bool> {
        let choose_rim = random.next_double() < 0.9;
        let rim_x = if choose_rim {
            self.rim_size.sample(random)
        } else {
            0
        };
        let rim_z = if choose_rim {
            self.rim_size.sample(random)
        } else {
            0
        };
        let use_rim = choose_rim && rim_x != 0 && rim_z != 0;
        let size_x = self.size.sample(random);
        let size_z = self.size.sample(random);
        let mut placed = false;
        manhattan::visit(origin, [size_x, 0, size_z], size_x.max(size_z), |pos| {
            if self.is_clear(world, pos)? {
                if use_rim {
                    world.write_delta_block(pos, &self.rim)?;
                    placed = true;
                }
                let offset = [
                    pos[0].wrapping_add(rim_x),
                    pos[1],
                    pos[2].wrapping_add(rim_z),
                ];
                if self.is_clear(world, offset)? {
                    world.write_delta_block(offset, &self.contents)?;
                    placed = true;
                }
            }
            Ok(())
        })?;
        Ok(placed)
    }
}
