//! Read-only access to complete 26.3 chunk documents and their decoded sections.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    anvil::{self, LevelInfo, RegionReader},
    nbt::{self, JavaString, NamedTag, Tag},
    palette::{self, BlockState, ChunkSection},
};

pub const TARGET_DATA_VERSION: i32 = 5023;
const REGION_SIDE: i32 = 32;
const MAX_AREA_RADIUS: u32 = 32;
const MAX_OPEN_REGIONS: usize = 32;

/// The shared 26.3 weather data saved in `data/minecraft/weather.dat`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SavedWeather {
    pub clear_weather_time: i32,
    pub rain_time: i32,
    pub thunder_time: i32,
    pub raining: bool,
    pub thundering: bool,
}

/// A 26.3 world clock. Ticks advance in single precision like the Java server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedClock {
    pub total_ticks: i64,
    pub partial_tick: f32,
    pub rate: f32,
    pub paused: bool,
}

impl Default for SavedClock {
    fn default() -> Self {
        Self {
            total_ticks: 0,
            partial_tick: 0.0,
            rate: 1.0,
            paused: false,
        }
    }
}

impl SavedClock {
    pub fn tick(&mut self, advance_time: bool) {
        if !advance_time || self.paused {
            return;
        }
        self.partial_tick += self.rate;
        // Mth.floor(float) first converts to int and then corrects negative fractions.
        let truncated = self.partial_tick as i32;
        let whole = if self.partial_tick < truncated as f32 {
            truncated.wrapping_sub(1)
        } else {
            truncated
        };
        self.partial_tick -= whole as f32;
        self.total_ticks = self.total_ticks.wrapping_add(i64::from(whole));
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DimensionId {
    pub namespace: String,
    pub path: String,
}

impl DimensionId {
    pub fn parse(id: &str) -> Result<Self> {
        let (namespace, path) = id.split_once(':').unwrap_or(("minecraft", id));
        ensure!(
            !namespace.is_empty()
                && namespace
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b)),
            "invalid dimension namespace"
        );
        ensure!(
            !path.is_empty()
                && path
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_./-".contains(&b)),
            "invalid dimension path"
        );
        ensure!(
            path.split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".."),
            "invalid dimension path component"
        );
        Ok(Self {
            namespace: namespace.to_owned(),
            path: path.to_owned(),
        })
    }

    pub(crate) fn region_dir(&self, world: &Path) -> PathBuf {
        world
            .join("dimensions")
            .join(&self.namespace)
            .join(&self.path)
            .join("region")
    }

    pub(crate) fn entity_region_dir(&self, world: &Path) -> PathBuf {
        world
            .join("dimensions")
            .join(&self.namespace)
            .join(&self.path)
            .join("entities")
    }

    pub(crate) fn poi_region_dir(&self, world: &Path) -> PathBuf {
        world
            .join("dimensions")
            .join(&self.namespace)
            .join(&self.path)
            .join("poi")
    }
}

/// The 26.3 `LevelData.RespawnData` value stored in `level.dat` and player data.
#[derive(Clone, Debug, PartialEq)]
pub struct RespawnData {
    pub dimension: DimensionId,
    pub position: [i32; 3],
    pub yaw: f32,
    pub pitch: f32,
}

impl Default for RespawnData {
    fn default() -> Self {
        Self {
            dimension: DimensionId {
                namespace: "minecraft".into(),
                path: "overworld".into(),
            },
            position: [0, 0, 0],
            yaw: 0.0,
            pitch: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerRespawnConfig {
    pub data: RespawnData,
    pub forced: bool,
}

/// A dimension's type stored in 26.3's world-generation saved data. Inline
/// definitions are retained as NBT until their full codec is supported.
#[derive(Clone, Debug, PartialEq)]
pub enum SavedDimensionType {
    Named(DimensionId),
    Inline(Tag),
}

/// Decode dimension/type mappings from a 26.3 world-generation document.
/// Active data-pack dimension definitions must still be applied by the caller.
pub fn parse_saved_dimension_types(
    document: &NamedTag,
) -> Result<BTreeMap<DimensionId, SavedDimensionType>> {
    let dimensions = document
        .value
        .get("data")
        .and_then(|data| data.get("dimensions"))
        .context("world generation data is missing dimensions")?;
    let Tag::Compound(entries) = dimensions else {
        bail!("world generation dimensions must be a compound");
    };
    let mut result = BTreeMap::new();
    for (name, stem) in entries {
        let id = String::from_utf16(&name.0).context("invalid dimension identifier")?;
        let id = DimensionId::parse(&id)?;
        ensure!(
            matches!(stem, Tag::Compound(_)),
            "dimension definition must be a compound"
        );
        ensure!(
            matches!(stem.get("generator"), Some(Tag::Compound(_))),
            "dimension generator is missing or invalid"
        );
        let dimension_type = match stem.get("type") {
            Some(Tag::String(name)) => {
                let name =
                    String::from_utf16(&name.0).context("invalid dimension type identifier")?;
                SavedDimensionType::Named(DimensionId::parse(&name)?)
            }
            Some(value @ Tag::Compound(_)) => SavedDimensionType::Inline(value.clone()),
            _ => bail!("dimension type is missing or invalid"),
        };
        ensure!(
            result.insert(id, dimension_type).is_none(),
            "duplicate dimension identifier"
        );
    }
    Ok(result)
}

/// The per-dimension world border saved by Java 26.3. Lerp time is measured
/// in server ticks and starts from `size` when the dimension is loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedWorldBorder {
    pub center_x: f64,
    pub center_z: f64,
    pub damage_per_block: f64,
    pub safe_zone: f64,
    pub warning_blocks: i32,
    pub warning_time: i32,
    pub size: f64,
    pub lerp_time: i64,
    pub lerp_target: f64,
}

impl Default for SavedWorldBorder {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_z: 0.0,
            damage_per_block: 0.2,
            safe_zone: 5.0,
            warning_blocks: 5,
            warning_time: 300,
            size: 59_999_968.0,
            lerp_time: 0,
            lerp_target: 0.0,
        }
    }
}

fn read_respawn_data(tag: &Tag) -> Result<RespawnData> {
    ensure!(
        matches!(tag, Tag::Compound(_)),
        "respawn data must be a compound"
    );
    let Some(Tag::String(dimension)) = tag.get("dimension") else {
        bail!("respawn dimension must be a string");
    };
    let dimension = String::from_utf16(&dimension.0).context("invalid respawn dimension")?;
    let coordinates = match tag.get("pos") {
        Some(Tag::IntArray(values)) => values.clone(),
        Some(Tag::ByteArray(values)) => values.iter().map(|v| i32::from(*v as i8)).collect(),
        Some(Tag::LongArray(values)) => values.iter().map(|v| *v as i32).collect(),
        Some(Tag::List { values, .. }) => values
            .iter()
            .map(|value| {
                value
                    .as_java_int()
                    .context("respawn position must contain numbers")
            })
            .collect::<Result<Vec<_>>>()?,
        _ => bail!("respawn position must be an integer sequence"),
    };
    let position: [i32; 3] = coordinates
        .try_into()
        .map_err(|_| anyhow::anyhow!("respawn position must contain three numbers"))?;
    let angle = |key: &str, min: f32, max: f32| -> Result<f32> {
        let value = match tag.get(key) {
            Some(Tag::Byte(value)) => *value as f32,
            Some(Tag::Short(value)) => *value as f32,
            Some(Tag::Int(value)) => *value as f32,
            Some(Tag::Long(value)) => *value as f32,
            Some(Tag::Float(value)) => *value,
            Some(Tag::Double(value)) => *value as f32,
            _ => bail!("respawn {key} must be a number"),
        };
        ensure!(
            value.is_finite() && (min..=max).contains(&value),
            "respawn {key} is out of range"
        );
        Ok(value)
    };
    Ok(RespawnData {
        dimension: DimensionId::parse(&dimension)?,
        position,
        yaw: angle("yaw", -180.0, 180.0)?,
        pitch: angle("pitch", -90.0, 90.0)?,
    })
}

/// Decode the player's optional respawn configuration without changing the player document.
pub fn read_player_respawn(player: &NamedTag) -> Result<Option<PlayerRespawnConfig>> {
    let Some(tag) = player.value.get("respawn") else {
        return Ok(None);
    };
    let data = read_respawn_data(tag)?;
    let forced = match tag.get("forced") {
        None => false,
        Some(value) => nbt_bool(value).context("respawn forced must be a boolean")?,
    };
    Ok(Some(PlayerRespawnConfig { data, forced }))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

/// The independent region stores belonging to the selected dimension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegionStore {
    Terrain,
    Entities,
    PointsOfInterest,
}

/// A complete entity-region document. Unknown entity and passenger data are
/// kept in their original form; this does not yet instantiate game entities.
#[derive(Clone)]
pub struct SavedEntityChunk {
    pub position: ChunkPos,
    pub document: Arc<NamedTag>,
}

/// A decoded POI region entry with its complete original NBT retained.
/// This does not reconcile POIs with blocks or authorize writing a world.
#[derive(Clone)]
pub struct SavedPoiChunk {
    pub position: ChunkPos,
    pub document: Arc<NamedTag>,
    pub sections: BTreeMap<i32, SavedPoiSection>,
}

/// Sidecar reads can fail independently, without discarding usable terrain.
pub struct ChunkSidecarReads {
    pub entities: Result<Option<SavedEntityChunk>>,
    pub poi: Result<Option<SavedPoiChunk>>,
}

/// Terrain and sidecar reads taken during the same region-reader gate.
pub struct ChunkBundleRead {
    pub terrain: LoadedChunk,
    pub sidecars: ChunkSidecarReads,
}

/// Terrain and its POI prefetch from the same region-reader gate. Entity data
/// is deliberately not loaded at the chunk-generation EMPTY stage.
pub struct ChunkWithPoiRead {
    pub terrain: LoadedChunk,
    pub poi: Result<Option<SavedPoiChunk>>,
}

/// The original disk entries observed at one generation input position.
pub struct GenerationChunkSource {
    pub terrain: Option<LoadedChunk>,
    pub entities: Option<SavedEntityChunk>,
    pub poi: Option<SavedPoiChunk>,
}

/// A locked world's disk inputs. This does not include unsaved session state,
/// generator settings, data packs or proof that every required chunk was read.
pub struct GenerationSourceSnapshot {
    pub(crate) session: crate::save::WorldSessionGuard,
    pub(crate) dimension: DimensionId,
    pub(crate) chunks: BTreeMap<ChunkPos, GenerationChunkSource>,
}

impl GenerationSourceSnapshot {
    pub fn dimension(&self) -> &DimensionId {
        &self.dimension
    }

    pub fn chunks(&self) -> &BTreeMap<ChunkPos, GenerationChunkSource> {
        &self.chunks
    }

    /// Reuse the same world lock when the captured work is ready to save.
    pub fn session_guard(&self) -> crate::save::WorldSessionGuard {
        self.session.clone()
    }
}

/// Disk documents captured together for preparing a session save. This does
/// not prove that the session tracked every simulated effect or authorize a
/// playable-world write.
pub struct SessionSaveSources {
    level: Arc<NamedTag>,
    player_uuid: Option<[i32; 4]>,
    player: Option<NamedTag>,
    statistics: Option<crate::statistics::PlayerStatistics>,
    clocks: Option<NamedTag>,
    chunks: GenerationSourceSnapshot,
    stamp: crate::save::WorldReadStamp,
}

/// Ticket data read from one locked world and dimension at a particular epoch.
/// Attachment must hold `lock_current_for` until the result has been applied.
pub struct CapturedChunkTickets {
    dimension: DimensionId,
    tickets: crate::chunk_tickets::SavedChunkTickets,
    stamp: crate::save::WorldReadStamp,
}

impl CapturedChunkTickets {
    pub fn tickets(&self) -> &crate::chunk_tickets::SavedChunkTickets {
        &self.tickets
    }

    pub fn is_current_for(
        &self,
        session: &crate::save::WorldSessionGuard,
        dimension: &DimensionId,
    ) -> bool {
        &self.dimension == dimension
            && self.stamp.belongs_to_session(session)
            && self.stamp.is_current()
    }

    pub fn lock_current_for(
        &self,
        session: &crate::save::WorldSessionGuard,
        dimension: &DimensionId,
    ) -> Result<crate::save::WorldReadLease<'_>> {
        ensure!(
            &self.dimension == dimension && self.stamp.belongs_to_session(session),
            "chunk ticket capture belongs to a different world or dimension"
        );
        self.stamp.lock_current()
    }
}

impl SessionSaveSources {
    pub fn level(&self) -> &NamedTag {
        &self.level
    }

    pub fn player_uuid(&self) -> Option<[i32; 4]> {
        self.player_uuid
    }

    pub fn player(&self) -> Option<&NamedTag> {
        self.player.as_ref()
    }

    pub fn statistics(&self) -> Option<&crate::statistics::PlayerStatistics> {
        self.statistics.as_ref()
    }

    pub fn clocks(&self) -> Option<&NamedTag> {
        self.clocks.as_ref()
    }

    pub fn chunks(&self) -> &GenerationSourceSnapshot {
        &self.chunks
    }

    pub fn stamp(&self) -> &crate::save::WorldReadStamp {
        &self.stamp
    }
}

/// Disk inputs captured under one exclusive native writer lease. The caller
/// must still capture packs, unsaved session state and every required chunk.
pub struct GenerationInputSnapshot {
    pub(crate) settings: crate::save::GenerationSettingsSnapshot,
    pub(crate) sources: GenerationSourceSnapshot,
}

impl GenerationInputSnapshot {
    pub fn settings(&self) -> &crate::save::GenerationSettingsSnapshot {
        &self.settings
    }

    pub fn sources(&self) -> &GenerationSourceSnapshot {
        &self.sources
    }
}

/// One disk capture of generation inputs and the world's selected data packs.
/// Unsaved session changes and later changes to the original pack files still
/// require separate checks before generated chunks can be committed.
pub struct GenerationContextSnapshot {
    inputs: GenerationInputSnapshot,
    packs: Arc<native_resources::datapack_snapshot::DataPackSnapshot>,
    selection: DataPackSettings,
    stamp: crate::save::WorldReadStamp,
    identity: Arc<()>,
    revision: Arc<()>,
}

/// Strict identities observed in the captured disk chunks of one generation
/// revision. Uncaptured chunks, generated entities and live session changes
/// need independent checks before these identities can be used for a save.
pub struct CapturedGenerationEntityIdentities {
    identity: Arc<()>,
    revision: Arc<()>,
    stamp: crate::save::WorldReadStamp,
    positions: BTreeSet<ChunkPos>,
    ids: BTreeSet<[i32; 4]>,
    sources: Option<BTreeMap<ChunkPos, CapturedGenerationEntitySource>>,
}

/// Identities and sidecar document observed at one captured chunk. They do
/// not prove that an equivalent live entity is present or unchanged.
pub struct CapturedGenerationEntitySource {
    proto: BTreeSet<[i32; 4]>,
    sidecar: BTreeSet<[i32; 4]>,
    sidecar_document: Option<Arc<NamedTag>>,
}

impl CapturedGenerationEntitySource {
    pub fn proto_ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.proto
    }

    pub fn sidecar_ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.sidecar
    }

    pub fn sidecar_document(&self) -> Option<&Arc<NamedTag>> {
        self.sidecar_document.as_ref()
    }
}

impl CapturedGenerationEntityIdentities {
    pub fn ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.ids
    }

    /// Source details are retained only by the explicit source capture.
    pub fn sources(&self) -> Option<&BTreeMap<ChunkPos, CapturedGenerationEntitySource>> {
        self.sources.as_ref()
    }

    pub fn covers(&self, positions: impl IntoIterator<Item = ChunkPos>) -> bool {
        positions
            .into_iter()
            .all(|position| self.positions.contains(&position))
    }

    /// A current result still needs a read lease before it is attached to
    /// work that relies on the disk revision remaining unchanged.
    pub fn is_current_for(&self, context: &GenerationContextSnapshot) -> bool {
        Arc::ptr_eq(&self.identity, &context.identity)
            && Arc::ptr_eq(&self.revision, &context.revision)
            && self.stamp.same_revision(&context.stamp)
            && self.stamp.is_current()
    }
}

/// Extra disk inputs validated against one unchanged generation capture.
/// Unsaved simulation changes and generation order still need their own proof.
pub struct GenerationContextExtension {
    identity: Arc<()>,
    revision: Arc<()>,
    stamp: crate::save::WorldReadStamp,
    additions: BTreeMap<ChunkPos, GenerationChunkSource>,
}

/// Selected data packs captured together from one locked world. Later writes
/// and external changes require separate validation before saving.
#[derive(Clone)]
pub struct WorldDataPackSnapshot {
    packs: Arc<native_resources::datapack_snapshot::DataPackSnapshot>,
    selection: DataPackSettings,
    stamp: crate::save::WorldReadStamp,
}

impl WorldDataPackSnapshot {
    pub fn packs(&self) -> &Arc<native_resources::datapack_snapshot::DataPackSnapshot> {
        &self.packs
    }

    pub fn selection(&self) -> &DataPackSettings {
        &self.selection
    }

    pub fn stamp(&self) -> &crate::save::WorldReadStamp {
        &self.stamp
    }

    /// Revalidate the original immutable pack snapshot after a rolled-back
    /// write. The same world lock, selected packs and source files are required.
    pub fn revalidate(&self, session: &crate::save::WorldSessionGuard) -> Result<Self> {
        ensure!(
            self.stamp.belongs_to_session(session),
            "data packs belong to another world"
        );
        let stamp = session.read_stamp()?;
        let lease = session.acquire_capture()?;
        ensure!(
            lease.data_pack_settings()? == self.selection,
            "world data pack selection changed"
        );
        self.packs.verify()?;
        lease.verify_data_pack_source(&self.packs)?;
        ensure!(
            lease.data_pack_settings()? == self.selection,
            "world data pack selection changed during validation"
        );
        drop(lease);
        ensure!(stamp.is_current(), "data pack validation became stale");
        Ok(Self {
            packs: Arc::clone(&self.packs),
            selection: self.selection.clone(),
            stamp,
        })
    }
}

impl GenerationContextSnapshot {
    pub fn inputs(&self) -> &GenerationInputSnapshot {
        &self.inputs
    }

    pub fn packs(&self) -> &Arc<native_resources::datapack_snapshot::DataPackSnapshot> {
        &self.packs
    }

    pub fn selection(&self) -> &DataPackSettings {
        &self.selection
    }

    pub fn stamp(&self) -> &crate::save::WorldReadStamp {
        &self.stamp
    }

    /// Inspect only these immutable disk inputs. Cancellation, malformed NBT,
    /// duplicate IDs or a concurrent world write leave the capture unchanged.
    pub fn capture_entity_identities_checked(
        &self,
        check: impl FnMut() -> Result<()>,
    ) -> Result<CapturedGenerationEntityIdentities> {
        self.capture_entity_identities_inner(check, false)
    }

    /// Retain per-chunk proto and sidecar identities plus the immutable
    /// sidecar source, for later comparison with a live session. The caller
    /// must still validate the world revision and live entity state.
    pub fn capture_entity_identity_sources_checked(
        &self,
        check: impl FnMut() -> Result<()>,
    ) -> Result<CapturedGenerationEntityIdentities> {
        self.capture_entity_identities_inner(check, true)
    }

    fn capture_entity_identities_inner(
        &self,
        mut check: impl FnMut() -> Result<()>,
        retain_sources: bool,
    ) -> Result<CapturedGenerationEntityIdentities> {
        check()?;
        ensure!(self.stamp.is_current(), "entity capture is stale");
        let mut index = crate::entity_identity::EntityIdentityIndex::default();
        let mut positions = BTreeSet::new();
        let mut sources = retain_sources.then(BTreeMap::new);
        for (&position, source) in &self.inputs.sources.chunks {
            check()?;
            let mut proto = BTreeSet::new();
            let mut sidecar = BTreeSet::new();
            if let Some(terrain) = &source.terrain {
                ensure!(terrain.position == position, "entity terrain source differs");
                // FULL chunks store entities in their sidecar. An unrelated
                // field named `entities` in their terrain is not an entity list.
                if !terrain
                    .status
                    .as_ref()
                    .is_some_and(|status| status.matches("minecraft:full"))
                {
                    if retain_sources {
                        proto = index.add_disjoint_document_ids(&terrain.document, "entities")?;
                    } else {
                        index.add_disjoint_document(&terrain.document, "entities")?;
                    }
                }
            }
            if let Some(entities) = &source.entities {
                ensure!(entities.position == position, "entity sidecar source differs");
                if retain_sources {
                    sidecar = index.add_disjoint_document_ids(&entities.document, "Entities")?;
                } else {
                    index.add_disjoint_document(&entities.document, "Entities")?;
                }
            }
            if let Some(sources) = &mut sources {
                sources.insert(
                    position,
                    CapturedGenerationEntitySource {
                        proto,
                        sidecar,
                        sidecar_document: source
                            .entities
                            .as_ref()
                            .map(|entities| Arc::clone(&entities.document)),
                    },
                );
            }
            positions.insert(position);
        }
        let ids = index.ids().collect();
        check()?;
        ensure!(self.stamp.is_current(), "entity capture is stale");
        Ok(CapturedGenerationEntityIdentities {
            identity: Arc::clone(&self.identity),
            revision: Arc::clone(&self.revision),
            stamp: self.stamp.clone(),
            positions,
            ids,
            sources,
        })
    }
}

impl GenerationContextExtension {
    pub fn additions(&self) -> &BTreeMap<ChunkPos, GenerationChunkSource> {
        &self.additions
    }

    pub fn is_current_for(&self, context: &GenerationContextSnapshot) -> bool {
        Arc::ptr_eq(&self.identity, &context.identity)
            && Arc::ptr_eq(&self.revision, &context.revision)
            && self.stamp.same_revision(&context.stamp)
            && self.stamp.is_current()
    }

    /// Attach the additional sources atomically while holding the read gate.
    /// Disk, live-session and generation dependencies must still be checked
    /// again before any generated data is published or saved.
    pub fn attach(self, context: &mut GenerationContextSnapshot) -> Result<Vec<ChunkPos>> {
        let _lease = self.stamp.lock_current()?;
        ensure!(
            self.is_current_for(context),
            "generation context extension is stale"
        );
        ensure!(
            self.additions.keys().all(|position| !context
                .inputs
                .sources
                .chunks
                .contains_key(position)),
            "generation context extension overlaps existing sources"
        );
        let positions = self.additions.keys().copied().collect();
        if self.additions.is_empty() {
            return Ok(positions);
        }
        context.inputs.sources.chunks.extend(self.additions);
        context.revision = Arc::new(());
        Ok(positions)
    }
}

fn same_captured_document(
    left: Option<&Arc<NamedTag>>,
    right: Option<&Arc<NamedTag>>,
) -> Result<bool> {
    match (left, right) {
        (None, None) => Ok(true),
        (Some(left), Some(right)) if Arc::ptr_eq(left, right) => Ok(true),
        (Some(left), Some(right)) => Ok(nbt::write(left)? == nbt::write(right)?),
        _ => Ok(false),
    }
}

