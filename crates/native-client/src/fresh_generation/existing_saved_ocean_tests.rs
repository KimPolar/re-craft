//! Retain saved ocean-ruin state across multiple feature centers.
use super::*;
use native_core::beardifier::TerrainAdjustment;
use native_persistence::{nbt::TagType, structure_template::StructureTemplate};
use native_resources::{
    ocean_ruin::{Piece, Rotation, Temperature},
    structure_transform::{Mirror, bounding_box},
};
use native_session::worldgen::{
    PreparedStructureStart,
    ocean_ruin::{PreparedPiece, PreparedStart},
};
use native_world::loaded::ChunkPos;

pub(super) fn fixture(
    position: ChunkPos,
    references: i32,
    template: Arc<StructureTemplate>,
) -> Result<(Tag, PreparedStart)> {
    // Keep this rotated 26.3 template inside its source chunk so unrelated
    // generation checks do not acquire an extra structure reference.
    let origin = [position.x * 16 + 8, 90, position.z * 16 + 2];
    let placed = PreparedStart {
        chunk: [position.x, position.z],
        generation_point: origin,
        terrain_adjustment: TerrainAdjustment::None,
        pieces: vec![PreparedPiece {
            selection: Piece {
                template: "minecraft:underwater_ruin/warm_1".into(),
                position: origin,
                rotation: Rotation::Clockwise90,
                integrity: 0.7,
                large: false,
            },
            template: Arc::clone(&template),
            temperature: Temperature::Warm,
            bounds: bounding_box(
                template.size,
                origin,
                Mirror::None,
                Rotation::Clockwise90,
                [0; 3],
            )?,
        }],
    };
    let original = Tag::Compound(vec![
        ("id".into(), Tag::String("minecraft:ocean_ruin_warm".into())),
        ("ChunkX".into(), Tag::Int(position.x)),
        ("ChunkZ".into(), Tag::Int(position.z)),
        ("references".into(), Tag::Int(references)),
        ("opaque_ocean".into(), Tag::Int(92)),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: placed.saved_piece_tags()?,
            },
        ),
    ]);
    Ok((original, placed))
}

pub(super) fn move_fixture(placed: &mut PreparedStart, y: i32) -> Result<()> {
    let piece = &mut placed.pieces[0];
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
fn saved_ocean_state_tracks_multiple_moves_and_a_return_to_source() -> Result<()> {
    let id = ResourceId::parse("example:ruin")?;
    let position = ChunkPos { x: -2, z: 3 };
    let key = (id.clone(), position);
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
    let origin = [-37, 90, 52];
    let placement = PreparedStart {
        chunk: [position.x, position.z],
        generation_point: origin,
        terrain_adjustment: TerrainAdjustment::None,
        pieces: vec![PreparedPiece {
            selection: Piece {
                template: "minecraft:underwater_ruin/warm_1".into(),
                position: origin,
                rotation: Rotation::Clockwise90,
                integrity: 0.7,
                large: false,
            },
            template: Arc::clone(&template),
            temperature: Temperature::Warm,
            bounds: bounding_box(
                template.size,
                origin,
                Mirror::None,
                Rotation::Clockwise90,
                [0; 3],
            )?,
        }],
    };
    let original = Arc::new(Tag::Compound(vec![
        ("id".into(), Tag::String("example:ruin".into())),
        ("ChunkX".into(), Tag::Int(position.x)),
        ("ChunkZ".into(), Tag::Int(position.z)),
        ("references".into(), Tag::Int(2)),
        ("future".into(), Tag::Int(42)),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: placement.saved_piece_tags()?,
            },
        ),
    ]));
    let source = Arc::new(NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![("source".into(), Tag::Int(1))]),
    });
    let mut plan = SavedStructurePlan {
        schedule: None,
        starts: BTreeMap::new(),
        mineshafts: BTreeMap::new(),
        ocean_ruins: BTreeMap::from([(
            key.clone(),
            ResumedOceanStart {
                source,
                original: Arc::clone(&original),
                references: 2,
                placement: placement.clone(),
            },
        )]),
        portals: BTreeMap::new(),
        shipwrecks: BTreeMap::new(),
        generated: BTreeMap::new(),
        order: vec![(id, vec![key.clone()])],
    };
    let mut retained = BTreeMap::new();
    apply_saved_ocean_changes(&mut retained, changed_saved_oceans(&plan.ocean_ruins)?);
    assert!(retained.is_empty());
    for y in [53, 120, 90] {
        let mut updated = plan.ocean_ruins[&key].placement.clone();
        updated.pieces[0].selection.position[1] = y;
        updated.pieces[0].bounds = bounding_box(
            template.size,
            updated.pieces[0].selection.position,
            Mirror::None,
            Rotation::Clockwise90,
            [0; 3],
        )?;
        let mut invalid = updated.clone();
        invalid.pieces[0].selection.integrity = 0.5;
        assert!(
            plan.apply_mixed_updates(vec![vec![PreparedStructureStart::OceanRuin(invalid)]])
                .is_err()
        );
        let mut invalid = updated.clone();
        invalid.pieces[0].template = Arc::new((*template).clone());
        assert!(
            plan.apply_mixed_updates(vec![vec![PreparedStructureStart::OceanRuin(invalid)]])
                .is_err()
        );
        plan.apply_mixed_updates(vec![vec![PreparedStructureStart::OceanRuin(updated)]])?;
        apply_saved_ocean_changes(&mut retained, changed_saved_oceans(&plan.ocean_ruins)?);
        assert_eq!(retained.contains_key(&key), y != 90);
        if y != 90 {
            assert!(Arc::ptr_eq(&retained[&key].original, &original));
            assert!(retained_oceans_match(&retained, Some(&plan.ocean_ruins)));
            assert!(!retained_oceans_match(&retained, None));
            let mut stale = plan.ocean_ruins.clone();
            stale.get_mut(&key).unwrap().placement.pieces[0]
                .selection
                .position[1] += 1;
            assert!(!retained_oceans_match(&retained, Some(&stale)));
        }
    }
    Ok(())
}
