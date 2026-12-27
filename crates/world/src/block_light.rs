//! Conservative block-light recomputation for supported block state changes.
//!
//! Only complete neighborhoods of supported block states are accepted.
//! Unknown states or light data leave the existing light arrays untouched.

use crate::loaded::{BlockPosition, BlockState, ChunkPos, LIGHT_BYTES, Section, World};
use std::{
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap},
    sync::Arc,
};

pub(crate) const DIRECTIONS: [(i32, i32, i32); 6] = [
    (1, 0, 0),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
    (0, 0, 1),
    (0, 0, -1),
];

fn shape_family(name: &str) -> bool {
    let Some(name) = name.strip_prefix("minecraft:") else {
        return false;
    };
    let (base, slab) = if let Some(base) = name.strip_suffix("_slab") {
        (base, true)
    } else if let Some(base) = name.strip_suffix("_stairs") {
        (base, false)
    } else {
        return false;
    };
    if matches!(
        base,
        "cut_red_sandstone" | "cut_sandstone" | "petrified_oak" | "smooth_stone"
    ) {
        return slab;
    }
    if let Some(color) = base
        .strip_suffix("_concrete")
        .or_else(|| base.strip_suffix("_wool"))
    {
        return matches!(
            color,
            "white"
                | "orange"
                | "magenta"
                | "light_blue"
                | "yellow"
                | "lime"
                | "pink"
                | "gray"
                | "light_gray"
                | "cyan"
                | "purple"
                | "blue"
                | "brown"
                | "green"
                | "red"
                | "black"
        );
    }
    matches!(
        base,
        "acacia"
            | "andesite"
            | "bamboo"
            | "bamboo_mosaic"
            | "birch"
            | "blackstone"
            | "brick"
            | "cherry"
            | "cinnabar"
            | "cinnabar_brick"
            | "cobbled_deepslate"
            | "cobblestone"
            | "crimson"
            | "cut_copper"
            | "dark_oak"
            | "dark_prismarine"
            | "deepslate_brick"
            | "deepslate_tile"
            | "diorite"
            | "end_stone_brick"
            | "exposed_cut_copper"
            | "granite"
            | "jungle"
            | "mangrove"
            | "mossy_cobblestone"
            | "mossy_stone_brick"
            | "mud_brick"
            | "nether_brick"
            | "oak"
            | "oxidized_cut_copper"
            | "pale_oak"
            | "polished_andesite"
            | "polished_blackstone"
            | "polished_blackstone_brick"
            | "polished_cinnabar"
            | "polished_deepslate"
            | "polished_diorite"
            | "polished_granite"
            | "polished_sulfur"
            | "polished_tuff"
            | "poplar"
            | "prismarine"
            | "prismarine_brick"
            | "purpur"
            | "quartz"
            | "red_nether_brick"
            | "red_sandstone"
            | "resin_brick"
            | "sandstone"
            | "smooth_quartz"
            | "smooth_red_sandstone"
            | "smooth_sandstone"
            | "spruce"
            | "stone"
            | "stone_brick"
            | "sulfur"
            | "sulfur_brick"
            | "tuff"
            | "tuff_brick"
            | "warped"
            | "waxed_cut_copper"
            | "waxed_exposed_cut_copper"
            | "waxed_oxidized_cut_copper"
            | "waxed_weathered_cut_copper"
            | "weathered_cut_copper"
    )
}

fn properties(state: &BlockState) -> Option<(u8, u8)> {
    let boolean = |name: &str| match state.properties.get(name)?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    let facing = || {
        matches!(
            state.properties.get("facing").map(String::as_str),
            Some("north" | "south" | "east" | "west")
        )
    };
    let axis = || {
        matches!(
            state.properties.get("axis").map(String::as_str),
            Some("x" | "y" | "z")
        )
    };
    let bounded = |name: &str, maximum: u8| -> Option<()> {
        let raw = state.properties.get(name)?;
        let value = raw.parse::<u8>().ok()?;
        (value <= maximum && value.to_string() == *raw).then_some(())
    };
    let pair = match state.name.as_str() {
        "minecraft:fire"
            if state.properties.len() == 6
                && bounded("age", 15).is_some()
                && ["up", "north", "south", "east", "west"]
                    .iter()
                    .all(|face| boolean(face).is_some()) =>
        {
            (0, 15)
        }
        "minecraft:soul_fire" if state.properties.is_empty() => (0, 10),
        "minecraft:end_gateway" if state.properties.is_empty() => (1, 15),
        "minecraft:chorus_plant"
            if state.properties.len() == 6
                && ["down", "up", "north", "east", "south", "west"]
                    .iter()
                    .all(|name| boolean(name).is_some()) =>
        {
            (1, 0)
        }
        "minecraft:chorus_flower"
            if state.properties.len() == 1 && bounded("age", 5).is_some() =>
        {
            (1, 0)
        }
        "minecraft:weeping_vines" | "minecraft:twisting_vines"
            if state.properties.len() == 1 && bounded("age", 25).is_some() =>
        {
            (0, 0)
        }
        "minecraft:weeping_vines_plant" | "minecraft:twisting_vines_plant"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        "minecraft:crimson_fungus"
        | "minecraft:warped_fungus"
        | "minecraft:crimson_roots"
        | "minecraft:warped_roots"
        | "minecraft:nether_sprouts"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        "minecraft:red_mushroom_block"
        | "minecraft:brown_mushroom_block"
        | "minecraft:mushroom_stem"
            if state.properties.len() == 6
                && ["up", "down", "north", "south", "east", "west"]
                    .iter()
                    .all(|face| boolean(face).is_some()) =>
        {
            (15, 0)
        }
        "minecraft:moss_carpet"
        | "minecraft:white_carpet"
        | "minecraft:orange_carpet"
        | "minecraft:magenta_carpet"
        | "minecraft:light_blue_carpet"
        | "minecraft:yellow_carpet"
        | "minecraft:lime_carpet"
        | "minecraft:pink_carpet"
        | "minecraft:gray_carpet"
        | "minecraft:light_gray_carpet"
        | "minecraft:cyan_carpet"
        | "minecraft:purple_carpet"
        | "minecraft:blue_carpet"
        | "minecraft:brown_carpet"
        | "minecraft:green_carpet"
        | "minecraft:red_carpet"
        | "minecraft:black_carpet"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        "minecraft:air"
        | "minecraft:cave_air"
        | "minecraft:void_air"
        | "minecraft:spore_blossom"
        | "minecraft:cauldron"
        | "minecraft:potted_red_mushroom"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        _ if crate::collision::flower_pot(state) => (0, 0),
        _ if crate::collision::decorated_pot_waterlogged(state).is_some() => (
            u8::from(crate::collision::decorated_pot_waterlogged(state)?),
            0,
        ),
        name if shape_family(name) => {
            crate::collision::slab_stair_solid(state)?;
            if state.properties.get("type").is_some_and(|v| v == "double") {
                (15, 0)
            } else {
                (u8::from(boolean("waterlogged")?), 0)
            }
        }
        "minecraft:jigsaw" if crate::collision::jigsaw_state(state) => (15, 0),
        "minecraft:barrel" if crate::collision::barrel_state(state) => (15, 0),
        "minecraft:dispenser" if crate::collision::dispenser_state(state) => (15, 0),
        _ if crate::collision::pressure_plate_pressed(state).is_some() => (0, 0),
        _ if crate::collision::tripwire_attached(state).is_some()
            || crate::collision::tripwire_hook_facing(state).is_some() =>
        {
            (0, 0)
        }
        "minecraft:hopper" if crate::collision::hopper_facing(state).is_some() => (0, 0),
        "minecraft:trial_spawner" if crate::collision::trial_spawner_state(state).is_some() => (
            1,
            match crate::collision::trial_spawner_state(state)? {
                "waiting_for_players" => 4,
                "active" | "waiting_for_reward_ejection" | "ejecting_reward" => 8,
                _ => 0,
            },
        ),
        "minecraft:bee_nest" | "minecraft:beehive"
            if state.properties.len() == 2 && facing() && bounded("honey_level", 5).is_some() =>
        {
            (15, 0)
        }
        "minecraft:barrier" => (u8::from(crate::collision::barrier_waterlogged(state)?), 0),
        "minecraft:iron_bars"
            if state.properties.len() == 5
                && ["north", "south", "east", "west", "waterlogged"]
                    .iter()
                    .all(|name| boolean(name).is_some()) =>
        {
            (u8::from(boolean("waterlogged")?), 0)
        }
        name if name.ends_with("_fence") => {
            (u8::from(crate::collision::fence_waterlogged(state)?), 0)
        }
        name if name.ends_with("_wall") => (
            u8::from(crate::wall::Wall::from_state(state)?.waterlogged),
            0,
        ),
        name if name.ends_with("_fence_gate") => {
            crate::collision::fence_gate_open(state)?;
            (0, 0)
        }
        name if name.ends_with("_door") => {
            crate::collision::door_open(state)?;
            (0, 0)
        }
        name if name.ends_with("_trapdoor") => {
            let (_, waterlogged) = crate::collision::trapdoor_state(state)?;
            (u8::from(waterlogged), 0)
        }
        _ if crate::collision::bed_leg_end(state).is_some() => (0, 0),
        "minecraft:dirt_path" if state.properties.is_empty() => (0, 0),
        "minecraft:farmland" if state.properties.len() == 1 => {
            if !matches!(
                state.properties.get("moisture").map(String::as_str),
                Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7")
            ) {
                return None;
            }
            (0, 0)
        }
        "minecraft:snow" if state.properties.len() == 1 => {
            let layers = state.properties.get("layers")?;
            if !matches!(
                layers.as_str(),
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8"
            ) {
                return None;
            }
            (if layers == "8" { 15 } else { 0 }, 0)
        }
        "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore"
            if state.properties.len() == 1 =>
        {
            let emission = match state.properties.get("lit")?.as_str() {
                "true" => 9,
                "false" => 0,
                _ => return None,
            };
            (15, emission)
        }
        "minecraft:redstone_lamp" if state.properties.len() == 1 => {
            (15, if boolean("lit")? { 15 } else { 0 })
        }
        _ if crate::collision::full_copper(state) || crate::collision::full_tuff(state) => (15, 0),
        _ if crate::collision::copper_grate_waterlogged(state).is_some() => (0, 0),
        _ if crate::collision::vault_state(state).is_some() => (
            1,
            if crate::collision::vault_state(state)? == "inactive" {
                6
            } else {
                12
            },
        ),
        name if crate::collision::copper_bulb_state(state).is_some() => {
            let (lit, _) = crate::collision::copper_bulb_state(state)?;
            let id = name.strip_prefix("minecraft:")?;
            let emission = match id.strip_prefix("waxed_").unwrap_or(id) {
                "copper_bulb" => 15,
                "exposed_copper_bulb" => 12,
                "weathered_copper_bulb" => 8,
                "oxidized_copper_bulb" => 4,
                _ => return None,
            };
            (15, if lit { emission } else { 0 })
        }
        "minecraft:cave_vines" | "minecraft:cave_vines_plant" => {
            let head = state.name == "minecraft:cave_vines";
            if state.properties.len() != if head { 2 } else { 1 } {
                return None;
            }
            if head {
                bounded("age", 25)?;
            }
            (0, if boolean("berries")? { 14 } else { 0 })
        }
        "minecraft:small_dripleaf" | "minecraft:big_dripleaf" | "minecraft:big_dripleaf_stem"
            if facing() =>
        {
            let waterlogged = boolean("waterlogged")?;
            match state.name.as_str() {
                "minecraft:small_dripleaf"
                    if state.properties.len() == 3
                        && matches!(
                            state.properties.get("half").map(String::as_str),
                            Some("lower" | "upper")
                        ) => {}
                "minecraft:big_dripleaf"
                    if state.properties.len() == 3
                        && matches!(
                            state.properties.get("tilt").map(String::as_str),
                            Some("none" | "unstable" | "partial" | "full")
                        ) => {}
                "minecraft:big_dripleaf_stem" if state.properties.len() == 2 => {}
                _ => return None,
            }
            (u8::from(waterlogged), 0)
        }
        "minecraft:redstone_block" if state.properties.is_empty() => (15, 0),
        "minecraft:chest" | "minecraft:trapped_chest"
            if state.properties.len() == 3 && facing() =>
        {
            if !matches!(
                state.properties.get("type").map(String::as_str),
                Some("single" | "left" | "right")
            ) {
                return None;
            }
            (u8::from(boolean("waterlogged")?), 0)
        }
        "minecraft:rail" if state.properties.len() == 2 => {
            if !matches!(
                state.properties.get("shape").map(String::as_str),
                Some(
                    "north_south"
                        | "east_west"
                        | "ascending_east"
                        | "ascending_west"
                        | "ascending_north"
                        | "ascending_south"
                        | "south_east"
                        | "south_west"
                        | "north_west"
                        | "north_east"
                )
            ) {
                return None;
            }
            (u8::from(boolean("waterlogged")?), 0)
        }
        name if name == "minecraft:lever"
            || native_core::button::Button::from_id(name).is_some() =>
        {
            crate::collision::block_outline(state)?;
            (0, 0)
        }
        "minecraft:torch" if state.properties.is_empty() => (0, 14),
        "minecraft:soul_torch" if state.properties.is_empty() => (0, 10),
        "minecraft:wall_torch" if state.properties.len() == 1 && facing() => (0, 14),
        "minecraft:soul_wall_torch" if state.properties.len() == 1 && facing() => (0, 10),
        "minecraft:redstone_torch" if state.properties.len() == 1 => {
            (0, if boolean("lit")? { 7 } else { 0 })
        }
        "minecraft:redstone_wall_torch" if state.properties.len() == 2 && facing() => {
            (0, if boolean("lit")? { 7 } else { 0 })
        }
        "minecraft:lantern" | "minecraft:soul_lantern" if state.properties.len() == 2 => {
            boolean("hanging")?;
            (
                u8::from(boolean("waterlogged")?),
                if state.name == "minecraft:lantern" {
                    15
                } else {
                    10
                },
            )
        }
        _ if crate::collision::candle_state(state).is_some() => {
            let (count, lit, waterlogged) = crate::collision::candle_state(state)?;
            (u8::from(waterlogged), if lit { count * 3 } else { 0 })
        }
        "minecraft:ladder" => {
            let (_, waterlogged) = crate::collision::ladder_state(state)?;
            (u8::from(waterlogged), 0)
        }
        "minecraft:water" | "minecraft:lava" if state.properties.len() == 1 => {
            let level = state.properties.get("level")?;
            let parsed: u8 = level.parse().ok()?;
            if parsed > 15 || parsed.to_string() != *level {
                return None;
            }
            (
                1,
                if state.name == "minecraft:lava" {
                    15
                } else {
                    0
                },
            )
        }
        "minecraft:bubble_column" if state.properties.len() == 1 => {
            boolean("drag")?;
            (1, 0)
        }
        _ if crate::collision::full_glass(state) => (0, 0),
        _ if crate::collision::full_terracotta(state) => (15, 0),
        _ if crate::collision::full_concrete(state) => (15, 0),
        "minecraft:short_grass"
        | "minecraft:fern"
        | "minecraft:bush"
        | "minecraft:short_dry_grass"
        | "minecraft:tall_dry_grass"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        "minecraft:dandelion"
        | "minecraft:poppy"
        | "minecraft:blue_orchid"
        | "minecraft:allium"
        | "minecraft:azure_bluet"
        | "minecraft:red_tulip"
        | "minecraft:orange_tulip"
        | "minecraft:white_tulip"
        | "minecraft:pink_tulip"
        | "minecraft:oxeye_daisy"
        | "minecraft:cornflower"
        | "minecraft:lily_of_the_valley"
        | "minecraft:wither_rose"
        | "minecraft:torchflower"
        | "minecraft:closed_eyeblossom"
        | "minecraft:open_eyeblossom"
        | "minecraft:dead_bush"
        | "minecraft:red_mushroom"
        | "minecraft:azalea"
        | "minecraft:flowering_azalea"
            if state.properties.is_empty() =>
        {
            (0, 0)
        }
        "minecraft:brown_mushroom" if state.properties.is_empty() => (0, 1),
        "minecraft:firefly_bush" if state.properties.is_empty() => (0, 2),
        "minecraft:tall_grass"
        | "minecraft:large_fern"
        | "minecraft:sunflower"
        | "minecraft:rose_bush"
        | "minecraft:peony"
        | "minecraft:lilac"
            if state.properties.len() == 1 =>
        {
            if !matches!(
                state.properties.get("half").map(String::as_str),
                Some("lower" | "upper")
            ) {
                return None;
            }
            (0, 0)
        }
        "minecraft:glow_lichen" if state.properties.len() == 7 => {
            let mut any = false;
            for direction in ["down", "up", "north", "south", "west", "east"] {
                any |= boolean(direction)?;
            }
            (u8::from(boolean("waterlogged")?), if any { 7 } else { 0 })
        }
        "minecraft:small_amethyst_bud"
        | "minecraft:medium_amethyst_bud"
        | "minecraft:large_amethyst_bud"
        | "minecraft:amethyst_cluster"
            if state.properties.len() == 2 =>
        {
            if !matches!(
                state.properties.get("facing").map(String::as_str),
                Some("down" | "up" | "north" | "south" | "west" | "east")
            ) {
                return None;
            }
            let emission = match state.name.as_str() {
                "minecraft:small_amethyst_bud" => 1,
                "minecraft:medium_amethyst_bud" => 2,
                "minecraft:large_amethyst_bud" => 4,
                _ => 5,
            };
            (u8::from(boolean("waterlogged")?), emission)
        }
        "minecraft:oak_sapling"
        | "minecraft:spruce_sapling"
        | "minecraft:birch_sapling"
        | "minecraft:jungle_sapling"
        | "minecraft:acacia_sapling"
        | "minecraft:dark_oak_sapling"
        | "minecraft:cherry_sapling"
        | "minecraft:pale_oak_sapling"
            if state.properties.len() == 1 =>
        {
            bounded("stage", 1)?;
            (0, 0)
        }
        "minecraft:wheat" | "minecraft:carrots" | "minecraft:potatoes"
            if state.properties.len() == 1 =>
        {
            bounded("age", 7)?;
            (0, 0)
        }
        "minecraft:beetroots" if state.properties.len() == 1 => {
            bounded("age", 3)?;
            (0, 0)
        }
        "minecraft:sugar_cane" | "minecraft:cactus" if state.properties.len() == 1 => {
            bounded("age", 15)?;
            (0, 0)
        }
        "minecraft:iron_chain" if state.properties.len() == 2 && axis() => {
            (u8::from(boolean("waterlogged")?), 0)
        }
        _ if crate::collision::pane_waterlogged(state).is_some() => {
            (u8::from(crate::collision::pane_waterlogged(state)?), 0)
        }
        "minecraft:vine" if state.properties.len() == 5 => {
            for direction in ["north", "south", "east", "west", "up"] {
                boolean(direction)?;
            }
            (0, 0)
        }
        "minecraft:leaf_litter" if state.properties.len() == 2 && facing() => {
            let segments = state.properties.get("segment_amount")?;
            if !matches!(segments.as_str(), "1" | "2" | "3" | "4") {
                return None;
            }
            (0, 0)
        }
        "minecraft:seagrass" | "minecraft:kelp_plant" | "minecraft:spawner"
            if state.properties.is_empty() =>
        {
            (1, 0)
        }
        "minecraft:kelp" if state.properties.len() == 1 => {
            let raw = state.properties.get("age")?;
            let age = raw.parse::<u8>().ok()?;
            if age > 25 || age.to_string() != *raw {
                return None;
            }
            (1, 0)
        }
        "minecraft:tall_seagrass"
            if state.properties.len() == 1
                && matches!(
                    state.properties.get("half").map(String::as_str),
                    Some("lower" | "upper")
                ) =>
        {
            (1, 0)
        }
        "minecraft:potent_sulfur"
            if state.properties.len() == 1
                && matches!(
                    state
                        .properties
                        .get("potent_sulfur_state")
                        .map(String::as_str),
                    Some("dry" | "wet" | "dormant" | "erupting" | "continuous")
                ) =>
        {
            (15, 0)
        }
        "minecraft:pointed_dripstone" | "minecraft:sulfur_spike" if state.properties.len() == 3 => {
            if !matches!(
                state.properties.get("thickness").map(String::as_str),
                Some("tip_merge" | "tip" | "frustum" | "middle" | "base")
            ) || !matches!(
                state
                    .properties
                    .get("vertical_direction")
                    .map(String::as_str),
                Some("up" | "down")
            ) {
                return None;
            }
            (u8::from(boolean("waterlogged")?), 0)
        }
        "minecraft:cobweb" if state.properties.is_empty() => (1, 0),
        "minecraft:oak_leaves"
        | "minecraft:spruce_leaves"
        | "minecraft:birch_leaves"
        | "minecraft:jungle_leaves"
        | "minecraft:acacia_leaves"
        | "minecraft:dark_oak_leaves"
        | "minecraft:mangrove_leaves"
        | "minecraft:cherry_leaves"
        | "minecraft:pale_oak_leaves"
        | "minecraft:red_poplar_leaves"
        | "minecraft:orange_poplar_leaves"
        | "minecraft:yellow_poplar_leaves"
        | "minecraft:azalea_leaves"
        | "minecraft:flowering_azalea_leaves"
            if state.properties.len() == 3 =>
        {
            boolean("persistent")?;
            boolean("waterlogged")?;
            if !matches!(
                state.properties.get("distance").map(String::as_str),
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7")
            ) {
                return None;
            }
            (1, 0)
        }
        "minecraft:basalt"
        | "minecraft:deepslate"
        | "minecraft:muddy_mangrove_roots"
        | "minecraft:hay_block"
            if state.properties.len() == 1 && axis() =>
        {
            (15, 0)
        }
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
            if state.properties.len() == 1 =>
        {
            boolean("snowy")?;
            (15, 0)
        }
        _ if crate::collision::brushable_state(state) => (15, 0),
        "minecraft:mangrove_roots" if state.properties.len() == 1 => {
            boolean("waterlogged")?;
            (1, 0)
        }
        "minecraft:ice" if state.properties.is_empty() => (1, 0),
        "minecraft:frosted_ice"
            if state.properties.len() == 1
                && matches!(
                    state.properties.get("age").map(String::as_str),
                    Some("0" | "1" | "2" | "3")
                ) =>
        {
            (1, 0)
        }
        "minecraft:glowstone" | "minecraft:sea_lantern" | "minecraft:shroomlight"
            if state.properties.is_empty() =>
        {
            (15, 15)
        }
        "minecraft:magma_block" if state.properties.is_empty() => (15, 3),
        "minecraft:crying_obsidian" if state.properties.is_empty() => (15, 10),
        "minecraft:jack_o_lantern" if state.properties.len() == 1 && facing() => (15, 15),
        "minecraft:stone"
        | "minecraft:melon"
        | "minecraft:pumpkin"
        | "minecraft:dirt"
        | "minecraft:granite"
        | "minecraft:diorite"
        | "minecraft:andesite"
        | "minecraft:tuff"
        | "minecraft:coal_ore"
        | "minecraft:deepslate_coal_ore"
        | "minecraft:iron_ore"
        | "minecraft:deepslate_iron_ore"
        | "minecraft:copper_ore"
        | "minecraft:deepslate_copper_ore"
        | "minecraft:raw_iron_block"
        | "minecraft:raw_copper_block"
        | "minecraft:gold_ore"
        | "minecraft:deepslate_gold_ore"
        | "minecraft:diamond_ore"
        | "minecraft:deepslate_diamond_ore"
        | "minecraft:lapis_ore"
        | "minecraft:deepslate_lapis_ore"
        | "minecraft:emerald_ore"
        | "minecraft:deepslate_emerald_ore"
        | "minecraft:gravel"
        | "minecraft:sand"
        | "minecraft:red_sand"
        | "minecraft:bedrock"
        | "minecraft:lodestone"
        | "minecraft:obsidian"
        | "minecraft:netherrack"
        | "minecraft:blackstone"
        | "minecraft:nether_quartz_ore"
        | "minecraft:nether_gold_ore"
        | "minecraft:ancient_debris"
        | "minecraft:tinted_glass"
        | "minecraft:moss_block"
        | "minecraft:clay"
        | "minecraft:mud"
        | "minecraft:calcite"
        | "minecraft:amethyst_block"
        | "minecraft:budding_amethyst"
        | "minecraft:smooth_basalt"
        | "minecraft:dripstone_block"
        | "minecraft:cinnabar"
        | "minecraft:sulfur"
        | "minecraft:cobbled_deepslate"
        | "minecraft:stone_bricks"
        | "minecraft:mossy_stone_bricks"
        | "minecraft:cracked_stone_bricks"
        | "minecraft:chiseled_stone_bricks"
        | "minecraft:gold_block"
        | "minecraft:polished_blackstone"
        | "minecraft:polished_blackstone_bricks"
        | "minecraft:cracked_polished_blackstone_bricks"
        | "minecraft:chiseled_polished_blackstone"
        | "minecraft:cobblestone"
        | "minecraft:coarse_dirt"
        | "minecraft:rooted_dirt"
        | "minecraft:mossy_cobblestone"
        | "minecraft:tuff_bricks"
        | "minecraft:polished_tuff"
        | "minecraft:polished_andesite"
        | "minecraft:polished_granite"
        | "minecraft:polished_diorite"
        | "minecraft:end_stone"
        | "minecraft:crafting_table"
        | "minecraft:sandstone"
        | "minecraft:red_sandstone"
        | "minecraft:nether_bricks"
        | "minecraft:quartz_block"
        | "minecraft:packed_ice"
        | "minecraft:blue_ice"
        | "minecraft:bamboo_mosaic"
        | "minecraft:crimson_nylium"
        | "minecraft:warped_nylium"
        | "minecraft:nether_wart_block"
        | "minecraft:warped_wart_block"
        | "minecraft:soul_sand"
        | "minecraft:soul_soil"
        | "minecraft:snow_block"
        | "minecraft:smooth_stone"
            if state.properties.is_empty() =>
        {
            (15, 0)
        }
        name if state.properties.len() == 1
            && axis()
            && native_core::wood::Wood::from_id(name).is_some() =>
        {
            (15, 0)
        }
        name if state.properties.is_empty()
            && native_core::wood::Planks::from_id(name).is_some() =>
        {
            (15, 0)
        }
        _ => return None,
    };
    Some(pair)
}

