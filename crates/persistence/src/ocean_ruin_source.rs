//! Preserve saved ocean-ruin metadata when individual pieces are realigned.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use native_resources::{
    packs::ResourceId,
    structure_transform::{Mirror, Rotation, bounding_box},
};

use crate::{
    nbt::{Tag, TagType},
    world::ChunkPos,
};

/// A new height selected for one ordered piece by a validated feature pass.
#[derive(Clone, Debug)]
pub struct SavedOceanRuinPieceMove {
    pub index: usize,
    pub template_size: [i32; 3],
    pub new_y: i32,
}

/// All changed pieces in one original captured structure start.
#[derive(Clone, Debug)]
pub struct SavedOceanRuinMove {
    pub structure_id: ResourceId,
    pub pieces: Vec<SavedOceanRuinPieceMove>,
}

fn field<'a>(value: &'a Tag, name: &str) -> Result<&'a Tag> {
    let Tag::Compound(fields) = value else {
        bail!("ocean ruin value is not a compound")
    };
    let mut found = fields.iter().filter(|(key, _)| key.matches(name));
    let (_, value) = found.next().with_context(|| format!("missing {name}"))?;
    ensure!(found.next().is_none(), "duplicate {name}");
    Ok(value)
}

fn field_mut<'a>(value: &'a mut Tag, name: &str) -> Result<&'a mut Tag> {
    let Tag::Compound(fields) = value else {
        bail!("ocean ruin value is not a compound")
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

fn text(value: &Tag, name: &str) -> Result<String> {
    match field(value, name)? {
        Tag::String(value) => String::from_utf16(&value.0).context("invalid ocean ruin text"),
        _ => bail!("invalid {name}"),
    }
}

fn moved_bounds(piece: &Tag, change: &SavedOceanRuinPieceMove) -> Result<[i32; 6]> {
    let Tag::Compound(fields) = piece else {
        bail!("ocean ruin piece is not a compound")
    };
    const NAMES: [&str; 12] = [
        "id",
        "BB",
        "O",
        "GD",
        "TPX",
        "TPY",
        "TPZ",
        "Template",
        "Rot",
        "Integrity",
        "BiomeType",
        "IsLarge",
    ];
    ensure!(
        fields.len() == NAMES.len()
            && NAMES
                .iter()
                .all(|name| fields.iter().filter(|(key, _)| key.matches(name)).count() == 1),
        "ocean ruin piece has unknown, missing or duplicate fields"
    );
    ensure!(
        text(piece, "id")? == "minecraft:orp"
            && integer(piece, "O")? == 2
            && integer(piece, "GD")? == 0
            && matches!(field(piece, "IsLarge")?, Tag::Byte(0 | 1))
            && matches!(text(piece, "BiomeType")?.as_str(), "WARM" | "COLD"),
        "invalid ocean ruin piece state"
    );
    let Tag::Float(integrity) = field(piece, "Integrity")? else {
        bail!("invalid ocean ruin integrity")
    };
    ensure!(
        integrity.is_finite() && (0.0..=1.0).contains(integrity),
        "invalid ocean ruin integrity"
    );
    let template = text(piece, "Template")?;
    let template_id = ResourceId::parse(&template)?;
    ensure!(
        format!("{}:{}", template_id.namespace, template_id.path) == template,
        "noncanonical ocean ruin template identifier"
    );
    let rotation = match text(piece, "Rot")?.as_str() {
        "NONE" => Rotation::None,
        "CLOCKWISE_90" => Rotation::Clockwise90,
        "CLOCKWISE_180" => Rotation::Clockwise180,
        "COUNTERCLOCKWISE_90" => Rotation::Counterclockwise90,
        _ => bail!("invalid ocean ruin rotation"),
    };
    ensure!(
        change.template_size.iter().all(|size| *size > 0),
        "invalid ocean ruin template size"
    );
    let mut position = [
        integer(piece, "TPX")?,
        integer(piece, "TPY")?,
        integer(piece, "TPZ")?,
    ];
    ensure!(
        position[1] != change.new_y,
        "ocean ruin height did not change"
    );
    let before = bounding_box(
        change.template_size,
        position,
        Mirror::None,
        rotation,
        [0; 3],
    )?;
    let Tag::IntArray(bounds) = field(piece, "BB")? else {
        bail!("invalid ocean ruin bounds")
    };
    let expected: Vec<_> = before.min.into_iter().chain(before.max).collect();
    ensure!(
        bounds == &expected,
        "ocean ruin bounds differ from its template"
    );
    position[1] = change.new_y;
    let after = bounding_box(
        change.template_size,
        position,
        Mirror::None,
        rotation,
        [0; 3],
    )?;
    Ok([
        after.min[0],
        after.min[1],
        after.min[2],
        after.max[0],
        after.max[1],
        after.max[2],
    ])
}

/// Change only selected piece heights and bounds in a source-preserving NBT
/// draft. The caller must independently validate all other generation effects.
pub fn draft_saved_ocean_ruin_start(
    original: &Tag,
    position: ChunkPos,
    change: &SavedOceanRuinMove,
) -> Result<Tag> {
    let name = format!(
        "{}:{}",
        change.structure_id.namespace, change.structure_id.path
    );
    ensure!(
        ResourceId::parse(&name)? == change.structure_id
            && text(original, "id")? == name
            && integer(original, "ChunkX")? == position.x
            && integer(original, "ChunkZ")? == position.z,
        "saved ocean ruin identity or source differs"
    );
    integer(original, "references")?;
    let Tag::List {
        element_type: TagType::Compound,
        values,
    } = field(original, "Children")?
    else {
        bail!("saved ocean ruin pieces are missing")
    };
    ensure!(!change.pieces.is_empty(), "no ocean ruin moves provided");
    let mut seen = BTreeSet::new();
    let mut updates = Vec::with_capacity(change.pieces.len());
    for movement in &change.pieces {
        ensure!(
            seen.insert(movement.index),
            "duplicate ocean ruin piece move"
        );
        let piece = values
            .get(movement.index)
            .context("ocean ruin index is out of range")?;
        updates.push((
            movement.index,
            movement.new_y,
            moved_bounds(piece, movement)?,
        ));
    }

    let mut draft = original.clone();
    let Tag::List { values, .. } = field_mut(&mut draft, "Children")? else {
        unreachable!("children were validated")
    };
    for (index, y, bounds) in updates {
        *field_mut(&mut values[index], "TPY")? = Tag::Int(y);
        *field_mut(&mut values[index], "BB")? = Tag::IntArray(bounds.to_vec());
    }
    Ok(draft)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(rotation: Rotation, position: [i32; 3]) -> Result<Tag> {
        let bounds = bounding_box([7, 4, 5], position, Mirror::None, rotation, [0; 3])?;
        let rot = match rotation {
            Rotation::None => "NONE",
            Rotation::Clockwise90 => "CLOCKWISE_90",
            Rotation::Clockwise180 => "CLOCKWISE_180",
            Rotation::Counterclockwise90 => "COUNTERCLOCKWISE_90",
        };
        Ok(Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:orp".into())),
            (
                "BB".into(),
                Tag::IntArray(bounds.min.into_iter().chain(bounds.max).collect()),
            ),
            ("O".into(), Tag::Int(2)),
            ("GD".into(), Tag::Int(0)),
            ("TPX".into(), Tag::Int(position[0])),
            ("TPY".into(), Tag::Int(position[1])),
            ("TPZ".into(), Tag::Int(position[2])),
            (
                "Template".into(),
                Tag::String("minecraft:underwater_ruin/warm_1".into()),
            ),
            ("Rot".into(), Tag::String(rot.into())),
            ("Integrity".into(), Tag::Float(0.7)),
            ("BiomeType".into(), Tag::String("WARM".into())),
            ("IsLarge".into(), Tag::Byte(0)),
        ]))
    }

    fn fixture() -> Result<(Tag, SavedOceanRuinMove)> {
        Ok((
            Tag::Compound(vec![
                ("id".into(), Tag::String("example:ruin".into())),
                ("ChunkX".into(), Tag::Int(-2)),
                ("ChunkZ".into(), Tag::Int(3)),
                ("references".into(), Tag::Int(4)),
                ("future".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
                (
                    "Children".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![
                            piece(Rotation::None, [-37, 90, 52])?,
                            piece(Rotation::Clockwise90, [-30, 90, 60])?,
                            piece(Rotation::Clockwise180, [-23, 90, 65])?,
                        ],
                    },
                ),
            ]),
            SavedOceanRuinMove {
                structure_id: ResourceId::parse("example:ruin")?,
                pieces: vec![
                    SavedOceanRuinPieceMove {
                        index: 0,
                        template_size: [7, 4, 5],
                        new_y: 53,
                    },
                    SavedOceanRuinPieceMove {
                        index: 2,
                        template_size: [7, 4, 5],
                        new_y: 120,
                    },
                ],
            },
        ))
    }

    fn children(value: &mut Tag) -> &mut Vec<Tag> {
        let Tag::List { values, .. } = field_mut(value, "Children").unwrap() else {
            unreachable!()
        };
        values
    }

    #[test]
    fn draft_moves_only_selected_pieces_and_preserves_source() -> Result<()> {
        let (original, change) = fixture()?;
        let snapshot = original.clone();
        let mut expected = original.clone();
        children(&mut expected)[0] = piece(Rotation::None, [-37, 53, 52])?;
        children(&mut expected)[2] = piece(Rotation::Clockwise180, [-23, 120, 65])?;
        let draft = draft_saved_ocean_ruin_start(&original, ChunkPos { x: -2, z: 3 }, &change)?;
        assert!(draft.exact_eq(&expected));
        assert!(original.exact_eq(&snapshot));
        let back = SavedOceanRuinMove {
            structure_id: change.structure_id.clone(),
            pieces: vec![SavedOceanRuinPieceMove {
                index: 0,
                template_size: [7, 4, 5],
                new_y: 90,
            }],
        };
        let restored = draft_saved_ocean_ruin_start(&draft, ChunkPos { x: -2, z: 3 }, &back)?;
        children(&mut expected)[0] = piece(Rotation::None, [-37, 90, 52])?;
        assert!(restored.exact_eq(&expected));
        Ok(())
    }

    #[test]
    fn rejects_stale_ambiguous_or_lossy_piece_changes() -> Result<()> {
        let position = ChunkPos { x: -2, z: 3 };
        let (original, mut change) = fixture()?;
        for (name, invalid) in [
            ("id", Tag::String("minecraft:shipwreck".into())),
            ("O", Tag::Int(-1)),
            ("GD", Tag::Int(1)),
            ("Rot", Tag::String("SIDEWAYS".into())),
            ("BiomeType", Tag::String("HOT".into())),
            ("IsLarge", Tag::Byte(2)),
            ("Integrity", Tag::Float(f32::NAN)),
            ("BB", Tag::IntArray(vec![1, 2, 3])),
        ] {
            let mut input = original.clone();
            *field_mut(&mut children(&mut input)[0], name)? = invalid;
            let snapshot = input.clone();
            assert!(
                draft_saved_ocean_ruin_start(&input, position, &change).is_err(),
                "{name}"
            );
            assert!(input.exact_eq(&snapshot));
        }
        let mut unknown = original.clone();
        let Tag::Compound(fields) = &mut children(&mut unknown)[0] else {
            unreachable!()
        };
        fields.push(("future".into(), Tag::Byte(1)));
        assert!(draft_saved_ocean_ruin_start(&unknown, position, &change).is_err());
        change.pieces[1].index = 0;
        assert!(draft_saved_ocean_ruin_start(&original, position, &change).is_err());
        change.pieces[1].index = 3;
        assert!(draft_saved_ocean_ruin_start(&original, position, &change).is_err());
        change.pieces.truncate(1);
        change.pieces[0].new_y = 90;
        assert!(draft_saved_ocean_ruin_start(&original, position, &change).is_err());
        change.pieces[0].new_y = 53;
        change.pieces[0].template_size = [0, 4, 5];
        assert!(draft_saved_ocean_ruin_start(&original, position, &change).is_err());
        assert!(draft_saved_ocean_ruin_start(&original, ChunkPos { x: 0, z: 0 }, &change).is_err());
        Ok(())
    }
}
