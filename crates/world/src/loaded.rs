//! Complete block-state and biome identities for chunks loaded from a saved world.
//!
//! This representation deliberately does not infer collision or rendering behavior from
//! an identifier. Missing chunk and section data remains distinguishable from air.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const BLOCK_COUNT: usize = 4096;
pub const BIOME_COUNT: usize = 64;
pub const LIGHT_BYTES: usize = 2048;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BlockState {
    pub name: String,
    pub properties: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BlockStateId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BiomeId(pub u32);

/// A small shared view of registry entries without retaining terrain chunks.
#[derive(Clone, Debug)]
pub struct WorldRegistriesSnapshot {
    states: Registry<BlockState>,
    biomes: Registry<String>,
}

impl WorldRegistriesSnapshot {
    pub fn state(&self, id: BlockStateId) -> Option<&BlockState> {
        self.states.get(id.0)
    }

    pub fn biome_by_id(&self, id: BiomeId) -> Option<&str> {
        self.biomes.get(id.0).map(String::as_str)
    }

    /// Existing IDs keep their meaning when both registries only grow.
    pub fn extends(&self, previous: &Self) -> bool {
        (Arc::ptr_eq(&self.states.entries, &previous.states.entries)
            || self.states.entries.starts_with(&previous.states.entries))
            && (Arc::ptr_eq(&self.biomes.entries, &previous.biomes.entries)
                || self.biomes.entries.starts_with(&previous.biomes.entries))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockEditError {
    UnknownState,
    UnknownCurrentState,
    MissingChunk,
    MissingSection,
    MissingBlockData,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChunkImportError {
    DimensionMismatch,
    MissingChunk,
    PositionMismatch,
    UnknownBlockState,
    UnknownBiome,
    StaleChunkSource,
    StaleBlockEdit,
}

impl std::fmt::Display for ChunkImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::DimensionMismatch => "chunk belongs to a different dimension",
            Self::MissingChunk => "source does not contain the requested chunk",
            Self::PositionMismatch => "chunk position does not match its key",
            Self::UnknownBlockState => "chunk contains an unknown block-state ID",
            Self::UnknownBiome => "chunk contains an unknown biome ID",
            Self::StaleChunkSource => "saved chunk source changed since loading",
            Self::StaleBlockEdit => "source chunk conflicts with a pending block edit",
        })
    }
}

impl std::error::Error for ChunkImportError {}

impl std::fmt::Display for BlockEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnknownState => "unknown block state",
            Self::UnknownCurrentState => "current block has an unknown block-state ID",
            Self::MissingChunk => "chunk is not loaded",
            Self::MissingSection => "section is not loaded",
            Self::MissingBlockData => "section has no block-state data",
        })
    }
}

impl std::error::Error for BlockEditError {}

#[derive(Clone, Debug)]
struct Registry<T> {
    entries: Arc<Vec<T>>,
    lookup: Arc<BTreeMap<T, u32>>,
}

impl<T: Ord + Clone> Default for Registry<T> {
    fn default() -> Self {
        Self {
            entries: Arc::new(Vec::new()),
            lookup: Arc::new(BTreeMap::new()),
        }
    }
}

impl<T: Ord + Clone> Registry<T> {
    fn intern(&mut self, value: T) -> u32 {
        if let Some(id) = self.lookup.get(&value) {
            return *id;
        }
        let id = u32::try_from(self.entries.len()).expect("registry exceeds u32 capacity");
        Arc::make_mut(&mut self.entries).push(value.clone());
        Arc::make_mut(&mut self.lookup).insert(value, id);
        id
    }

    fn get(&self, id: u32) -> Option<&T> {
        self.entries.get(id as usize)
    }