impl SavedPoiChunk {
    /// Decode and validate a POI document for its containing chunk.
    pub fn from_document(document: NamedTag, position: ChunkPos) -> Result<Self> {
        decode_poi_chunk(document, position)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedPoiSection {
    pub valid: bool,
    pub records: Vec<SavedPoiRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedPoiRecord {
    pub position: [i32; 3],
    pub type_id: JavaString,
    pub free_tickets: i32,
}

impl SavedEntityChunk {
    /// Validate the original entity-region document without cloning its NBT.
    pub fn validate_document(document: &NamedTag, position: ChunkPos) -> Result<()> {
        validate_entity_chunk_document(document, position)
    }

    /// Decode and validate an entity document for its containing chunk.
    pub fn from_document(document: NamedTag, position: ChunkPos) -> Result<Self> {
        decode_entity_chunk(document, position)
    }

    pub fn entities(&self) -> &[Tag] {
        match self.document.value.get("Entities") {
            Some(Tag::List { values, .. }) => values,
            _ => &[],
        }
    }
}

#[derive(Clone)]
pub struct LoadedChunk {
    pub position: ChunkPos,
    pub data_version: i32,
    pub status: Option<JavaString>,
    /// Original data, including block entities, ticks, structures and unrecognized tags.
    pub document: Arc<NamedTag>,
    pub sections: Vec<ChunkSection>,
}

impl LoadedChunk {
    pub fn is_full(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.matches("minecraft:full"))
    }

    fn source_light_sections_match(&self) -> bool {
        let saved = match self.document.value.get("sections") {
            None => &[][..],
            Some(Tag::List { values, .. }) if values.is_empty() => values.as_slice(),
            Some(Tag::List {
                element_type: nbt::TagType::Compound,
                values,
            }) => values.as_slice(),
            _ => return false,
        };
        let matches_light = |entry: &Tag, name, decoded: &Option<Vec<u8>>| match entry.get(name) {
            None => decoded.is_none(),
            Some(Tag::ByteArray(saved)) => decoded.as_ref() == Some(saved),
            _ => false,
        };
        saved.len() == self.sections.len()
            && saved.iter().zip(&self.sections).all(|(entry, section)| {
                matches!(entry.get("Y"), Some(Tag::Byte(y)) if *y == section.y)
                    && matches_light(entry, "BlockLight", &section.block_light)
                    && matches_light(entry, "SkyLight", &section.sky_light)
            })
    }

    /// Prepare the saved-light calls made while Java reads this chunk. The
    /// returned events retain the source section order and do not materialize
    /// block or biome palettes. The caller must submit them in this order at
    /// the actual read boundary, before publishing the loaded chunk.
    pub fn saved_light_events(
        &self,
        bounds: native_world::block_light::LightBounds,
        has_sky: bool,
    ) -> Result<Vec<native_world::generation_light::QueuedLightEvent>> {
        use native_world::{
            generation_light::{LightChannel, QueuedLightEvent},
            loaded::{ChunkPos as RuntimePos, LIGHT_BYTES},
        };

        ensure!(
            self.data_version == TARGET_DATA_VERSION
                && matches!(
                    self.document.value.get("DataVersion"),
                    Some(Tag::Int(value)) if *value == self.data_version
                )
                && matches!(
                    self.document.value.get("xPos"),
                    Some(Tag::Int(value)) if *value == self.position.x
                )
                && matches!(
                    self.document.value.get("zPos"),
                    Some(Tag::Int(value)) if *value == self.position.z
                ),
            "saved light chunk identity differs from its source"
        );
        ensure!(
            self.source_light_sections_match(),
            "saved light sections differ from their source"
        );
        let position = RuntimePos {
            x: self.position.x,
            z: self.position.z,
        };
        let mut events = Vec::new();
        let mut retained = false;
        let mut seen = [false; 256];
        for section in &self.sections {
            let index = (i16::from(section.y) - i16::from(i8::MIN)) as usize;
            ensure!(
                !std::mem::replace(&mut seen[index], true),
                "duplicate saved light section"
            );
            for (channel, data) in [
                (LightChannel::Block, &section.block_light),
                (LightChannel::Sky, &section.sky_light),
            ] {
                let Some(data) = data else { continue };
                if channel == LightChannel::Sky && !has_sky {
                    continue;
                }
                ensure!(
                    bounds.contains_light_section(section.y),
                    "saved light section is outside the light range"
                );
                let bytes: [u8; LIGHT_BYTES] = data
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("invalid saved light array length"))?;
                if !retained {
                    events.push(QueuedLightEvent::Retain {
                        position,
                        retain: true,
                    });
                    retained = true;
                }
                events.push(QueuedLightEvent::Queue {
                    channel,
                    position,
                    section_y: i32::from(section.y),
                    bytes: Some(Arc::new(bytes)),
                });
            }
        }
        Ok(events)
    }

    /// Java writes isLightOn when the saved chunk's light is complete. Treat
    /// malformed or duplicate markers as unknown rather than assuming darkness.
    pub fn block_light_correct(&self) -> bool {
        let Tag::Compound(fields) = &self.document.value else {
            return false;
        };
        let mut markers = fields.iter().filter(|(name, _)| name.matches("isLightOn"));
        matches!(markers.next(), Some((_, Tag::Byte(1)))) && markers.next().is_none()
    }

    /// Returns None for absent block-state data; that is distinct from minecraft:air.
    pub fn block(&self, x: i32, y: i32, z: i32) -> Option<&BlockState> {
        if x.div_euclid(16) != self.position.x || z.div_euclid(16) != self.position.z {
            return None;
        }
        let section_y = i8::try_from(y.div_euclid(16)).ok()?;
        let section = self
            .sections
            .iter()
            .find(|section| section.y == section_y)?;
        section.blocks.as_ref()?.block(
            x.rem_euclid(16) as usize,
            y.rem_euclid(16) as usize,
            z.rem_euclid(16) as usize,
        )
    }

    pub fn biome(&self, x: i32, y: i32, z: i32) -> Option<&JavaString> {
        if x.div_euclid(16) != self.position.x || z.div_euclid(16) != self.position.z {
            return None;
        }
        let section_y = i8::try_from(y.div_euclid(16)).ok()?;
        let section = self
            .sections
            .iter()
            .find(|section| section.y == section_y)?;
        section.biomes.as_ref()?.biome(
            (x.rem_euclid(16) / 4) as usize,
            (y.rem_euclid(16) / 4) as usize,
            (z.rem_euclid(16) / 4) as usize,
        )
    }

    pub fn light(&self, x: i32, y: i32, z: i32, sky: bool) -> Option<u8> {
        if x.div_euclid(16) != self.position.x || z.div_euclid(16) != self.position.z {
            return None;
        }
        let section_y = i8::try_from(y.div_euclid(16)).ok()?;
        let section = self
            .sections
            .iter()
            .find(|section| section.y == section_y)?;
        let data = if sky {
            section.sky_light.as_ref()?
        } else {
            section.block_light.as_ref()?
        };
        let index = x.rem_euclid(16) as usize
            + z.rem_euclid(16) as usize * 16
            + y.rem_euclid(16) as usize * 256;
        let value = *data.get(index / 2)?;
        Some(if index.is_multiple_of(2) {
            value & 0x0f
        } else {
            value >> 4
        })
    }
}

pub struct ChunkArea {
    pub center: ChunkPos,
    pub radius: u32,
    pub chunks: BTreeMap<ChunkPos, Arc<LoadedChunk>>,
    /// Missing regions and ungenerated chunks are reported explicitly.
    pub missing: Vec<ChunkPos>,
}

impl ChunkArea {
    /// Convert decoded palettes into interned runtime identities without replacing
    /// unknown block states, biomes, missing chunks, or absent section data.
    pub fn materialize(&self, dimension: &DimensionId) -> Result<native_world::loaded::World> {
        self.materialize_with_defaults(dimension, &BTreeMap::new())
    }

