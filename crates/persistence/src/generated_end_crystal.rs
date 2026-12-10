//! Serialize a newly generated Java 26.3 End crystal without saving a world.
use anyhow::{Result, ensure};
use native_resources::end_spike_feature::EndSpikeCrystal;

use crate::nbt::{Tag, TagType};

/// The caller supplies the generated UUID and must still validate entity
/// ownership, collisions, chunk completeness and the rest of the world save.
pub fn encode(crystal: &EndSpikeCrystal, uuid: [i32; 4]) -> Result<Tag> {
    ensure!(
        crystal.position.iter().all(|value| value.is_finite()) && crystal.yaw.is_finite(),
        "non-finite End crystal position or rotation"
    );
    let doubles = |values: &[f64]| Tag::List {
        element_type: TagType::Double,
        values: values.iter().copied().map(Tag::Double).collect(),
    };
    let mut fields = vec![
        ("id".into(), Tag::String("minecraft:end_crystal".into())),
        ("Air".into(), Tag::Short(300)),
        ("Fire".into(), Tag::Short(0)),
        (
            "Invulnerable".into(),
            Tag::Byte(i8::from(crystal.invulnerable)),
        ),
        ("Motion".into(), doubles(&[0.0, 0.0, 0.0])),
        ("OnGround".into(), Tag::Byte(0)),
        ("PortalCooldown".into(), Tag::Int(0)),
        ("Pos".into(), doubles(&crystal.position)),
        (
            "Rotation".into(),
            Tag::List {
                element_type: TagType::Float,
                values: vec![Tag::Float(crystal.yaw), Tag::Float(0.0)],
            },
        ),
        ("ShowBottom".into(), Tag::Byte(1)),
        ("UUID".into(), Tag::IntArray(uuid.to_vec())),
        ("fall_distance".into(), Tag::Double(0.0)),
    ];
    if let Some(target) = crystal.beam_target {
        fields.push(("beam_target".into(), Tag::IntArray(target.to_vec())));
    }
    Ok(Tag::Compound(fields))
}