    /// Merge every source entry in order. A missing map means that the source
    /// IDs already have the same meanings in the resulting registry.
    fn merge_from(&mut self, source: &Self) -> Option<Vec<u32>> {
        if Arc::ptr_eq(&self.entries, &source.entries) {
            return None;
        }
        if self.entries.len() >= source.entries.len() {
            if self.entries.starts_with(&source.entries) {
                return None;
            }
        } else if source.entries.starts_with(&self.entries) {
            *self = source.clone();
            return None;
        }
        Some(
            source
                .entries
                .iter()
                .cloned()
                .map(|value| self.intern(value))
                .collect(),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BlockPosition {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPosition {
    pub fn chunk(self) -> ChunkPos {
        ChunkPos {
            x: self.x.div_euclid(16),
            z: self.z.div_euclid(16),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockEdit {
    pub position: BlockPosition,
    /// None means the source section had no known block data.
    pub original: Option<BlockState>,
    pub replacement: BlockState,
}

/// A fluid tick saved by Java as a chunk-relative delay and priority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedFluidTick {
    pub fluid: String,
    pub position: [i32; 3],
    pub delay: i32,
    pub priority: i32,
}

/// A block tick saved by Java as a chunk-relative delay and priority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedBlockTick {
    pub block: String,
    pub position: [i32; 3],
    pub delay: i32,
    pub priority: i32,
}

/// Encoded source block entities are opaque to the renderer and shared across
/// world snapshots. The session decodes them only when needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedBlockEntities {
    Empty,
    Encoded(Arc<[u8]>),
    Unavailable,
}

/// Original chunk preparation and scheduled tick fields. An empty value only
/// means these saved fields are absent; it does not establish ticking readiness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedChunkActivation {
    Empty,
    Encoded(Arc<[u8]>),
    Unavailable,
}

/// The structures field from the fingerprinted saved chunk, not a view of
/// later live structure changes. Absent and unreadable data remain distinct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedChunkStructureSource {
    Absent,
    Encoded(Arc<[u8]>),
    Unavailable,
}

#[derive(Clone, Debug)]
struct SavedChunkSource {
    fingerprint: [u8; 32],
    activation: Option<SavedChunkActivation>,
    structures: Option<SavedChunkStructureSource>,
    section_order: Option<Arc<[i8]>>,
}

#[derive(Clone, Debug)]
pub struct Section {
    /// Absent data is not treated as air.
    pub blocks: Option<Box<[BlockStateId; BLOCK_COUNT]>>,
    pub biomes: Option<Box<[BiomeId; BIOME_COUNT]>>,
    pub block_light: Option<Box<[u8; LIGHT_BYTES]>>,
    pub sky_light: Option<Box<[u8; LIGHT_BYTES]>>,
}

#[derive(Clone, Debug)]
pub struct Chunk {
    pub position: ChunkPos,
    pub status: Option<String>,
    /// True when saved lighting was marked complete or generated lighting was
    /// calculated for the current blocks. A missing block-light array then
    /// represents a zero-filled layer.
    pub block_light_correct: bool,
    pub sections: BTreeMap<i8, Arc<Section>>,
}

#[derive(Clone, Debug, Default)]
pub struct World {
    pub dimension: String,
    /// Hashed world seed for Java's block-position biome selection, when known.
    biome_zoom_seed: Option<i64>,
    /// The resolved registry ID of this dimension's type, when available.
    /// This travels with snapshots so streamed mesh work uses the same type.
    pub dimension_type: Option<String>,
    /// Inline dimension type JSON, shared with rendering snapshots when the
    /// type is not a registry reference.
    pub inline_dimension_type: Option<Arc<str>>,
    states: Registry<BlockState>,
    biomes: Registry<String>,
    pub chunks: BTreeMap<ChunkPos, Arc<Chunk>>,
    pub missing_chunks: BTreeSet<ChunkPos>,
    pub saved_fluid_ticks: BTreeMap<ChunkPos, Vec<SavedFluidTick>>,
    pub saved_block_ticks: BTreeMap<ChunkPos, Vec<SavedBlockTick>>,
    pub saved_block_entities: BTreeMap<ChunkPos, SavedBlockEntities>,
    // Full original NBT fingerprints, shared by render snapshots. They remain
    // available while a dirty chunk is parked outside the active window.
    saved_chunk_sources: Arc<BTreeMap<ChunkPos, SavedChunkSource>>,
    /// Session changes visible to snapshots; the saved source remains unchanged
    /// so a later draft can check it for concurrent edits.
    pub live_block_entities: BTreeMap<ChunkPos, SavedBlockEntities>,
    block_edits: Arc<BTreeMap<BlockPosition, BlockEdit>>,
}

impl World {
    /// Share only the requested resident chunks and their per-chunk sidecars.
    /// Source fingerprints and recorded edits remain available for unloaded
    /// chunks, matching a cloned world whose resident maps were filtered.
    pub fn selected_chunk_view(&self, positions: &BTreeSet<ChunkPos>) -> Self {
        fn selected<V: Clone>(
            source: &BTreeMap<ChunkPos, V>,
            positions: &BTreeSet<ChunkPos>,
        ) -> BTreeMap<ChunkPos, V> {
            if positions.len() < source.len() {
                positions
                    .iter()
                    .filter_map(|pos| source.get(pos).map(|value| (*pos, value.clone())))
                    .collect()
            } else {
                source
                    .iter()
                    .filter(|(pos, _)| positions.contains(*pos))
                    .map(|(pos, value)| (*pos, value.clone()))
                    .collect()
            }
        }

        Self {
            dimension: self.dimension.clone(),
            biome_zoom_seed: self.biome_zoom_seed,
            dimension_type: self.dimension_type.clone(),
            inline_dimension_type: self.inline_dimension_type.clone(),
            states: self.states.clone(),
            biomes: self.biomes.clone(),
            chunks: selected(&self.chunks, positions),
            missing_chunks: self
                .missing_chunks
                .intersection(positions)
                .copied()
                .collect(),
            saved_fluid_ticks: selected(&self.saved_fluid_ticks, positions),
            saved_block_ticks: selected(&self.saved_block_ticks, positions),
            saved_block_entities: selected(&self.saved_block_entities, positions),
            saved_chunk_sources: Arc::clone(&self.saved_chunk_sources),
            live_block_entities: selected(&self.live_block_entities, positions),
            block_edits: Arc::clone(&self.block_edits),
        }
    }

    /// Associate a saved chunk with the exact NBT document used to load it.
    pub fn remember_saved_chunk_source(&mut self, pos: ChunkPos, fingerprint: [u8; 32]) {
        Arc::make_mut(&mut self.saved_chunk_sources).insert(
            pos,
            SavedChunkSource {
                fingerprint,
                activation: None,
                structures: None,
                section_order: None,
            },
        );
    }

    /// Retain preparation and scheduled tick inputs from the fingerprinted document.
    pub fn remember_saved_chunk_source_with_activation(
        &mut self,
        pos: ChunkPos,
        fingerprint: [u8; 32],
        activation: SavedChunkActivation,
    ) {
        Arc::make_mut(&mut self.saved_chunk_sources).insert(
            pos,
            SavedChunkSource {
                fingerprint,
                activation: Some(activation),
                structures: None,
                section_order: None,
            },
        );
    }

    pub fn saved_chunk_source(&self, pos: ChunkPos) -> Option<[u8; 32]> {
        self.saved_chunk_sources
            .get(&pos)
            .map(|source| source.fingerprint)
    }

    pub fn saved_chunk_activation(&self, pos: ChunkPos) -> Option<&SavedChunkActivation> {
        self.saved_chunk_sources.get(&pos)?.activation.as_ref()
    }

    /// Attach structures captured from the same saved document. Replacing a
    /// source clears this metadata until it is captured again.
    pub fn remember_saved_chunk_structure_source(
        &mut self,
        pos: ChunkPos,
        fingerprint: [u8; 32],
        structures: SavedChunkStructureSource,
    ) -> bool {
        if self.saved_chunk_source(pos) != Some(fingerprint) {
            return false;
        }
        Arc::make_mut(&mut self.saved_chunk_sources)
            .get_mut(&pos)
            .expect("saved chunk source was checked")
            .structures = Some(structures);
        true
    }

    /// This is original saved data only; holder readiness and live structure
    /// changes must be checked separately before using it for spawning.
    pub fn saved_chunk_structure_source(
        &self,
        pos: ChunkPos,
    ) -> Option<&SavedChunkStructureSource> {
        self.saved_chunk_sources.get(&pos)?.structures.as_ref()
    }

    /// Preserve the original serialized section order for saved-light tasks.
    /// The caller supplies an order captured from the fingerprinted document.
    /// Reject duplicates or any mismatch with the materialized chunk.
    pub fn remember_saved_section_order(&mut self, pos: ChunkPos, order: Arc<[i8]>) -> bool {
        let Some(chunk) = self.chunks.get(&pos) else {
            return false;
        };
        if chunk.position != pos
            || order.len() != chunk.sections.len()
            || !self.saved_chunk_sources.contains_key(&pos)
        {
            return false;
        }
        let mut seen = [false; 256];
        for &y in order.iter() {
            let index = (i16::from(y) - i16::from(i8::MIN)) as usize;
            if std::mem::replace(&mut seen[index], true) || !chunk.sections.contains_key(&y) {
                return false;
            }
        }
        Arc::make_mut(&mut self.saved_chunk_sources)
            .get_mut(&pos)
            .expect("saved source was checked")
            .section_order = Some(order);
        true
    }

    /// Original saved order, shared with snapshots and chunk imports.
    pub fn saved_section_order(&self, pos: ChunkPos) -> Option<&Arc<[i8]>> {
        self.saved_chunk_sources.get(&pos)?.section_order.as_ref()
    }

    /// Forget clean, evicted chunks; dirty parked chunks retain their source.
    pub fn forget_saved_chunk_source(&mut self, pos: ChunkPos) {
        if self.saved_chunk_sources.contains_key(&pos) {
            Arc::make_mut(&mut self.saved_chunk_sources).remove(&pos);
        }
    }

    pub fn visible_block_entities(&self, pos: &ChunkPos) -> Option<&SavedBlockEntities> {
        self.live_block_entities
            .get(pos)
            .or_else(|| self.saved_block_entities.get(pos))
    }
    pub fn new(dimension: impl Into<String>) -> Self {
        Self {
            dimension: dimension.into(),
            ..Self::default()
        }
    }
    pub fn intern_state(&mut self, state: BlockState) -> BlockStateId {
        BlockStateId(self.states.intern(state))
    }
    pub fn intern_biome(&mut self, biome: String) -> BiomeId {
        BiomeId(self.biomes.intern(biome))
    }
    pub fn state(&self, id: BlockStateId) -> Option<&BlockState> {
        self.states.get(id.0)
    }
    /// Find an already-interned state without changing the shared registry.
    pub fn block_state_id(&self, state: &BlockState) -> Option<BlockStateId> {
        self.states.lookup.get(state).copied().map(BlockStateId)
    }
    pub fn biome_by_id(&self, id: BiomeId) -> Option<&str> {
        self.biomes.get(id.0).map(String::as_str)
    }
    pub fn state_count(&self) -> usize {
        self.states.entries.len()
    }

    /// Share the state and biome tables without retaining any chunk data.
    pub fn registries_snapshot(&self) -> WorldRegistriesSnapshot {
        WorldRegistriesSnapshot {
            states: self.states.clone(),
            biomes: self.biomes.clone(),
        }
    }

    /// Adopt a later append-only registry revision without remapping chunk IDs.
    /// A conflicting or truncated revision leaves both tables unchanged.
    pub fn adopt_registries_snapshot(&mut self, snapshot: &WorldRegistriesSnapshot) -> bool {
        if !snapshot.extends(&self.registries_snapshot()) {
            return false;
        }
        self.states = snapshot.states.clone();
        self.biomes = snapshot.biomes.clone();
        true
    }

    /// Whether existing block-state IDs from `previous` retain their meaning.
    /// Snapshots normally share the registry and can be checked without a scan.
    pub fn state_registry_extends(&self, previous: &World) -> bool {
        Arc::ptr_eq(&self.states.entries, &previous.states.entries)
            || self.states.entries.starts_with(&previous.states.entries)
    }

    pub fn states(&self) -> impl Iterator<Item = (BlockStateId, &BlockState)> {
        self.states
            .entries
            .iter()
            .enumerate()
            .map(|(index, state)| (BlockStateId(index as u32), state))
    }
    pub fn biome_count(&self) -> usize {
        self.biomes.entries.len()
    }

    /// Pending block changes, retained independently of chunk residency.
    pub fn block_edits(&self) -> impl Iterator<Item = &BlockEdit> {
        self.block_edits.values()
    }

    /// Share a stable view of recorded edits with background work. Later
    /// mutations use copy-on-write and cannot change this snapshot.
    pub fn block_edits_snapshot(&self) -> Arc<BTreeMap<BlockPosition, BlockEdit>> {
        Arc::clone(&self.block_edits)
    }

    pub fn block_edits_in_chunk(&self, pos: ChunkPos) -> impl Iterator<Item = &BlockEdit> {
        self.block_edits
            .values()
            .filter(move |edit| edit.position.chunk() == pos)
    }

    /// Record a block mutation performed by a session that also updates chunk
    /// data directly. The first source state remains authoritative across edits.
    pub fn record_block_edit(
        &mut self,
        position: BlockPosition,
        original: Option<BlockState>,
        replacement: BlockState,
    ) {
        let block_edits = Arc::make_mut(&mut self.block_edits);
        let original = block_edits
            .get(&position)
            .map(|edit| edit.original.clone())
            .unwrap_or(original);
        if original.as_ref() == Some(&replacement) {
            block_edits.remove(&position);
        } else {
            block_edits.insert(
                position,
                BlockEdit {
                    position,
                    original,
                    replacement,
                },
            );
        }
    }

    pub fn dirty_chunk_positions(&self) -> BTreeSet<ChunkPos> {
        self.block_edits
            .values()
            .map(|edit| edit.position.chunk())
            .collect()
    }

    /// Hash a chunk from another world after resolving its registry identities
    /// into this world's stable registry. This compares complete terrain,
    /// biome and light contents without retaining the original chunk arrays.
    /// Unknown identities and mismatched dimensions cannot be compared.
    pub fn chunk_fingerprint(&self, source: &World, pos: ChunkPos) -> Option<[u8; 32]> {
        let chunk = source.chunks.get(&pos)?;
        if chunk.position != pos {
            return None;
        }
        self.fingerprint_chunk_data(source, chunk)
    }

    /// Compare an already detached chunk using the registry it came from.
    pub fn fingerprint_chunk_data(&self, source: &World, chunk: &Chunk) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};

        if self.dimension != source.dimension {
            return None;
        }
        let pos = chunk.position;
        let mut hash = Sha256::new();
        hash.update(b"native-world-chunk-v1");
        hash.update(pos.x.to_le_bytes());
        hash.update(pos.z.to_le_bytes());
        hash.update([u8::from(chunk.block_light_correct)]);
        match &chunk.status {
            Some(status) => {
                hash.update([1]);
                hash.update((status.len() as u64).to_le_bytes());
                hash.update(status.as_bytes());
            }
            None => hash.update([0]),
        }
        hash.update((chunk.sections.len() as u64).to_le_bytes());
        let same_registry = std::ptr::eq(self, source);
        let mut states = if same_registry {
            Vec::new()
        } else {
            vec![None; source.states.entries.len()]
        };
        let mut biomes = if same_registry {
            Vec::new()
        } else {
            vec![None; source.biomes.entries.len()]
        };
        let mut blocks = [0u8; BLOCK_COUNT * 4];
        let mut biome_bytes = [0u8; BIOME_COUNT * 4];
        for (&y, section) in &chunk.sections {
            hash.update([y as u8]);
            if let Some(values) = &section.blocks {
                hash.update([1]);
                for (index, id) in values.iter().enumerate() {
                    let state = source.state(*id)?;
                    let mapped = if same_registry {
                        id.0
                    } else {
                        let slot = states.get_mut(id.0 as usize)?;
                        match *slot {
                            Some(mapped) => mapped,
                            None => {
                                let mapped = *self.states.lookup.get(state)?;
                                *slot = Some(mapped);
                                mapped
                            }
                        }
                    };
                    blocks[index * 4..index * 4 + 4].copy_from_slice(&mapped.to_le_bytes());
                }
                hash.update(&blocks);
            } else {
                hash.update([0]);
            }
            if let Some(values) = &section.biomes {
                hash.update([1]);
                for (index, id) in values.iter().enumerate() {
                    let biome = source.biome_by_id(*id)?;
                    let mapped = if same_registry {
                        id.0
                    } else {
                        let slot = biomes.get_mut(id.0 as usize)?;
                        match *slot {
                            Some(mapped) => mapped,
                            None => {
                                let mapped = *self.biomes.lookup.get(biome)?;
                                *slot = Some(mapped);
                                mapped
                            }
                        }
                    };
                    biome_bytes[index * 4..index * 4 + 4].copy_from_slice(&mapped.to_le_bytes());
                }
                hash.update(&biome_bytes);
            } else {
                hash.update([0]);
            }
            for layer in [&section.block_light, &section.sky_light] {
                if let Some(bytes) = layer {
                    hash.update([1]);
                    hash.update(bytes.as_slice());
                } else {
                    hash.update([0]);
                }
            }
        }
        Some(hash.finalize().into())
    }

