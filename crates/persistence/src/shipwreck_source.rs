//! Validate the metadata change made when a saved shipwreck is height-aligned.
use anyhow::{Context, Result, bail, ensure};
use native_resources::{
    packs::ResourceId,
    shipwreck::{Piece, too_big_for_region},
    structure_transform::Rotation,
};

use crate::{
    nbt::{Tag, TagType},
    world::ChunkPos,
};

/// A height chosen by a completed, separately validated feature pass.
pub struct SavedShipwreckMove {
    pub structure_id: ResourceId,
    pub template_size: [i32; 3],
    pub new_y: i32,
}

fn field<'a>(value: &'a Tag, name: &str) -> Result<&'a Tag> {
    let Tag::Compound(fields) = value else {
        bail!("shipwreck value is not a compound")
    };
    let mut found = fields.iter().filter(|(key, _)| key.matches(name));
    let (_, value) = found.next().with_context(|| format!("missing {name}"))?;
    ensure!(found.next().is_none(), "duplicate {name}");
    Ok(value)
}

fn field_mut<'a>(value: &'a mut Tag, name: &str) -> Result<&'a mut Tag> {
    let Tag::Compound(fields) = value else {
        bail!("shipwreck value is not a compound")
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
        Tag::String(value) => String::from_utf16(&value.0).context("invalid shipwreck text"),
        _ => bail!("invalid {name}"),
    }
}

