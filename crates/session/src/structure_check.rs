//! Java's structure-presence cache for locate and structure loading.
//!
//! A storage scan and a loaded start use different validity rules. This cache
//! does not itself load chunks, generate structures, or change a world.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Result, ensure};
use native_persistence::{
    nbt::{NamedTag, Tag},
    world::TARGET_DATA_VERSION,
};
use native_resources::packs::ResourceId;
use native_world::loaded::ChunkPos;

use crate::worldgen::saved_structure_starts::RestoredStructureStart;

const MAX_CHUNKS_WITHOUT_STARTS: usize = 131_072;

/// Java distinguishes a known absence from a chunk that must be loaded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StructureCheckResult {
    StartPresent,
    StartNotPresent,
    ChunkLoadNeeded,
}

/// The result of an actual storage scan, before any generation prediction.
#[derive(Debug, Eq, PartialEq)]
pub enum StructureStorageScan {
    /// No usable `structures.starts` was found; placement must be checked.
    NoStarts,
    /// An unreadable, unsupported or unconvertible chunk must be loaded.
    ChunkLoadNeeded,
    /// Reference counts obtained from the selected structure registry.
    Starts(BTreeMap<ResourceId, i32>),
}

/// Main-thread state for one world and its frozen structure registry.
#[derive(Default)]
pub struct StructureCheck {
    loaded_chunks: HashMap<i64, BTreeMap<ResourceId, i32>>,
    feature_checks: BTreeMap<ResourceId, HashMap<i64, bool>>,
    chunks_without_starts: HashSet<i64>,
}

impl StructureCheck {
    #[cfg(test)]
    pub(crate) fn loaded_reference_for_test(
        &self,
        position: ChunkPos,
        structure: &ResourceId,
    ) -> Option<i32> {
        self.loaded_chunks
            .get(&pack(position))?
            .get(structure)
            .copied()
    }

    #[cfg(test)]
    pub(crate) fn loaded_snapshot_for_test(
        &self,
        position: ChunkPos,
    ) -> Option<BTreeMap<ResourceId, i32>> {
        self.loaded_chunks.get(&pack(position)).cloned()
    }

    /// Run the same cache, storage, placement and generation checks as Java.
    /// Callbacks must inspect the same world seed, registry and chunk source.
    pub fn check_start(
        &mut self,
        position: ChunkPos,
        structure: &ResourceId,
        skip_referenced: bool,
        scan: impl FnOnce() -> StructureStorageScan,
        restrictions_allow: impl FnOnce() -> bool,
        can_generate: impl FnOnce() -> Result<bool>,
    ) -> Result<StructureCheckResult> {
        let key = pack(position);
        if let Some(starts) = self.loaded_chunks.get(&key) {
            return Ok(check_structure_info(starts, structure, skip_referenced));
        }
        if !self.chunks_without_starts.contains(&key) {
            match scan() {
                StructureStorageScan::Starts(starts) => {
                    let result = check_structure_info(&starts, structure, skip_referenced);
                    self.store_full_results(key, starts);
                    return Ok(result);
                }
                StructureStorageScan::ChunkLoadNeeded => {
                    return Ok(StructureCheckResult::ChunkLoadNeeded);
                }
                StructureStorageScan::NoStarts => {
                    if self.chunks_without_starts.len() >= MAX_CHUNKS_WITHOUT_STARTS {
                        self.chunks_without_starts.clear();
                    }
                    self.chunks_without_starts.insert(key);
                }
            }
        }
        if !restrictions_allow() {
            return Ok(StructureCheckResult::StartNotPresent);
        }
        let checks = self.feature_checks.entry(structure.clone()).or_default();
        let can_generate = match checks.get(&key) {
            Some(&value) => value,
            None => {
                let value = can_generate()?;
                checks.insert(key, value);
                value
            }
        };
        Ok(if can_generate {
            StructureCheckResult::ChunkLoadNeeded
        } else {
            StructureCheckResult::StartNotPresent
        })
    }

