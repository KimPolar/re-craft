//! Chunk coverage of a player's inflated Java bounding box.

use std::collections::BTreeSet;

use glam::DVec3;
use native_world::loaded::ChunkPos;

fn touches_unloaded_with_half_width(
    position: DVec3,
    visible_full: &BTreeSet<ChunkPos>,
    half_width: f32,
) -> Option<bool> {
    fn axis(value: f64, half_width: f32) -> Option<(i32, i32)> {
        let half = f64::from(half_width);
        // EntityDimensions creates the AABB first; inflate(1) is a separate
        // double operation and can affect exact chunk-boundary rounding.
        let min = (value - half) - 1.0;
        let max = (value + half) + 1.0;
        if !min.is_finite()
            || !max.is_finite()
            || min < f64::from(i32::MIN)
            || max > f64::from(i32::MAX)
        {
            return None;
        }
        Some(((min.floor() as i32) >> 4, (max.ceil() as i32) >> 4))
    }

    let (min_x, max_x) = axis(position.x, half_width)?;
    let (min_z, max_z) = axis(position.z, half_width)?;
    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if !visible_full.contains(&ChunkPos { x, z }) {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Exact bounds for a standing player with Java's default scale.
#[cfg(test)]
pub(crate) fn touches_unloaded(position: DVec3, visible_full: &BTreeSet<ChunkPos>) -> Option<bool> {
    touches_unloaded_with_half_width(position, visible_full, crate::PLAYER_HALF_WIDTH)
}

/// Prove the result even when the player's current scale or pose is unknown.
/// Java clamps scale to 16, and its largest player pose has width 0.6f.
/// An uncertain result must not be used for saving player-tick effects.
pub(crate) fn player_touches_unloaded(
    position: DVec3,
    visible_full: &BTreeSet<ChunkPos>,
) -> Option<bool> {
    let largest =
        touches_unloaded_with_half_width(position, visible_full, crate::PLAYER_HALF_WIDTH * 16.0)?;
    if !largest {
        return Some(false);
    }
    let center = touches_unloaded_with_half_width(position, visible_full, 0.0)?;
    center.then_some(true)
}
