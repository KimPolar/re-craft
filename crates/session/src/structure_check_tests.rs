use std::cell::Cell;

use native_core::beardifier::{BoundingBox, TerrainAdjustment};
use native_persistence::nbt::JavaString;

use super::*;
use crate::worldgen::saved_structure_starts::RestoredStructurePiece;

fn id(name: &str) -> ResourceId {
    ResourceId::parse(name).unwrap()
}

fn start(position: ChunkPos, references: i32, valid: bool) -> RestoredStructureStart {
    RestoredStructureStart::Present {
        chunk: position,
        references,
        adjustment: TerrainAdjustment::None,
        pieces: if valid {
            vec![RestoredStructurePiece::BuriedTreasure(BoundingBox {
                min: [0, 0, 0],
                max: [0, 0, 0],
            })]
        } else {
            vec![]
        },
        original: Tag::Compound(vec![]),
    }
}

fn name(result: StructureCheckResult) -> &'static str {
    match result {
        StructureCheckResult::StartPresent => "START_PRESENT",
        StructureCheckResult::StartNotPresent => "START_NOT_PRESENT",
        StructureCheckResult::ChunkLoadNeeded => "CHUNK_LOAD_NEEDED",
    }
}

fn query(
    cache: &mut StructureCheck,
    pos: ChunkPos,
    id: &ResourceId,
    skip: bool,
) -> Result<&'static str> {
    Ok(name(cache.check_start(
        pos,
        id,
        skip,
        || panic!("known chunk should not scan storage"),
        || panic!("known chunk should not test placement"),
        || panic!("known chunk should not predict generation"),
    )?))
}

fn document(starts: Option<Tag>) -> NamedTag {
    let mut fields = vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))];
    if let Some(starts) = starts {
        fields.push((
            "structures".into(),
            Tag::Compound(vec![("starts".into(), starts)]),
        ));
    }
    NamedTag {
        name: "".into(),
        value: Tag::Compound(fields),
    }
}

fn start_tag(saved_id: Option<&str>, references: Option<Tag>) -> Tag {
    let mut values = Vec::new();
    if let Some(saved_id) = saved_id {
        values.push(("id".into(), Tag::String(saved_id.into())));
    }
    if let Some(references) = references {
        values.push(("references".into(), references));
    }
    Tag::Compound(values)
}

