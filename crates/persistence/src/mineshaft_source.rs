//! Preserve a saved mineshaft start when corridor spawners are placed.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use native_resources::packs::ResourceId;

use crate::{
    nbt::{Tag, TagType},
    world::ChunkPos,
};

/// Indices of corridor pieces whose spider-spawner state changed from false
/// to true during an independently validated feature pass.
#[derive(Clone, Debug)]
pub struct SavedMineshaftChange {
    pub structure_id: ResourceId,
    pub spawner_pieces: Vec<usize>,
}

fn field<'a>(value: &'a Tag, name: &str) -> Result<&'a Tag> {
    let Tag::Compound(fields) = value else {
        bail!("mineshaft value is not a compound")
    };
    let mut found = fields.iter().filter(|(key, _)| key.matches(name));
    let (_, value) = found.next().with_context(|| format!("missing {name}"))?;
    ensure!(found.next().is_none(), "duplicate {name}");
    Ok(value)
}

fn field_mut<'a>(value: &'a mut Tag, name: &str) -> Result<&'a mut Tag> {
    let Tag::Compound(fields) = value else {
        bail!("mineshaft value is not a compound")
    };
    let mut found = fields.iter_mut().filter(|(key, _)| key.matches(name));
    let (_, value) = found.next().with_context(|| format!("missing {name}"))?;
    ensure!(found.next().is_none(), "duplicate {name}");
    Ok(value)
}

fn integer(value: &Tag, name: &str) -> Result<i32> {
    match field(value, name)? {
        Tag::Int(value) => Ok(*value),
        _ => bail!("invalid {name}"),
    }
}

fn validate_corridor(piece: &Tag) -> Result<()> {
    let Tag::Compound(fields) = piece else {
        bail!("mineshaft piece is not a compound")
    };
    const NAMES: [&str; 9] = ["id", "BB", "O", "GD", "MST", "hr", "sc", "hps", "Num"];
    ensure!(
        fields.len() == NAMES.len()
            && NAMES
                .iter()
                .all(|name| fields.iter().filter(|(key, _)| key.matches(name)).count() == 1),
        "corridor has unknown, missing or duplicate fields"
    );
    ensure!(
        matches!(field(piece, "id")?, Tag::String(id) if id.matches("minecraft:mscorridor"))
            && matches!(field(piece, "hr")?, Tag::Byte(0))
            && matches!(field(piece, "sc")?, Tag::Byte(1))
            && matches!(field(piece, "hps")?, Tag::Byte(0))
            && matches!(integer(piece, "MST")?, 0 | 1)
            && (1..=9).contains(&integer(piece, "GD")?),
        "invalid corridor spawner state"
    );
    let orientation = integer(piece, "O")?;
    let sections = integer(piece, "Num")?;
    ensure!(
        (0..=3).contains(&orientation) && (1..=4).contains(&sections),
        "invalid corridor orientation or section count"
    );
    let Tag::IntArray(bounds) = field(piece, "BB")? else {
        bail!("invalid corridor bounds")
    };
    ensure!(bounds.len() == 6, "invalid corridor bounds length");
    let size = |axis: usize| i64::from(bounds[axis + 3]) - i64::from(bounds[axis]) + 1;
    let axis = if matches!(orientation, 0 | 2) { 2 } else { 0 };
    ensure!(
        size(axis) == i64::from(sections) * 5 && size(2 - axis) == 3 && size(1) == 3,
        "invalid corridor bounds"
    );
    Ok(())
}

