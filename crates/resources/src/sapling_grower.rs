//! Java 26.3 tree-grower selection, before any saplings are removed.
//!
//! Grower weights belong to the verified block classes, while the selected
//! feature and flower tag belong to the active world's data-pack registry.

use anyhow::Result;
use native_core::random::LegacyRandom;

type Candidates = &'static [(&'static str, i32)];

pub const VANILLA_GROWER_BLOCKS: &[&str] = &[
    "minecraft:oak_sapling",
    "minecraft:spruce_sapling",
    "minecraft:mangrove_propagule",
    "minecraft:azalea",
    "minecraft:flowering_azalea",
    "minecraft:birch_sapling",
    "minecraft:jungle_sapling",
    "minecraft:acacia_sapling",
    "minecraft:cherry_sapling",
    "minecraft:dark_oak_sapling",
    "minecraft:pale_oak_sapling",
    "minecraft:poplar_sapling",
];

const NONE: Candidates = &[];
const OAK: Candidates = &[("minecraft:oak", 9), ("minecraft:fancy_oak", 1)];
const OAK_FLOWERS: Candidates = &[
    ("minecraft:oak_bees_005", 9),
    ("minecraft:fancy_oak_bees_005", 1),
];
const SPRUCE: Candidates = &[("minecraft:spruce", 1)];
const MEGA_SPRUCE: Candidates = &[("minecraft:mega_spruce", 1), ("minecraft:mega_pine", 1)];
const MANGROVE: Candidates = &[("minecraft:mangrove", 15), ("minecraft:tall_mangrove", 85)];
const AZALEA: Candidates = &[("minecraft:azalea_tree", 1)];
const BIRCH: Candidates = &[("minecraft:birch", 1)];
const BIRCH_FLOWERS: Candidates = &[("minecraft:birch_bees_005", 1)];
const JUNGLE: Candidates = &[("minecraft:jungle_tree_no_vine", 1)];
const MEGA_JUNGLE: Candidates = &[("minecraft:mega_jungle_tree", 1)];
const ACACIA: Candidates = &[("minecraft:acacia", 1)];
const CHERRY: Candidates = &[("minecraft:cherry", 1)];
const CHERRY_FLOWERS: Candidates = &[("minecraft:cherry_bees_005", 1)];
const DARK_OAK: Candidates = &[("minecraft:dark_oak", 1)];
const PALE_OAK: Candidates = &[("minecraft:pale_oak_bonemeal", 1)];
const POPLAR: Candidates = &[
    ("minecraft:red_poplar", 1),
    ("minecraft:orange_poplar", 1),
    ("minecraft:yellow_poplar", 1),
];

/// The feature registry and flower tag must be from the same active packs as
/// the world. Block comparisons must ignore state properties, as Java does.
pub trait GrowerWorld {
    fn has_feature(&mut self, id: &str) -> Result<bool>;
    fn same_sapling(&mut self, x: i32, z: i32) -> Result<bool>;
    fn has_flowers(&mut self) -> Result<bool>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TreeSelection {
    pub feature: &'static str,
    /// Relative X/Z offset of the tree origin from the triggering sapling.
    pub offset: [i32; 2],
    pub large: bool,
}

#[derive(Clone, Copy)]
pub struct TreeGrower {
    trees: Candidates,
    mega_trees: Candidates,
    flower_trees: Candidates,
}

impl TreeGrower {
    /// Sapling random ticks currently use nine of these blocks. Propagules and
    /// azalea use different growth triggers, but share Java's tree selection.
    pub fn for_block(name: &str) -> Option<Self> {
        let (trees, mega_trees, flower_trees) = match name {
            "minecraft:oak_sapling" => (OAK, NONE, OAK_FLOWERS),
            "minecraft:spruce_sapling" => (SPRUCE, MEGA_SPRUCE, NONE),
            "minecraft:mangrove_propagule" => (MANGROVE, NONE, NONE),
            "minecraft:azalea" | "minecraft:flowering_azalea" => (AZALEA, NONE, NONE),
            "minecraft:birch_sapling" => (BIRCH, NONE, BIRCH_FLOWERS),
            "minecraft:jungle_sapling" => (JUNGLE, MEGA_JUNGLE, NONE),
            "minecraft:acacia_sapling" => (ACACIA, NONE, NONE),
            "minecraft:cherry_sapling" => (CHERRY, NONE, CHERRY_FLOWERS),
            "minecraft:dark_oak_sapling" => (NONE, DARK_OAK, NONE),
            "minecraft:pale_oak_sapling" => (NONE, PALE_OAK, NONE),
            "minecraft:poplar_sapling" => (POPLAR, NONE, NONE),
            _ => return None,
        };
        Some(Self {
            trees,
            mega_trees,
            flower_trees,
        })
    }