fn java_trace() -> Result<Vec<String>> {
    let a = id("test:a");
    let b = id("test:b");
    let c = id("test:c");
    let pos = ChunkPos { x: -3, z: 7 };
    let other = ChunkPos { x: 4, z: -8 };
    let mut cache = StructureCheck::default();
    cache.feature_checks.insert(
        a.clone(),
        HashMap::from([(pack(pos), true), (pack(other), false)]),
    );
    cache
        .feature_checks
        .insert(b.clone(), HashMap::from([(pack(pos), false)]));
    cache.chunks_without_starts.extend([pack(pos), pack(other)]);
    let starts = BTreeMap::from([
        (a.clone(), start(pos, 0, true)),
        (b.clone(), start(pos, 2, true)),
        (c.clone(), start(pos, 9, false)),
    ]);
    cache.on_structure_load(pos, &starts);
    let load_count = cache.loaded_chunks[&pack(pos)].len();
    let pos_missing = cache.chunks_without_starts.contains(&pack(pos));
    let other_missing = cache.chunks_without_starts.contains(&pack(other));
    let a_checks = cache.feature_checks[&a].len();
    let b_checks = cache.feature_checks[&b].len();
    let load_queries = [
        query(&mut cache, pos, &a, false)?,
        query(&mut cache, pos, &a, true)?,
        query(&mut cache, pos, &b, false)?,
        query(&mut cache, pos, &b, true)?,
        query(&mut cache, pos, &c, false)?,
    ];
    let mut rows = vec![format!(
        "load|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        load_count,
        pos_missing,
        other_missing,
        a_checks,
        b_checks,
        load_queries[0],
        load_queries[1],
        load_queries[2],
        load_queries[3],
        load_queries[4],
    )];
    cache.increment_reference(pos, &a);
    cache.increment_reference(pos, &c);
    let a_refs = cache.loaded_chunks[&pack(pos)][&a];
    let c_refs = cache.loaded_chunks[&pack(pos)][&c];
    let increment_queries = [
        query(&mut cache, pos, &a, true)?,
        query(&mut cache, pos, &c, false)?,
        query(&mut cache, pos, &c, true)?,
    ];
    rows.push(format!(
        "increment|{}|{}|{}|{}|{}",
        a_refs, c_refs, increment_queries[0], increment_queries[1], increment_queries[2],
    ));
    let starts = BTreeMap::from([
        (a.clone(), start(pos, -1, true)),
        (b.clone(), start(pos, i32::MAX, true)),
        (
            c.clone(),
            RestoredStructureStart::Invalid {
                original: Tag::Compound(vec![]),
            },
        ),
    ]);
    cache.on_structure_load(pos, &starts);
    cache.increment_reference(pos, &b);
    let replaced_count = cache.loaded_chunks[&pack(pos)].len();
    let b_refs = cache.loaded_chunks[&pack(pos)][&b];
    let replace_queries = [
        query(&mut cache, pos, &a, false)?,
        query(&mut cache, pos, &b, false)?,
        query(&mut cache, pos, &b, true)?,
        query(&mut cache, pos, &c, false)?,
    ];
    rows.push(format!(
        "replace|{}|{}|{}|{}|{}|{}",
        replaced_count,
        b_refs,
        replace_queries[0],
        replace_queries[1],
        replace_queries[2],
        replace_queries[3],
    ));

    let cached = ChunkPos { x: 17, z: -11 };
    cache.chunks_without_starts.insert(pack(cached));
    cache
        .feature_checks
        .get_mut(&a)
        .unwrap()
        .insert(pack(cached), true);
    let calls = Cell::new(0);
    let predicted = cache.check_start(
        cached,
        &a,
        false,
        || panic!("missing storage was already checked"),
        || {
            calls.set(calls.get() + 1);
            true
        },
        || panic!("feature result should be cached"),
    )?;
    cache.increment_reference(cached, &b);
    let cached_missing = cache.chunks_without_starts.contains(&pack(cached));
    let cached_feature = cache.feature_checks[&a].contains_key(&pack(cached));
    let predicted_queries = [
        query(&mut cache, cached, &b, false)?,
        query(&mut cache, cached, &b, true)?,
    ];
    rows.push(format!(
        "predicted|{}|{}|{}|{}|{}|{}",
        name(predicted),
        calls.get(),
        cached_missing,
        cached_feature,
        predicted_queries[0],
        predicted_queries[1],
    ));

    let d = ResourceId {
        namespace: "test".into(),
        path: "a//b".into(),
    };
    let e = ResourceId {
        namespace: "test".into(),
        path: "".into(),
    };
    let registry = BTreeSet::from([a.clone(), b.clone(), c.clone(), d.clone(), e.clone()]);
    rows.push(format!(
        "missing|{}",
        scan_saved_starts(&document(None), &registry)?.is_none()
    ));
    let starts = Tag::Compound(vec![
        (
            "test:a".into(),
            start_tag(Some("test:a"), Some(Tag::Int(-2))),
        ),
        (
            "test:b".into(),
            start_tag(Some("INVALID"), Some(Tag::Int(7))),
        ),
        ("test:c".into(), start_tag(None, None)),
        (
            "test:a//b".into(),
            start_tag(Some("test:a//b"), Some(Tag::Int(9))),
        ),
        ("test:".into(), start_tag(Some("test:"), Some(Tag::Int(11)))),
        (
            "test:unknown".into(),
            start_tag(Some("test:unknown"), Some(Tag::Int(4))),
        ),
        (
            "Bad Name".into(),
            start_tag(Some("whatever"), Some(Tag::Int(5))),
        ),
        ("test:other".into(), Tag::Int(42)),
    ]);
    let scanned = scan_saved_starts(&document(Some(starts)), &registry)?.unwrap();
    rows.push(format!(
        "scan|{}|{}|{}|{}|{}|{}",
        scanned.len(),
        scanned[&a],
        scanned.get(&b).copied().unwrap_or(-99),
        scanned[&c],
        scanned[&d],
        scanned[&e]
    ));
    Ok(rows)
}