/// Draft only the selected `hps` flags while preserving the original source.
/// This does not establish terrain, entity or live-state save eligibility.
pub fn draft_saved_mineshaft_start(
    original: &Tag,
    position: ChunkPos,
    change: &SavedMineshaftChange,
) -> Result<Tag> {
    let name = format!(
        "{}:{}",
        change.structure_id.namespace, change.structure_id.path
    );
    ensure!(
        ResourceId::parse(&name)? == change.structure_id
            && matches!(field(original, "id")?, Tag::String(id) if id.matches(&name))
            && integer(original, "ChunkX")? == position.x
            && integer(original, "ChunkZ")? == position.z,
        "saved mineshaft identity or source differs"
    );
    integer(original, "references")?;
    let Tag::List {
        element_type: TagType::Compound,
        values,
    } = field(original, "Children")?
    else {
        bail!("saved mineshaft pieces are missing")
    };
    ensure!(
        !change.spawner_pieces.is_empty(),
        "no corridor changes provided"
    );
    let mut seen = BTreeSet::new();
    for &index in &change.spawner_pieces {
        ensure!(seen.insert(index), "duplicate corridor change");
        validate_corridor(
            values
                .get(index)
                .context("corridor index is out of range")?,
        )?;
    }

    let mut draft = original.clone();
    let Tag::List { values, .. } = field_mut(&mut draft, "Children")? else {
        unreachable!("children were validated")
    };
    for &index in &change.spawner_pieces {
        *field_mut(&mut values[index], "hps")? = Tag::Byte(1);
    }
    Ok(draft)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corridor(orientation: i32, sections: i32, placed: bool) -> Tag {
        let (x, z) = if matches!(orientation, 0 | 2) {
            (2, sections * 5 - 1)
        } else {
            (sections * 5 - 1, 2)
        };
        Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:mscorridor".into())),
            ("BB".into(), Tag::IntArray(vec![0, 4, 0, x, 6, z])),
            ("O".into(), Tag::Int(orientation)),
            ("GD".into(), Tag::Int(2)),
            ("MST".into(), Tag::Int(1)),
            ("hr".into(), Tag::Byte(0)),
            ("sc".into(), Tag::Byte(1)),
            ("hps".into(), Tag::Byte(i8::from(placed))),
            ("Num".into(), Tag::Int(sections)),
        ])
    }

    fn fixture() -> (Tag, SavedMineshaftChange) {
        (
            Tag::Compound(vec![
                ("id".into(), Tag::String("example:mine".into())),
                ("ChunkX".into(), Tag::Int(-2)),
                ("ChunkZ".into(), Tag::Int(3)),
                ("references".into(), Tag::Int(4)),
                ("future".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
                (
                    "Children".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![
                            corridor(0, 1, false),
                            corridor(1, 2, true),
                            corridor(2, 4, false),
                        ],
                    },
                ),
            ]),
            SavedMineshaftChange {
                structure_id: ResourceId::parse("example:mine").unwrap(),
                spawner_pieces: vec![0, 2],
            },
        )
    }

    fn children(value: &mut Tag) -> &mut Vec<Tag> {
        let Tag::List { values, .. } = field_mut(value, "Children").unwrap() else {
            unreachable!()
        };
        values
    }

    #[test]
    fn draft_preserves_every_other_field_and_existing_spawners() -> Result<()> {
        let (original, change) = fixture();
        let snapshot = original.clone();
        let mut expected = original.clone();
        for index in [0, 2] {
            *field_mut(&mut children(&mut expected)[index], "hps")? = Tag::Byte(1);
        }
        let draft = draft_saved_mineshaft_start(&original, ChunkPos { x: -2, z: 3 }, &change)?;
        assert!(draft.exact_eq(&expected));
        assert!(original.exact_eq(&snapshot));
        Ok(())
    }

    #[test]
    fn validates_all_orientations_and_refuses_ambiguous_changes() -> Result<()> {
        let position = ChunkPos { x: -2, z: 3 };
        let (original, mut change) = fixture();
        for orientation in 0..=3 {
            for sections in 1..=4 {
                let mut input = original.clone();
                children(&mut input)[0] = corridor(orientation, sections, false);
                change.spawner_pieces = vec![0];
                draft_saved_mineshaft_start(&input, position, &change)?;
            }
        }
        for (name, invalid) in [
            ("id", Tag::String("minecraft:msstairs".into())),
            ("O", Tag::Int(4)),
            ("GD", Tag::Int(0)),
            ("MST", Tag::Int(2)),
            ("hr", Tag::Byte(1)),
            ("sc", Tag::Byte(0)),
            ("hps", Tag::Byte(1)),
            ("Num", Tag::Int(0)),
            ("BB", Tag::IntArray(vec![0, 4, 0, 1, 6, 4])),
        ] {
            let mut input = original.clone();
            *field_mut(&mut children(&mut input)[0], name)? = invalid;
            let snapshot = input.clone();
            assert!(
                draft_saved_mineshaft_start(&input, position, &change).is_err(),
                "{name}"
            );
            assert!(input.exact_eq(&snapshot));
        }
        let mut unsupported = original.clone();
        let Tag::Compound(fields) = &mut children(&mut unsupported)[0] else {
            unreachable!()
        };
        fields.push(("future".into(), Tag::Byte(1)));
        assert!(draft_saved_mineshaft_start(&unsupported, position, &change).is_err());
        for indices in [vec![], vec![0, 0], vec![0, 1], vec![0, 3]] {
            change.spawner_pieces = indices;
            assert!(draft_saved_mineshaft_start(&original, position, &change).is_err());
        }
        change.spawner_pieces = vec![0];
        assert!(draft_saved_mineshaft_start(&original, ChunkPos { x: 0, z: 0 }, &change).is_err());
        change.structure_id = ResourceId::parse("example:other")?;
        assert!(draft_saved_mineshaft_start(&original, position, &change).is_err());
        Ok(())
    }
}