    /// Resolve string-encoded default states using locally prepared registry data.
    /// Unknown identifiers remain unchanged, and explicit properties take precedence.
    pub fn materialize_with_defaults(
        &self,
        dimension: &DimensionId,
        defaults: &BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<native_world::loaded::World> {
        self.materialize_with_defaults_checked(dimension, defaults, || Ok(()))
    }

    /// Materialize on a worker while allowing cancellation between chunks.
    /// No partially constructed world is returned if `check` fails.
    pub fn materialize_with_defaults_checked(
        &self,
        dimension: &DimensionId,
        defaults: &BTreeMap<String, BTreeMap<String, String>>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<native_world::loaded::World> {
        use native_world::loaded::{self, BIOME_COUNT, BLOCK_COUNT, LIGHT_BYTES};

        check()?;
        let mut world = loaded::World::new(format!("{}:{}", dimension.namespace, dimension.path));
        for pos in &self.missing {
            world
                .missing_chunks
                .insert(loaded::ChunkPos { x: pos.x, z: pos.z });
        }
        for (pos, chunk) in &self.chunks {
            check()?;
            let mut sections = BTreeMap::new();
            for section in &chunk.sections {
                let blocks = match &section.blocks {
                    None => None,
                    Some(palette) => {
                        let mut ids = Vec::with_capacity(palette.states.len());
                        for state in &palette.states {
                            let name = String::from_utf16(&state.name.0)
                                .context("block identifier contains invalid UTF-16")?;
                            let mut properties = defaults.get(&name).cloned().unwrap_or_default();
                            for (key, value) in &state.properties {
                                let key = String::from_utf16(&key.0)
                                    .context("block property name contains invalid UTF-16")?;
                                let value = String::from_utf16(&value.0)
                                    .context("block property value contains invalid UTF-16")?;
                                properties.insert(key, value);
                            }
                            ids.push(world.intern_state(loaded::BlockState { name, properties }));
                        }
                        let indices = palette
                            .indices
                            .iter()
                            .map(|&index| {
                                ids.get(index as usize)
                                    .copied()
                                    .context("block palette index out of range")
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let array: Box<[_; BLOCK_COUNT]> = indices
                            .into_boxed_slice()
                            .try_into()
                            .map_err(|_| anyhow::anyhow!("invalid block section length"))?;
                        Some(array)
                    }
                };
                let biomes = match &section.biomes {
                    None => None,
                    Some(palette) => {
                        let mut ids = Vec::with_capacity(palette.names.len());
                        for biome in &palette.names {
                            ids.push(
                                world.intern_biome(
                                    String::from_utf16(&biome.0)
                                        .context("biome identifier contains invalid UTF-16")?,
                                ),
                            );
                        }
                        let indices = palette
                            .indices
                            .iter()
                            .map(|&index| {
                                ids.get(index as usize)
                                    .copied()
                                    .context("biome palette index out of range")
                            })
                            .collect::<Result<Vec<_>>>()?;
                        let array: Box<[_; BIOME_COUNT]> = indices
                            .into_boxed_slice()
                            .try_into()
                            .map_err(|_| anyhow::anyhow!("invalid biome section length"))?;
                        Some(array)
                    }
                };
                let light = |values: &Option<Vec<u8>>| -> Result<Option<Box<[u8; LIGHT_BYTES]>>> {
                    values
                        .as_ref()
                        .map(|values| {
                            values
                                .clone()
                                .into_boxed_slice()
                                .try_into()
                                .map_err(|_| anyhow::anyhow!("invalid section light length"))
                        })
                        .transpose()
                };
                let previous = sections.insert(
                    section.y,
                    Arc::new(loaded::Section {
                        blocks,
                        biomes,
                        block_light: light(&section.block_light)?,
                        sky_light: light(&section.sky_light)?,
                    }),
                );
                ensure!(
                    previous.is_none(),
                    "duplicate materialized section Y {}",
                    section.y
                );
            }
            let status = chunk
                .status
                .as_ref()
                .map(|value| {
                    String::from_utf16(&value.0).context("chunk status contains invalid UTF-16")
                })
                .transpose()?;
            let position = loaded::ChunkPos { x: pos.x, z: pos.z };
            world.chunks.insert(
                position,
                Arc::new(loaded::Chunk {
                    block_light_correct: chunk.block_light_correct(),
                    position,
                    status,
                    sections,
                }),
            );
            if let Ok(fingerprint) = crate::nbt::fingerprint(&chunk.document) {
                world.remember_saved_chunk_source_with_activation(
                    position,
                    fingerprint,
                    saved_chunk_activation_payload(&chunk.document.value),
                );
                ensure!(
                    world.remember_saved_chunk_structure_source(
                        position,
                        fingerprint,
                        saved_chunk_structure_source(&chunk.document.value),
                    ),
                    "saved structure source does not match the chunk"
                );
                if chunk.source_light_sections_match() {
                    ensure!(
                        world.remember_saved_section_order(
                            position,
                            chunk.sections.iter().map(|section| section.y).collect(),
                        ),
                        "saved chunk section order is inconsistent"
                    );
                }
            }
            let ticks = saved_fluid_ticks(&chunk.document.value, position);
            if !ticks.is_empty() {
                world.saved_fluid_ticks.insert(position, ticks);
            }
            let ticks = saved_block_ticks(&chunk.document.value, position);
            if !ticks.is_empty() {
                world.saved_block_ticks.insert(position, ticks);
            }
            world
                .saved_block_entities
                .insert(position, saved_block_entity_payload(&chunk.document.value));
        }
        check()?;
        Ok(world)
    }
}

/// Capture the original structures compound without assuming it describes
/// later live changes. Malformed or ambiguous fields stay unavailable.
pub(crate) fn saved_chunk_structure_source(
    chunk: &Tag,
) -> native_world::loaded::SavedChunkStructureSource {
    use native_world::loaded::SavedChunkStructureSource;
    let Tag::Compound(fields) = chunk else {
        return SavedChunkStructureSource::Unavailable;
    };
    let mut entries = fields.iter().filter(|(name, _)| name.matches("structures"));
    let first = entries.next();
    if entries.next().is_some() {
        return SavedChunkStructureSource::Unavailable;
    }
    match first.map(|(_, value)| value) {
        None => SavedChunkStructureSource::Absent,
        Some(value @ Tag::Compound(_)) => match crate::nbt::write_unnamed(value) {
            Ok(bytes) => SavedChunkStructureSource::Encoded(bytes.into()),
            Err(_) => SavedChunkStructureSource::Unavailable,
        },
        _ => SavedChunkStructureSource::Unavailable,
    }
}

pub(crate) fn saved_chunk_activation_payload(
    chunk: &Tag,
) -> native_world::loaded::SavedChunkActivation {
    use native_world::loaded::SavedChunkActivation;
    let Tag::Compound(fields) = chunk else {
        return SavedChunkActivation::Unavailable;
    };
    let mut postprocessing = false;
    let mut upgrade = false;
    let mut block_ticks = false;
    let mut fluid_ticks = false;
    let mut saved = Vec::new();
    for (name, value) in fields {
        let seen = if name.matches("PostProcessing") {
            &mut postprocessing
        } else if name.matches("UpgradeData") {
            &mut upgrade
        } else if name.matches("block_ticks") {
            &mut block_ticks
        } else if name.matches("fluid_ticks") {
            &mut fluid_ticks
        } else {
            continue;
        };
        if std::mem::replace(seen, true) {
            return SavedChunkActivation::Unavailable;
        }
        saved.push((name.clone(), value.clone()));
    }
    if saved.is_empty() {
        return SavedChunkActivation::Empty;
    }
    match crate::nbt::write(&crate::nbt::NamedTag {
        name: "".into(),
        value: Tag::Compound(saved),
    }) {
        Ok(bytes) => SavedChunkActivation::Encoded(bytes.into()),
        Err(_) => SavedChunkActivation::Unavailable,
    }
}

pub(crate) fn saved_block_entity_payload(chunk: &Tag) -> native_world::loaded::SavedBlockEntities {
    use native_world::loaded::SavedBlockEntities;
    let Tag::Compound(fields) = chunk else {
        return SavedBlockEntities::Unavailable;
    };
    let mut entries = fields
        .iter()
        .filter(|(name, _)| name.matches("block_entities"));
    let first = entries.next();
    if entries.next().is_some() {
        return SavedBlockEntities::Unavailable;
    }
    match first.map(|(_, tag)| tag) {
        None => SavedBlockEntities::Empty,
        Some(Tag::List {
            element_type,
            values,
        }) if values.is_empty() => {
            let _ = element_type;
            SavedBlockEntities::Empty
        }
        Some(
            tag @ Tag::List {
                element_type: crate::nbt::TagType::Compound,
                ..
            },
        ) => {
            match crate::nbt::write(&crate::nbt::NamedTag {
                name: "".into(),
                value: tag.clone(),
            }) {
                Ok(bytes) => SavedBlockEntities::Encoded(bytes.into()),
                Err(_) => SavedBlockEntities::Unavailable,
            }
        }
        _ => SavedBlockEntities::Unavailable,
    }
}

pub(crate) fn saved_block_ticks(
    document: &Tag,
    chunk: native_world::loaded::ChunkPos,
) -> Vec<native_world::loaded::SavedBlockTick> {
    use native_world::loaded::SavedBlockTick;
    let Some(Tag::List { values, .. }) = document.get("block_ticks") else {
        return Vec::new();
    };
    values
        .iter()
        .filter_map(|entry| {
            let Some(Tag::String(block)) = entry.get("i") else {
                return None;
            };
            let block = String::from_utf16(&block.0).ok()?;
            let integer = |name| entry.get(name).and_then(Tag::as_java_int);
            let (x, y, z) = (integer("x")?, integer("y")?, integer("z")?);
            if x.div_euclid(16) != chunk.x || z.div_euclid(16) != chunk.z {
                return None;
            }
            Some(SavedBlockTick {
                block,
                position: [x, y, z],
                delay: integer("t")?,
                priority: integer("p")?.clamp(-3, 3),
            })
        })
        .collect()
}

/// Decode the subset of scheduled ticks with complete vanilla fields. The
/// original NBT remains available even when an entry is unsupported.
pub(crate) fn saved_fluid_ticks(
    document: &Tag,
    chunk: native_world::loaded::ChunkPos,
) -> Vec<native_world::loaded::SavedFluidTick> {
    use native_world::loaded::SavedFluidTick;
    let Some(Tag::List { values, .. }) = document.get("fluid_ticks") else {
        return Vec::new();
    };
    values
        .iter()
        .filter_map(|entry| {
            let Some(Tag::String(fluid)) = entry.get("i") else {
                return None;
            };
            let fluid = String::from_utf16(&fluid.0).ok()?;
            let integer = |name| entry.get(name).and_then(Tag::as_java_int);
            let (x, y, z) = (integer("x")?, integer("y")?, integer("z")?);
            if x.div_euclid(16) != chunk.x || z.div_euclid(16) != chunk.z {
                return None;
            }
            Some(SavedFluidTick {
                fluid,
                position: [x, y, z],
                delay: integer("t")?,
                priority: integer("p")?.clamp(-3, 3),
            })
        })
        .collect()
}

pub struct WorldReader {
    pub info: LevelInfo,
    pub level: Arc<NamedTag>,
    dimension: DimensionId,
    root: PathBuf,
    session_guard: Option<crate::save::WorldSessionGuard>,
    region_cache: Arc<Mutex<WorldRegionCache>>,
}

#[derive(Default)]
pub(crate) struct WorldRegionCache {
    regions: BTreeMap<(i32, i32), RegionReader>,
    region_usage: VecDeque<(i32, i32)>,
    entity_regions: BTreeMap<(i32, i32), RegionReader>,
    entity_region_usage: VecDeque<(i32, i32)>,
    poi_regions: BTreeMap<(i32, i32), RegionReader>,
    poi_region_usage: VecDeque<(i32, i32)>,
}

impl WorldRegionCache {
    pub(crate) fn clear(&mut self) {
        self.regions.clear();
        self.region_usage.clear();
        self.entity_regions.clear();
        self.entity_region_usage.clear();
        self.poi_regions.clear();
        self.poi_region_usage.clear();
    }

    fn read_terrain(&mut self, directory: &Path, x: i32, z: i32) -> Result<Option<LoadedChunk>> {
        read_validated_region_document(
            directory,
            x,
            z,
            &mut self.regions,
            &mut self.region_usage,
            |document| decode_chunk(document, ChunkPos { x, z }),
        )
    }

    fn read_entities(
        &mut self,
        directory: &Path,
        x: i32,
        z: i32,
    ) -> Result<Option<SavedEntityChunk>> {
        read_validated_region_document(
            directory,
            x,
            z,
            &mut self.entity_regions,
            &mut self.entity_region_usage,
            |document| decode_entity_chunk(document, ChunkPos { x, z }),
        )
    }

    fn read_poi(&mut self, directory: &Path, x: i32, z: i32) -> Result<Option<SavedPoiChunk>> {
        read_validated_region_document(
            directory,
            x,
            z,
            &mut self.poi_regions,
            &mut self.poi_region_usage,
            |document| decode_poi_chunk(document, ChunkPos { x, z }),
        )
    }
}

/// The saved pack order and feature flags, before discovery of newly added packs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataPackSettings {
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
    pub enabled_features: Vec<String>,
}

/// The 26.3 game rules consumed by the in-memory simulation, plus retained
/// values for other vanilla rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FluidGameRules {
    pub random_tick_speed: i32,
    pub fire_spread_radius_around_player: i32,
    pub spawn_mobs: bool,
    pub spectators_generate_chunks: bool,
    pub advance_time: bool,
    pub advance_weather: bool,
    pub water_source_conversion: bool,
    pub lava_source_conversion: bool,
    pub block_drops: bool,
    pub entity_drops: bool,
    pub natural_health_regeneration: bool,
    pub fall_damage: bool,
    pub keep_inventory: bool,
    pub immediate_respawn: bool,
    pub show_death_messages: bool,
    pub respawn_radius: i32,
    /// Other vanilla rules whose simulation behavior is not implemented yet.
    pub additional: crate::game_rules::AdditionalRules,
}

impl Default for FluidGameRules {
    fn default() -> Self {
        Self {
            random_tick_speed: 3,
            fire_spread_radius_around_player: 128,
            spawn_mobs: true,
            spectators_generate_chunks: true,
            advance_time: true,
            advance_weather: true,
            water_source_conversion: true,
            lava_source_conversion: false,
            block_drops: true,
            entity_drops: true,
            natural_health_regeneration: true,
            fall_damage: true,
            keep_inventory: false,
            immediate_respawn: false,
            show_death_messages: true,
            respawn_radius: 10,
            additional: Default::default(),
        }
    }
}

impl FluidGameRules {
    /// Encode initial rules and other edited vanilla values for a new 26.3
    /// world. Unchanged additional rules retain Java's defaults.
    pub fn new_world_document(self) -> Result<NamedTag> {
        ensure!(
            self.random_tick_speed >= 0,
            "random_tick_speed must not be negative"
        );
        ensure!(
            self.respawn_radius >= 0,
            "respawn_radius must not be negative"
        );
        ensure!(
            self.fire_spread_radius_around_player >= -1,
            "fire_spread_radius_around_player must be at least -1"
        );
        let mut values = Vec::new();
        for (name, value) in [
            ("spawn_mobs", self.spawn_mobs),
            (
                "spectators_generate_chunks",
                self.spectators_generate_chunks,
            ),
            ("advance_time", self.advance_time),
            ("advance_weather", self.advance_weather),
            ("water_source_conversion", self.water_source_conversion),
            ("lava_source_conversion", self.lava_source_conversion),
            ("block_drops", self.block_drops),
            ("entity_drops", self.entity_drops),
            (
                "natural_health_regeneration",
                self.natural_health_regeneration,
            ),
            ("fall_damage", self.fall_damage),
            ("keep_inventory", self.keep_inventory),
            ("immediate_respawn", self.immediate_respawn),
            ("show_death_messages", self.show_death_messages),
        ] {
            values.push((
                format!("minecraft:{name}").as_str().into(),
                Tag::Byte(i8::from(value)),
            ));
        }
        values.push((
            "minecraft:random_tick_speed".into(),
            Tag::Int(self.random_tick_speed),
        ));
        values.push((
            "minecraft:fire_spread_radius_around_player".into(),
            Tag::Int(self.fire_spread_radius_around_player),
        ));
        values.push((
            "minecraft:respawn_radius".into(),
            Tag::Int(self.respawn_radius),
        ));
        for (index, rule) in crate::game_rules::RULES.iter().enumerate() {
            if !self.additional.changed(index) {
                continue;
            }
            let value = match self.additional.get(index, rule) {
                crate::game_rules::RuleValue::Boolean(value) => Tag::Byte(i8::from(value)),
                crate::game_rules::RuleValue::Integer(value) => Tag::Int(value),
            };
            values.push((format!("minecraft:{}", rule.name).as_str().into(), value));
        }
        Ok(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("data".into(), Tag::Compound(values)),
            ]),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Difficulty {
    Peaceful,
    Easy,
    #[default]
    Normal,
    Hard,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DifficultySettings {
    pub difficulty: Difficulty,
    pub hardcore: bool,
    pub locked: bool,
}

impl Default for DataPackSettings {
    fn default() -> Self {
        Self {
            enabled: vec!["vanilla".into()],
            disabled: Vec::new(),
            enabled_features: vec!["minecraft:vanilla".into()],
        }
    }
}

/// NbtOps converts any numeric tag to a boolean by comparing its value to zero.
fn nbt_bool(tag: &Tag) -> Option<bool> {
    Some(match tag {
        Tag::Byte(value) => *value != 0,
        Tag::Short(value) => *value != 0,
        Tag::Int(value) => *value != 0,
        Tag::Long(value) => *value != 0,
        Tag::Float(value) => *value != 0.0,
        Tag::Double(value) => *value != 0.0,
        _ => return None,
    })
}

/// Decode a 26.3 weather saved-data document without changing unknown fields.
pub fn parse_weather_data(root: &NamedTag) -> Result<SavedWeather> {
    let Tag::Compound(fields) = &root.value else {
        bail!("weather root must be a compound")
    };
    for name in ["DataVersion", "data"] {
        ensure!(
            fields.iter().filter(|(key, _)| key.matches(name)).count() == 1,
            "weather document must contain exactly one {name}"
        );
    }
    match root.value.get("DataVersion") {
        Some(Tag::Int(TARGET_DATA_VERSION)) => {}
        Some(Tag::Int(version)) => {
            bail!("unsupported weather DataVersion {version}; expected {TARGET_DATA_VERSION}")
        }
        _ => bail!("weather document is missing integer DataVersion"),
    }
    let data = root
        .value
        .get("data")
        .context("weather document is missing data")?;
    let Tag::Compound(fields) = data else {
        bail!("weather data must be a compound")
    };
    for name in [
        "clear_weather_time",
        "rain_time",
        "thunder_time",
        "raining",
        "thundering",
    ] {
        ensure!(
            fields.iter().filter(|(key, _)| key.matches(name)).count() == 1,
            "weather data must contain exactly one {name}"
        );
    }
    let integer = |name| -> Result<i32> {
        data.get(name)
            .and_then(Tag::as_java_int)
            .with_context(|| format!("weather {name} must be a number"))
    };
    let boolean = |name| -> Result<bool> {
        data.get(name)
            .and_then(nbt_bool)
            .with_context(|| format!("weather {name} must be a boolean"))
    };
    Ok(SavedWeather {
        clear_weather_time: integer("clear_weather_time")?,
        rain_time: integer("rain_time")?,
        thunder_time: integer("thunder_time")?,
        raining: boolean("raining")?,
        thundering: boolean("thundering")?,
    })
}

fn nbt_double(tag: &Tag) -> Option<f64> {
    match tag {
        Tag::Byte(value) => Some(f64::from(*value)),
        Tag::Short(value) => Some(f64::from(*value)),
        Tag::Int(value) => Some(f64::from(*value)),
        Tag::Long(value) => Some(*value as f64),
        Tag::Float(value) => Some(f64::from(*value)),
        Tag::Double(value) => Some(*value),
        _ => None,
    }
}

fn nbt_long(tag: &Tag) -> Option<i64> {
    match tag {
        Tag::Byte(value) => Some(i64::from(*value)),
        Tag::Short(value) => Some(i64::from(*value)),
        Tag::Int(value) => Some(i64::from(*value)),
        Tag::Long(value) => Some(*value),
        Tag::Float(value) => Some(*value as i64),
        Tag::Double(value) => Some(*value as i64),
        _ => None,
    }
}

fn clock_long(tag: &Tag) -> Option<i64> {
    match tag {
        Tag::Byte(value) => Some(i64::from(*value)),
        Tag::Short(value) => Some(i64::from(*value)),
        Tag::Int(value) => Some(i64::from(*value)),
        Tag::Long(value) => Some(*value),
        Tag::Float(value) => Some(*value as i64),
        Tag::Double(value) => Some(*value as i64),
        _ => None,
    }
}

fn clock_float(tag: &Tag) -> Option<f32> {
    match tag {
        Tag::Byte(value) => Some(f32::from(*value)),
        Tag::Short(value) => Some(f32::from(*value)),
        Tag::Int(value) => Some(*value as f32),
        Tag::Long(value) => Some(*value as f32),
        Tag::Float(value) => Some(*value),
        Tag::Double(value) => Some(*value as f32),
        _ => None,
    }
}

/// Decode a captured world-clock document without reopening the world file.
pub fn parse_world_clocks(root: &NamedTag) -> Result<BTreeMap<DimensionId, SavedClock>> {
    match root.value.get("DataVersion") {
        Some(Tag::Int(TARGET_DATA_VERSION)) => {}
        Some(Tag::Int(version)) => {
            bail!("unsupported world clocks DataVersion {version}; expected {TARGET_DATA_VERSION}")
        }
        _ => bail!("world clocks document is missing integer DataVersion"),
    }
    let Some(Tag::Compound(entries)) = root.value.get("data") else {
        bail!("world clocks data must be a compound");
    };
    let mut clocks = BTreeMap::new();
    for (name, entry) in entries {
        let name = String::from_utf16(&name.0).context("invalid clock identifier")?;
        let id = DimensionId::parse(&name).context("invalid clock identifier")?;
        ensure!(
            matches!(entry, Tag::Compound(_)),
            "clock {name} must be a compound"
        );
        let total_ticks = entry
            .get("total_ticks")
            .and_then(clock_long)
            .with_context(|| format!("clock {name} is missing total_ticks"))?;
        let partial_tick = match entry.get("partial_tick") {
            None => 0.0,
            Some(value) => clock_float(value).context("invalid partial_tick")?,
        };
        let rate = match entry.get("rate") {
            None => 1.0,
            Some(value) => clock_float(value).context("invalid clock rate")?,
        };
        ensure!(rate > 0.0, "clock {name} rate must be positive");
        let paused = match entry.get("paused") {
            None => false,
            Some(value) => nbt_bool(value).context("invalid clock paused state")?,
        };
        ensure!(
            clocks
                .insert(
                    id,
                    SavedClock {
                        total_ticks,
                        partial_tick,
                        rate,
                        paused,
                    }
                )
                .is_none(),
            "duplicate clock {name}"
        );
    }
    Ok(clocks)
}

fn replace_clock_field(fields: &mut Vec<(JavaString, Tag)>, name: &str, value: Tag) {
    fields.retain(|(key, _)| !key.matches(name));
    fields.push((JavaString::from(name), value));
}

fn string_list(tag: &Tag, name: &str) -> Result<Vec<String>> {
    let Tag::List {
        element_type,
        values,
    } = tag
    else {
        bail!("{name} must be a list of strings");
    };
    ensure!(
        *element_type == nbt::TagType::String
            || (*element_type == nbt::TagType::End && values.is_empty()),
        "{name} must be a list of strings"
    );
    values
        .iter()
        .map(|value| match value {
            Tag::String(value) => String::from_utf16(&value.0)
                .with_context(|| format!("{name} contains invalid UTF-16")),
            _ => bail!("{name} must contain strings"),
        })
        .collect()
}

impl WorldReader {
    pub fn dimension(&self) -> &DimensionId {
        &self.dimension
    }

    /// Region handles are specific to a dimension, even when region coordinates match.
    pub fn set_dimension(&mut self, dimension: DimensionId) {
        if self.dimension != dimension {
            self.dimension = dimension;
            self.region_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
    }
    /// Inspect a world without acquiring the Java session lock. This is only
    /// suitable for callers that already control concurrent access.
    pub fn open(world_dir: &Path, dimension: DimensionId) -> Result<Self> {
        Self::open_inner(world_dir, dimension, false)
    }

    /// Open a playable world while holding the same exclusive lock as Java.
    /// The guard can be shared with background readers and the game session.
    pub fn open_for_session(world_dir: &Path, dimension: DimensionId) -> Result<Self> {
        Self::open_inner(world_dir, dimension, true)
    }

    /// Open using an already-held lock, such as one returned when a fresh
    /// world is published. The reader retains the same guard for its lifetime.
    pub fn open_with_session(
        world_dir: &Path,
        dimension: DimensionId,
        session: crate::save::WorldSessionGuard,
    ) -> Result<Self> {
        let root = world_dir
            .canonicalize()
            .context("cannot resolve world directory")?;
        ensure!(
            session.matches_root(&root),
            "session lock belongs to a different world"
        );
        let region_cache = Arc::new(Mutex::new(WorldRegionCache::default()));
        session.register_region_cache(&region_cache);
        // Register before reading level.dat so a simultaneous writer waits
        // until the reader has captured its initial metadata.
        let gate = region_cache.lock().unwrap_or_else(|e| e.into_inner());
        session.ensure_reader_available()?;
        let mut reader = Self::open_inner(&root, dimension, false)?;
        ensure!(reader.root == root, "world directory changed while opening");
        drop(gate);
        reader.region_cache = region_cache;
        reader.session_guard = Some(session);
        Ok(reader)
    }

    fn open_inner(world_dir: &Path, dimension: DimensionId, locked: bool) -> Result<Self> {
        let root = world_dir
            .canonicalize()
            .with_context(|| format!("cannot open world directory {}", world_dir.display()))?;
        ensure!(root.is_dir(), "world path is not a directory");
        let session_guard = if locked {
            Some(crate::save::WorldSessionGuard::acquire(&root)?)
        } else {
            None
        };
        crate::save_transaction::ensure_no_pending(&root)?;
        let (info, level) = anvil::read_level_document(&root)?;
        ensure!(
            info.data_version == TARGET_DATA_VERSION,
            "unsupported world DataVersion {}; expected {TARGET_DATA_VERSION}",
            info.data_version
        );
        let region_cache = Arc::new(Mutex::new(WorldRegionCache::default()));
        if let Some(session) = &session_guard {
            session.register_region_cache(&region_cache);
        }
        Ok(Self {
            info,
            level: Arc::new(level),
            dimension,
            root,
            session_guard,
            region_cache,
        })
    }

    pub fn session_guard(&self) -> Option<crate::save::WorldSessionGuard> {
        self.session_guard.clone()
    }

    /// Use a separate region-handle cache and share any held session guard.
    /// Unlocked readers still require caller coordination with writers. The
    /// level metadata remains the original snapshot; locked callers must use
    /// a current `WorldReadStamp` when combining asynchronous reads.
    pub fn fork_for_region_reads(&self) -> Result<Self> {
        let region_cache = Arc::new(Mutex::new(WorldRegionCache::default()));
        if let Some(session) = &self.session_guard {
            session.register_region_cache(&region_cache);
            session.ensure_reader_available()?;
        }
        Ok(Self {
            info: self.info.clone(),
            level: Arc::clone(&self.level),
            dimension: self.dimension.clone(),
            root: self.root.clone(),
            session_guard: self.session_guard.clone(),
            region_cache,
        })
    }

    /// Capture current level, player, clocks and selected region entries under
    /// one native writer lease. The caller must select every relevant chunk and
    /// separately coordinate the live simulation and its unsupported effects.
    pub fn capture_session_save_sources(
        &mut self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<SessionSaveSources> {
        let session = self
            .session_guard
            .clone()
            .context("session save capture requires a locked world")?;
        let stamp = session.read_stamp()?;
        let lease = session.acquire_capture()?;
        ensure!(
            stamp.is_current(),
            "world changed before session save capture"
        );

        // WorldReader retains level.dat from when it was opened. Reopen its
        // metadata under the lease so the player identity is current too.
        let fresh = Self::open_inner(&self.root, self.dimension.clone(), false)?;
        let player_uuid = fresh.singleplayer_uuid_words()?;
        let player = fresh.read_player()?;
        let statistics = fresh.read_player_statistics()?;
        let clocks = fresh.world_clocks_document()?;
        let level = Arc::clone(&fresh.level);
        let positions: Vec<_> = positions.into_iter().collect();
        let chunks = if positions.is_empty() {
            GenerationSourceSnapshot {
                session: lease.session(),
                dimension: self.dimension.clone(),
                chunks: BTreeMap::new(),
            }
        } else {
            self.capture_generation_sources_in(&lease, positions)?
        };
        ensure!(
            stamp.is_current(),
            "world changed during session save capture"
        );
        Ok(SessionSaveSources {
            level,
            player_uuid,
            player,
            statistics,
            clocks,
            chunks,
            stamp,
        })
    }

    /// Read selected terrain, entity and POI inputs under the world's session
    /// lock and an exclusive native writer lease. Cached region handles are
    /// reopened so an earlier atomic save cannot leave this capture stale.
    /// Missing entries remain distinct from malformed or unreadable entries.
    pub fn capture_generation_sources(
        &mut self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<GenerationSourceSnapshot> {
        let session = self
            .session_guard
            .clone()
            .context("generation capture requires a locked world session")?;
        let lease = session.acquire_capture()?;
        self.capture_generation_sources_in(&lease, positions)
    }

    /// Capture generator settings and selected chunk sources without allowing
    /// a native save to run between them. Generation must use both snapshots.
    pub fn capture_generation_inputs(
        &mut self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<GenerationInputSnapshot> {
        let session = self
            .session_guard
            .clone()
            .context("generation capture requires a locked world session")?;
        let lease = session.acquire_capture()?;
        self.capture_generation_inputs_in(&lease, positions)
    }

    /// Capture the generator, selected region entries, level pack selection
    /// and a private copy of the same world's packs under one writer lease.
    pub fn capture_generation_context(
        &mut self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<GenerationContextSnapshot> {
        let session = self
            .session_guard
            .clone()
            .context("generation capture requires a locked world session")?;
        let lease = session.acquire_capture()?;
        let selection = lease.data_pack_settings()?;
        let packs = lease.data_pack_snapshot()?;
        let inputs = self.capture_generation_inputs_in(&lease, positions)?;
        packs.verify()?;
        lease.verify_data_pack_source(&packs)?;
        ensure!(
            lease.data_pack_settings()? == selection,
            "world data pack selection changed during capture"
        );
        Ok(GenerationContextSnapshot {
            inputs,
            packs,
            selection,
            stamp: lease.read_stamp(),
            identity: Arc::new(()),
            revision: Arc::new(()),
        })
    }

    /// Capture additional generation sources without changing the original
    /// context. Existing terrain, entity and POI entries are reread and must
    /// still match. A caller can validate live state and attach the result
    /// later; cancellation or any mismatch leaves the context untouched.
    pub fn capture_generation_context_extension_checked(
        &mut self,
        context: &GenerationContextSnapshot,
        expected: &crate::save::WorldReadStamp,
        positions: impl IntoIterator<Item = ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<GenerationContextExtension> {
        check()?;
        let session = self
            .session_guard
            .clone()
            .context("generation extension requires a locked world session")?;
        ensure!(
            expected.belongs_to_session(&session)
                && expected.belongs_to_session(&context.inputs.sources.session)
                && expected.same_revision(&context.stamp)
                && expected.is_current(),
            "generation context belongs to another session or is stale"
        );
        ensure!(
            self.dimension == context.inputs.sources.dimension,
            "generation context belongs to another dimension"
        );
        let mut requested = BTreeSet::new();
        for position in positions {
            ensure!(
                requested.insert(position),
                "duplicate generation extension chunk"
            );
        }
        let mut all: BTreeSet<_> = context.inputs.sources.chunks.keys().copied().collect();
        all.extend(requested);
        let lease = session.acquire_capture()?;
        ensure!(
            expected.same_revision(&lease.read_stamp()) && expected.is_current(),
            "generation context became stale"
        );
        check()?;
        context.packs.verify()?;
        lease.verify_data_pack_source(&context.packs)?;
        ensure!(
            lease.data_pack_settings()? == context.selection,
            "generation data pack selection changed"
        );
        ensure!(
            context
                .inputs
                .settings
                .matches_capture(&lease.generation_settings()?),
            "generation settings changed"
        );
        let mut captured = self.capture_generation_sources_in_checked(&lease, all, &mut check)?;
        for (&position, previous) in &context.inputs.sources.chunks {
            check()?;
            let current = captured
                .chunks
                .get(&position)
                .context("existing generation source was not recaptured")?;
            for (kind, before, after) in [
                (
                    "terrain",
                    previous.terrain.as_ref().map(|value| &value.document),
                    current.terrain.as_ref().map(|value| &value.document),
                ),
                (
                    "entities",
                    previous.entities.as_ref().map(|value| &value.document),
                    current.entities.as_ref().map(|value| &value.document),
                ),
                (
                    "POI",
                    previous.poi.as_ref().map(|value| &value.document),
                    current.poi.as_ref().map(|value| &value.document),
                ),
            ] {
                ensure!(
                    same_captured_document(before, after)?,
                    "generation {kind} source changed at {}, {}",
                    position.x,
                    position.z
                );
            }
        }
        check()?;
        context.packs.verify()?;
        lease.verify_data_pack_source(&context.packs)?;
        ensure!(
            lease.data_pack_settings()? == context.selection,
            "generation data pack selection changed"
        );
        ensure!(
            context
                .inputs
                .settings
                .matches_capture(&lease.generation_settings()?),
            "generation settings changed"
        );
        ensure!(expected.is_current(), "generation context became stale");
        check()?;
        for position in context.inputs.sources.chunks.keys() {
            captured.chunks.remove(position);
        }
        Ok(GenerationContextExtension {
            identity: Arc::clone(&context.identity),
            revision: Arc::clone(&context.revision),
            stamp: expected.clone(),
            additions: captured.chunks,
        })
    }

    /// Capture the selected packs without requiring world-generation settings
    /// or reading any chunks. The caller may use the snapshot off-thread.
    pub fn capture_world_data_packs(&self) -> Result<WorldDataPackSnapshot> {
        let session = self
            .session_guard
            .clone()
            .context("data pack capture requires a locked world session")?;
        let stamp = session.read_stamp()?;
        let lease = session.acquire_capture()?;
        let selection = lease.data_pack_settings()?;
        ensure!(
            selection == self.data_pack_settings()?,
            "world data pack selection differs from the loaded level"
        );
        let packs = lease.data_pack_snapshot()?;
        packs.verify()?;
        lease.verify_data_pack_source(&packs)?;
        ensure!(
            lease.data_pack_settings()? == selection,
            "world data pack selection changed during capture"
        );
        drop(lease);
        ensure!(stamp.is_current(), "world data pack capture became stale");
        Ok(WorldDataPackSnapshot {
            packs,
            selection,
            stamp,
        })
    }

    fn capture_generation_inputs_in(
        &mut self,
        lease: &crate::save::WorldCaptureGuard,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<GenerationInputSnapshot> {
        let settings = lease.generation_settings()?;
        let sources = self.capture_generation_sources_in(lease, positions)?;
        Ok(GenerationInputSnapshot { settings, sources })
    }

    fn capture_generation_sources_in(
        &mut self,
        lease: &crate::save::WorldCaptureGuard,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<GenerationSourceSnapshot> {
        self.capture_generation_sources_in_checked(lease, positions, || Ok(()))
    }

    fn capture_generation_sources_in_checked(
        &mut self,
        lease: &crate::save::WorldCaptureGuard,
        positions: impl IntoIterator<Item = ChunkPos>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<GenerationSourceSnapshot> {
        let session = lease.session();
        ensure!(
            session.matches_root(&self.root),
            "generation capture belongs to another world"
        );
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        let terrain_dir = self.dimension.region_dir(&self.root);
        let entity_dir = self.dimension.entity_region_dir(&self.root);
        let poi_dir = self.dimension.poi_region_dir(&self.root);
        let mut chunks = BTreeMap::new();
        for position in positions {
            check()?;
            ensure!(
                !chunks.contains_key(&position),
                "duplicate generation source chunk"
            );
            let terrain = cache.read_terrain(&terrain_dir, position.x, position.z)?;
            if let Some(chunk) = &terrain {
                crate::save::validate_generation_chunk(
                    &chunk.document.value,
                    position.x,
                    position.z,
                )
                .with_context(|| {
                    format!("invalid generation terrain {}, {}", position.x, position.z)
                })?;
            }
            let entities = cache.read_entities(&entity_dir, position.x, position.z)?;
            let poi = cache.read_poi(&poi_dir, position.x, position.z)?;
            chunks.insert(
                position,
                GenerationChunkSource {
                    terrain,
                    entities,
                    poi,
                },
            );
        }
        check()?;
        ensure!(!chunks.is_empty(), "no generation source chunks");
        Ok(GenerationSourceSnapshot {
            session,
            dimension: self.dimension.clone(),
            chunks,
        })
    }

    pub fn singleplayer_uuid_words(&self) -> Result<Option<[i32; 4]>> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        let Some(uuid) = data.get("singleplayer_uuid") else {
            return Ok(None);
        };
        let parts = match uuid {
            Tag::IntArray(parts) if parts.len() == 4 => [parts[0], parts[1], parts[2], parts[3]],
            _ => bail!("singleplayer_uuid must contain four integers"),
        };
        Ok(Some(parts))
    }

    pub fn singleplayer_uuid(&self) -> Result<Option<String>> {
        let Some(parts) = self.singleplayer_uuid_words()? else {
            return Ok(None);
        };
        let mut bytes = [0u8; 16];
        for (i, part) in parts.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&part.to_be_bytes());
        }
        let hex = format!("{:032x}", u128::from_be_bytes(bytes));
        Ok(Some(format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )))
    }

    /// Read 26.3's world spawn. Missing data uses the game's default; malformed
    /// data is reported so it cannot silently select an unsafe respawn location.
    pub fn world_spawn(&self) -> Result<RespawnData> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        match data.get("spawn") {
            Some(spawn) => read_respawn_data(spawn).context("invalid world spawn"),
            None => Ok(RespawnData::default()),
        }
    }

    /// Java's shared game time is independent of daylight and world clocks.
    pub fn game_time(&self) -> Result<i64> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        Ok(data.get("Time").and_then(Tag::as_java_long).unwrap_or(0))
    }

    /// Validate the parts of level.dat needed for a lossless time-only update.
    pub fn validate_level_game_time(source: &NamedTag) -> Result<i64> {
        let Tag::Compound(root) = &source.value else {
            bail!("level root must be a compound")
        };
        ensure!(
            root.iter().filter(|(name, _)| name.matches("Data")).count() == 1,
            "level must contain exactly one Data compound"
        );
        let Tag::Compound(fields) = source.value.get("Data").context("level data is missing")?
        else {
            bail!("level Data must be a compound")
        };
        ensure!(
            fields
                .iter()
                .filter(|(name, _)| name.matches("DataVersion"))
                .count()
                == 1,
            "level must contain exactly one DataVersion"
        );
        ensure!(
            source
                .value
                .get("Data")
                .and_then(|data| data.get("DataVersion"))
                == Some(&Tag::Int(TARGET_DATA_VERSION)),
            "unsupported level DataVersion"
        );
        ensure!(
            fields
                .iter()
                .filter(|(name, _)| name.matches("Time"))
                .count()
                <= 1,
            "duplicate level Time"
        );
        match source.value.get("Data").and_then(|data| data.get("Time")) {
            None => Ok(0),
            Some(value) => value.as_java_long().context("level Time must be numeric"),
        }
    }

    /// Replace only game time, retaining every other level.dat tag.
    pub fn update_level_game_time(source: &NamedTag, time: i64) -> Result<NamedTag> {
        Self::validate_level_game_time(source)?;
        let mut document = source.clone();
        let Tag::Compound(root) = &mut document.value else {
            unreachable!()
        };
        let Tag::Compound(data) = &mut root
            .iter_mut()
            .find(|(key, _)| key.matches("Data"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        replace_clock_field(data, "Time", Tag::Long(time));
        ensure!(
            Self::validate_level_game_time(&document)? == time,
            "level time did not round-trip"
        );
        Ok(document)
    }

    fn saved_world_gen_document(&self) -> Result<Option<NamedTag>> {
        let path = self.root.join("data/minecraft/world_gen_settings.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        match document.value.get("DataVersion") {
            Some(Tag::Int(TARGET_DATA_VERSION)) => {}
            Some(Tag::Int(version)) => bail!(
                "unsupported world generation DataVersion {version}; expected {TARGET_DATA_VERSION}"
            ),
            _ => bail!("{} is missing integer DataVersion", path.display()),
        }
        Ok(Some(document))
    }

    /// Preserve the saved generator so callers can resolve its settings using
    /// the active data-pack registry before making simulation decisions.
    pub fn saved_dimension_generators(&self) -> Result<Option<BTreeMap<DimensionId, Tag>>> {
        let Some(document) = self.saved_world_gen_document()? else {
            return Ok(None);
        };
        let dimensions = document
            .value
            .get("data")
            .and_then(|data| data.get("dimensions"))
            .context("world generation data is missing dimensions")?;
        let Tag::Compound(entries) = dimensions else {
            bail!("world generation dimensions must be a compound");
        };
        let mut result = BTreeMap::new();
        for (name, stem) in entries {
            let id = DimensionId::parse(
                &String::from_utf16(&name.0).context("invalid dimension identifier")?,
            )?;
            let generator = stem
                .get("generator")
                .context("dimension generator is missing")?;
            ensure!(
                matches!(generator, Tag::Compound(_)),
                "dimension generator must be a compound"
            );
            ensure!(
                result.insert(id, generator.clone()).is_none(),
                "duplicate dimension identifier"
            );
        }
        Ok(Some(result))
    }

    /// Read the world seed from the 26.3 world-generation saved data.
    pub fn saved_world_seed(&self) -> Result<Option<i64>> {
        let Some(document) = self.saved_world_gen_document()? else {
            return Ok(None);
        };
        Ok(Some(Self::world_seed_from_document(&document)?))
    }

    /// Validate and read the seed from a captured 26.3 world-generation document.
    pub(crate) fn world_seed_from_document(document: &NamedTag) -> Result<i64> {
        let Tag::Compound(root) = &document.value else {
            bail!("world generation root must be a compound")
        };
        for name in ["DataVersion", "data"] {
            ensure!(
                root.iter().filter(|(key, _)| key.matches(name)).count() == 1,
                "missing or duplicate world generation {name}"
            );
        }
        ensure!(
            matches!(
                document.value.get("DataVersion"),
                Some(Tag::Int(TARGET_DATA_VERSION))
            ),
            "unsupported world generation DataVersion"
        );
        let data = document
            .value
            .get("data")
            .context("world generation data is missing")?;
        let Tag::Compound(entries) = data else {
            bail!("world generation data must be a compound")
        };
        let mut seeds = entries.iter().filter(|(name, _)| name.matches("seed"));
        let seed = match seeds.next() {
            Some((_, Tag::Long(value))) => *value,
            Some((_, Tag::Int(value))) => i64::from(*value),
            Some((_, Tag::Short(value))) => i64::from(*value),
            Some((_, Tag::Byte(value))) => i64::from(*value),
            Some(_) => bail!("world seed must be an integer"),
            None => bail!("world generation data is missing seed"),
        };
        ensure!(seeds.next().is_none(), "duplicate world seeds");
        Ok(seed)
    }

    /// Read the dimension/type mappings in the shared 26.3 world-generation
    /// saved data. Active data-pack dimension definitions take precedence when
    /// Java bakes its dimension registry; the caller must apply that layer.
    /// A missing file is distinct from a missing dimension entry.
    pub fn saved_dimension_types(
        &self,
    ) -> Result<Option<BTreeMap<DimensionId, SavedDimensionType>>> {
        let Some(document) = self.saved_world_gen_document()? else {
            return Ok(None);
        };
        Ok(Some(parse_saved_dimension_types(&document)?))
    }

    /// Default legacy game type used when a saved player has no own game type.
    pub fn default_game_type_id(&self) -> Result<i32> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        Ok(data.get("GameType").and_then(Tag::as_java_int).unwrap_or(0))
    }

    /// LevelSettings.parse uses the default world game type if allowCommands
    /// is absent or is not a numeric NBT value.
    pub fn allow_commands(&self) -> Result<bool> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        let default = self.default_game_type_id()? == 1;
        Ok(data
            .get("allowCommands")
            .and_then(nbt_bool)
            .unwrap_or(default))
    }

    /// Java 26.3 reads a complete `difficulty_settings` codec value or defaults
    /// the entire setting to normal, non-hardcore and unlocked.
    pub fn difficulty_settings(&self) -> Result<DifficultySettings> {
        let data = self
            .level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        let parsed = || -> Option<DifficultySettings> {
            let settings = data.get("difficulty_settings")?;
            let Tag::String(difficulty) = settings.get("difficulty")? else {
                return None;
            };
            let difficulty = match String::from_utf16(&difficulty.0).ok()?.as_str() {
                "peaceful" => Difficulty::Peaceful,
                "easy" => Difficulty::Easy,
                "normal" => Difficulty::Normal,
                "hard" => Difficulty::Hard,
                _ => return None,
            };
            let boolean = |name: &str| nbt_bool(settings.get(name)?);
            Some(DifficultySettings {
                difficulty,
                hardcore: boolean("hardcore")?,
                locked: boolean("locked")?,
            })
        };
        Ok(parsed().unwrap_or_default())
    }

    pub fn hardcore(&self) -> Result<bool> {
        Ok(self.difficulty_settings()?.hardcore)
    }

    /// Read this dimension's 26.3 ticket store, retaining unknown fields.
    /// Locked readers use a world read lease; unlocked callers must coordinate
    /// concurrent writes themselves.
    pub fn chunk_tickets(&self) -> Result<crate::chunk_tickets::SavedChunkTickets> {
        let stamp = self
            .session_guard
            .as_ref()
            .map(crate::save::WorldSessionGuard::read_stamp)
            .transpose()?;
        let _lease = stamp
            .as_ref()
            .map(crate::save::WorldReadStamp::lock_current)
            .transpose()?;
        self.read_chunk_tickets()
    }

    /// Capture tickets together with their world epoch for later attachment.
    pub fn capture_chunk_tickets(&self) -> Result<CapturedChunkTickets> {
        let session = self
            .session_guard
            .as_ref()
            .context("chunk ticket capture requires a locked world session")?;
        let stamp = session.read_stamp()?;
        let tickets = {
            let _lease = stamp.lock_current()?;
            self.read_chunk_tickets()?
        };
        Ok(CapturedChunkTickets {
            dimension: self.dimension.clone(),
            tickets,
            stamp,
        })
    }

    fn read_chunk_tickets(&self) -> Result<crate::chunk_tickets::SavedChunkTickets> {
        let path = self
            .root
            .join("dimensions")
            .join(&self.dimension.namespace)
            .join(&self.dimension.path)
            .join("data/minecraft/chunk_tickets.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return crate::chunk_tickets::SavedChunkTickets::read(None);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        crate::chunk_tickets::SavedChunkTickets::read(Some(document))
            .with_context(|| format!("invalid {}", path.display()))
    }

    /// Read this dimension's `data/minecraft/world_border.dat`. Invalid or
    /// unsupported data is an error rather than an assumed safe border.
    pub fn world_border(&self) -> Result<SavedWorldBorder> {
        let path = self
            .root
            .join("dimensions")
            .join(&self.dimension.namespace)
            .join(&self.dimension.path)
            .join("data/minecraft/world_border.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SavedWorldBorder::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        match document.value.get("DataVersion") {
            Some(Tag::Int(TARGET_DATA_VERSION)) => {}
            Some(Tag::Int(version)) => bail!(
                "unsupported world border DataVersion {version}; expected {TARGET_DATA_VERSION}"
            ),
            _ => bail!("{} is missing integer DataVersion", path.display()),
        }
        let data = document
            .value
            .get("data")
            .context("world border is missing data")?;
        ensure!(
            matches!(data, Tag::Compound(_)),
            "world border data must be a compound"
        );
        let double = |name: &str| -> Result<f64> {
            let value = data
                .get(name)
                .and_then(nbt_double)
                .with_context(|| format!("world border {name} must be a number"))?;
            ensure!(value.is_finite(), "world border {name} must be finite");
            Ok(value)
        };
        let integer = |name: &str| -> Result<i32> {
            data.get(name)
                .and_then(Tag::as_java_int)
                .with_context(|| format!("world border {name} must be an integer"))
        };
        let center_x = double("center_x")?;
        let center_z = double("center_z")?;
        ensure!(
            (-29_999_984.0..=29_999_984.0).contains(&center_x)
                && (-29_999_984.0..=29_999_984.0).contains(&center_z),
            "world border center is out of range"
        );
        Ok(SavedWorldBorder {
            center_x,
            center_z,
            damage_per_block: double("damage_per_block")?,
            safe_zone: double("safe_zone")?,
            warning_blocks: integer("warning_blocks")?,
            warning_time: integer("warning_time")?,
            size: double("size")?,
            lerp_time: data
                .get("lerp_time")
                .and_then(nbt_long)
                .context("world border lerp_time must be a number")?,
            lerp_target: double("lerp_target")?,
        })
    }

    /// Read the shared scoreboard without following links or changing the file.
    pub fn scoreboard(&self) -> Result<crate::scoreboard::Scoreboard> {
        let _cache = self
            .region_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        let mut directory = self.root.clone();
        for component in ["data", "minecraft"] {
            directory.push(component);
            if !crate::save_transaction::checked_directory(&self.root, &directory)?.1 {
                return crate::scoreboard::Scoreboard::read(None);
            }
        }
        let (path, exists) =
            crate::save_transaction::checked_target(&self.root, "data/minecraft/scoreboard.dat")?;
        if !exists {
            return crate::scoreboard::Scoreboard::read(None);
        }
        let file = File::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        crate::scoreboard::Scoreboard::read(Some(document))
    }

    /// Read the shared world random sequences without modifying the source file.
    pub fn random_sequences(&self) -> Result<crate::random_sequences::RandomSequences> {
        let path = self.root.join("data/minecraft/random_sequences.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return crate::random_sequences::RandomSequences::read(None);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        crate::random_sequences::RandomSequences::read(Some(document))
    }

    /// Read the shared clock document without modifying the original file.
    pub fn world_clocks_document(&self) -> Result<Option<NamedTag>> {
        let path = self.root.join("data/minecraft/world_clocks.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let document = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        parse_world_clocks(&document)?;
        Ok(Some(document))
    }

    /// Read shared world-clock states without modifying the original file.
    /// Clocks absent from this map are initialized to `SavedClock::default()`.
    pub fn world_clocks(&self) -> Result<BTreeMap<DimensionId, SavedClock>> {
        self.world_clocks_document()?
            .map(|document| parse_world_clocks(&document))
            .unwrap_or_else(|| Ok(BTreeMap::new()))
    }

    /// Read the shared weather document, preserving the distinction between an
    /// absent file and an existing default-valued document.
    pub fn weather_document(&self) -> Result<Option<NamedTag>> {
        let path = self.root.join("data/minecraft/weather.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let root = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        parse_weather_data(&root)?;
        Ok(Some(root))
    }

    /// The server uses a zero-initialized weather state when this file is absent.
    pub fn weather_data(&self) -> Result<SavedWeather> {
        self.weather_document()?
            .map(|document| parse_weather_data(&document))
            .unwrap_or_else(|| Ok(SavedWeather::default()))
    }

    /// Prepare a 26.3 weather document while retaining all unrelated tags.
    pub fn update_weather_document(
        source: Option<&NamedTag>,
        weather: SavedWeather,
    ) -> Result<NamedTag> {
        let mut document = if let Some(source) = source {
            parse_weather_data(source)?;
            source.clone()
        } else {
            NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("data".into(), Tag::Compound(Vec::new())),
                ]),
            }
        };
        let Tag::Compound(root) = &mut document.value else {
            unreachable!()
        };
        let Tag::Compound(data) = &mut root
            .iter_mut()
            .find(|(key, _)| key.matches("data"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        for (name, value) in [
            ("clear_weather_time", Tag::Int(weather.clear_weather_time)),
            ("rain_time", Tag::Int(weather.rain_time)),
            ("thunder_time", Tag::Int(weather.thunder_time)),
            ("raining", Tag::Byte(i8::from(weather.raining))),
            ("thundering", Tag::Byte(i8::from(weather.thundering))),
        ] {
            replace_clock_field(data, name, value);
        }
        ensure!(
            parse_weather_data(&document)? == weather,
            "weather document did not round-trip"
        );
        Ok(document)
    }

    /// Create the 26.3 clock document for an absent saved-data file.
    pub fn create_world_clock_document(
        clocks: &BTreeMap<DimensionId, SavedClock>,
    ) -> Result<NamedTag> {
        let source = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("data".into(), Tag::Compound(vec![])),
            ]),
        };
        Self::update_world_clock_document(&source, clocks)
    }

    /// Serialize updated clock states while retaining unrecognized NBT fields.
    /// The supplied map is expected to contain the complete set of loaded clocks.
    pub fn update_world_clock_document(
        source: &NamedTag,
        clocks: &BTreeMap<DimensionId, SavedClock>,
    ) -> Result<NamedTag> {
        parse_world_clocks(source)?;
        let Tag::Compound(source_fields) = &source.value else {
            unreachable!()
        };
        for key in ["DataVersion", "data"] {
            ensure!(
                source_fields
                    .iter()
                    .filter(|(name, _)| name.matches(key))
                    .count()
                    <= 1,
                "duplicate world clocks {key}"
            );
        }
        let Some(Tag::Compound(source_entries)) = source.value.get("data") else {
            unreachable!()
        };
        for (_, entry) in source_entries {
            let Tag::Compound(fields) = entry else {
                unreachable!()
            };
            for key in ["total_ticks", "partial_tick", "rate", "paused"] {
                ensure!(
                    fields.iter().filter(|(name, _)| name.matches(key)).count() <= 1,
                    "duplicate world clock {key}"
                );
            }
        }
        let mut document = source.clone();
        let Tag::Compound(root) = &mut document.value else {
            bail!("world clocks document must be a compound");
        };
        let data = root
            .iter_mut()
            .rev()
            .find(|(name, _)| name.matches("data"))
            .map(|(_, value)| value)
            .context("world clocks data is missing")?;
        let Tag::Compound(entries) = data else {
            bail!("world clocks data must be a compound");
        };
        for (id, clock) in clocks {
            ensure!(clock.rate > 0.0, "clock rate must be positive");
            let name = format!("{}:{}", id.namespace, id.path);
            let existing = entries
                .iter()
                .rev()
                .find(|(key, _)| key.matches(&name))
                .map(|(_, value)| value.clone());
            let mut fields = match existing {
                Some(Tag::Compound(fields)) => fields,
                Some(_) => bail!("clock {name} must be a compound"),
                None => Vec::new(),
            };
            replace_clock_field(&mut fields, "total_ticks", Tag::Long(clock.total_ticks));
            replace_clock_field(&mut fields, "partial_tick", Tag::Float(clock.partial_tick));
            replace_clock_field(&mut fields, "rate", Tag::Float(clock.rate));
            replace_clock_field(
                &mut fields,
                "paused",
                Tag::Byte(if clock.paused { 1 } else { 0 }),
            );
            replace_clock_field(entries, &name, Tag::Compound(fields));
        }
        parse_world_clocks(&document)?;
        Ok(document)
    }

    /// Java 26.3 stores the shared game-rule map under data/minecraft.
    pub fn fluid_game_rules(&self) -> Result<FluidGameRules> {
        let path = self.root.join("data/minecraft/game_rules.dat");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(FluidGameRules::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot open {}", path.display()));
            }
        };
        let bytes = nbt::decompress_limited(file)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let root = if bytes.starts_with(&[0x1f, 0x8b]) {
            nbt::read_gzip(bytes.as_slice())
        } else {
            nbt::read(&bytes)
        }
        .with_context(|| format!("invalid {}", path.display()))?;
        match root.value.get("DataVersion") {
            Some(Tag::Int(TARGET_DATA_VERSION)) => {}
            Some(Tag::Int(version)) => bail!(
                "unsupported game rules DataVersion {version}; expected {TARGET_DATA_VERSION}"
            ),
            _ => bail!("{} is missing integer DataVersion", path.display()),
        }
        let data = root
            .value
            .get("data")
            .context("game_rules.dat is missing data")?;
        ensure!(
            matches!(data, Tag::Compound(_)),
            "game_rules.dat data must be a compound"
        );
        let read = |name: &str, default| -> Result<bool> {
            match data
                .get(&format!("minecraft:{name}"))
                .or_else(|| data.get(name))
            {
                None => Ok(default),
                Some(value) => {
                    nbt_bool(value).with_context(|| format!("game rule {name} must be a boolean"))
                }
            }
        };
        let respawn_radius = match data
            .get("minecraft:respawn_radius")
            .or_else(|| data.get("respawn_radius"))
        {
            None => 10,
            Some(value) => {
                let radius = value
                    .as_java_int()
                    .context("respawn_radius must be a number")?;
                ensure!(radius >= 0, "respawn_radius must not be negative");
                radius
            }
        };
        let random_tick_speed = match data
            .get("minecraft:random_tick_speed")
            .or_else(|| data.get("random_tick_speed"))
        {
            None => 3,
            Some(value) => {
                let speed = value
                    .as_java_int()
                    .context("random_tick_speed must be a number")?;
                ensure!(speed >= 0, "random_tick_speed must not be negative");
                speed
            }
        };
        let fire_spread_radius_around_player = match data
            .get("minecraft:fire_spread_radius_around_player")
            .or_else(|| data.get("fire_spread_radius_around_player"))
        {
            None => 128,
            Some(value) => {
                let radius = value
                    .as_java_int()
                    .context("fire_spread_radius_around_player must be a number")?;
                ensure!(
                    radius >= -1,
                    "fire_spread_radius_around_player must be at least -1"
                );
                radius
            }
        };
        let mut rules = FluidGameRules {
            random_tick_speed,
            fire_spread_radius_around_player,
            spawn_mobs: read("spawn_mobs", true)?,
            spectators_generate_chunks: read("spectators_generate_chunks", true)?,
            advance_time: read("advance_time", true)?,
            advance_weather: read("advance_weather", true)?,
            water_source_conversion: read("water_source_conversion", true)?,
            lava_source_conversion: read("lava_source_conversion", false)?,
            block_drops: read("block_drops", true)?,
            entity_drops: read("entity_drops", true)?,
            natural_health_regeneration: read("natural_health_regeneration", true)?,
            fall_damage: read("fall_damage", true)?,
            keep_inventory: read("keep_inventory", false)?,
            immediate_respawn: read("immediate_respawn", false)?,
            show_death_messages: read("show_death_messages", true)?,
            respawn_radius,
            additional: Default::default(),
        };
        for rule in crate::game_rules::RULES {
            let Some(value) = data
                .get(&format!("minecraft:{}", rule.name))
                .or_else(|| data.get(rule.name))
            else {
                continue;
            };
            let value =
                match rule.kind {
                    crate::game_rules::RuleKind::Boolean { .. } => {
                        crate::game_rules::RuleValue::Boolean(nbt_bool(value).with_context(
                            || format!("game rule {} must be a boolean", rule.name),
                        )?)
                    }
                    crate::game_rules::RuleKind::Integer { .. } => {
                        crate::game_rules::RuleValue::Integer(
                            value.as_java_int().with_context(|| {
                                format!("game rule {} must be a number", rule.name)
                            })?,
                        )
                    }
                };
            rules.set_value(rule.name, value)?;
        }
        Ok(rules)
    }

    pub fn data_pack_settings(&self) -> Result<DataPackSettings> {
        Self::data_pack_settings_from_document(&self.level)
    }

    /// Decode pack selection from the exact level document used for capture.
    pub(crate) fn data_pack_settings_from_document(level: &NamedTag) -> Result<DataPackSettings> {
        let Tag::Compound(root) = &level.value else {
            bail!("level.dat root must be a compound")
        };
        ensure!(
            root.iter().filter(|(name, _)| name.matches("Data")).count() == 1,
            "level.dat must contain exactly one Data compound"
        );
        let data = level
            .value
            .get("Data")
            .context("level.dat is missing Data")?;
        let Tag::Compound(fields) = data else {
            bail!("level.dat Data must be a compound")
        };
        for name in ["DataPacks", "enabled_features"] {
            ensure!(
                fields.iter().filter(|(key, _)| key.matches(name)).count() <= 1,
                "duplicate {name} in level.dat"
            );
        }
        let mut result = DataPackSettings::default();
        if let Some(config) = data.get("DataPacks") {
            let Tag::Compound(packs) = config else {
                bail!("DataPacks must be a compound")
            };
            for name in ["Enabled", "Disabled"] {
                ensure!(
                    packs.iter().filter(|(key, _)| key.matches(name)).count() == 1,
                    "DataPacks must contain exactly one {name}"
                );
            }
            result.enabled = string_list(
                config
                    .get("Enabled")
                    .context("DataPacks is missing Enabled")?,
                "DataPacks.Enabled",
            )?;
            result.disabled = string_list(
                config
                    .get("Disabled")
                    .context("DataPacks is missing Disabled")?,
                "DataPacks.Disabled",
            )?;
        }
        if let Some(features) = data.get("enabled_features") {
            result.enabled_features = string_list(features, "enabled_features")?;
        }
        Ok(result)
    }

    pub fn read_player(&self) -> Result<Option<NamedTag>> {
        let Some(uuid) = self.singleplayer_uuid()? else {
            return Ok(None);
        };
        let path = self
            .root
            .join("players")
            .join("data")
            .join(format!("{uuid}.dat"));
        let file = File::open(&path)
            .with_context(|| format!("cannot open player data {}", path.display()))?;
        Ok(Some(nbt::read_gzip(file).with_context(|| {
            format!("invalid player data {}", path.display())
        })?))
    }

    /// Read the singleplayer's source-bound statistics without following links.
    /// A missing file is represented by an empty document, and is not created
    /// unless the caller later records a statistic and commits a save plan.
    pub fn read_player_statistics(&self) -> Result<Option<crate::statistics::PlayerStatistics>> {
        let Some(uuid) = self.singleplayer_uuid()? else {
            return Ok(None);
        };
        let _cache = self
            .region_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        let mut directory = self.root.clone();
        for component in ["players", "stats"] {
            directory.push(component);
            if !crate::save_transaction::checked_directory(&self.root, &directory)?.1 {
                return Ok(Some(crate::statistics::PlayerStatistics::read(None)?));
            }
        }
        let relative = Path::new("players")
            .join("stats")
            .join(format!("{uuid}.json"));
        let (path, exists) = crate::save_transaction::checked_target(
            &self.root,
            relative.to_str().context("invalid statistics path")?,
        )?;
        if !exists {
            return Ok(Some(crate::statistics::PlayerStatistics::read(None)?));
        }
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(crate::statistics::MAX_STATISTICS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(
            crate::statistics::PlayerStatistics::read(Some(&bytes))
                .with_context(|| format!("invalid player statistics {}", path.display()))?,
        ))
    }

    /// Enumerate actual saved entries without decoding chunk payloads. Missing
    /// stores are empty, while malformed region headers are reported as errors.
    pub fn saved_chunk_positions(&self, store: RegionStore) -> Result<BTreeSet<ChunkPos>> {
        // Enumeration also opens region files temporarily. Keep the same
        // reader gate as chunk decoding until every handle is closed.
        let _cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        let directory = match store {
            RegionStore::Terrain => self.dimension.region_dir(&self.root),
            RegionStore::Entities => self.dimension.entity_region_dir(&self.root),
            RegionStore::PointsOfInterest => self.dimension.poi_region_dir(&self.root),
        };
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeSet::new());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot list {}", directory.display()));
            }
        };
        let mut positions = BTreeSet::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "mca") {
                continue;
            }
            let mut region = RegionReader::open(&path)?;
            for (x, z) in region.chunk_positions()? {
                ensure!(
                    positions.insert(ChunkPos { x, z }),
                    "duplicate saved chunk ({x}, {z})"
                );
            }
        }
        Ok(positions)
    }

    pub fn read_chunk(&mut self, x: i32, z: i32) -> Result<Option<LoadedChunk>> {
        let directory = self.dimension.region_dir(&self.root);
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        cache.read_terrain(&directory, x, z)
    }

    /// Read terrain and POI together without loading the entity sidecar.
    /// Missing terrain returns None; a POI failure is retained separately so
    /// callers cannot confuse unreadable storage with an absent entry. A later
    /// session attachment still requires validation under its world read lease.
    pub fn read_chunk_with_poi(&mut self, x: i32, z: i32) -> Result<Option<ChunkWithPoiRead>> {
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        let Some(terrain) = cache.read_terrain(&self.dimension.region_dir(&self.root), x, z)? else {
            return Ok(None);
        };
        let poi = cache.read_poi(&self.dimension.poi_region_dir(&self.root), x, z);
        Ok(Some(ChunkWithPoiRead { terrain, poi }))
    }

    /// With a session lock, read terrain and both sidecars without allowing a
    /// coordinated writer between the reads. Unlocked readers require caller
    /// coordination. Missing terrain returns None; sidecar errors stay separate.
    /// Later simulation attachment must still be coordinated with saves.
    pub fn read_chunk_bundle(&mut self, x: i32, z: i32) -> Result<Option<ChunkBundleRead>> {
        self.read_chunk_bundle_inner(
            x,
            z,
            #[cfg(test)]
            || {},
        )
    }

    fn read_chunk_bundle_inner(
        &mut self,
        x: i32,
        z: i32,
        #[cfg(test)] after_terrain: impl FnOnce(),
    ) -> Result<Option<ChunkBundleRead>> {
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        let Some(terrain) = cache.read_terrain(&self.dimension.region_dir(&self.root), x, z)?
        else {
            return Ok(None);
        };
        #[cfg(test)]
        after_terrain();
        let sidecars = ChunkSidecarReads {
            entities: cache.read_entities(&self.dimension.entity_region_dir(&self.root), x, z),
            poi: cache.read_poi(&self.dimension.poi_region_dir(&self.root), x, z),
        };
        Ok(Some(ChunkBundleRead { terrain, sidecars }))
    }

    /// Retry entity and POI reads under one gate; unlocked readers still need
    /// the caller to coordinate concurrent writers.
    pub fn read_chunk_sidecars(&mut self, x: i32, z: i32) -> Result<ChunkSidecarReads> {
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        Ok(ChunkSidecarReads {
            entities: cache.read_entities(&self.dimension.entity_region_dir(&self.root), x, z),
            poi: cache.read_poi(&self.dimension.poi_region_dir(&self.root), x, z),
        })
    }

    /// A missing entity-region entry represents an empty entity chunk in 26.3.
    /// Invalid data is returned as an error so collision queries cannot assume
    /// that an unreadable chunk is empty.
    pub fn read_entity_chunk(&mut self, x: i32, z: i32) -> Result<Option<SavedEntityChunk>> {
        let directory = self.dimension.entity_region_dir(&self.root);
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        cache.read_entities(&directory, x, z)
    }

    /// Missing POI storage is distinct from a decoded empty entry: Java can
    /// populate or rebuild it when loading the corresponding terrain sections.
    pub fn read_poi_chunk(&mut self, x: i32, z: i32) -> Result<Option<SavedPoiChunk>> {
        let directory = self.dimension.poi_region_dir(&self.root);
        let mut cache = self.region_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = &self.session_guard {
            session.ensure_reader_available()?;
        }
        cache.read_poi(&directory, x, z)
    }

    pub fn read_area(&mut self, center: ChunkPos, radius: u32) -> Result<ChunkArea> {
        ensure!(
            radius <= MAX_AREA_RADIUS,
            "area radius must be at most {MAX_AREA_RADIUS} chunks"
        );
        let radius_i32 = radius as i32;
        let min_x = center
            .x
            .checked_sub(radius_i32)
            .context("chunk X range overflow")?;
        let max_x = center
            .x
            .checked_add(radius_i32)
            .context("chunk X range overflow")?;
        let min_z = center
            .z
            .checked_sub(radius_i32)
            .context("chunk Z range overflow")?;
        let max_z = center
            .z
            .checked_add(radius_i32)
            .context("chunk Z range overflow")?;
        let mut chunks = BTreeMap::new();
        let mut missing = Vec::new();
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let pos = ChunkPos { x, z };
                match self.read_chunk(x, z)? {
                    Some(chunk) => {
                        chunks.insert(pos, Arc::new(chunk));
                    }
                    None => missing.push(pos),
                }
            }
        }
        Ok(ChunkArea {
            center,
            radius,
            chunks,
            missing,
        })
    }
}