#[test]
fn loaded_cache_and_saved_scan_follow_java_rules() -> Result<()> {
    assert_eq!(
        java_trace()?,
        [
            "load|2|false|true|1|0|START_PRESENT|START_PRESENT|START_PRESENT|START_NOT_PRESENT|START_NOT_PRESENT",
            "increment|1|1|START_NOT_PRESENT|START_PRESENT|START_NOT_PRESENT",
            "replace|2|-2147483648|START_NOT_PRESENT|START_PRESENT|START_NOT_PRESENT|START_NOT_PRESENT",
            "predicted|CHUNK_LOAD_NEEDED|1|false|true|START_PRESENT|START_NOT_PRESENT",
            "missing|true",
            "scan|4|-2|-99|0|9|11",
        ]
    );
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
fn structure_check_matches_java_loaded_cache_and_storage_scan() -> Result<()> {
    let expected = crate::worldgen::postprocessing_java_results(
        "StructureCheckOracle",
        include_str!("../tests/java/StructureCheckOracle.java"),
        &[],
    );
    assert_eq!(java_trace()?, expected);
    Ok(())
}

#[test]
#[cfg(windows)]
#[ignore = "requires Minecraft 26.3 and a private generated world with saved structures"]
fn real_saved_structure_scan_matches_java_from_a_world_copy() -> Result<()> {
    use anyhow::Context;
    use native_persistence::world::{DimensionId, WorldReader};
    use native_resources::packs::{ResourceProvider, ResourceStack};

    let root = std::fs::canonicalize(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp"),
    )?;
    let source = std::fs::canonicalize(
        std::env::var_os("RECRAFT_SAVED_TICKING_TEST_WORLD").context("test world not set")?,
    )?;
    ensure!(
        source != root && source.starts_with(&root),
        "test world is outside the private directory"
    );
    let copy = tempfile::Builder::new()
        .prefix("structure-check-")
        .tempdir_in(&root)?;
    std::fs::copy(source.join("level.dat"), copy.path().join("level.dat"))?;
    let region = std::path::Path::new("dimensions/minecraft/overworld/region/r.0.0.mca");
    let destination = copy.path().join(region);
    std::fs::create_dir_all(destination.parent().context("region parent missing")?)?;
    std::fs::copy(source.join(region), destination)?;

    let game = std::env::var_os("MINECRAFT_DIR")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(native_resources::default_minecraft_dir)?;
    let mut resources = ResourceStack::open(&game)?;
    let registry = resources
        .list_data("worldgen/structure")?
        .into_iter()
        .collect();
    let mut reader = WorldReader::open_for_session(copy.path(), DimensionId::parse("overworld")?)?;
    let mut chosen = None;
    for x in 16..=24 {
        for z in 16..=24 {
            let Some(chunk) = reader.read_chunk(x, z)? else {
                continue;
            };
            let Some(starts) = scan_saved_starts(&chunk.document, &registry)? else {
                continue;
            };
            if !starts.is_empty() {
                chosen = Some((chunk, starts));
                break;
            }
        }
        if chosen.is_some() {
            break;
        }
    }
    let (chunk, starts) = chosen.context("fixture has no registered structure start")?;
    let path = copy.path().join("structure-scan.nbt");
    std::fs::write(&path, native_persistence::nbt::write(&chunk.document)?)?;
    let path = path.to_str().context("test path is not Unicode")?;
    let java = crate::worldgen::postprocessing_java_results(
        "StructureCheckOracle",
        include_str!("../tests/java/StructureCheckOracle.java"),
        &[path],
    );
    let actual = starts
        .iter()
        .map(|(id, refs)| format!("{}:{}={refs}", id.namespace, id.path))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(java, [format!("actual|{actual}")]);
    Ok(())
}

#[test]
fn missing_storage_and_feature_predictions_are_cached_and_invalidated() -> Result<()> {
    let mut cache = StructureCheck::default();
    let pos = ChunkPos { x: -8, z: 12 };
    let structure = id("test:a");
    let scans = Cell::new(0);
    let generations = Cell::new(0);
    for _ in 0..2 {
        assert_eq!(
            cache.check_start(
                pos,
                &structure,
                false,
                || {
                    scans.set(scans.get() + 1);
                    StructureStorageScan::NoStarts
                },
                || true,
                || {
                    generations.set(generations.get() + 1);
                    Ok(true)
                },
            )?,
            StructureCheckResult::ChunkLoadNeeded
        );
    }
    assert_eq!((scans.get(), generations.get()), (1, 1));
    let starts = BTreeMap::from([(structure.clone(), start(pos, 0, true))]);
    cache.on_structure_load(pos, &starts);
    assert!(!cache.chunks_without_starts.contains(&pack(pos)));
    assert!(!cache.feature_checks[&structure].contains_key(&pack(pos)));
    assert_eq!(query(&mut cache, pos, &structure, true)?, "START_PRESENT");
    Ok(())
}

#[test]
fn failed_storage_and_placement_do_not_claim_a_structure_is_absent() -> Result<()> {
    let mut cache = StructureCheck::default();
    let pos = ChunkPos { x: 5, z: -3 };
    let structure = id("test:a");
    assert_eq!(
        cache.check_start(
            pos,
            &structure,
            false,
            || StructureStorageScan::ChunkLoadNeeded,
            || panic!("cannot infer placement after a failed read"),
            || panic!("cannot infer generation after a failed read")
        )?,
        StructureCheckResult::ChunkLoadNeeded
    );
    assert!(!cache.chunks_without_starts.contains(&pack(pos)));
    assert_eq!(
        cache.check_start(
            pos,
            &structure,
            false,
            || StructureStorageScan::NoStarts,
            || false,
            || panic!("placement rejected the chunk")
        )?,
        StructureCheckResult::StartNotPresent
    );
    assert!(cache.chunks_without_starts.contains(&pack(pos)));
    assert!(cache.feature_checks.is_empty());
    Ok(())
}

#[test]
fn no_starts_cache_clears_at_javas_size_limit() -> Result<()> {
    let mut cache = StructureCheck::default();
    cache
        .chunks_without_starts
        .extend((0..MAX_CHUNKS_WITHOUT_STARTS).map(|x| pack(ChunkPos { x: x as i32, z: 0 })));
    let next = ChunkPos { x: -1, z: 0 };
    assert_eq!(
        cache.check_start(
            next,
            &id("test:a"),
            false,
            || StructureStorageScan::NoStarts,
            || false,
            || panic!("placement rejected the chunk")
        )?,
        StructureCheckResult::StartNotPresent
    );
    assert_eq!(cache.chunks_without_starts.len(), 1);
    assert!(cache.chunks_without_starts.contains(&pack(next)));
    Ok(())
}

#[test]
fn saved_scan_preserves_last_duplicate_and_rejects_ambiguous_aliases() -> Result<()> {
    let registry = BTreeSet::from([id("minecraft:a")]);
    let starts = Tag::Compound(vec![
        (
            "minecraft:a".into(),
            start_tag(Some("minecraft:a"), Some(Tag::Int(3))),
        ),
        (
            "minecraft:a".into(),
            start_tag(Some("minecraft:a"), Some(Tag::Long(7))),
        ),
    ]);
    assert_eq!(
        scan_saved_starts(&document(Some(starts)), &registry)?.unwrap()[&id("minecraft:a")],
        7
    );
    let aliases = Tag::Compound(vec![
        ("a".into(), start_tag(None, Some(Tag::Int(1)))),
        ("minecraft:a".into(), start_tag(None, Some(Tag::Int(2)))),
    ]);
    assert!(scan_saved_starts(&document(Some(aliases)), &registry).is_err());
    let mut version = document(None);
    if let Tag::Compound(fields) = &mut version.value {
        fields[0].1 = Tag::Int(TARGET_DATA_VERSION - 1);
    }
    assert!(scan_saved_starts(&version, &registry).is_err());
    let invalid = Tag::Compound(vec![(JavaString(vec![0xd800]), start_tag(None, None))]);
    assert!(
        scan_saved_starts(&document(Some(invalid)), &registry)?
            .unwrap()
            .is_empty()
    );
    Ok(())
}
