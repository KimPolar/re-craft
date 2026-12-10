//! Java 26.3 replacement blobs, in Manhattan-distance order.
use anyhow::{Context, Result, ensure};
use native_core::random::DecorationRandom;
use serde_json::Value;

use crate::{ore_feature::OreWorld, packs::ResourceId, placed_feature::IntProvider};

/// The caller must apply the generation region's flag-3 block effects.
pub trait ReplaceBlobsWorld: OreWorld {
    /// Inclusive minimum and maximum build heights.
    fn build_bounds(&mut self) -> Result<(i32, i32)>;
    fn write_blob_block(&mut self, pos: [i32; 3], state: &Self::State) -> Result<bool>;
}

pub struct ReplaceBlobs<S> {
    target: ResourceId,
    replacement: S,
    radius: IntProvider,
}

impl<S: Clone + Eq> ReplaceBlobs<S> {
    pub fn decode(value: &Value, resolve: &mut impl FnMut(&Value) -> Result<S>) -> Result<Self> {
        let kind = ResourceId::parse(
            value
                .get("type")
                .and_then(Value::as_str)
                .context("missing feature type")?,
        )?;
        ensure!(
            kind.namespace == "minecraft" && kind.path == "netherrack_replace_blobs",
            "invalid replacement blob feature type"
        );
        let target = value.get("target").context("missing target state")?;
        // Validate the entire state even though Java compares its block type.
        resolve(target)?;
        let target = ResourceId::parse(
            target
                .as_str()
                .or_else(|| target.get("id").and_then(Value::as_str))
                .context("missing target block id")?,
        )?;
        let replacement = resolve(value.get("state").context("missing replacement state")?)?;
        let radius = IntProvider::parse(value.get("radius").context("missing radius")?, 0)?;
        let (min, max) = radius.bounds();
        ensure!(min >= 0 && max <= 12 && min <= max, "invalid blob radius");
        Ok(Self {
            target,
            replacement,
            radius,
        })
    }

    pub fn place<W: ReplaceBlobsWorld<State = S>>(
        &self,
        world: &mut W,
        random: &mut DecorationRandom,
        origin: [i32; 3],
    ) -> Result<bool> {
        let (min_y, max_y) = world.build_bounds()?;
        let lower = min_y.checked_add(1).context("invalid minimum height")?;
        ensure!(lower <= max_y, "invalid generation height range");
        let mut center = [origin[0], origin[1].clamp(lower, max_y), origin[2]];
        while center[1] > lower {
            let state = world.block(center)?;
            if world.block_is(&state, &self.target)? {
                break;
            }
            center[1] -= 1;
        }
        if center[1] <= lower {
            return Ok(false);
        }

        let reach_x = self.radius.sample(random);
        let reach_y = self.radius.sample(random);
        let reach_z = self.radius.sample(random);
        let max_depth = reach_x.max(reach_y).max(reach_z);
        let mut placed = false;
        for depth in 0..=max_depth {
            let max_x = reach_x.min(depth);
            for x in -max_x..=max_x {
                let max_y = reach_y.min(depth - x.abs());
                for y in -max_y..=max_y {
                    let z = depth - x.abs() - y.abs();
                    if z > reach_z {
                        continue;
                    }
                    for z in [Some(z), (z != 0).then_some(-z)].into_iter().flatten() {
                        let pos = [
                            center[0].wrapping_add(x),
                            center[1].wrapping_add(y),
                            center[2].wrapping_add(z),
                        ];
                        let state = world.block(pos)?;
                        if world.block_is(&state, &self.target)? {
                            // Java returns success even when setBlock rejects the write.
                            world.write_blob_block(pos, &self.replacement)?;
                            placed = true;
                        }
                    }
                }
            }
        }
        Ok(placed)
    }
}