fn read_validated_region_document<T>(
    directory: &Path,
    x: i32,
    z: i32,
    regions: &mut BTreeMap<(i32, i32), RegionReader>,
    usage: &mut VecDeque<(i32, i32)>,
    decode: impl FnOnce(NamedTag) -> Result<T>,
) -> Result<Option<T>> {
    let result = read_region_document(directory, x, z, regions, usage)
        .and_then(|document| document.map(decode).transpose());
    if result.is_err() {
        let pos = (x.div_euclid(REGION_SIDE), z.div_euclid(REGION_SIDE));
        regions.remove(&pos);
        usage.retain(|cached| *cached != pos);
    }
    result
}

fn read_region_document(
    directory: &Path,
    x: i32,
    z: i32,
    regions: &mut BTreeMap<(i32, i32), RegionReader>,
    usage: &mut VecDeque<(i32, i32)>,
) -> Result<Option<NamedTag>> {
    let region_pos = (x.div_euclid(REGION_SIDE), z.div_euclid(REGION_SIDE));
    if !regions.contains_key(&region_pos) {
        let path = directory.join(format!("r.{}.{}.mca", region_pos.0, region_pos.1));
        match std::fs::metadata(&path) {
            Ok(meta) => ensure!(
                meta.is_file(),
                "region path is not a file: {}",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot access region {}", path.display()));
            }
        }
        let reader = RegionReader::open(&path)?;
        if regions.len() >= MAX_OPEN_REGIONS
            && let Some(oldest) = usage.pop_front()
        {
            regions.remove(&oldest);
        }
        regions.insert(region_pos, reader);
    }
    if let Some(index) = usage.iter().position(|pos| *pos == region_pos) {
        usage.remove(index);
    }
    usage.push_back(region_pos);
    let reader = regions.get_mut(&region_pos).context("region cache error")?;
    reader.read_chunk(x, z)
}