    pub fn biomes(&self) -> impl Iterator<Item = &str> {
        self.biomes.entries.iter().map(String::as_str)
    }

    /// Add a chunk decoded with a different registry. Existing chunks are never replaced.
    /// All references are validated before the destination is changed.
    pub fn import_chunk(
        &mut self,
        source: &World,
        pos: ChunkPos,
    ) -> Result<bool, ChunkImportError> {
        if self.dimension != source.dimension {
            return Err(ChunkImportError::DimensionMismatch);
        }
        let chunk = source
            .chunks
            .get(&pos)
            .ok_or(ChunkImportError::MissingChunk)?;
        if chunk.position != pos {
            return Err(ChunkImportError::PositionMismatch);
        }
        if self.chunks.contains_key(&pos) {
            return Ok(false);
        }
        let pending_edits: Vec<_> = self.block_edits_in_chunk(pos).cloned().collect();
        if let Some(expected) = self.saved_chunk_source(pos)
            && source.saved_chunk_source(pos) != Some(expected)
        {
            return Err(ChunkImportError::StaleChunkSource);
        }
        for edit in &pending_edits {
            let section_y = i8::try_from(edit.position.y.div_euclid(16))
                .map_err(|_| ChunkImportError::StaleBlockEdit)?;
            let index = edit.position.x.rem_euclid(16) as usize
                + edit.position.z.rem_euclid(16) as usize * 16
                + edit.position.y.rem_euclid(16) as usize * 256;
            let Some(blocks) = chunk
                .sections
                .get(&section_y)
                .and_then(|section| section.blocks.as_ref())
            else {
                return Err(ChunkImportError::StaleBlockEdit);
            };
            let Some(source_state) = blocks.get(index).and_then(|id| source.state(*id)) else {
                return Err(ChunkImportError::UnknownBlockState);
            };
            if source_state != &edit.replacement && edit.original.as_ref() != Some(source_state) {
                return Err(ChunkImportError::StaleBlockEdit);
            }
        }
        for section in chunk.sections.values() {
            if section
                .blocks
                .as_ref()
                .is_some_and(|blocks| blocks.iter().any(|id| source.state(*id).is_none()))
            {
                return Err(ChunkImportError::UnknownBlockState);
            }
            if section
                .biomes
                .as_ref()
                .is_some_and(|biomes| biomes.iter().any(|id| source.biome_by_id(*id).is_none()))
            {
                return Err(ChunkImportError::UnknownBiome);
            }
        }
        let states = self.states.merge_from(&source.states);
        let biomes = self.biomes.merge_from(&source.biomes);
        let mut sections: BTreeMap<_, _> =
            chunk
                .sections
                .iter()
                .map(|(&y, section)| {
                    // A streamed section can be shared when every ID it uses has
                    // the same meaning in both registries. Later edits use COW.
                    let blocks_unchanged = states.as_ref().is_none_or(|states| {
                        section.blocks.as_ref().is_none_or(|blocks| {
                            blocks.iter().all(|id| states[id.0 as usize] == id.0)
                        })
                    });
                    let biomes_unchanged = biomes.as_ref().is_none_or(|biomes| {
                        section.biomes.as_ref().is_none_or(|values| {
                            values.iter().all(|id| biomes[id.0 as usize] == id.0)
                        })
                    });
                    if blocks_unchanged && biomes_unchanged {
                        return (y, Arc::clone(section));
                    }
                    let mut section = (**section).clone();
                    if !blocks_unchanged && let Some(blocks) = &mut section.blocks {
                        let states = states.as_ref().expect("changed block IDs have a mapping");
                        for id in blocks.iter_mut() {
                            id.0 = states[id.0 as usize];
                        }
                    }
                    if !biomes_unchanged && let Some(values) = &mut section.biomes {
                        let biomes = biomes.as_ref().expect("changed biome IDs have a mapping");
                        for id in values.iter_mut() {
                            id.0 = biomes[id.0 as usize];
                        }
                    }
                    (y, Arc::new(section))
                })
                .collect();
        for edit in &pending_edits {
            let replacement = self.intern_state(edit.replacement.clone());
            let section_y = i8::try_from(edit.position.y.div_euclid(16))
                .expect("overlay section was validated before registry changes");
            let index = edit.position.x.rem_euclid(16) as usize
                + edit.position.z.rem_euclid(16) as usize * 16
                + edit.position.y.rem_euclid(16) as usize * 256;
            let section = sections
                .get_mut(&section_y)
                .expect("overlay section was validated before registry changes");
            let section = Arc::make_mut(section);
            section
                .blocks
                .as_mut()
                .expect("overlay block data was validated before registry changes")[index] =
                replacement;
        }
        self.chunks.insert(
            pos,
            Arc::new(Chunk {
                block_light_correct: chunk.block_light_correct,
                position: pos,
                status: chunk.status.clone(),
                sections,
            }),
        );
        self.missing_chunks.remove(&pos);
        if let Some(saved) = source.saved_chunk_sources.get(&pos) {
            Arc::make_mut(&mut self.saved_chunk_sources).insert(pos, saved.clone());
        } else {
            self.forget_saved_chunk_source(pos);
        }
        if let Some(ticks) = source.saved_fluid_ticks.get(&pos) {
            self.saved_fluid_ticks.insert(pos, ticks.clone());
        } else {
            self.saved_fluid_ticks.remove(&pos);
        }
        if let Some(ticks) = source.saved_block_ticks.get(&pos) {
            self.saved_block_ticks.insert(pos, ticks.clone());
        } else {
            self.saved_block_ticks.remove(&pos);
        }
        if let Some(entities) = source.saved_block_entities.get(&pos) {
            self.saved_block_entities.insert(pos, entities.clone());
        } else {
            self.saved_block_entities.remove(&pos);
        }
        if let Some(entities) = source.live_block_entities.get(&pos) {
            self.live_block_entities.insert(pos, entities.clone());
        } else {
            self.live_block_entities.remove(&pos);
        }
        Ok(true)
    }

