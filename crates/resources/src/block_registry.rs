//! Read verified stateless block registrations and optional local block reports.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use crate::{Manifest, TARGET_VERSION, open_verified_client, packs::ResourceId};

pub type DefaultProperties = BTreeMap<String, BTreeMap<String, String>>;

/// Resolved built-in block classes whose state definitions are implemented.
#[derive(Clone)]
pub struct GeneratedBlockRegistry {
    states: BTreeMap<String, StateSchema>,
    block_entities: BTreeMap<String, Option<bool>>,
}

#[derive(Clone, Copy, Debug)]
enum StateSchema {
    Stateless,
    Snowy,
    SnowLayers,
    Dusted,
    Lit,
    CopperBulb,
    Vault,
    DecoratedPot,
    Barrel,
    Hopper,
    Button,
    Dispenser,
    PressurePlate,
    WeightedPressurePlate,
    TripWire,
    TripWireHook,
    TrialSpawner,
    PotentSulfur,
    SulfurSpike,
    Liquid,
    BubbleColumn,
    Axis,
    DoublePlant,
    BerryBush,
    ChorusPlant,
    Age5,
    Fire,
    Age7,
    Farmland,
    Age15,
    Age25,
    Sapling,
    Leaves,
    AmethystCluster,
    Multiface,
    HugeMushroom,
    LeafLitter,
    CaveVinesBody,
    CaveVinesHead,
    SmallDripleaf,
    BigDripleaf,
    BigDripleafStem,
    HangingRoots,
    Vine,
    Beehive,
    Chest,
    Jigsaw,
    Waterlogged,
    Lantern,
    Candle,
    Ladder,
    Bed,
    Rail,
    PoweredRail,
    WaterloggedAxis,
    Fence,
    Wall,
    FenceGate,
    Door,
    Trapdoor,
    Slab,
    Stairs,
    HorizontalFacing,
}