pub(crate) fn decode_poi_chunk(document: NamedTag, expected: ChunkPos) -> Result<SavedPoiChunk> {
    use crate::nbt::TagType;
    fn field<'a>(tag: &'a Tag, name: &str) -> Result<Option<&'a Tag>> {
        let Tag::Compound(fields) = tag else {
            bail!("POI value must be a compound")
        };
        let mut matches = fields.iter().filter(|(key, _)| key.matches(name));
        let value = matches.next().map(|(_, value)| value);
        ensure!(matches.next().is_none(), "duplicate POI field {name}");
        Ok(value)
    }
    match field(&document.value, "DataVersion")? {
        Some(Tag::Int(TARGET_DATA_VERSION)) => {}
        Some(Tag::Int(version)) => {
            bail!("unsupported POI DataVersion {version}; expected {TARGET_DATA_VERSION}")
        }
        _ => bail!("POI chunk is missing integer DataVersion"),
    }
    let Some(Tag::Compound(raw_sections)) = field(&document.value, "Sections")? else {
        bail!("POI chunk Sections must be a compound")
    };
    let mut sections = BTreeMap::new();
    let mut positions = BTreeSet::new();
    for (name, raw_section) in raw_sections {
        let key = String::from_utf16(&name.0).context("invalid POI section name")?;
        let y: i32 = key.parse().context("invalid POI section coordinate")?;
        ensure!(key == y.to_string(), "noncanonical POI section coordinate");
        let valid = field(raw_section, "Valid")?
            .and_then(nbt_bool)
            .unwrap_or(false);
        let records = match field(raw_section, "Records")? {
            Some(Tag::List {
                element_type: TagType::Compound,
                values,
            }) => values.as_slice(),
            Some(Tag::List {
                element_type: TagType::End,
                values,
            }) if values.is_empty() => values.as_slice(),
            _ => bail!("POI section Records must be a list of compounds"),
        };
        let mut decoded = Vec::with_capacity(records.len());
        for record in records {
            let coordinates = match field(record, "pos")? {
                Some(Tag::IntArray(values)) => values.clone(),
                Some(Tag::ByteArray(values)) => {
                    values.iter().map(|v| i32::from(*v as i8)).collect()
                }
                Some(Tag::LongArray(values)) => values.iter().map(|v| *v as i32).collect(),
                Some(Tag::List { values, .. }) => values
                    .iter()
                    .map(|v| v.as_java_int().context("POI position must contain numbers"))
                    .collect::<Result<Vec<_>>>()?,
                _ => bail!("POI position must be an integer sequence"),
            };
            let position: [i32; 3] = coordinates
                .try_into()
                .map_err(|_| anyhow::anyhow!("POI position must contain three coordinates"))?;
            ensure!(
                position[0].div_euclid(16) == expected.x
                    && position[2].div_euclid(16) == expected.z
                    && position[1].div_euclid(16) == y,
                "POI position does not match its chunk and section"
            );
            ensure!(positions.insert(position), "duplicate POI position");
            let Some(Tag::String(type_id)) = field(record, "type")? else {
                bail!("POI type must be a string")
            };
            let free_tickets = match field(record, "free_tickets")? {
                None => 0,
                Some(value) => value
                    .as_java_int()
                    .context("POI free_tickets must be a number")?,
            };
            decoded.push(SavedPoiRecord {
                position,
                type_id: type_id.clone(),
                free_tickets,
            });
        }
        ensure!(
            sections
                .insert(
                    y,
                    SavedPoiSection {
                        valid,
                        records: decoded
                    }
                )
                .is_none(),
            "duplicate POI section"
        );
    }
    Ok(SavedPoiChunk {
        position: expected,
        document: Arc::new(document),
        sections,
    })
}

fn validate_entity_chunk_document(
    document: &NamedTag,
    expected: ChunkPos,
) -> Result<()> {
    use crate::nbt::TagType;
    let Tag::Compound(fields) = &document.value else {
        bail!("entity chunk must be a compound");
    };
    // Java's compound map cannot retain repeated keys. Accepting an ambiguous
    // root here could select different positions or entities than Java and
    // discard data when that world is subsequently opened there.
    let mut names = BTreeSet::new();
    for (name, _) in fields {
        ensure!(
            names.insert(name.0.as_slice()),
            "entity chunk contains duplicate root field {name:?}"
        );
    }
    match document.value.get("DataVersion") {
        Some(Tag::Int(TARGET_DATA_VERSION)) => {}
        Some(Tag::Int(version)) => {
            bail!("unsupported entity chunk DataVersion {version}; expected {TARGET_DATA_VERSION}")
        }
        _ => bail!("entity chunk is missing integer DataVersion"),
    }
    let coordinates = match document.value.get("Position") {
        Some(Tag::IntArray(values)) => values.clone(),
        Some(Tag::ByteArray(values)) => values.iter().map(|v| i32::from(*v as i8)).collect(),
        Some(Tag::LongArray(values)) => values.iter().map(|v| *v as i32).collect(),
        Some(Tag::List { values, .. }) => values
            .iter()
            .map(|value| {
                value
                    .as_java_int()
                    .context("entity chunk position must contain numbers")
            })
            .collect::<Result<Vec<_>>>()?,
        _ => bail!("entity chunk position must be an integer sequence"),
    };
    ensure!(
        coordinates.as_slice() == [expected.x, expected.z],
        "entity chunk position does not match its region entry"
    );
    match document.value.get("Entities") {
        None => {}
        Some(Tag::List {
            element_type: TagType::Compound,
            values,
        }) if values.iter().all(|value| matches!(value, Tag::Compound(_))) => {}
        Some(Tag::List {
            element_type: TagType::End,
            values,
        }) if values.is_empty() => {}
        _ => bail!("entity chunk Entities must be a list of compounds"),
    }
    Ok(())
}

pub(crate) fn decode_entity_chunk(
    document: NamedTag,
    expected: ChunkPos,
) -> Result<SavedEntityChunk> {
    validate_entity_chunk_document(&document, expected)?;
    Ok(SavedEntityChunk {
        position: expected,
        document: Arc::new(document),
    })
}

