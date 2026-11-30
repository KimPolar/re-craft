use std::io::Write;

use super::*;
use native_core::beardifier::TerrainAdjustment;
use native_persistence::nbt::{self, NamedTag, TagType};

struct Data(Option<Vec<u8>>);

impl ResourceProvider for Data {
    fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
        assert_eq!(path, "data/test/structure/portal.nbt");
        Ok(self.0.clone())
    }
}

fn template(size: [i32; 3], version: i32) -> Result<Vec<u8>> {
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
                list(
                    TagType::Compound,
                    vec![Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:stone".into()),
                    )])],
                ),
            ),
            ("blocks".into(), list(TagType::Compound, vec![])),
            ("entities".into(), list(TagType::Compound, vec![])),
        ]),
    };
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(&nbt::write(&document)?)?;
    Ok(gzip.finish()?)
}

#[test]
fn saved_portal_reuses_piece_and_checks_the_active_template() -> Result<()> {
    let size = [4, 3, 2];
    let position = [17, 72, -5];
    let pivot = [size[0] / 2, 0, size[2] / 2];
    let rotation = Rotation::Clockwise90;
    let mirror = Mirror::FrontBack;
    let piece = SavedRuinedPortalPiece {
        template: ResourceId::parse("test:portal")?,
        position,
        rotation,
        mirror,
        placement: VerticalPlacement::OnLandSurface,
        properties: Properties {
            cold: false,
            mossiness: 0.8,
            air_pocket: false,
            overgrown: true,
            vines: true,
            replace_with_blackstone: false,
        },
        bounds: bounding_box(size, position, mirror, rotation, pivot)?,
        template_size: size,
    };
    let mut data = Data(Some(template(size, 5023)?));
    let start =
        PreparedStart::from_saved_piece(&mut data, [-3, 8], TerrainAdjustment::BeardThin, &piece)?;
    assert_eq!(start.chunk, [-3, 8]);
    assert_eq!(start.terrain_adjustment, TerrainAdjustment::BeardThin);
    assert_eq!(start.point.position, piece.position);
    assert_eq!(start.point.pivot, pivot);
    assert_eq!(start.point.bounds, piece.bounds);
    assert_eq!(start.piece, piece);

    for bytes in [
        None,
        Some(template([5, 3, 2], 5023)?),
        Some(template(size, 5022)?),
    ] {
        assert!(
            PreparedStart::from_saved_piece(
                &mut Data(bytes),
                [-3, 8],
                TerrainAdjustment::None,
                &piece,
            )
            .is_err()
        );
    }
    let mut invalid = piece.clone();
    invalid.bounds.max[0] += 1;
    assert!(
        PreparedStart::from_saved_piece(&mut data, [-3, 8], TerrainAdjustment::None, &invalid)
            .is_err()
    );
    Ok(())
}