    /// Select using the level's random stream and Java's ordering. Missing
    /// mega features fall through to the normal choice; missing normal
    /// features result in no growth. No world writes occur here.
    pub fn select(
        self,
        world: &mut impl GrowerWorld,
        random: &mut LegacyRandom,
    ) -> Result<Option<TreeSelection>> {
        if let Some(feature) = choose(self.mega_trees, random)
            && world.has_feature(feature)?
        {
            for x in [0, -1] {
                for z in [0, -1] {
                    let mut same = true;
                    for (dx, dz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        same &= world.same_sapling(x + dx, z + dz)?;
                    }
                    if same {
                        return Ok(Some(TreeSelection {
                            feature,
                            offset: [x, z],
                            large: true,
                        }));
                    }
                }
            }
        }
        let flowers = world.has_flowers()?;
        let choices = if flowers && !self.flower_trees.is_empty() {
            self.flower_trees
        } else {
            self.trees
        };
        let Some(feature) = choose(choices, random) else {
            return Ok(None);
        };
        if !world.has_feature(feature)? {
            return Ok(None);
        }
        Ok(Some(TreeSelection {
            feature,
            offset: [0, 0],
            large: false,
        }))
    }

    /// All referenced feature IDs, including both flower and mega variants.
    pub fn feature_ids(self) -> impl Iterator<Item = &'static str> {
        self.trees
            .iter()
            .chain(self.mega_trees)
            .chain(self.flower_trees)
            .map(|(id, _)| *id)
    }
}

fn choose(candidates: Candidates, random: &mut LegacyRandom) -> Option<&'static str> {
    if candidates.is_empty() {
        return None;
    }
    let total = candidates.iter().map(|(_, weight)| *weight).sum();
    let mut selected = random
        .next_int_bound(total)
        .expect("positive static weights");
    for &(id, weight) in candidates {
        selected -= weight;
        if selected < 0 {
            return Some(id);
        }
    }
    unreachable!("static weight sum is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct World {
        flowers: bool,
        present: bool,
        square: bool,
    }
    impl GrowerWorld for World {
        fn has_feature(&mut self, _: &str) -> Result<bool> {
            Ok(self.present)
        }
        fn same_sapling(&mut self, x: i32, z: i32) -> Result<bool> {
            Ok((x == 0 && z == 0) || (self.square && (0..=1).contains(&x) && (0..=1).contains(&z)))
        }
        fn has_flowers(&mut self) -> Result<bool> {
            Ok(self.flowers)
        }
    }

    #[test]
    fn missing_features_and_single_entry_weights_keep_java_random_order() {
        for present in [false, true] {
            for square in [false, true] {
                let mut random = LegacyRandom::new(17);
                let mut expected = random.clone();
                let result = TreeGrower::for_block("minecraft:dark_oak_sapling")
                    .unwrap()
                    .select(
                        &mut World {
                            flowers: true,
                            present,
                            square,
                        },
                        &mut random,
                    )
                    .unwrap();
                assert_eq!(result.is_some(), present && square);
                assert_eq!(expected.next_int_bound(1), Some(0));
                assert_eq!(random.next_int(), expected.next_int());
            }
        }
    }
}