impl StateSchema {
    fn default_properties(self) -> BTreeMap<String, String> {
        let value = match self {
            Self::Stateless => return BTreeMap::new(),
            Self::CopperBulb => {
                return BTreeMap::from([
                    ("lit".into(), "false".into()),
                    ("powered".into(), "false".into()),
                ]);
            }
            Self::Vault => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("ominous".into(), "false".into()),
                    ("vault_state".into(), "inactive".into()),
                ]);
            }
            Self::DecoratedPot => {
                return BTreeMap::from([
                    ("cracked".into(), "false".into()),
                    ("facing".into(), "north".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Barrel => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("open".into(), "false".into()),
                ]);
            }
            Self::Hopper => {
                return BTreeMap::from([
                    ("facing".into(), "down".into()),
                    ("enabled".into(), "true".into()),
                ]);
            }
            Self::Button => {
                return BTreeMap::from([
                    ("face".into(), "wall".into()),
                    ("facing".into(), "north".into()),
                    ("powered".into(), "false".into()),
                ]);
            }
            Self::Dispenser => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("triggered".into(), "false".into()),
                ]);
            }
            Self::PressurePlate => return BTreeMap::from([("powered".into(), "false".into())]),
            Self::WeightedPressurePlate => return BTreeMap::from([("power".into(), "0".into())]),
            Self::TripWire => {
                return [
                    "attached", "disarmed", "east", "north", "powered", "south", "west",
                ]
                .into_iter()
                .map(|name| (name.into(), "false".into()))
                .collect();
            }
            Self::TripWireHook => {
                return BTreeMap::from([
                    ("attached".into(), "false".into()),
                    ("facing".into(), "north".into()),
                    ("powered".into(), "false".into()),
                ]);
            }
            Self::TrialSpawner => {
                return BTreeMap::from([
                    ("ominous".into(), "false".into()),
                    ("trial_spawner_state".into(), "inactive".into()),
                ]);
            }
            Self::Beehive => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("honey_level".into(), "0".into()),
                ]);
            }
            Self::Chest => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("type".into(), "single".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Bed => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("occupied".into(), "false".into()),
                    ("part".into(), "foot".into()),
                ]);
            }
            Self::Rail => {
                return BTreeMap::from([
                    ("shape".into(), "north_south".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::PoweredRail => {
                return BTreeMap::from([
                    ("powered".into(), "false".into()),
                    ("shape".into(), "north_south".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::WaterloggedAxis => {
                return BTreeMap::from([
                    ("axis".into(), "y".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Fence => {
                return ["north", "south", "west", "east", "waterlogged"]
                    .into_iter()
                    .map(|name| (name.into(), "false".into()))
                    .collect();
            }
            Self::Wall => {
                return BTreeMap::from([
                    ("north".into(), "none".into()),
                    ("south".into(), "none".into()),
                    ("west".into(), "none".into()),
                    ("east".into(), "none".into()),
                    ("up".into(), "true".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::FenceGate => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("in_wall".into(), "false".into()),
                    ("open".into(), "false".into()),
                    ("powered".into(), "false".into()),
                ]);
            }
            Self::Door => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("half".into(), "lower".into()),
                    ("hinge".into(), "left".into()),
                    ("open".into(), "false".into()),
                    ("powered".into(), "false".into()),
                ]);
            }
            Self::Trapdoor => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("half".into(), "bottom".into()),
                    ("open".into(), "false".into()),
                    ("powered".into(), "false".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Stairs => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("half".into(), "bottom".into()),
                    ("shape".into(), "straight".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Slab => {
                return BTreeMap::from([
                    ("type".into(), "bottom".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::HorizontalFacing => return BTreeMap::from([("facing".into(), "north".into())]),
            Self::Jigsaw => return BTreeMap::from([("orientation".into(), "north_up".into())]),
            Self::Waterlogged => return BTreeMap::from([("waterlogged".into(), "false".into())]),
            Self::Lantern => {
                return BTreeMap::from([
                    ("hanging".into(), "false".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Candle => {
                return BTreeMap::from([
                    ("candles".into(), "1".into()),
                    ("lit".into(), "false".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Ladder => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::SulfurSpike => {
                return BTreeMap::from([
                    ("thickness".into(), "tip".into()),
                    ("vertical_direction".into(), "up".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Leaves => {
                return BTreeMap::from([
                    ("distance".into(), "7".into()),
                    ("persistent".into(), "false".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::AmethystCluster => {
                return BTreeMap::from([
                    ("facing".into(), "up".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::Multiface => {
                return [
                    "down",
                    "up",
                    "north",
                    "south",
                    "west",
                    "east",
                    "waterlogged",
                ]
                .into_iter()
                .map(|name| (name.into(), "false".into()))
                .collect();
            }
            Self::Vine => {
                return ["up", "north", "south", "west", "east"]
                    .into_iter()
                    .map(|name| (name.into(), "false".into()))
                    .collect();
            }
            Self::Fire => {
                let mut properties: BTreeMap<String, String> =
                    ["up", "north", "south", "west", "east"]
                        .into_iter()
                        .map(|name| (name.into(), "false".into()))
                        .collect();
                properties.insert("age".into(), "0".into());
                return properties;
            }
            Self::HugeMushroom => {
                return ["down", "up", "north", "south", "west", "east"]
                    .into_iter()
                    .map(|name| (name.into(), "true".into()))
                    .collect();
            }
            Self::ChorusPlant => {
                return ["down", "up", "north", "south", "west", "east"]
                    .into_iter()
                    .map(|name| (name.into(), "false".into()))
                    .collect();
            }
            Self::LeafLitter => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("segment_amount".into(), "1".into()),
                ]);
            }
            Self::CaveVinesBody => return BTreeMap::from([("berries".into(), "false".into())]),
            Self::CaveVinesHead => {
                return BTreeMap::from([
                    ("age".into(), "0".into()),
                    ("berries".into(), "false".into()),
                ]);
            }
            Self::SmallDripleaf => {
                return BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("half".into(), "lower".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
            }
            Self::BigDripleaf | Self::BigDripleafStem => {
                let mut properties = BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("waterlogged".into(), "false".into()),
                ]);
                if matches!(self, Self::BigDripleaf) {
                    properties.insert("tilt".into(), "none".into());
                }
                return properties;
            }
            Self::Snowy => ("snowy", "false"),
            Self::SnowLayers => ("layers", "1"),
            Self::Dusted => ("dusted", "0"),
            Self::Lit => ("lit", "false"),
            Self::PotentSulfur => ("potent_sulfur_state", "dry"),
            Self::Liquid => ("level", "0"),
            Self::BubbleColumn => ("drag", "true"),
            Self::Axis => ("axis", "y"),
            Self::HangingRoots => ("waterlogged", "false"),
            Self::DoublePlant => ("half", "lower"),
            Self::BerryBush => ("age", "0"),
            Self::Age5 | Self::Age7 | Self::Age15 | Self::Age25 => ("age", "0"),
            Self::Farmland => ("moisture", "0"),
            Self::Sapling => ("stage", "0"),
        };
        BTreeMap::from([(value.0.to_owned(), value.1.to_owned())])
    }

    fn parse_property(self, name: &str, value: &str) -> Option<String> {
        match self {
            Self::PotentSulfur
                if name == "potent_sulfur_state"
                    && matches!(value, "dry" | "wet" | "dormant" | "erupting" | "continuous") =>
            {
                Some(value.to_owned())
            }
            Self::SulfurSpike
                if (name == "thickness"
                    && matches!(value, "tip_merge" | "tip" | "frustum" | "middle" | "base"))
                    || (name == "vertical_direction" && matches!(value, "up" | "down"))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Waterlogged if name == "waterlogged" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::BubbleColumn if name == "drag" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::CopperBulb
                if matches!(name, "lit" | "powered") && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::Vault
                if (name == "facing" && matches!(value, "north" | "south" | "east" | "west"))
                    || (name == "ominous" && matches!(value, "true" | "false"))
                    || (name == "vault_state"
                        && matches!(value, "inactive" | "active" | "unlocking" | "ejecting")) =>
            {
                Some(value.to_owned())
            }
            Self::DecoratedPot
                if (name == "facing" && matches!(value, "north" | "south" | "east" | "west"))
                    || (matches!(name, "cracked" | "waterlogged")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Barrel
                if (name == "facing"
                    && matches!(value, "north" | "south" | "east" | "west" | "up" | "down"))
                    || (name == "open" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Hopper
                if (name == "facing"
                    && matches!(value, "north" | "south" | "east" | "west" | "down"))
                    || (name == "enabled" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Button
                if (name == "face" && matches!(value, "floor" | "wall" | "ceiling"))
                    || (name == "facing"
                        && matches!(value, "north" | "south" | "east" | "west"))
                    || (name == "powered" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Dispenser
                if (name == "facing"
                    && matches!(value, "north" | "south" | "east" | "west" | "up" | "down"))
                    || (name == "triggered" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::PressurePlate if name == "powered" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::WeightedPressurePlate if name == "power" => java_decimal(value)
                .filter(|power| (0..=15).contains(power))
                .map(|power| power.to_string()),
            Self::TripWire
                if matches!(
                    name,
                    "attached" | "disarmed" | "east" | "north" | "powered" | "south" | "west"
                ) && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::TripWireHook
                if (name == "facing" && matches!(value, "north" | "south" | "east" | "west"))
                    || (matches!(name, "attached" | "powered")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::TrialSpawner
                if (name == "ominous" && matches!(value, "true" | "false"))
                    || (name == "trial_spawner_state"
                        && matches!(
                            value,
                            "inactive"
                                | "waiting_for_players"
                                | "active"
                                | "waiting_for_reward_ejection"
                                | "ejecting_reward"
                                | "cooldown"
                        )) =>
            {
                Some(value.to_owned())
            }
            Self::Lantern
                if matches!(name, "hanging" | "waterlogged")
                    && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::Candle
                if (name == "candles" && matches!(value, "1" | "2" | "3" | "4"))
                    || (matches!(name, "lit" | "waterlogged")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Ladder
                if (name == "facing" && matches!(value, "north" | "south" | "east" | "west"))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Jigsaw
                if name == "orientation" && crate::jigsaw::Orientation::parse(value).is_ok() =>
            {
                Some(value.to_owned())
            }
            Self::Slab
                if (name == "type" && matches!(value, "top" | "bottom" | "double"))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::HorizontalFacing
                if name == "facing" && matches!(value, "north" | "south" | "east" | "west") =>
            {
                Some(value.to_owned())
            }
            Self::Fence
                if matches!(name, "north" | "south" | "west" | "east" | "waterlogged")
                    && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::Wall
                if (matches!(name, "north" | "south" | "west" | "east")
                    && matches!(value, "none" | "low" | "tall"))
                    || (matches!(name, "up" | "waterlogged")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::FenceGate
                if (name == "facing" && matches!(value, "north" | "south" | "west" | "east"))
                    || (matches!(name, "in_wall" | "open" | "powered")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Bed
                if (name == "facing" && matches!(value, "north" | "south" | "east" | "west"))
                    || (name == "part" && matches!(value, "head" | "foot"))
                    || (name == "occupied" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Rail | Self::PoweredRail
                if (name == "shape"
                    && (matches!(
                        value,
                        "north_south"
                            | "east_west"
                            | "ascending_east"
                            | "ascending_west"
                            | "ascending_north"
                            | "ascending_south"
                    ) || (matches!(self, Self::Rail)
                        && matches!(
                            value,
                            "south_east" | "south_west" | "north_west" | "north_east"
                        ))))
                    || (name == "waterlogged" && matches!(value, "true" | "false"))
                    || (matches!(self, Self::PoweredRail)
                        && name == "powered"
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::WaterloggedAxis
                if (name == "axis" && matches!(value, "x" | "y" | "z"))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Door
                if (name == "facing" && matches!(value, "north" | "south" | "west" | "east"))
                    || (name == "half" && matches!(value, "lower" | "upper"))
                    || (name == "hinge" && matches!(value, "left" | "right"))
                    || (matches!(name, "open" | "powered")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Trapdoor
                if (name == "facing" && matches!(value, "north" | "south" | "west" | "east"))
                    || (name == "half" && matches!(value, "bottom" | "top"))
                    || (matches!(name, "open" | "powered" | "waterlogged")
                        && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Stairs
                if (name == "facing" && matches!(value, "north" | "south" | "west" | "east"))
                    || (name == "half" && matches!(value, "top" | "bottom"))
                    || (name == "shape"
                        && matches!(
                            value,
                            "straight"
                                | "inner_left"
                                | "inner_right"
                                | "outer_left"
                                | "outer_right"
                        ))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::Beehive | Self::Chest
                if name == "facing" && matches!(value, "north" | "south" | "west" | "east") =>
            {
                Some(value.to_owned())
            }
            Self::Beehive if name == "honey_level" => java_decimal(value)
                .filter(|n| (0..=5).contains(n))
                .map(|n| n.to_string()),
            Self::Chest if name == "type" && matches!(value, "single" | "left" | "right") => {
                Some(value.to_owned())
            }
            Self::Chest if name == "waterlogged" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::Vine | Self::Fire
                if matches!(name, "up" | "north" | "south" | "west" | "east")
                    && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::HangingRoots if name == "waterlogged" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::SmallDripleaf | Self::BigDripleaf | Self::BigDripleafStem
                if (name == "facing" && matches!(value, "north" | "south" | "west" | "east"))
                    || (name == "waterlogged" && matches!(value, "true" | "false")) =>
            {
                Some(value.to_owned())
            }
            Self::SmallDripleaf if name == "half" && matches!(value, "lower" | "upper") => {
                Some(value.to_owned())
            }
            Self::BigDripleaf
                if name == "tilt" && matches!(value, "none" | "unstable" | "partial" | "full") =>
            {
                Some(value.to_owned())
            }
            Self::Multiface
                if matches!(
                    name,
                    "down" | "up" | "north" | "south" | "west" | "east" | "waterlogged"
                ) && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::HugeMushroom | Self::ChorusPlant
                if matches!(name, "down" | "up" | "north" | "south" | "west" | "east")
                    && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::LeafLitter
                if name == "facing" && matches!(value, "north" | "south" | "west" | "east") =>
            {
                Some(value.to_owned())
            }
            Self::LeafLitter if name == "segment_amount" => java_decimal(value)
                .filter(|n| (1..=4).contains(n))
                .map(|n| n.to_string()),
            Self::CaveVinesBody | Self::CaveVinesHead
                if name == "berries" && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            Self::CaveVinesHead if name == "age" => java_decimal(value)
                .filter(|n| (0..=25).contains(n))
                .map(|n| n.to_string()),
            Self::AmethystCluster
                if name == "facing"
                    && matches!(value, "down" | "up" | "north" | "south" | "west" | "east") =>
            {
                Some(value.to_owned())
            }
            Self::AmethystCluster if name == "waterlogged" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::Snowy if name == "snowy" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::SnowLayers if name == "layers" => java_decimal(value)
                .filter(|n| (1..=8).contains(n))
                .map(|n| n.to_string()),
            Self::Dusted if name == "dusted" => java_decimal(value)
                .filter(|n| (0..=3).contains(n))
                .map(|n| n.to_string()),
            Self::Lit if name == "lit" && matches!(value, "true" | "false") => {
                Some(value.to_owned())
            }
            Self::Axis if name == "axis" && matches!(value, "x" | "y" | "z") => {
                Some(value.to_owned())
            }
            Self::Liquid if name == "level" => java_decimal(value)
                .filter(|n| (0..=15).contains(n))
                .map(|n| n.to_string()),
            Self::DoublePlant if name == "half" && matches!(value, "lower" | "upper") => {
                Some(value.to_owned())
            }
            Self::BerryBush if name == "age" => java_decimal(value)
                .filter(|n| (0..=3).contains(n))
                .map(|n| n.to_string()),
            Self::Age5 if name == "age" => java_decimal(value)
                .filter(|n| (0..=5).contains(n))
                .map(|n| n.to_string()),
            Self::Age7 if name == "age" => java_decimal(value)
                .filter(|n| (0..=7).contains(n))
                .map(|n| n.to_string()),
            Self::Farmland if name == "moisture" => java_decimal(value)
                .filter(|n| (0..=7).contains(n))
                .map(|n| n.to_string()),
            Self::Age15 | Self::Fire if name == "age" => java_decimal(value)
                .filter(|n| (0..=15).contains(n))
                .map(|n| n.to_string()),
            Self::Age25 if name == "age" => java_decimal(value)
                .filter(|n| (0..=25).contains(n))
                .map(|n| n.to_string()),
            Self::Sapling if name == "stage" => java_decimal(value)
                .filter(|n| (0..=1).contains(n))
                .map(|n| n.to_string()),
            Self::Leaves if name == "distance" => java_decimal(value)
                .filter(|n| (1..=7).contains(n))
                .map(|n| n.to_string()),
            Self::Leaves
                if matches!(name, "persistent" | "waterlogged")
                    && matches!(value, "true" | "false") =>
            {
                Some(value.to_owned())
            }
            _ => None,
        }
    }
}

/// Integer.parseInt reads UTF-16 chars and Character.digit(char, 10).
fn java_decimal(value: &str) -> Option<i32> {
    let mut chars = value.chars();
    let first = chars.next()?;
    let negative = first == '-';
    let signed = negative || first == '+';
    let mut number = 0_i64;
    let mut count = 0usize;
    for ch in (!signed).then_some(first).into_iter().chain(chars) {
        if ch as u32 > 0xffff || ch.general_category() != GeneralCategory::DecimalNumber {
            return None;
        }
        let mut start = ch as u32;
        while let Some(previous) = start.checked_sub(1).and_then(char::from_u32) {
            if previous.general_category() != GeneralCategory::DecimalNumber {
                break;
            }
            start -= 1;
        }
        let digit = (ch as u32 - start) % 10;
        number = number.checked_mul(10)?.checked_add(i64::from(digit))?;
        if number > i64::from(i32::MAX) + i64::from(negative) {
            return None;
        }
        count += 1;
    }
    if count == 0 {
        return None;
    }
    i32::try_from(if negative { -number } else { number }).ok()
}

impl GeneratedBlockRegistry {
    /// Read class files from a hash-verified 26.3 client JAR.
    pub fn load(mut read_class: impl FnMut(&str) -> Result<Option<Vec<u8>>>) -> Result<Self> {
        const BLOCKS: &str = "net/minecraft/world/level/block/Blocks";
        const IDS: &str = "net/minecraft/references/BlockItemIds";
        const KEYS: &str = "net/minecraft/references/BlockIds";
        const DIRECT: &str = "(Lnet/minecraft/references/BlockItemId;Lnet/minecraft/world/level/block/state/BlockBehaviour$Properties;)Lnet/minecraft/world/level/block/Block;";
        const FACTORY: &str = "(Lnet/minecraft/references/BlockItemId;Ljava/util/function/Function;Lnet/minecraft/world/level/block/state/BlockBehaviour$Properties;)Lnet/minecraft/world/level/block/Block;";
        const KEY_FACTORY: &str = "(Lnet/minecraft/resources/ResourceKey;Ljava/util/function/Function;Lnet/minecraft/world/level/block/state/BlockBehaviour$Properties;)Lnet/minecraft/world/level/block/Block;";
        const STAIR_FACTORY: &str = "(Lnet/minecraft/references/BlockItemId;Lnet/minecraft/world/level/block/Block;)Lnet/minecraft/world/level/block/Block;";
        const SLAB_FACTORY_F: &str = "(Lnet/minecraft/references/BlockItemId;Lnet/minecraft/world/level/block/Block;F)Lnet/minecraft/world/level/block/Block;";
        const SLAB_FACTORY_FF: &str = "(Lnet/minecraft/references/BlockItemId;Lnet/minecraft/world/level/block/Block;FF)Lnet/minecraft/world/level/block/Block;";
        const COLOR_COLLECTION: &str = "net/minecraft/world/level/block/ColorCollection";
        const COLOR_FACTORY: &str = "(Lnet/minecraft/world/level/block/ColorCollection;Lorg/apache/commons/lang3/function/TriFunction;Ljava/util/function/BiFunction;Ljava/util/function/Function;)Lnet/minecraft/world/level/block/ColorCollection;";
        const COLOR_ZIP_FACTORY: &str = "(Lnet/minecraft/world/level/block/ColorCollection;Lnet/minecraft/world/level/block/ColorCollection;Ljava/util/function/BiFunction;)Lnet/minecraft/world/level/block/ColorCollection;";
        const COPPER_COLLECTION: &str =
            "net/minecraft/world/level/block/WeatheringCopperCollection";
        const COPPER_FACTORY: &str = "(Lnet/minecraft/world/level/block/WeatheringCopperCollection;Lorg/apache/commons/lang3/function/TriFunction;Ljava/util/function/BiFunction;Ljava/util/function/BiFunction;Ljava/util/function/Function;)Lnet/minecraft/world/level/block/WeatheringCopperCollection;";
        const BASE: &str = "net/minecraft/world/level/block/Block";
        let mut load = |name: &str| -> Result<crate::item_registry::Class> {
            let bytes = read_class(&format!("{name}.class"))?
                .with_context(|| format!("missing class {name}"))?;
            let class = crate::item_registry::Class::read(&bytes)?;
            ensure!(class.name == name, "class name does not match {name}");
            Ok(class)
        };
        let names = load(IDS)?.block_reference_names()?;
        let key_names = load(KEYS)?.block_key_reference_names()?;
        let blocks = load(BLOCKS)?;
        let mut candidates = BTreeSet::new();
        let mut registration = None;
        let mut constructors = BTreeSet::new();
        let mut color_factory = false;
        let mut copper_factory = false;
        let mut registered_classes = BTreeMap::new();
        for ins in blocks.instructions()? {
            if ins.op == 0xba {
                if !candidates.is_empty()
                    && let Some(class) = blocks.block_factory_constructor(
                        ins.index.context("missing invokedynamic reference")?,
                    )?
                {
                    constructors.insert(class);
                }
                continue;
            }
            if !matches!(ins.op, 0xb2 | 0xb3 | 0xb8) {
                continue;
            }
            let (owner, member, descriptor) =
                blocks.member(ins.index.context("missing class reference")?)?;
            if ins.op == 0xb2 && (owner == IDS || owner == KEYS) {
                candidates.insert((owner.to_owned(), member.to_owned()));
            } else if ins.op == 0xb8
                && owner == BLOCKS
                && member == "register"
                && descriptor == DIRECT
            {
                ensure!(registration.is_none(), "ambiguous block registration");
                registration = Some(true);
            } else if ins.op == 0xb8
                && owner == BLOCKS
                && member == "register"
                && (descriptor == FACTORY || descriptor == KEY_FACTORY)
            {
                ensure!(registration.is_none(), "ambiguous block registration");
                registration = Some(false);
            } else if ins.op == 0xb8
                && owner == BLOCKS
                && matches!(member, "registerLegacyStair" | "registerStair")
                && descriptor == STAIR_FACTORY
            {
                // Both helpers construct StairBlock in the verified 26.3 client.
                ensure!(registration.is_none(), "ambiguous block registration");
                registration = Some(false);
                constructors.insert("net/minecraft/world/level/block/StairBlock".to_owned());
            } else if ins.op == 0xb8
                && owner == BLOCKS
                && member == "registerWall"
                && descriptor == STAIR_FACTORY
            {
                ensure!(registration.is_none(), "ambiguous block registration");
                registration = Some(false);
                constructors.insert("net/minecraft/world/level/block/WallBlock".to_owned());
            } else if ins.op == 0xb8
                && owner == BLOCKS
                && member == "registerSlab"
                && matches!(descriptor, STAIR_FACTORY | SLAB_FACTORY_F | SLAB_FACTORY_FF)
            {
                // All three verified helpers construct SlabBlock in 26.3.
                ensure!(registration.is_none(), "ambiguous block registration");
                registration = Some(false);
                constructors.insert("net/minecraft/world/level/block/SlabBlock".to_owned());
            } else if ins.op == 0xb8
                && owner == COLOR_COLLECTION
                && ((member == "registerBlocks" && descriptor == COLOR_FACTORY)
                    || (member == "zipMap" && descriptor == COLOR_ZIP_FACTORY))
            {
                color_factory = true;
            } else if ins.op == 0xb8
                && owner == COPPER_COLLECTION
                && member == "registerBlocks"
                && descriptor == COPPER_FACTORY
            {
                copper_factory = true;
            } else if ins.op == 0xb3 && owner == BLOCKS {
                if matches!(
                    member,
                    "COPPER_BLOCK"
                        | "CUT_COPPER"
                        | "CHISELED_COPPER"
                        | "COPPER_GRATE"
                        | "CUT_COPPER_STAIRS"
                        | "CUT_COPPER_SLAB"
                        | "COPPER_DOOR"
                        | "COPPER_TRAPDOOR"
                        | "COPPER_BARS"
                        | "COPPER_BULB"
                ) && copper_factory
                    && registration.is_none()
                    && candidates.len() == 1
                    && candidates
                        .first()
                        .is_some_and(|(owner, field)| owner == IDS && field == member)
                {
                    for (stage, prefix) in [
                        ("", ""),
                        ("exposed_", ""),
                        ("weathered_", ""),
                        ("oxidized_", ""),
                        ("", "waxed_"),
                        ("exposed_", "waxed_"),
                        ("weathered_", "waxed_"),
                        ("oxidized_", "waxed_"),
                    ] {
                        let (base, class) = match (member, prefix.is_empty()) {
                            ("COPPER_BLOCK" | "CUT_COPPER" | "CHISELED_COPPER", weathering) => (
                                match member {
                                    "COPPER_BLOCK" => "copper",
                                    "CUT_COPPER" => "cut_copper",
                                    "CHISELED_COPPER" => "chiseled_copper",
                                    _ => unreachable!(),
                                },
                                if weathering {
                                    "net/minecraft/world/level/block/WeatheringCopperFullBlock"
                                } else {
                                    BASE
                                },
                            ),
                            ("CUT_COPPER_SLAB", true) => (
                                "cut_copper_slab",
                                "net/minecraft/world/level/block/WeatheringCopperSlabBlock",
                            ),
                            ("CUT_COPPER_SLAB", false) => (
                                "cut_copper_slab",
                                "net/minecraft/world/level/block/SlabBlock",
                            ),
                            ("CUT_COPPER_STAIRS", true) => (
                                "cut_copper_stairs",
                                "net/minecraft/world/level/block/WeatheringCopperStairBlock",
                            ),
                            ("CUT_COPPER_STAIRS", false) => (
                                "cut_copper_stairs",
                                "net/minecraft/world/level/block/StairBlock",
                            ),
                            ("COPPER_DOOR", true) => (
                                "copper_door",
                                "net/minecraft/world/level/block/WeatheringCopperDoorBlock",
                            ),
                            ("COPPER_DOOR", false) => {
                                ("copper_door", "net/minecraft/world/level/block/DoorBlock")
                            }
                            ("COPPER_TRAPDOOR", true) => (
                                "copper_trapdoor",
                                "net/minecraft/world/level/block/WeatheringCopperTrapDoorBlock",
                            ),
                            ("COPPER_TRAPDOOR", false) => (
                                "copper_trapdoor",
                                "net/minecraft/world/level/block/TrapDoorBlock",
                            ),
                            ("COPPER_BARS", true) => (
                                "copper_bars",
                                "net/minecraft/world/level/block/WeatheringCopperBarsBlock",
                            ),
                            ("COPPER_BARS", false) => (
                                "copper_bars",
                                "net/minecraft/world/level/block/IronBarsBlock",
                            ),
                            ("COPPER_BULB", true) => (
                                "copper_bulb",
                                "net/minecraft/world/level/block/WeatheringCopperBulbBlock",
                            ),
                            ("COPPER_BULB", false) => (
                                "copper_bulb",
                                "net/minecraft/world/level/block/CopperBulbBlock",
                            ),
                            ("COPPER_GRATE", true) => (
                                "copper_grate",
                                "net/minecraft/world/level/block/WeatheringCopperGrateBlock",
                            ),
                            ("COPPER_GRATE", false) => (
                                "copper_grate",
                                "net/minecraft/world/level/block/WaterloggedTransparentBlock",
                            ),
                            _ => unreachable!(),
                        };
                        ensure!(
                            registered_classes
                                .insert(
                                    if member == "COPPER_BLOCK" && stage.is_empty() {
                                        format!("minecraft:{prefix}copper_block")
                                    } else {
                                        format!("minecraft:{prefix}{stage}{base}")
                                    },
                                    class.to_owned()
                                )
                                .is_none(),
                            "duplicate copper collection registration"
                        );
                    }
                    candidates.clear();
                    constructors.clear();
                    registration = None;
                    color_factory = false;
                    copper_factory = false;
                    continue;
                }
                let collection = match member {
                    "GLAZED_TERRACOTTA" => Some((
                        "glazed_terracotta",
                        "net/minecraft/world/level/block/GlazedTerracottaBlock",
                    )),
                    "DYED_TERRACOTTA" => Some(("terracotta", BASE)),
                    "CONCRETE" => Some(("concrete", BASE)),
                    "WOOL" => Some(("wool", BASE)),
                    "CARPET" => Some(("carpet", "net/minecraft/world/level/block/WoolCarpetBlock")),
                    "DYED_CANDLE" => {
                        Some(("candle", "net/minecraft/world/level/block/CandleBlock"))
                    }
                    "BED" => Some(("bed", "net/minecraft/world/level/block/BedBlock")),
                    "STAINED_GLASS" => Some((
                        "stained_glass",
                        "net/minecraft/world/level/block/StainedGlassBlock",
                    )),
                    "STAINED_GLASS_PANE" => Some((
                        "stained_glass_pane",
                        "net/minecraft/world/level/block/StainedGlassPaneBlock",
                    )),
                    "WOOL_SLAB" => Some(("wool_slab", "net/minecraft/world/level/block/SlabBlock")),
                    "CONCRETE_SLAB" => {
                        Some(("concrete_slab", "net/minecraft/world/level/block/SlabBlock"))
                    }
                    "WOOL_STAIRS" => {
                        Some(("wool_stairs", "net/minecraft/world/level/block/StairBlock"))
                    }
                    "CONCRETE_STAIRS" => Some((
                        "concrete_stairs",
                        "net/minecraft/world/level/block/StairBlock",
                    )),
                    _ => None,
                };
                if let Some((suffix, class)) = collection
                    && color_factory
                    && registration.is_none()
                    && candidates.len() == 1
                    && candidates
                        .first()
                        .is_some_and(|(owner, field)| owner == IDS && field == member)
                {
                    // The verified 26.3 color collections register these 16
                    // Minecraft dye-color IDs using the indicated block class.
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
                        ensure!(
                            registered_classes
                                .insert(format!("minecraft:{color}_{suffix}"), class.to_owned())
                                .is_none(),
                            "duplicate block registration"
                        );
                    }
                    candidates.clear();
                    constructors.clear();
                    registration = None;
                    color_factory = false;
                    copper_factory = false;
                    continue;
                }
                let class = match registration {
                    Some(true) => Some(BASE.to_owned()),
                    Some(false) if constructors.len() == 1 => constructors.first().cloned(),
                    _ => None,
                };
                if let Some(class) = class
                    && candidates.len() == 1
                {
                    let (owner, field) = candidates.first().expect("checked single candidate");
                    let name = if owner == IDS { &names } else { &key_names }
                        .get(field)
                        .with_context(|| format!("missing block reference {field}"))?;
                    // Some references name the paired item (for example
                    // SWEET_BERRY_CROP), while Blocks uses the block ID. Only
                    // accept this alias if the literal ID matches that field.
                    if field != member && name != &member.to_ascii_lowercase() {
                        candidates.clear();
                        constructors.clear();
                        registration = None;
                        color_factory = false;
                        copper_factory = false;
                        continue;
                    }
                    let id = ResourceId::parse(name)?;
                    ensure!(
                        id.namespace == "minecraft",
                        "unexpected block reference namespace"
                    );
                    ensure!(
                        registered_classes
                            .insert(format!("{}:{}", id.namespace, id.path), class)
                            .is_none(),
                        "duplicate block registration"
                    );
                }
                candidates.clear();
                constructors.clear();
                registration = None;
                color_factory = false;
                copper_factory = false;
            }
        }
        drop(load);
        let mut cache = BTreeMap::new();
        let mut entity_cache = BTreeMap::new();
        let mut states = BTreeMap::new();
        let mut block_entities = BTreeMap::new();
        for (id, class) in registered_classes {
            let schema = match class.as_str() {
                "net/minecraft/world/level/block/SnowyBlock"
                | "net/minecraft/world/level/block/GrassBlock"
                | "net/minecraft/world/level/block/MyceliumBlock" => Some(StateSchema::Snowy),
                "net/minecraft/world/level/block/LiquidBlock" => Some(StateSchema::Liquid),
                "net/minecraft/world/level/block/BubbleColumnBlock" => {
                    Some(StateSchema::BubbleColumn)
                }
                "net/minecraft/world/level/block/RedStoneOreBlock" => Some(StateSchema::Lit),
                "net/minecraft/world/level/block/CopperBulbBlock"
                | "net/minecraft/world/level/block/WeatheringCopperBulbBlock" => {
                    Some(StateSchema::CopperBulb)
                }
                "net/minecraft/world/level/block/VaultBlock" => Some(StateSchema::Vault),
                "net/minecraft/world/level/block/DecoratedPotBlock" => {
                    Some(StateSchema::DecoratedPot)
                }
                "net/minecraft/world/level/block/BarrelBlock" => Some(StateSchema::Barrel),
                "net/minecraft/world/level/block/HopperBlock" => Some(StateSchema::Hopper),
                "net/minecraft/world/level/block/ButtonBlock" => Some(StateSchema::Button),
                "net/minecraft/world/level/block/DispenserBlock" => Some(StateSchema::Dispenser),
                "net/minecraft/world/level/block/PressurePlateBlock" => {
                    Some(StateSchema::PressurePlate)
                }
                "net/minecraft/world/level/block/WeightedPressurePlateBlock" => {
                    Some(StateSchema::WeightedPressurePlate)
                }
                "net/minecraft/world/level/block/TripWireBlock" => Some(StateSchema::TripWire),
                "net/minecraft/world/level/block/TripWireHookBlock" => {
                    Some(StateSchema::TripWireHook)
                }
                "net/minecraft/world/level/block/TrialSpawnerBlock" => {
                    Some(StateSchema::TrialSpawner)
                }
                "net/minecraft/world/level/block/PotentSulfurBlock" => {
                    Some(StateSchema::PotentSulfur)
                }
                "net/minecraft/world/level/block/SulfurSpikeBlock"
                | "net/minecraft/world/level/block/PointedDripstoneBlock" => {
                    Some(StateSchema::SulfurSpike)
                }
                "net/minecraft/world/level/block/BeehiveBlock" => Some(StateSchema::Beehive),
                "net/minecraft/world/level/block/JigsawBlock" => Some(StateSchema::Jigsaw),
                "net/minecraft/world/level/block/BarrierBlock"
                | "net/minecraft/world/level/block/WaterloggedTransparentBlock"
                | "net/minecraft/world/level/block/WeatheringCopperGrateBlock" => {
                    Some(StateSchema::Waterlogged)
                }
                "net/minecraft/world/level/block/LanternBlock" => Some(StateSchema::Lantern),
                "net/minecraft/world/level/block/CandleBlock" => Some(StateSchema::Candle),
                "net/minecraft/world/level/block/LadderBlock" => Some(StateSchema::Ladder),
                "net/minecraft/world/level/block/CarpetBlock"
                | "net/minecraft/world/level/block/WoolCarpetBlock" => Some(StateSchema::Stateless),
                "net/minecraft/world/level/block/ChestBlock"
                | "net/minecraft/world/level/block/TrappedChestBlock" => Some(StateSchema::Chest),
                "net/minecraft/world/level/block/FenceBlock"
                | "net/minecraft/world/level/block/IronBarsBlock"
                | "net/minecraft/world/level/block/StainedGlassPaneBlock"
                | "net/minecraft/world/level/block/WeatheringCopperBarsBlock" => {
                    Some(StateSchema::Fence)
                }
                "net/minecraft/world/level/block/FenceGateBlock" => Some(StateSchema::FenceGate),
                "net/minecraft/world/level/block/WallBlock" => Some(StateSchema::Wall),
                "net/minecraft/world/level/block/BedBlock" => Some(StateSchema::Bed),
                "net/minecraft/world/level/block/RailBlock" => Some(StateSchema::Rail),
                "net/minecraft/world/level/block/PoweredRailBlock"
                | "net/minecraft/world/level/block/DetectorRailBlock" => {
                    Some(StateSchema::PoweredRail)
                }
                "net/minecraft/world/level/block/ChainBlock"
                | "net/minecraft/world/level/block/WeatheringCopperChainBlock" => {
                    Some(StateSchema::WaterloggedAxis)
                }
                "net/minecraft/world/level/block/DoorBlock"
                | "net/minecraft/world/level/block/WeatheringCopperDoorBlock" => {
                    Some(StateSchema::Door)
                }
                "net/minecraft/world/level/block/TrapDoorBlock"
                | "net/minecraft/world/level/block/WeatheringCopperTrapDoorBlock" => {
                    Some(StateSchema::Trapdoor)
                }
                "net/minecraft/world/level/block/SlabBlock"
                | "net/minecraft/world/level/block/WeatheringCopperSlabBlock" => {
                    Some(StateSchema::Slab)
                }
                "net/minecraft/world/level/block/StairBlock"
                | "net/minecraft/world/level/block/WeatheringCopperStairBlock" => {
                    Some(StateSchema::Stairs)
                }
                "net/minecraft/world/level/block/GlazedTerracottaBlock"
                | "net/minecraft/world/level/block/WallTorchBlock"
                | "net/minecraft/world/level/block/CarvedPumpkinBlock" => {
                    Some(StateSchema::HorizontalFacing)
                }
                "net/minecraft/world/level/block/SnowLayerBlock" => Some(StateSchema::SnowLayers),
                "net/minecraft/world/level/block/SpawnerBlock" => Some(StateSchema::Stateless),
                "net/minecraft/world/level/block/BrushableBlock" => Some(StateSchema::Dusted),
                "net/minecraft/world/level/block/AmethystClusterBlock" => {
                    Some(StateSchema::AmethystCluster)
                }
                "net/minecraft/world/level/block/GlowLichenBlock" => Some(StateSchema::Multiface),
                "net/minecraft/world/level/block/VineBlock" => Some(StateSchema::Vine),
                "net/minecraft/world/level/block/HugeMushroomBlock" => {
                    Some(StateSchema::HugeMushroom)
                }
                "net/minecraft/world/level/block/ChorusPlantBlock" => {
                    Some(StateSchema::ChorusPlant)
                }
                "net/minecraft/world/level/block/ChorusFlowerBlock" => Some(StateSchema::Age5),
                "net/minecraft/world/level/block/LeafLitterBlock" => Some(StateSchema::LeafLitter),
                "net/minecraft/world/level/block/CaveVinesPlantBlock" => {
                    Some(StateSchema::CaveVinesBody)
                }
                "net/minecraft/world/level/block/CaveVinesBlock" => {
                    Some(StateSchema::CaveVinesHead)
                }
                "net/minecraft/world/level/block/KelpBlock"
                | "net/minecraft/world/level/block/WeepingVinesBlock"
                | "net/minecraft/world/level/block/TwistingVinesBlock" => Some(StateSchema::Age25),
                "net/minecraft/world/level/block/SmallDripleafBlock" => {
                    Some(StateSchema::SmallDripleaf)
                }
                "net/minecraft/world/level/block/BigDripleafBlock" => {
                    Some(StateSchema::BigDripleaf)
                }
                "net/minecraft/world/level/block/BigDripleafStemBlock" => {
                    Some(StateSchema::BigDripleafStem)
                }
                "net/minecraft/world/level/block/HangingRootsBlock" => {
                    Some(StateSchema::HangingRoots)
                }
                "net/minecraft/world/level/block/RotatedPillarBlock"
                | "net/minecraft/world/level/block/HayBlock" => Some(StateSchema::Axis),
                "net/minecraft/world/level/block/DoublePlantBlock"
                | "net/minecraft/world/level/block/TallSeagrassBlock"
                | "net/minecraft/world/level/block/TallFlowerBlock" => {
                    Some(StateSchema::DoublePlant)
                }
                "net/minecraft/world/level/block/SweetBerryBushBlock" => {
                    Some(StateSchema::BerryBush)
                }
                "net/minecraft/world/level/block/BeetrootBlock" => Some(StateSchema::BerryBush),
                "net/minecraft/world/level/block/CropBlock"
                | "net/minecraft/world/level/block/CarrotBlock"
                | "net/minecraft/world/level/block/PotatoBlock" => Some(StateSchema::Age7),
                "net/minecraft/world/level/block/FarmlandBlock" => Some(StateSchema::Farmland),
                "net/minecraft/world/level/block/SugarCaneBlock"
                | "net/minecraft/world/level/block/CactusBlock" => Some(StateSchema::Age15),
                "net/minecraft/world/level/block/FireBlock" => Some(StateSchema::Fire),
                "net/minecraft/world/level/block/SaplingBlock" => Some(StateSchema::Sapling),
                "net/minecraft/world/level/block/LeavesBlock"
                | "net/minecraft/world/level/block/TintedParticleLeavesBlock"
                | "net/minecraft/world/level/block/UntintedParticleLeavesBlock" => {
                    Some(StateSchema::Leaves)
                }
                _ if stateless_class(
                    &class,
                    &mut read_class,
                    &mut cache,
                    &mut BTreeSet::new(),
                )? =>
                {
                    Some(StateSchema::Stateless)
                }
                _ => None,
            };
            let has_entity = if schema.is_some() {
                entity_block_class(
                    &class,
                    &mut read_class,
                    &mut entity_cache,
                    &mut BTreeSet::new(),
                )?
            } else {
                None
            };
            block_entities.insert(id.clone(), has_entity);
            if let Some(schema) = schema {
                states.insert(id, schema);
            }
        }
        ensure!(
            states.contains_key("minecraft:stone") && states.contains_key("minecraft:dirt"),
            "block registration format is unsupported"
        );
        Ok(Self {
            states,
            block_entities,
        })
    }

    pub fn contains(&self, id: &str) -> bool {
        self.states.contains_key(id)
    }
    /// Whether the verified client registers this block, even when its state
    /// schema or block-entity behavior is not yet implemented.
    pub fn is_registered(&self, id: &str) -> bool {
        self.block_entities.contains_key(id) || self.states.contains_key(id)
    }
    /// Block identities proven by client registration, independent of the
    /// narrower set exposed by `ids`, whose states are implemented.
    pub fn registered_ids(&self) -> impl Iterator<Item = &str> {
        self.block_entities.keys().map(String::as_str)
    }
    /// Whether the verified block class implements Java's EntityBlock.
    /// None means the block or part of its inheritance graph is unavailable.
    pub fn has_block_entity(&self, id: &str) -> Option<bool> {
        self.block_entities.get(id).copied().flatten()
    }
    /// Check a fully materialized state without applying codec defaults or
    /// silently dropping unknown/invalid property values.
    pub fn is_canonical_state(&self, id: &str, properties: &BTreeMap<String, String>) -> bool {
        let Some(schema) = self.states.get(id).copied() else {
            return false;
        };
        let defaults = schema.default_properties();
        properties.len() == defaults.len()
            && properties.iter().all(|(key, value)| {
                defaults.contains_key(key)
                    && schema.parse_property(key, value).as_deref() == Some(value.as_str())
            })
    }

    /// Apply StructureTemplate's mirror-then-rotate order to verified states.
    /// State classes whose transformation has not been checked are rejected.
    pub fn transform_template_state(
        &self,
        id: &str,
        properties: &BTreeMap<String, String>,
        mirror: crate::structure_transform::Mirror,
        rotation: crate::structure_transform::Rotation,
    ) -> Result<BTreeMap<String, String>> {
        use crate::structure_transform::{Mirror, Rotation};
        ensure!(
            self.is_canonical_state(id, properties),
            "unknown or noncanonical template state {id}"
        );
        let schema = self.states[id];
        if mirror == Mirror::None && rotation == Rotation::None {
            return Ok(properties.clone());
        }
        // Chorus plants inherit Java's identity transform even for connected faces.
        if matches!(
            schema,
            StateSchema::Stateless
                | StateSchema::BerryBush
                | StateSchema::ChorusPlant
                | StateSchema::Age5
                | StateSchema::Age7
                | StateSchema::Farmland
                | StateSchema::Dusted
                | StateSchema::Slab
                | StateSchema::Waterlogged
                | StateSchema::Lantern
                | StateSchema::Candle
                | StateSchema::CopperBulb
                | StateSchema::TrialSpawner
                | StateSchema::PressurePlate
                | StateSchema::WeightedPressurePlate
                | StateSchema::Liquid
                | StateSchema::BubbleColumn
                | StateSchema::PotentSulfur
                | StateSchema::SulfurSpike
        ) {
            return Ok(properties.clone());
        }
        if matches!(schema, StateSchema::Axis | StateSchema::WaterloggedAxis) {
            let mut result = properties.clone();
            if matches!(
                rotation,
                Rotation::Clockwise90 | Rotation::Counterclockwise90
            ) {
                let axis = match properties["axis"].as_str() {
                    "x" => "z",
                    "z" => "x",
                    "y" => "y",
                    _ => unreachable!("canonical axis is valid"),
                };
                result.insert("axis".into(), axis.into());
            }
            return Ok(result);
        }
        if matches!(schema, StateSchema::Jigsaw) {
            let orientation = crate::jigsaw::Orientation::parse(&properties["orientation"])?;
            let mut result = properties.clone();
            result.insert(
                "orientation".into(),
                orientation.transform(mirror, rotation).name(),
            );
            return Ok(result);
        }
        if matches!(
            schema,
            StateSchema::Fence | StateSchema::Wall | StateSchema::TripWire
        ) {
            let directions = ["north", "east", "south", "west"];
            let mut result = properties.clone();
            for (index, name) in directions.iter().enumerate() {
                let mut direction = index;
                if (mirror == Mirror::LeftRight && index % 2 == 0)
                    || (mirror == Mirror::FrontBack && index % 2 == 1)
                {
                    direction = (direction + 2) % 4;
                }
                direction = (direction
                    + match rotation {
                        Rotation::None => 0,
                        Rotation::Clockwise90 => 1,
                        Rotation::Clockwise180 => 2,
                        Rotation::Counterclockwise90 => 3,
                    })
                    % 4;
                result.insert(directions[direction].into(), properties[*name].clone());
            }
            return Ok(result);
        }
        ensure!(
            matches!(
                schema,
                StateSchema::HorizontalFacing
                    | StateSchema::Vault
                    | StateSchema::DecoratedPot
                    | StateSchema::Barrel
                    | StateSchema::Hopper
                    | StateSchema::Button
                    | StateSchema::TripWireHook
                    | StateSchema::Dispenser
                    | StateSchema::Ladder
                    | StateSchema::Stairs
                    | StateSchema::Chest
                    | StateSchema::Bed
                    | StateSchema::FenceGate
                    | StateSchema::Door
                    | StateSchema::Trapdoor
            ),
            "template state transform is unsupported for {id}"
        );
        let mut result = properties.clone();
        if matches!(schema, StateSchema::Door) && mirror != Mirror::None {
            result.insert(
                "hinge".into(),
                if properties["hinge"] == "left" {
                    "right"
                } else {
                    "left"
                }
                .into(),
            );
        }
        let facing = properties["facing"].as_str();
        if matches!(
            schema,
            StateSchema::Barrel | StateSchema::Hopper | StateSchema::Dispenser
        ) && matches!(facing, "up" | "down")
        {
            return Ok(result);
        }
        let affected = match mirror {
            Mirror::None => false,
            Mirror::LeftRight => matches!(facing, "north" | "south"),
            Mirror::FrontBack => matches!(facing, "east" | "west"),
        };
        let mut index = match facing {
            "north" => 0,
            "east" => 1,
            "south" => 2,
            "west" => 3,
            _ => unreachable!("canonical facing is horizontal"),
        };
        if affected {
            index += 2;
            if matches!(schema, StateSchema::Stairs) {
                let shape = properties["shape"].as_str();
                let mirrored = match (mirror, shape) {
                    (_, "outer_left") => "outer_right",
                    (_, "outer_right") => "outer_left",
                    (Mirror::LeftRight, "inner_left") => "inner_right",
                    (Mirror::LeftRight, "inner_right") => "inner_left",
                    _ => shape,
                };
                result.insert("shape".into(), mirrored.into());
            }
        }
        index += match rotation {
            Rotation::None => 0,
            Rotation::Clockwise90 => 1,
            Rotation::Clockwise180 => 2,
            Rotation::Counterclockwise90 => 3,
        };
        result.insert(
            "facing".into(),
            ["north", "east", "south", "west"][index % 4].into(),
        );
        Ok(result)
    }
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.states.keys().map(String::as_str)
    }
    pub fn len(&self) -> usize {
        self.states.len()
    }
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    pub fn default_properties(&self, id: &str) -> Option<BTreeMap<String, String>> {
        self.states
            .get(id)
            .map(|schema| schema.default_properties())
    }

    /// Default properties for the state schemas verified from the client.
    pub fn default_states(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        self.states
            .iter()
            .map(|(id, schema)| (id.clone(), schema.default_properties()))
            .collect()
    }

    /// Strict property lookup for command block states. Unlike the NBT codec,
    /// command parsing rejects unknown names and invalid values.
    pub fn command_property(&self, id: &str, name: &str, value: &str) -> Option<String> {
        self.states.get(id)?.parse_property(name, value)
    }

    /// Java's block-state codec ignores unknown or invalid property entries.
    pub fn resolve(&self, value: &serde_json::Value) -> Result<(String, BTreeMap<String, String>)> {
        let raw = value
            .as_str()
            .or_else(|| value.get("id").and_then(serde_json::Value::as_str))
            .context("block state has no identifier")?;
        let id = ResourceId::parse(raw)?;
        let name = format!("{}:{}", id.namespace, id.path);
        let schema = *self
            .states
            .get(&name)
            .with_context(|| format!("block state definition is unavailable: {name}"))?;
        let mut properties = schema.default_properties();
        if let Some(values) = value
            .get("properties")
            .and_then(serde_json::Value::as_object)
        {
            for (name, value) in values {
                if let Some(value) = value
                    .as_str()
                    .and_then(|value| schema.parse_property(name, value))
                {
                    properties.insert(name.clone(), value);
                }
            }
        }
        Ok((name, properties))
    }
}

fn entity_block_class(
    name: &str,
    read_class: &mut impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    cache: &mut BTreeMap<String, Option<bool>>,
    visiting: &mut BTreeSet<String>,
) -> Result<Option<bool>> {
    const ENTITY_BLOCK: &str = "net/minecraft/world/level/block/EntityBlock";
    if name == ENTITY_BLOCK {
        return Ok(Some(true));
    }
    // Bootstrap classes cannot depend on Minecraft's application classes.
    if name.starts_with("java/") || name.starts_with("javax/") {
        return Ok(Some(false));
    }
    if let Some(result) = cache.get(name) {
        return Ok(*result);
    }
    ensure!(
        name.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_$".contains(&c))
            && visiting.insert(name.to_owned())
            && visiting.len() <= 128,
        "invalid or cyclic class inheritance"
    );
    let result = (|| {
        let Some(bytes) = read_class(&format!("{name}.class"))? else {
            return Ok(None);
        };
        let class = crate::item_registry::Class::read(&bytes)?;
        ensure!(class.name == name, "class name does not match its path");
        let mut unknown = false;
        for parent in class.superclass.iter().chain(&class.interfaces) {
            match entity_block_class(parent, read_class, cache, visiting)? {
                Some(true) => return Ok(Some(true)),
                Some(false) => {}
                None => unknown = true,
            }
        }
        Ok((!unknown).then_some(false))
    })();
    visiting.remove(name);
    if let Ok(value) = result {
        cache.insert(name.to_owned(), value);
    }
    result
}

fn stateless_class(
    name: &str,
    read_class: &mut impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    cache: &mut BTreeMap<String, bool>,
    visiting: &mut BTreeSet<String>,
) -> Result<bool> {
    const BASE: &str = "net/minecraft/world/level/block/Block";
    const DESCRIPTOR: &str = "(Lnet/minecraft/world/level/block/state/StateDefinition$Builder;)V";
    if let Some(result) = cache.get(name) {
        return Ok(*result);
    }
    ensure!(
        name.starts_with("net/minecraft/world/level/block/")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_$".contains(&c)),
        "invalid block class name"
    );
    ensure!(
        visiting.insert(name.to_owned()) && visiting.len() <= 64,
        "cyclic block inheritance"
    );
    let result = (|| {
        let bytes = read_class(&format!("{name}.class"))?
            .with_context(|| format!("missing block class {name}"))?;
        let class = crate::item_registry::Class::read(&bytes)?;
        ensure!(
            class.name == name,
            "block class name does not match its path"
        );
        if name == BASE {
            ensure!(
                class.declares_method("createBlockStateDefinition", DESCRIPTOR),
                "base block state method is missing"
            );
            Ok(true)
        } else if class.declares_method("createBlockStateDefinition", DESCRIPTOR) {
            Ok(false)
        } else {
            stateless_class(
                class
                    .superclass
                    .as_deref()
                    .context("missing block superclass")?,
                read_class,
                cache,
                visiting,
            )
        }
    })();
    visiting.remove(name);
    if let Ok(value) = result {
        cache.insert(name.to_owned(), value);
    }
    result
}

#[derive(Deserialize)]
struct Metadata {
    report_format: u32,
    game_version: String,
    data_version: u32,
    client_sha1: String,
    report_sha1: String,
}

#[derive(Deserialize)]
struct ReportBlock {
    #[serde(default)]
    properties: BTreeMap<String, Vec<String>>,
    states: Vec<ReportState>,
}

#[derive(Deserialize)]
struct ReportState {
    #[serde(default)]
    default: bool,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} is too large",
        path.display()
    );
    Ok(bytes)
}

fn parse_report(bytes: &[u8]) -> Result<DefaultProperties> {
    let blocks: BTreeMap<String, ReportBlock> =
        serde_json::from_slice(bytes).context("invalid block report JSON")?;
    ensure!(!blocks.is_empty(), "block report is empty");
    let mut defaults = BTreeMap::new();
    for (id, block) in blocks {
        ResourceId::parse(&id).with_context(|| format!("invalid block id {id}"))?;
        let mut default = block.states.into_iter().filter(|state| state.default);
        let state = default
            .next()
            .with_context(|| format!("block {id} has no default state"))?;
        ensure!(
            default.next().is_none(),
            "block {id} has multiple default states"
        );
        ensure!(
            state.properties.len() == block.properties.len(),
            "block {id} has incomplete default properties"
        );
        for (name, value) in &state.properties {
            let allowed = block
                .properties
                .get(name)
                .with_context(|| format!("unknown default property {name} for {id}"))?;
            ensure!(
                allowed.contains(value),
                "invalid default value {name}={value} for {id}"
            );
        }
        defaults.insert(id, state.properties);
    }
    Ok(defaults)
}

fn load_for_hash(directory: &Path, client_sha1: &str) -> Result<DefaultProperties> {
    let metadata: Metadata =
        serde_json::from_slice(&read_limited(&directory.join("metadata.json"), 16 * 1024)?)
            .context("invalid block report metadata")?;
    ensure!(
        metadata.report_format == 1
            && metadata.game_version == TARGET_VERSION
            && metadata.data_version == 5023,
        "block report targets a different Minecraft version or report format"
    );
    ensure!(
        metadata.client_sha1.eq_ignore_ascii_case(client_sha1),
        "block report was generated for a different client JAR"
    );
    let report = read_limited(&directory.join("blocks.json"), 32 * 1024 * 1024)?;
    let report_hash = format!("{:x}", Sha1::digest(&report));
    if !report_hash.eq_ignore_ascii_case(&metadata.report_sha1) {
        bail!("block report checksum differs from its metadata");
    }
    parse_report(&report)
}

/// Read a cache generated from this verified local 26.3 client.
pub fn load(minecraft_dir: &Path, directory: &Path) -> Result<DefaultProperties> {
    let _client = open_verified_client(minecraft_dir)?;
    let manifest_path = minecraft_dir.join("versions/26.3/26.3.json");
    let manifest: Manifest = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    load_for_hash(directory, &manifest.downloads.client.sha1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_identity_does_not_imply_supported_states_or_entities() {
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:stone".into(), StateSchema::Stateless)]),
            block_entities: BTreeMap::from([("minecraft:unimplemented".into(), None)]),
        };
        assert!(registry.is_registered("minecraft:unimplemented"));
        assert!(!registry.contains("minecraft:unimplemented"));
        assert_eq!(registry.has_block_entity("minecraft:unimplemented"), None);
        assert!(!registry.is_canonical_state("minecraft:unimplemented", &BTreeMap::new()));
        assert!(!registry.is_registered("example:unknown"));
    }

    #[test]
    fn bubble_column_registry_requires_a_single_boolean_drag_property() {
        let id = "minecraft:bubble_column";
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([(id.into(), StateSchema::BubbleColumn)]),
            block_entities: BTreeMap::new(),
        };
        assert_eq!(
            StateSchema::BubbleColumn.default_properties()["drag"],
            "true"
        );
        for value in ["true", "false"] {
            assert!(
                registry.is_canonical_state(id, &BTreeMap::from([("drag".into(), value.into())]))
            );
        }
        assert!(!registry.is_canonical_state(id, &BTreeMap::new()));
        assert!(
            !registry.is_canonical_state(id, &BTreeMap::from([("drag".into(), "invalid".into())]))
        );
        assert!(!registry.is_canonical_state(
            id,
            &BTreeMap::from([
                ("drag".into(), "true".into()),
                ("extra".into(), "true".into()),
            ])
        ));
    }

    #[test]
    fn crops_and_farmland_resolve_and_validate_state_boundaries() {
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([
                ("minecraft:wheat".into(), StateSchema::Age7),
                ("minecraft:beetroots".into(), StateSchema::BerryBush),
                ("minecraft:farmland".into(), StateSchema::Farmland),
            ]),
            block_entities: BTreeMap::new(),
        };
        for (id, property, max) in [
            ("minecraft:wheat", "age", 7),
            ("minecraft:beetroots", "age", 3),
            ("minecraft:farmland", "moisture", 7),
        ] {
            let input = serde_json::json!({"id":id, "properties":{(property):max.to_string()}});
            let (_, state) = registry.resolve(&input).unwrap();
            assert_eq!(state[property], max.to_string());
            assert!(registry.is_canonical_state(id, &state));
            let invalid =
                serde_json::json!({"id":id, "properties":{(property):(max + 1).to_string()}});
            let (_, fallback) = registry.resolve(&invalid).unwrap();
            assert_eq!(fallback[property], "0");
            assert!(!registry.is_canonical_state(
                id,
                &BTreeMap::from([(property.into(), (max + 1).to_string())]),
            ));
        }
    }

    #[test]
    fn button_properties_reject_incomplete_or_invalid_states() {
        let id = "minecraft:oak_button";
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([(id.into(), StateSchema::Button)]),
            block_entities: BTreeMap::new(),
        };
        let mut state = StateSchema::Button.default_properties();
        assert!(registry.is_canonical_state(id, &state));
        state.insert("face".into(), "floor".into());
        state.insert("powered".into(), "true".into());
        assert!(registry.is_canonical_state(id, &state));
        state.insert("facing".into(), "up".into());
        assert!(!registry.is_canonical_state(id, &state));
        state.remove("facing");
        assert!(!registry.is_canonical_state(id, &state));
    }

    #[test]
    fn rail_schemas_validate_shapes_power_and_waterlogging() {
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([
                ("minecraft:rail".into(), StateSchema::Rail),
                ("minecraft:powered_rail".into(), StateSchema::PoweredRail),
            ]),
            block_entities: BTreeMap::new(),
        };
        let mut rail = StateSchema::Rail.default_properties();
        rail.insert("shape".into(), "north_east".into());
        assert!(registry.is_canonical_state("minecraft:rail", &rail));
        let mut powered = StateSchema::PoweredRail.default_properties();
        powered.insert("shape".into(), "north_east".into());
        assert!(!registry.is_canonical_state("minecraft:powered_rail", &powered));
        powered.insert("shape".into(), "ascending_east".into());
        assert!(registry.is_canonical_state("minecraft:powered_rail", &powered));
        powered.remove("powered");
        assert!(!registry.is_canonical_state("minecraft:powered_rail", &powered));
    }

    #[test]
    fn waterlogged_axis_rotation_preserves_water() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:iron_chain".into(), StateSchema::WaterloggedAxis)]),
            block_entities: BTreeMap::new(),
        };
        let properties = BTreeMap::from([
            ("axis".into(), "x".into()),
            ("waterlogged".into(), "true".into()),
        ]);
        let rotated = registry
            .transform_template_state(
                "minecraft:iron_chain",
                &properties,
                Mirror::None,
                Rotation::Clockwise90,
            )
            .unwrap();
        assert_eq!(rotated["axis"], "z");
        assert_eq!(rotated["waterlogged"], "true");
        let mut invalid = properties;
        invalid.insert("waterlogged".into(), "invalid".into());
        assert!(!registry.is_canonical_state("minecraft:iron_chain", &invalid));
    }

    #[test]
    fn template_state_transform_preserves_java_stair_mirror_asymmetry() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:stairs".into(), StateSchema::Stairs)]),
            block_entities: BTreeMap::new(),
        };
        let mut state = StateSchema::Stairs.default_properties();
        state.insert("facing".into(), "east".into());
        state.insert("shape".into(), "inner_left".into());
        let transformed = registry
            .transform_template_state(
                "minecraft:stairs",
                &state,
                Mirror::FrontBack,
                Rotation::None,
            )
            .unwrap();
        assert_eq!(transformed["facing"], "west");
        assert_eq!(transformed["shape"], "inner_left");
        state.insert("shape".into(), "outer_left".into());
        let transformed = registry
            .transform_template_state(
                "minecraft:stairs",
                &state,
                Mirror::FrontBack,
                Rotation::None,
            )
            .unwrap();
        assert_eq!(transformed["shape"], "outer_right");
        state.insert("shape".into(), "invalid".into());
        assert!(
            registry
                .transform_template_state("minecraft:stairs", &state, Mirror::None, Rotation::None)
                .is_err()
        );
    }

    #[test]
    fn slab_properties_and_transform_preserve_shape_and_water() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:deepslate_tile_slab".into(), StateSchema::Slab)]),
            block_entities: BTreeMap::new(),
        };
        let id = "minecraft:deepslate_tile_slab";
        assert_eq!(
            registry.default_properties(id).unwrap(),
            BTreeMap::from([
                ("type".into(), "bottom".into()),
                ("waterlogged".into(), "false".into())
            ])
        );
        for kind in ["top", "bottom", "double"] {
            for wet in ["false", "true"] {
                let state = BTreeMap::from([
                    ("type".into(), kind.into()),
                    ("waterlogged".into(), wet.into()),
                ]);
                assert_eq!(
                    registry
                        .transform_template_state(
                            id,
                            &state,
                            Mirror::LeftRight,
                            Rotation::Clockwise90
                        )
                        .unwrap(),
                    state
                );
            }
        }
        assert_eq!(registry.command_property(id, "type", "invalid"), None);
    }

    #[test]
    fn template_axis_rotation_preserves_vertical_and_swaps_horizontal_axes() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:deepslate".into(), StateSchema::Axis)]),
            block_entities: BTreeMap::new(),
        };
        for (axis, rotation, expected) in [
            ("x", Rotation::Clockwise90, "z"),
            ("z", Rotation::Counterclockwise90, "x"),
            ("x", Rotation::Clockwise180, "x"),
            ("y", Rotation::Clockwise90, "y"),
        ] {
            let state = BTreeMap::from([("axis".into(), axis.into())]);
            let transformed = registry
                .transform_template_state(
                    "minecraft:deepslate",
                    &state,
                    Mirror::FrontBack,
                    rotation,
                )
                .unwrap();
            assert_eq!(transformed["axis"], expected);
        }
        let invalid = BTreeMap::from([("axis".into(), "invalid".into())]);
        assert!(
            registry
                .transform_template_state(
                    "minecraft:deepslate",
                    &invalid,
                    Mirror::None,
                    Rotation::Clockwise90
                )
                .is_err()
        );
    }

    #[test]
    fn identity_template_transform_preserves_verified_non_directional_states() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:water".into(), StateSchema::Liquid)]),
            block_entities: BTreeMap::new(),
        };
        let water = BTreeMap::from([("level".into(), "7".into())]);
        assert_eq!(
            registry
                .transform_template_state("minecraft:water", &water, Mirror::None, Rotation::None)
                .unwrap(),
            water
        );
        let invalid = BTreeMap::from([("level".into(), "99".into())]);
        assert!(
            registry
                .transform_template_state("minecraft:water", &invalid, Mirror::None, Rotation::None)
                .is_err()
        );
        assert_eq!(
            registry
                .transform_template_state(
                    "minecraft:water",
                    &water,
                    Mirror::LeftRight,
                    Rotation::Clockwise90
                )
                .unwrap(),
            water
        );
    }

    const REPORT: &str = r#"{
      "minecraft:stone":{"states":[{"id":1,"default":true}]},
      "minecraft:grass_block":{"properties":{"snowy":["true","false"]},
        "states":[{"id":2,"properties":{"snowy":"true"}},{"id":3,"default":true,"properties":{"snowy":"false"}}]}
    }"#;

    #[test]
    fn stateless_registry_rejects_missing_and_malformed_classes() {
        assert!(GeneratedBlockRegistry::load(|_| Ok(None)).is_err());
        assert!(GeneratedBlockRegistry::load(|_| Ok(Some(vec![0xca, 0xfe, 0xba, 0xbe]))).is_err());
    }

    #[test]
    fn canonical_state_requires_every_valid_property() {
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([
                ("minecraft:stone".into(), StateSchema::Stateless),
                ("minecraft:water".into(), StateSchema::Liquid),
                ("minecraft:oak_fence".into(), StateSchema::Fence),
                ("minecraft:spruce_stairs".into(), StateSchema::Stairs),
            ]),
            block_entities: BTreeMap::new(),
        };
        assert!(registry.is_canonical_state("minecraft:stone", &BTreeMap::new()));
        assert!(!registry.is_canonical_state("minecraft:water", &BTreeMap::new()));
        assert!(registry.is_canonical_state(
            "minecraft:water",
            &BTreeMap::from([("level".into(), "15".into())])
        ));
        assert!(!registry.is_canonical_state(
            "minecraft:water",
            &BTreeMap::from([("level".into(), "16".into())])
        ));
        assert!(!registry.is_canonical_state(
            "minecraft:water",
            &BTreeMap::from([("level".into(), "01".into())])
        ));
        assert!(!registry.is_canonical_state("example:stone", &BTreeMap::new()));
        let mut fence = StateSchema::Fence.default_properties();
        assert!(registry.is_canonical_state("minecraft:oak_fence", &fence));
        fence.insert("north".into(), "yes".into());
        assert!(!registry.is_canonical_state("minecraft:oak_fence", &fence));
        let mut stairs = StateSchema::Stairs.default_properties();
        stairs.insert("shape".into(), "outer_left".into());
        assert!(registry.is_canonical_state("minecraft:spruce_stairs", &stairs));
        stairs.remove("half");
        assert!(!registry.is_canonical_state("minecraft:spruce_stairs", &stairs));
    }

    #[test]
    fn brushable_states_cover_dusted_range_and_ignore_rotation() {
        use crate::structure_transform::{Mirror, Rotation};
        let registry = GeneratedBlockRegistry {
            states: BTreeMap::from([("minecraft:suspicious_sand".into(), StateSchema::Dusted)]),
            block_entities: BTreeMap::new(),
        };
        for value in 0..=3 {
            let state = BTreeMap::from([("dusted".into(), value.to_string())]);
            assert!(registry.is_canonical_state("minecraft:suspicious_sand", &state));
            assert_eq!(
                registry
                    .transform_template_state(
                        "minecraft:suspicious_sand",
                        &state,
                        Mirror::FrontBack,
                        Rotation::Clockwise90
                    )
                    .unwrap(),
                state
            );
        }
        assert!(!registry.is_canonical_state(
            "minecraft:suspicious_sand",
            &BTreeMap::from([("dusted".into(), "4".into())])
        ));
    }

    #[test]
    fn java_decimal_handles_signs_unicode_and_integer_limits() {
        assert_eq!(java_decimal("+٠٧"), Some(7));
        assert_eq!(java_decimal("-٠"), Some(0));
        assert_eq!(java_decimal("2147483647"), Some(i32::MAX));
        assert_eq!(java_decimal("-2147483648"), Some(i32::MIN));
        for value in ["", "+", "-", "2147483648", "-2147483649", "1 ", "²", "𝟟"] {
            assert_eq!(java_decimal(value), None, "{value}");
        }
    }

    #[test]
    fn report_requires_a_single_complete_valid_default() {
        let defaults = parse_report(REPORT.as_bytes()).unwrap();
        assert!(defaults["minecraft:stone"].is_empty());
        assert_eq!(defaults["minecraft:grass_block"]["snowy"], "false");
        for invalid in [
            r#"{"minecraft:x":{"states":[{"id":1}]}}"#,
            r#"{"minecraft:x":{"states":[{"default":true},{"default":true}]}}"#,
            r#"{"minecraft:x":{"properties":{"p":["a"]},"states":[{"default":true}]}}"#,
            r#"{"minecraft:x":{"properties":{"p":["a"]},"states":[{"default":true,"properties":{"p":"b"}}]}}"#,
        ] {
            assert!(parse_report(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn cache_checks_version_client_and_report_hash() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blocks.json"), REPORT).unwrap();
        let report_sha1 = format!("{:x}", Sha1::digest(REPORT.as_bytes()));
        let metadata = format!(
            r#"{{"report_format":1,"game_version":"26.3","data_version":5023,"client_sha1":"abc","report_sha1":"{report_sha1}"}}"#
        );
        std::fs::write(dir.path().join("metadata.json"), metadata).unwrap();
        assert!(load_for_hash(dir.path(), "abc").is_ok());
        assert!(load_for_hash(dir.path(), "different").is_err());
        std::fs::write(dir.path().join("blocks.json"), b"{}").unwrap();
        assert!(load_for_hash(dir.path(), "abc").is_err());
    }
}