/// Each face uses a 16×16 grid. All supported occlusion boxes have edges on
/// this grid; refuse a shape if its geometry cannot be represented exactly.
fn face_masks(state: &BlockState) -> Option<[[u16; 16]; 6]> {
    let boxes = if shape_family(&state.name) {
        crate::collision::slab_stair_solid(state)?;
        if state.properties.get("type").is_some_and(|v| v == "double") {
            return Some([[0; 16]; 6]);
        }
        crate::collision::block_shape(state)?
    } else if matches!(
        state.name.as_str(),
        "minecraft:dirt_path" | "minecraft:farmland"
    ) {
        properties(state)?;
        crate::collision::block_shape(state)?
    } else if state.name == "minecraft:snow" {
        properties(state)?;
        let height = state.properties.get("layers")?.parse::<f32>().ok()? / 8.0;
        vec![crate::collision::Aabb {
            min: glam::Vec3::ZERO,
            max: glam::Vec3::new(1.0, height, 1.0),
        }]
    } else {
        return Some([[0; 16]; 6]);
    };
    let mut masks = [[0; 16]; 6];
    for (index, (dx, dy, dz)) in DIRECTIONS.into_iter().enumerate() {
        let axis = if dx != 0 {
            0
        } else if dy != 0 {
            1
        } else {
            2
        };
        let high = dx + dy + dz > 0;
        let a = if axis == 0 { 1 } else { 0 };
        let b = if axis == 2 { 1 } else { 2 };
        let grid = |value: f32| -> Option<usize> {
            let scaled = value * 16.0;
            ((0.0..=16.0).contains(&scaled) && scaled.fract() == 0.0).then_some(scaled as usize)
        };
        for bb in &boxes {
            if !(if high {
                bb.max[axis] >= 1.0
            } else {
                bb.min[axis] <= 0.0
            }) {
                continue;
            }
            let (a0, a1, b0, b1) = (
                grid(bb.min[a])?,
                grid(bb.max[a])?,
                grid(bb.min[b])?,
                grid(bb.max[b])?,
            );
            if b1 < b0 || a1 < a0 {
                return None;
            }
            let bits = (((1u32 << (b1 - b0)) - 1) << b0) as u16;
            for row in &mut masks[index][a0..a1] {
                *row |= bits;
            }
        }
    }
    Some(masks)
}

