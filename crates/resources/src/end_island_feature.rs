//! Java 26.3 small End island generation.
use anyhow::{Context, Result};
use native_core::random::DecorationRandom;

/// The caller must apply the generation region's flag-3 End stone effects.
pub trait EndIslandWorld {
    fn write_end_stone(&mut self, pos: [i32; 3]) -> Result<bool>;
}

/// The feature reports success even when the region rejects all block writes.
pub fn place_end_island(
    world: &mut impl EndIslandWorld,
    random: &mut DecorationRandom,
    origin: [i32; 3],
) -> Result<bool> {
    let mut radius = random.next_int_bound(3).context("invalid island radius")? as f32 + 4.0;
    let mut y = 0_i32;
    while radius > 0.5 {
        let start = (-radius).floor() as i32;
        let end = radius.ceil() as i32;
        let limit = (radius + 1.0) * (radius + 1.0);
        for x in start..=end {
            for z in start..=end {
                if (x * x + z * z) as f32 <= limit {
                    world.write_end_stone([
                        origin[0].wrapping_add(x),
                        origin[1].wrapping_add(y),
                        origin[2].wrapping_add(z),
                    ])?;
                }
            }
        }
        radius -= random.next_int_bound(2).context("invalid island shrink")? as f32 + 0.5;
        y -= 1;
    }
    Ok(true)
}