/// Preserve the original start and replace only a validated piece's height,
/// bounds, and alignment flag. This draft does not authorize a world write.
pub fn draft_saved_shipwreck_start(
    original: &Tag,
    position: ChunkPos,
    change: &SavedShipwreckMove,
) -> Result<Tag> {
    let name = format!(
        "{}:{}",
        change.structure_id.namespace, change.structure_id.path
    );
    ensure!(
        ResourceId::parse(&name)? == change.structure_id,
        "invalid structure identifier"
    );
    ensure!(
        text(original, "id")? == name,
        "saved shipwreck identity differs"
    );
    ensure!(
        integer(original, "ChunkX")? == position.x && integer(original, "ChunkZ")? == position.z,
        "saved shipwreck source differs"
    );
    integer(original, "references")?;
    let Tag::List {
        element_type: TagType::Compound,
        values,
    } = field(original, "Children")?
    else {
        bail!("saved shipwreck pieces are missing")
    };
    let [piece_tag] = values.as_slice() else {
        bail!("expected one saved shipwreck piece")
    };
    let Tag::Compound(fields) = piece_tag else {
        bail!("shipwreck piece is not a compound")
    };
    const NAMES: [&str; 11] = [
        "id",
        "BB",
        "O",
        "GD",
        "TPX",
        "TPY",
        "TPZ",
        "Template",
        "Rot",
        "isBeached",
        "height_adjusted",
    ];
    ensure!(
        fields.len() == NAMES.len()
            && NAMES
                .iter()
                .all(|name| fields.iter().filter(|(key, _)| key.matches(name)).count() == 1),
        "shipwreck piece has unknown, missing or duplicate fields"
    );
    ensure!(
        text(piece_tag, "id")? == "minecraft:shipwreck"
            && integer(piece_tag, "O")? == 2
            && integer(piece_tag, "GD")? == 0
            && matches!(field(piece_tag, "height_adjusted")?, Tag::Byte(0)),
        "shipwreck piece does not need height adjustment"
    );
    let template = text(piece_tag, "Template")?;
    let template_id = ResourceId::parse(&template)?;
    ensure!(
        format!("{}:{}", template_id.namespace, template_id.path) == template,
        "noncanonical shipwreck template identifier"
    );
    let rotation = match text(piece_tag, "Rot")?.as_str() {
        "NONE" => Rotation::None,
        "CLOCKWISE_90" => Rotation::Clockwise90,
        "CLOCKWISE_180" => Rotation::Clockwise180,
        "COUNTERCLOCKWISE_90" => Rotation::Counterclockwise90,
        _ => bail!("invalid shipwreck rotation"),
    };
    let beached = match field(piece_tag, "isBeached")? {
        Tag::Byte(0) => false,
        Tag::Byte(1) => true,
        _ => bail!("invalid shipwreck beached flag"),
    };
    ensure!(
        change.template_size.iter().all(|size| *size > 0)
            && !too_big_for_region(change.template_size),
        "shipwreck template does not permit height adjustment"
    );
    let mut piece = Piece {
        template,
        position: [
            integer(piece_tag, "TPX")?,
            integer(piece_tag, "TPY")?,
            integer(piece_tag, "TPZ")?,
        ],
        rotation,
        beached,
    };
    let before = piece.bounds(change.template_size)?;
    let Tag::IntArray(bounds) = field(piece_tag, "BB")? else {
        bail!("invalid shipwreck bounds")
    };
    let expected_bounds = [
        before.min[0],
        before.min[1],
        before.min[2],
        before.max[0],
        before.max[1],
        before.max[2],
    ];
    ensure!(
        bounds.as_slice() == expected_bounds.as_slice(),
        "shipwreck bounds differ from its template"
    );
    piece.position[1] = change.new_y;
    let after = piece.bounds(change.template_size)?;
    let mut draft = original.clone();
    let Tag::List { values, .. } = field_mut(&mut draft, "Children")? else {
        unreachable!("children were validated")
    };
    let saved_piece = &mut values[0];
    *field_mut(saved_piece, "TPY")? = Tag::Int(change.new_y);
    *field_mut(saved_piece, "BB")? =
        Tag::IntArray(after.min.into_iter().chain(after.max).collect());
    *field_mut(saved_piece, "height_adjusted")? = Tag::Byte(1);
    Ok(draft)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(rotation: Rotation, beached: bool) -> Result<(Tag, SavedShipwreckMove)> {
        let template_size = [7, 4, 5];
        let piece = Piece {
            template: "minecraft:shipwreck/with_mast".into(),
            position: [-32, 90, 48],
            rotation,
            beached,
        };
        let bounds = piece.bounds(template_size)?;
        let rot = match rotation {
            Rotation::None => "NONE",
            Rotation::Clockwise90 => "CLOCKWISE_90",
            Rotation::Clockwise180 => "CLOCKWISE_180",
            Rotation::Counterclockwise90 => "COUNTERCLOCKWISE_90",
        };
        let start = Tag::Compound(vec![
            ("id".into(), Tag::String("example:wreck".into())),
            ("ChunkX".into(), Tag::Int(-2)),
            ("ChunkZ".into(), Tag::Int(3)),
            ("references".into(), Tag::Int(4)),
            ("future".into(), Tag::String("preserve".into())),
            (
                "Children".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![Tag::Compound(vec![
                        ("id".into(), Tag::String("minecraft:shipwreck".into())),
                        (
                            "BB".into(),
                            Tag::IntArray(bounds.min.into_iter().chain(bounds.max).collect()),
                        ),
                        ("O".into(), Tag::Int(2)),
                        ("GD".into(), Tag::Int(0)),
                        ("TPX".into(), Tag::Int(-32)),
                        ("TPY".into(), Tag::Int(90)),
                        ("TPZ".into(), Tag::Int(48)),
                        (
                            "Template".into(),
                            Tag::String(piece.template.as_str().into()),
                        ),
                        ("Rot".into(), Tag::String(rot.into())),
                        ("isBeached".into(), Tag::Byte(i8::from(beached))),
                        ("height_adjusted".into(), Tag::Byte(0)),
                    ])],
                },
            ),
        ]);
        Ok((
            start,
            SavedShipwreckMove {
                structure_id: ResourceId::parse("example:wreck")?,
                template_size,
                new_y: 60,
            },
        ))
    }

    fn child(value: &mut Tag) -> Result<&mut Tag> {
        let Tag::List { values, .. } = field_mut(value, "Children")? else {
            bail!("children missing")
        };
        Ok(&mut values[0])
    }

    #[test]
    fn shipwreck_height_draft_preserves_original_and_other_fields() -> Result<()> {
        for rotation in [
            Rotation::None,
            Rotation::Clockwise90,
            Rotation::Clockwise180,
            Rotation::Counterclockwise90,
        ] {
            for beached in [false, true] {
                for y in [-50, 60, 90, 300] {
                    let (original, mut change) = fixture(rotation, beached)?;
                    let before = original.clone();
                    change.new_y = y;
                    let draft =
                        draft_saved_shipwreck_start(&original, ChunkPos { x: -2, z: 3 }, &change)?;
                    assert_eq!(original, before);
                    assert_eq!(field(&draft, "future")?, &Tag::String("preserve".into()));
                    let Tag::List { values, .. } = field(&draft, "Children")? else {
                        unreachable!()
                    };
                    let piece = &values[0];
                    assert_eq!(integer(piece, "TPY")?, y);
                    assert_eq!(field(piece, "height_adjusted")?, &Tag::Byte(1));
                    let expected = Piece {
                        template: "minecraft:shipwreck/with_mast".into(),
                        position: [-32, y, 48],
                        rotation,
                        beached,
                    }
                    .bounds(change.template_size)?;
                    assert_eq!(
                        field(piece, "BB")?,
                        &Tag::IntArray(expected.min.into_iter().chain(expected.max).collect())
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_stale_or_unrepresentable_shipwreck_changes() -> Result<()> {
        let (original, mut change) = fixture(Rotation::None, false)?;
        assert!(draft_saved_shipwreck_start(&original, ChunkPos { x: -1, z: 3 }, &change).is_err());
        change.structure_id = ResourceId::parse("example:other")?;
        assert!(draft_saved_shipwreck_start(&original, ChunkPos { x: -2, z: 3 }, &change).is_err());
        change.structure_id = ResourceId::parse("example:wreck")?;
        change.template_size = [8, 4, 5];
        assert!(draft_saved_shipwreck_start(&original, ChunkPos { x: -2, z: 3 }, &change).is_err());
        change.template_size = [33, 4, 5];
        assert!(draft_saved_shipwreck_start(&original, ChunkPos { x: -2, z: 3 }, &change).is_err());
        change.template_size = [7, 4, 5];
        change.new_y = i32::MAX;
        assert!(draft_saved_shipwreck_start(&original, ChunkPos { x: -2, z: 3 }, &change).is_err());
        change.new_y = 60;
        let mut unknown = original.clone();
        let Tag::Compound(fields) = child(&mut unknown)? else {
            unreachable!()
        };
        fields.push(("future_piece".into(), Tag::Int(1)));
        assert!(draft_saved_shipwreck_start(&unknown, ChunkPos { x: -2, z: 3 }, &change).is_err());
        let mut aligned = original.clone();
        *field_mut(child(&mut aligned)?, "height_adjusted")? = Tag::Byte(1);
        assert!(draft_saved_shipwreck_start(&aligned, ChunkPos { x: -2, z: 3 }, &change).is_err());
        let mut wrong = original.clone();
        *field_mut(child(&mut wrong)?, "BB")? = Tag::IntArray(vec![0; 6]);
        assert!(draft_saved_shipwreck_start(&wrong, ChunkPos { x: -2, z: 3 }, &change).is_err());
        Ok(())
    }
}
