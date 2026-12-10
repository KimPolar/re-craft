//! Seed-dependent End spike layout in Java 26.3.
use native_core::random::LegacyRandom;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndSpike {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}

impl EndSpike {
    pub fn is_center_within_chunk(&self, origin: [i32; 3]) -> bool {
        origin[0].div_euclid(16) == self.center_x.div_euclid(16)
            && origin[2].div_euclid(16) == self.center_z.div_euclid(16)
    }
}

/// Java derives a 16-bit layout key from the world seed and shuffles ten
/// indices with a separate legacy random source. No heap allocation is needed.
pub fn end_spikes_for_seed(world_seed: i64) -> [EndSpike; 10] {
    // These are Java 26.3's floored circle coordinates. Keeping the resulting
    // integers avoids platform-dependent trigonometry, especially near zero.
    const CENTERS: [(i32, i32); 10] = [
        (42, 0),
        (33, 24),
        (12, 39),
        (-13, 39),
        (-34, 24),
        (-42, -1),
        (-34, -25),
        (-13, -40),
        (12, -40),
        (33, -25),
    ];
    let key = (LegacyRandom::new(world_seed).next_long() as u64 & 0xffff) as i64;
    let mut random = LegacyRandom::new(key);
    let mut order = [0_i32, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    for len in (2..=order.len()).rev() {
        let other = random
            .next_int_bound(len as i32)
            .expect("positive spike shuffle bound") as usize;
        order.swap(len - 1, other);
    }
    std::array::from_fn(|index| {
        let value = order[index];
        EndSpike {
            center_x: CENTERS[index].0,
            center_z: CENTERS[index].1,
            radius: 2 + value / 3,
            height: 76 + value * 3,
            guarded: value == 1 || value == 2,
        }
    })
}
