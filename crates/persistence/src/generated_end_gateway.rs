//! Encode generation-time Java 26.3 End gateway block entities.
//!
//! These records do not establish that a chunk or world is safe to save.
use crate::nbt::Tag;

/// A ProtoChunk placeholder created before the feature requests the entity.
pub fn pending(position: [i32; 3]) -> Tag {
    Tag::Compound(vec![
        ("id".into(), Tag::String("DUMMY".into())),
        ("x".into(), Tag::Int(position[0])),
        ("y".into(), Tag::Int(position[1])),
        ("z".into(), Tag::Int(position[2])),
    ])
}

/// A newly created gateway after an optional feature exit is applied.
/// The exact flag has no effect until an exit is supplied.
pub fn live(position: [i32; 3], exit: Option<[i32; 3]>, exact: bool) -> Tag {
    let mut fields = vec![
        ("id".into(), Tag::String("minecraft:end_gateway".into())),
        ("x".into(), Tag::Int(position[0])),
        ("y".into(), Tag::Int(position[1])),
        ("z".into(), Tag::Int(position[2])),
        ("Age".into(), Tag::Long(0)),
        ("components".into(), Tag::Compound(Vec::new())),
    ];
    if let Some(exit) = exit {
        fields.push(("exit_portal".into(), Tag::IntArray(exit.to_vec())));
        if exact {
            fields.push(("ExactTeleport".into(), Tag::Byte(1)));
        }
    }
    Tag::Compound(fields)
}