/// Whether a verified vanilla slab or stair completely occludes one face.
/// Unknown block names, malformed states and non-cardinal directions return None.
pub fn slab_stair_face_full(state: &BlockState, direction: [i32; 3]) -> Option<bool> {
    if !shape_family(&state.name) {
        return None;
    }
    crate::collision::slab_stair_solid(state)?;
    if !DIRECTIONS.iter().any(|&(x, y, z)| direction == [x, y, z]) {
        return None;
    }
    let property = |name: &str| state.properties.get(name).map(String::as_str);
    if let Some(kind) = property("type") {
        return Some(
            kind == "double"
                || (kind == "bottom" && direction == [0, -1, 0])
                || (kind == "top" && direction == [0, 1, 0]),
        );
    }
    if direction[1] != 0 {
        return Some((property("half")? == "bottom") == (direction[1] < 0));
    }
    let (front, left) = match property("facing")? {
        "north" => ([0, 0, -1], [-1, 0, 0]),
        "south" => ([0, 0, 1], [1, 0, 0]),
        "west" => ([-1, 0, 0], [0, 0, 1]),
        "east" => ([1, 0, 0], [0, 0, -1]),
        _ => return None,
    };
    let right = [-left[0], 0, -left[2]];
    Some(match property("shape")? {
        "straight" => direction == front,
        "inner_left" => direction == front || direction == left,
        "inner_right" => direction == front || direction == right,
        "outer_left" | "outer_right" => false,
        _ => return None,
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LightProperties {
    pub(crate) opacity: u8,
    pub(crate) emission: u8,
    pub(crate) faces: [[u16; 16]; 6],
    pub(crate) has_faces: bool,
}

pub(crate) fn faces_occlude(from: &[u16; 16], to: &[u16; 16]) -> bool {
    from.iter().zip(to).all(|(a, b)| *a | *b == u16::MAX)
}

pub(crate) fn light_properties(state: &BlockState) -> Option<LightProperties> {
    let (opacity, emission) = properties(state)?;
    let faces = face_masks(state)?;
    Some(LightProperties {
        opacity,
        emission,
        has_faces: faces.iter().flatten().any(|&row| row != 0),
        faces,
    })
}

/// Java's light dampening into a neighboring block, including merged
/// occlusion faces. Unsupported states and non-cardinal directions are unknown.
pub fn light_dampening_into(
    from: &BlockState,
    to: &BlockState,
    direction: [i32; 3],
) -> Option<u8> {
    let index = DIRECTIONS
        .iter()
        .position(|&(x, y, z)| direction == [x, y, z])?;
    let from = light_properties(from)?;
    let to = light_properties(to)?;
    if (from.has_faces || to.has_faces)
        && faces_occlude(&from.faces[index], &to.faces[index ^ 1])
    {
        Some(16)
    } else {
        Some(to.opacity)
    }
}

/// Whether supported block states have identical emission, attenuation and
/// occluding faces for both block and sky light. Unknown states return None.
pub fn same_light_behavior(a: &BlockState, b: &BlockState) -> Option<bool> {
    Some(light_properties(a)? == light_properties(b)?)
}

/// Whether Java's chunk can skip checkBlock for a supported state pair.
/// Both blocks must have Java's useShapeForLightOcclusion flag disabled; the
/// whitelist is compared with the installed 26.3 registry in tests.
pub fn skips_light_check_for_edit(a: &BlockState, b: &BlockState) -> Option<bool> {
    if a == b {
        return Some(true);
    }
    fn known_without_shape(state: &BlockState) -> bool {
        matches!(
            state.name.as_str(),
            "minecraft:air"
                | "minecraft:cave_air"
                | "minecraft:void_air"
                | "minecraft:water"
                | "minecraft:sulfur_spike"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:kelp"
                | "minecraft:kelp_plant"
                | "minecraft:cauldron"
                | "minecraft:potted_red_mushroom"
                | "minecraft:brown_mushroom"
                | "minecraft:red_mushroom"
                | "minecraft:cave_vines"
                | "minecraft:cave_vines_plant"
                | "minecraft:stone"
                | "minecraft:sulfur"
                | "minecraft:cinnabar"
                | "minecraft:potent_sulfur"
                | "minecraft:deepslate"
                | "minecraft:dirt"
                | "minecraft:sand"
                | "minecraft:gravel"
                | "minecraft:suspicious_sand"
                | "minecraft:suspicious_gravel"
                | "minecraft:iron_chain"
                | "minecraft:iron_bars"
                | "minecraft:end_gateway"
                | "minecraft:chorus_plant"
                | "minecraft:chorus_flower"
                | "minecraft:torch"
                | "minecraft:wall_torch"
                | "minecraft:soul_torch"
                | "minecraft:soul_wall_torch"
                | "minecraft:redstone_torch"
                | "minecraft:redstone_wall_torch"
                | "minecraft:redstone_lamp"
        ) || crate::collision::full_glass(state)
            || native_core::leaf::LeafKind::from_id(&state.name).is_some()
    }
    if !known_without_shape(a) || !known_without_shape(b) {
        return None;
    }
    Some(properties(a)? == properties(b)?)
}

pub(crate) fn transparent_light_properties() -> LightProperties {
    LightProperties {
        opacity: 0,
        emission: 0,
        faces: [[0; 16]; 6],
        has_faces: false,
    }
}

fn offset(p: BlockPosition, d: (i32, i32, i32)) -> Option<BlockPosition> {
    Some(BlockPosition {
        x: p.x.checked_add(d.0)?,
        y: p.y.checked_add(d.1)?,
        z: p.z.checked_add(d.2)?,
    })
}

/// Java keeps one extra light section above and below the build range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightBounds {
    min_y: i32,
    max_y: i32,
    min_light_y: i32,
    max_light_y: i32,
}

impl LightBounds {
    pub fn new(min_y: i32, max_y: i32) -> Option<Self> {
        if min_y >= max_y || min_y.rem_euclid(16) != 0 || max_y.rem_euclid(16) != 0 {
            return None;
        }
        let min_light_y = min_y.checked_sub(16)?;
        let max_light_y = max_y.checked_add(16)?;
        i8::try_from(min_light_y.div_euclid(16)).ok()?;
        i8::try_from((max_light_y - 1).div_euclid(16)).ok()?;
        Some(Self {
            min_y,
            max_y,
            min_light_y,
            max_light_y,
        })
    }

    fn is_padding(self, y: i32) -> bool {
        (self.min_light_y..self.max_light_y).contains(&y) && !(self.min_y..self.max_y).contains(&y)
    }

    /// Whether a block coordinate lies within the dimension's build height.
    pub fn contains_build_y(self, y: i32) -> bool {
        self.build_range().contains(&y)
    }

    /// Whether a section belongs to Java's padded light-storage range.
    pub fn contains_light_section(self, section_y: i8) -> bool {
        self.light_range().contains(&(i32::from(section_y) * 16))
    }

    pub(crate) fn build_range(self) -> std::ops::Range<i32> {
        self.min_y..self.max_y
    }

    pub(crate) fn light_range(self) -> std::ops::Range<i32> {
        self.min_light_y..self.max_light_y
    }
}

fn light_at(world: &World, p: BlockPosition, bounds: Option<LightBounds>) -> Option<u8> {
    if bounds.is_some_and(|b| !(b.min_light_y..b.max_light_y).contains(&p.y)) {
        return None;
    }
    if let Some(light) = world.light(p.x, p.y, p.z, false) {
        return Some(light);
    }
    if bounds.is_some_and(|b| b.is_padding(p.y)) {
        i8::try_from(p.y.div_euclid(16)).ok()?;
        let chunk = world.chunks.get(&p.chunk())?;
        if chunk.status.as_deref() == Some("minecraft:full") && chunk.block_light_correct {
            return Some(0);
        }
    }
    None
}

fn behavior_at(
    world: &World,
    p: BlockPosition,
    bounds: Option<LightBounds>,
    cache: &mut BTreeMap<Option<crate::loaded::BlockStateId>, u32>,
    behaviors: &mut Vec<LightProperties>,
) -> Option<u32> {
    if bounds.is_some_and(|b| !(b.min_light_y..b.max_light_y).contains(&p.y)) {
        return None;
    }
    let key = if bounds.is_some_and(|b| b.is_padding(p.y)) {
        None
    } else {
        Some(world.block_id(p.x, p.y, p.z)?)
    };
    if let Some(&index) = cache.get(&key) {
        return Some(index);
    }
    let value = match key {
        Some(id) => light_properties(world.state(id)?)?,
        None => LightProperties {
            opacity: 0,
            emission: 0,
            faces: [[0; 16]; 6],
            has_faces: false,
        },
    };
    let index = u32::try_from(behaviors.len())
        .ok()
        .filter(|&i| i != u32::MAX)?;
    behaviors.push(value);
    cache.insert(key, index);
    Some(index)
}

fn write_light(
    world: &mut World,
    p: BlockPosition,
    value: u8,
    bounds: Option<LightBounds>,
) -> Option<()> {
    let chunk = Arc::make_mut(world.chunks.get_mut(&p.chunk())?);
    let section_y = i8::try_from(p.y.div_euclid(16)).ok()?;
    let section = match chunk.sections.entry(section_y) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            if !bounds.is_some_and(|b| b.is_padding(p.y)) {
                return None;
            }
            entry.insert(Arc::new(Section {
                blocks: None,
                biomes: None,
                block_light: None,
                sky_light: None,
            }))
        }
    };
    let section = Arc::make_mut(section);
    let data = section
        .block_light
        .get_or_insert_with(|| Box::new([0; LIGHT_BYTES]));
    let index = p.x.rem_euclid(16) as usize
        + p.z.rem_euclid(16) as usize * 16
        + p.y.rem_euclid(16) as usize * 256;
    let byte = &mut data[index / 2];
    if index.is_multiple_of(2) {
        *byte = (*byte & 0xf0) | value;
    } else {
        *byte = (*byte & 0x0f) | (value << 4);
    }
    Some(())
}

#[derive(Clone, Copy)]
struct LightCell {
    behavior: u32,
    previous: u8,
    value: u8,
}

fn dense_index(x: i32, y: i32, z: i32, radius: i32, side: usize) -> usize {
    ((x + radius) as usize * side + (y + radius) as usize) * side + (z + radius) as usize
}

fn dense_offset(index: usize, radius: i32, side: usize) -> (i32, i32, i32) {
    let x = index / (side * side);
    let y = index / side % side;
    let z = index % side;
    (x as i32 - radius, y as i32 - radius, z as i32 - radius)
}

/// A validated change to a block's light emission or attenuation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightChange {
    radius: u8,
    allow_dark_skip: bool,
}

impl LightChange {
    /// The largest possible effect of an unrecognized block-state change.
    pub fn unknown() -> Self {
        Self {
            radius: 14,
            allow_dark_skip: false,
        }
    }

    pub fn radius(self) -> i32 {
        i32::from(self.radius)
    }

    pub fn merge(self, other: Self) -> Self {
        Self {
            radius: self.radius.max(other.radius),
            allow_dark_skip: self.allow_dark_skip && other.allow_dark_skip,
        }
    }
}

/// Unknown original or replacement states still need an eventual relight.
pub fn light_change_for_edit(old: Option<&BlockState>, new: &BlockState) -> Option<LightChange> {
    match (old.and_then(light_properties), light_properties(new)) {
        (Some(old), Some(new)) => light_change_from_properties(&old, &new),
        _ => Some(LightChange::unknown()),
    }
}

/// Determine whether a supported change can affect block light. Both states
/// must have known light behavior; identical behavior needs no recomputation.
pub fn light_change(old: &BlockState, new: &BlockState) -> Option<LightChange> {
    let old = light_properties(old)?;
    let new = light_properties(new)?;
    light_change_from_properties(&old, &new)
}

fn light_change_from_properties(
    old: &LightProperties,
    new: &LightProperties,
) -> Option<LightChange> {
    let old_opacity = old.opacity.max(1);
    let new_opacity = new.opacity.max(1);
    if old_opacity == new_opacity && old.emission == new.emission && old.faces == new.faces {
        return None;
    }
    let radius = if old_opacity != new_opacity || old.faces != new.faces {
        14
    } else {
        old.emission.max(new.emission).saturating_sub(1)
    };
    Some(LightChange {
        radius,
        allow_dark_skip: old.emission == 0 && new.emission == 0,
    })
}

/// Recompute light after a supported block state change. A change in opacity
/// can affect light from a level-15 source up to fourteen blocks away.
/// Returns None if any necessary state or light array is unavailable.
/// On success the returned chunks are exactly those whose light changed.
pub fn relight_block(
    world: &mut World,
    center: BlockPosition,
    change: LightChange,
) -> Option<BTreeSet<ChunkPos>> {
    relight_block_with_bounds(world, center, change, None)
}

fn relight_block_with_bounds(
    world: &mut World,
    center: BlockPosition,
    change: LightChange,
    bounds: Option<LightBounds>,
) -> Option<BTreeSet<ChunkPos>> {
    if bounds.is_some_and(|b| !(b.min_y..b.max_y).contains(&center.y)) {
        return None;
    }
    // With no light at the changed cell or any of its neighbors, an
    // emission-free opacity change cannot alter the surrounding block light.
    if change.allow_dark_skip {
        let dark = std::iter::once(center)
            .chain(DIRECTIONS.into_iter().filter_map(|d| offset(center, d)))
            .all(|p| {
                world.chunks.get(&p.chunk()).is_some_and(|chunk| {
                    chunk.status.as_deref() == Some("minecraft:full")
                        && chunk.block_light_correct
                        && light_at(world, p, bounds) == Some(0)
                })
            });
        // At an integer coordinate limit, an absent neighbor is unknown.
        if dark && DIRECTIONS.into_iter().all(|d| offset(center, d).is_some()) {
            return Some(BTreeSet::new());
        }
    }
    let radius = i32::from(change.radius);
    let side = (radius * 2 + 1) as usize;
    let mut cells = vec![
        LightCell {
            behavior: u32::MAX,
            previous: 0,
            value: 0
        };
        side * side * side
    ];
    let mut cache = BTreeMap::new();
    let mut behaviors: Vec<LightProperties> = Vec::new();
    for dx in -radius..=radius {
        for dy in -radius..=radius {
            for dz in -radius..=radius {
                if dx.abs() + dy.abs() + dz.abs() > radius {
                    continue;
                }
                let p = offset(center, (dx, dy, dz))?;
                let chunk = world.chunks.get(&p.chunk())?;
                if chunk.status.as_deref() != Some("minecraft:full") || !chunk.block_light_correct {
                    return None;
                }
                let value = behavior_at(world, p, bounds, &mut cache, &mut behaviors)?;
                let previous = light_at(world, p, bounds)?;
                let index = dense_index(dx, dy, dz, radius, side);
                cells[index] = LightCell {
                    behavior: value,
                    previous,
                    value: behaviors[value as usize].emission,
                };
            }
        }
    }
    let mut queue = BinaryHeap::new();
    for (index, cell) in cells.iter_mut().enumerate() {
        if cell.behavior == u32::MAX {
            continue;
        }
        let (dx, dy, dz) = dense_offset(index, radius, side);
        let p = offset(center, (dx, dy, dz))?;
        for (direction_index, direction) in DIRECTIONS.into_iter().enumerate() {
            let (nx, ny, nz) = (dx + direction.0, dy + direction.1, dz + direction.2);
            if nx.abs() + ny.abs() + nz.abs() <= radius {
                continue;
            }
            let next = offset(p, direction)?;
            let chunk = world.chunks.get(&next.chunk())?;
            if chunk.status.as_deref() != Some("minecraft:full") || !chunk.block_light_correct {
                return None;
            }
            let other = behavior_at(world, next, bounds, &mut cache, &mut behaviors)?;
            if (behaviors[cell.behavior as usize].has_faces || behaviors[other as usize].has_faces)
                && faces_occlude(
                    &behaviors[cell.behavior as usize].faces[direction_index],
                    &behaviors[other as usize].faces[direction_index ^ 1],
                )
            {
                continue;
            }
            let boundary = light_at(world, next, bounds)?;
            cell.value = cell
                .value
                .max(boundary.saturating_sub(behaviors[cell.behavior as usize].opacity.max(1)));
        }
        if cell.value > 0 {
            queue.push((cell.value, index));
        }
    }
    while let Some((level, index)) = queue.pop() {
        if cells[index].value != level {
            continue;
        }
        let from = cells[index].behavior;
        let (dx, dy, dz) = dense_offset(index, radius, side);
        for (direction_index, direction) in DIRECTIONS.into_iter().enumerate() {
            let (nx, ny, nz) = (dx + direction.0, dy + direction.1, dz + direction.2);
            if nx.abs() + ny.abs() + nz.abs() > radius {
                continue;
            }
            let next = dense_index(nx, ny, nz, radius, side);
            let cell = &mut cells[next];
            debug_assert_ne!(cell.behavior, u32::MAX);
            if (behaviors[from as usize].has_faces || behaviors[cell.behavior as usize].has_faces)
                && faces_occlude(
                    &behaviors[from as usize].faces[direction_index],
                    &behaviors[cell.behavior as usize].faces[direction_index ^ 1],
                )
            {
                continue;
            }
            let value = level.saturating_sub(behaviors[cell.behavior as usize].opacity.max(1));
            if value > cell.value {
                cell.value = value;
                queue.push((value, next));
            }
        }
    }
    // All reads and validation have completed before the first mutation.
    let mut changed = BTreeSet::new();
    for (index, cell) in cells.into_iter().enumerate() {
        if cell.behavior == u32::MAX || cell.previous == cell.value {
            continue;
        }
        let p = offset(center, dense_offset(index, radius, side))?;
        let chunk_pos = p.chunk();
        write_light(world, p, cell.value, bounds)?;
        changed.insert(chunk_pos);
    }
    Some(changed)
}

