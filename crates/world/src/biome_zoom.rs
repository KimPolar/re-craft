//! Java's seeded block-to-quart biome lookup.

use glam::IVec3;
use sha2::{Digest, Sha256};

/// Java hashes the little-endian world seed and reads the first eight bytes little-endian.
pub fn obfuscate_seed(seed: i64) -> i64 {
    let digest = Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"))
}

fn next(seed: i64, salt: i64) -> i64 {
    seed.wrapping_mul(
        seed.wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407),
    )
    .wrapping_add(salt)
}

fn fiddle(seed: i64) -> f64 {
    (((seed >> 24).rem_euclid(1024) as f64 / 1024.0) - 0.5) * 0.9
}

fn offsets(seed: i64, pos: IVec3) -> [f64; 3] {
    let mut state = seed;
    for salt in [pos.x, pos.y, pos.z, pos.x, pos.y, pos.z] {
        state = next(state, i64::from(salt));
    }
    let x = fiddle(state);
    state = next(state, seed);
    let y = fiddle(state);
    state = next(state, seed);
    let z = fiddle(state);
    [x, y, z]
}

fn distance(seed: i64, pos: IVec3, fraction: [f64; 3]) -> f64 {
    let [x, y, z] = offsets(seed, pos);
    let dx = fraction[0] + x;
    let dy = fraction[1] + y;
    let dz = fraction[2] + z;
    dz * dz + dy * dy + dx * dx
}

/// Reuse the eight seeded offsets when sampling multiple blocks in one quart cell.
/// The seed and cache belong to a single immutable biome source.
pub struct BiomeZoomCache {
    seed: i64,
    base: Option<IVec3>,
    offsets: [[f64; 3]; 8],
}

impl BiomeZoomCache {
    pub fn new(zoom_seed: i64) -> Self {
        Self {
            seed: zoom_seed,
            base: None,
            offsets: [[0.0; 3]; 8],
        }
    }

    pub fn quart_position(&mut self, block: IVec3) -> IVec3 {
        let shifted = [
            block.x.wrapping_sub(2),
            block.y.wrapping_sub(2),
            block.z.wrapping_sub(2),
        ];
        let base = IVec3::new(shifted[0] >> 2, shifted[1] >> 2, shifted[2] >> 2);
        if self.base != Some(base) {
            // Neighboring quart cells share up to four corners. Reuse their
            // already computed offsets while preserving the exact corner order.
            let previous_base = self.base;
            let previous_offsets = self.offsets;
            for index in 0..8 {
                let delta = IVec3::new((index >> 2) & 1, (index >> 1) & 1, index & 1);
                let corner = base + delta;
                let previous_index = previous_base.and_then(|previous| {
                    let relative = corner - previous;
                    (relative.min_element() >= 0 && relative.max_element() <= 1)
                        .then(|| ((relative.x << 2) | (relative.y << 1) | relative.z) as usize)
                });
                self.offsets[index as usize] = match previous_index {
                    Some(previous) => previous_offsets[previous],
                    None => offsets(self.seed, corner),
                };
            }
            self.base = Some(base);
        }
        let fraction = shifted.map(|value| f64::from(value & 3) / 4.0);
        let mut best = f64::INFINITY;
        let mut selected = base;
        for index in 0..8 {
            let delta = IVec3::new((index >> 2) & 1, (index >> 1) & 1, index & 1);
            let [x, y, z] = self.offsets[index as usize];
            let dx = (fraction[0] - f64::from(delta.x)) + x;
            let dy = (fraction[1] - f64::from(delta.y)) + y;
            let dz = (fraction[2] - f64::from(delta.z)) + z;
            let d = dz * dz + dy * dy + dx * dx;
            if d < best {
                best = d;
                selected = base + delta;
            }
        }
        selected
    }
}

/// Select the noise-biome quart coordinate for a block, as BiomeManager does.
pub fn quart_position(zoom_seed: i64, block: IVec3) -> IVec3 {
    let shifted = [
        block.x.wrapping_sub(2),
        block.y.wrapping_sub(2),
        block.z.wrapping_sub(2),
    ];
    let base = IVec3::new(shifted[0] >> 2, shifted[1] >> 2, shifted[2] >> 2);
    let fraction = shifted.map(|value| f64::from(value & 3) / 4.0);
    let mut best = f64::INFINITY;
    let mut selected = base;
    for index in 0..8 {
        let delta = IVec3::new((index >> 2) & 1, (index >> 1) & 1, index & 1);
        let sample = base + delta;
        let d = distance(
            zoom_seed,
            sample,
            [
                fraction[0] - f64::from(delta.x),
                fraction[1] - f64::from(delta.y),
                fraction[2] - f64::from(delta.z),
            ],
        );
        if d < best {
            best = d;
            selected = sample;
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_selection_is_one_of_the_eight_neighboring_quarts() {
        for seed in [0, 1, -1, i64::MIN, i64::MAX] {
            for position in [
                IVec3::ZERO,
                IVec3::new(-17, 64, 31),
                IVec3::new(i32::MIN, i32::MAX, 0),
            ] {
                let shifted = position.to_array().map(|n| n.wrapping_sub(2) >> 2);
                let selected = quart_position(obfuscate_seed(seed), position).to_array();
                for axis in 0..3 {
                    assert!((shifted[axis]..=shifted[axis] + 1).contains(&selected[axis]));
                }
            }
        }
    }

    #[test]
    fn cached_zoom_matches_uncached_across_cells_and_coordinates() {
        for seed in [0, 1, -1, i64::MIN, i64::MAX] {
            let seed = obfuscate_seed(seed);
            let mut cache = BiomeZoomCache::new(seed);
            for [origin_x, origin_y, origin_z] in [
                [0, 0, 0],
                [-17, -64, 31],
                [i32::MIN, i32::MAX, i32::MIN],
                [i32::MAX, i32::MIN, i32::MAX],
            ] {
                for x in 0..12i32 {
                    for z in 0..12i32 {
                        for y in (0..24i32).rev() {
                            let block = IVec3::new(
                                origin_x.wrapping_add(x),
                                origin_y.wrapping_add(y),
                                origin_z.wrapping_add(z),
                            );
                            assert_eq!(cache.quart_position(block), quart_position(seed, block));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cached_corners_match_seeded_offsets_after_all_adjacent_transitions() {
        for seed in [0, 1, -1, i64::MIN, i64::MAX] {
            let seed = obfuscate_seed(seed);
            let mut cache = BiomeZoomCache::new(seed);
            for origin in [
                IVec3::ZERO,
                IVec3::new(-17, -64, 31),
                IVec3::new(i32::MIN, i32::MAX, i32::MIN),
                IVec3::new(i32::MAX, i32::MIN, i32::MAX),
            ] {
                for dx in [-4i32, 0, 4] {
                    for dy in [-4i32, 0, 4] {
                        for dz in [-4i32, 0, 4] {
                            cache.quart_position(origin);
                            let block = IVec3::new(
                                origin.x.wrapping_add(dx),
                                origin.y.wrapping_add(dy),
                                origin.z.wrapping_add(dz),
                            );
                            assert_eq!(cache.quart_position(block), quart_position(seed, block));
                            let base = cache.base.unwrap();
                            for index in 0..8 {
                                let delta =
                                    IVec3::new((index >> 2) & 1, (index >> 1) & 1, index & 1);
                                assert_eq!(
                                    cache.offsets[index as usize].map(f64::to_bits),
                                    offsets(seed, base + delta).map(f64::to_bits)
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
