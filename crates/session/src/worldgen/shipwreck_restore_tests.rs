use super::*;
use flate2::{Compression, write::GzEncoder};
use native_persistence::nbt::{self, NamedTag, Tag, TagType};
use native_resources::structure_transform::Rotation;
use native_world::loaded::ChunkPos;
use std::io::Write;

struct Data {
    bytes: Option<Vec<u8>>,
    reads: usize,
}

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        ensure!(path == "data/minecraft/structure/shipwreck/with_mast.nbt");
        self.reads += 1;
        Ok(self.bytes.clone())
    }
}

fn template(version: i32, size: [i32; 3]) -> Result<Vec<u8>> {
    let list = |element_type, values| Tag::List {
        element_type,
        values,
    };
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(version)),
            (
                "size".into(),
                list(TagType::Int, size.into_iter().map(Tag::Int).collect()),
            ),
            (
                "palette".into(),
                list(TagType::Compound, vec![Tag::Compound(vec![])]),
            ),
            ("blocks".into(), list(TagType::Compound, vec![])),
            ("entities".into(), list(TagType::Compound, vec![])),
        ]),
    };
    let mut output = GzEncoder::new(Vec::new(), Compression::default());
    output.write_all(&nbt::write(&document)?)?;
    Ok(output.finish()?)
}

fn stale_piece() -> Result<(SavedShipwreckPiece, Tag)> {
    let piece = Piece {
        template: "minecraft:shipwreck/with_mast".into(),
        position: [-51, 40, 79],
        rotation: Rotation::Clockwise90,
        beached: true,
    };
    let size = [33, 8, 13];
    let mut before = piece.clone();
    before.position[1] = 90;
    let bounds = before.bounds(size)?;
    let tag = Tag::Compound(vec![
        ("id".into(), Tag::String("minecraft:shipwreck".into())),
        (
            "BB".into(),
            Tag::IntArray(bounds.min.into_iter().chain(bounds.max).collect()),
        ),
        ("O".into(), Tag::Int(2)),
        ("GD".into(), Tag::Int(0)),
        ("TPX".into(), Tag::Int(piece.position[0])),
        ("TPY".into(), Tag::Int(piece.position[1])),
        ("TPZ".into(), Tag::Int(piece.position[2])),
        (
            "Template".into(),
            Tag::String(piece.template.as_str().into()),
        ),
        ("Rot".into(), Tag::String("CLOCKWISE_90".into())),
        ("isBeached".into(), Tag::Byte(1)),
        ("height_adjusted".into(), Tag::Byte(1)),
    ]);
    Ok((SavedShipwreckPiece::from_tag(&tag, size)?, tag))
}

#[test]
fn saved_shipwreck_reloads_bounds_and_checks_active_template() -> Result<()> {
    let (saved, raw) = stale_piece()?;
    let loaded = saved.after_java_reload()?;
    assert_ne!(saved.bounds, loaded.bounds);
    let mut data = Data {
        bytes: Some(template(5023, [33, 8, 13])?),
        reads: 0,
    };
    let resumed =
        PreparedStart::from_saved_piece(&mut data, [-4, 4], TerrainAdjustment::Bury, &saved)?;
    assert_eq!(data.reads, 1);
    assert_eq!(SavedShipwreckPiece::capture(&resumed)?, loaded);
    assert_eq!(resumed.piece.position, [-51, 40, 79]);
    assert_eq!(resumed.terrain_adjustment, TerrainAdjustment::Bury);
    assert_eq!(saved.to_tag()?, raw);

    data.bytes = Some(template(5022, [33, 8, 13])?);
    assert!(
        PreparedStart::from_saved_piece(&mut data, [-4, 4], TerrainAdjustment::None, &saved)
            .is_err()
    );
    data.bytes = Some(template(5023, [33, 8, 14])?);
    assert!(
        PreparedStart::from_saved_piece(&mut data, [-4, 4], TerrainAdjustment::None, &saved)
            .is_err()
    );
    data.bytes = None;
    assert!(
        PreparedStart::from_saved_piece(&mut data, [-4, 4], TerrainAdjustment::None, &saved)
            .is_err()
    );
    Ok(())
}

#[test]
fn saved_shipwreck_start_preserves_source_and_rejects_lossy_pieces() -> Result<()> {
    use super::super::saved_structure_starts::{
        RestoredStructurePiece, RestoredStructureStart,
        restore_saved_structure_starts_with_templates,
    };
    let (saved, piece) = stale_piece()?;
    let original = Tag::Compound(vec![
        ("id".into(), Tag::String("example:wreck".into())),
        ("ChunkX".into(), Tag::Int(-4)),
        ("ChunkZ".into(), Tag::Int(4)),
        ("references".into(), Tag::Int(2)),
        (
            "Children".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![piece.clone(), piece.clone()],
            },
        ),
        ("unknown".into(), Tag::Int(17)),
    ]);
    let starts = Tag::Compound(vec![("example:wreck".into(), original.clone())]);
    let pos = ChunkPos { x: -4, z: 4 };
    let definition = |_: &ResourceId| -> Result<Option<serde_json::Value>> {
        Ok(Some(
            serde_json::json!({"type":"minecraft:shipwreck", "terrain_adaptation":"bury"}),
        ))
    };
    let mut reads = 0;
    let restored =
        restore_saved_structure_starts_with_templates(pos, Some(&starts), definition, |_| {
            reads += 1;
            Ok(Some([33, 8, 13]))
        })?;
    assert_eq!(reads, 1);
    let start = &restored[&ResourceId::parse("example:wreck")?];
    let RestoredStructureStart::Present {
        pieces,
        original: retained,
        references,
        ..
    } = start
    else {
        anyhow::bail!("shipwreck start is missing")
    };
    assert_eq!(retained, &original);
    assert_eq!(*references, 2);
    assert_eq!(pieces.len(), 2);
    let loaded = saved.after_java_reload()?;
    assert!(pieces.iter().all(
        |piece| matches!(piece, RestoredStructurePiece::Shipwreck(actual) if actual == &loaded)
    ));
    assert!(
        start
            .terrain_pieces()?
            .iter()
            .all(|piece| piece.bounds == loaded.bounds)
    );
    assert!(
        restore_saved_structure_starts_with_templates(pos, Some(&starts), definition, |_| Ok(None))
            .is_err()
    );
    assert!(
        restore_saved_structure_starts_with_templates(pos, Some(&starts), definition, |_| Ok(
            Some([33, 8, 14])
        ))
        .is_err()
    );

    let mut bad_piece = piece;
    if let Tag::Compound(fields) = &mut bad_piece {
        fields.push(("unknown".into(), Tag::Int(1)));
    }
    let mut bad = original;
    if let Tag::Compound(fields) = &mut bad {
        let children = &mut fields
            .iter_mut()
            .find(|(key, _)| key.matches("Children"))
            .unwrap()
            .1;
        if let Tag::List { values, .. } = children {
            values[0] = bad_piece;
        }
    }
    let bad = Tag::Compound(vec![("example:wreck".into(), bad)]);
    assert!(
        restore_saved_structure_starts_with_templates(pos, Some(&bad), definition, |_| Ok(Some([
            33, 8, 13
        ])))
        .is_err()
    );
    Ok(())
}
