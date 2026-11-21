//! IDs of block ticks whose simulation and persistence share the same rules.

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum InertBlockKind {
    Air,
    Cave,
    Void,
    Stone,
    Melon,
}

impl InertBlockKind {
    pub const ALL: [Self; 5] = [Self::Air, Self::Cave, Self::Void, Self::Stone, Self::Melon];

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "minecraft:air" | "air" => Some(Self::Air),
            "minecraft:cave_air" | "cave_air" => Some(Self::Cave),
            "minecraft:void_air" | "void_air" => Some(Self::Void),
            "minecraft:stone" | "stone" => Some(Self::Stone),
            "minecraft:melon" | "melon" => Some(Self::Melon),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Air => "minecraft:air",
            Self::Cave => "minecraft:cave_air",
            Self::Void => "minecraft:void_air",
            Self::Stone => "minecraft:stone",
            Self::Melon => "minecraft:melon",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SpeleothemKind {
    Dripstone,
    Sulfur,
}

impl SpeleothemKind {
    pub const ALL: [Self; 2] = [Self::Dripstone, Self::Sulfur];

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "minecraft:pointed_dripstone" => Some(Self::Dripstone),
            "minecraft:sulfur_spike" => Some(Self::Sulfur),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Dripstone => "minecraft:pointed_dripstone",
            Self::Sulfur => "minecraft:sulfur_spike",
        }
    }
}