    /// Restore one chunk's view and sidecars from an earlier world with the
    /// same append-only registries. Pending block edits must already agree.
    /// Intended for private views; this does not authorize world publication.
    pub fn restore_chunk_view_from(&mut self, source: &World, pos: ChunkPos) -> Option<()> {
        if self.dimension != source.dimension
            || !self.state_registry_extends(source)
            || !(Arc::ptr_eq(&self.biomes.entries, &source.biomes.entries)
                || self.biomes.entries.starts_with(&source.biomes.entries))
            || (!Arc::ptr_eq(&self.block_edits, &source.block_edits)
                && !self
                    .block_edits_in_chunk(pos)
                    .eq(source.block_edits_in_chunk(pos)))
        {
            return None;
        }
        fn restore<V: Clone>(
            target: &mut BTreeMap<ChunkPos, V>,
            source: &BTreeMap<ChunkPos, V>,
            pos: ChunkPos,
        ) {
            match source.get(&pos) {
                Some(value) => {
                    target.insert(pos, value.clone());
                }
                None => {
                    target.remove(&pos);
                }
            }
        }
        restore(&mut self.chunks, &source.chunks, pos);
        if source.missing_chunks.contains(&pos) {
            self.missing_chunks.insert(pos);
        } else {
            self.missing_chunks.remove(&pos);
        }
        restore(&mut self.saved_fluid_ticks, &source.saved_fluid_ticks, pos);
        restore(&mut self.saved_block_ticks, &source.saved_block_ticks, pos);
        restore(
            &mut self.saved_block_entities,
            &source.saved_block_entities,
            pos,
        );
        restore(
            &mut self.live_block_entities,
            &source.live_block_entities,
            pos,
        );
        if !Arc::ptr_eq(&self.saved_chunk_sources, &source.saved_chunk_sources) {
            restore(
                Arc::make_mut(&mut self.saved_chunk_sources),
                &source.saved_chunk_sources,
                pos,
            );
        }
        Some(())
    }

    pub fn block(&self, x: i32, y: i32, z: i32) -> Option<&BlockState> {
        self.state(self.block_id(x, y, z)?)
    }

    pub fn block_id(&self, x: i32, y: i32, z: i32) -> Option<BlockStateId> {
        let (section, local) = self.section_and_local(x, y, z)?;
        let index = local.0 + local.2 * 16 + local.1 * 256;
        section.blocks.as_ref()?.get(index).copied()
    }

    /// Edit only already loaded block data; cloned snapshots retain their old chunks.
    pub fn set_block_id(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        state: BlockStateId,
    ) -> Result<bool, BlockEditError> {
        if self.state(state).is_none() {
            return Err(BlockEditError::UnknownState);
        }
        let position = ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        let section_y =
            i8::try_from(y.div_euclid(16)).map_err(|_| BlockEditError::MissingSection)?;
        let index = x.rem_euclid(16) as usize
            + z.rem_euclid(16) as usize * 16
            + y.rem_euclid(16) as usize * 256;
        let chunk = self
            .chunks
            .get(&position)
            .ok_or(BlockEditError::MissingChunk)?;
        let section = chunk
            .sections
            .get(&section_y)
            .ok_or(BlockEditError::MissingSection)?;
        let blocks = section
            .blocks
            .as_ref()
            .ok_or(BlockEditError::MissingBlockData)?;
        if blocks[index] == state {
            return Ok(false);
        }
        let block_position = BlockPosition { x, y, z };
        let current = self
            .state(blocks[index])
            .ok_or(BlockEditError::UnknownCurrentState)?
            .clone();
        let replacement = self.state(state).expect("state was checked").clone();
        let original = self
            .block_edits
            .get(&block_position)
            .map(|edit| edit.original.clone())
            .unwrap_or(Some(current));
        let chunk = Arc::make_mut(self.chunks.get_mut(&position).expect("chunk was checked"));
        let section = Arc::make_mut(
            chunk
                .sections
                .get_mut(&section_y)
                .expect("section was checked"),
        );
        section.blocks.as_mut().expect("block data was checked")[index] = state;
        self.record_block_edit(block_position, original, replacement);
        Ok(true)
    }

    pub fn biome(&self, x: i32, y: i32, z: i32) -> Option<&str> {
        let (section, local) = self.section_and_local(x, y, z)?;
        let index = local.0 / 4 + (local.2 / 4) * 4 + (local.1 / 4) * 16;
        self.biome_by_id(*section.biomes.as_ref()?.get(index)?)
    }

    pub fn set_biome_world_seed(&mut self, seed: Option<i64>) {
        self.biome_zoom_seed = seed.map(crate::biome_zoom::obfuscate_seed);
    }

    pub fn biome_zoom_seed(&self) -> Option<i64> {
        self.biome_zoom_seed
    }

    /// Block-position lookup; without a saved seed, use the available quart data directly.
    pub fn biome_at_block(&self, x: i32, y: i32, z: i32) -> Option<&str> {
        let Some(seed) = self.biome_zoom_seed else {
            return self.biome(x, y, z);
        };
        let quart = crate::biome_zoom::quart_position(seed, glam::IVec3::new(x, y, z));
        self.biome(
            quart.x.checked_mul(4)?,
            quart.y.checked_mul(4)?,
            quart.z.checked_mul(4)?,
        )
    }

    /// Java clamps the selected quart-Y to the chunk's build range after
    /// biome zoom, including for cameras above or below the dimension.
    pub fn biome_at_block_in_bounds(
        &self,
        x: i32,
        y: i32,
        z: i32,
        min_y: i32,
        max_y: i32,
    ) -> Option<&str> {
        if min_y >= max_y {
            return None;
        }
        let seed = self.biome_zoom_seed?;
        let quart = crate::biome_zoom::quart_position(seed, glam::IVec3::new(x, y, z));
        let quart_y = quart
            .y
            .clamp(min_y.div_euclid(4), (max_y - 1).div_euclid(4));
        self.biome(
            quart.x.checked_mul(4)?,
            quart_y.checked_mul(4)?,
            quart.z.checked_mul(4)?,
        )
    }

    pub fn light(&self, x: i32, y: i32, z: i32, sky: bool) -> Option<u8> {
        let (section, local) = self.section_and_local(x, y, z)?;
        let data = if sky {
            section.sky_light.as_ref()?
        } else {
            match section.block_light.as_ref() {
                Some(data) => data,
                None => {
                    let chunk = self.chunks.get(&BlockPosition { x, y, z }.chunk())?;
                    return chunk.block_light_correct.then_some(0);
                }
            }
        };
        let index = local.0 + local.2 * 16 + local.1 * 256;
        let byte = *data.get(index / 2)?;
        Some(if index.is_multiple_of(2) {
            byte & 0x0f
        } else {
            byte >> 4
        })
    }