    /// Install the actual loaded starts. Java counts only starts with pieces,
    /// unlike its abbreviated on-disk scan, which only rejects `INVALID`.
    pub fn on_structure_load<'a>(
        &mut self,
        position: ChunkPos,
        starts: impl IntoIterator<Item = (&'a ResourceId, &'a RestoredStructureStart)>,
    ) {
        let starts = starts
            .into_iter()
            .filter_map(|(id, start)| match start {
                RestoredStructureStart::Present {
                    references, pieces, ..
                } if !pieces.is_empty() => Some((id.clone(), *references)),
                _ => None,
            })
            .collect();
        self.store_full_results(pack(position), starts);
    }

    /// Update the cache after the live structure start's reference increases.
    /// The caller is responsible for updating that actual start as well.
    pub fn increment_reference(&mut self, position: ChunkPos, structure: &ResourceId) {
        let key = pack(position);
        let references = self
            .loaded_chunks
            .entry(key)
            .or_default()
            .entry(structure.clone())
            .or_insert(0);
        *references = references.wrapping_add(1);
        self.chunks_without_starts.remove(&key);
    }

    fn store_full_results(&mut self, key: i64, starts: BTreeMap<ResourceId, i32>) {
        self.loaded_chunks.insert(key, starts);
        for checks in self.feature_checks.values_mut() {
            checks.remove(&key);
        }
        self.chunks_without_starts.remove(&key);
    }
}

fn pack(position: ChunkPos) -> i64 {
    ((position.x as u32 as u64) | ((position.z as u32 as u64) << 32)) as i64
}

/// Structure registry lookup does not open a file. Java's Identifier accepts
/// some paths that the resource-file path validator deliberately rejects.
fn java_structure_id(name: &str) -> Option<ResourceId> {
    let (namespace, path) = name.split_once(':').unwrap_or(("minecraft", name));
    let namespace = if namespace.is_empty() {
        "minecraft"
    } else {
        namespace
    };
    let common =
        |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte);
    if namespace == ".."
        || !namespace.bytes().all(common)
        || !path.bytes().all(|byte| common(byte) || byte == b'/')
    {
        return None;
    }
    Some(ResourceId {
        namespace: namespace.to_owned(),
        path: path.to_owned(),
    })
}

fn check_structure_info(
    starts: &BTreeMap<ResourceId, i32>,
    structure: &ResourceId,
    skip_referenced: bool,
) -> StructureCheckResult {
    let references = starts.get(structure).copied().unwrap_or(-1);
    if references != -1 && (!skip_referenced || references == 0) {
        StructureCheckResult::StartPresent
    } else {
        StructureCheckResult::StartNotPresent
    }
}

/// Interpret the 26.3 `structures.starts` fields used by Java's abbreviated
/// storage check. `registry` must be the world's actual frozen registry; this
/// does not prove that the corresponding complete start can be restored.
/// Duplicate aliases with ambiguous Java map order are rejected.
pub fn scan_saved_starts(
    document: &NamedTag,
    registry: &BTreeSet<ResourceId>,
) -> Result<Option<BTreeMap<ResourceId, i32>>> {
    ensure!(
        matches!(
            document.value.get("DataVersion"),
            Some(Tag::Int(TARGET_DATA_VERSION))
        ),
        "unsupported structure scan data version"
    );
    let Some(Tag::Compound(_)) = document.value.get("structures") else {
        return Ok(None);
    };
    let Some(Tag::Compound(starts)) = document
        .value
        .get("structures")
        .and_then(|structures| structures.get("starts"))
    else {
        return Ok(None);
    };
    let mut seen_names = HashSet::new();
    let mut result = BTreeMap::new();
    for (name, value) in starts.iter().rev() {
        if !seen_names.insert(name.0.as_slice()) {
            continue;
        }
        let Ok(name) = String::from_utf16(&name.0) else {
            continue;
        };
        let Some(id) = java_structure_id(&name) else {
            continue;
        };
        if !registry.contains(&id) {
            continue;
        }
        let Tag::Compound(_) = value else {
            continue;
        };
        if matches!(value.get("id"), Some(Tag::String(id)) if id.matches("INVALID")) {
            continue;
        }
        let references = value
            .get("references")
            .and_then(Tag::as_java_int)
            .unwrap_or(0);
        ensure!(
            result.insert(id, references).is_none(),
            "ambiguous duplicate structure registry key"
        );
    }
    Ok(Some(result))
}

#[cfg(test)]
#[path = "structure_check_tests.rs"]
mod tests;
