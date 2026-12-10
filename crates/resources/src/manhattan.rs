//! Iterate the clipped box in Java BlockPos Manhattan-distance order.
use anyhow::Result;

pub(crate) fn visit(
    center: [i32; 3],
    [reach_x, reach_y, reach_z]: [i32; 3],
    max_depth: i32,
    mut apply: impl FnMut([i32; 3]) -> Result<()>,
) -> Result<()> {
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
                    apply([
                        center[0].wrapping_add(x),
                        center[1].wrapping_add(y),
                        center[2].wrapping_add(z),
                    ])?;
                }
            }
        }
    }
    Ok(())
}