pub(crate) fn decode_chunk(document: NamedTag, expected: ChunkPos) -> Result<LoadedChunk> {
    let int_field = |name| match document.value.get(name) {
        Some(Tag::Int(value)) => Ok(*value),
        _ => bail!("chunk is missing integer {name}"),
    };
    let actual = ChunkPos {
        x: int_field("xPos")?,
        z: int_field("zPos")?,
    };
    ensure!(
        actual == expected,
        "chunk coordinates ({}, {}) do not match region entry ({}, {})",
        actual.x,
        actual.z,
        expected.x,
        expected.z
    );
    let data_version = int_field("DataVersion")?;
    ensure!(
        data_version == TARGET_DATA_VERSION,
        "unsupported chunk DataVersion {data_version}; expected {TARGET_DATA_VERSION}"
    );
    let status = match document.value.get("Status") {
        Some(Tag::String(value)) => Some(value.clone()),
        None => None,
        _ => bail!("chunk Status must be a string"),
    };
    let sections = palette::decode_sections(&document.value)?;
    Ok(LoadedChunk {
        position: expected,
        data_version,
        status,
        document: Arc::new(document),
        sections,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn materialized_chunks_retain_original_preparation_fields_and_source() {
        use super::*;
        use native_world::loaded::{SavedChunkActivation, SavedChunkStructureSource};

        let position = ChunkPos { x: -2, z: 3 };
        let post = Tag::List {
            element_type: TagType::List,
            values: vec![Tag::List {
                element_type: TagType::Short,
                values: vec![Tag::Short(15), Tag::Short(15)],
            }],
        };
        let upgrade = Tag::Compound(vec![("unknown".into(), Tag::Int(7))]);
        let structures = Tag::Compound(vec![
            ("starts".into(), Tag::Compound(vec![])),
            ("References".into(), Tag::Compound(vec![])),
            ("unrecognized".into(), Tag::Long(42)),
        ]);
        let block_ticks = Tag::List {
            element_type: crate::nbt::TagType::Compound,
            values: vec![Tag::Compound(vec![
                ("i".into(), Tag::String("minecraft:sand".into())),
                ("x".into(), Tag::Int(-32)),
                ("y".into(), Tag::Int(1)),
                ("z".into(), Tag::Int(48)),
                ("t".into(), Tag::Int(3)),
                ("p".into(), Tag::Int(0)),
            ])],
        };
        let fluid_ticks = Tag::List {
            element_type: crate::nbt::TagType::End,
            values: vec![],
        };
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(position.x)),
                ("zPos".into(), Tag::Int(position.z)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                ("UpgradeData".into(), upgrade.clone()),
                ("unrelated".into(), Tag::Int(123)),
                ("structures".into(), structures.clone()),
                ("PostProcessing".into(), post.clone()),
                ("block_ticks".into(), block_ticks.clone()),
                ("fluid_ticks".into(), fluid_ticks.clone()),
            ]),
        };
        let area = ChunkArea {
            center: position,
            radius: 0,
            chunks: BTreeMap::from([(
                position,
                Arc::new(decode_chunk(document.clone(), position).unwrap()),
            )]),
            missing: vec![],
        };
        let runtime = area
            .materialize(&DimensionId::parse("overworld").unwrap())
            .unwrap();
        let pos = native_world::loaded::ChunkPos {
            x: position.x,
            z: position.z,
        };
        assert_eq!(
            runtime.saved_chunk_source(pos),
            Some(nbt::fingerprint(&document).unwrap())
        );
        let Some(SavedChunkActivation::Encoded(bytes)) = runtime.saved_chunk_activation(pos) else {
            panic!("saved preparation was not captured");
        };
        assert_eq!(
            nbt::read(bytes).unwrap().value,
            Tag::Compound(vec![
                ("UpgradeData".into(), upgrade),
                ("PostProcessing".into(), post),
                ("block_ticks".into(), block_ticks),
                ("fluid_ticks".into(), fluid_ticks),
            ])
        );
        let Some(SavedChunkStructureSource::Encoded(bytes)) =
            runtime.saved_chunk_structure_source(pos)
        else {
            panic!("saved structures were not captured");
        };
        assert_eq!(nbt::read(bytes).unwrap().value, structures);
        assert_eq!(*area.chunks[&position].document, document);

        let duplicate = Tag::Compound(vec![
            ("PostProcessing".into(), Tag::Int(0)),
            ("PostProcessing".into(), Tag::Int(1)),
        ]);
        assert_eq!(
            saved_chunk_activation_payload(&duplicate),
            SavedChunkActivation::Unavailable
        );
        for field in ["block_ticks", "fluid_ticks"] {
            let duplicate = Tag::Compound(vec![
                (field.into(), Tag::Int(0)),
                (field.into(), Tag::Int(1)),
            ]);
            assert_eq!(
                saved_chunk_activation_payload(&duplicate),
                SavedChunkActivation::Unavailable
            );
        }
        assert_eq!(
            saved_chunk_activation_payload(&Tag::Compound(vec![])),
            SavedChunkActivation::Empty
        );
        assert_eq!(
            saved_chunk_activation_payload(&Tag::Int(0)),
            SavedChunkActivation::Unavailable
        );
    }

    #[test]
    fn structure_source_distinguishes_absent_empty_and_ambiguous_data() {
        use super::*;
        use native_world::loaded::SavedChunkStructureSource;

        assert_eq!(
            saved_chunk_structure_source(&Tag::Compound(vec![])),
            SavedChunkStructureSource::Absent
        );
        let empty = Tag::Compound(vec![("structures".into(), Tag::Compound(vec![]))]);
        let SavedChunkStructureSource::Encoded(bytes) = saved_chunk_structure_source(&empty) else {
            panic!("empty structures compound was not captured");
        };
        assert_eq!(nbt::read(&bytes).unwrap().value, Tag::Compound(vec![]));
        let duplicate = Tag::Compound(vec![
            ("structures".into(), Tag::Compound(vec![])),
            ("structures".into(), Tag::Compound(vec![])),
        ]);
        let malformed = Tag::Compound(vec![(
            "structures".into(),
            Tag::Compound(vec![(
                "bad_list".into(),
                Tag::List {
                    element_type: TagType::Int,
                    values: vec![Tag::String("wrong type".into())],
                },
            )]),
        )]);
        for value in [
            duplicate,
            Tag::Compound(vec![("structures".into(), Tag::Int(1))]),
            Tag::Int(0),
            malformed,
        ] {
            assert_eq!(
                saved_chunk_structure_source(&value),
                SavedChunkStructureSource::Unavailable
            );
        }
    }

    #[test]
    fn block_entity_payload_distinguishes_empty_data_and_ambiguous_sources() {
        use super::*;
        use native_world::loaded::SavedBlockEntities;
        let empty = Tag::Compound(vec![]);
        assert_eq!(
            saved_block_entity_payload(&empty),
            SavedBlockEntities::Empty
        );
        let list = Tag::List {
            element_type: crate::nbt::TagType::Compound,
            values: vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:chest".into()),
            )])],
        };
        let chunk = Tag::Compound(vec![("block_entities".into(), list.clone())]);
        let SavedBlockEntities::Encoded(bytes) = saved_block_entity_payload(&chunk) else {
            panic!("encoded payload expected")
        };
        assert_eq!(crate::nbt::read(&bytes).unwrap().value, list);
        let duplicate = Tag::Compound(vec![
            ("block_entities".into(), list.clone()),
            ("block_entities".into(), list),
        ]);
        assert_eq!(
            saved_block_entity_payload(&duplicate),
            SavedBlockEntities::Unavailable
        );
        assert_eq!(
            saved_block_entity_payload(&Tag::Compound(vec![(
                "block_entities".into(),
                Tag::Int(1)
            )])),
            SavedBlockEntities::Unavailable
        );
    }
    use std::io::Write;

    use super::*;
    use crate::nbt::TagType;
    use flate2::{Compression, write::GzEncoder};

    fn write_gzip(path: &Path, root: &NamedTag) {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&nbt::write(root).unwrap()).unwrap();
        std::fs::write(path, encoder.finish().unwrap()).unwrap();
    }

    fn level(version: i32) -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(version)),
                    (
                        "singleplayer_uuid".into(),
                        Tag::IntArray(vec![
                            0x00112233,
                            0x44556677,
                            0x8899aabbu32 as i32,
                            0xccddeeffu32 as i32,
                        ]),
                    ),
                ]),
            )]),
        }
    }

    #[test]
    #[cfg(windows)]
    fn world_pack_capture_is_bound_to_the_loaded_level_and_lock() {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        std::fs::create_dir_all(&parent).unwrap();
        let root = tempfile::Builder::new()
            .prefix("world-packs-")
            .tempdir_in(&parent)
            .unwrap();
        write_gzip(&root.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let pack = root.path().join("datapacks/example.zip");
        std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
        std::fs::write(&pack, b"original").unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let unlocked = WorldReader::open(root.path(), dimension.clone()).unwrap();
        assert!(unlocked.capture_world_data_packs().is_err());
        drop(unlocked);
        let reader = WorldReader::open_for_session(root.path(), dimension).unwrap();
        let captured = reader.capture_world_data_packs().unwrap();
        assert!(
            captured
                .stamp()
                .belongs_to_session(&reader.session_guard().unwrap())
        );
        assert_eq!(captured.selection(), &reader.data_pack_settings().unwrap());
        let session = reader.session_guard().unwrap();
        assert_eq!(
            session.recover_interrupted().unwrap(),
            crate::save::WorldSaveRecovery::NoPending
        );
        assert!(!captured.stamp().is_current());
        let refreshed = captured.revalidate(&session).unwrap();
        assert!(refreshed.stamp().is_current());
        assert!(Arc::ptr_eq(captured.packs(), refreshed.packs()));

        let other_root = tempfile::Builder::new()
            .prefix("world-packs-other-")
            .tempdir_in(&parent)
            .unwrap();
        write_gzip(
            &other_root.path().join("level.dat"),
            &level(TARGET_DATA_VERSION),
        );
        let other = WorldReader::open_for_session(
            other_root.path(),
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        assert!(
            captured
                .revalidate(&other.session_guard().unwrap())
                .is_err()
        );

        std::fs::write(&pack, b"changed").unwrap();
        captured.packs().verify().unwrap();
        assert!(captured.packs().verify_source(root.path()).is_err());
        assert!(captured.revalidate(&session).is_err());
        std::fs::write(&pack, b"original").unwrap();
        let mut changed = level(TARGET_DATA_VERSION);
        let Tag::Compound(root_fields) = &mut changed.value else {
            unreachable!()
        };
        let Tag::Compound(data) = &mut root_fields[0].1 else {
            unreachable!()
        };
        data.push((
            "enabled_features".into(),
            Tag::List {
                element_type: TagType::String,
                values: vec![Tag::String("minecraft:trade_rebalance".into())],
            },
        ));
        write_gzip(&root.path().join("level.dat"), &changed);
        assert!(reader.capture_world_data_packs().is_err());
        assert!(captured.revalidate(&session).is_err());
    }

    #[test]
    fn random_sequences_are_read_from_shared_data_without_modification() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("the_nether").unwrap()).unwrap();
        assert!(reader.random_sequences().unwrap().source().is_none());
        let path = dir.path().join("data/minecraft/random_sequences.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("salt".into(), Tag::Int(0)),
                        (
                            "sequences".into(),
                            Tag::Compound(vec![(
                                "minecraft:example".into(),
                                Tag::Compound(vec![(
                                    "source".into(),
                                    Tag::LongArray(vec![12, 34]),
                                )]),
                            )]),
                        ),
                    ]),
                ),
            ]),
        };
        for compressed in [false, true] {
            if compressed {
                write_gzip(&path, &document)
            } else {
                std::fs::write(&path, nbt::write(&document).unwrap()).unwrap()
            }
            let original = std::fs::read(&path).unwrap();
            let loaded = reader.random_sequences().unwrap();
            assert_eq!(
                loaded.get("minecraft:example", 0).unwrap().state(),
                (12, 34)
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn weather_saved_data_reads_only_26_3_and_never_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader = WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap())
            .unwrap();
        assert_eq!(reader.weather_data().unwrap(), SavedWeather::default());
        let path = dir.path().join("data/minecraft/weather.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("clear_weather_time".into(), Tag::Int(23)),
                        ("rain_time".into(), Tag::Int(-1)),
                        ("thunder_time".into(), Tag::Int(50)),
                        ("raining".into(), Tag::Byte(1)),
                        ("thundering".into(), Tag::Byte(0)),
                        ("future".into(), Tag::String("preserve".into())),
                    ]),
                ),
            ]),
        };
        for compressed in [false, true] {
            if compressed {
                write_gzip(&path, &document)
            } else {
                std::fs::write(&path, nbt::write(&document).unwrap()).unwrap()
            }
            let before = std::fs::read(&path).unwrap();
            assert_eq!(
                reader.weather_data().unwrap(),
                SavedWeather {
                    clear_weather_time: 23,
                    rain_time: -1,
                    thunder_time: 50,
                    raining: true,
                    thundering: false
                }
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        if let Tag::Compound(fields) = &mut document.value {
            fields[0].1 = Tag::Int(TARGET_DATA_VERSION - 1);
        }
        write_gzip(&path, &document);
        assert!(reader.weather_data().is_err());
        let Tag::Compound(fields) = &mut document.value else {
            unreachable!()
        };
        fields[0].1 = Tag::Int(TARGET_DATA_VERSION);
        let Tag::Compound(data) = &mut fields[1].1 else {
            unreachable!()
        };
        data.push(("raining".into(), Tag::Byte(0)));
        write_gzip(&path, &document);
        assert!(reader.weather_data().is_err());
    }

    #[test]
    fn reads_world_clock_file_and_rejects_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert!(reader.world_clocks().unwrap().is_empty());
        let folder = dir.path().join("data/minecraft");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("world_clocks.dat");
        let file = |version, rate| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(version)),
                ("future_root".into(), Tag::String("keep me".into())),
                (
                    "data".into(),
                    Tag::Compound(vec![(
                        "example:test".into(),
                        Tag::Compound(vec![
                            ("total_ticks".into(), Tag::Long(-50)),
                            ("rate".into(), Tag::Float(rate)),
                            ("future_clock".into(), Tag::Int(81)),
                        ]),
                    )]),
                ),
            ]),
        };
        write_gzip(&path, &file(TARGET_DATA_VERSION, 2.5));
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            reader.world_clocks().unwrap()[&DimensionId::parse("example:test").unwrap()],
            SavedClock {
                total_ticks: -50,
                partial_tick: 0.0,
                rate: 2.5,
                paused: false
            }
        );
        assert_eq!(before, std::fs::read(&path).unwrap());
        let source = reader.world_clocks_document().unwrap().unwrap();
        let overworld = DimensionId::parse("overworld").unwrap();
        let updated = WorldReader::update_world_clock_document(
            &source,
            &BTreeMap::from([
                (
                    DimensionId::parse("example:test").unwrap(),
                    SavedClock {
                        total_ticks: 14,
                        partial_tick: 0.25,
                        rate: 2.5,
                        paused: true,
                    },
                ),
                (
                    overworld.clone(),
                    SavedClock {
                        total_ticks: 99,
                        ..SavedClock::default()
                    },
                ),
            ]),
        )
        .unwrap();
        assert_eq!(
            updated.value.get("future_root"),
            Some(&Tag::String("keep me".into()))
        );
        assert_eq!(
            updated
                .value
                .get("data")
                .unwrap()
                .get("example:test")
                .unwrap()
                .get("future_clock"),
            Some(&Tag::Int(81))
        );
        let saved_clocks = parse_world_clocks(&updated).unwrap();
        assert_eq!(
            saved_clocks[&DimensionId::parse("example:test").unwrap()],
            SavedClock {
                total_ticks: 14,
                partial_tick: 0.25,
                rate: 2.5,
                paused: true,
            }
        );
        assert_eq!(saved_clocks[&overworld].total_ticks, 99);
        let mut duplicate_root = source.clone();
        let Tag::Compound(fields) = &mut duplicate_root.value else {
            panic!()
        };
        fields.push(("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)));
        assert!(WorldReader::update_world_clock_document(&duplicate_root, &saved_clocks).is_err());
        let mut duplicate_clock = source.clone();
        let Tag::Compound(root) = &mut duplicate_clock.value else {
            panic!()
        };
        let Tag::Compound(entries) = &mut root
            .iter_mut()
            .find(|(name, _)| name.matches("data"))
            .unwrap()
            .1
        else {
            panic!()
        };
        let Tag::Compound(fields) = &mut entries[0].1 else {
            panic!()
        };
        fields.push(("rate".into(), Tag::Float(2.5)));
        assert!(WorldReader::update_world_clock_document(&duplicate_clock, &saved_clocks).is_err());
        write_gzip(&path, &file(TARGET_DATA_VERSION, 0.0));
        assert!(reader.world_clocks().is_err());
        write_gzip(&path, &file(1, 1.0));
        assert!(reader.world_clocks().is_err());
    }

    #[test]
    fn clock_respects_pause_and_global_time_rule() {
        let mut clock = SavedClock {
            total_ticks: 4,
            partial_tick: 0.25,
            rate: 0.5,
            paused: false,
        };
        clock.tick(false);
        assert_eq!((clock.total_ticks, clock.partial_tick), (4, 0.25));
        clock.tick(true);
        clock.tick(true);
        assert_eq!((clock.total_ticks, clock.partial_tick), (5, 0.25));
        clock.paused = true;
        clock.tick(true);
        assert_eq!((clock.total_ticks, clock.partial_tick), (5, 0.25));
    }

    #[test]
    fn dimension_paths_and_player_uuid_are_checked() {
        for id in [
            "../secret",
            "minecraft:../bad",
            "UPPER:world",
            "minecraft:a//b",
        ] {
            assert!(DimensionId::parse(id).is_err());
        }
        assert_eq!(
            DimensionId::parse("the_nether").unwrap().namespace,
            "minecraft"
        );
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(
            reader.singleplayer_uuid_words().unwrap(),
            Some([
                0x00112233,
                0x44556677,
                0x8899aabbu32 as i32,
                0xccddeeffu32 as i32,
            ])
        );
        assert_eq!(
            reader.singleplayer_uuid().unwrap().as_deref(),
            Some("00112233-4455-6677-8899-aabbccddeeff")
        );
        assert!(reader.read_player().is_err());
        let player_dir = dir.path().join("players/data");
        std::fs::create_dir_all(&player_dir).unwrap();
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("custom".into(), Tag::Int(7))]),
        };
        write_gzip(
            &player_dir.join("00112233-4455-6677-8899-aabbccddeeff.dat"),
            &player,
        );
        assert_eq!(reader.read_player().unwrap(), Some(player));
        write_gzip(&dir.path().join("level.dat"), &level(1));
        assert!(WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).is_err());
    }

    #[test]
    fn reads_player_statistics_and_rejects_unsupported_files() {
        use crate::statistics::StatisticType;
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        let absent = reader.read_player_statistics().unwrap().unwrap();
        assert!(absent.source().is_none());
        assert!(absent.draft().unwrap().is_none());
        let directory = dir.path().join("players/stats");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("00112233-4455-6677-8899-aabbccddeeff.json");
        let bytes = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":4}}}"#;
        std::fs::write(&path, bytes).unwrap();
        let captured = reader.read_player_statistics().unwrap().unwrap();
        assert_eq!(captured.source(), Some(bytes.as_slice()));
        assert_eq!(captured.value(StatisticType::Used, "shield").unwrap(), 4);
        std::fs::write(&path, br#"{"DataVersion":1,"stats":{}}"#).unwrap();
        assert!(reader.read_player_statistics().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn session_save_capture_includes_the_original_statistics() {
        use crate::statistics::StatisticType;
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let player_dir = dir.path().join("players/data");
        std::fs::create_dir_all(&player_dir).unwrap();
        write_gzip(
            &player_dir.join("00112233-4455-6677-8899-aabbccddeeff.dat"),
            &NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
            },
        );
        let stats_dir = dir.path().join("players/stats");
        std::fs::create_dir_all(&stats_dir).unwrap();
        let path = stats_dir.join("00112233-4455-6677-8899-aabbccddeeff.json");
        let original = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":4}}}"#;
        std::fs::write(&path, original).unwrap();
        let mut reader = WorldReader::open_for_session(
            dir.path(),
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        let sources = reader.capture_session_save_sources([]).unwrap();
        std::fs::write(&path, br#"{"DataVersion":5023,"stats":{}}"#).unwrap();
        let captured = sources.statistics().unwrap();
        assert_eq!(captured.source(), Some(original.as_slice()));
        assert_eq!(captured.value(StatisticType::Used, "shield").unwrap(), 4);
    }

    #[test]
    fn reads_spawn_defaults_and_rejects_unsafe_or_incomplete_positions() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(reader.world_spawn().unwrap(), RespawnData::default());
        let spawn = |dimension: &str, position: Tag, yaw: Tag, pitch: Tag| {
            Tag::Compound(vec![
                ("dimension".into(), Tag::String(dimension.into())),
                ("pos".into(), position),
                ("yaw".into(), yaw),
                ("pitch".into(), pitch),
            ])
        };
        let player = |tag: Tag| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("respawn".into(), tag)]),
        };
        let valid = spawn(
            "overworld",
            Tag::IntArray(vec![-1, 64, 2]),
            Tag::Int(180),
            Tag::Double(-90.0),
        );
        assert_eq!(
            read_player_respawn(&player(valid)).unwrap(),
            Some(PlayerRespawnConfig {
                data: RespawnData {
                    dimension: DimensionId::parse("minecraft:overworld").unwrap(),
                    position: [-1, 64, 2],
                    yaw: 180.0,
                    pitch: -90.0,
                },
                forced: false,
            })
        );
        for invalid in [
            spawn(
                "minecraft:../escape",
                Tag::IntArray(vec![0, 0, 0]),
                Tag::Int(0),
                Tag::Int(0),
            ),
            spawn(
                "overworld",
                Tag::IntArray(vec![0, 0]),
                Tag::Int(0),
                Tag::Int(0),
            ),
            spawn(
                "overworld",
                Tag::IntArray(vec![0, 0, 0]),
                Tag::Float(f32::NAN),
                Tag::Int(0),
            ),
            spawn(
                "overworld",
                Tag::IntArray(vec![0, 0, 0]),
                Tag::Int(0),
                Tag::Int(91),
            ),
        ] {
            assert!(read_player_respawn(&player(invalid)).is_err());
        }
        assert_eq!(
            read_player_respawn(&NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![])
            })
            .unwrap(),
            None
        );
    }

    #[test]
    fn reads_world_generation_dimension_types_and_rejects_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(reader.saved_dimension_types().unwrap(), None);
        let path = dir.path().join("data/minecraft/world_gen_settings.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stem = |kind: Tag| {
            Tag::Compound(vec![
                ("type".into(), kind),
                ("generator".into(), Tag::Compound(vec![])),
            ])
        };
        let file = |version, dimensions: Tag| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(version)),
                (
                    "data".into(),
                    Tag::Compound(vec![("dimensions".into(), dimensions)]),
                ),
            ]),
        };
        let dimensions = Tag::Compound(vec![
            (
                "overworld".into(),
                stem(Tag::String("minecraft:the_nether".into())),
            ),
            (
                "example:custom".into(),
                stem(Tag::Compound(vec![("height".into(), Tag::Int(256))])),
            ),
        ]);
        write_gzip(&path, &file(TARGET_DATA_VERSION, dimensions.clone()));
        let mappings = reader.saved_dimension_types().unwrap().unwrap();
        assert_eq!(
            mappings[&DimensionId::parse("minecraft:overworld").unwrap()],
            SavedDimensionType::Named(DimensionId::parse("the_nether").unwrap())
        );
        assert!(matches!(
            mappings[&DimensionId::parse("example:custom").unwrap()],
            SavedDimensionType::Inline(_)
        ));
        write_gzip(&path, &file(1, dimensions));
        assert!(reader.saved_dimension_types().is_err());
        write_gzip(
            &path,
            &file(
                TARGET_DATA_VERSION,
                Tag::Compound(vec![("overworld".into(), Tag::Compound(vec![]))]),
            ),
        );
        assert!(reader.saved_dimension_types().is_err());
        write_gzip(
            &path,
            &file(
                TARGET_DATA_VERSION,
                Tag::Compound(vec![
                    (
                        "overworld".into(),
                        stem(Tag::String("minecraft:overworld".into())),
                    ),
                    (
                        "minecraft:overworld".into(),
                        stem(Tag::String("minecraft:the_nether".into())),
                    ),
                ]),
            ),
        );
        assert!(reader.saved_dimension_types().is_err());
    }

    #[test]
    fn reads_26_3_world_seed_and_rejects_invalid_saved_data() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(reader.saved_world_seed().unwrap(), None);
        let path = dir.path().join("data/minecraft/world_gen_settings.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let document = |version, entries| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(version)),
                ("data".into(), Tag::Compound(entries)),
            ]),
        };
        for seed in [i64::MIN, -987654321, 0, i64::MAX] {
            write_gzip(
                &path,
                &document(TARGET_DATA_VERSION, vec![("seed".into(), Tag::Long(seed))]),
            );
            assert_eq!(reader.saved_world_seed().unwrap(), Some(seed));
        }
        write_gzip(
            &path,
            &document(TARGET_DATA_VERSION, vec![("seed".into(), Tag::Int(-17))]),
        );
        assert_eq!(reader.saved_world_seed().unwrap(), Some(-17));
        for entries in [
            vec![],
            vec![("seed".into(), Tag::String("bad".into()))],
            vec![("seed".into(), Tag::Long(1)), ("seed".into(), Tag::Long(2))],
        ] {
            write_gzip(&path, &document(TARGET_DATA_VERSION, entries));
            assert!(reader.saved_world_seed().is_err());
        }
        write_gzip(&path, &document(1, vec![("seed".into(), Tag::Long(1))]));
        assert!(reader.saved_world_seed().is_err());
    }

    #[test]
    fn reads_world_default_game_type_from_level_data() {
        let dir = tempfile::tempdir().unwrap();
        for (field, expected) in [
            (None, 0),
            (Some(Tag::Int(1)), 1),
            (Some(Tag::Byte(2)), 2),
            (Some(Tag::Double(3.75)), 3),
            (Some(Tag::String("creative".into())), 0),
        ] {
            let mut level = level(TARGET_DATA_VERSION);
            if let Some(field) = field {
                let Tag::Compound(root) = &mut level.value else {
                    unreachable!()
                };
                let Tag::Compound(data) = &mut root[0].1 else {
                    unreachable!()
                };
                data.push(("GameType".into(), field));
            }
            write_gzip(&dir.path().join("level.dat"), &level);
            let reader =
                WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
            assert_eq!(reader.default_game_type_id().unwrap(), expected);
        }
    }

    #[test]
    fn reads_shared_game_time_like_java_dynamic() {
        let dir = tempfile::tempdir().unwrap();
        for (field, expected) in [
            (None, 0),
            (Some(Tag::Long(i64::MAX)), i64::MAX),
            (Some(Tag::Int(-42)), -42),
            (Some(Tag::Double(19.75)), 19),
            (Some(Tag::String("invalid".into())), 0),
        ] {
            let mut document = level(TARGET_DATA_VERSION);
            if let Some(field) = field {
                let Tag::Compound(root) = &mut document.value else {
                    unreachable!()
                };
                let Tag::Compound(data) = &mut root[0].1 else {
                    unreachable!()
                };
                data.push(("Time".into(), field));
            }
            write_gzip(&dir.path().join("level.dat"), &document);
            let reader =
                WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
            assert_eq!(reader.game_time().unwrap(), expected);
        }
    }

    #[test]
    fn updating_level_time_rejects_ambiguous_or_unrecognized_data() {
        let source = level(TARGET_DATA_VERSION);
        let updated = WorldReader::update_level_game_time(&source, i64::MAX).unwrap();
        assert_eq!(
            WorldReader::validate_level_game_time(&updated).unwrap(),
            i64::MAX
        );
        let mut duplicate = source.clone();
        {
            let Tag::Compound(root) = &mut duplicate.value else {
                unreachable!()
            };
            let Tag::Compound(data) = &mut root
                .iter_mut()
                .find(|(name, _)| name.matches("Data"))
                .unwrap()
                .1
            else {
                unreachable!()
            };
            data.push(("Time".into(), Tag::Long(1)));
            data.push(("Time".into(), Tag::Long(2)));
        }
        assert!(WorldReader::update_level_game_time(&duplicate, 3).is_err());
        {
            let Tag::Compound(root) = &mut duplicate.value else {
                unreachable!()
            };
            let Tag::Compound(data) = &mut root
                .iter_mut()
                .find(|(name, _)| name.matches("Data"))
                .unwrap()
                .1
            else {
                unreachable!()
            };
            data.pop();
            data.pop();
            data.push(("Time".into(), Tag::String("unsupported".into())));
        }
        assert!(WorldReader::update_level_game_time(&duplicate, 3).is_err());
        assert!(WorldReader::update_level_game_time(&level(1), 3).is_err());
    }

    #[test]
    fn reads_allow_commands_with_world_game_type_default() {
        let dir = tempfile::tempdir().unwrap();
        for (mode, flag, expected) in [
            (0, None, false),
            (1, None, true),
            (2, None, false),
            (1, Some(Tag::Byte(0)), false),
            (0, Some(Tag::Byte(1)), true),
            (1, Some(Tag::String("invalid".into())), true),
        ] {
            let mut document = level(TARGET_DATA_VERSION);
            let Tag::Compound(root) = &mut document.value else {
                unreachable!()
            };
            let Tag::Compound(data) = &mut root[0].1 else {
                unreachable!()
            };
            data.push(("GameType".into(), Tag::Int(mode)));
            if let Some(flag) = flag {
                data.push(("allowCommands".into(), flag));
            }
            write_gzip(&dir.path().join("level.dat"), &document);
            let reader =
                WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
            assert_eq!(reader.allow_commands().unwrap(), expected);
        }
    }

    #[test]
    fn chunk_tickets_are_dimension_scoped_and_read_without_modification() {
        use crate::chunk_tickets::TicketKind;

        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let path = dir
            .path()
            .join("dimensions/minecraft/overworld/data/minecraft/chunk_tickets.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![(
                        "tickets".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![Tag::Compound(vec![
                                ("chunk_pos".into(), Tag::IntArray(vec![-3, 4])),
                                ("type".into(), Tag::String("minecraft:forced".into())),
                                ("level".into(), Tag::Int(31)),
                            ])],
                        },
                    )]),
                ),
            ]),
        };
        write_gzip(&path, &document);
        let before = std::fs::read(&path).unwrap();
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        let tickets = reader.chunk_tickets().unwrap();
        assert_eq!(tickets.entries().len(), 1);
        assert_eq!(tickets.entries()[0].position, ChunkPos { x: -3, z: 4 });
        assert_eq!(tickets.entries()[0].kind, TicketKind::Forced);
        assert_eq!(tickets.source(), Some(&document));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let other = WorldReader::open(dir.path(), DimensionId::parse("the_nether").unwrap())
            .unwrap();
        assert!(other.chunk_tickets().unwrap().entries().is_empty());
        assert!(reader.capture_chunk_tickets().is_err());
        #[cfg(windows)]
        {
            let locked = WorldReader::open_for_session(
                dir.path(),
                DimensionId::parse("overworld").unwrap(),
            )
            .unwrap();
            let guard = locked.session_guard().unwrap();
            let captured = locked.capture_chunk_tickets().unwrap();
            assert!(captured.is_current_for(&guard, locked.dimension()));
            assert!(!captured.is_current_for(&guard, other.dimension()));
            assert!(captured.lock_current_for(&guard, locked.dimension()).is_ok());
            assert!(captured.lock_current_for(&guard, other.dimension()).is_err());
            let writer = guard.acquire_write().unwrap();
            assert!(locked.chunk_tickets().is_err());
            assert!(!captured.is_current_for(&guard, locked.dimension()));
            drop(writer);
            assert!(captured.lock_current_for(&guard, locked.dimension()).is_err());
        }
        std::fs::write(&path, b"not an NBT file").unwrap();
        assert!(reader.chunk_tickets().is_err());
    }

    #[test]
    fn world_border_is_dimension_scoped_and_rejects_incomplete_data() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(reader.world_border().unwrap(), SavedWorldBorder::default());
        let path = dir
            .path()
            .join("dimensions/minecraft/overworld/data/minecraft/world_border.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let data = Tag::Compound(vec![
            ("center_x".into(), Tag::Int(5)),
            ("center_z".into(), Tag::Float(-7.5)),
            ("damage_per_block".into(), Tag::Double(0.2)),
            ("safe_zone".into(), Tag::Double(5.0)),
            ("warning_blocks".into(), Tag::Byte(4)),
            ("warning_time".into(), Tag::Int(20)),
            ("size".into(), Tag::Double(100.0)),
            ("lerp_time".into(), Tag::Long(42)),
            ("lerp_target".into(), Tag::Double(200.0)),
        ]);
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("data".into(), data),
            ]),
        };
        std::fs::write(&path, nbt::write(&document).unwrap()).unwrap();
        let border = reader.world_border().unwrap();
        assert_eq!(
            (
                border.center_x,
                border.center_z,
                border.size,
                border.lerp_time
            ),
            (5.0, -7.5, 100.0, 42)
        );
        let other =
            WorldReader::open(dir.path(), DimensionId::parse("the_nether").unwrap()).unwrap();
        assert_eq!(other.world_border().unwrap(), SavedWorldBorder::default());
        let incomplete = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("data".into(), Tag::Compound(vec![])),
            ]),
        };
        write_gzip(&path, &incomplete);
        assert!(reader.world_border().is_err());
    }

    #[test]
    fn reads_26_3_difficulty_settings_as_a_complete_value() {
        let dir = tempfile::tempdir().unwrap();
        let settings = |difficulty: &str, hardcore, locked| {
            Tag::Compound(vec![
                ("difficulty".into(), Tag::String(difficulty.into())),
                ("hardcore".into(), Tag::Byte(hardcore)),
                ("locked".into(), Tag::Byte(locked)),
            ])
        };
        for (field, expected) in [
            (None, DifficultySettings::default()),
            (
                Some(settings("hard", 1, 1)),
                DifficultySettings {
                    difficulty: Difficulty::Hard,
                    hardcore: true,
                    locked: true,
                },
            ),
            (
                Some(settings("peaceful", 0, 1)),
                DifficultySettings {
                    difficulty: Difficulty::Peaceful,
                    hardcore: false,
                    locked: true,
                },
            ),
            (
                Some(settings("unknown", 1, 1)),
                DifficultySettings::default(),
            ),
            (
                Some(Tag::Compound(vec![("hardcore".into(), Tag::Byte(1))])),
                DifficultySettings::default(),
            ),
        ] {
            let mut document = level(TARGET_DATA_VERSION);
            if let Some(field) = field {
                let Tag::Compound(root) = &mut document.value else {
                    unreachable!()
                };
                let Tag::Compound(data) = &mut root[0].1 else {
                    unreachable!()
                };
                data.push(("difficulty_settings".into(), field));
            }
            write_gzip(&dir.path().join("level.dat"), &document);
            let reader =
                WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
            assert_eq!(reader.difficulty_settings().unwrap(), expected);
            assert_eq!(reader.hardcore().unwrap(), expected.hardcore);
        }
    }

    #[test]
    fn fire_spread_radius_rejects_invalid_saved_values() {
        let directory = tempfile::tempdir().unwrap();
        write_gzip(
            &directory.path().join("level.dat"),
            &level(TARGET_DATA_VERSION),
        );
        let reader =
            WorldReader::open(directory.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        let path = directory.path().join("data/minecraft/game_rules.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for value in [Tag::Int(-2), Tag::String("not an integer".into())] {
            let root = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("fire_spread_radius_around_player".into(), value)]),
                    ),
                ]),
            };
            write_gzip(&path, &root);
            assert!(reader.fluid_game_rules().is_err());
        }
        assert!(
            FluidGameRules {
                fire_spread_radius_around_player: -2,
                ..Default::default()
            }
            .new_world_document()
            .is_err()
        );
    }

    #[test]
    fn additional_new_world_rules_are_preserved_when_read() {
        use crate::game_rules::RuleValue;
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let path = dir.path().join("data/minecraft/game_rules.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut rules = FluidGameRules::default();
        rules
            .set_value("mob_griefing", RuleValue::Boolean(false))
            .unwrap();
        rules
            .set_value("max_snow_accumulation_height", RuleValue::Integer(8))
            .unwrap();
        rules
            .set_value("random_tick_speed", RuleValue::Integer(0))
            .unwrap();
        write_gzip(&path, &rules.new_world_document().unwrap());
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(reader.fluid_game_rules().unwrap(), rules);
    }

    #[test]
    fn source_conversion_rules_use_the_26_3_saved_data_path() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(
            reader.fluid_game_rules().unwrap(),
            FluidGameRules::default()
        );
        let path = dir.path().join("data/minecraft/game_rules.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut root = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("minecraft:spawn_mobs".into(), Tag::Byte(0)),
                        ("minecraft:spectators_generate_chunks".into(), Tag::Byte(0)),
                        ("minecraft:water_source_conversion".into(), Tag::Byte(0)),
                        ("minecraft:lava_source_conversion".into(), Tag::Byte(1)),
                        ("minecraft:block_drops".into(), Tag::Byte(0)),
                        ("minecraft:entity_drops".into(), Tag::Byte(0)),
                        ("minecraft:natural_health_regeneration".into(), Tag::Byte(0)),
                        ("minecraft:fall_damage".into(), Tag::Byte(0)),
                        ("minecraft:keep_inventory".into(), Tag::Byte(1)),
                        ("minecraft:immediate_respawn".into(), Tag::Byte(1)),
                        ("minecraft:show_death_messages".into(), Tag::Byte(0)),
                        ("minecraft:respawn_radius".into(), Tag::Int(7)),
                        ("minecraft:random_tick_speed".into(), Tag::Int(9)),
                        ("minecraft:fire_spread_radius_around_player".into(), Tag::Int(-1)),
                        ("minecraft:advance_time".into(), Tag::Byte(0)),
                        ("minecraft:advance_weather".into(), Tag::Byte(0)),
                    ]),
                ),
            ]),
        };
        for compressed in [true, false] {
            if compressed {
                write_gzip(&path, &root);
            } else {
                std::fs::write(&path, nbt::write(&root).unwrap()).unwrap();
            }
            assert_eq!(
                reader.fluid_game_rules().unwrap(),
                FluidGameRules {
                    random_tick_speed: 9,
                    fire_spread_radius_around_player: -1,
                    spawn_mobs: false,
                    spectators_generate_chunks: false,
                    advance_time: false,
                    advance_weather: false,
                    water_source_conversion: false,
                    lava_source_conversion: true,
                    block_drops: false,
                    entity_drops: false,
                    natural_health_regeneration: false,
                    fall_damage: false,
                    keep_inventory: true,
                    immediate_respawn: true,
                    show_death_messages: false,
                    respawn_radius: 7,
                    ..Default::default()
                }
            );
        }
        let Tag::Compound(entries) = &mut root.value else {
            unreachable!()
        };
        entries[0].1 = Tag::Int(TARGET_DATA_VERSION - 1);
        write_gzip(&path, &root);
        assert!(
            reader
                .fluid_game_rules()
                .unwrap_err()
                .to_string()
                .contains("DataVersion")
        );
    }

    #[test]
    #[cfg(windows)]
    fn session_writer_waits_for_cached_readers_and_reopens_afterward() {
        use super::*;
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        std::fs::create_dir_all(&parent).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("cache-writer-")
            .tempdir_in(parent)
            .unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimension = DimensionId::parse("overworld").unwrap();
        let region_dir = dimension.region_dir(dir.path());
        std::fs::create_dir_all(&region_dir).unwrap();
        std::fs::write(region_dir.join("r.0.0.mca"), vec![0_u8; 8192]).unwrap();
        let mut reader = WorldReader::open_for_session(dir.path(), dimension).unwrap();
        assert!(reader.read_chunk(0, 0).unwrap().is_none());
        let mut background = reader.fork_for_region_reads().unwrap();
        assert!(!Arc::ptr_eq(&reader.region_cache, &background.region_cache));
        assert!(background.read_chunk(0, 0).unwrap().is_none());
        let session = reader.session_guard().unwrap();
        assert!(
            background
                .session_guard()
                .unwrap()
                .read_stamp()
                .unwrap()
                .belongs_to_session(&session)
        );
        let held = background.region_cache.lock().unwrap();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_session = session.clone();
        let worker = std::thread::spawn(move || {
            let writer = worker_session.acquire_write().unwrap();
            acquired_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(writer);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.ensure_reader_available().is_ok() {
            assert!(Instant::now() < deadline, "writer did not start");
            std::thread::yield_now();
        }
        assert!(acquired_rx.try_recv().is_err());
        drop(held);
        acquired_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(reader.read_chunk(0, 0).is_err());
        assert!(background.read_chunk(0, 0).is_err());
        assert!(reader.fork_for_region_reads().is_err());
        assert!(reader.saved_chunk_positions(RegionStore::Terrain).is_err());
        assert!(
            WorldReader::open_with_session(
                dir.path(),
                DimensionId::parse("overworld").unwrap(),
                session.clone(),
            )
            .is_err()
        );
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(reader.read_chunk(0, 0).unwrap().is_none());
        assert!(background.read_chunk(0, 0).unwrap().is_none());
        assert_eq!(reader.region_cache.lock().unwrap().regions.len(), 1);
        assert_eq!(background.region_cache.lock().unwrap().regions.len(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn bundled_chunk_reads_do_not_mix_data_across_a_save() {
        use super::*;
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };
        fn write_region(directory: &Path, document: &NamedTag) {
            std::fs::create_dir_all(directory).unwrap();
            let nbt = nbt::write(document).unwrap();
            assert!(nbt.len() + 5 <= 4096);
            let mut bytes = vec![0_u8; 3 * 4096];
            bytes[0..4].copy_from_slice(&((2_u32 << 8) | 1).to_be_bytes());
            bytes[8192..8196].copy_from_slice(&((nbt.len() + 1) as u32).to_be_bytes());
            bytes[8196] = 3;
            bytes[8197..8197 + nbt.len()].copy_from_slice(&nbt);
            std::fs::write(directory.join("r.0.0.mca"), bytes).unwrap();
        }
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        std::fs::create_dir_all(&parent).unwrap();
        let world = tempfile::Builder::new()
            .prefix("bundle-read-")
            .tempdir_in(parent)
            .unwrap();
        write_gzip(&world.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimension = DimensionId::parse("overworld").unwrap();
        let terrain = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(0)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
            ]),
        };
        let entity = |marker| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Position".into(), Tag::IntArray(vec![0, 0])),
                ("marker".into(), Tag::Int(marker)),
            ]),
        };
        let poi = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Sections".into(), Tag::Compound(vec![])),
            ]),
        };
        write_region(&dimension.region_dir(world.path()), &terrain);
        let entities_dir = dimension.entity_region_dir(world.path());
        write_region(&entities_dir, &entity(1));
        write_region(&dimension.poi_region_dir(world.path()), &poi);
        let mut reader = WorldReader::open_for_session(world.path(), dimension).unwrap();
        let session = reader.session_guard().unwrap();
        let (read_tx, read_rx) = mpsc::channel();
        let (continue_tx, continue_rx) = mpsc::channel();
        let read_worker = std::thread::spawn(move || {
            reader
                .read_chunk_bundle_inner(0, 0, || {
                    read_tx.send(()).unwrap();
                    continue_rx.recv().unwrap();
                })
                .unwrap()
                .unwrap()
        });
        read_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (write_tx, write_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer_session = session.clone();
        let corrupt_dir = entities_dir.clone();
        let writer = std::thread::spawn(move || {
            let guard = writer_session.acquire_write().unwrap();
            write_region(&entities_dir, &entity(2));
            write_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(guard);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.ensure_reader_available().is_ok() {
            assert!(Instant::now() < deadline, "writer did not start");
            std::thread::yield_now();
        }
        assert!(write_rx.try_recv().is_err());
        continue_tx.send(()).unwrap();
        let bundle = read_worker.join().unwrap();
        write_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            bundle
                .sidecars
                .entities
                .unwrap()
                .unwrap()
                .document
                .value
                .get("marker"),
            Some(&Tag::Int(1))
        );
        assert!(bundle.sidecars.poi.unwrap().is_some());
        release_tx.send(()).unwrap();
        writer.join().unwrap();
        std::fs::write(corrupt_dir.join("r.0.0.mca"), [1_u8, 2, 3]).unwrap();
        let mut reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
            session,
        )
        .unwrap();
        let bundle = reader.read_chunk_bundle(0, 0).unwrap().unwrap();
        assert!(bundle.sidecars.entities.is_err());
        assert!(bundle.sidecars.poi.unwrap().is_some());
        let retried = reader.read_chunk_sidecars(0, 0).unwrap();
        assert!(retried.entities.is_err());
        assert!(retried.poi.unwrap().is_some());
        let terrain_and_poi = reader.read_chunk_with_poi(0, 0).unwrap().unwrap();
        assert!(terrain_and_poi.terrain.is_full());
        assert!(terrain_and_poi.poi.unwrap().is_some());
        assert!(reader.read_chunk_with_poi(1, 0).unwrap().is_none());
        assert!(reader.read_chunk_bundle(1, 0).unwrap().is_none());
    }

    #[test]
    fn region_handles_are_bounded_and_recent_regions_remain_cached() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimension = DimensionId::parse("overworld").unwrap();
        let regions = dimension.region_dir(dir.path());
        std::fs::create_dir_all(&regions).unwrap();
        for x in 0..=MAX_OPEN_REGIONS {
            std::fs::write(regions.join(format!("r.{x}.0.mca")), vec![0u8; 8192]).unwrap();
        }
        let mut reader = WorldReader::open(dir.path(), dimension).unwrap();
        for x in 0..MAX_OPEN_REGIONS {
            assert!(reader.read_chunk((x as i32) * 32, 0).unwrap().is_none());
        }
        assert!(reader.read_chunk(0, 0).unwrap().is_none());
        assert!(
            reader
                .read_chunk((MAX_OPEN_REGIONS as i32) * 32, 0)
                .unwrap()
                .is_none()
        );
        let cache = reader.region_cache.lock().unwrap();
        assert_eq!(cache.regions.len(), MAX_OPEN_REGIONS);
        assert!(cache.regions.contains_key(&(0, 0)));
        assert!(!cache.regions.contains_key(&(1, 0)));
    }

    #[test]
    fn saved_chunk_enumeration_covers_each_dimension_store_and_rejects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let overworld = DimensionId::parse("overworld").unwrap();
        let nether = DimensionId::parse("the_nether").unwrap();
        let create = |directory: &Path, name: &str, index: usize| {
            std::fs::create_dir_all(directory).unwrap();
            let mut bytes = vec![0u8; 3 * 4096];
            bytes[index * 4..index * 4 + 4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
            std::fs::write(directory.join(name), bytes).unwrap();
        };
        create(&overworld.region_dir(dir.path()), "r.-1.0.mca", 31);
        create(
            &overworld.entity_region_dir(dir.path()),
            "r.0.-1.mca",
            31 * 32,
        );
        create(&overworld.poi_region_dir(dir.path()), "r.0.0.mca", 33);
        create(&nether.region_dir(dir.path()), "r.0.0.mca", 0);
        let mut reader = WorldReader::open(dir.path(), overworld.clone()).unwrap();
        assert_eq!(
            reader.saved_chunk_positions(RegionStore::Terrain).unwrap(),
            BTreeSet::from([ChunkPos { x: -1, z: 0 }])
        );
        assert_eq!(
            reader.saved_chunk_positions(RegionStore::Entities).unwrap(),
            BTreeSet::from([ChunkPos { x: 0, z: -1 }])
        );
        assert_eq!(
            reader
                .saved_chunk_positions(RegionStore::PointsOfInterest)
                .unwrap(),
            BTreeSet::from([ChunkPos { x: 1, z: 1 }])
        );
        reader.set_dimension(nether);
        assert_eq!(
            reader.saved_chunk_positions(RegionStore::Terrain).unwrap(),
            BTreeSet::from([ChunkPos { x: 0, z: 0 }])
        );
        assert!(
            reader
                .saved_chunk_positions(RegionStore::Entities)
                .unwrap()
                .is_empty()
        );
        reader.set_dimension(overworld.clone());
        create(&overworld.region_dir(dir.path()), "r.-01.0.mca", 31);
        assert!(reader.saved_chunk_positions(RegionStore::Terrain).is_err());
        std::fs::remove_file(overworld.region_dir(dir.path()).join("r.-01.0.mca")).unwrap();
        std::fs::write(
            overworld.region_dir(dir.path()).join("r.1.0.mca"),
            [0u8; 12],
        )
        .unwrap();
        assert!(reader.saved_chunk_positions(RegionStore::Terrain).is_err());
    }

    #[test]
    fn failed_region_reads_release_cached_handles_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimension = DimensionId::parse("overworld").unwrap();
        let write = |directory: &Path, fields: Vec<(JavaString, Tag)>, version: i32| {
            std::fs::create_dir_all(directory).unwrap();
            let mut fields = fields;
            fields.push(("DataVersion".into(), Tag::Int(version)));
            let nbt = nbt::write(&NamedTag {
                name: "".into(),
                value: Tag::Compound(fields),
            })
            .unwrap();
            let mut bytes = vec![0u8; 3 * 4096];
            bytes[..4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
            bytes[8192..8196].copy_from_slice(&((nbt.len() + 1) as u32).to_be_bytes());
            bytes[8196] = 3;
            bytes[8197..8197 + nbt.len()].copy_from_slice(&nbt);
            std::fs::write(directory.join("r.0.0.mca"), bytes).unwrap();
        };
        let terrain = vec![("xPos".into(), Tag::Int(0)), ("zPos".into(), Tag::Int(0))];
        let entities = vec![
            ("Position".into(), Tag::IntArray(vec![0, 0])),
            (
                "Entities".into(),
                Tag::List {
                    element_type: TagType::End,
                    values: vec![],
                },
            ),
        ];
        let poi = vec![("Sections".into(), Tag::Compound(vec![]))];
        let directories = [
            dimension.region_dir(dir.path()),
            dimension.entity_region_dir(dir.path()),
            dimension.poi_region_dir(dir.path()),
        ];
        for (path, fields) in directories.iter().zip([&terrain, &entities, &poi]) {
            write(path, fields.clone(), TARGET_DATA_VERSION - 1);
        }
        let mut reader = WorldReader::open(dir.path(), dimension).unwrap();
        assert!(reader.read_chunk(0, 0).is_err());
        assert!(reader.read_entity_chunk(0, 0).is_err());
        assert!(reader.read_poi_chunk(0, 0).is_err());
        {
            let cache = reader.region_cache.lock().unwrap();
            assert!(
                cache.regions.is_empty()
                    && cache.entity_regions.is_empty()
                    && cache.poi_regions.is_empty()
            );
            assert!(
                cache.region_usage.is_empty()
                    && cache.entity_region_usage.is_empty()
                    && cache.poi_region_usage.is_empty()
            );
        }
        for (path, fields) in directories.iter().zip([terrain, entities, poi]) {
            write(path, fields, TARGET_DATA_VERSION);
        }
        assert!(reader.read_chunk(0, 0).unwrap().is_some());
        assert!(reader.read_entity_chunk(0, 0).unwrap().is_some());
        assert!(reader.read_poi_chunk(0, 0).unwrap().is_some());
    }

    #[test]
    fn dimension_switch_reopens_block_and_entity_regions_at_the_same_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimensions = [
            "minecraft:overworld",
            "minecraft:the_nether",
            "minecraft:the_end",
            "example:custom/nested",
        ];
        let write_region = |directory: &Path, marker: i32, entity: bool| {
            std::fs::create_dir_all(directory).unwrap();
            let mut fields = vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("marker".into(), Tag::Int(marker)),
            ];
            if entity {
                fields.push(("Position".into(), Tag::IntArray(vec![0, 0])));
                fields.push((
                    "Entities".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: Vec::new(),
                    },
                ));
            } else {
                fields.push(("xPos".into(), Tag::Int(0)));
                fields.push(("zPos".into(), Tag::Int(0)));
            }
            let bytes = nbt::write(&NamedTag {
                name: "".into(),
                value: Tag::Compound(fields),
            })
            .unwrap();
            assert!(bytes.len() + 5 <= 4096);
            let mut region = vec![0u8; 3 * 4096];
            region[0..4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
            region[8192..8196].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
            region[8196] = 3;
            region[8197..8197 + bytes.len()].copy_from_slice(&bytes);
            let path = directory.join("r.0.0.mca");
            std::fs::write(&path, &region).unwrap();
            (path, region)
        };
        let mut files = Vec::new();
        for (marker, name) in dimensions.iter().enumerate() {
            let dimension = DimensionId::parse(name).unwrap();
            files.push(write_region(
                &dimension.region_dir(dir.path()),
                marker as i32,
                false,
            ));
            files.push(write_region(
                &dimension.entity_region_dir(dir.path()),
                marker as i32 + 10,
                true,
            ));
        }
        let mut reader =
            WorldReader::open_for_session(dir.path(), DimensionId::parse(dimensions[0]).unwrap())
                .unwrap();
        for name in dimensions.into_iter().chain(dimensions.into_iter().rev()) {
            let index = dimensions.iter().position(|item| *item == name).unwrap() as i32;
            reader.set_dimension(DimensionId::parse(name).unwrap());
            assert_eq!(reader.dimension(), &DimensionId::parse(name).unwrap());
            assert_eq!(
                reader
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
                    .document
                    .value
                    .get("marker"),
                Some(&Tag::Int(index))
            );
            assert_eq!(
                reader
                    .read_entity_chunk(0, 0)
                    .unwrap()
                    .unwrap()
                    .document
                    .value
                    .get("marker"),
                Some(&Tag::Int(index + 10))
            );
            {
                let cache = reader.region_cache.lock().unwrap();
                assert_eq!(cache.regions.len(), 1);
                assert_eq!(cache.entity_regions.len(), 1);
            }
            reader.set_dimension(DimensionId::parse(name).unwrap());
            {
                let cache = reader.region_cache.lock().unwrap();
                assert_eq!(cache.regions.len(), 1);
                assert_eq!(cache.entity_regions.len(), 1);
            }
        }
        for (path, bytes) in files {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn entity_documents_preserve_unknown_data_and_reject_wrong_locations() {
        use crate::nbt::TagType;
        let expected = ChunkPos { x: -33, z: 5 };
        let entity = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:pig".into())),
            ("unrecognized".into(), Tag::Int(42)),
        ]);
        let make = |position: Tag, entities: Tag| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Position".into(), position),
                ("Entities".into(), entities),
                ("extra".into(), Tag::String("kept".into())),
            ]),
        };
        let list = Tag::List {
            element_type: TagType::Compound,
            values: vec![entity.clone()],
        };
        let source = make(Tag::IntArray(vec![-33, 5]), list.clone());
        let decoded = decode_entity_chunk(source.clone(), expected).unwrap();
        assert_eq!(decoded.entities(), &[entity]);
        assert_eq!(*decoded.document, source);
        for invalid in [
            make(Tag::IntArray(vec![-32, 5]), list.clone()),
            make(Tag::IntArray(vec![-33]), list.clone()),
            make(Tag::String("bad".into()), list.clone()),
            make(Tag::IntArray(vec![-33, 5]), Tag::Int(1)),
        ] {
            assert!(decode_entity_chunk(invalid, expected).is_err());
        }
        let mut old = source;
        let Tag::Compound(fields) = &mut old.value else {
            unreachable!()
        };
        fields[0].1 = Tag::Int(TARGET_DATA_VERSION - 1);
        assert!(decode_entity_chunk(old, expected).is_err());
        let empty = make(
            Tag::IntArray(vec![-33, 5]),
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
        );
        assert!(
            decode_entity_chunk(empty, expected)
                .unwrap()
                .entities()
                .is_empty()
        );
    }

    #[test]
    fn entity_documents_reject_duplicate_root_fields_in_either_order() {
        let position = ChunkPos { x: -33, z: 5 };
        let fields: Vec<(crate::nbt::JavaString, Tag)> = vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            (
                "Position".into(),
                Tag::IntArray(vec![position.x, position.z]),
            ),
            (
                "Entities".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:pig".into()),
                    )])],
                },
            ),
            ("future".into(), Tag::Int(1)),
        ];
        for (index, replacement) in [
            Tag::Int(TARGET_DATA_VERSION - 1),
            Tag::IntArray(vec![0, 0]),
            Tag::List {
                element_type: TagType::End,
                values: vec![],
            },
            Tag::Int(2),
        ]
        .into_iter()
        .enumerate()
        {
            for prefix in [false, true] {
                let mut duplicated = fields.clone();
                let entry = (fields[index].0.clone(), replacement.clone());
                if prefix {
                    duplicated.insert(index, entry);
                } else {
                    duplicated.push(entry);
                }
                let document = NamedTag {
                    name: "".into(),
                    value: Tag::Compound(duplicated),
                };
                let error = decode_entity_chunk(document, position)
                    .err()
                    .expect("duplicate must fail");
                assert!(format!("{error:#}").contains("duplicate root field"));
            }
        }
    }

    #[test]
    fn poi_regions_decode_preserve_originals_and_are_dimension_scoped() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let make = |x: i32, marker: i32| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("unknown".into(), Tag::Int(marker)),
                (
                    "Sections".into(),
                    Tag::Compound(vec![(
                        "-1".into(),
                        Tag::Compound(vec![
                            ("Valid".into(), Tag::Byte(1)),
                            (
                                "Records".into(),
                                Tag::List {
                                    element_type: TagType::Compound,
                                    values: vec![Tag::Compound(vec![
                                        ("pos".into(), Tag::IntArray(vec![x, -1, 0])),
                                        ("type".into(), Tag::String("minecraft:home".into())),
                                        ("free_tickets".into(), Tag::Int(1)),
                                        ("future".into(), Tag::String("preserved".into())),
                                    ])],
                                },
                            ),
                        ]),
                    )]),
                ),
            ]),
        };
        let mut files = Vec::new();
        for (index, name) in ["overworld", "the_nether"].into_iter().enumerate() {
            let dimension = DimensionId::parse(name).unwrap();
            let directory = dimension.poi_region_dir(dir.path());
            std::fs::create_dir_all(&directory).unwrap();
            let source = make(-1, index as i32);
            let bytes = nbt::write(&source).unwrap();
            let mut region = vec![0u8; 3 * 4096];
            region[31 * 4..32 * 4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
            region[8192..8196].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
            region[8196] = 3;
            region[8197..8197 + bytes.len()].copy_from_slice(&bytes);
            let path = directory.join("r.-1.0.mca");
            std::fs::write(&path, &region).unwrap();
            files.push((path, region, source));
        }
        let mut reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert!(reader.read_poi_chunk(0, 0).unwrap().is_none());
        for (index, name) in ["overworld", "the_nether", "overworld"]
            .into_iter()
            .enumerate()
        {
            let source_index = if index == 1 { 1 } else { 0 };
            reader.set_dimension(DimensionId::parse(name).unwrap());
            let chunk = reader.read_poi_chunk(-1, 0).unwrap().unwrap();
            assert_eq!(*chunk.document, files[source_index].2);
            let section = &chunk.sections[&-1];
            assert!(section.valid);
            assert_eq!(section.records[0].position, [-1, -1, 0]);
            assert_eq!(section.records[0].type_id, "minecraft:home".into());
            assert_eq!(section.records[0].free_tickets, 1);
            assert_eq!(reader.region_cache.lock().unwrap().poi_regions.len(), 1);
        }
        for (path, bytes, _) in &files {
            assert_eq!(std::fs::read(path).unwrap(), *bytes);
        }
        assert!(decode_poi_chunk(make(0, 0), ChunkPos { x: -1, z: 0 }).is_err());
        let mut duplicate = make(-1, 0);
        let Tag::Compound(root) = &mut duplicate.value else {
            unreachable!()
        };
        root.push(("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)));
        assert!(decode_poi_chunk(duplicate, ChunkPos { x: -1, z: 0 }).is_err());

        let mut duplicate = make(-1, 0);
        let Tag::Compound(root) = &mut duplicate.value else {
            unreachable!()
        };
        let Tag::Compound(sections) = &mut root[2].1 else {
            unreachable!()
        };
        let Tag::Compound(section) = &mut sections[0].1 else {
            unreachable!()
        };
        let Tag::List { values, .. } = &mut section[1].1 else {
            unreachable!()
        };
        values.push(values[0].clone());
        assert!(decode_poi_chunk(duplicate, ChunkPos { x: -1, z: 0 }).is_err());

        let mut defaults = make(-1, 0);
        let Tag::Compound(root) = &mut defaults.value else {
            unreachable!()
        };
        let Tag::Compound(sections) = &mut root[2].1 else {
            unreachable!()
        };
        let Tag::Compound(section) = &mut sections[0].1 else {
            unreachable!()
        };
        section.remove(0);
        let Tag::List { values, .. } = &mut section[0].1 else {
            unreachable!()
        };
        let Tag::Compound(record) = &mut values[0] else {
            unreachable!()
        };
        record.retain(|(name, _)| !name.matches("free_tickets"));
        let chunk = decode_poi_chunk(defaults, ChunkPos { x: -1, z: 0 }).unwrap();
        assert!(!chunk.sections[&-1].valid);
        assert_eq!(chunk.sections[&-1].records[0].free_tickets, 0);
    }

    #[test]
    fn entity_regions_are_read_only_separate_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let dimension = DimensionId::parse("minecraft:the_nether").unwrap();
        let path = dimension.entity_region_dir(dir.path());
        std::fs::create_dir_all(&path).unwrap();
        for x in 0..=MAX_OPEN_REGIONS {
            std::fs::write(path.join(format!("r.{x}.0.mca")), vec![0u8; 8192]).unwrap();
        }
        let mut reader = WorldReader::open(dir.path(), dimension).unwrap();
        for x in 0..MAX_OPEN_REGIONS {
            assert!(
                reader
                    .read_entity_chunk((x as i32) * 32, 0)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(reader.read_entity_chunk(0, 0).unwrap().is_none());
        assert!(
            reader
                .read_entity_chunk((MAX_OPEN_REGIONS as i32) * 32, 0)
                .unwrap()
                .is_none()
        );
        {
            let cache = reader.region_cache.lock().unwrap();
            assert_eq!(cache.entity_regions.len(), MAX_OPEN_REGIONS);
            assert!(cache.entity_regions.contains_key(&(0, 0)));
            assert!(!cache.entity_regions.contains_key(&(1, 0)));
            assert!(cache.regions.is_empty());
        }
        assert_eq!(
            std::fs::read(path.join("r.0.0.mca")).unwrap(),
            vec![0u8; 8192]
        );
    }

    #[test]
    fn rejects_ambiguous_data_pack_selection() {
        let dir = tempfile::tempdir().unwrap();
        let strings = |items: &[&str]| Tag::List {
            element_type: TagType::String,
            values: items
                .iter()
                .map(|item| Tag::String((*item).into()))
                .collect(),
        };
        for duplicate in ["DataPacks", "enabled_features", "Enabled", "Disabled"] {
            let mut root = level(TARGET_DATA_VERSION);
            let Tag::Compound(entries) = &mut root.value else {
                unreachable!()
            };
            let Tag::Compound(data) = &mut entries[0].1 else {
                unreachable!()
            };
            let mut packs = vec![
                ("Enabled".into(), strings(&["vanilla"])),
                ("Disabled".into(), strings(&[])),
            ];
            if duplicate == "Enabled" {
                packs.push(("Enabled".into(), strings(&["file/missing"])));
            }
            if duplicate == "Disabled" {
                packs.push(("Disabled".into(), strings(&["file/missing"])));
            }
            data.push(("DataPacks".into(), Tag::Compound(packs)));
            if duplicate == "DataPacks" {
                data.push(("DataPacks".into(), Tag::Compound(vec![])));
            }
            if duplicate == "enabled_features" {
                data.push(("enabled_features".into(), strings(&["minecraft:vanilla"])));
                data.push((
                    "enabled_features".into(),
                    strings(&["minecraft:trade_rebalance"]),
                ));
            }
            write_gzip(&dir.path().join("level.dat"), &root);
            let reader =
                WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
            assert!(reader.data_pack_settings().is_err(), "{duplicate}");
        }
    }

    #[test]
    fn reads_saved_data_pack_selection_and_feature_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mut root = level(TARGET_DATA_VERSION);
        let Tag::Compound(entries) = &mut root.value else {
            unreachable!()
        };
        let Tag::Compound(data) = &mut entries[0].1 else {
            unreachable!()
        };
        let strings = |items: &[&str]| Tag::List {
            element_type: TagType::String,
            values: items
                .iter()
                .map(|item| Tag::String((*item).into()))
                .collect(),
        };
        data.push((
            "DataPacks".into(),
            Tag::Compound(vec![
                (
                    "Enabled".into(),
                    strings(&["vanilla", "file/alpha.zip", "file/한글"]),
                ),
                ("Disabled".into(), strings(&["file/unused"])),
            ]),
        ));
        data.push((
            "enabled_features".into(),
            strings(&["minecraft:vanilla", "minecraft:trade_rebalance"]),
        ));
        write_gzip(&dir.path().join("level.dat"), &root);
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(
            reader.data_pack_settings().unwrap(),
            DataPackSettings {
                enabled: vec![
                    "vanilla".into(),
                    "file/alpha.zip".into(),
                    "file/한글".into()
                ],
                disabled: vec!["file/unused".into()],
                enabled_features: vec![
                    "minecraft:vanilla".into(),
                    "minecraft:trade_rebalance".into()
                ],
            }
        );
        let Tag::Compound(entries) = &mut root.value else {
            unreachable!()
        };
        let Tag::Compound(data) = &mut entries[0].1 else {
            unreachable!()
        };
        data.pop();
        data.pop();
        write_gzip(&dir.path().join("level.dat"), &root);
        let reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        assert_eq!(
            reader.data_pack_settings().unwrap(),
            DataPackSettings::default()
        );
    }

    #[test]
    fn chunk_preserves_unknown_states_and_light_only_sections() {
        let block = Tag::Compound(vec![
            ("Name".into(), Tag::String("example:unfamiliar".into())),
            (
                "Properties".into(),
                Tag::Compound(vec![("shape".into(), Tag::String("north".into()))]),
            ),
        ]);
        let states = Tag::Compound(vec![(
            "palette".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![block],
            },
        )]);
        let sections = Tag::List {
            element_type: TagType::Compound,
            values: vec![
                Tag::Compound(vec![
                    ("Y".into(), Tag::Byte(-4)),
                    ("block_states".into(), states),
                    ("BlockLight".into(), Tag::ByteArray(vec![0x21; 2048])),
                ]),
                Tag::Compound(vec![
                    ("Y".into(), Tag::Byte(-5)),
                    ("SkyLight".into(), Tag::ByteArray(vec![0xff; 2048])),
                ]),
            ],
        };
        let root = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(-1)),
                ("zPos".into(), Tag::Int(-1)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                ("sections".into(), sections),
                ("unknown".into(), Tag::Long(99)),
            ]),
        };
        let loaded = decode_chunk(root.clone(), ChunkPos { x: -1, z: -1 }).unwrap();
        assert!(loaded.is_full());
        let state = loaded.block(-1, -64, -1).unwrap();
        assert!(state.name.matches("example:unfamiliar"));
        assert!(state.properties[0].1.matches("north"));
        assert_eq!(loaded.light(-16, -64, -16, false), Some(1));
        assert_eq!(loaded.light(-15, -64, -16, false), Some(2));
        assert_eq!(loaded.light(-16, -80, -16, true), Some(15));
        assert!(loaded.block(-16, -80, -16).is_none());
        assert_eq!(*loaded.document, root);
        let area = ChunkArea {
            center: ChunkPos { x: -1, z: -1 },
            radius: 0,
            chunks: BTreeMap::from([(ChunkPos { x: -1, z: -1 }, Arc::new(loaded))]),
            missing: vec![ChunkPos { x: 0, z: -1 }],
        };
        let runtime = area
            .materialize(&DimensionId::parse("example:custom").unwrap())
            .unwrap();
        assert_eq!(
            runtime.saved_chunk_source(native_world::loaded::ChunkPos { x: -1, z: -1 }),
            Some(crate::nbt::fingerprint(&root).unwrap())
        );
        let mut changed_source = root.clone();
        let Tag::Compound(fields) = &mut changed_source.value else {
            unreachable!()
        };
        fields.push(("another_unknown_field".into(), Tag::Int(1)));
        assert_ne!(
            runtime.saved_chunk_source(native_world::loaded::ChunkPos { x: -1, z: -1 }),
            Some(crate::nbt::fingerprint(&changed_source).unwrap())
        );
        let state = runtime.block(-1, -64, -1).unwrap();
        assert_eq!(state.name, "example:unfamiliar");
        assert_eq!(
            state.properties.get("shape").map(String::as_str),
            Some("north")
        );
        assert_eq!(runtime.light(-16, -80, -16, true), Some(15));
        assert!(runtime.block(-16, -80, -16).is_none());
        assert!(
            runtime
                .missing_chunks
                .contains(&native_world::loaded::ChunkPos { x: 0, z: -1 })
        );
        assert!(decode_chunk(root, ChunkPos { x: 0, z: 0 }).is_err());
    }

    #[test]
    fn omitted_block_light_requires_an_unambiguous_light_on_marker() {
        let section = Tag::Compound(vec![
            ("Y".into(), Tag::Byte(0)),
            (
                "block_states".into(),
                Tag::Compound(vec![(
                    "palette".into(),
                    Tag::List {
                        element_type: TagType::String,
                        values: vec![Tag::String("minecraft:stone".into())],
                    },
                )]),
            ),
        ]);
        for (markers, expected) in [
            (vec![], false),
            (vec![Tag::Byte(0)], false),
            (vec![Tag::Byte(1)], true),
            (vec![Tag::Int(1)], false),
            (vec![Tag::Byte(1), Tag::Byte(1)], false),
        ] {
            let mut fields = vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(0)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![section.clone()],
                    },
                ),
            ];
            fields.extend(markers.into_iter().map(|tag| ("isLightOn".into(), tag)));
            let loaded = decode_chunk(
                NamedTag {
                    name: "".into(),
                    value: Tag::Compound(fields),
                },
                ChunkPos { x: 0, z: 0 },
            )
            .unwrap();
            assert_eq!(loaded.block_light_correct(), expected);
            let area = ChunkArea {
                center: loaded.position,
                radius: 0,
                chunks: BTreeMap::from([(loaded.position, Arc::new(loaded))]),
                missing: vec![],
            };
            let world = area
                .materialize(&DimensionId::parse("overworld").unwrap())
                .unwrap();
            assert_eq!(world.light(0, 0, 0, false), expected.then_some(0));
            assert_eq!(
                world.light(0, 16, 0, false),
                None,
                "missing sections remain unknown"
            );
        }
    }

    #[test]
    fn materialized_fluid_ticks_preserve_delay_order_and_filter_foreign_chunks() {
        let tick = |id: &str, x, delay, priority| {
            Tag::Compound(vec![
                ("i".into(), Tag::String(id.into())),
                ("x".into(), Tag::Int(x)),
                ("y".into(), Tag::Int(3)),
                ("z".into(), Tag::Int(-1)),
                ("t".into(), Tag::Int(delay)),
                ("p".into(), Tag::Int(priority)),
            ])
        };
        let root = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(-1)),
                ("zPos".into(), Tag::Int(-1)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                (
                    "fluid_ticks".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![
                            tick("minecraft:water", -1, 5, -2),
                            tick("example:liquid", -16, -4, 9),
                            tick("minecraft:lava", 0, 1, 0),
                        ],
                    },
                ),
            ]),
        };
        let pos = ChunkPos { x: -1, z: -1 };
        let area = ChunkArea {
            center: pos,
            radius: 0,
            chunks: BTreeMap::from([(pos, Arc::new(decode_chunk(root.clone(), pos).unwrap()))]),
            missing: vec![],
        };
        let runtime = area
            .materialize(&DimensionId::parse("overworld").unwrap())
            .unwrap();
        let ticks = &runtime.saved_fluid_ticks[&native_world::loaded::ChunkPos { x: -1, z: -1 }];
        assert_eq!(ticks.len(), 2);
        assert_eq!(
            (
                ticks[0].fluid.as_str(),
                ticks[0].position,
                ticks[0].delay,
                ticks[0].priority
            ),
            ("minecraft:water", [-1, 3, -1], 5, -2)
        );
        assert_eq!(
            (ticks[1].fluid.as_str(), ticks[1].delay, ticks[1].priority),
            ("example:liquid", -4, 3)
        );
        assert_eq!(*area.chunks[&pos].document, root);
    }

    #[test]
    fn materialization_resolves_default_properties_without_changing_nbt() {
        let root = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(0)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("Y".into(), Tag::Byte(0)),
                            (
                                "block_states".into(),
                                Tag::Compound(vec![(
                                    "palette".into(),
                                    Tag::List {
                                        element_type: TagType::String,
                                        values: vec![Tag::String("minecraft:grass_block".into())],
                                    },
                                )]),
                            ),
                        ])],
                    },
                ),
            ]),
        };
        let pos = ChunkPos { x: 0, z: 0 };
        let area = ChunkArea {
            center: pos,
            radius: 0,
            chunks: BTreeMap::from([(pos, Arc::new(decode_chunk(root.clone(), pos).unwrap()))]),
            missing: vec![],
        };
        let dimension = DimensionId::parse("overworld").unwrap();
        let defaults = BTreeMap::from([(
            "minecraft:grass_block".to_owned(),
            BTreeMap::from([("snowy".to_owned(), "false".to_owned())]),
        )]);
        let without = area.materialize(&dimension).unwrap();
        let with = area
            .materialize_with_defaults(&dimension, &defaults)
            .unwrap();
        assert!(without.block(0, 0, 0).unwrap().properties.is_empty());
        assert_eq!(with.block(0, 0, 0).unwrap().properties["snowy"], "false");
        assert_eq!(*area.chunks[&pos].document, root);
    }

    #[test]
    fn materialization_merges_partial_properties_without_losing_unknown_blocks() {
        use crate::palette::{BlockPalette, BlockState, ChunkSection};
        let pos = ChunkPos { x: 0, z: 0 };
        let document = Arc::new(NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![]),
        });
        let chunk = LoadedChunk {
            position: pos,
            data_version: TARGET_DATA_VERSION,
            status: Some("minecraft:full".into()),
            document: Arc::clone(&document),
            sections: vec![ChunkSection {
                y: 0,
                blocks: Some(BlockPalette {
                    states: vec![
                        BlockState {
                            name: "minecraft:oak_stairs".into(),
                            properties: vec![("facing".into(), "east".into())],
                        },
                        BlockState {
                            name: "example:unknown".into(),
                            properties: vec![("custom".into(), "value".into())],
                        },
                    ],
                    indices: (0..4096).map(|index| index % 2).collect(),
                }),
                biomes: None,
                block_light: None,
                sky_light: None,
            }],
        };
        let area = ChunkArea {
            center: pos,
            radius: 0,
            chunks: BTreeMap::from([(pos, Arc::new(chunk))]),
            missing: vec![],
        };
        let defaults = BTreeMap::from([(
            "minecraft:oak_stairs".to_owned(),
            BTreeMap::from([
                ("facing".to_owned(), "north".to_owned()),
                ("half".to_owned(), "bottom".to_owned()),
                ("shape".to_owned(), "straight".to_owned()),
                ("waterlogged".to_owned(), "false".to_owned()),
            ]),
        )]);
        let dimension = DimensionId::parse("overworld").unwrap();
        let world = area
            .materialize_with_defaults(&dimension, &defaults)
            .unwrap();
        let stairs = world.block(0, 0, 0).unwrap();
        assert_eq!(stairs.properties["facing"], "east");
        assert_eq!(stairs.properties["half"], "bottom");
        assert_eq!(stairs.properties["shape"], "straight");
        assert_eq!(stairs.properties["waterlogged"], "false");
        let unknown = world.block(1, 0, 0).unwrap();
        assert_eq!(unknown.name, "example:unknown");
        assert_eq!(unknown.properties["custom"], "value");
        assert_eq!(area.chunks[&pos].document, document);
    }

    #[test]
    fn missing_chunks_and_coordinate_overflow_are_explicit() {
        let dir = tempfile::tempdir().unwrap();
        write_gzip(&dir.path().join("level.dat"), &level(TARGET_DATA_VERSION));
        let mut reader =
            WorldReader::open(dir.path(), DimensionId::parse("overworld").unwrap()).unwrap();
        let area = reader.read_area(ChunkPos { x: -1, z: -1 }, 1).unwrap();
        assert!(area.chunks.is_empty());
        assert_eq!(area.missing.len(), 9);
        assert!(reader.read_area(ChunkPos { x: i32::MAX, z: 0 }, 1).is_err());
        assert!(
            reader
                .read_area(ChunkPos { x: 0, z: 0 }, MAX_AREA_RADIUS + 1)
                .is_err()
        );
    }
}
