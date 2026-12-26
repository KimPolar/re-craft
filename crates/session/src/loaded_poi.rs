//! Resolve the portion of a loaded POI refresh needed by a compass.

use native_persistence::world::SavedPoiRecord;
use native_world::{loaded::BlockState, poi};
use std::collections::BTreeSet;

#[cfg(all(test, target_os = "windows"))]
#[path = "loaded_poi_tests.rs"]
mod java_tests;

/// The POI registry is built in, but saved identifiers can omit the default
/// namespace. Unknown types are not evidence that a target is absent.
pub(super) fn record_is_lodestone(record: &SavedPoiRecord) -> Option<bool> {
    let id = String::from_utf16(&record.type_id.0).ok()?;
    if !poi::is_builtin_type(&id) {
        return None;
    }
    let id = native_resources::packs::ResourceId::parse(&id).ok()?;
    Some(id.namespace == "minecraft" && id.path == "lodestone")
}

/// Resolve one position after Java refreshes a missing or invalid section.
/// An existing record survives if *any* POI block remains at its position,
/// even when the saved record's type differs from the block's type.
pub(super) fn refreshed_lodestone(
    state: &BlockState,
    record: Option<&SavedPoiRecord>,
    registered_ids: Option<&BTreeSet<String>>,
) -> Option<bool> {
    let kind = match registered_ids {
        // Only colored beds have property-dependent POI membership. Their
        // default part is "foot"; unknown or invalid properties are ignored
        // by Java's block-state codec, leaving the same head/foot result.
        Some(ids) if ids.contains(&state.name) => poi::for_state(state),
        _ if state.properties.is_empty() => match state.name.as_str() {
            "minecraft:lodestone" => poi::for_state(state),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" | "minecraft:stone"
            | "minecraft:dirt" => None,
            _ => return None,
        },
        _ => return None,
    };
    match kind {
        None => Some(false),
        Some(kind) => match record {
            Some(record) => record_is_lodestone(record),
            None => Some(kind.id == "minecraft:lodestone"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_persistence::nbt::JavaString;
    use std::collections::BTreeMap;

    fn record(id: &str) -> SavedPoiRecord {
        SavedPoiRecord {
            position: [0, 0, 0],
            type_id: JavaString::from(id),
            free_tickets: 0,
        }
    }

    #[test]
    fn saved_poi_names_resolve_default_namespace_and_preserve_unknown_types() {
        for id in ["lodestone", ":lodestone", "minecraft:lodestone"] {
            assert_eq!(record_is_lodestone(&record(id)), Some(true));
        }
        for id in ["meeting", ":meeting", "minecraft:meeting"] {
            assert_eq!(record_is_lodestone(&record(id)), Some(false));
        }
        for id in ["example:lodestone", "minecraft:unknown", "INVALID"] {
            assert_eq!(record_is_lodestone(&record(id)), None);
        }
    }

    #[test]
    fn an_unverified_block_does_not_discard_a_saved_compass_target() {
        let state = BlockState {
            name: "example:unknown".into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(
            refreshed_lodestone(&state, Some(&record("lodestone")), None),
            None
        );
    }

    #[test]
    fn recovery_keeps_the_old_poi_type_only_while_a_poi_block_remains() {
        let ids = [
            "minecraft:stone",
            "minecraft:bell",
            "minecraft:white_bed",
            "minecraft:straw_bed",
            "minecraft:lodestone",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let lodestone = record("minecraft:lodestone");
        let meeting = record("minecraft:meeting");
        for (name, properties, expected) in [
            (
                "minecraft:stone",
                vec![("ignored", "value")],
                [false, false, false],
            ),
            ("minecraft:bell", vec![], [false, true, false]),
            (
                "minecraft:white_bed",
                vec![("part", "head")],
                [false, true, false],
            ),
            (
                "minecraft:white_bed",
                vec![("part", "foot")],
                [false, false, false],
            ),
            (
                "minecraft:white_bed",
                vec![("part", "invalid")],
                [false, false, false],
            ),
            (
                "minecraft:straw_bed",
                vec![("part", "head")],
                [false, false, false],
            ),
            ("minecraft:lodestone", vec![], [true, true, false]),
        ] {
            let state = BlockState {
                name: name.into(),
                properties: properties
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
            };
            for (index, prior) in [None, Some(&lodestone), Some(&meeting)]
                .into_iter()
                .enumerate()
            {
                assert_eq!(
                    refreshed_lodestone(&state, prior, Some(&ids)),
                    Some(expected[index]),
                    "{state:?}"
                );
            }
        }
        let unknown = record("example:future_poi");
        let bell = BlockState {
            name: "minecraft:bell".into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(refreshed_lodestone(&bell, Some(&unknown), Some(&ids)), None);
    }
}