    fn section_and_local(
        &self,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<(&Section, (usize, usize, usize))> {
        let chunk = self.chunks.get(&ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        })?;
        let section_y = i8::try_from(y.div_euclid(16)).ok()?;
        let section = chunk.sections.get(&section_y)?;
        Some((
            section,
            (
                x.rem_euclid(16) as usize,
                y.rem_euclid(16) as usize,
                z.rem_euclid(16) as usize,
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_chunk_view_matches_filtered_snapshot_and_preserves_sidecars() {
        let mut world = World::new("minecraft:overworld");
        world.biome_zoom_seed = Some(123);
        world.dimension_type = Some("minecraft:overworld".into());
        world.inline_dimension_type = Some(Arc::from("{\"height\":384}"));
        world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        world.intern_biome("minecraft:plains".into());
        for x in -2..4 {
            let pos = ChunkPos { x, z: 0 };
            world.chunks.insert(
                pos,
                Arc::new(Chunk {
                    position: pos,
                    status: Some("minecraft:full".into()),
                    block_light_correct: false,
                    sections: BTreeMap::new(),
                }),
            );
            world.saved_block_ticks.insert(
                pos,
                vec![SavedBlockTick {
                    block: "minecraft:sand".into(),
                    position: [x * 16, 0, 0],
                    delay: x,
                    priority: 0,
                }],
            );
            world.saved_fluid_ticks.insert(
                pos,
                vec![SavedFluidTick {
                    fluid: "minecraft:water".into(),
                    position: [x * 16, 1, 0],
                    delay: x,
                    priority: 1,
                }],
            );
            world
                .saved_block_entities
                .insert(pos, SavedBlockEntities::Empty);
            world
                .live_block_entities
                .insert(pos, SavedBlockEntities::Unavailable);
            world.remember_saved_chunk_source(pos, [x as u8; 32]);
            assert!(world.remember_saved_chunk_structure_source(
                pos,
                [x as u8; 32],
                SavedChunkStructureSource::Absent,
            ));
        }
        world
            .missing_chunks
            .extend([ChunkPos { x: -3, z: 0 }, ChunkPos { x: 9, z: 0 }]);
        world.record_block_edit(
            BlockPosition { x: 48, y: 0, z: 0 },
            None,
            BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            },
        );

        for positions in [
            BTreeSet::new(),
            BTreeSet::from([ChunkPos { x: -2, z: 0 }, ChunkPos { x: 9, z: 0 }]),
            (-4..10).map(|x| ChunkPos { x, z: 0 }).collect(),
        ] {
            let mut expected = world.clone();
            expected.chunks.retain(|pos, _| positions.contains(pos));
            expected
                .missing_chunks
                .retain(|pos| positions.contains(pos));
            expected
                .saved_block_ticks
                .retain(|pos, _| positions.contains(pos));
            expected
                .saved_fluid_ticks
                .retain(|pos, _| positions.contains(pos));
            expected
                .saved_block_entities
                .retain(|pos, _| positions.contains(pos));
            expected
                .live_block_entities
                .retain(|pos, _| positions.contains(pos));
            let actual = world.selected_chunk_view(&positions);

            assert_eq!(actual.dimension, expected.dimension);
            assert_eq!(actual.biome_zoom_seed, expected.biome_zoom_seed);
            assert_eq!(actual.dimension_type, expected.dimension_type);
            assert_eq!(actual.inline_dimension_type, expected.inline_dimension_type);
            assert!(Arc::ptr_eq(
                &actual.states.entries,
                &expected.states.entries
            ));
            assert!(Arc::ptr_eq(
                &actual.biomes.entries,
                &expected.biomes.entries
            ));
            assert!(Arc::ptr_eq(
                &actual.saved_chunk_sources,
                &expected.saved_chunk_sources
            ));
            assert!(Arc::ptr_eq(&actual.block_edits, &expected.block_edits));
            assert_eq!(actual.missing_chunks, expected.missing_chunks);
            assert_eq!(actual.saved_block_ticks, expected.saved_block_ticks);
            assert_eq!(actual.saved_fluid_ticks, expected.saved_fluid_ticks);
            assert_eq!(actual.saved_block_entities, expected.saved_block_entities);
            assert_eq!(actual.live_block_entities, expected.live_block_entities);
            assert_eq!(actual.chunks.len(), expected.chunks.len());
            for (pos, chunk) in &actual.chunks {
                assert!(Arc::ptr_eq(chunk, &expected.chunks[pos]));
            }
            assert_eq!(
                actual.saved_chunk_source(ChunkPos { x: 3, z: 0 }),
                Some([3; 32])
            );
            assert_eq!(actual.block_edits().count(), 1);
        }
        let pos = ChunkPos { x: -2, z: 0 };
        let mut view = world.selected_chunk_view(&BTreeSet::from([pos]));
        Arc::make_mut(view.chunks.get_mut(&pos).unwrap()).block_light_correct = true;
        assert!(!world.chunks[&pos].block_light_correct);
    }

    #[test]
    fn private_chunk_view_restores_chunks_and_sidecars_without_losing_edits() {
        let pos = ChunkPos { x: 1, z: -1 };
        let mut original = World::new("minecraft:overworld");
        original.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        original.missing_chunks.insert(pos);
        original.remember_saved_chunk_source_with_activation(
            pos,
            [1; 32],
            SavedChunkActivation::Empty,
        );
        let mut augmented = original.clone();
        augmented.missing_chunks.remove(&pos);
        augmented.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: BTreeMap::new(),
            }),
        );
        augmented.remember_saved_chunk_source(pos, [2; 32]);
        augmented
            .saved_block_entities
            .insert(pos, SavedBlockEntities::Empty);
        let mut view = augmented.clone();
        view.restore_chunk_view_from(&original, pos).unwrap();
        assert!(!view.chunks.contains_key(&pos));
        assert!(view.missing_chunks.contains(&pos));
        assert_eq!(view.saved_chunk_source(pos), Some([1; 32]));
        assert_eq!(
            view.saved_chunk_activation(pos),
            Some(&SavedChunkActivation::Empty)
        );
        assert!(!view.saved_block_entities.contains_key(&pos));
        view.restore_chunk_view_from(&augmented, pos).unwrap();
        assert!(Arc::ptr_eq(&view.chunks[&pos], &augmented.chunks[&pos]));
        assert!(!view.missing_chunks.contains(&pos));
        assert_eq!(view.saved_chunk_source(pos), Some([2; 32]));
        assert_eq!(view.saved_block_entities[&pos], SavedBlockEntities::Empty);
        let before = Arc::clone(&view.chunks[&pos]);
        view.record_block_edit(
            BlockPosition { x: 16, y: 0, z: -1 },
            None,
            BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            },
        );
        assert!(view.restore_chunk_view_from(&original, pos).is_none());
        assert!(Arc::ptr_eq(&view.chunks[&pos], &before));
        assert_eq!(view.saved_chunk_source(pos), Some([2; 32]));
    }

    #[test]
    fn world_snapshots_share_registries_until_a_new_value_is_interned() {
        let mut world = World::new("minecraft:overworld");
        let stone = BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        };
        let stone_id = world.intern_state(stone.clone());
        let plains_id = world.intern_biome("minecraft:plains".into());
        let snapshot = world.clone();
        assert!(Arc::ptr_eq(&world.states.entries, &snapshot.states.entries));
        assert!(Arc::ptr_eq(&world.states.lookup, &snapshot.states.lookup));
        assert!(Arc::ptr_eq(&world.biomes.entries, &snapshot.biomes.entries));
        assert!(Arc::ptr_eq(&world.biomes.lookup, &snapshot.biomes.lookup));

        assert_eq!(world.intern_state(stone.clone()), stone_id);
        assert_eq!(world.intern_biome("minecraft:plains".into()), plains_id);
        assert!(Arc::ptr_eq(&world.states.entries, &snapshot.states.entries));
        assert!(Arc::ptr_eq(&world.biomes.entries, &snapshot.biomes.entries));

        let dirt = world.intern_state(BlockState {
            name: "minecraft:dirt".into(),
            properties: BTreeMap::new(),
        });
        let forest = world.intern_biome("minecraft:forest".into());
        assert!(!Arc::ptr_eq(
            &world.states.entries,
            &snapshot.states.entries
        ));
        assert!(!Arc::ptr_eq(&world.states.lookup, &snapshot.states.lookup));
        assert!(!Arc::ptr_eq(
            &world.biomes.entries,
            &snapshot.biomes.entries
        ));
        assert!(!Arc::ptr_eq(&world.biomes.lookup, &snapshot.biomes.lookup));
        assert_eq!(snapshot.state(stone_id), Some(&stone));
        assert_eq!(snapshot.state(dirt), None);
        assert_eq!(snapshot.biome_by_id(plains_id), Some("minecraft:plains"));
        assert_eq!(snapshot.biome_by_id(forest), None);
        assert_eq!(world.state(dirt).unwrap().name, "minecraft:dirt");
        assert_eq!(world.biome_by_id(forest), Some("minecraft:forest"));
    }

    #[test]
    fn state_registry_extension_preserves_existing_ids() {
        let state = |name: &str| BlockState {
            name: name.into(),
            properties: BTreeMap::new(),
        };
        let mut world = World::new("minecraft:overworld");
        world.intern_state(state("minecraft:air"));
        let snapshot = world.clone();
        assert!(world.state_registry_extends(&snapshot));
        world.intern_state(state("minecraft:stone"));
        assert!(world.state_registry_extends(&snapshot));
        assert!(!snapshot.state_registry_extends(&world));

        let mut reordered = World::new("minecraft:overworld");
        reordered.intern_state(state("minecraft:stone"));
        reordered.intern_state(state("minecraft:air"));
        assert!(!reordered.state_registry_extends(&snapshot));
        assert!(!reordered.state_registry_extends(&world));
    }

    #[test]
    fn registry_snapshot_preserves_ids_without_pinning_chunks() {
        let state = |name: &str| BlockState {
            name: name.into(),
            properties: BTreeMap::new(),
        };
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(state("minecraft:air"));
        let plains = world.intern_biome("minecraft:plains".into());
        let position = ChunkPos { x: 1, z: 2 };
        let chunk = Arc::new(Chunk {
            position,
            status: Some("minecraft:full".into()),
            block_light_correct: true,
            sections: BTreeMap::new(),
        });
        let weak = Arc::downgrade(&chunk);
        world.chunks.insert(position, chunk);
        let old = world.registries_snapshot();
        world.chunks.clear();
        assert!(weak.upgrade().is_none());

        let stone = world.intern_state(state("minecraft:stone"));
        let forest = world.intern_biome("minecraft:forest".into());
        let updated = world.registries_snapshot();
        assert!(updated.extends(&old));
        assert!(!old.extends(&updated));
        assert_eq!(old.state(air).unwrap().name, "minecraft:air");
        assert_eq!(old.biome_by_id(plains), Some("minecraft:plains"));
        assert!(old.state(stone).is_none());
        assert!(old.biome_by_id(forest).is_none());
        assert_eq!(updated.state(stone).unwrap().name, "minecraft:stone");
        assert_eq!(updated.biome_by_id(forest), Some("minecraft:forest"));

        let mut reordered = World::new("minecraft:overworld");
        reordered.intern_state(state("minecraft:air"));
        reordered.intern_biome("minecraft:forest".into());
        assert!(!reordered.registries_snapshot().extends(&old));

        let mut replay = World::new("minecraft:overworld");
        replay.intern_state(state("minecraft:air"));
        replay.intern_biome("minecraft:plains".into());
        assert!(replay.adopt_registries_snapshot(&updated));
        assert_eq!(replay.intern_state(state("minecraft:stone")), stone);
        assert_eq!(replay.intern_biome("minecraft:forest".into()), forest);
        assert!(!replay.adopt_registries_snapshot(&reordered.registries_snapshot()));
        assert_eq!(replay.state(stone).unwrap().name, "minecraft:stone");
        assert_eq!(replay.biome_by_id(forest), Some("minecraft:forest"));
    }

    #[test]
    fn chunk_fingerprint_compares_terrain_across_registry_orders() {
        let pos = ChunkPos { x: -2, z: 4 };
        let state = |name: &str| BlockState {
            name: name.into(),
            properties: BTreeMap::new(),
        };
        let mut original = World::new("minecraft:overworld");
        let air = original.intern_state(state("minecraft:air"));
        let stone = original.intern_state(state("minecraft:stone"));
        let forest = original.intern_biome("minecraft:forest".into());
        let desert = original.intern_biome("minecraft:desert".into());
        let mut source = World::new("minecraft:overworld");
        let source_stone = source.intern_state(state("minecraft:stone"));
        let source_air = source.intern_state(state("minecraft:air"));
        let source_desert = source.intern_biome("minecraft:desert".into());
        let source_forest = source.intern_biome("minecraft:forest".into());
        let section = |a, b, f, d| {
            let mut blocks = Box::new([a; BLOCK_COUNT]);
            blocks[42] = b;
            let mut biomes = Box::new([f; BIOME_COUNT]);
            biomes[7] = d;
            Arc::new(Section {
                blocks: Some(blocks),
                biomes: Some(biomes),
                block_light: Some(Box::new([1; LIGHT_BYTES])),
                sky_light: None,
            })
        };
        let chunk = |section| {
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: BTreeMap::from([(-1, section)]),
            })
        };
        original
            .chunks
            .insert(pos, chunk(section(air, stone, forest, desert)));
        source.chunks.insert(
            pos,
            chunk(section(
                source_air,
                source_stone,
                source_forest,
                source_desert,
            )),
        );
        let expected = original.chunk_fingerprint(&original, pos).unwrap();
        assert_eq!(original.chunk_fingerprint(&source, pos), Some(expected));
        for kind in ["block", "biome", "light", "status", "light_flag", "missing"] {
            let mut changed = source.clone();
            let chunk = Arc::make_mut(changed.chunks.get_mut(&pos).unwrap());
            let section = Arc::make_mut(chunk.sections.get_mut(&-1).unwrap());
            match kind {
                "block" => section.blocks.as_mut().unwrap()[42] = source_air,
                "biome" => section.biomes.as_mut().unwrap()[7] = source_forest,
                "light" => section.block_light.as_mut().unwrap()[0] = 2,
                "status" => chunk.status = None,
                "light_flag" => chunk.block_light_correct = false,
                "missing" => section.blocks = None,
                _ => unreachable!(),
            }
            assert_ne!(
                original.chunk_fingerprint(&changed, pos),
                Some(expected),
                "{kind}"
            );
        }
        source.dimension = "minecraft:the_nether".into();
        assert!(original.chunk_fingerprint(&source, pos).is_none());
    }

    #[test]
    fn block_biomes_use_the_saved_seed_while_noise_biomes_remain_direct() {
        let mut world = World::new("minecraft:overworld");
        let ids: Vec<_> = (0..64)
            .map(|i| world.intern_biome(format!("example:biome_{i}")))
            .collect();
        let pos = ChunkPos { x: 0, z: 0 };
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: None,
                        biomes: Some(Box::new(std::array::from_fn(|i| ids[i]))),
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let seed = 12345;
        let mut changed = 0;
        for x in 3..12 {
            for y in 3..12 {
                for z in 3..12 {
                    assert_eq!(world.biome_at_block(x, y, z), world.biome(x, y, z));
                }
            }
        }
        world.set_biome_world_seed(Some(seed));
        let snapshot = world.clone();
        for x in 3..12 {
            for y in 3..12 {
                for z in 3..12 {
                    let quart = crate::biome_zoom::quart_position(
                        crate::biome_zoom::obfuscate_seed(seed),
                        glam::IVec3::new(x, y, z),
                    );
                    let expected =
                        format!("example:biome_{}", quart.x + quart.z * 4 + quart.y * 16);
                    assert_eq!(world.biome_at_block(x, y, z), Some(expected.as_str()));
                    assert_eq!(snapshot.biome_at_block(x, y, z), Some(expected.as_str()));
                    changed += usize::from(world.biome_at_block(x, y, z) != world.biome(x, y, z));
                }
            }
        }
        assert!(changed > 0);
        for y in [-100, -1, 0, 15, 16, 100] {
            let quart = crate::biome_zoom::quart_position(
                crate::biome_zoom::obfuscate_seed(seed),
                glam::IVec3::new(8, y, 8),
            );
            let expected = world.biome(quart.x * 4, quart.y.clamp(0, 3) * 4, quart.z * 4);
            assert_eq!(world.biome_at_block_in_bounds(8, y, 8, 0, 16), expected);
        }
    }

    #[test]
    fn registry_deduplicates_complete_states_without_losing_properties() {
        let mut world = World::default();
        let state = BlockState {
            name: "example:block".into(),
            properties: BTreeMap::from([("facing".into(), "north".into())]),
        };
        let first = world.intern_state(state.clone());
        assert_eq!(world.intern_state(state.clone()), first);
        let other = world.intern_state(BlockState {
            name: state.name.clone(),
            properties: BTreeMap::from([("facing".into(), "south".into())]),
        });
        assert_ne!(other, first);
        assert_eq!(world.state(first), Some(&state));
        assert_eq!(world.state_count(), 2);
    }

    #[test]
    fn imported_chunks_remap_registries_without_replacing_existing_data() {
        let mut source = World::new("minecraft:overworld");
        let stone = source.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let air = source.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let forest = source.intern_biome("minecraft:forest".into());
        let pos = ChunkPos { x: -2, z: 4 };
        source
            .saved_block_entities
            .insert(pos, SavedBlockEntities::Encoded(Arc::from([1u8, 2, 3])));
        source.saved_block_ticks.insert(
            pos,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: [-31, 4, 65],
                delay: 2,
                priority: -1,
            }],
        );
        let mut blocks = Box::new([stone; BLOCK_COUNT]);
        blocks[3] = air;
        source.chunks.insert(
            pos,
            Arc::new(Chunk {
                block_light_correct: true,
                position: pos,
                status: Some("minecraft:full".into()),
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: Some(Box::new([forest; BIOME_COUNT])),
                        block_light: Some(Box::new([0x34; LIGHT_BYTES])),
                        sky_light: None,
                    }),
                )]),
            }),
        );
        source.remember_saved_chunk_source_with_activation(
            pos,
            [7; 32],
            SavedChunkActivation::Encoded(Arc::from([7u8, 8, 9])),
        );
        let structure_data = SavedChunkStructureSource::Encoded(Arc::from([10u8, 11, 12]));
        assert!(!source.remember_saved_chunk_structure_source(
            pos,
            [8; 32],
            structure_data.clone()
        ));
        assert_eq!(source.saved_chunk_structure_source(pos), None);
        assert!(source.remember_saved_chunk_structure_source(pos, [7; 32], structure_data));
        let mut dest = World::new("minecraft:overworld");
        let dest_air = dest.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        dest.intern_biome("minecraft:plains".into());
        dest.missing_chunks.insert(pos);
        assert!(dest.import_chunk(&source, pos).unwrap());
        assert_eq!(dest.saved_chunk_source(pos), Some([7; 32]));
        assert_eq!(
            dest.saved_chunk_activation(pos),
            source.saved_chunk_activation(pos)
        );
        let (
            Some(SavedChunkActivation::Encoded(source_payload)),
            Some(SavedChunkActivation::Encoded(dest_payload)),
        ) = (
            source.saved_chunk_activation(pos),
            dest.saved_chunk_activation(pos),
        )
        else {
            panic!("saved preparation payload missing");
        };
        assert!(Arc::ptr_eq(source_payload, dest_payload));
        let (
            Some(SavedChunkStructureSource::Encoded(source_structures)),
            Some(SavedChunkStructureSource::Encoded(dest_structures)),
        ) = (
            source.saved_chunk_structure_source(pos),
            dest.saved_chunk_structure_source(pos),
        )
        else {
            panic!("saved structure source missing");
        };
        assert!(Arc::ptr_eq(source_structures, dest_structures));
        assert!(dest.chunks[&pos].block_light_correct);
        assert_eq!(
            dest.saved_block_entities.get(&pos),
            source.saved_block_entities.get(&pos)
        );
        assert_eq!(
            dest.saved_block_ticks.get(&pos),
            source.saved_block_ticks.get(&pos)
        );
        assert_eq!(
            dest.block_id(-32, 0, 64)
                .and_then(|id| dest.state(id))
                .unwrap()
                .name,
            "minecraft:stone"
        );
        assert_eq!(dest.block_id(-29, 0, 64), Some(dest_air));
        assert_eq!(dest.biome(-32, 0, 64), Some("minecraft:forest"));
        assert_eq!(dest.light(-32, 0, 64, false), Some(4));
        assert!(!dest.missing_chunks.contains(&pos));
        assert!(dest.set_block_id(-32, 0, 64, dest_air).unwrap());
        assert!(!dest.import_chunk(&source, pos).unwrap());
        assert_eq!(dest.block_id(-32, 0, 64), Some(dest_air));

        let mut bad = source.clone();
        let bad_pos = ChunkPos { x: 9, z: 9 };
        let mut invalid = (**bad.chunks.get(&pos).unwrap()).clone();
        invalid.position = bad_pos;
        Arc::make_mut(invalid.sections.get_mut(&0).unwrap())
            .blocks
            .as_mut()
            .unwrap()[0] = BlockStateId(u32::MAX);
        bad.chunks.insert(bad_pos, Arc::new(invalid));
        let state_count = dest.state_count();
        let biome_count = dest.biome_count();
        assert_eq!(
            dest.import_chunk(&bad, bad_pos),
            Err(ChunkImportError::UnknownBlockState)
        );
        assert_eq!(dest.state_count(), state_count);
        assert_eq!(dest.biome_count(), biome_count);
        assert!(!dest.chunks.contains_key(&bad_pos));

        dest.chunks.remove(&pos);
        let mut changed_source = source.clone();
        changed_source.remember_saved_chunk_source(pos, [8; 32]);
        assert_eq!(changed_source.saved_chunk_structure_source(pos), None);
        assert!(source.saved_chunk_structure_source(pos).is_some());
        assert_eq!(
            dest.import_chunk(&changed_source, pos),
            Err(ChunkImportError::StaleChunkSource)
        );
        assert_eq!(dest.saved_chunk_source(pos), Some([7; 32]));
        assert_eq!(
            dest.saved_chunk_activation(pos),
            source.saved_chunk_activation(pos)
        );
        assert_eq!(
            dest.saved_chunk_structure_source(pos),
            source.saved_chunk_structure_source(pos)
        );
        dest.saved_fluid_ticks.insert(
            pos,
            vec![SavedFluidTick {
                fluid: "minecraft:water".into(),
                position: [-31, 4, 65],
                delay: 3,
                priority: 0,
            }],
        );
        let mut fresh = source.clone();
        fresh.saved_block_ticks.remove(&pos);
        assert!(dest.import_chunk(&fresh, pos).unwrap());
        assert_eq!(dest.block_id(-32, 0, 64), Some(dest_air));
        assert_eq!(dest.block_edits_in_chunk(pos).count(), 1);
        assert!(!dest.saved_block_ticks.contains_key(&pos));
        assert!(!dest.saved_fluid_ticks.contains_key(&pos));

        dest.chunks.remove(&pos);
        let mut stale = source.clone();
        let dirt = stale.intern_state(BlockState {
            name: "minecraft:dirt".into(),
            properties: BTreeMap::new(),
        });
        let mut stale_chunk = (**stale.chunks.get(&pos).unwrap()).clone();
        Arc::make_mut(stale_chunk.sections.get_mut(&0).unwrap())
            .blocks
            .as_mut()
            .unwrap()[0] = dirt;
        stale.chunks.insert(pos, Arc::new(stale_chunk));
        let state_count = dest.state_count();
        assert_eq!(
            dest.import_chunk(&stale, pos),
            Err(ChunkImportError::StaleBlockEdit)
        );
        assert_eq!(dest.state_count(), state_count);
        assert!(!dest.chunks.contains_key(&pos));
        assert!(dest.import_chunk(&fresh, pos).unwrap());
        assert_eq!(dest.block_id(-32, 0, 64), Some(dest_air));
    }

    #[test]
    fn imported_sections_share_only_when_ids_match_and_edits_remain_isolated() {
        let block = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let mut source = World::new("minecraft:overworld");
        let air = source.intern_state(block("air"));
        let stone = source.intern_state(block("stone"));
        source.intern_state(block("dirt"));
        let plains = source.intern_biome("minecraft:plains".into());
        let forest = source.intern_biome("minecraft:forest".into());
        let section = |state, biome| {
            Arc::new(Section {
                blocks: Some(Box::new([state; BLOCK_COUNT])),
                biomes: Some(Box::new([biome; BIOME_COUNT])),
                block_light: Some(Box::new([0x21; LIGHT_BYTES])),
                sky_light: Some(Box::new([0xff; LIGHT_BYTES])),
            })
        };
        let pos = ChunkPos { x: -1, z: 0 };
        source.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: BTreeMap::from([
                    (0, section(air, plains)),
                    (1, section(stone, forest)),
                    (2, section(air, forest)),
                ]),
            }),
        );

        // Only the first section's IDs retain their original meanings.
        let mut partial = World::new("minecraft:overworld");
        partial.intern_state(block("air"));
        partial.intern_state(block("dirt"));
        partial.intern_biome("minecraft:plains".into());
        partial.intern_biome("minecraft:desert".into());
        assert!(partial.import_chunk(&source, pos).unwrap());
        assert!(Arc::ptr_eq(
            &source.chunks[&pos].sections[&0],
            &partial.chunks[&pos].sections[&0]
        ));
        assert!(!Arc::ptr_eq(
            &source.chunks[&pos].sections[&1],
            &partial.chunks[&pos].sections[&1]
        ));
        assert!(!Arc::ptr_eq(
            &source.chunks[&pos].sections[&2],
            &partial.chunks[&pos].sections[&2]
        ));
        assert_eq!(partial.block(-16, 16, 0), source.block(-16, 16, 0));
        assert_eq!(partial.biome(-16, 16, 0), source.biome(-16, 16, 0));
        assert_eq!(partial.block(-16, 32, 0), source.block(-16, 32, 0));
        assert_eq!(partial.biome(-16, 32, 0), source.biome(-16, 32, 0));
        assert_eq!(partial.light(-16, 16, 0, false), Some(1));

        // Replayed edits detach only their own section, leaving the source and
        // all other imported sections shared and unchanged.
        let mut edited = World::new("minecraft:overworld");
        edited.intern_state(block("air"));
        edited.intern_state(block("stone"));
        edited.intern_state(block("dirt"));
        edited.intern_biome("minecraft:plains".into());
        edited.intern_biome("minecraft:forest".into());
        edited.record_block_edit(
            BlockPosition { x: -16, y: 0, z: 0 },
            Some(block("air")),
            block("dirt"),
        );
        assert!(edited.import_chunk(&source, pos).unwrap());
        assert!(!Arc::ptr_eq(
            &source.chunks[&pos].sections[&0],
            &edited.chunks[&pos].sections[&0]
        ));
        assert!(Arc::ptr_eq(
            &source.chunks[&pos].sections[&1],
            &edited.chunks[&pos].sections[&1]
        ));
        assert_eq!(edited.block(-16, 0, 0).unwrap().name, "minecraft:dirt");
        assert_eq!(source.block(-16, 0, 0).unwrap().name, "minecraft:air");

        let mut invalid = source.clone();
        let chunk = Arc::make_mut(invalid.chunks.get_mut(&pos).unwrap());
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
            .biomes
            .as_mut()
            .unwrap()[0] = BiomeId(u32::MAX);
        let mut target = World::new("minecraft:overworld");
        assert_eq!(
            target.import_chunk(&invalid, pos),
            Err(ChunkImportError::UnknownBiome)
        );
        assert_eq!(target.state_count(), 0);
        assert_eq!(target.biome_count(), 0);
        assert!(target.chunks.is_empty());
    }

    #[test]
    fn imported_prefix_registries_preserve_ids_sidecars_and_snapshots() {
        let block = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let mut source = World::new("minecraft:overworld");
        let air = source.intern_state(block("air"));
        let stone = source.intern_state(block("stone"));
        let dirt = source.intern_state(block("dirt"));
        let plains = source.intern_biome("minecraft:plains".into());
        let forest = source.intern_biome("minecraft:forest".into());
        let pos = ChunkPos { x: -1, z: 2 };
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        blocks[1] = stone;
        blocks[2] = dirt;
        let mut biomes = Box::new([plains; BIOME_COUNT]);
        biomes[1] = forest;
        source.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:full".into()),
                block_light_correct: true,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: Some(biomes),
                        block_light: Some(Box::new([0x21; LIGHT_BYTES])),
                        sky_light: None,
                    }),
                )]),
            }),
        );
        source.saved_block_ticks.insert(
            pos,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: [-16, 0, 32],
                delay: 3,
                priority: -1,
            }],
        );
        source
            .saved_block_entities
            .insert(pos, SavedBlockEntities::Encoded(Arc::from([1u8, 2, 3])));
        source.remember_saved_chunk_source_with_activation(
            pos,
            [9; 32],
            SavedChunkActivation::Encoded(Arc::from([4u8, 5, 6])),
        );

        let mut shorter = World::new("minecraft:overworld");
        shorter.intern_state(block("air"));
        shorter.intern_biome("minecraft:plains".into());
        let before = shorter.registries_snapshot();
        assert!(shorter.import_chunk(&source, pos).unwrap());
        assert_eq!(before.states.entries.len(), 1);
        assert_eq!(before.biomes.entries.len(), 1);
        assert!(Arc::ptr_eq(&shorter.states.entries, &source.states.entries));
        assert!(Arc::ptr_eq(&shorter.biomes.entries, &source.biomes.entries));
        assert!(Arc::ptr_eq(
            &shorter.chunks[&pos].sections[&0],
            &source.chunks[&pos].sections[&0]
        ));
        assert_eq!(shorter.block(-15, 0, 32), Some(&block("stone")));
        assert_eq!(shorter.biome(-12, 0, 32), Some("minecraft:forest"));
        assert_eq!(shorter.light(-16, 0, 32, false), Some(1));
        assert_eq!(shorter.saved_block_ticks, source.saved_block_ticks);
        assert_eq!(shorter.saved_block_entities, source.saved_block_entities);
        assert_eq!(shorter.saved_chunk_source(pos), Some([9; 32]));
        assert_eq!(
            shorter.saved_chunk_activation(pos),
            source.saved_chunk_activation(pos)
        );

        shorter.intern_state(block("glass"));
        shorter.intern_biome("minecraft:desert".into());
        assert_eq!(source.state_count(), 3);
        assert_eq!(source.biome_count(), 2);
        let longer_states = Arc::clone(&shorter.states.entries);
        let longer_biomes = Arc::clone(&shorter.biomes.entries);
        shorter.chunks.remove(&pos);
        assert!(shorter.import_chunk(&source, pos).unwrap());
        assert!(Arc::ptr_eq(&shorter.states.entries, &longer_states));
        assert!(Arc::ptr_eq(&shorter.biomes.entries, &longer_biomes));
        assert_eq!(shorter.state_count(), 4);
        assert_eq!(shorter.biome_count(), 3);

        let mut overlay = World::new("minecraft:overworld");
        overlay.intern_state(block("air"));
        overlay.intern_biome("minecraft:plains".into());
        overlay.record_block_edit(
            BlockPosition {
                x: -16,
                y: 0,
                z: 32,
            },
            Some(block("air")),
            block("dirt"),
        );
        assert!(overlay.import_chunk(&source, pos).unwrap());
        assert_eq!(overlay.block(-16, 0, 32), Some(&block("dirt")));
        assert_eq!(source.block(-16, 0, 32), Some(&block("air")));
        assert!(!Arc::ptr_eq(
            &overlay.chunks[&pos].sections[&0],
            &source.chunks[&pos].sections[&0]
        ));

        let mut mixed = World::new("minecraft:overworld");
        mixed.intern_state(block("air"));
        mixed.intern_biome("minecraft:forest".into());
        mixed.intern_biome("minecraft:plains".into());
        assert!(mixed.import_chunk(&source, pos).unwrap());
        assert!(Arc::ptr_eq(&mixed.states.entries, &source.states.entries));
        assert_eq!(mixed.biome(-16, 0, 32), Some("minecraft:plains"));
        assert_eq!(mixed.biome(-12, 0, 32), Some("minecraft:forest"));
        assert_eq!(mixed.block(-15, 0, 32), Some(&block("stone")));
        assert!(!Arc::ptr_eq(
            &mixed.chunks[&pos].sections[&0],
            &source.chunks[&pos].sections[&0]
        ));

        let mut invalid = source.clone();
        let chunk = Arc::make_mut(invalid.chunks.get_mut(&pos).unwrap());
        Arc::make_mut(chunk.sections.get_mut(&0).unwrap())
            .biomes
            .as_mut()
            .unwrap()[0] = BiomeId(u32::MAX);
        let mut untouched = World::new("minecraft:overworld");
        untouched.intern_state(block("air"));
        untouched.intern_biome("minecraft:plains".into());
        let original = untouched.registries_snapshot();
        assert_eq!(
            untouched.import_chunk(&invalid, pos),
            Err(ChunkImportError::UnknownBiome)
        );
        assert!(Arc::ptr_eq(
            &untouched.states.entries,
            &original.states.entries
        ));
        assert!(Arc::ptr_eq(
            &untouched.biomes.entries,
            &original.biomes.entries
        ));
        assert!(untouched.chunks.is_empty());
    }

    #[test]
    fn imported_registry_orders_match_sequential_interning() {
        fn visit(prefix: &mut Vec<usize>, used: &mut [bool; 3], orders: &mut Vec<Vec<usize>>) {
            orders.push(prefix.clone());
            for value in 0..used.len() {
                if !used[value] {
                    used[value] = true;
                    prefix.push(value);
                    visit(prefix, used, orders);
                    prefix.pop();
                    used[value] = false;
                }
            }
        }
        let mut orders = Vec::new();
        visit(&mut Vec::new(), &mut [false; 3], &mut orders);
        let block = |index| BlockState {
            name: format!("minecraft:test_block_{index}"),
            properties: BTreeMap::from([("variant".into(), format!("{index}"))]),
        };
        let biome = |index| format!("minecraft:test_biome_{index}");
        let pos = ChunkPos { x: 0, z: 0 };

        for (i, source_order) in orders.iter().enumerate() {
            for (j, target_order) in orders.iter().enumerate() {
                let source_biomes = &orders[(i + j) % orders.len()];
                let target_biomes = &orders[(i * 5 + j * 7) % orders.len()];
                let mut source = World::new("minecraft:overworld");
                for &index in source_order {
                    source.intern_state(block(index));
                }
                for &index in source_biomes {
                    source.intern_biome(biome(index));
                }
                let blocks = (!source_order.is_empty()).then(|| {
                    Box::new(std::array::from_fn(|index| {
                        BlockStateId((index % source_order.len()) as u32)
                    }))
                });
                let biomes = (!source_biomes.is_empty()).then(|| {
                    Box::new(std::array::from_fn(|index| {
                        BiomeId((index % source_biomes.len()) as u32)
                    }))
                });
                source.chunks.insert(
                    pos,
                    Arc::new(Chunk {
                        position: pos,
                        status: Some("minecraft:full".into()),
                        block_light_correct: true,
                        sections: BTreeMap::from([(
                            0,
                            Arc::new(Section {
                                blocks,
                                biomes,
                                block_light: Some(Box::new([0x21; LIGHT_BYTES])),
                                sky_light: Some(Box::new([0xfe; LIGHT_BYTES])),
                            }),
                        )]),
                    }),
                );
                let mut target = World::new("minecraft:overworld");
                for &index in target_order {
                    target.intern_state(block(index));
                }
                for &index in target_biomes {
                    target.intern_biome(biome(index));
                }
                let mut reference = target.clone();
                let state_map: Vec<_> = source
                    .states()
                    .map(|(_, state)| reference.intern_state(state.clone()))
                    .collect();
                let biome_map: Vec<_> = source
                    .biomes()
                    .map(|value| reference.intern_biome(value.to_owned()))
                    .collect();
                assert!(target.import_chunk(&source, pos).unwrap());
                assert_eq!(target.states.entries, reference.states.entries);
                assert_eq!(target.biomes.entries, reference.biomes.entries);
                let original = &source.chunks[&pos].sections[&0];
                let imported = &target.chunks[&pos].sections[&0];
                match (&original.blocks, &imported.blocks) {
                    (Some(original), Some(imported)) => {
                        for (before, after) in original.iter().zip(imported.iter()) {
                            assert_eq!(*after, state_map[before.0 as usize]);
                        }
                    }
                    (None, None) => {}
                    _ => panic!("block data presence changed"),
                }
                match (&original.biomes, &imported.biomes) {
                    (Some(original), Some(imported)) => {
                        for (before, after) in original.iter().zip(imported.iter()) {
                            assert_eq!(*after, biome_map[before.0 as usize]);
                        }
                    }
                    (None, None) => {}
                    _ => panic!("biome data presence changed"),
                }
                assert_eq!(original.block_light, imported.block_light);
                assert_eq!(original.sky_light, imported.sky_light);
            }
        }
    }

    #[test]
    fn editing_loaded_blocks_shares_unchanged_snapshot_chunks_and_sections() {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let section = || {
            Arc::new(Section {
                blocks: Some(Box::new([air; BLOCK_COUNT])),
                biomes: None,
                block_light: None,
                sky_light: None,
            })
        };
        let pos = ChunkPos { x: -1, z: 0 };
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                block_light_correct: false,
                position: pos,
                status: None,
                sections: BTreeMap::from([(-1, section()), (0, section())]),
            }),
        );
        let neighbor = ChunkPos { x: 0, z: 0 };
        world.chunks.insert(
            neighbor,
            Arc::new(Chunk {
                block_light_correct: false,
                position: neighbor,
                status: None,
                sections: BTreeMap::from([(0, section())]),
            }),
        );
        let previous = world.clone();
        assert!(world.set_block_id(-1, -1, 0, stone).unwrap());
        assert!(!world.set_block_id(-1, -1, 0, stone).unwrap());
        assert_eq!(previous.block_id(-1, -1, 0), Some(air));
        assert_eq!(world.block_id(-1, -1, 0), Some(stone));
        assert!(!Arc::ptr_eq(&world.chunks[&pos], &previous.chunks[&pos]));
        assert!(!Arc::ptr_eq(
            &world.chunks[&pos].sections[&-1],
            &previous.chunks[&pos].sections[&-1]
        ));
        assert!(Arc::ptr_eq(
            &world.chunks[&pos].sections[&0],
            &previous.chunks[&pos].sections[&0]
        ));
        assert!(Arc::ptr_eq(
            &world.chunks[&neighbor],
            &previous.chunks[&neighbor]
        ));
        let edit = world.block_edits().next().unwrap();
        assert_eq!(edit.position, BlockPosition { x: -1, y: -1, z: 0 });
        assert_eq!(edit.original, Some(world.state(air).unwrap().clone()));
        assert_eq!(edit.replacement, *world.state(stone).unwrap());
        assert_eq!(world.dirty_chunk_positions(), BTreeSet::from([pos]));
        let edits = world.block_edits_snapshot();
        assert!(Arc::ptr_eq(&edits, &world.block_edits_snapshot()));
        let edited_snapshot = world.clone();
        assert!(world.set_block_id(-1, -1, 0, air).unwrap());
        assert_eq!(world.block_id(-1, -1, 0), Some(air));
        assert_eq!(world.block_edits().count(), 0);
        assert_eq!(edits.len(), 1);
        assert!(!Arc::ptr_eq(&edits, &world.block_edits_snapshot()));
        assert_eq!(edited_snapshot.block_edits().count(), 1);
        assert_eq!(
            edited_snapshot.block_edits().next().unwrap().replacement,
            *edited_snapshot.state(stone).unwrap()
        );
        assert_eq!(
            world.set_block_id(16, 0, 0, stone),
            Err(BlockEditError::MissingChunk)
        );
        assert_eq!(
            world.set_block_id(0, 100, 0, stone),
            Err(BlockEditError::MissingSection)
        );
        assert_eq!(
            world.set_block_id(0, 0, 0, BlockStateId(u32::MAX)),
            Err(BlockEditError::UnknownState)
        );
    }
}
