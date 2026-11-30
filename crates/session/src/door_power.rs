//! Java 26.3 door and trapdoor redstone neighbor callbacks.

use native_world::{collision, loaded::BlockState};

#[derive(Debug, Eq, PartialEq)]
pub struct DoorPower {
    pub state: BlockState,
    /// Sound is absent when a manually changed opening already matches power.
    pub sound: Option<&'static str>,
    /// Both block families emit a game event when their opening changes.
    pub game_event: Option<&'static str>,
    /// A waterlogged trapdoor schedules water after its powered state changes.
    pub waterlogged: bool,
}

/// `powered` is the OR of both door halves' neighboring signals, or the
/// trapdoor's signal. Java ignores same-block notifications for doors only.
pub fn evaluate(state: &BlockState, powered: bool, same_source_block: bool) -> Option<DoorPower> {
    let (open, waterlogged, door) = if let Some((open, wet)) = collision::trapdoor_state(state) {
        (open, wet, false)
    } else {
        (collision::door_open(state)?, false, true)
    };
    if door && same_source_block {
        return None;
    }
    let current_power = match state.properties.get("powered")?.as_str() {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    if current_power == powered {
        return None;
    }
    let changed_open = open != powered;
    let sound = if changed_open {
        Some(crate::door_use::sound(state, powered)?)
    } else {
        None
    };
    let game_event = changed_open.then_some(if powered {
        "minecraft:block_open"
    } else {
        "minecraft:block_close"
    });
    let mut next = state.clone();
    next.properties
        .insert("powered".into(), powered.to_string());
    next.properties.insert("open".into(), powered.to_string());
    Some(DoorPower {
        state: next,
        sound,
        game_event,
        waterlogged,
    })
}
