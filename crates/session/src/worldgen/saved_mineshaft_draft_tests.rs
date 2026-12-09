use anyhow::Result;
use native_core::beardifier::{BoundingBox, TerrainAdjustment};
use native_persistence::nbt::{Tag, TagType};
use native_resources::{
    mineshaft::{MineshaftGraphPiece, MineshaftGraphPieceKind, MineshaftVariant},
    packs::ResourceId,
    structure_start::HorizontalDirection,
};
use native_world::loaded::ChunkPos;

use super::{draft_saved_mineshaft_start, saved_mineshaft_change};
use crate::worldgen::{SavedMineshaftPiece, mineshaft::PreparedStart};

fn fixture() -> (ResourceId, ChunkPos, Tag, PreparedStart) {
    let id = ResourceId::parse("example:mine").unwrap();
    let position = ChunkPos { x: -2, z: 3 };
    let piece = |x, placed_spider| SavedMineshaftPiece {
        piece: MineshaftGraphPiece {
            bounds: BoundingBox::new([x, 20, 0], [x + 2, 22, 9]).unwrap(),
            direction: Some(HorizontalDirection::South),
            depth: 2,
            kind: MineshaftGraphPieceKind::Corridor {
                rails: false,
                spiders: true,
                sections: 2,
            },
        },
        variant: MineshaftVariant::Normal,
        placed_spider,
    };
    let placed = PreparedStart {
        chunk: [position.x, position.z],
        generation_point: [0, 20, 0],
        terrain_adjustment: TerrainAdjustment::None,
        variant: MineshaftVariant::Normal,
        pieces: vec![piece(0, false), piece(10, true), piece(20, false)],
    };
    let original = Tag::Compound(vec![
        ("id".into(), Tag::String("example:mine".into())),
        ("ChunkX".into(), Tag::Int(position.x)),
        ("ChunkZ".into(), Tag::Int(position.z)),
        ("references".into(), Tag::Int(3)),
        ("future".into(), Tag::Float(f32::from_bits(0x7fc0_0001))),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: placed.pieces.iter().map(|p| p.to_tag().unwrap()).collect(),
            },
        ),
    ]);
    (id, position, original, placed)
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

#[test]
fn records_multiple_corridor_changes_without_losing_the_source() -> Result<()> {
    let (id, position, original, mut placed) = fixture();
    let snapshot = original.clone();
    assert!(saved_mineshaft_change(&original, &id, position, 3, &placed)?.is_none());
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &placed)?.exact_eq(&original));
    placed.pieces[0].placed_spider = true;
    placed.pieces[2].placed_spider = true;
    let change = saved_mineshaft_change(&original, &id, position, 3, &placed)?.unwrap();
    assert_eq!(change.spawner_pieces, [0, 2]);
    let result = draft_saved_mineshaft_start(&original, &id, position, 3, &placed)?;
    let mut expected = original.clone();
    for index in [0, 2] {
        children(&mut expected)[index] = placed.pieces[index].to_tag()?;
    }
    assert!(result.exact_eq(&expected));
    assert!(original.exact_eq(&snapshot));
    Ok(())
}

#[test]
fn rejects_stale_or_lossy_saved_mineshafts() -> Result<()> {
    let (id, position, original, placed) = fixture();
    let mut changed = placed.clone();
    changed.pieces[1].placed_spider = false;
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces.swap(0, 2);
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces[0].piece.bounds.max[2] += 1;
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.pieces.pop();
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &changed).is_err());
    changed = placed.clone();
    changed.variant = MineshaftVariant::Mesa;
    assert!(draft_saved_mineshaft_start(&original, &id, position, 3, &changed).is_err());
    assert!(draft_saved_mineshaft_start(&original, &id, position, 4, &placed).is_err());
    assert!(
        draft_saved_mineshaft_start(&original, &id, ChunkPos { x: 0, z: 0 }, 3, &placed).is_err()
    );
    let other = ResourceId::parse("example:other")?;
    assert!(draft_saved_mineshaft_start(&original, &other, position, 3, &placed).is_err());
    let mut unknown = original.clone();
    let Tag::Compound(fields) = &mut children(&mut unknown)[0] else {
        unreachable!()
    };
    fields.push(("future".into(), Tag::Byte(1)));
    assert!(draft_saved_mineshaft_start(&unknown, &id, position, 3, &placed).is_err());
    Ok(())
}
