use std::sync::Arc;

use anyhow::Result;
use native_core::beardifier::TerrainAdjustment;
use native_persistence::{
    nbt::{NamedTag, Tag, TagType},
    structure_template::StructureTemplate,
};
use native_resources::{
    ocean_ruin::{Piece, Rotation, Temperature},
    packs::ResourceId,
    structure_transform::{Mirror, bounding_box},
};
use native_world::loaded::ChunkPos;

use super::{draft_saved_ocean_ruin_start, saved_ocean_ruin_move};
use crate::worldgen::ocean_ruin::{PreparedPiece, PreparedStart, SavedOceanRuinPiece};

fn fixture() -> Result<(ResourceId, ChunkPos, Tag, PreparedStart)> {
    let id = ResourceId::parse("example:ruin")?;
    let position = ChunkPos { x: -2, z: 3 };
    let template = Arc::new(StructureTemplate {
        document: NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![]),
        },
        data_version: Some(5023),
        size: [7, 4, 5],
        palettes: vec![],
        blocks: vec![],
        entities: vec![],
    });
    let piece = |position, rotation, temperature| -> Result<PreparedPiece> {
        Ok(PreparedPiece {
            selection: Piece {
                template: "minecraft:underwater_ruin/warm_1".into(),
                position,
                rotation,
                integrity: 0.7,
                large: false,
            },
            template: Arc::clone(&template),
            temperature,
            bounds: bounding_box(template.size, position, Mirror::None, rotation, [0; 3])?,
        })
    };
    let placed = PreparedStart {
        chunk: [position.x, position.z],
        generation_point: [-37, 90, 52],
        terrain_adjustment: TerrainAdjustment::None,
        pieces: vec![
            piece([-37, 90, 52], Rotation::None, Temperature::Warm)?,
            piece([-30, 90, 60], Rotation::Clockwise90, Temperature::Cold)?,
        ],
    };
    let original = Tag::Compound(vec![
        ("id".into(), Tag::String("example:ruin".into())),
        ("ChunkX".into(), Tag::Int(position.x)),
        ("ChunkZ".into(), Tag::Int(position.z)),
        ("references".into(), Tag::Int(3)),
        ("future".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: placed.saved_piece_tags()?,
            },
        ),
    ]);
    Ok((id, position, original, placed))
}

fn children(tag: &mut Tag) -> &mut Vec<Tag> {
    let Tag::Compound(fields) = tag else {
        unreachable!()
    };
    let Tag::List { values, .. } = &mut fields
        .iter_mut()
        .find(|(name, _)| name.matches("Children"))
        .unwrap()
        .1
    else {
        unreachable!()
    };
    values
}

fn move_piece(piece: &mut PreparedPiece, y: i32) -> Result<()> {
    piece.selection.position[1] = y;
    piece.bounds = bounding_box(
        piece.template.size,
        piece.selection.position,
        Mirror::None,
        piece.selection.rotation,
        [0; 3],
    )?;
    Ok(())
}

#[test]
fn records_each_changed_piece_and_removes_a_reverted_change() -> Result<()> {
    let (id, position, original, mut placed) = fixture()?;
    let snapshot = original.clone();
    assert!(saved_ocean_ruin_move(&original, &id, position, 3, &placed)?.is_none());
    move_piece(&mut placed.pieces[0], 53)?;
    move_piece(&mut placed.pieces[1], 120)?;
    let change = saved_ocean_ruin_move(&original, &id, position, 3, &placed)?.unwrap();
    assert_eq!(
        change
            .pieces
            .iter()
            .map(|piece| piece.index)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    let result = draft_saved_ocean_ruin_start(&original, &id, position, 3, &placed)?;
    let mut expected = original.clone();
    for index in 0..2 {
        children(&mut expected)[index] =
            SavedOceanRuinPiece::capture(&placed.pieces[index])?.to_tag()?;
    }
    assert!(result.exact_eq(&expected));
    assert!(original.exact_eq(&snapshot));
    move_piece(&mut placed.pieces[0], 90)?;
    let remaining = saved_ocean_ruin_move(&original, &id, position, 3, &placed)?.unwrap();
    assert_eq!(remaining.pieces.len(), 1);
    assert_eq!(remaining.pieces[0].index, 1);
    move_piece(&mut placed.pieces[1], 90)?;
    assert!(saved_ocean_ruin_move(&original, &id, position, 3, &placed)?.is_none());
    assert!(
        draft_saved_ocean_ruin_start(&original, &id, position, 3, &placed)?.exact_eq(&original)
    );
    Ok(())
}

#[test]
fn rejects_incompatible_or_unsupported_source_data() -> Result<()> {
    let (id, position, original, placed) = fixture()?;
    let mut changed = placed.clone();
    changed.pieces.swap(0, 1);
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces[0].selection.position[0] += 1;
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces[0].selection.integrity = 0.5;
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces[0].bounds.min[1] -= 1;
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    Arc::make_mut(&mut changed.pieces[0].template).data_version = Some(5000);
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces.pop();
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 3, &changed).is_err());
    assert!(draft_saved_ocean_ruin_start(&original, &id, position, 4, &placed).is_err());
    assert!(
        draft_saved_ocean_ruin_start(&original, &id, ChunkPos { x: 0, z: 0 }, 3, &placed).is_err()
    );
    let mut unknown = original.clone();
    let Tag::Compound(fields) = &mut children(&mut unknown)[0] else {
        unreachable!()
    };
    fields.push(("future".into(), Tag::Byte(1)));
    assert!(draft_saved_ocean_ruin_start(&unknown, &id, position, 3, &placed).is_err());
    Ok(())
}
