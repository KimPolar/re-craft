//! Random sources used by tree features in world generation and gameplay.
//!
//! The concrete source is kept generic so world generation and sapling growth
//! retain their respective Java random streams without per-draw dispatch.

use native_core::random::{DecorationRandom, LegacyRandom};

pub trait FeatureRandom {
    fn next_int_bound(&mut self, bound: i32) -> Option<i32>;
    fn next_bool(&mut self) -> bool;
    fn next_float(&mut self) -> f32;
    fn next_gaussian(&mut self) -> f64;
}

macro_rules! feature_random {
    ($source:ty) => {
        impl FeatureRandom for $source {
            #[inline]
            fn next_int_bound(&mut self, bound: i32) -> Option<i32> {
                <$source>::next_int_bound(self, bound)
            }
            #[inline]
            fn next_bool(&mut self) -> bool {
                <$source>::next_bool(self)
            }
            #[inline]
            fn next_float(&mut self) -> f32 {
                <$source>::next_float(self)
            }
            #[inline]
            fn next_gaussian(&mut self) -> f64 {
                <$source>::next_gaussian(self)
            }
        }
    };
}

feature_random!(DecorationRandom);
feature_random!(LegacyRandom);
feature_random!(crate::worldgen_region_random::RegionRandom);