/// Recompute the union of several overlapping changed regions atomically.
/// Boundary light outside the union cannot be affected by any of the changes.
pub fn relight_changes(
    world: &mut World,
    changes: &[(BlockPosition, LightChange)],
) -> Option<BTreeSet<ChunkPos>> {
    relight_changes_with_bounds(world, changes, None)
}

pub fn relight_changes_in_bounds(
    world: &mut World,
    changes: &[(BlockPosition, LightChange)],
    bounds: LightBounds,
) -> Option<BTreeSet<ChunkPos>> {
    relight_changes_with_bounds(world, changes, Some(bounds))
}

fn relight_changes_with_bounds(
    world: &mut World,
    changes: &[(BlockPosition, LightChange)],
    bounds: Option<LightBounds>,
) -> Option<BTreeSet<ChunkPos>> {
    if changes.is_empty() {
        return Some(BTreeSet::new());
    }
    if bounds.is_some_and(|b| {
        changes
            .iter()
            .any(|(p, _)| !(b.min_y..b.max_y).contains(&p.y))
    }) {
        return None;
    }
    if let [(position, change)] = changes {
        return relight_block_with_bounds(world, *position, *change, bounds);
    }

    let mut indices = HashMap::new();
    let mut cells: Vec<(BlockPosition, LightCell)> = Vec::new();
    let mut cache = BTreeMap::new();
    let mut behaviors: Vec<LightProperties> = Vec::new();
    for &(center, change) in changes {
        let radius = change.radius();
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                for dz in -radius..=radius {
                    if dx.abs() + dy.abs() + dz.abs() > radius {
                        continue;
                    }
                    let p = offset(center, (dx, dy, dz))?;
                    if indices.contains_key(&p) {
                        continue;
                    }
                    let chunk = world.chunks.get(&p.chunk())?;
                    if chunk.status.as_deref() != Some("minecraft:full")
                        || !chunk.block_light_correct
                    {
                        return None;
                    }
                    let value = behavior_at(world, p, bounds, &mut cache, &mut behaviors)?;
                    let previous = light_at(world, p, bounds)?;
                    indices.insert(p, cells.len());
                    cells.push((
                        p,
                        LightCell {
                            behavior: value,
                            previous,
                            value: behaviors[value as usize].emission,
                        },
                    ));
                }
            }
        }
    }
    let mut queue = BinaryHeap::new();
    for (index, (p, cell)) in cells.iter_mut().enumerate() {
        for (direction_index, direction) in DIRECTIONS.into_iter().enumerate() {
            let next = offset(*p, direction)?;
            if indices.contains_key(&next) {
                continue;
            }
            let chunk = world.chunks.get(&next.chunk())?;
            if chunk.status.as_deref() != Some("minecraft:full") || !chunk.block_light_correct {
                return None;
            }
            let other = behavior_at(world, next, bounds, &mut cache, &mut behaviors)?;
            if (behaviors[cell.behavior as usize].has_faces || behaviors[other as usize].has_faces)
                && faces_occlude(
                    &behaviors[cell.behavior as usize].faces[direction_index],
                    &behaviors[other as usize].faces[direction_index ^ 1],
                )
            {
                continue;
            }
            let boundary = light_at(world, next, bounds)?;
            cell.value = cell
                .value
                .max(boundary.saturating_sub(behaviors[cell.behavior as usize].opacity.max(1)));
        }
        if cell.value > 0 {
            queue.push((cell.value, index));
        }
    }
    while let Some((level, index)) = queue.pop() {
        if cells[index].1.value != level {
            continue;
        }
        let (p, from) = (cells[index].0, cells[index].1.behavior);
        for (direction_index, direction) in DIRECTIONS.into_iter().enumerate() {
            let next = offset(p, direction)?;
            let Some(&next) = indices.get(&next) else {
                continue;
            };
            let cell = &mut cells[next].1;
            if (behaviors[from as usize].has_faces || behaviors[cell.behavior as usize].has_faces)
                && faces_occlude(
                    &behaviors[from as usize].faces[direction_index],
                    &behaviors[cell.behavior as usize].faces[direction_index ^ 1],
                )
            {
                continue;
            }
            let value = level.saturating_sub(behaviors[cell.behavior as usize].opacity.max(1));
            if value > cell.value {
                cell.value = value;
                queue.push((value, next));
            }
        }
    }
    let mut changed = BTreeSet::new();
    for (p, cell) in cells {
        if cell.previous == cell.value {
            continue;
        }
        let chunk_pos = p.chunk();
        write_light(world, p, cell.value, bounds)?;
        changed.insert(chunk_pos);
    }
    Some(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loaded::{BLOCK_COUNT, BlockState, Chunk, LIGHT_BYTES, Section};

    fn position(x: i32, y: i32, z: i32) -> BlockPosition {
        BlockPosition { x, y, z }
    }
    fn state(name: &str, lit: Option<bool>) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: lit
                .map(|v| [("lit".to_owned(), v.to_string())].into())
                .unwrap_or_default(),
        }
    }

    #[test]
    fn redstone_lamp_edits_select_the_correct_light_check() {
        let unlit = state("redstone_lamp", Some(false));
        let lit = state("redstone_lamp", Some(true));
        assert_eq!(skips_light_check_for_edit(&unlit, &lit), Some(false));
        assert_eq!(
            skips_light_check_for_edit(&state("stone", None), &unlit),
            Some(true)
        );
        assert_eq!(
            skips_light_check_for_edit(&state("air", None), &unlit),
            Some(false)
        );
        let mut invalid = lit;
        invalid.properties.insert("extra".into(), "true".into());
        assert_eq!(skips_light_check_for_edit(&unlit, &invalid), None);
    }

    #[test]
    fn potent_sulfur_solid_replacements_skip_light_checks() {
        for variant in ["dry", "wet", "dormant", "erupting", "continuous"] {
            let sulfur = BlockState {
                name: "minecraft:potent_sulfur".into(),
                properties: BTreeMap::from([("potent_sulfur_state".into(), variant.into())]),
            };
            for name in ["stone", "sulfur", "cinnabar"] {
                let base = state(name, None);
                for (old, new) in [(&base, &sulfur), (&sulfur, &base)] {
                    assert_eq!(same_light_behavior(old, new), Some(true));
                    assert_eq!(skips_light_check_for_edit(old, new), Some(true));
                }
            }
            assert_eq!(
                skips_light_check_for_edit(&state("air", None), &sulfur),
                Some(false)
            );
        }
        let mut invalid = BlockState {
            name: "minecraft:potent_sulfur".into(),
            properties: BTreeMap::from([("potent_sulfur_state".into(), "invalid".into())]),
        };
        assert_eq!(
            skips_light_check_for_edit(&state("stone", None), &invalid),
            None
        );
        invalid.properties.insert("extra".into(), "true".into());
        assert_eq!(
            skips_light_check_for_edit(&state("stone", None), &invalid),
            None
        );
    }

    #[test]
    fn ruined_portal_solids_have_checked_light_properties() {
        for (name, emission) in [
            ("crying_obsidian", 10),
            ("gold_block", 0),
            ("mossy_stone_bricks", 0),
            ("cracked_stone_bricks", 0),
            ("chiseled_stone_bricks", 0),
            ("polished_blackstone", 0),
            ("polished_blackstone_bricks", 0),
            ("cracked_polished_blackstone_bricks", 0),
            ("chiseled_polished_blackstone", 0),
        ] {
            let mut block = state(name, None);
            assert_eq!(properties(&block), Some((15, emission)), "{name}");
            block.properties.insert("unexpected".into(), "true".into());
            assert_eq!(properties(&block), None, "{name}");
        }
    }

    #[test]
    fn brushable_light_states_match_sand_and_reject_invalid_properties() {
        let sand = state("sand", None);
        for name in ["suspicious_sand", "suspicious_gravel"] {
            let mut brushable = state(name, None);
            assert_eq!(properties(&brushable), None);
            for dusted in 0..=3 {
                brushable
                    .properties
                    .insert("dusted".into(), dusted.to_string());
                assert_eq!(properties(&brushable), Some((15, 0)));
                assert_eq!(same_light_behavior(&sand, &brushable), Some(true));
                assert_eq!(skips_light_check_for_edit(&sand, &brushable), Some(true));
                assert_eq!(
                    crate::collision::block_shape(&brushable),
                    crate::collision::block_shape(&sand)
                );
                assert_eq!(
                    crate::collision::block_outline(&brushable),
                    crate::collision::block_outline(&sand)
                );
            }
            brushable.properties.insert("dusted".into(), "4".into());
            assert_eq!(properties(&brushable), None);
            assert_eq!(crate::collision::block_shape(&brushable), None);
            assert_eq!(crate::collision::block_outline(&brushable), None);
            brushable.properties.insert("dusted".into(), "0".into());
            brushable.properties.insert("extra".into(), "true".into());
            assert_eq!(properties(&brushable), None);
            assert_eq!(crate::collision::block_shape(&brushable), None);
        }
    }

    #[test]
    fn bubble_column_matches_source_water_light_and_validates_drag() {
        let mut water = state("water", None);
        water.properties.insert("level".into(), "0".into());
        let mut bubble = state("bubble_column", None);
        for drag in ["true", "false"] {
            bubble.properties.insert("drag".into(), drag.into());
            assert_eq!(properties(&bubble), Some((1, 0)));
            assert_eq!(same_light_behavior(&water, &bubble), Some(true));
            assert_eq!(
                crate::sky_light::same_sky_behavior(&water, &bubble),
                Some(true)
            );
        }
        bubble.properties.insert("drag".into(), "invalid".into());
        assert_eq!(properties(&bubble), None);
        bubble.properties.insert("drag".into(), "true".into());
        bubble.properties.insert("extra".into(), "true".into());
        assert_eq!(properties(&bubble), None);
    }

    #[test]
    fn copper_bulb_light_requires_valid_state() {
        let mut bulb = state("waxed_weathered_copper_bulb", Some(true));
        bulb.properties.insert("powered".into(), "false".into());
        assert_eq!(properties(&bulb), Some((15, 8)));
        assert!(crate::collision::block_shape(&bulb).is_some());
        bulb.properties.insert("powered".into(), "invalid".into());
        assert!(properties(&bulb).is_none());
        assert!(crate::collision::block_shape(&bulb).is_none());
        bulb.properties.insert("powered".into(), "true".into());
        bulb.properties.insert("extra".into(), "true".into());
        assert!(properties(&bulb).is_none());
        assert!(crate::collision::block_shape(&bulb).is_none());
    }

    #[test]
    fn full_copper_rejects_unknown_names_and_properties() {
        let mut copper = state("waxed_oxidized_copper", None);
        assert_eq!(properties(&copper), Some((15, 0)));
        assert!(crate::collision::block_shape(&copper).is_some());
        copper.properties.insert("extra".into(), "true".into());
        assert!(properties(&copper).is_none());
        assert!(crate::collision::block_shape(&copper).is_none());
        let unknown = state("oxidized_copper_block", None);
        assert!(properties(&unknown).is_none());
        assert!(crate::collision::block_shape(&unknown).is_none());
    }

    #[test]
    fn flower_pot_validation_rejects_unknown_or_stateful_entries() {
        let mut pot = state("flower_pot", None);
        assert_eq!(properties(&pot), Some((0, 0)));
        assert!(crate::collision::block_shape(&pot).is_some());
        pot.properties.insert("extra".into(), "true".into());
        assert!(properties(&pot).is_none());
        assert!(crate::collision::block_shape(&pot).is_none());
        let unknown = state("potted_unknown", None);
        assert!(properties(&unknown).is_none());
        assert!(crate::collision::block_shape(&unknown).is_none());
    }

    #[test]
    fn concrete_light_requires_known_color_and_no_properties() {
        let mut concrete = state("red_concrete", None);
        assert_eq!(properties(&concrete), Some((15, 0)));
        concrete.properties.insert("extra".into(), "true".into());
        assert!(properties(&concrete).is_none());
        assert!(properties(&state("unknown_concrete", None)).is_none());
    }

    #[test]
    fn decorated_pot_light_requires_all_valid_properties() {
        let mut pot = state("decorated_pot", None);
        pot.properties = BTreeMap::from([
            ("facing".into(), "north".into()),
            ("cracked".into(), "false".into()),
            ("waterlogged".into(), "false".into()),
        ]);
        assert_eq!(properties(&pot), Some((0, 0)));
        pot.properties.insert("waterlogged".into(), "true".into());
        assert_eq!(properties(&pot), Some((1, 0)));
        pot.properties.insert("cracked".into(), "invalid".into());
        assert!(properties(&pot).is_none());
        assert!(crate::collision::block_shape(&pot).is_none());
    }

    #[test]
    fn barrel_light_requires_all_valid_properties() {
        let mut barrel = state("barrel", None);
        barrel.properties = BTreeMap::from([
            ("facing".into(), "up".into()),
            ("open".into(), "false".into()),
        ]);
        assert_eq!(properties(&barrel), Some((15, 0)));
        assert!(crate::collision::block_shape(&barrel).is_some());
        barrel.properties.insert("open".into(), "invalid".into());
        assert!(properties(&barrel).is_none());
        assert!(crate::collision::block_shape(&barrel).is_none());
    }

    #[test]
    fn hopper_light_requires_all_valid_properties() {
        let mut hopper = state("hopper", None);
        hopper.properties = BTreeMap::from([
            ("facing".into(), "down".into()),
            ("enabled".into(), "true".into()),
        ]);
        assert_eq!(properties(&hopper), Some((0, 0)));
        assert!(crate::collision::block_shape(&hopper).is_some());
        hopper.properties.insert("facing".into(), "up".into());
        assert!(properties(&hopper).is_none());
        assert!(crate::collision::block_shape(&hopper).is_none());
    }

    #[test]
    fn trial_spawner_light_requires_all_valid_properties() {
        let mut spawner = state("trial_spawner", None);
        spawner.properties = BTreeMap::from([
            ("ominous".into(), "false".into()),
            ("trial_spawner_state".into(), "active".into()),
        ]);
        assert_eq!(properties(&spawner), Some((1, 8)));
        assert!(crate::collision::block_shape(&spawner).is_some());
        spawner
            .properties
            .insert("trial_spawner_state".into(), "invalid".into());
        assert!(properties(&spawner).is_none());
        assert!(crate::collision::block_shape(&spawner).is_none());
    }

    #[test]
    fn copper_grate_transmits_light_in_both_fluid_states() {
        let mut grate = state("waxed_oxidized_copper_grate", None);
        for wet in [false, true] {
            grate
                .properties
                .insert("waterlogged".into(), wet.to_string());
            assert_eq!(properties(&grate), Some((0, 0)));
            assert_eq!(same_light_behavior(&grate, &state("air", None)), Some(true));
            assert!(crate::collision::block_shape(&grate).is_some());
        }
        grate
            .properties
            .insert("waterlogged".into(), "invalid".into());
        assert!(properties(&grate).is_none());
        assert!(crate::collision::block_shape(&grate).is_none());
    }

    #[test]
    fn ladder_light_tracks_contained_water_and_validates_facing() {
        for facing in ["north", "south", "west", "east"] {
            let mut ladder = state("ladder", None);
            ladder.properties.insert("facing".into(), facing.into());
            ladder
                .properties
                .insert("waterlogged".into(), "false".into());
            assert_eq!(properties(&ladder), Some((0, 0)));
            assert_eq!(
                same_light_behavior(&ladder, &state("air", None)),
                Some(true)
            );
            ladder
                .properties
                .insert("waterlogged".into(), "true".into());
            assert_eq!(properties(&ladder), Some((1, 0)));
            ladder.properties.insert("facing".into(), "up".into());
            assert!(properties(&ladder).is_none());
        }
    }

    #[test]
    fn candle_light_uses_count_lit_and_waterlogged() {
        for count in 1..=4 {
            for lit in [false, true] {
                for waterlogged in [false, true] {
                    let mut candle = state("red_candle", Some(lit));
                    candle
                        .properties
                        .insert("candles".into(), count.to_string());
                    candle
                        .properties
                        .insert("waterlogged".into(), waterlogged.to_string());
                    assert_eq!(
                        properties(&candle),
                        Some((u8::from(waterlogged), if lit { count * 3 } else { 0 }))
                    );
                    assert_eq!(
                        same_light_behavior(&candle, &state("air", None)),
                        Some(!lit && !waterlogged)
                    );
                    candle.properties.insert("candles".into(), "5".into());
                    assert!(properties(&candle).is_none());
                }
            }
        }
    }

    #[test]
    fn iron_chain_light_depends_on_waterlogging_and_valid_state() {
        for axis in ["x", "y", "z"] {
            let mut chain = state("iron_chain", None);
            chain.properties.insert("axis".into(), axis.into());
            chain
                .properties
                .insert("waterlogged".into(), "false".into());
            assert_eq!(properties(&chain), Some((0, 0)));
            assert_eq!(same_light_behavior(&chain, &state("air", None)), Some(true));
            assert_eq!(
                skips_light_check_for_edit(&chain, &state("air", None)),
                Some(true)
            );
            chain.properties.insert("waterlogged".into(), "true".into());
            assert_eq!(properties(&chain), Some((1, 0)));
            let mut water = state("water", None);
            water.properties.insert("level".into(), "0".into());
            assert_eq!(same_light_behavior(&chain, &water), Some(true));
            chain.properties.insert("axis".into(), "invalid".into());
            assert!(light_properties(&chain).is_none());
        }
    }

    #[test]
    fn spore_blossom_is_transparent_and_rejects_unknown_properties() {
        let mut blossom = state("spore_blossom", None);
        assert!(same_light_behavior(&blossom, &state("air", None)).unwrap());
        blossom.properties.insert("unknown".into(), "true".into());
        assert!(light_properties(&blossom).is_none());
    }

    #[test]
    fn rails_attenuate_light_when_waterlogged_and_reject_invalid_shapes() {
        let mut rail = state("rail", None);
        rail.properties.insert("shape".into(), "north_south".into());
        rail.properties.insert("waterlogged".into(), "false".into());
        assert_eq!(properties(&rail), Some((0, 0)));
        assert_eq!(same_light_behavior(&rail, &state("air", None)), Some(true));
        rail.properties.insert("waterlogged".into(), "true".into());
        assert_eq!(properties(&rail), Some((1, 0)));
        rail.properties.insert("shape".into(), "invalid".into());
        assert!(light_properties(&rail).is_none());
    }

    #[test]
    fn hut_furnishings_transmit_light_and_reject_unknown_properties() {
        for name in ["cauldron", "potted_red_mushroom"] {
            let mut block = state(name, None);
            assert_eq!(same_light_behavior(&block, &state("air", None)), Some(true));
            assert_eq!(
                skips_light_check_for_edit(&block, &state("air", None)),
                Some(true)
            );
            block.properties.insert("unknown".into(), "true".into());
            assert!(light_properties(&block).is_none());
        }
    }

    #[test]
    fn generated_emissive_states_validate_faces_and_waterlogging() {
        let mut lichen = BlockState {
            name: "minecraft:glow_lichen".into(),
            properties: [
                "down",
                "up",
                "north",
                "south",
                "west",
                "east",
                "waterlogged",
            ]
            .into_iter()
            .map(|k| (k.into(), "false".into()))
            .collect(),
        };
        assert_eq!(properties(&lichen), Some((0, 0)));
        lichen.properties.insert("north".into(), "true".into());
        assert_eq!(properties(&lichen), Some((0, 7)));
        lichen
            .properties
            .insert("waterlogged".into(), "true".into());
        assert_eq!(properties(&lichen), Some((1, 7)));
        assert!(!light_properties(&lichen).unwrap().has_faces);
        lichen.properties.insert("east".into(), "invalid".into());
        assert!(properties(&lichen).is_none());
        for (name, emission) in [
            ("small_amethyst_bud", 1),
            ("medium_amethyst_bud", 2),
            ("large_amethyst_bud", 4),
            ("amethyst_cluster", 5),
        ] {
            let mut cluster = BlockState {
                name: format!("minecraft:{name}"),
                properties: [
                    ("facing".into(), "up".into()),
                    ("waterlogged".into(), "false".into()),
                ]
                .into(),
            };
            assert_eq!(properties(&cluster), Some((0, emission)));
            cluster
                .properties
                .insert("waterlogged".into(), "true".into());
            assert_eq!(properties(&cluster), Some((1, emission)));
            cluster
                .properties
                .insert("facing".into(), "sideways".into());
            assert!(properties(&cluster).is_none());
        }
        assert_eq!(properties(&state("firefly_bush", None)), Some((0, 2)));
    }

    #[test]
    fn chest_light_is_transparent_with_water_attenuating_direct_sky() {
        for name in ["minecraft:chest", "minecraft:trapped_chest"] {
            for facing in ["north", "south", "west", "east"] {
                for kind in ["single", "left", "right"] {
                    for wet in [false, true] {
                        let chest = BlockState {
                            name: name.into(),
                            properties: [
                                ("facing".into(), facing.into()),
                                ("type".into(), kind.into()),
                                ("waterlogged".into(), wet.to_string()),
                            ]
                            .into_iter()
                            .collect(),
                        };
                        let light = light_properties(&chest).unwrap();
                        assert_eq!(light.opacity, u8::from(wet));
                        assert_eq!(light.emission, 0);
                        assert!(!light.has_faces);
                        assert!(light_change(&state("air", None), &chest).is_none());
                        assert_eq!(
                            crate::sky_light::sky_change_for_edit(
                                Some(&state("air", None)),
                                &chest
                            ),
                            wet
                        );
                    }
                }
            }
        }
        let mut invalid = BlockState {
            name: "minecraft:chest".into(),
            properties: [
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into_iter()
            .collect(),
        };
        invalid.properties.insert("type".into(), "invalid".into());
        assert!(light_properties(&invalid).is_none());
        invalid.properties.remove("waterlogged");
        assert!(light_properties(&invalid).is_none());
    }
    fn fixture() -> (
        World,
        crate::loaded::BlockStateId,
        crate::loaded::BlockStateId,
        crate::loaded::BlockStateId,
    ) {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(state("air", None));
        let unlit = world.intern_state(state("redstone_ore", Some(false)));
        let lit = world.intern_state(state("redstone_ore", Some(true)));
        let stone = world.intern_state(state("stone", None));
        for x in 0..=1 {
            for z in 0..=1 {
                let chunk_pos = ChunkPos { x, z };
                let mut chunk = Chunk {
                    block_light_correct: true,
                    position: chunk_pos,
                    status: Some("minecraft:full".into()),
                    sections: BTreeMap::new(),
                };
                for y in 0..=1 {
                    chunk.sections.insert(
                        y,
                        Arc::new(Section {
                            blocks: Some(Box::new([air; BLOCK_COUNT])),
                            biomes: None,
                            block_light: Some(Box::new([0; LIGHT_BYTES])),
                            sky_light: None,
                        }),
                    );
                }
                world.chunks.insert(chunk_pos, Arc::new(chunk));
            }
        }
        (world, unlit, lit, stone)
    }
    fn set(world: &mut World, p: BlockPosition, id: crate::loaded::BlockStateId) {
        world.set_block_id(p.x, p.y, p.z, id).unwrap();
    }
    fn light(world: &World, p: BlockPosition) -> u8 {
        world.light(p.x, p.y, p.z, false).unwrap()
    }

    #[test]
    fn activating_and_extinguishing_preserves_other_sources_and_snapshots() {
        let (mut world, unlit, lit, stone) = fixture();
        let center = position(15, 15, 15);
        let other = position(20, 15, 15);
        let wall = position(15, 16, 15);
        set(&mut world, center, unlit);
        set(&mut world, other, lit);
        set(&mut world, wall, stone);
        relight_block(
            &mut world,
            other,
            LightChange {
                radius: 8,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        let old = world.clone();
        set(&mut world, center, lit);
        let changed = relight_block(
            &mut world,
            center,
            LightChange {
                radius: 8,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        assert!(changed.len() > 1, "light crosses chunk boundaries");
        assert_eq!(light(&world, center), 9);
        assert_eq!(light(&world, position(14, 15, 15)), 8);
        assert_eq!(light(&world, wall), 0);
        assert_eq!(
            light(&world, position(15, 17, 15)),
            5,
            "light goes around the wall"
        );
        assert_eq!(light(&old, center), 0);
        set(&mut world, center, unlit);
        relight_block(
            &mut world,
            center,
            LightChange {
                radius: 8,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        assert_eq!(
            light(&world, position(16, 15, 15)),
            5,
            "the other source remains"
        );
        assert_eq!(light(&world, position(14, 15, 15)), 1);
    }

    #[test]
    fn unknown_data_aborts_without_partial_light_changes() {
        let (mut world, _, lit, _) = fixture();
        let center = position(15, 15, 15);
        set(&mut world, center, lit);
        let unknown = world.intern_state(state("unknown_block", None));
        set(&mut world, position(14, 15, 15), unknown);
        let before = world.clone();
        assert!(
            relight_block(
                &mut world,
                center,
                LightChange {
                    radius: 8,
                    allow_dark_skip: false
                }
            )
            .is_none()
        );
        for (key, chunk) in &world.chunks {
            assert!(Arc::ptr_eq(chunk, &before.chunks[key]));
        }
        assert_eq!(light(&world, center), 0);
    }

    #[test]
    fn absent_saved_light_is_zero_only_for_correct_chunks() {
        let (mut world, _, lit, _) = fixture();
        for chunk in world.chunks.values_mut() {
            for section in Arc::make_mut(chunk).sections.values_mut() {
                Arc::make_mut(section).block_light = None;
            }
        }
        let center = position(15, 15, 15);
        set(&mut world, center, lit);
        let before = world.clone();
        assert_eq!(light(&world, center), 0);
        assert!(
            relight_block(
                &mut world,
                center,
                LightChange {
                    radius: 8,
                    allow_dark_skip: false
                }
            )
            .unwrap()
            .len()
                > 1
        );
        assert_eq!(light(&world, position(16, 15, 15)), 8);
        assert_eq!(light(&before, position(16, 15, 15)), 0);
        assert!(
            before
                .chunks
                .values()
                .flat_map(|chunk| chunk.sections.values())
                .all(|section| section.block_light.is_none())
        );

        let (mut incomplete, _, lit, _) = fixture();
        let neighbor = ChunkPos { x: 1, z: 0 };
        Arc::make_mut(incomplete.chunks.get_mut(&neighbor).unwrap()).block_light_correct = false;
        set(&mut incomplete, center, lit);
        let before = incomplete.clone();
        assert!(
            relight_block(
                &mut incomplete,
                center,
                LightChange {
                    radius: 8,
                    allow_dark_skip: false
                }
            )
            .is_none()
        );
        for (key, chunk) in &incomplete.chunks {
            assert!(Arc::ptr_eq(chunk, &before.chunks[key]));
        }
    }

    #[test]
    fn opaque_changes_in_complete_darkness_do_not_scan_unrelated_blocks() {
        let (mut world, _, _, stone) = fixture();
        let center = position(15, 15, 15);
        let unknown = world.intern_state(state("unknown_block", None));
        set(&mut world, position(20, 15, 15), unknown);
        let old = world.block(center.x, center.y, center.z).unwrap().clone();
        set(&mut world, center, stone);
        let change =
            light_change(&old, world.block(center.x, center.y, center.z).unwrap()).unwrap();
        let before = world.clone();
        assert!(
            relight_block(&mut world, center, change)
                .unwrap()
                .is_empty()
        );
        for (key, chunk) in &world.chunks {
            assert!(Arc::ptr_eq(chunk, &before.chunks[key]));
        }
    }

    #[test]
    fn opposite_slab_faces_block_light_only_when_their_halves_cover_the_face() {
        let slab = |kind: &str| BlockState {
            name: "minecraft:stone_slab".into(),
            properties: [
                ("type".into(), kind.into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        };
        let bottom = slab("bottom");
        let top = slab("top");
        let bottom_faces = face_masks(&bottom).unwrap();
        let top_faces = face_masks(&top).unwrap();
        assert!(faces_occlude(&bottom_faces[0], &top_faces[1]));
        assert!(!faces_occlude(&bottom_faces[0], &bottom_faces[1]));
        assert!(light_change(&bottom, &top).is_some());
        assert!(light_change(&bottom, &bottom).is_none());
    }

    #[test]
    fn thin_snow_and_path_edges_keep_their_sixteenth_block_gap() {
        let top = BlockState {
            name: "minecraft:stone_slab".into(),
            properties: [
                ("type".into(), "top".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        };
        let snow = |layers: &str| BlockState {
            name: "minecraft:snow".into(),
            properties: [("layers".into(), layers.into())].into(),
        };
        let path = BlockState {
            name: "minecraft:dirt_path".into(),
            properties: BTreeMap::new(),
        };
        let slab = face_masks(&top).unwrap();
        let thin = face_masks(&snow("1")).unwrap();
        let deep = face_masks(&snow("7")).unwrap();
        let path = face_masks(&path).unwrap();
        assert!(!faces_occlude(&thin[0], &slab[1]));
        assert!(faces_occlude(&deep[0], &slab[1]));
        assert!(faces_occlude(&path[0], &slab[1]));
        assert!(!faces_occlude(&path[0], &[0; 16]));
        assert!(light_change(&snow("1"), &snow("7")).is_some());
    }

    #[test]
    fn removing_a_lit_source_clears_its_light() {
        let (mut world, _, lit, _) = fixture();
        let center = position(15, 15, 15);
        set(&mut world, center, lit);
        relight_block(
            &mut world,
            center,
            LightChange {
                radius: 8,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        let air = world.intern_state(state("air", None));
        set(&mut world, center, air);
        relight_block(
            &mut world,
            center,
            LightChange {
                radius: 14,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        assert_eq!(light(&world, center), 0);
        assert_eq!(light(&world, position(16, 15, 15)), 0);
    }

    #[test]
    fn level_one_mushroom_light_stays_within_its_cell() {
        let (mut world, _, _, _) = fixture();
        let center = position(15, 15, 15);
        let air = world.block(center.x, center.y, center.z).unwrap().clone();
        let mushroom = state("brown_mushroom", None);
        let id = world.intern_state(mushroom.clone());
        set(&mut world, center, id);
        relight_block(&mut world, center, light_change(&air, &mushroom).unwrap()).unwrap();
        assert_eq!(light(&world, center), 1);
        assert_eq!(light(&world, position(16, 15, 15)), 0);
        let air_id = world.intern_state(air.clone());
        set(&mut world, center, air_id);
        relight_block(&mut world, center, light_change(&mushroom, &air).unwrap()).unwrap();
        assert_eq!(light(&world, center), 0);
    }

    #[test]
    fn light_updates_in_the_padding_above_and_below_build_bounds() {
        let (mut world, _, _, _) = fixture();
        let air = state("air", None);
        let torch = state("torch", None);
        let air_id = world.intern_state(air.clone());
        let torch_id = world.intern_state(torch.clone());
        let bounds = LightBounds::new(0, 32).unwrap();
        let add = light_change(&air, &torch).unwrap();
        let remove = light_change(&torch, &air).unwrap();
        for center in [position(15, 0, 15), position(15, 31, 15)] {
            let above = center.y == 31;
            set(&mut world, center, torch_id);
            let old = world.clone();
            relight_changes_in_bounds(&mut world, &[(center, add)], bounds).unwrap();
            let outside_y = if above { 32 } else { -1 };
            assert_eq!(world.light(center.x, outside_y, center.z, false), Some(13));
            assert_eq!(old.light(center.x, outside_y, center.z, false), None);
            let chunk = &world.chunks[&center.chunk()];
            assert!(
                chunk.sections[&i8::try_from(outside_y.div_euclid(16)).unwrap()]
                    .blocks
                    .is_none()
            );
            set(&mut world, center, air_id);
            relight_changes_in_bounds(&mut world, &[(center, remove)], bounds).unwrap();
            assert_eq!(world.light(center.x, outside_y, center.z, false), Some(0));
        }
        assert!(LightBounds::new(1, 32).is_none());
        assert!(LightBounds::new(0, 31).is_none());
    }

    #[test]
    fn bee_hive_light_requires_valid_facing_and_honey_level() {
        for name in ["bee_nest", "beehive"] {
            for facing in ["north", "south", "west", "east"] {
                for honey in 0..=5 {
                    let mut block = state(name, None);
                    block.properties.insert("facing".into(), facing.into());
                    block
                        .properties
                        .insert("honey_level".into(), honey.to_string());
                    assert_eq!(
                        same_light_behavior(&block, &state("stone", None)),
                        Some(true)
                    );
                    block.properties.insert("honey_level".into(), "06".into());
                    assert!(light_properties(&block).is_none());
                }
            }
            let mut invalid = state(name, None);
            invalid.properties.insert("facing".into(), "up".into());
            invalid.properties.insert("honey_level".into(), "0".into());
            assert!(light_properties(&invalid).is_none());
            invalid.properties.remove("facing");
            assert!(light_properties(&invalid).is_none());
        }
    }

    #[test]
    fn deepslate_light_properties_require_a_valid_axis() {
        for axis in ["x", "y", "z"] {
            let block = BlockState {
                name: "minecraft:deepslate".into(),
                properties: BTreeMap::from([("axis".into(), axis.into())]),
            };
            assert_eq!(properties(&block), Some((15, 0)));
            assert_eq!(
                same_light_behavior(&block, &state("gravel", None)),
                Some(true)
            );
        }
        assert_eq!(properties(&state("deepslate", None)), None);
    }

    #[test]
    fn mushroom_light_requires_all_six_valid_faces() {
        let mut block = state("red_mushroom_block", None);
        assert!(light_properties(&block).is_none());
        for face in ["up", "down", "north", "south", "east", "west"] {
            block.properties.insert(face.into(), "false".into());
        }
        assert_eq!(properties(&block), Some((15, 0)));
        block.properties.insert("west".into(), "invalid".into());
        assert!(light_properties(&block).is_none());
    }

    #[test]
    fn ordinary_light_checks_only_skip_known_equivalent_states() {
        let blocks: Vec<_> = ["stone", "dirt", "sand", "gravel"]
            .into_iter()
            .map(|name| state(name, None))
            .chain(["x", "y", "z"].into_iter().map(|axis| BlockState {
                name: "minecraft:deepslate".into(),
                properties: BTreeMap::from([("axis".into(), axis.into())]),
            }))
            .collect();
        for old in &blocks {
            for new in &blocks {
                assert_eq!(skips_light_check_for_edit(old, new), Some(true));
                assert_eq!(same_light_behavior(old, new), Some(true));
            }
        }
        assert_eq!(
            skips_light_check_for_edit(&state("stone", None), &state("torch", None)),
            Some(false)
        );
        assert_eq!(
            skips_light_check_for_edit(&state("air", None), &state("soul_torch", None)),
            Some(false)
        );
        assert_eq!(
            skips_light_check_for_edit(&state("torch", None), &state("soul_torch", None)),
            Some(false)
        );
        let mut invalid_torch = state("torch", None);
        invalid_torch.properties.insert("lit".into(), "true".into());
        assert_eq!(
            skips_light_check_for_edit(&state("air", None), &invalid_torch),
            None
        );
        assert_eq!(
            skips_light_check_for_edit(&state("stone", None), &state("deepslate", None)),
            None
        );
        let air = state("air", None);
        assert_eq!(
            skips_light_check_for_edit(&air, &state("red_mushroom", None)),
            Some(true)
        );
        assert_eq!(
            skips_light_check_for_edit(&air, &state("brown_mushroom", None)),
            Some(false)
        );
        let mut invalid_mushroom = state("red_mushroom", None);
        invalid_mushroom
            .properties
            .insert("invalid".into(), "true".into());
        assert_eq!(skips_light_check_for_edit(&air, &invalid_mushroom), None);
        for color in [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "light_gray",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
        ] {
            let glass = state(&format!("{color}_stained_glass"), None);
            assert_eq!(skips_light_check_for_edit(&air, &glass), Some(true));
        }
        let mut invalid_glass = state("glass", None);
        invalid_glass
            .properties
            .insert("invalid".into(), "true".into());
        assert_eq!(skips_light_check_for_edit(&air, &invalid_glass), None);
        let mut vine = state("cave_vines_plant", None);
        vine.properties.insert("berries".into(), "false".into());
        assert_eq!(skips_light_check_for_edit(&air, &vine), Some(true));
        vine.properties.insert("berries".into(), "true".into());
        assert_eq!(skips_light_check_for_edit(&air, &vine), Some(false));
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn build_height_padding_matches_vanilla_light_engine() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BlockLightEngineOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/BlockLightEngineOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let actions = [
            (0, "torch", false),
            (31, "torch", false),
            (0, "air", false),
            (31, "air", false),
            (0, "torch", true),
            (31, "torch", false),
            (0, "air", true),
            (31, "air", false),
        ];
        let entries: Vec<_> = actions.iter().map(|(y,state,defer)| serde_json::json!({"x":15,"y":y,"z":15,"state":state,"defer":defer})).collect();
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(&input, serde_json::to_vec(&serde_json::json!({"min_y":0,"height":32,"sample_min_y":-15,"sample_height":62,"initial":[],"actions":entries})).unwrap()).unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("BlockLightEngineOracle")
            .arg(&input)
            .arg(&output));
        let expected: Vec<Vec<u8>> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(expected.len(), 6);
        let (mut world, _, _, _) = fixture();
        let air = world.intern_state(state("air", None));
        let torch = world.intern_state(state("torch", None));
        let bounds = LightBounds::new(0, 32).unwrap();
        let mut pending = Vec::new();
        let mut expected = expected.into_iter();
        for (y, name, defer) in actions {
            let p = position(15, y, 15);
            let id = if name == "torch" { torch } else { air };
            let change = light_change(
                world.block(p.x, p.y, p.z).unwrap(),
                world.state(id).unwrap(),
            )
            .unwrap();
            set(&mut world, p, id);
            pending.push((p, change));
            if defer {
                continue;
            }
            relight_changes_in_bounds(&mut world, &pending, bounds).unwrap();
            pending.clear();
            let expected = expected.next().unwrap();
            assert_eq!(expected.len(), 62 * 31 * 31);
            for y in -15..47 {
                for z in 0..31 {
                    for x in 0..31 {
                        let index = ((y + 15) * 31 * 31 + z * 31 + x) as usize;
                        assert_eq!(
                            world.light(x, y, z, false).unwrap_or(0),
                            expected[index],
                            "after {name} at {p:?}, checking {x},{y},{z}"
                        );
                    }
                }
            }
        }
        assert!(expected.next().is_none());
    }

    #[test]
    fn overlapping_deferred_source_removals_clear_each_others_old_light() {
        let (mut world, _, _, _) = fixture();
        let air = state("air", None);
        let torch = state("torch", None);
        let air_id = world.intern_state(air.clone());
        let torch_id = world.intern_state(torch.clone());
        let locations = [position(14, 15, 15), position(16, 15, 15)];
        let add = light_change(&air, &torch).unwrap();
        let remove = light_change(&torch, &air).unwrap();
        for &pos in &locations {
            set(&mut world, pos, torch_id);
            relight_block(&mut world, pos, add).unwrap();
        }
        let mut sequential = world.clone();
        let mut deferred = world;
        for &pos in &locations {
            set(&mut sequential, pos, air_id);
            relight_block(&mut sequential, pos, remove).unwrap();
            set(&mut deferred, pos, air_id);
        }
        let before = deferred.clone();
        relight_changes(&mut deferred, &locations.map(|pos| (pos, remove))).unwrap();
        for y in 0..32 {
            for z in 0..32 {
                for x in 0..32 {
                    assert_eq!(
                        light(&deferred, position(x, y, z)),
                        light(&sequential, position(x, y, z)),
                        "{x},{y},{z}"
                    );
                }
            }
        }
        assert_eq!(light(&deferred, locations[0]), 0);
        assert!(light(&before, locations[0]) > 0);
    }

    #[test]
    fn overlapping_relight_leaves_every_chunk_untouched_when_data_is_unknown() {
        let (mut world, _, _, _) = fixture();
        let unknown = world.intern_state(state("unknown_block", None));
        set(&mut world, position(15, 15, 16), unknown);
        let before = world.clone();
        let changes = [
            (position(14, 15, 15), LightChange::unknown()),
            (position(16, 15, 15), LightChange::unknown()),
        ];
        assert!(relight_changes(&mut world, &changes).is_none());
        for (key, chunk) in &world.chunks {
            assert!(Arc::ptr_eq(chunk, &before.chunks[key]));
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn overlapping_batches_match_vanilla_light_engine() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BlockLightEngineOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/BlockLightEngineOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let actions = [
            (15, "air", true),
            (16, "air", false),
            (15, "torch", true),
            (16, "torch", false),
            (15, "slab_bottom", true),
            (16, "slab_top", false),
            (15, "torch", true),
            (16, "snow_7", false),
        ];
        let initial = [15, 16].map(|x| serde_json::json!({"x":x,"y":15,"z":15,"state":"torch"}));
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        let entries: Vec<_> = actions.iter().map(|(x,state,defer)| serde_json::json!({"x":x,"y":15,"z":15,"state":state,"defer":defer})).collect();
        std::fs::write(
            &input,
            serde_json::to_vec(&serde_json::json!({"initial":initial,"actions":entries})).unwrap(),
        )
        .unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("BlockLightEngineOracle")
            .arg(&input)
            .arg(&output));
        let expected: Vec<Vec<u8>> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(expected.len(), 4);
        let (mut world, _, _, _) = fixture();
        let air = world.intern_state(state("air", None));
        let torch = world.intern_state(state("torch", None));
        let slab = |kind: &str| BlockState {
            name: "minecraft:stone_slab".into(),
            properties: [
                ("type".into(), kind.into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        };
        let bottom = world.intern_state(slab("bottom"));
        let top = world.intern_state(slab("top"));
        let snow = world.intern_state(BlockState {
            name: "minecraft:snow".into(),
            properties: [("layers".into(), "7".into())].into(),
        });
        let id = |name: &str| match name {
            "air" => air,
            "torch" => torch,
            "slab_bottom" => bottom,
            "slab_top" => top,
            "snow_7" => snow,
            _ => unreachable!(),
        };
        for x in [15, 16] {
            let p = position(x, 15, 15);
            let change =
                light_change(world.state(air).unwrap(), world.state(torch).unwrap()).unwrap();
            set(&mut world, p, torch);
            relight_block(&mut world, p, change).unwrap();
        }
        let mut pending = Vec::new();
        let mut expected = expected.into_iter();
        for (x, name, defer) in actions {
            let p = position(x, 15, 15);
            let change = light_change(
                world.block(p.x, p.y, p.z).unwrap(),
                world.state(id(name)).unwrap(),
            )
            .unwrap();
            set(&mut world, p, id(name));
            pending.push((p, change));
            if defer {
                continue;
            }
            relight_changes(&mut world, &pending).unwrap();
            pending.clear();
            let expected = expected.next().unwrap();
            for y in 0..31 {
                for z in 0..31 {
                    for x in 0..31 {
                        let index = (y * 31 * 31 + z * 31 + x) as usize;
                        assert_eq!(
                            light(&world, position(x, y, z)),
                            expected[index],
                            "after {name} at {p:?}, checking {x},{y},{z}"
                        );
                    }
                }
            }
        }
        assert!(expected.next().is_none());
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn all_extended_light_states_match_vanilla() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BlockLightStatesOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/BlockLightStatesOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let names = [
            "fire",
            "soul_fire",
            "weeping_vines",
            "weeping_vines_plant",
            "twisting_vines",
            "twisting_vines_plant",
            "crimson_fungus",
            "warped_fungus",
            "crimson_roots",
            "warped_roots",
            "nether_sprouts",
            "crimson_nylium",
            "warped_nylium",
            "nether_wart_block",
            "warped_wart_block",
            "bee_nest",
            "beehive",
            "red_mushroom_block",
            "brown_mushroom_block",
            "mushroom_stem",
            "moss_carpet",
            "white_carpet",
            "orange_carpet",
            "magenta_carpet",
            "light_blue_carpet",
            "yellow_carpet",
            "lime_carpet",
            "pink_carpet",
            "gray_carpet",
            "light_gray_carpet",
            "cyan_carpet",
            "purple_carpet",
            "blue_carpet",
            "brown_carpet",
            "green_carpet",
            "red_carpet",
            "black_carpet",
            "glow_lichen",
            "kelp",
            "kelp_plant",
            "spawner",
            "amethyst_block",
            "budding_amethyst",
            "smooth_basalt",
            "small_amethyst_bud",
            "medium_amethyst_bud",
            "large_amethyst_bud",
            "amethyst_cluster",
            "firefly_bush",
            "bush",
            "short_dry_grass",
            "tall_dry_grass",
            "tall_grass",
            "large_fern",
            "sunflower",
            "rose_bush",
            "peony",
            "lilac",
            "dirt_path",
            "farmland",
            "snow",
            "dandelion",
            "poppy",
            "blue_orchid",
            "allium",
            "azure_bluet",
            "red_tulip",
            "orange_tulip",
            "white_tulip",
            "pink_tulip",
            "oxeye_daisy",
            "cornflower",
            "lily_of_the_valley",
            "wither_rose",
            "torchflower",
            "closed_eyeblossom",
            "open_eyeblossom",
            "dead_bush",
            "brown_mushroom",
            "red_mushroom",
            "oak_sapling",
            "spruce_sapling",
            "birch_sapling",
            "jungle_sapling",
            "acacia_sapling",
            "dark_oak_sapling",
            "cherry_sapling",
            "pale_oak_sapling",
            "azalea",
            "flowering_azalea",
            "wheat",
            "carrots",
            "potatoes",
            "beetroots",
            "sugar_cane",
            "cactus",
            "spruce_leaves",
            "birch_leaves",
            "jungle_leaves",
            "acacia_leaves",
            "dark_oak_leaves",
            "mangrove_leaves",
            "cherry_leaves",
            "pale_oak_leaves",
            "red_poplar_leaves",
            "orange_poplar_leaves",
            "yellow_poplar_leaves",
            "azalea_leaves",
            "flowering_azalea_leaves",
            "cobbled_deepslate",
            "stone_bricks",
            "mossy_stone_bricks",
            "cracked_stone_bricks",
            "chiseled_stone_bricks",
            "gold_block",
            "polished_blackstone",
            "polished_blackstone_bricks",
            "cracked_polished_blackstone_bricks",
            "chiseled_polished_blackstone",
            "crying_obsidian",
            "cobblestone",
            "coarse_dirt",
            "rooted_dirt",
            "podzol",
            "mycelium",
            "mossy_cobblestone",
            "tuff_bricks",
            "polished_tuff",
            "chiseled_tuff",
            "chiseled_tuff_bricks",
            "polished_andesite",
            "polished_granite",
            "polished_diorite",
            "end_stone",
            "crafting_table",
            "sandstone",
            "red_sandstone",
            "nether_bricks",
            "quartz_block",
            "ice",
            "frosted_ice",
            "packed_ice",
            "blue_ice",
            "hay_block",
            "melon",
            "pumpkin",
            "jack_o_lantern",
            "bamboo_mosaic",
            "mangrove_roots",
            "muddy_mangrove_roots",
            "soul_sand",
            "soul_soil",
            "smooth_stone",
            "torch",
            "wall_torch",
            "soul_torch",
            "soul_wall_torch",
            "redstone_torch",
            "redstone_wall_torch",
            "redstone_lamp",
            "vault",
            "decorated_pot",
            "barrel",
            "hopper",
            "trial_spawner",
            "copper_bulb",
            "exposed_copper_bulb",
            "weathered_copper_bulb",
            "oxidized_copper_bulb",
            "waxed_copper_bulb",
            "waxed_exposed_copper_bulb",
            "waxed_weathered_copper_bulb",
            "waxed_oxidized_copper_bulb",
            "redstone_block",
            "lever",
            "stone_button",
            "polished_blackstone_button",
            "oak_button",
            "spruce_button",
            "birch_button",
            "jungle_button",
            "acacia_button",
            "dark_oak_button",
            "pale_oak_button",
            "mangrove_button",
            "cherry_button",
            "bamboo_button",
            "crimson_button",
            "warped_button",
            "poplar_button",
            "stone_pressure_plate",
            "polished_blackstone_pressure_plate",
            "oak_pressure_plate",
            "spruce_pressure_plate",
            "birch_pressure_plate",
            "jungle_pressure_plate",
            "acacia_pressure_plate",
            "dark_oak_pressure_plate",
            "pale_oak_pressure_plate",
            "mangrove_pressure_plate",
            "cherry_pressure_plate",
            "bamboo_pressure_plate",
            "crimson_pressure_plate",
            "warped_pressure_plate",
            "poplar_pressure_plate",
            "light_weighted_pressure_plate",
            "heavy_weighted_pressure_plate",
            "tripwire",
            "tripwire_hook",
            "lantern",
            "soul_lantern",
            "glowstone",
            "sea_lantern",
            "shroomlight",
            "glass",
            "tinted_glass",
            "glass_pane",
            "water",
            "lava",
            "gravel",
            "sand",
            "suspicious_sand",
            "suspicious_gravel",
            "red_sand",
            "bedrock",
            "obsidian",
            "netherrack",
            "basalt",
            "blackstone",
            "nether_quartz_ore",
            "nether_gold_ore",
            "ancient_debris",
            "magma_block",
            "grass_block",
            "moss_block",
            "clay",
            "mud",
            "calcite",
            "dripstone_block",
            "pointed_dripstone",
            "cinnabar",
            "sulfur",
            "sulfur_spike",
            "potent_sulfur",
            "short_grass",
            "fern",
            "vine",
            "cobweb",
            "rail",
            "oak_log",
            "oak_planks",
            "oak_leaves",
        ];
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        let mut requested = names
            .iter()
            .map(|n| format!("minecraft:{n}"))
            .collect::<Vec<_>>();
        requested.extend(native_core::wood::Wood::all().map(|wood| wood.id().to_owned()));
        for prefix in [
            "",
            "exposed_",
            "weathered_",
            "oxidized_",
            "waxed_",
            "waxed_exposed_",
            "waxed_weathered_",
            "waxed_oxidized_",
        ] {
            requested.push(format!(
                "minecraft:{prefix}{}",
                if matches!(prefix, "" | "waxed_") {
                    "copper_block"
                } else {
                    "copper"
                }
            ));
            requested.push(format!("minecraft:{prefix}cut_copper"));
            requested.push(format!("minecraft:{prefix}chiseled_copper"));
            requested.push(format!("minecraft:{prefix}copper_grate"));
        }
        requested.extend(
            native_core::wood::Planks::ALL
                .into_iter()
                .map(|planks| planks.id().to_owned()),
        );
        requested.push("@vanilla_slabs_stairs".into());
        requested.push("@flower_pots".into());
        requested.push("@concrete".into());
        std::fs::write(&input, serde_json::to_vec(&requested).unwrap()).unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("BlockLightStatesOracle")
            .arg(&input)
            .arg(&output));
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert!(rows.len() > 8_000);
        let shaped_names: BTreeSet<_> = rows
            .iter()
            .filter_map(|row| {
                let name = row["name"].as_str()?;
                (name.ends_with("_slab") || name.ends_with("_stairs")).then_some(name)
            })
            .collect();
        assert_eq!(shaped_names.len(), 198);
        let mut pots_checked = 0;
        let mut concrete_checked = 0;
        let mut brushable_checked = 0;
        let mut leaf_states = Vec::new();
        for row in rows {
            let s = BlockState {
                name: row["name"].as_str().unwrap().into(),
                properties: row["properties"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.as_str().unwrap().into()))
                    .collect(),
            };
            let (opacity, emission) =
                properties(&s).unwrap_or_else(|| panic!("unsupported vanilla state {s:?}"));
            concrete_checked += usize::from(crate::collision::full_concrete(&s));
            assert_eq!(row["opacity"], opacity, "{s:?}");
            assert_eq!(row["emission"], emission, "{s:?}");
            if native_core::leaf::LeafKind::from_id(&s.name).is_some() {
                leaf_states.push(s.clone());
            }
            if row["flower_pot"] == true {
                assert!(
                    crate::collision::flower_pot(&s),
                    "unsupported flower pot {s:?}"
                );
                assert_eq!(row["entity"], false, "{s:?}");
                assert_eq!(row["postprocess"], false, "{s:?}");
                pots_checked += 1;
            }
            if s.name == "minecraft:hopper" {
                let collision = crate::collision::block_shape(&s).unwrap();
                let outline = crate::collision::block_outline(&s).unwrap();
                for (key, actual) in [
                    ("hopper_collision", &collision),
                    ("hopper_outline", &outline),
                ] {
                    let expected = row[key].as_array().unwrap();
                    for x in 0..16 {
                        for y in 0..16 {
                            for z in 0..16 {
                                let point = glam::Vec3::new(
                                    (x as f32 + 0.5) / 16.0,
                                    (y as f32 + 0.5) / 16.0,
                                    (z as f32 + 0.5) / 16.0,
                                );
                                let native = actual
                                    .iter()
                                    .any(|b| point.cmpge(b.min).all() && point.cmplt(b.max).all());
                                let java = expected.iter().any(|b| {
                                    let b = b.as_array().unwrap();
                                    (0..3).all(|axis| {
                                        point[axis] >= b[axis].as_f64().unwrap() as f32
                                            && point[axis] < b[axis + 3].as_f64().unwrap() as f32
                                    })
                                });
                                assert_eq!(native, java, "{key} {s:?} at {point:?}");
                            }
                        }
                    }
                }
                for (index, direction) in [
                    glam::IVec3::NEG_Y,
                    glam::IVec3::Y,
                    glam::IVec3::NEG_Z,
                    glam::IVec3::Z,
                    glam::IVec3::NEG_X,
                    glam::IVec3::X,
                ]
                .into_iter()
                .enumerate()
                {
                    assert_eq!(
                        row["sturdy"][index].as_bool(),
                        crate::collision::button_support_face(&s, direction),
                        "{s:?}"
                    );
                }
            }
            if matches!(s.name.as_str(), "minecraft:water" | "minecraft:lava") {
                assert_eq!(row["postprocess"], false, "{s:?}");
            }
            if s.name == "minecraft:frosted_ice"
                || s.name.ends_with("copper_bulb")
                || crate::collision::full_copper(&s)
                || crate::collision::copper_grate_waterlogged(&s).is_some()
                || crate::collision::full_tuff(&s)
                || crate::collision::vault_state(&s).is_some()
                || crate::collision::flower_pot(&s)
                || crate::collision::decorated_pot_waterlogged(&s).is_some()
                || crate::collision::barrel_state(&s)
                || crate::collision::trial_spawner_state(&s).is_some()
                || crate::collision::full_concrete(&s)
                || crate::collision::brushable_state(&s)
            {
                if s.name == "minecraft:frosted_ice" {
                    assert_eq!(row["friction"].as_f64().unwrap() as f32, 0.98_f32);
                }
                if crate::collision::brushable_state(&s) {
                    assert_eq!(row["friction"].as_f64().unwrap() as f32, 0.6_f32);
                    brushable_checked += 1;
                }
                let shape = crate::collision::block_shape(&s).unwrap();
                assert_eq!(shape.len(), 1);
                assert_eq!(
                    row["collision"],
                    serde_json::json!([shape[0].min.to_array(), shape[0].max.to_array()])
                );
                assert_eq!(row["outline"], row["collision"]);
                assert_eq!(crate::collision::block_outline(&s), Some(shape));
                for (index, direction) in [
                    glam::IVec3::NEG_Y,
                    glam::IVec3::Y,
                    glam::IVec3::NEG_Z,
                    glam::IVec3::Z,
                    glam::IVec3::NEG_X,
                    glam::IVec3::X,
                ]
                .into_iter()
                .enumerate()
                {
                    assert_eq!(
                        row["sturdy"][index].as_bool(),
                        crate::collision::button_support_face(&s, direction)
                    );
                }
            }
            let shaped = (shape_family(&s.name)
                && s.properties.get("type").is_none_or(|v| v != "double"))
                || matches!(
                    s.name.as_str(),
                    "minecraft:dirt_path" | "minecraft:farmland" | "minecraft:snow"
                );
            assert_eq!(row["shaped"], shaped, "{s:?}");
            if matches!(
                s.name.as_str(),
                "minecraft:brown_mushroom" | "minecraft:red_mushroom"
            ) {
                assert_eq!(
                    row["diff_air"].as_bool(),
                    skips_light_check_for_edit(&state("air", None), &s).map(|skip| !skip),
                    "{s:?}"
                );
            }
            if s.name == "minecraft:redstone_lamp" {
                for (key, original) in [
                    ("diff_air", state("air", None)),
                    ("diff_stone", state("stone", None)),
                    ("diff_unlit_lamp", state("redstone_lamp", Some(false))),
                    ("diff_lit_lamp", state("redstone_lamp", Some(true))),
                ] {
                    assert_eq!(
                        row[key].as_bool(),
                        skips_light_check_for_edit(&original, &s).map(|skip| !skip),
                        "{key} {s:?}"
                    );
                }
            }
            assert_eq!(
                row["faces"],
                serde_json::json!(face_masks(&s).unwrap()),
                "{s:?}"
            );
        }
        assert_eq!(pots_checked, 40);
        assert_eq!(concrete_checked, 16);
        assert_eq!(brushable_checked, 8);
        assert_eq!(leaf_states.len(), 14 * 28);
        for before in &leaf_states {
            for after in &leaf_states {
                assert_eq!(skips_light_check_for_edit(before, after), Some(true));
            }
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn propagation_matches_vanilla_light_engine() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BlockLightEngineOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/BlockLightEngineOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let initial = [
            (15, 15, 15, "unlit"),
            (20, 15, 15, "unlit"),
            (15, 16, 15, "stone"),
            (16, 16, 15, "stone"),
            (16, 15, 16, "stone"),
            (16, 15, 15, "torch"),
            (15, 15, 16, "water"),
            (14, 15, 15, "wet_pane"),
            (13, 15, 15, "slab_bottom"),
            (13, 15, 16, "slab_top"),
            (13, 15, 14, "stair_bottom"),
            (12, 15, 15, "snow_1"),
            (12, 15, 14, "dirt_path"),
            (12, 15, 16, "spruce_log"),
            (12, 15, 17, "birch_leaves"),
            (13, 15, 17, "ice"),
            (14, 15, 17, "podzol"),
        ];
        let actions = [
            (20, 15, 15, "lit"),
            (15, 15, 15, "lit"),
            (15, 15, 15, "unlit"),
            (15, 15, 15, "lit"),
            (15, 15, 15, "air"),
            (15, 15, 15, "slab_bottom"),
            (15, 15, 15, "slab_top"),
            (15, 15, 15, "stair_bottom"),
            (15, 15, 15, "stair_top"),
            (15, 15, 15, "snow_1"),
            (15, 15, 15, "snow_7"),
            (15, 15, 15, "snow_8"),
            (15, 15, 15, "farmland"),
            (15, 15, 15, "dirt_path"),
            (15, 15, 15, "air"),
            (15, 15, 15, "torch"),
            (15, 15, 15, "air"),
            (15, 15, 15, "stone"),
            (15, 15, 15, "air"),
            (15, 15, 15, "water"),
            (15, 15, 15, "wet_pane"),
            (15, 15, 15, "air"),
            (15, 15, 15, "spruce_log"),
            (15, 15, 15, "birch_leaves"),
            (15, 15, 15, "ice"),
            (15, 15, 15, "podzol"),
            (15, 15, 15, "air"),
            (15, 30, 15, "brown_mushroom"),
            (15, 30, 15, "air"),
            (15, 15, 15, "lichen_empty"),
            (15, 15, 15, "lichen_north"),
            (15, 15, 15, "lichen_wet"),
            (15, 15, 15, "cluster_wet"),
            (15, 15, 15, "small_bud"),
            (15, 15, 15, "firefly_bush"),
            (15, 15, 15, "air"),
        ];
        let json = |items: &[(i32, i32, i32, &str)]| {
            items
                .iter()
                .map(|(x, y, z, state)| serde_json::json!({"x":x,"y":y,"z":z,"state":state}))
                .collect::<Vec<_>>()
        };
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(
            &input,
            serde_json::to_vec(
                &serde_json::json!({"initial":json(&initial),"actions":json(&actions)}),
            )
            .unwrap(),
        )
        .unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("BlockLightEngineOracle")
            .arg(&input)
            .arg(&output));
        let expected: Vec<Vec<u8>> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        let (mut world, unlit, lit, stone) = fixture();
        for chunk in world.chunks.values_mut() {
            for section in Arc::make_mut(chunk).sections.values_mut() {
                Arc::make_mut(section).block_light = None;
            }
        }
        let air = world.intern_state(state("air", None));
        let torch = world.intern_state(state("torch", None));
        let slab_bottom = world.intern_state(BlockState {
            name: "minecraft:stone_slab".into(),
            properties: [
                ("type".into(), "bottom".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        });
        let slab_top = world.intern_state(BlockState {
            name: "minecraft:stone_slab".into(),
            properties: [
                ("type".into(), "top".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        });
        let stairs = |facing: &str, half: &str, shape: &str| BlockState {
            name: "minecraft:oak_stairs".into(),
            properties: [
                ("facing".into(), facing.into()),
                ("half".into(), half.into()),
                ("shape".into(), shape.into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        };
        let stair_bottom = world.intern_state(stairs("north", "bottom", "straight"));
        let stair_top = world.intern_state(stairs("east", "top", "inner_left"));
        let snow = |layers: &str| BlockState {
            name: "minecraft:snow".into(),
            properties: [("layers".into(), layers.into())].into(),
        };
        let snow_1 = world.intern_state(snow("1"));
        let snow_7 = world.intern_state(snow("7"));
        let snow_8 = world.intern_state(snow("8"));
        let farmland = world.intern_state(BlockState {
            name: "minecraft:farmland".into(),
            properties: [("moisture".into(), "0".into())].into(),
        });
        let dirt_path = world.intern_state(state("dirt_path", None));
        let brown_mushroom = world.intern_state(state("brown_mushroom", None));
        let mut lichen = BlockState {
            name: "minecraft:glow_lichen".into(),
            properties: [
                "down",
                "up",
                "north",
                "south",
                "west",
                "east",
                "waterlogged",
            ]
            .into_iter()
            .map(|k| (k.into(), "false".into()))
            .collect(),
        };
        let lichen_empty = world.intern_state(lichen.clone());
        lichen.properties.insert("north".into(), "true".into());
        let lichen_north = world.intern_state(lichen.clone());
        lichen
            .properties
            .insert("waterlogged".into(), "true".into());
        let lichen_wet = world.intern_state(lichen);
        let small_bud = world.intern_state(BlockState {
            name: "minecraft:small_amethyst_bud".into(),
            properties: [
                ("facing".into(), "up".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        });
        let cluster_wet = world.intern_state(BlockState {
            name: "minecraft:amethyst_cluster".into(),
            properties: [
                ("facing".into(), "up".into()),
                ("waterlogged".into(), "true".into()),
            ]
            .into(),
        });
        let firefly_bush = world.intern_state(state("firefly_bush", None));
        let spruce_log = world.intern_state(BlockState {
            name: "minecraft:spruce_log".into(),
            properties: [("axis".into(), "x".into())].into(),
        });
        let birch_leaves = world.intern_state(BlockState {
            name: "minecraft:birch_leaves".into(),
            properties: [
                ("distance".into(), "3".into()),
                ("persistent".into(), "true".into()),
                ("waterlogged".into(), "false".into()),
            ]
            .into(),
        });
        let ice = world.intern_state(state("ice", None));
        let podzol = world.intern_state(BlockState {
            name: "minecraft:podzol".into(),
            properties: [("snowy".into(), "true".into())].into(),
        });
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: [("level".into(), "0".into())].into(),
        });
        let wet_pane = world.intern_state(BlockState {
            name: "minecraft:glass_pane".into(),
            properties: [
                ("north".into(), "false".into()),
                ("south".into(), "false".into()),
                ("east".into(), "false".into()),
                ("west".into(), "false".into()),
                ("waterlogged".into(), "true".into()),
            ]
            .into(),
        });
        let id = |name: &str| match name {
            "air" => air,
            "stone" => stone,
            "unlit" => unlit,
            "lit" => lit,
            "torch" => torch,
            "water" => water,
            "wet_pane" => wet_pane,
            "slab_bottom" => slab_bottom,
            "slab_top" => slab_top,
            "stair_bottom" => stair_bottom,
            "stair_top" => stair_top,
            "snow_1" => snow_1,
            "snow_7" => snow_7,
            "snow_8" => snow_8,
            "farmland" => farmland,
            "dirt_path" => dirt_path,
            "spruce_log" => spruce_log,
            "birch_leaves" => birch_leaves,
            "ice" => ice,
            "podzol" => podzol,
            "brown_mushroom" => brown_mushroom,
            "lichen_empty" => lichen_empty,
            "lichen_north" => lichen_north,
            "lichen_wet" => lichen_wet,
            "small_bud" => small_bud,
            "cluster_wet" => cluster_wet,
            "firefly_bush" => firefly_bush,
            _ => unreachable!(),
        };
        for (x, y, z, name) in initial {
            set(&mut world, position(x, y, z), id(name));
        }
        relight_block(
            &mut world,
            position(15, 15, 15),
            LightChange {
                radius: 14,
                allow_dark_skip: false,
            },
        )
        .unwrap();
        assert_eq!(expected.len(), actions.len());
        for ((x, y, z, name), expected) in actions.into_iter().zip(expected) {
            let p = position(x, y, z);
            let old = world.block(p.x, p.y, p.z).unwrap().clone();
            set(&mut world, p, id(name));
            if let Some(change) = light_change(&old, world.block(p.x, p.y, p.z).unwrap()) {
                relight_block(&mut world, p, change).unwrap();
            }
            assert_eq!(expected.len(), 31 * 31 * 31);
            for y in 0..31 {
                for z in 0..31 {
                    for x in 0..31 {
                        let index = (y * 31 * 31 + z * 31 + x) as usize;
                        assert_eq!(
                            light(&world, position(x, y, z)),
                            expected[index],
                            "after {name} at {p:?}, checking {x},{y},{z}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn supported_properties_match_vanilla() {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join(".minecraft")
            });
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("BlockLightPropertiesOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/BlockLightPropertiesOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-classpath")
            .arg(&cp)
            .arg(&source));
        let mut states = Vec::new();
        for name in [
            "air",
            "cave_air",
            "void_air",
            "spore_blossom",
            "cauldron",
            "potted_red_mushroom",
            "stone",
            "mossy_stone_bricks",
            "cracked_stone_bricks",
            "chiseled_stone_bricks",
            "gold_block",
            "polished_blackstone",
            "polished_blackstone_bricks",
            "cracked_polished_blackstone_bricks",
            "chiseled_polished_blackstone",
            "crying_obsidian",
            "dirt",
            "sand",
            "gravel",
            "granite",
            "diorite",
            "andesite",
            "tuff",
            "coal_ore",
            "deepslate_coal_ore",
            "iron_ore",
            "deepslate_iron_ore",
            "copper_ore",
            "deepslate_copper_ore",
            "raw_iron_block",
            "raw_copper_block",
            "gold_ore",
            "deepslate_gold_ore",
            "diamond_ore",
            "deepslate_diamond_ore",
            "lapis_ore",
            "deepslate_lapis_ore",
            "emerald_ore",
            "deepslate_emerald_ore",
            "lodestone",
            "snow_block",
        ] {
            states.push(state(name, None));
        }
        for axis in ["x", "y", "z"] {
            states.push(BlockState {
                name: "minecraft:deepslate".into(),
                properties: BTreeMap::from([("axis".into(), axis.into())]),
            });
        }
        for name in ["redstone_ore", "deepslate_redstone_ore", "redstone_lamp"] {
            for lit in [false, true] {
                states.push(state(name, Some(lit)));
            }
        }
        for name in ["cave_vines", "cave_vines_plant"] {
            for berries in [false, true] {
                let ages: &[u8] = if name == "cave_vines" {
                    &[0, 23, 25]
                } else {
                    &[0]
                };
                for &age in ages {
                    let mut properties = BTreeMap::from([("berries".into(), berries.to_string())]);
                    if name == "cave_vines" {
                        properties.insert("age".into(), age.to_string());
                    }
                    states.push(BlockState {
                        name: format!("minecraft:{name}"),
                        properties,
                    });
                }
            }
        }
        for name in ["chest", "trapped_chest"] {
            for facing in ["north", "south", "west", "east"] {
                for kind in ["single", "left", "right"] {
                    for waterlogged in ["false", "true"] {
                        states.push(BlockState {
                            name: format!("minecraft:{name}"),
                            properties: [
                                ("facing", facing),
                                ("type", kind),
                                ("waterlogged", waterlogged),
                            ]
                            .into_iter()
                            .map(|(key, value)| (key.into(), value.into()))
                            .collect(),
                        });
                    }
                }
            }
        }
        for name in [
            "oak_fence",
            "spruce_fence",
            "birch_fence",
            "jungle_fence",
            "acacia_fence",
            "dark_oak_fence",
            "mangrove_fence",
            "cherry_fence",
            "pale_oak_fence",
            "bamboo_fence",
            "crimson_fence",
            "warped_fence",
            "poplar_fence",
            "nether_brick_fence",
        ] {
            for bits in 0..32 {
                states.push(BlockState {
                    name: format!("minecraft:{name}"),
                    properties: ["north", "east", "south", "west", "waterlogged"]
                        .into_iter()
                        .enumerate()
                        .map(|(i, key)| (key.into(), (bits & (1 << i) != 0).to_string()))
                        .collect(),
                });
            }
        }
        for name in ["small_dripleaf", "big_dripleaf", "big_dripleaf_stem"] {
            for facing in ["north", "south", "west", "east"] {
                for waterlogged in ["false", "true"] {
                    let variants: &[&str] = match name {
                        "small_dripleaf" => &["lower", "upper"],
                        "big_dripleaf" => &["none", "unstable", "partial", "full"],
                        _ => &[""],
                    };
                    for variant in variants {
                        let mut properties = BTreeMap::from([
                            ("facing".into(), facing.into()),
                            ("waterlogged".into(), waterlogged.into()),
                        ]);
                        if name == "small_dripleaf" {
                            properties.insert("half".into(), (*variant).into());
                        } else if name == "big_dripleaf" {
                            properties.insert("tilt".into(), (*variant).into());
                        }
                        states.push(BlockState {
                            name: format!("minecraft:{name}"),
                            properties,
                        });
                    }
                }
            }
        }
        for facing in ["north", "south", "west", "east"] {
            for amount in 1..=4 {
                states.push(BlockState {
                    name: "minecraft:leaf_litter".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), facing.into()),
                        ("segment_amount".into(), amount.to_string()),
                    ]),
                });
            }
        }
        states.push(BlockState {
            name: "minecraft:seagrass".into(),
            properties: BTreeMap::new(),
        });
        for half in ["lower", "upper"] {
            states.push(BlockState {
                name: "minecraft:tall_seagrass".into(),
                properties: BTreeMap::from([("half".into(), half.into())]),
            });
        }
        let cases: Vec<_> = states
            .iter()
            .map(|s| {
                let mut row = serde_json::json!({"name": s.name});
                if let Some(axis) = s.properties.get("axis") {
                    row["axis"] = serde_json::json!(axis);
                }
                if let Some(lit) = s.properties.get("lit") {
                    row["lit"] = serde_json::json!(lit == "true");
                }
                if let Some(berries) = s.properties.get("berries") {
                    row["berries"] = serde_json::json!(berries == "true");
                }
                if let Some(age) = s.properties.get("age") {
                    row["age"] = serde_json::json!(age.parse::<u8>().unwrap());
                }
                if let Some(facing) = s.properties.get("facing") {
                    row["facing"] = serde_json::json!(facing);
                    if let Some(kind) = s.properties.get("type") {
                        row["type"] = serde_json::json!(kind);
                    }
                    if let Some(waterlogged) = s.properties.get("waterlogged") {
                        row["waterlogged"] = serde_json::json!(waterlogged == "true");
                    }
                }
                if let Some(waterlogged) = s.properties.get("waterlogged") {
                    row["waterlogged"] = serde_json::json!(waterlogged == "true");
                }
                for side in ["north", "east", "south", "west"] {
                    if let Some(value) = s.properties.get(side) {
                        row[side] = serde_json::json!(value == "true");
                    }
                }
                if let Some(amount) = s.properties.get("segment_amount") {
                    row["segment_amount"] = serde_json::json!(amount.parse::<u8>().unwrap());
                }
                if let Some(half) = s.properties.get("half") {
                    row["half"] = serde_json::json!(half);
                }
                if let Some(tilt) = s.properties.get("tilt") {
                    row["tilt"] = serde_json::json!(tilt);
                }
                row
            })
            .collect();
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("BlockLightPropertiesOracle")
            .arg(&input)
            .arg(&output));
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), states.len());
        for (s, row) in states.iter().zip(rows) {
            let (opacity, emission) = properties(s).unwrap();
            assert_eq!(
                row,
                serde_json::json!([opacity, emission, false, opacity != 15 || emission != 0]),
                "{s:?}"
            );
        }
    }
}
