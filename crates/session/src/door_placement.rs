//! Placement states for the built-in Java 26.3 doors and trapdoors.

use glam::{DVec3, IVec3};
use native_world::{
    collision::{block_shape, door_open, is_full_cube},
    loaded::BlockState,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DoorItem {
    Door,
    Trapdoor,
}

/// A data pack cannot register a new block type, so accept only verified
/// built-in door families. Unknown names must not be interpreted as wood.
pub fn item_kind(id: &str) -> Option<DoorItem> {
    let id = id.strip_prefix("minecraft:")?;
    let (family, kind) = if let Some(family) = id.strip_suffix("_trapdoor") {
        (family, DoorItem::Trapdoor)
    } else {
        (id.strip_suffix("_door")?, DoorItem::Door)
    };
    let wooden = native_core::wood::Planks::ALL.into_iter().any(|wood| {
        wood.id()
            .strip_prefix("minecraft:")
            .and_then(|name| name.strip_suffix("_planks"))
            == Some(family)
    });
    (wooden
        || matches!(
            family,
            "iron"
                | "copper"
                | "exposed_copper"
                | "weathered_copper"
                | "oxidized_copper"
                | "waxed_copper"
                | "waxed_exposed_copper"
                | "waxed_weathered_copper"
                | "waxed_oxidized_copper"
        ))
    .then_some(kind)
}

fn horizontal(direction: IVec3) -> bool {
    matches!(direction, IVec3::NEG_Z | IVec3::Z | IVec3::NEG_X | IVec3::X)
}

fn name(direction: IVec3) -> Option<&'static str> {
    match direction {
        IVec3::NEG_Z => Some("north"),
        IVec3::Z => Some("south"),
        IVec3::NEG_X => Some("west"),
        IVec3::X => Some("east"),
        _ => None,
    }
}

/// The clicked position is the target block, and `look` is the player's
/// horizontal viewing direction. Neighbors are offsets from that target.
pub fn door<'a>(
    item: &str,
    look: IVec3,
    target: IVec3,
    hit: DVec3,
    powered: bool,
    mut neighbor: impl FnMut(IVec3) -> Option<&'a BlockState>,
) -> Option<BlockState> {
    if item_kind(item) != Some(DoorItem::Door) || !horizontal(look) || !hit.is_finite() {
        return None;
    }
    let right = IVec3::new(-look.z, 0, look.x);
    let left = -right;
    let left_low = neighbor(left)?;
    let left_high = neighbor(left + IVec3::Y)?;
    let right_low = neighbor(right)?;
    let right_high = neighbor(right + IVec3::Y)?;
    let full = |state: &BlockState| block_shape(state).map(|shape| is_full_cube(&shape));
    let score = i32::from(full(right_low)?) + i32::from(full(right_high)?)
        - i32::from(full(left_low)?)
        - i32::from(full(left_high)?);
    let lower_door = |state: &BlockState| -> Option<bool> {
        if state.name.ends_with("_door") && door_open(state).is_none() {
            return None;
        }
        Some(
            door_open(state).is_some()
                && state.properties.get("half").map(String::as_str) == Some("lower"),
        )
    };
    let left_door = lower_door(left_low)?;
    let right_door = lower_door(right_low)?;
    let hinge_right = if (left_door && !right_door) || score > 0 {
        true
    } else if (right_door && !left_door) || score < 0 {
        false
    } else {
        let x = hit.x - f64::from(target.x);
        let z = hit.z - f64::from(target.z);
        (look.x < 0 && z < 0.5)
            || (look.x > 0 && z > 0.5)
            || (look.z < 0 && x > 0.5)
            || (look.z > 0 && x < 0.5)
    };
    Some(BlockState {
        name: item.into(),
        properties: [
            ("facing", name(look)?),
            ("half", "lower"),
            ("hinge", if hinge_right { "right" } else { "left" }),
            ("open", if powered { "true" } else { "false" }),
            ("powered", if powered { "true" } else { "false" }),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect(),
    })
}

/// Choose trapdoor facing, half, water and power from the placement context.
pub fn trapdoor(
    item: &str,
    look: IVec3,
    face: IVec3,
    replace_clicked: bool,
    target_y: i32,
    hit_y: f64,
    water_source: bool,
    powered: bool,
) -> Option<BlockState> {
    if item_kind(item) != Some(DoorItem::Trapdoor)
        || !horizontal(look)
        || !matches!(
            face,
            IVec3::NEG_Y | IVec3::Y | IVec3::NEG_Z | IVec3::Z | IVec3::NEG_X | IVec3::X
        )
        || !hit_y.is_finite()
    {
        return None;
    }
    let (facing, top) = if replace_clicked || face.y != 0 {
        (-look, face != IVec3::Y)
    } else {
        (face, hit_y - f64::from(target_y) > 0.5)
    };
    Some(BlockState {
        name: item.into(),
        properties: [
            ("facing", name(facing)?),
            ("half", if top { "top" } else { "bottom" }),
            ("open", if powered { "true" } else { "false" }),
            ("powered", if powered { "true" } else { "false" }),
            ("waterlogged", if water_source { "true" } else { "false" }),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect(),
    })
}
