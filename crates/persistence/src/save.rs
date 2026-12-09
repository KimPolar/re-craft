//! Experimental, recoverable region rewrites. Gameplay changes remain gated on
//! the caller proving that all dependent world data is included.
//!
//! A whole region is copied to a same-directory staging file, checked, backed up,
//! and atomically replaced while holding the vanilla world lock. Other chunks are
//! copied byte for byte. A chunk draft can be committed only after heightmaps
//! are rebuilt and the active game registry approves every edit's external
//! effects. The game session does not use this API until its other changed
//! world data can be committed in the same transaction.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use flate2::{
    Compression,
    write::{GzEncoder, ZlibEncoder},
};
use sha2::{Digest, Sha256};

use crate::{
    anvil::{self, RegionReader},
    nbt::{self, Tag},
    palette,
    world::{DimensionId, TARGET_DATA_VERSION},
};

mod publication;
pub use publication::{
    FreshWorldPublishOutcome, FreshWorldPublishPhase, FreshWorldPublishStartError,
    FreshWorldPublishWorker,
};

const SECTOR_SIZE: u64 = 4096;
const HEADER_SIZE: u64 = 2 * SECTOR_SIZE;
const REGION_SIDE: i32 = 32;
const MAX_OFFSET: u64 = 0x00ff_ffff;

/// The registry that owns a newly generated region's chunk documents.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum FreshRegionKind {
    Terrain,
    Entities,
    Poi,
}

/// A checkpoint reached while creating an isolated new-world staging tree.
/// The corresponding operation has not started yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreshWorldStageProgress<'a> {
    Validating,
    WritingMetadata,
    WritingChunk {
        dimension: &'a DimensionId,
        kind: FreshRegionKind,
        position: crate::world::ChunkPos,
    },
    WritingExternalChunk {
        dimension: &'a DimensionId,
        kind: FreshRegionKind,
        position: crate::world::ChunkPos,
    },
    VerifyingChunk {
        dimension: &'a DimensionId,
        kind: FreshRegionKind,
        position: crate::world::ChunkPos,
    },
    VerifyingMetadata,
    Sealing,
    Finished,
}

/// Complete region data prepared in memory; this does not publish a world.
/// The caller must separately prove generation, lighting, entities, POIs,
/// and world metadata are complete before committing the staged files.
pub struct FreshRegionDraft {
    kind: FreshRegionKind,
    region_x: i32,
    region_z: i32,
    chunks: BTreeMap<crate::world::ChunkPos, (Vec<u8>, u32)>,
}

/// A compressed external chunk to publish with its staged region file.
pub struct FreshExternalChunk {
    pub position: crate::world::ChunkPos,
    pub compressed: Vec<u8>,
}

impl FreshRegionDraft {
    pub fn new(kind: FreshRegionKind, region_x: i32, region_z: i32) -> Self {
        Self {
            kind,
            region_x,
            region_z,
            chunks: BTreeMap::new(),
        }
    }

    /// Add one validated document. Empty entity and POI storage actions must
    /// be determined by the caller; this method never silently discards one.
    pub fn add(
        &mut self,
        position: crate::world::ChunkPos,
        document: &nbt::NamedTag,
        timestamp_seconds: u32,
    ) -> Result<()> {
        ensure!(
            position.x.div_euclid(REGION_SIDE) == self.region_x
                && position.z.div_euclid(REGION_SIDE) == self.region_z,
            "generated chunk is outside its region"
        );
        ensure!(
            !self.chunks.contains_key(&position),
            "duplicate generated region chunk"
        );
        match self.kind {
            FreshRegionKind::Terrain => validate_chunk(&document.value, position.x, position.z)?,
            FreshRegionKind::Entities => {
                validate_entity_document(document, position)?;
            }
            FreshRegionKind::Poi => {
                crate::world::decode_poi_chunk(document.clone(), position)?;
            }
        }
        let bytes = nbt::write(document).context("cannot encode generated region chunk")?;
        ensure!(
            bytes.len() <= nbt::MAX_NBT_BYTES,
            "generated chunk exceeds NBT limit"
        );
        self.chunks.insert(position, (bytes, timestamp_seconds));
        Ok(())
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Write to an empty read/write staging file. On any error the caller must discard
    /// it; returned external payloads belong to the same eventual transaction.
    pub fn write_staged(&self, file: &mut File) -> Result<Vec<FreshExternalChunk>> {
        self.write_staged_with(file, &mut |_| Ok(()))
    }

    fn write_staged_with(
        &self,
        file: &mut File,
        checkpoint: &mut impl FnMut(crate::world::ChunkPos) -> Result<()>,
    ) -> Result<Vec<FreshExternalChunk>> {
        ensure!(
            !self.chunks.is_empty(),
            "cannot stage an empty generated region"
        );
        ensure!(
            file.metadata()?.len() == 0,
            "generated region staging file is not empty"
        );
        file.set_len(HEADER_SIZE)?;
        let mut external = Vec::new();
        for (position, (bytes, timestamp)) in &self.chunks {
            checkpoint(*position)?;
            if let Some(compressed) =
                write_staged_chunk(file, position.x, position.z, bytes, Some(*timestamp), false)
                    .with_context(|| {
                        format!(
                            "cannot stage generated chunk ({}, {})",
                            position.x, position.z
                        )
                    })?
            {
                external.push(FreshExternalChunk {
                    position: *position,
                    compressed,
                });
            }
        }
        file.flush()?;
        Ok(external)
    }
}

/// A new world's checked metadata and region drafts. This still requires the
/// caller to validate generation, packs and every other saved-data dependency.
pub struct FreshWorldDraft {
    level: nbt::NamedTag,
    worldgen: nbt::NamedTag,
    player: nbt::NamedTag,
    uuid: [i32; 4],
    seed: i64,
    player_dimension: DimensionId,
    player_chunk: crate::world::ChunkPos,
    clocks: BTreeMap<DimensionId, crate::world::SavedClock>,
    game_rules: Option<crate::world::FluidGameRules>,
    random_sequences: Option<nbt::NamedTag>,
    regions: BTreeMap<(DimensionId, FreshRegionKind, i32, i32), FreshRegionDraft>,
}

/// A private, automatically removed staging tree. It is not a published world.
#[derive(Debug)]
pub struct FreshWorldStage {
    _directory: tempfile::TempDir,
    root: PathBuf,
    manifest: BTreeMap<PathBuf, Option<[u8; 32]>>,
    enabled_file_packs: Vec<String>,
}

/// A pre-copy failure retains the stage for retry. Once publication has begun,
/// both paths are preserved for the existing interrupted-creation recovery.
#[derive(Debug)]
pub enum FreshWorldPublishError {
    Retryable {
        error: anyhow::Error,
        stage: FreshWorldStage,
    },
    RecoveryRequired {
        error: anyhow::Error,
        staging: PathBuf,
        destination: PathBuf,
    },
}

/// Safe cancellation points before a new world reserves its destination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreshWorldPublishCheckpoint {
    /// Stage validation, including each chunk of file hashing.
    Verifying,
    /// Validation has finished; the next operation may reserve a folder.
    BeforeReservation,
}

impl FreshWorldPublishError {
    pub fn error(&self) -> &anyhow::Error {
        match self {
            Self::Retryable { error, .. } | Self::RecoveryRequired { error, .. } => error,
        }
    }
}

impl std::fmt::Display for FreshWorldPublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error())
    }
}

impl std::error::Error for FreshWorldPublishError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error().as_ref())
    }
}

impl FreshWorldStage {
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Copy the generation snapshot while checking that existing staged files
    /// have not changed. A failure invalidates this stage for publication.
    pub fn install_data_packs(
        &mut self,
        snapshot: &native_resources::datapack_snapshot::DataPackSnapshot,
    ) -> Result<()> {
        self.install_data_packs_with_checkpoint(snapshot, || Ok(()))
    }

    /// Check for cancellation during verification, copying and sealing.
    /// Any failure requires the caller to discard this stage.
    pub fn install_data_packs_with_checkpoint(
        &mut self,
        snapshot: &native_resources::datapack_snapshot::DataPackSnapshot,
        mut checkpoint: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            staged_world_manifest_with(&self.root, false, &mut checkpoint)? == self.manifest,
            "staged world changed before publication"
        );
        snapshot.copy_into_with_checkpoint(&self.root, &mut checkpoint)?;
        let updated = staged_world_manifest_with(&self.root, false, &mut checkpoint)?;
        let previous: BTreeMap<_, _> = updated
            .iter()
            .filter(|(path, _)| !path.starts_with("datapacks"))
            .map(|(path, hash)| (path.clone(), *hash))
            .collect();
        ensure!(
            previous == self.manifest,
            "staged world changed while copying data packs"
        );
        self.manifest = updated;
        self.verify_enabled_file_packs()?;
        Ok(())
    }

    #[cfg(test)]
    fn verify(&self) -> Result<()> {
        ensure!(
            staged_world_manifest(&self.root, false)? == self.manifest,
            "staged world changed before publication"
        );
        Ok(())
    }

    /// A selected file pack must be present in the sealed snapshot. Otherwise
    /// Java would reload the world with different generation and game rules.
    fn verify_enabled_file_packs(&self) -> Result<()> {
        verify_enabled_file_packs(&self.manifest, &self.enabled_file_packs)
    }

    #[cfg(test)]
    fn verify_ready(&self) -> Result<()> {
        self.verify()?;
        self.verify_enabled_file_packs()
    }

    #[cfg(windows)]
    fn verify_ready_with_checkpoint(
        &self,
        checkpoint: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            staged_world_manifest_with(&self.root, false, checkpoint)? == self.manifest,
            "staged world changed before publication"
        );
        self.verify_enabled_file_packs()
    }

    /// Reserve a Java-style folder and keep its session lock while copying.
    /// Install level.dat last, atomically and without replacing any file. The
    /// caller must independently prove the world data is complete. Validation
    /// errors retain the stage in the returned error for an explicit retry.
    pub fn publish(
        self,
        saves: &Path,
        name: &str,
        default_name: &str,
    ) -> std::result::Result<PublishedFreshWorld, FreshWorldPublishError> {
        self.publish_recoverable(saves, name, default_name)
    }

    /// Return the original stage if validation or folder reservation fails.
    /// A failure after reservation preserves paths for explicit recovery.
    /// As with `publish`, the caller must establish generation completeness.
    pub fn publish_recoverable(
        self,
        saves: &Path,
        name: &str,
        default_name: &str,
    ) -> std::result::Result<PublishedFreshWorld, FreshWorldPublishError> {
        self.publish_recoverable_with_checkpoint(saves, name, default_name, |_| Ok(()))
    }

    /// Check for cancellation while validating the stage and immediately
    /// before reserving a destination. A checkpoint failure retains the stage
    /// and creates no destination. After the final checkpoint, publication
    /// runs to completion or reports paths requiring recovery.
    pub fn publish_recoverable_with_checkpoint(
        self,
        saves: &Path,
        name: &str,
        default_name: &str,
        mut checkpoint: impl FnMut(FreshWorldPublishCheckpoint) -> Result<()>,
    ) -> std::result::Result<PublishedFreshWorld, FreshWorldPublishError> {
        #[cfg(not(windows))]
        {
            let _ = (saves, name, default_name, &mut checkpoint);
            Err(FreshWorldPublishError::Retryable {
                error: anyhow::anyhow!("world writing is currently supported only on Windows"),
                stage: self,
            })
        }
        #[cfg(windows)]
        {
            let preflight = (|| -> Result<_> {
                checkpoint(FreshWorldPublishCheckpoint::Verifying)?;
                self.verify_ready_with_checkpoint(&mut || {
                    checkpoint(FreshWorldPublishCheckpoint::Verifying)
                })?;
                let saves = saves
                    .canonicalize()
                    .context("cannot resolve saves directory")?;
                ensure!(saves.is_dir(), "saves path is not a directory");
                let staging = self._directory.path().canonicalize()?;
                ensure!(
                    staging.parent() == Some(saves.as_path()),
                    "world must be staged inside the destination saves directory"
                );
                let root = self.root.canonicalize()?;
                ensure!(
                    root.parent() == Some(staging.as_path()),
                    "staged world moved outside its staging directory"
                );
                checkpoint(FreshWorldPublishCheckpoint::BeforeReservation)?;
                Ok((saves, staging, root))
            })();
            let (saves, staging, root) = match preflight {
                Ok(value) => value,
                Err(error) => return Err(FreshWorldPublishError::Retryable { error, stage: self }),
            };
            let reserved =
                match crate::world_creation::reserve_world_folder(&saves, name, default_name) {
                    Ok(reserved) => reserved,
                    Err(error) => {
                        return Err(FreshWorldPublishError::Retryable { error, stage: self });
                    }
                };
            let result = write_fresh_creation_journal(&staging, &reserved.name, &self.manifest)
                .and_then(|()| {
                    install_fresh_world(&root, &staging, &reserved.path, &self.manifest)
                });
            if let Err(error) = result {
                let preserved = self._directory.keep();
                let error = error.context(format!(
                        "new world was not published; incomplete files remain at {}; staging files remain at {}",
                        reserved.path.display(),
                        preserved.display()
                    ));
                return Err(FreshWorldPublishError::RecoveryRequired {
                    error,
                    staging: preserved,
                    destination: reserved.path.clone(),
                });
            }
            Ok(PublishedFreshWorld {
                name: reserved.name.clone(),
                path: reserved.path.clone(),
                session: reserved.session().clone(),
            })
        }
    }
}

fn verify_enabled_file_packs(
    manifest: &BTreeMap<PathBuf, Option<[u8; 32]>>,
    enabled: &[String],
) -> Result<()> {
    use std::path::Component;
    for id in enabled.iter().filter(|id| id.starts_with("file/")) {
        let name = id
            .strip_prefix("file/")
            .context("invalid file data pack ID")?;
        let mut components = Path::new(name).components();
        ensure!(
            !name.contains(['/', '\\'])
                && matches!(components.next(), Some(Component::Normal(_)))
                && components.next().is_none(),
            "invalid enabled data pack path {id}"
        );
        let path = Path::new("datapacks").join(name);
        let present = match manifest.get(&path) {
            Some(Some(_)) => name.ends_with(".zip"),
            Some(None) => manifest
                .get(&path.join("pack.mcmeta"))
                .is_some_and(Option::is_some),
            None => false,
        };
        ensure!(
            present,
            "enabled data pack {id} is missing from the staged world"
        );
    }
    Ok(())
}

/// Published world and its still-held vanilla session lock.
pub struct PublishedFreshWorld {
    pub name: String,
    pub path: PathBuf,
    session: WorldSessionGuard,
}

impl PublishedFreshWorld {
    pub fn session(&self) -> &WorldSessionGuard {
        &self.session
    }
}

fn staged_world_manifest(
    root: &Path,
    ignore_session_lock: bool,
) -> Result<BTreeMap<PathBuf, Option<[u8; 32]>>> {
    staged_world_manifest_with(root, ignore_session_lock, &mut || Ok(()))
}

fn staged_world_manifest_with(
    root: &Path,
    ignore_session_lock: bool,
    checkpoint: &mut impl FnMut() -> Result<()>,
) -> Result<BTreeMap<PathBuf, Option<[u8; 32]>>> {
    let metadata = fs::symlink_metadata(root)?;
    ensure!(
        ordinary(&metadata) && metadata.is_dir(),
        "staged world is not an ordinary directory"
    );
    let root = root.canonicalize()?;
    let mut pending = vec![PathBuf::new()];
    let mut output = BTreeMap::new();
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(root.join(&parent))? {
            checkpoint()?;
            let entry = entry?;
            let relative = parent.join(entry.file_name());
            let path = root.join(&relative);
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                ordinary(&metadata),
                "staged world contains a link or reparse point"
            );
            ensure!(
                path.canonicalize()?.starts_with(&root),
                "staged path is outside the world"
            );
            if ignore_session_lock && relative == Path::new("session.lock") {
                ensure!(
                    metadata.is_file() && metadata.len() == 0,
                    "invalid staged session lock"
                );
                continue;
            }
            let value = if metadata.is_dir() {
                pending.push(relative.clone());
                None
            } else {
                ensure!(
                    metadata.is_file(),
                    "staged world contains an unsupported file"
                );
                Some(hash_file_with_checkpoint(&path, checkpoint)?)
            };
            ensure!(
                output.insert(relative, value).is_none(),
                "duplicate staged path"
            );
            ensure!(output.len() <= 1_000_000, "too many staged world files");
        }
    }
    Ok(output)
}

#[cfg(windows)]
const FRESH_CREATION_JOURNAL: &str = "creation.json";
#[cfg(windows)]
const MAX_FRESH_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;

// UTF-16 code units preserve Windows names that are not valid Unicode strings.
#[cfg(windows)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FreshCreationJournal {
    version: u32,
    target: String,
    entries: Vec<FreshCreationEntry>,
}

#[cfg(windows)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FreshCreationEntry {
    components: Vec<Vec<u16>>,
    hash: Option<[u8; 32]>,
}

#[cfg(windows)]
fn checked_component(component: &std::ffi::OsStr) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Component;
    let mut components = Path::new(component).components();
    ensure!(
        matches!(components.next(), Some(Component::Normal(part)) if part == component)
            && components.next().is_none()
            && !component
                .encode_wide()
                .any(|unit| unit == 0 || unit == b':' as u16),
        "invalid fresh world journal path component"
    );
    Ok(())
}

#[cfg(windows)]
fn write_fresh_creation_journal(
    staging: &Path,
    target: &str,
    manifest: &BTreeMap<PathBuf, Option<[u8; 32]>>,
) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    checked_component(target.as_ref())?;
    let mut entries = Vec::with_capacity(manifest.len());
    for (path, hash) in manifest {
        let mut components = Vec::new();
        for component in path.components() {
            let std::path::Component::Normal(part) = component else {
                anyhow::bail!("invalid staged path");
            };
            checked_component(part)?;
            components.push(part.encode_wide().collect());
        }
        ensure!(!components.is_empty(), "empty staged path");
        entries.push(FreshCreationEntry {
            components,
            hash: *hash,
        });
    }
    let bytes = serde_json::to_vec(&FreshCreationJournal {
        version: 1,
        target: target.to_owned(),
        entries,
    })?;
    ensure!(
        bytes.len() as u64 <= MAX_FRESH_JOURNAL_BYTES,
        "fresh world journal is too large"
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staging.join(FRESH_CREATION_JOURNAL))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(windows)]
fn read_fresh_creation_journal(
    staging: &Path,
) -> Result<(String, BTreeMap<PathBuf, Option<[u8; 32]>>)> {
    use std::os::windows::ffi::OsStringExt;
    let path = staging.join(FRESH_CREATION_JOURNAL);
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        ordinary(&metadata) && metadata.is_file() && metadata.len() <= MAX_FRESH_JOURNAL_BYTES,
        "invalid fresh world journal"
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FRESH_JOURNAL_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FRESH_JOURNAL_BYTES,
        "fresh world journal is too large"
    );
    let journal: FreshCreationJournal =
        serde_json::from_slice(&bytes).context("invalid fresh world journal")?;
    ensure!(
        journal.version == 1 && journal.entries.len() <= 1_000_000,
        "unsupported fresh world journal"
    );
    checked_component(journal.target.as_ref())?;
    let mut manifest = BTreeMap::new();
    for entry in journal.entries {
        ensure!(
            !entry.components.is_empty(),
            "empty fresh world journal path"
        );
        let mut path = PathBuf::new();
        for component in entry.components {
            let component = std::ffi::OsString::from_wide(&component);
            checked_component(&component)?;
            path.push(component);
        }
        ensure!(
            path != Path::new("session.lock"),
            "journal contains session lock"
        );
        ensure!(
            manifest.insert(path, entry.hash).is_none(),
            "duplicate fresh world journal path"
        );
    }
    ensure!(
        matches!(manifest.get(Path::new("level.dat")), Some(Some(_))),
        "journal is missing level.dat"
    );
    for path in manifest.keys() {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            ensure!(
                manifest.get(parent) == Some(&None),
                "journal is missing a parent directory"
            );
        }
    }
    Ok((journal.target, manifest))
}

/// Resume a recognized interrupted publication, without replacing existing data.
/// The staging directory is retained after recovery for explicit inspection.
#[cfg(windows)]
pub fn recover_fresh_world(saves: &Path, staging: &Path) -> Result<PublishedFreshWorld> {
    let saves = saves
        .canonicalize()
        .context("cannot resolve saves directory")?;
    let metadata = fs::symlink_metadata(staging)?;
    ensure!(
        ordinary(&metadata) && metadata.is_dir(),
        "invalid fresh world staging directory"
    );
    let staging = staging.canonicalize()?;
    ensure!(
        staging.parent() == Some(saves.as_path())
            && staging
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".re-craft-world-")),
        "fresh world staging directory is outside saves"
    );
    let (name, manifest) = read_fresh_creation_journal(&staging)?;
    let root = staging.join("world");
    let root_metadata = fs::symlink_metadata(&root)?;
    ensure!(
        ordinary(&root_metadata)
            && root_metadata.is_dir()
            && root.canonicalize()?.parent() == Some(staging.as_path()),
        "invalid staged world directory"
    );
    ensure!(
        staged_world_manifest(&root, false)? == manifest,
        "staged world changed before recovery"
    );
    let reader =
        crate::world::WorldReader::open(&root, DimensionId::parse("minecraft:overworld")?)?;
    verify_enabled_file_packs(&manifest, &reader.data_pack_settings()?.enabled)?;
    drop(reader);
    let target = saves.join(&name);
    let target_metadata = fs::symlink_metadata(&target)?;
    ensure!(
        ordinary(&target_metadata) && target_metadata.is_dir(),
        "invalid destination world directory"
    );
    let target = target.canonicalize()?;
    ensure!(
        target.parent() == Some(saves.as_path()) && target != staging,
        "invalid destination world path"
    );
    let session = WorldSessionGuard::acquire(&target).context("cannot lock destination world")?;
    install_fresh_world(&root, &staging, &target, &manifest)?;
    Ok(PublishedFreshWorld {
        name,
        path: target,
        session,
    })
}

#[cfg(windows)]
fn install_fresh_world(
    root: &Path,
    staging: &Path,
    target: &Path,
    manifest: &BTreeMap<PathBuf, Option<[u8; 32]>>,
) -> Result<()> {
    ensure!(
        staged_world_manifest(root, false)? == *manifest,
        "staged world changed before publication"
    );
    let actual = staged_world_manifest(target, true)?;
    for (path, hash) in &actual {
        ensure!(
            manifest.get(path) == Some(hash),
            "destination contains changed or unexpected files"
        );
    }
    if actual.contains_key(Path::new("level.dat")) {
        ensure!(actual == *manifest, "published world is incomplete");
        return Ok(());
    }
    let mut directories: Vec<_> = manifest
        .iter()
        .filter_map(|(path, hash)| hash.is_none().then_some(path))
        .collect();
    directories.sort_by_key(|path| path.components().count());
    for directory in directories {
        if !actual.contains_key(directory) {
            fs::create_dir(target.join(directory))?;
        }
    }
    for (path, hash) in manifest {
        if let Some(hash) = hash
            && path != Path::new("level.dat")
            && !actual.contains_key(path)
        {
            copy_new_verified(&root.join(path), &target.join(path), staging, *hash)?;
        }
    }
    let expected_level = manifest
        .get(Path::new("level.dat"))
        .and_then(|entry| *entry)
        .context("staged level.dat is missing")?;
    let mut expected = manifest.clone();
    expected.remove(Path::new("level.dat"));
    ensure!(
        staged_world_manifest(target, true)? == expected,
        "new world files changed before publication"
    );
    ensure!(
        staged_world_manifest(root, false)? == *manifest,
        "staged world changed before publication"
    );
    copy_new_verified(
        &root.join("level.dat"),
        &target.join("level.dat"),
        staging,
        expected_level,
    )
    .context("cannot publish level.dat")?;
    Ok(())
}

#[cfg(windows)]
fn copy_new_verified(
    source: &Path,
    target: &Path,
    staging: &Path,
    expected: [u8; 32],
) -> Result<()> {
    let mut input = File::open(source)?;
    let mut output = tempfile::Builder::new()
        .prefix(".re-craft-copy-")
        .tempfile_in(staging)?;
    std::io::copy(&mut input, output.as_file_mut())?;
    output.as_file_mut().sync_all()?;
    ensure!(
        hash_file(output.path())? == expected,
        "new world file differs from its staged source"
    );
    output
        .persist_noclobber(target)
        .map_err(|error| error.error)?;
    Ok(())
}

impl FreshWorldDraft {
    pub fn new(
        level: nbt::NamedTag,
        worldgen: nbt::NamedTag,
        player: nbt::NamedTag,
        uuid: [i32; 4],
        seed: i64,
        clocks: BTreeMap<DimensionId, crate::world::SavedClock>,
    ) -> Result<Self> {
        crate::world::WorldReader::validate_level_game_time(&level)?;
        ensure!(
            crate::world::WorldReader::world_seed_from_document(&worldgen)? == seed,
            "world generation seed differs from the generated world"
        );
        validate_player_document(&player)?;
        let data = level.value.get("Data").context("level data missing")?;
        let Tag::Compound(data_fields) = data else {
            anyhow::bail!("level data must be a compound")
        };
        let level_ids: Vec<_> = data_fields
            .iter()
            .filter(|(name, _)| name.matches("singleplayer_uuid"))
            .collect();
        ensure!(
            matches!(level_ids.as_slice(), [(_, Tag::IntArray(words))] if words.as_slice() == uuid),
            "level player UUID differs from the new player"
        );
        let Tag::Compound(player_fields) = &player.value else {
            unreachable!()
        };
        let player_ids: Vec<_> = player_fields
            .iter()
            .filter(|(name, _)| name.matches("UUID"))
            .collect();
        ensure!(
            matches!(player_ids.as_slice(), [(_, Tag::IntArray(words))] if words.as_slice() == uuid),
            "player UUID differs from its level and filename"
        );
        let (player_dimension, player_chunk) = fresh_player_location(player_fields)?;
        crate::world::WorldReader::create_world_clock_document(&clocks)?;
        nbt::write(&level)?;
        nbt::write(&worldgen)?;
        Ok(Self {
            level,
            worldgen,
            player,
            uuid,
            seed,
            player_dimension,
            player_chunk,
            clocks,
            game_rules: None,
            random_sequences: None,
            regions: BTreeMap::new(),
        })
    }

    pub fn add_region(&mut self, dimension: DimensionId, region: FreshRegionDraft) -> Result<()> {
        let parsed = DimensionId::parse(&format!("{}:{}", dimension.namespace, dimension.path))?;
        ensure!(parsed == dimension, "invalid generated region dimension");
        ensure!(region.chunk_count() > 0, "generated region is empty");
        let key = (dimension, region.kind, region.region_x, region.region_z);
        ensure!(
            !self.regions.contains_key(&key),
            "duplicate generated region"
        );
        self.regions.insert(key, region);
        Ok(())
    }

    /// Set supported new-world rules without modifying existing-world data.
    pub fn set_game_rules(&mut self, rules: crate::world::FluidGameRules) -> Result<()> {
        rules.new_world_document()?;
        self.game_rules = Some(rules);
        Ok(())
    }

    /// Capture newly consumed named random streams for this new world.
    /// Existing-world data is not accepted by the fresh-world transaction.
    pub fn set_random_sequences(
        &mut self,
        sequences: &crate::random_sequences::RandomSequences,
    ) -> Result<()> {
        ensure!(
            self.random_sequences.is_none(),
            "random sequences are already set"
        );
        ensure!(
            sequences.source().is_none(),
            "fresh random sequences have an existing source"
        );
        ensure!(sequences.is_dirty(), "random sequences have not changed");
        let document = sequences.draft()?;
        crate::random_sequences::RandomSequences::read(Some(document.clone()))?;
        nbt::write(&document)?;
        self.random_sequences = Some(document);
        Ok(())
    }

    /// Create and re-read an isolated tree. No existing world is touched and
    /// dropping the result removes the tree; this does not authorize publishing.
    pub fn stage(&self, parent: &Path) -> Result<FreshWorldStage> {
        self.stage_with_progress(parent, |_| Ok(()))
    }

    /// Stage a world while reporting checkpoints. Returning an error from
    /// `progress` aborts the operation and removes its private staging tree.
    /// Checks occur between chunks and file operations, not during a single
    /// compression, sync, metadata validation, or filesystem call. Installing
    /// data packs and publishing are separate operations.
    pub fn stage_with_progress(
        &self,
        parent: &Path,
        mut progress: impl FnMut(FreshWorldStageProgress<'_>) -> Result<()>,
    ) -> Result<FreshWorldStage> {
        progress(FreshWorldStageProgress::Validating)?;
        ensure!(
            self.regions
                .keys()
                .any(|(_, kind, _, _)| *kind == FreshRegionKind::Terrain),
            "generated world has no terrain regions"
        );
        ensure!(
            self.has_terrain_chunk(&self.player_dimension, self.player_chunk),
            "staged player chunk is missing"
        );
        for ((dimension, kind, _, _), region) in &self.regions {
            if *kind != FreshRegionKind::Terrain {
                for position in region.chunks.keys() {
                    progress(FreshWorldStageProgress::Validating)?;
                    ensure!(
                        self.has_terrain_chunk(dimension, *position),
                        "staged {kind:?} chunk ({}, {}) has no matching terrain chunk in {}:{}",
                        position.x,
                        position.z,
                        dimension.namespace,
                        dimension.path
                    );
                }
            }
        }
        self.validate_entity_identities(&mut progress)?;
        progress(FreshWorldStageProgress::WritingMetadata)?;
        let directory = tempfile::Builder::new()
            .prefix(".re-craft-world-")
            .tempdir_in(parent)
            .context("cannot create a new world staging directory")?;
        // Keep level.dat one level below the temporary directory so a stage
        // created inside saves is not listed as a selectable world.
        let world_path = directory.path().join("world");
        fs::create_dir(&world_path)?;
        let root = world_path.as_path();
        fs::create_dir_all(root.join("data/minecraft"))?;
        fs::create_dir_all(root.join("players/data"))?;
        write_new_gzip(&root.join("level.dat"), &self.level)?;
        progress(FreshWorldStageProgress::WritingMetadata)?;
        write_new_gzip(
            &root.join("data/minecraft/world_gen_settings.dat"),
            &self.worldgen,
        )?;
        let clock_document = crate::world::WorldReader::create_world_clock_document(&self.clocks)?;
        progress(FreshWorldStageProgress::WritingMetadata)?;
        write_new_gzip(
            &root.join("data/minecraft/world_clocks.dat"),
            &clock_document,
        )?;
        if let Some(rules) = self.game_rules {
            progress(FreshWorldStageProgress::WritingMetadata)?;
            write_new_gzip(
                &root.join("data/minecraft/game_rules.dat"),
                &rules.new_world_document()?,
            )?;
        }
        if let Some(sequences) = &self.random_sequences {
            progress(FreshWorldStageProgress::WritingMetadata)?;
            write_new_gzip(&root.join("data/minecraft/random_sequences.dat"), sequences)?;
        }
        progress(FreshWorldStageProgress::WritingMetadata)?;
        write_new_gzip(
            &root
                .join("players/data")
                .join(player_data_filename(self.uuid)),
            &self.player,
        )?;
        for ((dimension, kind, rx, rz), region) in &self.regions {
            let region_dir = match kind {
                FreshRegionKind::Terrain => dimension.region_dir(root),
                FreshRegionKind::Entities => dimension.entity_region_dir(root),
                FreshRegionKind::Poi => dimension.poi_region_dir(root),
            };
            fs::create_dir_all(&region_dir)?;
            let path = region_dir.join(format!("r.{rx}.{rz}.mca"));
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            let external_chunks = region.write_staged_with(&mut file, &mut |position| {
                progress(FreshWorldStageProgress::WritingChunk {
                    dimension,
                    kind: *kind,
                    position,
                })
            })?;
            for external in external_chunks {
                progress(FreshWorldStageProgress::WritingExternalChunk {
                    dimension,
                    kind: *kind,
                    position: external.position,
                })?;
                let path = region_dir.join(format!(
                    "c.{}.{}.mcc",
                    external.position.x, external.position.z
                ));
                let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
                file.write_all(&external.compressed)?;
                file.sync_all()?;
            }
            file.sync_all()?;
            drop(file);
            let mut reader = RegionReader::open(&path)?;
            for (position, (expected, _)) in &region.chunks {
                progress(FreshWorldStageProgress::VerifyingChunk {
                    dimension,
                    kind: *kind,
                    position: *position,
                })?;
                ensure!(
                    reader
                        .read_chunk_nbt_bytes(position.x, position.z)?
                        .as_deref()
                        == Some(expected.as_slice()),
                    "staged generated chunk did not round-trip"
                );
            }
        }
        progress(FreshWorldStageProgress::VerifyingMetadata)?;
        let reader =
            crate::world::WorldReader::open(root, DimensionId::parse("minecraft:overworld")?)?;
        ensure!(
            reader.singleplayer_uuid_words()? == Some(self.uuid),
            "staged player UUID changed"
        );
        ensure!(
            reader.saved_world_seed()? == Some(self.seed),
            "staged world seed changed"
        );
        ensure!(
            reader.read_player()?.as_ref() == Some(&self.player),
            "staged player did not round-trip"
        );
        ensure!(
            reader.world_clocks()? == self.clocks,
            "staged clocks did not round-trip"
        );
        if let Some(rules) = self.game_rules {
            ensure!(
                reader.fluid_game_rules()? == rules,
                "staged game rules did not round-trip"
            );
        }
        if let Some(expected) = &self.random_sequences {
            ensure!(
                reader.random_sequences()?.source() == Some(expected),
                "staged random sequences did not round-trip"
            );
        }
        let enabled_file_packs = reader
            .data_pack_settings()?
            .enabled
            .into_iter()
            .filter(|id| id.starts_with("file/"))
            .collect();
        let generators = reader
            .saved_dimension_generators()?
            .context("staged dimension generators are missing")?;
        for (dimension, _, _, _) in self.regions.keys() {
            ensure!(
                generators.contains_key(dimension),
                "staged region has no matching dimension generator"
            );
        }
        let spawn = reader.world_spawn()?;
        let pos = crate::world::ChunkPos {
            x: spawn.position[0].div_euclid(16),
            z: spawn.position[2].div_euclid(16),
        };
        let key = (
            spawn.dimension.clone(),
            FreshRegionKind::Terrain,
            pos.x.div_euclid(32),
            pos.z.div_euclid(32),
        );
        ensure!(
            self.regions
                .get(&key)
                .is_some_and(|region| region.chunks.contains_key(&pos)),
            "staged world spawn chunk is missing"
        );
        // Ensure the level can decode its selected spawn dimension's terrain.
        drop(reader);
        let mut reader = crate::world::WorldReader::open(root, spawn.dimension)?;
        ensure!(
            reader.read_chunk(pos.x, pos.z)?.is_some(),
            "staged spawn chunk cannot be read"
        );
        drop(reader);
        progress(FreshWorldStageProgress::Sealing)?;
        let manifest = staged_world_manifest_with(&world_path, false, &mut || {
            progress(FreshWorldStageProgress::Sealing)
        })?;
        progress(FreshWorldStageProgress::Finished)?;
        Ok(FreshWorldStage {
            _directory: directory,
            root: world_path,
            manifest,
            enabled_file_packs,
        })
    }

    /// Java indexes loaded entities by UUID within each dimension. Check the
    /// generated passenger trees and the player before creating any files.
    fn validate_entity_identities(
        &self,
        progress: &mut impl FnMut(FreshWorldStageProgress<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut seen: BTreeMap<&DimensionId, BTreeSet<[i32; 4]>> = BTreeMap::new();
        seen.entry(&self.player_dimension)
            .or_default()
            .insert(self.uuid);
        for ((dimension, kind, _, _), region) in &self.regions {
            if *kind != FreshRegionKind::Entities {
                continue;
            }
            let identities = seen.entry(dimension).or_default();
            for (position, (bytes, _)) in &region.chunks {
                progress(FreshWorldStageProgress::Validating)?;
                let document = nbt::read(bytes).context("cannot decode generated entity chunk")?;
                collect_fresh_entity_identities(&document, identities).with_context(|| {
                    format!(
                        "generated entity chunk ({}, {}) in {}:{}",
                        position.x, position.z, dimension.namespace, dimension.path
                    )
                })?;
            }
        }
        Ok(())
    }

    fn has_terrain_chunk(&self, dimension: &DimensionId, pos: crate::world::ChunkPos) -> bool {
        self.regions
            .get(&(
                dimension.clone(),
                FreshRegionKind::Terrain,
                pos.x.div_euclid(REGION_SIDE),
                pos.z.div_euclid(REGION_SIDE),
            ))
            .is_some_and(|region| region.chunks.contains_key(&pos))
    }
}

/// Fresh player records are written by the client, so require the exact
/// position and dimension instead of guessing Java's defaults on malformed data.
fn fresh_player_location(
    fields: &[(nbt::JavaString, Tag)],
) -> Result<(DimensionId, crate::world::ChunkPos)> {
    let dimension: Vec<_> = fields
        .iter()
        .filter(|(name, _)| name.matches("Dimension"))
        .collect();
    let [(_, Tag::String(dimension))] = dimension.as_slice() else {
        anyhow::bail!("new player must contain one dimension")
    };
    let dimension = DimensionId::parse(
        &String::from_utf16(&dimension.0).context("invalid player dimension string")?,
    )?;
    let positions: Vec<_> = fields
        .iter()
        .filter(|(name, _)| name.matches("Pos"))
        .collect();
    let [
        (
            _,
            Tag::List {
                element_type: nbt::TagType::Double,
                values,
            },
        ),
    ] = positions.as_slice()
    else {
        anyhow::bail!("new player must contain one double position")
    };
    let [Tag::Double(x), Tag::Double(y), Tag::Double(z)] = values.as_slice() else {
        anyhow::bail!("new player position must have three doubles")
    };
    ensure!(
        x.is_finite()
            && y.is_finite()
            && z.is_finite()
            && (-30_000_512.0..=30_000_512.0).contains(x)
            && (-20_000_000.0..=20_000_000.0).contains(y)
            && (-30_000_512.0..=30_000_512.0).contains(z),
        "new player position is invalid"
    );
    Ok((
        dimension,
        crate::world::ChunkPos {
            x: (x.floor() as i32).div_euclid(16),
            z: (z.floor() as i32).div_euclid(16),
        },
    ))
}

fn write_new_gzip(path: &Path, document: &nbt::NamedTag) -> Result<()> {
    let bytes = nbt::write(document)?;
    ensure!(
        bytes.len() <= nbt::MAX_NBT_BYTES,
        "generated data exceeds NBT limit"
    );
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create staged {}", path.display()))?;
    let mut gzip = GzEncoder::new(file, Compression::default());
    gzip.write_all(&bytes)?;
    gzip.finish()?.sync_all()?;
    let round_trip = nbt::read_gzip(File::open(path)?)?;
    ensure!(
        nbt::write(&round_trip)? == bytes,
        "staged gzip data did not round-trip"
    );
    Ok(())
}

fn ordinary(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

/// The backup contains the original region and any external chunks it references.
#[derive(Debug)]
pub struct RewriteResult {
    pub region_path: PathBuf,
    pub backup_directory: PathBuf,
}

/// A partial world save. Regions and optional player data are replaced in
/// one recoverable transaction; level, POI effects, and other files are not
/// implied by this type.
#[derive(Default)]
pub struct WorldSavePlan {
    chunks: Vec<PlannedChunk>,
    structure_sources: Vec<PlannedStructureSource>,
    generated_chunks: Vec<PlannedGeneratedChunk>,
    entity_chunks: Vec<PlannedEntityChunk>,
    poi_chunks: Vec<PlannedEntityChunk>,
    generation_dependencies: Vec<PlannedGenerationDependency>,
    generation_source_session: Option<WorldSessionGuard>,
    generation_settings: Option<GenerationSettingsSnapshot>,
    generation_packs: Option<PlannedGenerationPacks>,
    players: Vec<PlannedPlayerData>,
    statistics: Vec<PlannedPlayerStatistics>,
    world_clocks: Option<PlannedSharedData>,
    weather: Option<PlannedSharedData>,
    random_sequences: Option<PlannedSharedData>,
    scoreboard: Option<PlannedSharedData>,
    level_time: Option<PlannedLevelTime>,
}

/// One already generated buried-treasure piece whose vertical position changed.
pub struct SavedTreasureMove {
    pub structure_id: native_resources::packs::ResourceId,
    pub new_y: i32,
}

/// Original captured terrain and all treasure-piece moves for one source chunk.
pub struct SavedTreasureSource<'a> {
    pub position: crate::world::ChunkPos,
    pub source: &'a nbt::NamedTag,
    pub moves: &'a [SavedTreasureMove],
    /// Complete source-preserving draft produced by the generation pass.
    pub expected: &'a nbt::NamedTag,
    pub region_timestamp_seconds: u32,
}

/// Source-preserving updates for multiple saved structures in one chunk.
pub struct SavedStructureSource<'a> {
    pub position: crate::world::ChunkPos,
    pub source: &'a nbt::NamedTag,
    pub treasure_moves: &'a [SavedTreasureMove],
    pub shipwreck_moves: &'a [crate::shipwreck_source::SavedShipwreckMove],
    pub mineshaft_changes: &'a [crate::mineshaft_source::SavedMineshaftChange],
    pub ocean_ruin_moves: &'a [crate::ocean_ruin_source::SavedOceanRuinMove],
    pub expected: &'a nbt::NamedTag,
    pub region_timestamp_seconds: u32,
}

/// One source-bound generation replacement and its sidecar storage actions.
/// The caller must establish complete generation, entity and POI coverage and
/// revalidate the live session separately before publishing this plan.
pub struct CapturedGeneratedChunk<'a> {
    pub position: crate::world::ChunkPos,
    pub source_terrain: Option<&'a nbt::NamedTag>,
    pub source_entities: Option<&'a nbt::NamedTag>,
    pub source_poi: Option<&'a nbt::NamedTag>,
    pub terrain: &'a nbt::NamedTag,
    pub entities: Option<&'a nbt::NamedTag>,
    pub poi: Option<&'a nbt::NamedTag>,
    pub region_timestamp_seconds: u32,
}

/// Decoded replacements from one captured plan entry. The borrowed sources
/// are the exact original NBT bytes against which the plan was prepared.
/// This preview does not establish live-state freshness or authorize a save.
pub struct CapturedGeneratedChunkOutput<'a> {
    pub dimension: &'a DimensionId,
    pub position: crate::world::ChunkPos,
    pub source_terrain: Option<&'a [u8]>,
    pub source_entities: Option<&'a [u8]>,
    pub source_poi: Option<&'a [u8]>,
    pub terrain: crate::world::LoadedChunk,
    pub entities: Option<crate::world::SavedEntityChunk>,
    pub poi: Option<crate::world::SavedPoiChunk>,
}

/// One generated replacement and the exact original documents from its
/// capture. Absent sidecars remain distinct from present empty documents;
/// unreadable input fails materialization.
pub struct MaterializedGeneratedChunk {
    pub terrain: Arc<crate::world::LoadedChunk>,
    pub source_terrain: Option<Arc<nbt::NamedTag>>,
    pub entities: Option<Arc<crate::world::SavedEntityChunk>>,
    pub source_entities: Option<Arc<crate::world::SavedEntityChunk>>,
    pub poi: Option<Arc<crate::world::SavedPoiChunk>>,
    pub source_poi: Option<Arc<crate::world::SavedPoiChunk>>,
}

/// Runtime terrain and NBT sidecars from a captured generation candidate.
/// Saved source fingerprints and tick lists refer to the captured input;
/// generated block entities are kept separately as live replacements.
/// This detached view does not authorize publication or saving.
pub struct MaterializedCapturedGeneration {
    pub world: native_world::loaded::World,
    pub chunks: BTreeMap<crate::world::ChunkPos, MaterializedGeneratedChunk>,
}

/// Replacement timing data for one captured FULL chunk. The expected values
/// must describe the original candidate, including duplicate pending ticks.
pub struct CapturedGeneratedTimingChange {
    pub position: crate::world::ChunkPos,
    pub expected_time: i64,
    pub expected_block_ticks: Tag,
    pub expected_fluid_ticks: Tag,
    pub time: i64,
    pub block_ticks: Tag,
    pub fluid_ticks: Tag,
}

/// Timing replacements prepared without changing the candidate or preview.
/// This only updates detached storage data; it does not authorize a save.
pub struct PreparedCapturedGenerationTiming {
    entries: Vec<PreparedCapturedGenerationTimingEntry>,
}

struct PreparedCapturedGenerationTimingEntry {
    index: usize,
    dimension: DimensionId,
    position: crate::world::ChunkPos,
    source: Vec<u8>,
    source_terrain: Weak<crate::world::LoadedChunk>,
    document: Vec<u8>,
    terrain: Arc<crate::world::LoadedChunk>,
}

/// Exclusive validation of the original candidate and its preview. Committing
/// this guard only replaces prevalidated terrain documents and cannot fail.
pub struct CapturedGenerationTimingGuard<'a> {
    plan: &'a mut WorldSavePlan,
    preview: &'a mut MaterializedCapturedGeneration,
    prepared: PreparedCapturedGenerationTiming,
}

impl CapturedGenerationTimingGuard<'_> {
    pub fn cancel(self) -> PreparedCapturedGenerationTiming {
        self.prepared
    }

    /// Return replaced buffers so callers can dispose of them on a worker.
    pub fn commit(self) -> Vec<(Vec<u8>, Arc<crate::world::LoadedChunk>)> {
        let mut retired = Vec::with_capacity(self.prepared.entries.len());
        for entry in self.prepared.entries {
            let old_document = std::mem::replace(
                &mut self.plan.generated_chunks[entry.index].document,
                entry.document,
            );
            let old_terrain = std::mem::replace(
                &mut self
                    .preview
                    .chunks
                    .get_mut(&entry.position)
                    .expect("validated preview coverage")
                    .terrain,
                entry.terrain,
            );
            retired.push((old_document, old_terrain));
        }
        retired
    }
}

/// The ordinary world reader deliberately ignores malformed scheduled ticks.
/// A generation preview must not mistake such a filtered list for its source.
fn validate_materialized_source_ticks(
    document: &Tag,
    name: &str,
    position: native_world::loaded::ChunkPos,
) -> Result<()> {
    let Tag::Compound(fields) = document else {
        anyhow::bail!("captured terrain is not a compound");
    };
    let mut lists = fields.iter().filter(|(key, _)| key.matches(name));
    let Some((_, value)) = lists.next() else {
        return Ok(());
    };
    ensure!(lists.next().is_none(), "duplicate captured {name}");
    let Tag::List {
        element_type,
        values,
    } = value
    else {
        anyhow::bail!("captured {name} is not a list");
    };
    ensure!(
        values.is_empty() || *element_type == nbt::TagType::Compound,
        "captured {name} has an unsupported list type"
    );
    for entry in values {
        let Tag::Compound(fields) = entry else {
            anyhow::bail!("captured tick is not a compound");
        };
        ensure!(fields.len() == 6, "captured tick has unsupported fields");
        for key in ["i", "x", "y", "z", "t", "p"] {
            ensure!(
                fields
                    .iter()
                    .filter(|(field, _)| field.matches(key))
                    .count()
                    == 1,
                "captured tick has missing or duplicate {key}"
            );
        }
        let Some(Tag::String(id)) = entry.get("i") else {
            anyhow::bail!("captured tick identifier is not a string");
        };
        String::from_utf16(&id.0).context("captured tick identifier contains invalid UTF-16")?;
        let integer = |key| {
            entry
                .get(key)
                .and_then(Tag::as_java_int)
                .with_context(|| format!("captured tick {key} is not an integer"))
        };
        let (x, z, priority) = (integer("x")?, integer("z")?, integer("p")?);
        integer("y")?;
        integer("t")?;
        ensure!(
            x.div_euclid(16) == position.x && z.div_euclid(16) == position.z,
            "captured tick is outside its chunk"
        );
        ensure!(
            (-3..=3).contains(&priority),
            "captured tick priority is invalid"
        );
    }
    Ok(())
}

struct PlannedStructureSource {
    dimension: DimensionId,
    position: crate::world::ChunkPos,
    source_nbt: Vec<u8>,
    replacement: Vec<u8>,
    region_timestamp_seconds: u32,
}

fn unique_treasure_field_mut<'a>(value: &'a mut Tag, name: &str) -> Result<&'a mut Tag> {
    let Tag::Compound(fields) = value else {
        anyhow::bail!("{name} parent is not a compound")
    };
    let mut matches = fields.iter_mut().filter(|(key, _)| key.matches(name));
    let (_, value) = matches.next().with_context(|| format!("missing {name}"))?;
    ensure!(matches.next().is_none(), "duplicate {name}");
    Ok(value)
}

fn draft_treasure_source(
    source: &nbt::NamedTag,
    position: crate::world::ChunkPos,
    moves: &[SavedTreasureMove],
) -> Result<nbt::NamedTag> {
    use crate::nbt::TagType;

    validate_generation_chunk(&source.value, position.x, position.z)?;
    ensure!(!moves.is_empty(), "no treasure moves provided");
    let mut document = source.clone();
    let structures = unique_treasure_field_mut(&mut document.value, "structures")?;
    let starts = unique_treasure_field_mut(structures, "starts")?;
    let mut seen = BTreeSet::new();
    for change in moves {
        ensure!(seen.insert(&change.structure_id), "duplicate treasure move");
        let name = format!(
            "{}:{}",
            change.structure_id.namespace, change.structure_id.path
        );
        let start = unique_treasure_field_mut(starts, &name)?;
        ensure!(
            matches!(unique_treasure_field_mut(start, "id")?, Tag::String(id) if id.matches(&name))
                && matches!(unique_treasure_field_mut(start, "ChunkX")?, Tag::Int(x) if *x == position.x)
                && matches!(unique_treasure_field_mut(start, "ChunkZ")?, Tag::Int(z) if *z == position.z)
                && matches!(unique_treasure_field_mut(start, "references")?, Tag::Int(_)),
            "saved treasure start identity differs"
        );
        let Tag::List {
            element_type: TagType::Compound,
            values,
        } = unique_treasure_field_mut(start, "Children")?
        else {
            anyhow::bail!("saved treasure pieces are missing")
        };
        let [piece] = values.as_mut_slice() else {
            anyhow::bail!("expected one saved treasure piece")
        };
        let Tag::Compound(fields) = piece else {
            anyhow::bail!("treasure piece is not a compound")
        };
        ensure!(fields.len() == 4, "unsupported treasure piece fields");
        ensure!(
            matches!(unique_treasure_field_mut(piece, "id")?, Tag::String(id) if id.matches("minecraft:btp"))
                && matches!(unique_treasure_field_mut(piece, "O")?, Tag::Int(-1))
                && matches!(unique_treasure_field_mut(piece, "GD")?, Tag::Int(0)),
            "unsupported treasure piece"
        );
        let Tag::IntArray(bounds) = unique_treasure_field_mut(piece, "BB")? else {
            anyhow::bail!("missing treasure bounds")
        };
        ensure!(
            bounds.len() == 6 && bounds[0..3] == bounds[3..6],
            "unsupported treasure bounds"
        );
        bounds[1] = change.new_y;
        bounds[4] = change.new_y;
    }
    Ok(document)
}

fn draft_structure_source(
    source: &nbt::NamedTag,
    position: crate::world::ChunkPos,
    treasure_moves: &[SavedTreasureMove],
    shipwreck_moves: &[crate::shipwreck_source::SavedShipwreckMove],
    mineshaft_changes: &[crate::mineshaft_source::SavedMineshaftChange],
    ocean_ruin_moves: &[crate::ocean_ruin_source::SavedOceanRuinMove],
) -> Result<nbt::NamedTag> {
    ensure!(
        !treasure_moves.is_empty()
            || !shipwreck_moves.is_empty()
            || !mineshaft_changes.is_empty()
            || !ocean_ruin_moves.is_empty(),
        "no saved structure changes provided"
    );
    validate_generation_chunk(&source.value, position.x, position.z)?;
    let mut seen = BTreeSet::new();
    for id in treasure_moves
        .iter()
        .map(|change| &change.structure_id)
        .chain(shipwreck_moves.iter().map(|change| &change.structure_id))
        .chain(mineshaft_changes.iter().map(|change| &change.structure_id))
        .chain(ocean_ruin_moves.iter().map(|change| &change.structure_id))
    {
        ensure!(seen.insert(id), "duplicate saved structure change");
    }
    let mut document = if treasure_moves.is_empty() {
        source.clone()
    } else {
        draft_treasure_source(source, position, treasure_moves)?
    };
    if !shipwreck_moves.is_empty() {
        let structures = unique_treasure_field_mut(&mut document.value, "structures")?;
        let starts = unique_treasure_field_mut(structures, "starts")?;
        for change in shipwreck_moves {
            let name = format!("{}:{}", change.structure_id.namespace, change.structure_id.path);
            let start = unique_treasure_field_mut(starts, &name)?;
            *start = crate::shipwreck_source::draft_saved_shipwreck_start(start, position, change)?;
        }
    }
    if !mineshaft_changes.is_empty() {
        let structures = unique_treasure_field_mut(&mut document.value, "structures")?;
        let starts = unique_treasure_field_mut(structures, "starts")?;
        for change in mineshaft_changes {
            let name = format!("{}:{}", change.structure_id.namespace, change.structure_id.path);
            let start = unique_treasure_field_mut(starts, &name)?;
            *start = crate::mineshaft_source::draft_saved_mineshaft_start(start, position, change)?;
        }
    }
    if !ocean_ruin_moves.is_empty() {
        let structures = unique_treasure_field_mut(&mut document.value, "structures")?;
        let starts = unique_treasure_field_mut(structures, "starts")?;
        for change in ocean_ruin_moves {
            let name = format!("{}:{}", change.structure_id.namespace, change.structure_id.path);
            let start = unique_treasure_field_mut(starts, &name)?;
            *start = crate::ocean_ruin_source::draft_saved_ocean_ruin_start(start, position, change)?;
        }
    }
    Ok(document)
}

struct PlannedChunk {
    dimension: DimensionId,
    draft: crate::edit::ChunkDraft,
    region_timestamp_seconds: u32,
}

struct PlannedGeneratedChunk {
    dimension: DimensionId,
    position: crate::world::ChunkPos,
    source_nbt: Option<Vec<u8>>,
    captured: bool,
    document: Vec<u8>,
    region_timestamp_seconds: u32,
}

struct PlannedEntityChunk {
    dimension: DimensionId,
    position: crate::world::ChunkPos,
    source_nbt: Option<Vec<u8>>,
    replacement: Option<Vec<u8>>,
    region_timestamp_seconds: u32,
}

struct PlannedGenerationDependency {
    dimension: DimensionId,
    kind: RegionKind,
    position: crate::world::ChunkPos,
    source_nbt: Option<Vec<u8>>,
    /// Known source UUIDs or a deferred validation error. Replaced entries
    /// must not fail merely because their original identities were invalid.
    entity_identities: Option<std::result::Result<Vec<[i32; 4]>, String>>,
}

struct PlannedGenerationPacks {
    snapshot: Arc<native_resources::datapack_snapshot::DataPackSnapshot>,
    selection: crate::world::DataPackSettings,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum RegionKind {
    Blocks,
    Entities,
    Poi,
}

impl PlannedGenerationDependency {
    fn capture(
        dimension: DimensionId,
        kind: RegionKind,
        position: crate::world::ChunkPos,
        source: Option<&nbt::NamedTag>,
    ) -> Result<Self> {
        if let Some(document) = source {
            match kind {
                RegionKind::Blocks => {
                    validate_generation_chunk(&document.value, position.x, position.z)?
                }
                RegionKind::Entities => {
                    validate_entity_document(document, position)?;
                }
                RegionKind::Poi => {
                    crate::world::decode_poi_chunk(document.clone(), position)?;
                }
            }
        }
        let entity_identities =
            source.and_then(|document| capture_dependency_entity_identities(kind, document));
        let source_nbt = source.map(nbt::write).transpose()?;
        ensure!(
            source_nbt
                .as_ref()
                .is_none_or(|bytes| bytes.len() <= nbt::MAX_NBT_BYTES),
            "generation dependency exceeds NBT limit"
        );
        Ok(Self {
            dimension,
            kind,
            position,
            source_nbt,
            entity_identities,
        })
    }
}

struct RegionChange {
    position: crate::world::ChunkPos,
    source_nbt: Option<Vec<u8>>,
    replacement: Option<Vec<u8>>,
    timestamp: u32,
    check_only: bool,
    /// A source-bound generation replacement may start from a protochunk.
    source_proto: bool,
    /// Only validated saved structure-start edits may rewrite protochunks.
    structure_source: bool,
}

struct PlannedPlayerData {
    uuid_words: [i32; 4],
    source_nbt: Option<Vec<u8>>,
    document: crate::nbt::NamedTag,
}

struct PlannedPlayerStatistics {
    uuid_words: [i32; 4],
    source: Option<Vec<u8>>,
    replacement: Vec<u8>,
}

struct PlannedSharedData {
    source_nbt: Option<Vec<u8>>,
    document: crate::nbt::NamedTag,
}

struct PlannedLevelTime {
    source_nbt: Vec<u8>,
    document: nbt::NamedTag,
}

impl WorldSavePlan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_chunk(
        &mut self,
        dimension: DimensionId,
        draft: crate::edit::ChunkDraft,
        region_timestamp_seconds: u32,
    ) -> Result<()> {
        let position = draft.position();
        ensure!(
            !self.chunks.iter().any(|entry| {
                entry.dimension == dimension && entry.draft.position() == position
            }) && !self
                .generated_chunks
                .iter()
                .any(|entry| { entry.dimension == dimension && entry.position == position })
                && !self
                    .structure_sources
                    .iter()
                    .any(|entry| { entry.dimension == dimension && entry.position == position }),
            "world save plan contains a duplicate chunk"
        );
        self.chunks.push(PlannedChunk {
            dimension,
            draft,
            region_timestamp_seconds,
        });
        Ok(())
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len() + self.generated_chunks.len() + self.structure_sources.len()
    }

    /// Inspect every recorded block edit in an existing-chunk plan before a
    /// write starts. Generated terrain and treasure replacements require a
    /// separate coverage proof and are rejected by this method.
    pub fn visit_existing_block_changes(
        &self,
        mut visit: impl FnMut(&DimensionId, &crate::edit::BlockChange) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.generated_chunks.is_empty() && self.structure_sources.is_empty(),
            "generated terrain requires separate block coverage validation"
        );
        for chunk in &self.chunks {
            let changes = chunk.draft.changed_block_states();
            ensure!(
                chunk.draft.changed_blocks == changes.len(),
                "chunk draft change count is inconsistent"
            );
            for change in changes {
                visit(&chunk.dimension, change)?;
            }
        }
        Ok(())
    }

    /// Prepare timing-only changes on a worker. Every captured terrain entry
    /// and preview must be covered exactly once, with identical original NBT.
    /// Unknown fields and all source, entity, POI and dependency data remain
    /// untouched. The caller must separately validate the tick replay and all
    /// live-state and storage dependencies.
    pub fn prepare_captured_generation_timing(
        &self,
        dimension: &DimensionId,
        preview: &MaterializedCapturedGeneration,
        changes: &[CapturedGeneratedTimingChange],
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<PreparedCapturedGenerationTiming> {
        check()?;
        ensure!(!changes.is_empty(), "no captured timing changes");
        let mut by_position = BTreeMap::new();
        for change in changes {
            ensure!(
                by_position.insert(change.position, change).is_none(),
                "duplicate captured timing change"
            );
        }
        ensure!(
            preview.chunks.len() == changes.len(),
            "timing preview coverage differs"
        );
        let mut entries = Vec::with_capacity(changes.len());
        let mut seen = BTreeSet::new();
        for (index, entry) in self
            .generated_chunks
            .iter()
            .enumerate()
            .filter(|(_, e)| e.captured)
        {
            check()?;
            ensure!(
                entry.dimension == *dimension,
                "captured timing dimension differs"
            );
            ensure!(
                seen.insert(entry.position),
                "duplicate captured timing terrain"
            );
            let change = by_position
                .get(&entry.position)
                .context("captured timing is missing")?;
            let chunk = preview
                .chunks
                .get(&entry.position)
                .context("timing preview is missing")?;
            ensure!(
                chunk.terrain.position == entry.position && chunk.terrain.is_full(),
                "timing preview is not the captured FULL chunk"
            );
            ensure!(
                nbt::write(&chunk.terrain.document)? == entry.document,
                "timing preview terrain differs"
            );
            let mut document =
                nbt::read(&entry.document).context("invalid captured timing terrain")?;
            validate_chunk(&document.value, entry.position.x, entry.position.z)?;
            ensure!(
                *unique_treasure_field_mut(&mut document.value, "LastUpdate")?
                    == Tag::Long(change.expected_time),
                "captured timing clock differs"
            );
            ensure!(
                *unique_treasure_field_mut(&mut document.value, "block_ticks")?
                    == change.expected_block_ticks,
                "captured block ticks differ"
            );
            ensure!(
                *unique_treasure_field_mut(&mut document.value, "fluid_ticks")?
                    == change.expected_fluid_ticks,
                "captured fluid ticks differ"
            );
            *unique_treasure_field_mut(&mut document.value, "LastUpdate")? = Tag::Long(change.time);
            *unique_treasure_field_mut(&mut document.value, "block_ticks")? =
                change.block_ticks.clone();
            *unique_treasure_field_mut(&mut document.value, "fluid_ticks")? =
                change.fluid_ticks.clone();
            let runtime_position = native_world::loaded::ChunkPos {
                x: entry.position.x,
                z: entry.position.z,
            };
            validate_materialized_source_ticks(&document.value, "block_ticks", runtime_position)?;
            validate_materialized_source_ticks(&document.value, "fluid_ticks", runtime_position)?;
            let encoded = nbt::write(&document)?;
            let mut terrain = (*chunk.terrain).clone();
            terrain.document = Arc::new(document);
            entries.push(PreparedCapturedGenerationTimingEntry {
                index,
                dimension: entry.dimension.clone(),
                position: entry.position,
                source: entry.document.clone(),
                source_terrain: Arc::downgrade(&chunk.terrain),
                document: encoded,
                terrain: Arc::new(terrain),
            });
        }
        ensure!(
            entries.len() == changes.len(),
            "captured timing coverage differs"
        );
        check()?;
        Ok(PreparedCapturedGenerationTiming { entries })
    }

    /// Check that neither side of a prepared timing replacement has changed.
    /// On failure the prepared replacements remain available to the caller.
    pub fn begin_captured_generation_timing<'a>(
        &'a mut self,
        preview: &'a mut MaterializedCapturedGeneration,
        prepared: PreparedCapturedGenerationTiming,
    ) -> std::result::Result<
        CapturedGenerationTimingGuard<'a>,
        (PreparedCapturedGenerationTiming, anyhow::Error),
    > {
        let validation = (|| -> Result<()> {
            ensure!(
                self.generated_chunks
                    .iter()
                    .filter(|entry| entry.captured)
                    .count()
                    == prepared.entries.len()
                    && preview.chunks.len() == prepared.entries.len(),
                "captured timing coverage changed"
            );
            for expected in &prepared.entries {
                let entry = self
                    .generated_chunks
                    .get(expected.index)
                    .context("captured timing entry disappeared")?;
                ensure!(
                    entry.captured
                        && entry.dimension == expected.dimension
                        && entry.position == expected.position
                        && entry.document == expected.source,
                    "captured timing terrain changed"
                );
                let chunk = preview
                    .chunks
                    .get(&expected.position)
                    .context("timing preview disappeared")?;
                ensure!(
                    Weak::ptr_eq(&expected.source_terrain, &Arc::downgrade(&chunk.terrain)),
                    "timing preview changed"
                );
            }
            Ok(())
        })();
        if let Err(error) = validation {
            return Err((prepared, error));
        }
        Ok(CapturedGenerationTimingGuard {
            plan: self,
            preview,
            prepared,
        })
    }

    /// Decode captured generated entries directly from the bytes in this
    /// plan. Sidecar absence means the corresponding replacement is absent,
    /// even if an original sidecar existed. Uncaptured generated entries and
    /// external structure sources are not included in this preview.
    ///
    /// Run on a worker: decoding can be expensive. `check` is called before
    /// each chunk and before returning, allowing cancellation or stale-input
    /// checks. Any failure discards the whole preview and leaves the plan
    /// unchanged. Live effects and storage dependencies still require their
    /// own checks before the results can be attached or saved.
    pub fn decode_captured_generated_chunks(
        &self,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<CapturedGeneratedChunkOutput<'_>>> {
        check()?;
        let mut entities = BTreeMap::new();
        for entry in &self.entity_chunks {
            ensure!(
                entities
                    .insert((&entry.dimension, entry.position), entry)
                    .is_none(),
                "duplicate planned entity sidecar"
            );
        }
        let mut poi = BTreeMap::new();
        for entry in &self.poi_chunks {
            ensure!(
                poi.insert((&entry.dimension, entry.position), entry)
                    .is_none(),
                "duplicate planned POI sidecar"
            );
        }
        let mut outputs = Vec::new();
        let mut seen = BTreeSet::new();
        for entry in self.generated_chunks.iter().filter(|entry| entry.captured) {
            check()?;
            let key = (&entry.dimension, entry.position);
            ensure!(seen.insert(key), "duplicate captured generated chunk");
            let entity = entities
                .get(&key)
                .context("generated entity sidecar missing")?;
            let poi = poi.get(&key).context("generated POI sidecar missing")?;
            ensure!(
                entry.region_timestamp_seconds == entity.region_timestamp_seconds
                    && entry.region_timestamp_seconds == poi.region_timestamp_seconds,
                "generated sidecar timestamp differs from terrain"
            );
            let document = nbt::read(&entry.document).context("invalid generated terrain NBT")?;
            validate_chunk(&document.value, entry.position.x, entry.position.z)?;
            let terrain = crate::world::decode_chunk(document, entry.position)?;
            let decode_entity = |bytes: &[u8]| -> Result<_> {
                crate::world::decode_entity_chunk(nbt::read(bytes)?, entry.position)
            };
            let decode_poi = |bytes: &[u8]| -> Result<_> {
                crate::world::decode_poi_chunk(nbt::read(bytes)?, entry.position)
            };
            outputs.push(CapturedGeneratedChunkOutput {
                dimension: &entry.dimension,
                position: entry.position,
                source_terrain: entry.source_nbt.as_deref(),
                source_entities: entity.source_nbt.as_deref(),
                source_poi: poi.source_nbt.as_deref(),
                terrain,
                entities: entity
                    .replacement
                    .as_deref()
                    .map(decode_entity)
                    .transpose()?,
                poi: poi.replacement.as_deref().map(decode_poi).transpose()?,
            });
        }
        check()?;
        Ok(outputs)
    }

    /// Convert captured generated chunks into a detached runtime world on a
    /// worker. The generated FULL documents are not saved sources: preserve
    /// the captured protochunk's fingerprint, preparation data and tick lists,
    /// or leave them absent for a newly generated chunk. The generated block
    /// entities are retained as live data. Both old and new NBT sidecars stay
    /// available for the later session and storage reconciliation.
    ///
    /// The preview excludes uncaptured entries and external structure
    /// changes, just like `decode_captured_generated_chunks`. A caller must
    /// still verify complete coverage, live state, tick and holder effects,
    /// data packs and disk dependencies before publishing or saving it.
    pub fn materialize_captured_generated_chunks(
        &self,
        dimension: &DimensionId,
        defaults: &BTreeMap<String, BTreeMap<String, String>>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<MaterializedCapturedGeneration> {
        use native_world::loaded::{ChunkPos, SavedBlockEntities};

        let outputs = self.decode_captured_generated_chunks(&mut check)?;
        ensure!(!outputs.is_empty(), "no captured generated chunks");
        let mut chunks = BTreeMap::new();
        let mut generated_terrain = BTreeMap::new();
        for output in outputs {
            check()?;
            ensure!(output.dimension == dimension, "generated dimension differs");
            ensure!(output.terrain.is_full(), "generated terrain is not FULL");
            let pos = output.position;
            let source = output
                .source_terrain
                .map(|bytes| -> Result<_> {
                    let document = nbt::read(bytes)?;
                    validate_generation_chunk(&document.value, pos.x, pos.z)?;
                    ensure!(
                        !matches!(document.value.get("Status"), Some(Tag::String(status)) if status.matches("minecraft:full")),
                        "generated terrain source is already FULL"
                    );
                    Ok(Arc::new(document))
                })
                .transpose()
                .context("cannot decode captured terrain source")?;
            let source_entities = output
                .source_entities
                .map(|bytes| {
                    crate::world::decode_entity_chunk(nbt::read(bytes)?, pos).map(Arc::new)
                })
                .transpose()
                .context("cannot decode captured entity source")?;
            let source_poi = output
                .source_poi
                .map(|bytes| crate::world::decode_poi_chunk(nbt::read(bytes)?, pos).map(Arc::new))
                .transpose()
                .context("cannot decode captured POI source")?;
            let terrain = Arc::new(output.terrain);
            generated_terrain.insert(pos, Arc::clone(&terrain));
            ensure!(
                chunks
                    .insert(
                        pos,
                        MaterializedGeneratedChunk {
                            terrain,
                            source_terrain: source,
                            entities: output.entities.map(Arc::new),
                            source_entities,
                            poi: output.poi.map(Arc::new),
                            source_poi,
                        },
                    )
                    .is_none(),
                "duplicate materialized generated chunk"
            );
        }
        let center = *chunks.keys().next().expect("checked nonempty outputs");
        let area = |chunks| crate::world::ChunkArea {
            center,
            radius: 0,
            chunks,
            missing: Vec::new(),
        };
        let mut world = area(generated_terrain)
            .materialize_with_defaults_checked(dimension, defaults, &mut check)?;
        for (&pos, generated) in &chunks {
            check()?;
            let runtime_pos = ChunkPos { x: pos.x, z: pos.z };
            let generated_entities = world
                .saved_block_entities
                .remove(&runtime_pos)
                .context("generated block entities are missing")?;
            ensure!(
                !matches!(generated_entities, SavedBlockEntities::Unavailable),
                "generated block entities are unavailable"
            );
            world
                .live_block_entities
                .insert(runtime_pos, generated_entities);
            world.forget_saved_chunk_source(runtime_pos);
            world.saved_block_ticks.remove(&runtime_pos);
            world.saved_fluid_ticks.remove(&runtime_pos);
            if let Some(source) = &generated.source_terrain {
                validate_materialized_source_ticks(&source.value, "block_ticks", runtime_pos)?;
                validate_materialized_source_ticks(&source.value, "fluid_ticks", runtime_pos)?;
                let fingerprint = nbt::fingerprint(source)
                    .context("cannot fingerprint captured terrain source")?;
                let activation = crate::world::saved_chunk_activation_payload(&source.value);
                world.remember_saved_chunk_source_with_activation(
                    runtime_pos,
                    fingerprint,
                    activation,
                );
                let blocks = crate::world::saved_block_ticks(&source.value, runtime_pos);
                if !blocks.is_empty() {
                    world.saved_block_ticks.insert(runtime_pos, blocks);
                }
                let fluids = crate::world::saved_fluid_ticks(&source.value, runtime_pos);
                if !fluids.is_empty() {
                    world.saved_fluid_ticks.insert(runtime_pos, fluids);
                }
                let entities = crate::world::saved_block_entity_payload(&source.value);
                ensure!(
                    !matches!(entities, SavedBlockEntities::Unavailable),
                    "captured block entities are unavailable"
                );
                world.saved_block_entities.insert(runtime_pos, entities);
            }
        }
        check()?;
        Ok(MaterializedCapturedGeneration { world, chunks })
    }

    /// Preserve the existing treasure-only API while sharing the validation
    /// and atomic staging used by mixed structure-source changes.
    fn add_saved_treasure_sources(
        &mut self,
        dimension: DimensionId,
        sources: &[SavedTreasureSource<'_>],
    ) -> Result<()> {
        let combined: Vec<_> = sources
            .iter()
            .map(|source| SavedStructureSource {
                position: source.position,
                source: source.source,
                treasure_moves: source.moves,
                shipwreck_moves: &[],
                mineshaft_changes: &[],
                ocean_ruin_moves: &[],
                expected: source.expected,
                region_timestamp_seconds: source.region_timestamp_seconds,
            })
            .collect();
        self.add_saved_structure_sources(dimension, &combined)
    }

    /// Validate every source and replacement before changing the plan.
    fn add_saved_structure_sources(
        &mut self,
        dimension: DimensionId,
        sources: &[SavedStructureSource<'_>],
    ) -> Result<()> {
        ensure!(!sources.is_empty(), "no structure sources provided");
        let mut seen = BTreeSet::new();
        let mut pending = Vec::with_capacity(sources.len());
        for source in sources {
            let position = source.position;
            ensure!(seen.insert(position), "duplicate structure source");
            ensure!(
                !self
                    .chunks
                    .iter()
                    .any(|entry| entry.dimension == dimension && entry.draft.position() == position)
                    && !self
                        .generated_chunks
                        .iter()
                        .any(|entry| entry.dimension == dimension && entry.position == position)
                    && !self
                        .structure_sources
                        .iter()
                        .any(|entry| entry.dimension == dimension && entry.position == position),
                "world save plan contains a duplicate chunk"
            );
            let document = draft_structure_source(
                source.source,
                position,
                source.treasure_moves,
                source.shipwreck_moves,
                source.mineshaft_changes,
                source.ocean_ruin_moves,
            )?;
            ensure!(
                document.name == source.expected.name
                    && document.value.exact_eq(&source.expected.value),
                "structure source draft differs from validated moves"
            );
            let source_nbt = nbt::write(source.source)?;
            let replacement = nbt::write(&document)?;
            ensure!(
                source_nbt.len() <= nbt::MAX_NBT_BYTES && replacement.len() <= nbt::MAX_NBT_BYTES,
                "structure source exceeds NBT limit"
            );
            pending.push(PlannedStructureSource {
                dimension: dimension.clone(),
                position,
                source_nbt,
                replacement,
                region_timestamp_seconds: source.region_timestamp_seconds,
            });
        }
        self.structure_sources.extend(pending);
        Ok(())
    }

    /// Stage captured structure-source updates alongside generated chunks.
    /// This validates disk provenance and the supported treasure moves only;
    /// live state and all other generation effects still need reconciliation.
    /// On error the plan is unchanged.
    pub fn add_captured_treasure_sources(
        &mut self,
        dimension: DimensionId,
        sources: &[SavedTreasureSource<'_>],
    ) -> Result<()> {
        let combined: Vec<_> = sources
            .iter()
            .map(|source| SavedStructureSource {
                position: source.position,
                source: source.source,
                treasure_moves: source.moves,
                shipwreck_moves: &[],
                mineshaft_changes: &[],
                ocean_ruin_moves: &[],
                expected: source.expected,
                region_timestamp_seconds: source.region_timestamp_seconds,
            })
            .collect();
        self.add_captured_structure_sources(dimension, &combined)
    }

    /// Stage validated saved structure updates from one generation
    /// capture. Live state and all other effects still require reconciliation.
    pub fn add_captured_structure_sources(
        &mut self,
        dimension: DimensionId,
        sources: &[SavedStructureSource<'_>],
    ) -> Result<()> {
        ensure!(
            self.generation_settings.is_some()
                && self.generation_packs.is_some()
                && self.generation_source_session.is_some(),
            "complete generation context is required"
        );
        let captured: BTreeMap<_, _> = self
            .generation_dependencies
            .iter()
            .map(|entry| {
                (
                    (&entry.dimension, entry.kind, entry.position),
                    entry.source_nbt.as_deref(),
                )
            })
            .collect();
        for source in sources {
            let original = nbt::write(source.source)?;
            ensure!(
                captured.get(&(&dimension, RegionKind::Blocks, source.position))
                    == Some(&Some(original.as_slice())),
                "structure source differs from generation capture"
            );
        }
        self.add_saved_structure_sources(dimension, sources)
    }

    /// Require the exact generator settings used for generation to remain on
    /// disk until this plan commits. Other inputs, including packs and unsaved
    /// session changes, still require their own protection.
    pub fn require_generation_settings(
        &mut self,
        snapshot: &GenerationSettingsSnapshot,
    ) -> Result<()> {
        ensure!(
            self.generation_settings.is_none(),
            "generation settings already bound"
        );
        if let Some(session) = &self.generation_source_session {
            ensure!(
                Arc::ptr_eq(&session.shared, &snapshot.session.shared),
                "generation captures belong to different world sessions"
            );
        }
        self.generation_source_session = Some(snapshot.session.clone());
        self.generation_settings = Some(snapshot.clone());
        Ok(())
    }

    /// Add a single-lease capture as one operation. Conflicts leave the plan
    /// unchanged; callers must separately protect packs and live session edits.
    pub fn add_generation_inputs(
        &mut self,
        inputs: &crate::world::GenerationInputSnapshot,
    ) -> Result<()> {
        let mut pending = WorldSavePlan::new();
        pending.require_generation_settings(inputs.settings())?;
        pending.add_generation_sources(inputs.sources())?;
        ensure!(
            self.generation_settings.is_none(),
            "generation settings already bound"
        );
        if let Some(session) = &self.generation_source_session {
            let incoming = pending
                .generation_source_session
                .as_ref()
                .context("generation capture session is missing")?;
            ensure!(
                Arc::ptr_eq(&session.shared, &incoming.shared),
                "generation captures belong to different world sessions"
            );
        }
        let existing: BTreeSet<_> = self
            .generation_dependencies
            .iter()
            .map(|entry| (entry.dimension.clone(), entry.kind, entry.position))
            .collect();
        for entry in &pending.generation_dependencies {
            ensure!(
                !existing.contains(&(entry.dimension.clone(), entry.kind, entry.position)),
                "duplicate generation dependency"
            );
        }
        self.generation_source_session = pending.generation_source_session;
        self.generation_settings = pending.generation_settings;
        self.generation_dependencies
            .extend(pending.generation_dependencies);
        Ok(())
    }

    /// Bind all captured disk inputs, selected pack files and the saved pack
    /// selection to the same recoverable transaction.
    pub fn add_generation_context(
        &mut self,
        context: &crate::world::GenerationContextSnapshot,
    ) -> Result<()> {
        if let Some(existing) = &self.generation_packs {
            ensure!(
                existing.selection == *context.selection(),
                "generation data pack selection differs from the session"
            );
            if !Arc::ptr_eq(&existing.snapshot, context.packs()) {
                existing.snapshot.verify()?;
                context.packs().verify()?;
                ensure!(
                    existing.snapshot.fingerprint()? == context.packs().fingerprint()?,
                    "generation data packs differ from the session"
                );
            }
        }
        self.add_generation_inputs(context.inputs())?;
        if self.generation_packs.is_none() {
            self.generation_packs = Some(PlannedGenerationPacks {
                snapshot: Arc::clone(context.packs()),
                selection: context.selection().clone(),
            });
        }
        Ok(())
    }

    /// Require the selected world data packs used by a live session to stay
    /// unchanged through the same recoverable save transaction.
    pub fn require_world_data_packs(
        &mut self,
        packs: &crate::world::WorldDataPackSnapshot,
    ) -> Result<()> {
        ensure!(
            self.generation_packs.is_none(),
            "world data packs already bound"
        );
        let stamp = packs.stamp();
        ensure!(stamp.is_current(), "world data pack capture is stale");
        if let Some(session) = &self.generation_source_session {
            ensure!(
                stamp.belongs_to_session(session),
                "data packs belong to another world session"
            );
        }
        self.generation_source_session = Some(stamp.session.clone());
        self.generation_packs = Some(PlannedGenerationPacks {
            snapshot: Arc::clone(packs.packs()),
            selection: packs.selection().clone(),
        });
        Ok(())
    }

    /// Require an observed region entry to remain unchanged until commit.
    /// `None` means the entry was absent. Callers must capture every terrain,
    /// entity and POI input that generation actually observed, and separately
    /// protect unsaved in-memory edits and other world-generation inputs.
    pub fn add_generation_dependency(
        &mut self,
        dimension: DimensionId,
        kind: FreshRegionKind,
        position: crate::world::ChunkPos,
        source: Option<&nbt::NamedTag>,
    ) -> Result<()> {
        let kind = match kind {
            FreshRegionKind::Terrain => RegionKind::Blocks,
            FreshRegionKind::Entities => RegionKind::Entities,
            FreshRegionKind::Poi => RegionKind::Poi,
        };
        ensure!(
            !self.generation_dependencies.iter().any(|entry| {
                entry.dimension == dimension && entry.kind == kind && entry.position == position
            }),
            "duplicate generation dependency"
        );
        self.generation_dependencies
            .push(PlannedGenerationDependency::capture(
                dimension, kind, position, source,
            )?);
        Ok(())
    }

    /// Bind every disk entry in a locked generation capture to this save.
    /// All captures in a plan must belong to the same locked world session.
    /// This does not include unsaved simulation state or generation settings.
    pub fn add_generation_sources(
        &mut self,
        snapshot: &crate::world::GenerationSourceSnapshot,
    ) -> Result<()> {
        if let Some(session) = &self.generation_source_session {
            ensure!(
                Arc::ptr_eq(&session.shared, &snapshot.session.shared),
                "generation captures belong to different world sessions"
            );
        }
        let existing: BTreeSet<_> = self
            .generation_dependencies
            .iter()
            .map(|entry| (entry.dimension.clone(), entry.kind, entry.position))
            .collect();
        let mut pending = Vec::with_capacity(snapshot.chunks.len().saturating_mul(3));
        for (&position, chunk) in &snapshot.chunks {
            for (kind, document) in [
                (
                    RegionKind::Blocks,
                    chunk.terrain.as_ref().map(|v| v.document.as_ref()),
                ),
                (
                    RegionKind::Entities,
                    chunk.entities.as_ref().map(|v| v.document.as_ref()),
                ),
                (
                    RegionKind::Poi,
                    chunk.poi.as_ref().map(|v| v.document.as_ref()),
                ),
            ] {
                ensure!(
                    !existing.contains(&(snapshot.dimension.clone(), kind, position)),
                    "duplicate generation dependency"
                );
                pending.push(PlannedGenerationDependency::capture(
                    snapshot.dimension.clone(),
                    kind,
                    position,
                    document,
                )?);
            }
        }
        self.generation_dependencies.extend(pending);
        self.generation_source_session = Some(snapshot.session.clone());
        Ok(())
    }

    /// Stage a newly generated FULL chunk and its complete entity and POI
    /// storage actions. `None` means the corresponding region entry must be
    /// absent, not that it may be ignored. All three entries are checked for
    /// absence again at commit, including when their region files do not exist.
    /// The caller must prove generation and all cross-chunk effects complete;
    /// this method alone does not authorize saving an active game session.
    pub fn add_generated_chunk(
        &mut self,
        dimension: DimensionId,
        position: crate::world::ChunkPos,
        terrain: &nbt::NamedTag,
        entities: Option<&nbt::NamedTag>,
        poi: Option<&nbt::NamedTag>,
        region_timestamp_seconds: u32,
    ) -> Result<()> {
        ensure!(
            !self
                .chunks
                .iter()
                .any(|entry| entry.dimension == dimension && entry.draft.position() == position)
                && !self
                    .generated_chunks
                    .iter()
                    .any(|entry| entry.dimension == dimension && entry.position == position)
                && !self
                    .structure_sources
                    .iter()
                    .any(|entry| entry.dimension == dimension && entry.position == position),
            "world save plan contains a duplicate chunk"
        );
        ensure!(
            !self
                .entity_chunks
                .iter()
                .any(|entry| entry.dimension == dimension && entry.position == position)
                && !self
                    .poi_chunks
                    .iter()
                    .any(|entry| entry.dimension == dimension && entry.position == position),
            "world save plan contains duplicate chunk sidecars"
        );
        validate_chunk(&terrain.value, position.x, position.z)?;
        if let Some(document) = entities {
            validate_entity_document(document, position)?;
        }
        if let Some(document) = poi {
            crate::world::decode_poi_chunk(document.clone(), position)?;
        }
        let encode = |document: &nbt::NamedTag| -> Result<Vec<u8>> {
            let bytes = nbt::write(document)?;
            ensure!(
                bytes.len() <= nbt::MAX_NBT_BYTES,
                "generated chunk exceeds NBT limit"
            );
            Ok(bytes)
        };
        // Encode all documents before modifying the plan, so any error leaves
        // it unchanged and a caller can correct the complete batch.
        let terrain = encode(terrain)?;
        let entities = entities.map(encode).transpose()?;
        let poi = poi.map(encode).transpose()?;
        self.generated_chunks.push(PlannedGeneratedChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: None,
            captured: false,
            document: terrain,
            region_timestamp_seconds,
        });
        self.entity_chunks.push(PlannedEntityChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: None,
            replacement: entities,
            region_timestamp_seconds,
        });
        self.poi_chunks.push(PlannedEntityChunk {
            dimension,
            position,
            source_nbt: None,
            replacement: poi,
            region_timestamp_seconds,
        });
        Ok(())
    }

    /// Stage a complete captured generation batch, including protochunk
    /// replacements, as one in-memory operation. Every source must belong to
    /// the already bound generation context. No live-session save is implied.
    pub fn add_captured_generated_chunks(
        &mut self,
        dimension: DimensionId,
        chunks: &[CapturedGeneratedChunk<'_>],
    ) -> Result<()> {
        ensure!(!chunks.is_empty(), "no captured generated chunks");
        ensure!(
            self.generation_settings.is_some()
                && self.generation_packs.is_some()
                && self.generation_source_session.is_some(),
            "complete generation context is required"
        );
        let captured: BTreeMap<_, _> = self
            .generation_dependencies
            .iter()
            .map(|entry| {
                (
                    (&entry.dimension, entry.kind, entry.position),
                    entry.source_nbt.as_deref(),
                )
            })
            .collect();
        let occupied: BTreeSet<_> = self
            .chunks
            .iter()
            .filter(|entry| entry.dimension == dimension)
            .map(|entry| entry.draft.position())
            .chain(
                self.generated_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.structure_sources
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.entity_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.poi_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .collect();
        let encode = |document: &nbt::NamedTag| -> Result<Vec<u8>> {
            let bytes = nbt::write(document)?;
            ensure!(
                bytes.len() <= nbt::MAX_NBT_BYTES,
                "generated chunk exceeds NBT limit"
            );
            Ok(bytes)
        };
        let mut seen = BTreeSet::new();
        let mut terrain = Vec::with_capacity(chunks.len());
        let mut entities = Vec::with_capacity(chunks.len());
        let mut poi = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let position = chunk.position;
            ensure!(
                seen.insert(position) && !occupied.contains(&position),
                "world save plan contains duplicate chunk data"
            );
            if let Some(source) = chunk.source_terrain {
                validate_generation_chunk(&source.value, position.x, position.z)?;
                ensure!(
                    !matches!(source.value.get("Status"), Some(Tag::String(status)) if status.matches("minecraft:full")),
                    "captured FULL chunks cannot be replaced as generated protochunks"
                );
            }
            if let Some(source) = chunk.source_entities {
                validate_entity_document(source, position)?;
            }
            if let Some(source) = chunk.source_poi {
                crate::world::decode_poi_chunk(source.clone(), position)?;
            }
            validate_chunk(&chunk.terrain.value, position.x, position.z)?;
            if let Some(document) = chunk.entities {
                validate_entity_document(document, position)?;
            }
            if let Some(document) = chunk.poi {
                crate::world::decode_poi_chunk(document.clone(), position)?;
            }
            let terrain_source = chunk.source_terrain.map(&encode).transpose()?;
            let entity_source = chunk.source_entities.map(&encode).transpose()?;
            let poi_source = chunk.source_poi.map(&encode).transpose()?;
            for (kind, source) in [
                (RegionKind::Blocks, &terrain_source),
                (RegionKind::Entities, &entity_source),
                (RegionKind::Poi, &poi_source),
            ] {
                ensure!(
                    captured.get(&(&dimension, kind, position)) == Some(&source.as_deref()),
                    "chunk source differs from generation capture"
                );
            }
            terrain.push(PlannedGeneratedChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: terrain_source,
                captured: true,
                document: encode(chunk.terrain)?,
                region_timestamp_seconds: chunk.region_timestamp_seconds,
            });
            entities.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: entity_source,
                replacement: chunk.entities.map(&encode).transpose()?,
                region_timestamp_seconds: chunk.region_timestamp_seconds,
            });
            poi.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: poi_source,
                replacement: chunk.poi.map(&encode).transpose()?,
                region_timestamp_seconds: chunk.region_timestamp_seconds,
            });
        }
        validate_known_generation_entity_identities(
            &dimension,
            &self.generation_dependencies,
            self.generated_chunks.iter().chain(&terrain),
            self.entity_chunks.iter().chain(&entities),
        )?;
        self.generated_chunks.extend(terrain);
        self.entity_chunks.extend(entities);
        self.poi_chunks.extend(poi);
        Ok(())
    }

    /// Transfer a completed generation pass's region drafts into this plan.
    /// Every entity and POI entry must have terrain in the same batch; missing
    /// sidecars mean that their region entries must be absent at commit. The
    /// caller must establish complete entity/POI coverage and all generation
    /// dependencies before invoking this method. No session save is implied.
    /// On error the existing plan is unchanged.
    pub fn add_generated_regions(
        &mut self,
        dimension: DimensionId,
        regions: impl IntoIterator<Item = FreshRegionDraft>,
    ) -> Result<()> {
        type Entries = BTreeMap<crate::world::ChunkPos, (Vec<u8>, u32)>;
        let mut terrain = Entries::new();
        let mut entities = Entries::new();
        let mut poi = Entries::new();
        let mut region_keys = BTreeSet::new();
        for region in regions {
            ensure!(!region.chunks.is_empty(), "generated region is empty");
            ensure!(
                region_keys.insert((region.kind, region.region_x, region.region_z)),
                "duplicate generated region"
            );
            let entries = match region.kind {
                FreshRegionKind::Terrain => &mut terrain,
                FreshRegionKind::Entities => &mut entities,
                FreshRegionKind::Poi => &mut poi,
            };
            for (position, data) in region.chunks {
                ensure!(
                    entries.insert(position, data).is_none(),
                    "duplicate generated chunk"
                );
            }
        }
        ensure!(!terrain.is_empty(), "no generated terrain chunks");
        ensure!(
            entities.keys().all(|pos| terrain.contains_key(pos))
                && poi.keys().all(|pos| terrain.contains_key(pos)),
            "generated sidecar has no terrain in the batch"
        );
        let occupied: BTreeSet<_> = self
            .chunks
            .iter()
            .filter(|entry| entry.dimension == dimension)
            .map(|entry| entry.draft.position())
            .chain(
                self.generated_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.structure_sources
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.entity_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.poi_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .collect();
        ensure!(
            terrain.keys().all(|pos| !occupied.contains(pos)),
            "world save plan contains duplicate generated chunk data"
        );
        // FreshRegionDraft validated and encoded each document before it was
        // inserted. Move those bytes directly rather than re-encoding them.
        for (position, (document, timestamp)) in terrain {
            self.generated_chunks.push(PlannedGeneratedChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: None,
                captured: false,
                document,
                region_timestamp_seconds: timestamp,
            });
            let entity = entities.remove(&position);
            self.entity_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: None,
                region_timestamp_seconds: entity.as_ref().map_or(timestamp, |(_, time)| *time),
                replacement: entity.map(|(bytes, _)| bytes),
            });
            let point = poi.remove(&position);
            self.poi_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: None,
                region_timestamp_seconds: point.as_ref().map_or(timestamp, |(_, time)| *time),
                replacement: point.map(|(bytes, _)| bytes),
            });
        }
        Ok(())
    }

    /// Add generated regions and all changed saved treasure sources as one
    /// in-memory operation. The caller must prove generation completeness and
    /// bind every captured disk, pack and live-session dependency separately.
    pub fn add_generated_regions_with_treasure_sources(
        &mut self,
        dimension: DimensionId,
        regions: impl IntoIterator<Item = FreshRegionDraft>,
        sources: &[SavedTreasureSource<'_>],
    ) -> Result<()> {
        let mut pending = WorldSavePlan::new();
        pending.add_generated_regions(dimension.clone(), regions)?;
        if !sources.is_empty() {
            pending.add_saved_treasure_sources(dimension.clone(), sources)?;
        }
        let occupied_terrain: BTreeSet<_> = self
            .chunks
            .iter()
            .filter(|entry| entry.dimension == dimension)
            .map(|entry| entry.draft.position())
            .chain(
                self.generated_chunks
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .chain(
                self.structure_sources
                    .iter()
                    .filter(|entry| entry.dimension == dimension)
                    .map(|entry| entry.position),
            )
            .collect();
        ensure!(
            pending
                .generated_chunks
                .iter()
                .map(|entry| entry.position)
                .chain(pending.structure_sources.iter().map(|entry| entry.position))
                .all(|pos| !occupied_terrain.contains(&pos)),
            "world save plan contains a duplicate chunk"
        );
        let occupied_sidecars: BTreeSet<_> = self
            .entity_chunks
            .iter()
            .chain(&self.poi_chunks)
            .filter(|entry| entry.dimension == dimension)
            .map(|entry| entry.position)
            .collect();
        ensure!(
            pending
                .generated_chunks
                .iter()
                .all(|entry| !occupied_sidecars.contains(&entry.position)),
            "world save plan contains duplicate chunk sidecars"
        );
        self.generated_chunks.extend(pending.generated_chunks);
        self.structure_sources.extend(pending.structure_sources);
        self.entity_chunks.extend(pending.entity_chunks);
        self.poi_chunks.extend(pending.poi_chunks);
        Ok(())
    }

    pub fn poi_chunk_count(&self) -> usize {
        self.poi_chunks.len()
    }

    pub fn has_weather(&self) -> bool {
        self.weather.is_some()
    }

    pub fn has_random_sequences(&self) -> bool {
        self.random_sequences.is_some()
    }

    pub fn has_scoreboard(&self) -> bool {
        self.scoreboard.is_some()
    }

    pub fn has_level_time(&self) -> bool {
        self.level_time.is_some()
    }

    /// Add a POI chunk to a coordinated partial transaction. The caller must
    /// validate every POI effect, terrain edit and villager ticket change.
    /// This API does not authorize saving an active gameplay session.
    pub fn add_poi_chunk(
        &mut self,
        dimension: DimensionId,
        position: crate::world::ChunkPos,
        source: Option<&nbt::NamedTag>,
        document: &nbt::NamedTag,
        region_timestamp_seconds: u32,
        mut validate: impl FnMut(Option<&nbt::NamedTag>, &nbt::NamedTag) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self
                .poi_chunks
                .iter()
                .any(|chunk| chunk.dimension == dimension && chunk.position == position),
            "world save plan contains a duplicate POI chunk"
        );
        validate(source, document)?;
        validate_poi_preservation(source, document, position)?;
        self.poi_chunks.push(PlannedEntityChunk {
            dimension,
            position,
            source_nbt: source.map(nbt::write).transpose()?,
            replacement: Some(nbt::write(document)?),
            region_timestamp_seconds,
        });
        Ok(())
    }

    /// Add an entity chunk to a coordinated partial save. The caller must
    /// validate entity ownership, movement and all simulated side effects.
    /// Missing entity directories are created before region staging and may
    /// remain empty if staging fails or the process is interrupted.
    pub fn add_entity_chunk(
        &mut self,
        dimension: DimensionId,
        position: crate::world::ChunkPos,
        source: Option<&nbt::NamedTag>,
        document: &nbt::NamedTag,
        region_timestamp_seconds: u32,
        mut validate: impl FnMut(Option<&nbt::NamedTag>, &nbt::NamedTag) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self
                .entity_chunks
                .iter()
                .any(|chunk| chunk.dimension == dimension && chunk.position == position),
            "world save plan contains a duplicate entity chunk"
        );
        validate(source, document)?;
        if let Some(source) = source {
            validate_entity_document(source, position)?;
            ensure!(
                source.name == document.name
                    && source.value.get("DataVersion") == document.value.get("DataVersion")
                    && source.value.get("Position") == document.value.get("Position"),
                "entity chunk identity changed"
            );
            let Tag::Compound(before) = &source.value else {
                unreachable!()
            };
            let Tag::Compound(after) = &document.value else {
                anyhow::bail!("entity chunk must be a compound")
            };
            let other_fields = |fields: &[(nbt::JavaString, Tag)]| {
                fields
                    .iter()
                    .filter(|(name, _)| {
                        !["DataVersion", "Position", "Entities"]
                            .iter()
                            .any(|key| name.matches(key))
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let encoded_fields = |fields: &[(nbt::JavaString, Tag)]| {
                nbt::write(&nbt::NamedTag {
                    name: "".into(),
                    value: Tag::Compound(other_fields(fields)),
                })
            };
            ensure!(
                encoded_fields(before)? == encoded_fields(after)?,
                "unrecognized entity chunk fields changed"
            );
        }
        let empty = validate_entity_document(document, position)?;
        let Tag::Compound(fields) = &document.value else {
            unreachable!()
        };
        let has_extra_fields = fields.iter().any(|(name, _)| {
            !["DataVersion", "Position", "Entities"]
                .iter()
                .any(|key| name.matches(key))
        });
        let preserve_empty = !document.name.0.is_empty() || has_extra_fields;
        self.entity_chunks.push(PlannedEntityChunk {
            dimension,
            position,
            source_nbt: source.map(nbt::write).transpose()?,
            replacement: if empty && !preserve_empty {
                None
            } else {
                Some(nbt::write(document)?)
            },
            region_timestamp_seconds,
        });
        Ok(())
    }

    /// Add one existing player's replacement to the same transaction as all
    /// planned chunks. The caller must validate the player-state draft against
    /// its captured source before adding it.
    pub fn add_player_data(
        &mut self,
        uuid_words: [i32; 4],
        source: &crate::nbt::NamedTag,
        document: &crate::nbt::NamedTag,
        mut validate: impl FnMut(&crate::nbt::NamedTag, &crate::nbt::NamedTag) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            !self
                .players
                .iter()
                .any(|player| player.uuid_words == uuid_words),
            "world save plan contains duplicate player data"
        );
        validate(source, document)?;
        validate_player_document(source)?;
        validate_player_document(document)?;
        self.players.push(PlannedPlayerData {
            uuid_words,
            source_nbt: Some(nbt::write(source)?),
            document: document.clone(),
        });
        Ok(())
    }

    /// Stage changed statistics with the matching player's data. The caller is
    /// still responsible for including all other consequences of gameplay.
    pub fn add_player_statistics(
        &mut self,
        uuid_words: [i32; 4],
        statistics: &crate::statistics::PlayerStatistics,
    ) -> Result<()> {
        ensure!(statistics.is_dirty(), "statistics contain no changes");
        ensure!(
            !self
                .statistics
                .iter()
                .any(|entry| entry.uuid_words == uuid_words),
            "world save plan contains duplicate player statistics"
        );
        let replacement = statistics.draft()?.context("statistics draft is absent")?;
        self.statistics.push(PlannedPlayerStatistics {
            uuid_words,
            source: statistics.source().map(<[u8]>::to_vec),
            replacement,
        });
        Ok(())
    }

    /// Stage a first local player and its level.dat identity together. This
    /// only coordinates these files; it does not authorize a gameplay save.
    pub fn add_new_singleplayer(
        &mut self,
        uuid_words: [i32; 4],
        level_source: &nbt::NamedTag,
        game_time: i64,
        player: &nbt::NamedTag,
        mut validate: impl FnMut(&nbt::NamedTag) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.level_time.is_none(),
            "world save plan contains duplicate level data"
        );
        ensure!(
            !self
                .players
                .iter()
                .any(|entry| entry.uuid_words == uuid_words),
            "world save plan contains duplicate player data"
        );
        validate_player_document(player)?;
        let Tag::Compound(player_fields) = &player.value else {
            unreachable!()
        };
        let uuids: Vec<_> = player_fields
            .iter()
            .filter(|(name, _)| name.matches("UUID"))
            .collect();
        ensure!(
            matches!(uuids.as_slice(), [(_, Tag::IntArray(words))] if words.as_slice() == uuid_words),
            "new player UUID does not match its filename"
        );
        validate(player)?;

        let mut level = crate::world::WorldReader::update_level_game_time(level_source, game_time)?;
        let Tag::Compound(root) = &mut level.value else {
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
        ensure!(
            !data
                .iter()
                .any(|(name, _)| name.matches("singleplayer_uuid")),
            "level already contains a singleplayer UUID"
        );
        data.push((
            "singleplayer_uuid".into(),
            Tag::IntArray(uuid_words.to_vec()),
        ));
        let source_nbt = nbt::write(level_source)?;
        nbt::write(&level)?;
        self.level_time = Some(PlannedLevelTime {
            source_nbt,
            document: level,
        });
        self.players.push(PlannedPlayerData {
            uuid_words,
            source_nbt: None,
            document: player.clone(),
        });
        Ok(())
    }

    /// Add a replacement for the 26.3 shared clock file to this transaction.
    /// Unknown document and per-clock fields are carried forward from `source`.
    pub fn add_world_clocks(
        &mut self,
        source: &crate::nbt::NamedTag,
        clocks: &BTreeMap<DimensionId, crate::world::SavedClock>,
    ) -> Result<()> {
        ensure!(
            self.world_clocks.is_none(),
            "world save plan contains duplicate world clocks"
        );
        let document = crate::world::WorldReader::update_world_clock_document(source, clocks)?;
        self.world_clocks = Some(PlannedSharedData {
            source_nbt: Some(nbt::write(source)?),
            document,
        });
        Ok(())
    }

    /// Create the clock file only if it is still absent at commit time.
    pub fn add_new_world_clocks(
        &mut self,
        clocks: &BTreeMap<DimensionId, crate::world::SavedClock>,
    ) -> Result<()> {
        ensure!(
            self.world_clocks.is_none(),
            "world save plan contains duplicate world clocks"
        );
        self.world_clocks = Some(PlannedSharedData {
            source_nbt: None,
            document: crate::world::WorldReader::create_world_clock_document(clocks)?,
        });
        Ok(())
    }

    /// Stage shared 26.3 weather with all unknown source fields preserved.
    /// An absent source requires the file still to be absent at commit time.
    pub fn add_weather(
        &mut self,
        source: Option<&nbt::NamedTag>,
        weather: crate::world::SavedWeather,
    ) -> Result<()> {
        ensure!(
            self.weather.is_none(),
            "world save plan contains duplicate weather data"
        );
        let document = crate::world::WorldReader::update_weather_document(source, weather)?;
        self.weather = Some(PlannedSharedData {
            source_nbt: source.map(nbt::write).transpose()?,
            document,
        });
        Ok(())
    }

    /// Stage a changed shared random stream in the same transaction as its consumers.
    pub fn add_random_sequences(
        &mut self,
        sequences: &crate::random_sequences::RandomSequences,
    ) -> Result<()> {
        ensure!(
            self.random_sequences.is_none(),
            "duplicate random sequence data"
        );
        ensure!(sequences.is_dirty(), "random sequences have not changed");
        let document = sequences.draft()?;
        crate::random_sequences::RandomSequences::read(Some(document.clone()))?;
        self.random_sequences = Some(PlannedSharedData {
            source_nbt: sequences.source().map(nbt::write).transpose()?,
            document,
        });
        Ok(())
    }

    /// Stage a changed scoreboard alongside all other effects of the event.
    /// This partial transaction does not authorize saving a gameplay session.
    pub fn add_scoreboard(&mut self, scoreboard: &crate::scoreboard::Scoreboard) -> Result<()> {
        ensure!(self.scoreboard.is_none(), "duplicate scoreboard data");
        ensure!(scoreboard.is_dirty(), "scoreboard has not changed");
        let document = scoreboard
            .draft()?
            .context("scoreboard source is missing")?;
        crate::scoreboard::Scoreboard::read(Some(document.clone()))?;
        self.scoreboard = Some(PlannedSharedData {
            source_nbt: scoreboard.source().map(nbt::write).transpose()?,
            document,
        });
        Ok(())
    }

    /// Stage a time-only level.dat update and preserve every other NBT field.
    pub fn add_level_time(&mut self, source: &nbt::NamedTag, time: i64) -> Result<()> {
        ensure!(
            self.level_time.is_none(),
            "world save plan contains duplicate level data"
        );
        let document = crate::world::WorldReader::update_level_game_time(source, time)?;
        self.level_time = Some(PlannedLevelTime {
            source_nbt: nbt::write(source)?,
            document,
        });
        Ok(())
    }
}

#[derive(Debug)]
pub struct WorldSaveResult {
    pub region_paths: Vec<PathBuf>,
    pub entity_region_paths: Vec<PathBuf>,
    pub poi_region_paths: Vec<PathBuf>,
    pub player_paths: Vec<PathBuf>,
    pub statistics_paths: Vec<PathBuf>,
    pub world_clocks_path: Option<PathBuf>,
    pub weather_path: Option<PathBuf>,
    pub random_sequences_path: Option<PathBuf>,
    pub scoreboard_path: Option<PathBuf>,
    pub level_path: Option<PathBuf>,
    pub backup_directory: PathBuf,
}

fn validate_weather_document(document: &nbt::NamedTag) -> Result<()> {
    crate::world::parse_weather_data(document)?;
    Ok(())
}

fn validate_world_clock_document(document: &nbt::NamedTag) -> Result<()> {
    crate::world::parse_world_clocks(document)?;
    Ok(())
}

fn validate_random_sequences_document(document: &nbt::NamedTag) -> Result<()> {
    crate::random_sequences::RandomSequences::read(Some(document.clone()))?;
    Ok(())
}

fn validate_scoreboard_document(document: &nbt::NamedTag) -> Result<()> {
    crate::scoreboard::Scoreboard::read(Some(document.clone()))?;
    Ok(())
}

fn validate_named_chest_sequences(
    changes: &[&crate::edit::CheckedChestInventory],
    planned: Option<&PlannedSharedData>,
) -> Result<Option<i64>> {
    let mut proofs: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut seed = None;
    for proof in changes
        .iter()
        .filter_map(|change| change.generated.as_ref())
    {
        let Some(sequence) = &proof.sequence else {
            continue;
        };
        if let Some(existing) = seed {
            ensure!(
                existing == sequence.world_seed,
                "chest loot world seeds differ"
            );
        } else {
            seed = Some(sequence.world_seed);
        }
        proofs
            .entry(sequence.id.clone())
            .or_default()
            .push(sequence);
    }
    let Some(seed) = seed else { return Ok(None) };
    let planned = planned.context("named chest loot requires a random-sequence transaction")?;
    let source = crate::random_sequences::RandomSequences::read(
        planned
            .source_nbt
            .as_ref()
            .map(|bytes| nbt::read(bytes))
            .transpose()?,
    )?;
    let replacement =
        crate::random_sequences::RandomSequences::read(Some(planned.document.clone()))?;
    for (id, events) in proofs {
        let id = format!("{}:{}", id.namespace, id.path);
        let mut current = source.get(&id, seed)?.state();
        let mut by_start = BTreeMap::new();
        for event in events {
            ensure!(
                by_start.insert(event.before, event.after).is_none(),
                "ambiguous chest loot random sequence order"
            );
        }
        while !by_start.is_empty() {
            current = by_start
                .remove(&current)
                .context("chest loot random sequence has a gap")?;
        }
        ensure!(
            replacement.get(&id, seed)?.state() == current,
            "saved random sequence does not match chest loot"
        );
    }
    Ok(Some(seed))
}

fn validate_poi_preservation(
    source: Option<&nbt::NamedTag>,
    document: &nbt::NamedTag,
    position: crate::world::ChunkPos,
) -> Result<()> {
    let after = crate::world::decode_poi_chunk(document.clone(), position)?;
    let Some(source) = source else { return Ok(()) };
    let before = crate::world::decode_poi_chunk(source.clone(), position)?;
    ensure!(source.name == document.name, "POI chunk root name changed");
    fn extras(tag: &Tag, known: &[&str]) -> Result<Vec<u8>> {
        let Tag::Compound(fields) = tag else {
            anyhow::bail!("POI value must be a compound")
        };
        nbt::write(&nbt::NamedTag {
            name: "".into(),
            value: Tag::Compound(
                fields
                    .iter()
                    .filter(|(name, _)| !known.iter().any(|key| name.matches(key)))
                    .cloned()
                    .collect(),
            ),
        })
    }
    let empty = extras(&Tag::Compound(vec![]), &[])?;
    ensure!(
        extras(&source.value, &["DataVersion", "Sections"])?
            == extras(&document.value, &["DataVersion", "Sections"])?,
        "unrecognized POI chunk fields changed"
    );
    let before_sections = source.value.get("Sections").unwrap();
    let after_sections = document.value.get("Sections").unwrap();
    for (y, section) in &before.sections {
        let key = y.to_string();
        let raw_before = before_sections.get(&key).unwrap();
        let raw_after = after_sections.get(&key);
        let section_extra = extras(raw_before, &["Valid", "Records"])?;
        match raw_after {
            Some(raw) => ensure!(
                section_extra == extras(raw, &["Valid", "Records"])?,
                "unrecognized POI section fields changed"
            ),
            None => ensure!(
                section_extra == empty,
                "removing POI section would discard unrecognized fields"
            ),
        }
        let Some(Tag::List {
            values: old_records,
            ..
        }) = raw_before.get("Records")
        else {
            unreachable!()
        };
        let new_records = raw_after
            .and_then(|raw| raw.get("Records"))
            .and_then(|value| match value {
                Tag::List { values, .. } => Some(values.as_slice()),
                _ => None,
            })
            .unwrap_or(&[]);
        let decoded_after = after.sections.get(y);
        for (record, old_raw) in section.records.iter().zip(old_records) {
            let old_extra = extras(old_raw, &["pos", "type", "free_tickets"])?;
            let new_index = decoded_after.and_then(|section| {
                section
                    .records
                    .iter()
                    .position(|entry| entry.position == record.position)
            });
            match new_index {
                Some(index) => ensure!(
                    old_extra == extras(&new_records[index], &["pos", "type", "free_tickets"])?,
                    "unrecognized POI record fields changed"
                ),
                None => ensure!(
                    old_extra == empty,
                    "removing POI record would discard unrecognized fields"
                ),
            }
        }
    }
    Ok(())
}

/// Explicit UUIDs are checked across the loaded entities of one dimension.
/// Missing UUIDs are left to Java's entity decoder and are not proof of identity.
pub(crate) fn collect_fresh_entity_identities(
    document: &nbt::NamedTag,
    seen: &mut BTreeSet<[i32; 4]>,
) -> Result<()> {
    collect_entity_identities(document.value.get("Entities"), seen)
}

fn collect_entity_identities(list: Option<&Tag>, seen: &mut BTreeSet<[i32; 4]>) -> Result<()> {
    use nbt::TagType;
    let mut pending: Vec<&Tag> = match list {
        None => Vec::new(),
        Some(Tag::List {
            element_type: TagType::Compound,
            values,
        }) => values.iter().collect(),
        Some(Tag::List {
            element_type: TagType::End,
            values,
        }) if values.is_empty() => Vec::new(),
        _ => anyhow::bail!("generated entity list is invalid"),
    };
    while let Some(entity) = pending.pop() {
        let Tag::Compound(fields) = entity else {
            anyhow::bail!("generated entity must be a compound");
        };
        let mut uuids = fields.iter().filter(|(name, _)| name.matches("UUID"));
        if let Some((_, value)) = uuids.next() {
            ensure!(uuids.next().is_none(), "duplicate entity UUID field");
            let Tag::IntArray(words) = value else {
                anyhow::bail!("generated entity UUID must be an int array");
            };
            let uuid: [i32; 4] = words
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("generated entity UUID must contain four integers"))?;
            ensure!(
                seen.insert(uuid),
                "duplicate generated entity UUID {uuid:?}"
            );
        }
        let mut passengers = fields.iter().filter(|(name, _)| name.matches("Passengers"));
        if let Some((_, value)) = passengers.next() {
            ensure!(passengers.next().is_none(), "duplicate Passengers field");
            match value {
                Tag::List {
                    element_type: TagType::Compound,
                    values,
                } => pending.extend(values),
                Tag::List {
                    element_type: TagType::End,
                    values,
                } if values.is_empty() => {}
                _ => anyhow::bail!("generated entity Passengers must be a compound list"),
            }
        }
    }
    Ok(())
}

fn capture_dependency_entity_identities(
    kind: RegionKind,
    document: &nbt::NamedTag,
) -> Option<std::result::Result<Vec<[i32; 4]>, String>> {
    let list = match kind {
        RegionKind::Blocks => {
            if matches!(document.value.get("Status"), Some(Tag::String(status)) if status.matches("minecraft:full"))
            {
                return None;
            }
            let Tag::Compound(fields) = &document.value else {
                return Some(Err("captured protochunk root is invalid".into()));
            };
            let mut lists = fields.iter().filter(|(name, _)| name.matches("entities"));
            let first = lists.next().map(|(_, value)| value);
            if lists.next().is_some() {
                return Some(Err("duplicate protochunk entities field".into()));
            }
            first
        }
        RegionKind::Entities => document.value.get("Entities"),
        RegionKind::Poi => None,
    }?;
    let mut seen = BTreeSet::new();
    Some(
        collect_entity_identities(Some(list), &mut seen)
            .map(|()| seen.into_iter().collect())
            .map_err(|error| format!("{error:#}")),
    )
}

fn merge_captured_entity_identities(
    dependency: &PlannedGenerationDependency,
    seen: &mut BTreeSet<[i32; 4]>,
) -> Result<()> {
    if let Some(identities) = &dependency.entity_identities {
        let identities = identities
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        for &uuid in identities {
            ensure!(
                seen.insert(uuid),
                "duplicate generated entity UUID {uuid:?}"
            );
        }
    }
    Ok(())
}

/// Check explicit UUIDs in staged entity documents and unchanged sidecars and
/// protochunks included in the same capture. Other chunks and live entities
/// are not covered by this check.
fn validate_known_generation_entity_identities<'a>(
    dimension: &DimensionId,
    dependencies: &[PlannedGenerationDependency],
    terrain: impl IntoIterator<Item = &'a PlannedGeneratedChunk>,
    planned: impl IntoIterator<Item = &'a PlannedEntityChunk>,
) -> Result<()> {
    let replaced_terrain: BTreeSet<_> = terrain
        .into_iter()
        .filter(|entry| &entry.dimension == dimension)
        .map(|entry| entry.position)
        .collect();
    let planned: Vec<_> = planned
        .into_iter()
        .filter(|entry| &entry.dimension == dimension)
        .collect();
    let replaced: BTreeSet<_> = planned.iter().map(|entry| entry.position).collect();
    let mut seen = BTreeSet::new();
    for dependency in dependencies.iter().filter(|entry| {
        &entry.dimension == dimension
            && entry.kind == RegionKind::Blocks
            && !replaced_terrain.contains(&entry.position)
    }) {
        merge_captured_entity_identities(dependency, &mut seen)
            .context("captured protochunk entity identities conflict")?;
    }
    for dependency in dependencies.iter().filter(|entry| {
        &entry.dimension == dimension
            && entry.kind == RegionKind::Entities
            && !replaced.contains(&entry.position)
    }) {
        merge_captured_entity_identities(dependency, &mut seen)
            .context("captured entity identities conflict")?;
    }
    for entry in planned {
        if let Some(document) = &entry.replacement {
            collect_fresh_entity_identities(&nbt::read(document)?, &mut seen)
                .context("generated entity identities conflict")?;
        }
    }
    Ok(())
}

fn validate_entity_document(
    document: &nbt::NamedTag,
    position: crate::world::ChunkPos,
) -> Result<bool> {
    let Tag::Compound(fields) = &document.value else {
        anyhow::bail!("entity chunk must be a compound")
    };
    for key in ["DataVersion", "Position", "Entities"] {
        ensure!(
            fields.iter().filter(|(name, _)| name.matches(key)).count() <= 1,
            "duplicate entity chunk {key}"
        );
    }
    crate::world::decode_entity_chunk(document.clone(), position)?;
    Ok(match document.value.get("Entities") {
        None => true,
        Some(Tag::List { values, .. }) => values.is_empty(),
        _ => unreachable!("entity list was validated"),
    })
}

fn validate_player_document(document: &crate::nbt::NamedTag) -> Result<()> {
    let crate::nbt::Tag::Compound(fields) = &document.value else {
        anyhow::bail!("player data must be an NBT compound")
    };
    let versions: Vec<_> = fields
        .iter()
        .filter(|(name, _)| name.matches("DataVersion"))
        .collect();
    ensure!(
        matches!(
            versions.as_slice(),
            [(_, crate::nbt::Tag::Int(TARGET_DATA_VERSION))]
        ),
        "player data must contain one Minecraft 26.3 DataVersion"
    );
    nbt::write(document).context("cannot encode player data")?;
    Ok(())
}

fn player_data_filename(uuid_words: [i32; 4]) -> String {
    let mut bytes = [0; 16];
    for (index, word) in uuid_words.iter().enumerate() {
        bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    format!(
        "{}-{}-{}-{}-{}.dat",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// A recoverable native save was interrupted; opening must wait for recovery.
#[derive(Debug)]
pub struct InterruptedWorldSave;

/// Result of resolving a native save record while the world remains locked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorldSaveRecovery {
    NoPending,
    RolledBack,
    Committed,
}

impl std::fmt::Display for InterruptedWorldSave {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "an interrupted Minecraft Native save needs recovery before this world can be opened",
        )
    }
}

impl std::error::Error for InterruptedWorldSave {}

/// Another process or session currently holds the world's Java lock.
#[derive(Debug)]
pub struct WorldInUse;

impl std::fmt::Display for WorldInUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("world is already in use")
    }
}

impl std::error::Error for WorldInUse {}

/// Keeps the vanilla session lock alive while a world is in use. Clones share
/// the same OS lock, including across the client and its chunk reader.
#[derive(Clone)]
pub struct WorldSessionGuard {
    shared: Arc<SessionLock>,
}

/// Immutable generator settings captured under the world's session lock.
/// This does not capture data packs or unsaved simulation state.
#[derive(Clone)]
pub struct GenerationSettingsSnapshot {
    session: WorldSessionGuard,
    raw: Arc<[u8]>,
    document: Arc<nbt::NamedTag>,
    seed: i64,
}

impl GenerationSettingsSnapshot {
    pub fn document(&self) -> &nbt::NamedTag {
        &self.document
    }

    pub fn seed(&self) -> i64 {
        self.seed
    }

    pub(crate) fn matches_capture(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.session.shared, &other.session.shared)
            && self.seed == other.seed
            && self.raw == other.raw
    }
}

/// Identity of the world state used for one asynchronous read request.
#[derive(Clone)]
pub struct WorldReadStamp {
    session: WorldSessionGuard,
    epoch: u64,
}

/// Disk reads are temporarily unavailable while a source capture or writer
/// owns the world I/O reservation. Callers may retry with a still-current stamp.
#[derive(Debug)]
pub struct WorldIoBusy;

impl std::fmt::Display for WorldIoBusy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("world write is in progress")
    }
}

impl std::error::Error for WorldIoBusy {}

/// Keeps a writer from proceeding while a current read result is attached.
pub struct WorldReadLease<'a> {
    _guard: MutexGuard<'a, ()>,
}

impl WorldReadStamp {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Check identity, not merely an epoch that another world may also have.
    pub fn belongs_to_session(&self, session: &WorldSessionGuard) -> bool {
        Arc::ptr_eq(&self.session.shared, &session.shared)
    }

    /// Compare both the locked world session and its observed write epoch.
    pub fn same_revision(&self, other: &Self) -> bool {
        self.epoch == other.epoch && Arc::ptr_eq(&self.session.shared, &other.session.shared)
    }

    pub fn is_current(&self) -> bool {
        // Captures reserve disk I/O but do not modify it or advance the epoch.
        // Attachment still takes the gate before relying on this observation.
        self.session.shared.write_epoch.load(Ordering::Acquire) == self.epoch
    }

    pub fn lock_current(&self) -> Result<WorldReadLease<'_>> {
        let guard = self
            .session
            .shared
            .attachment_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ensure!(self.is_current(), "world read result is stale");
        Ok(WorldReadLease { _guard: guard })
    }

    /// Reserve a writer only if no writer has started since this capture.
    /// The freshness check and exclusive reservation are one operation.
    pub fn acquire_write_if_current(&self) -> Result<WorldWriteGuard> {
        self.session.acquire_exclusive(true, Some(self.epoch))
    }
}

struct SessionLock {
    root: PathBuf,
    _lock: WorldLock,
    writer_active: AtomicBool,
    write_epoch: AtomicU64,
    attachment_gate: Mutex<()>,
    region_caches: Mutex<Vec<Weak<Mutex<crate::world::WorldRegionCache>>>>,
}

fn read_generation_settings(root: &Path) -> Result<(PathBuf, Vec<u8>, nbt::NamedTag, i64)> {
    let directory = root.join("data/minecraft");
    ensure!(
        crate::save_transaction::checked_directory(root, &directory)?.1,
        "world generation directory is missing"
    );
    let directory = directory.canonicalize()?;
    ensure!(
        directory.starts_with(root),
        "world generation directory is outside the world"
    );
    let path = directory.join("world_gen_settings.dat");
    let metadata = fs::symlink_metadata(&path).context("world generation settings are missing")?;
    ensure!(
        metadata.is_file() && ordinary(&metadata),
        "world generation settings must be an ordinary file"
    );
    let path = path.canonicalize()?;
    ensure!(
        path.parent() == Some(directory.as_path()),
        "world generation settings resolve outside the world"
    );
    let bytes = nbt::decompress_limited(File::open(&path)?)?;
    let document = if bytes.starts_with(&[0x1f, 0x8b]) {
        nbt::read_gzip(bytes.as_slice())?
    } else {
        nbt::read(&bytes)?
    };
    let seed = crate::world::WorldReader::world_seed_from_document(&document)?;
    Ok((path, bytes, document, seed))
}

fn read_level_pack_settings(
    root: &Path,
) -> Result<(
    PathBuf,
    Vec<u8>,
    nbt::NamedTag,
    crate::world::DataPackSettings,
)> {
    let path = root.join("level.dat");
    let metadata = fs::symlink_metadata(&path).context("level.dat is missing")?;
    ensure!(
        metadata.is_file() && ordinary(&metadata),
        "level.dat must be an ordinary file"
    );
    let path = path.canonicalize()?;
    ensure!(
        path.parent() == Some(root),
        "level.dat is outside the world"
    );
    let bytes = nbt::decompress_limited(File::open(&path)?)?;
    let level = nbt::read_gzip(bytes.as_slice()).context("invalid level.dat")?;
    let Tag::Compound(data) = level
        .value
        .get("Data")
        .context("level.dat Data is missing")?
    else {
        anyhow::bail!("level.dat Data must be a compound");
    };
    ensure!(
        data.iter()
            .filter(|(key, _)| key.matches("DataVersion"))
            .count()
            == 1
            && matches!(
                level
                    .value
                    .get("Data")
                    .and_then(|data| data.get("DataVersion")),
                Some(Tag::Int(TARGET_DATA_VERSION))
            ),
        "unsupported or duplicate level DataVersion"
    );
    let selection = crate::world::WorldReader::data_pack_settings_from_document(&level)?;
    Ok((path, bytes, level, selection))
}

impl WorldSessionGuard {
    pub(crate) fn acquire(root: &Path) -> Result<Self> {
        Ok(Self {
            shared: Arc::new(SessionLock {
                root: root.to_path_buf(),
                _lock: WorldLock::acquire(root)?,
                writer_active: AtomicBool::new(false),
                write_epoch: AtomicU64::new(0),
                attachment_gate: Mutex::new(()),
                region_caches: Mutex::new(Vec::new()),
            }),
        })
    }

    pub(crate) fn matches_root(&self, root: &Path) -> bool {
        self.shared.root == root
    }

    pub(crate) fn register_region_cache(&self, cache: &Arc<Mutex<crate::world::WorldRegionCache>>) {
        let mut caches = self
            .shared
            .region_caches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        caches.retain(|cache| cache.strong_count() != 0);
        caches.push(Arc::downgrade(cache));
    }

    pub(crate) fn ensure_reader_available(&self) -> Result<()> {
        if self.shared.writer_active.load(Ordering::Acquire) {
            return Err(WorldIoBusy.into());
        }
        Ok(())
    }

    /// Capture a token for an asynchronous read. A later writer invalidates it.
    pub fn read_stamp(&self) -> Result<WorldReadStamp> {
        self.ensure_reader_available()?;
        let epoch = self.shared.write_epoch.load(Ordering::Acquire);
        self.ensure_reader_available()?;
        Ok(WorldReadStamp {
            session: self.clone(),
            epoch,
        })
    }

    /// Reuse this session's OS lock for a single writer. The caller must pause
    /// conflicting reads and coordinate the simulation before a gameplay save.
    /// Only the existing lossless rewrite operation is currently available.
    pub fn acquire_write(&self) -> Result<WorldWriteGuard> {
        self.acquire_exclusive(true, None)
    }

    /// Reserve a coherent source capture without claiming that files changed.
    pub(crate) fn acquire_capture(&self) -> Result<WorldCaptureGuard> {
        Ok(WorldCaptureGuard {
            _guard: self.acquire_exclusive(false, None)?,
        })
    }

    /// Capture the complete saved generator document and its exact source
    /// bytes while native writers are excluded. Generation must use this
    /// document rather than independently reopening the file.
    pub fn capture_generation_settings(&self) -> Result<GenerationSettingsSnapshot> {
        self.acquire_capture()?.generation_settings()
    }

    fn acquire_exclusive(
        &self,
        invalidates_reads: bool,
        expected_epoch: Option<u64>,
    ) -> Result<WorldWriteGuard> {
        let guard = self.reserve_exclusive(invalidates_reads, expected_epoch)?;
        crate::save_transaction::ensure_no_pending(&guard.root)?;
        let level = anvil::read_level(&guard.root)?;
        ensure!(
            level.data_version == TARGET_DATA_VERSION,
            "unsupported world DataVersion {}; expected {TARGET_DATA_VERSION}",
            level.data_version
        );
        Ok(guard)
    }

    /// Recover a failed transaction without releasing the session lock or
    /// allowing stale chunk reads to attach to the live session.
    pub fn recover_interrupted(&self) -> Result<WorldSaveRecovery> {
        let guard = self.reserve_exclusive(true, None)?;
        crate::save_transaction::recover_with_status(&guard.root)
    }

    fn reserve_exclusive(
        &self,
        invalidates_reads: bool,
        expected_epoch: Option<u64>,
    ) -> Result<WorldWriteGuard> {
        ensure!(
            self.shared
                .writer_active
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "another world write is already in progress"
        );
        let guard = WorldWriteGuard {
            root: self.shared.root.clone(),
            session: self.clone(),
        };
        if let Some(expected) = expected_epoch {
            ensure!(
                self.shared.write_epoch.load(Ordering::Acquire) == expected,
                "world read result is stale"
            );
        }
        if invalidates_reads {
            self.shared
                .write_epoch
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    value.checked_add(1)
                })
                .map_err(|_| anyhow::anyhow!("world write epoch exhausted"))?;
        }
        // A tick that has already accepted a read result finishes before the
        // writer starts replacing files. New attachments see the new epoch.
        drop(
            self.shared
                .attachment_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        {
            let mut caches = self
                .shared
                .region_caches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            caches.retain(|weak| {
                if let Some(cache) = weak.upgrade() {
                    cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    true
                } else {
                    false
                }
            });
        }
        Ok(guard)
    }
}

/// Holds the same exclusive session.lock used by the Java client.
pub struct WorldWriteGuard {
    root: PathBuf,
    session: WorldSessionGuard,
}

/// A source capture cannot mutate world files through its exclusive lease.
pub(crate) struct WorldCaptureGuard {
    _guard: WorldWriteGuard,
}

impl WorldCaptureGuard {
    pub(crate) fn session(&self) -> WorldSessionGuard {
        self._guard.session.clone()
    }

    pub(crate) fn read_stamp(&self) -> WorldReadStamp {
        let session = self.session();
        let epoch = session.shared.write_epoch.load(Ordering::Acquire);
        WorldReadStamp { session, epoch }
    }

    pub(crate) fn generation_settings(&self) -> Result<GenerationSettingsSnapshot> {
        let session = self.session();
        let (_, raw, document, seed) = read_generation_settings(&self._guard.root)?;
        Ok(GenerationSettingsSnapshot {
            session,
            raw: raw.into(),
            document: Arc::new(document),
            seed,
        })
    }

    pub(crate) fn data_pack_settings(&self) -> Result<crate::world::DataPackSettings> {
        Ok(read_level_pack_settings(&self._guard.root)?.3)
    }

    pub(crate) fn data_pack_snapshot(
        &self,
    ) -> Result<Arc<native_resources::datapack_snapshot::DataPackSnapshot>> {
        Ok(Arc::new(
            native_resources::datapack_snapshot::DataPackSnapshot::capture(&self._guard.root)?,
        ))
    }

    pub(crate) fn verify_data_pack_source(
        &self,
        snapshot: &native_resources::datapack_snapshot::DataPackSnapshot,
    ) -> Result<()> {
        snapshot.verify_source(&self._guard.root)
    }
}

impl Drop for WorldWriteGuard {
    fn drop(&mut self) {
        self.session
            .shared
            .writer_active
            .store(false, Ordering::Release);
    }
}

impl WorldWriteGuard {
    pub fn acquire(world: &Path) -> Result<Self> {
        let root = world
            .canonicalize()
            .with_context(|| format!("cannot open world {}", world.display()))?;
        ensure!(root.is_dir(), "world path is not a directory");
        WorldSessionGuard::acquire(&root)?.acquire_write()
    }

    /// Roll back a previously interrupted native transaction while holding the
    /// vanilla world lock. The backup is retained, and conflicting files stop
    /// recovery without being overwritten.
    pub fn recover_interrupted(world: &Path) -> Result<bool> {
        let root = world
            .canonicalize()
            .with_context(|| format!("cannot open world {}", world.display()))?;
        ensure!(root.is_dir(), "world path is not a directory");
        let _lock = WorldLock::acquire(&root)?;
        crate::save_transaction::recover(&root)
    }

    /// Recompress an existing full 26.3 chunk without changing its NBT.
    /// No gameplay data is edited by this operation.
    pub fn rewrite_chunk_losslessly(
        &mut self,
        dimension: &DimensionId,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<RewriteResult> {
        self.rewrite_chunk_data(dimension, chunk_x, chunk_z, None, None, None)
    }

    /// Persist one validated chunk draft inside a recoverable region rewrite.
    ///
    /// `validate_change` must use the active block registry and world state to
    /// reject every edit whose lighting, block entities, fluids, neighbor
    /// updates, scheduled ticks, POI data, or other chunk dependencies are not
    /// represented by the draft. The game session must additionally coordinate
    /// all other changed chunks and player/world files before enabling saves.
    /// `region_timestamp_seconds` is the Java-compatible region timestamp to
    /// store for this chunk.
    pub fn write_chunk_draft(
        &mut self,
        dimension: &DimensionId,
        draft: &crate::edit::ChunkDraft,
        region_timestamp_seconds: u32,
        validate_change: impl FnMut(&crate::edit::BlockChange) -> Result<()>,
    ) -> Result<RewriteResult> {
        draft.validate_for_write(validate_change)?;
        let position = draft.position();
        let replacement = nbt::write(draft.document())?;
        self.rewrite_chunk_data(
            dimension,
            position.x,
            position.z,
            Some(draft.source_nbt()),
            Some(&replacement),
            Some(region_timestamp_seconds),
        )
    }

    /// Write validated chunk drafts and optional player data as one recoverable
    /// transaction.
    ///
    /// Level data and complete POI, entity, and other side effects are not
    /// implied, so a gameplay session must not enable saving from this plan.
    pub fn write_plan(
        &mut self,
        plan: WorldSavePlan,
        mut validate_change: impl FnMut(&DimensionId, &crate::edit::BlockChange) -> Result<()>,
    ) -> Result<WorldSaveResult> {
        if let Some(session) = &plan.generation_source_session {
            ensure!(
                Arc::ptr_eq(&session.shared, &self.session.shared),
                "generation capture belongs to a different world session"
            );
        }
        ensure!(
            !plan.chunks.is_empty()
                || !plan.generated_chunks.is_empty()
                || !plan.structure_sources.is_empty()
                || !plan.entity_chunks.is_empty()
                || !plan.poi_chunks.is_empty()
                || !plan.players.is_empty()
                || plan.world_clocks.is_some()
                || plan.weather.is_some()
                || plan.random_sequences.is_some()
                || plan.scoreboard.is_some()
                || plan.level_time.is_some(),
            "world save plan is empty"
        );
        for statistics in &plan.statistics {
            ensure!(
                plan.players
                    .iter()
                    .any(|player| player.uuid_words == statistics.uuid_words),
                "statistics require matching player data in the same transaction"
            );
        }
        if !plan.structure_sources.is_empty()
            || plan.generated_chunks.iter().any(|chunk| chunk.captured)
        {
            ensure!(
                !plan.generated_chunks.is_empty()
                    && plan.generation_settings.is_some()
                    && plan.generation_packs.is_some(),
                "source-bound generation changes require generated chunks and a complete generation context"
            );
            let captured: BTreeMap<_, _> = plan
                .generation_dependencies
                .iter()
                .map(|dependency| {
                    (
                        (&dependency.dimension, dependency.kind, dependency.position),
                        dependency.source_nbt.as_deref(),
                    )
                })
                .collect();
            for source in &plan.structure_sources {
                ensure!(
                    captured.get(&(&source.dimension, RegionKind::Blocks, source.position))
                        == Some(&Some(source.source_nbt.as_slice())),
                    "structure source is absent from generation capture"
                );
            }
            let entity_sources: BTreeMap<_, _> = plan
                .entity_chunks
                .iter()
                .map(|entry| {
                    (
                        (&entry.dimension, entry.position),
                        entry.source_nbt.as_deref(),
                    )
                })
                .collect();
            let poi_sources: BTreeMap<_, _> = plan
                .poi_chunks
                .iter()
                .map(|entry| {
                    (
                        (&entry.dimension, entry.position),
                        entry.source_nbt.as_deref(),
                    )
                })
                .collect();
            for chunk in &plan.generated_chunks {
                let key = (&chunk.dimension, chunk.position);
                let entity = *entity_sources
                    .get(&key)
                    .context("generated entity source is missing")?;
                let poi = *poi_sources
                    .get(&key)
                    .context("generated POI source is missing")?;
                for (kind, source) in [
                    (RegionKind::Blocks, chunk.source_nbt.as_deref()),
                    (RegionKind::Entities, entity),
                    (RegionKind::Poi, poi),
                ] {
                    ensure!(
                        captured.get(&(&chunk.dimension, kind, chunk.position)) == Some(&source),
                        "generated chunk source differs from generation capture"
                    );
                }
            }
        }
        let captured_dimensions: BTreeSet<_> = plan
            .generated_chunks
            .iter()
            .filter(|chunk| chunk.captured)
            .map(|chunk| &chunk.dimension)
            .collect();
        for dimension in captured_dimensions {
            validate_known_generation_entity_identities(
                dimension,
                &plan.generation_dependencies,
                &plan.generated_chunks,
                &plan.entity_chunks,
            )?;
        }
        let chest_changes: Vec<_> = plan
            .chunks
            .iter()
            .flat_map(|chunk| chunk.draft.checked_chest_inventories())
            .collect();
        let named_loot_seed =
            validate_named_chest_sequences(&chest_changes, plan.random_sequences.as_ref())?;
        if !chest_changes.is_empty() {
            ensure!(
                plan.players.len() == 1,
                "chest inventory changes require exactly one player"
            );
            let player = &plan.players[0];
            if let Some(source) = &player.source_nbt {
                crate::chest_transfer::validate(
                    &nbt::read(source)?,
                    &player.document,
                    player.uuid_words,
                    &chest_changes,
                )?;
            } else {
                crate::chest_transfer::validate_new_player(
                    &player.document,
                    player.uuid_words,
                    &chest_changes,
                )?;
            }
        }
        let mut groups = BTreeMap::<(RegionKind, DimensionId, i32, i32), Vec<RegionChange>>::new();
        for chunk in &plan.chunks {
            chunk
                .draft
                .validate_for_plan(!chest_changes.is_empty(), |change| {
                    validate_change(&chunk.dimension, change)
                })?;
            let position = chunk.draft.position();
            let replacement = nbt::write(chunk.draft.document())?;
            groups
                .entry((
                    RegionKind::Blocks,
                    chunk.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default()
                .push(RegionChange {
                    position,
                    source_nbt: Some(chunk.draft.source_nbt().to_vec()),
                    replacement: Some(replacement),
                    timestamp: chunk.region_timestamp_seconds,
                    check_only: false,
                    source_proto: false,
                    structure_source: false,
                });
        }
        for chunk in &plan.generated_chunks {
            let position = chunk.position;
            groups
                .entry((
                    RegionKind::Blocks,
                    chunk.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default()
                .push(RegionChange {
                    position,
                    source_nbt: chunk.source_nbt.clone(),
                    replacement: Some(chunk.document.clone()),
                    timestamp: chunk.region_timestamp_seconds,
                    check_only: false,
                    source_proto: chunk.source_nbt.is_some(),
                    structure_source: false,
                });
        }
        for chunk in &plan.structure_sources {
            let position = chunk.position;
            groups
                .entry((
                    RegionKind::Blocks,
                    chunk.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default()
                .push(RegionChange {
                    position,
                    source_nbt: Some(chunk.source_nbt.clone()),
                    replacement: Some(chunk.replacement.clone()),
                    timestamp: chunk.region_timestamp_seconds,
                    check_only: false,
                    source_proto: false,
                    structure_source: true,
                });
        }
        for chunk in &plan.entity_chunks {
            let position = chunk.position;
            groups
                .entry((
                    RegionKind::Entities,
                    chunk.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default()
                .push(RegionChange {
                    position,
                    source_nbt: chunk.source_nbt.clone(),
                    replacement: chunk.replacement.clone(),
                    timestamp: chunk.region_timestamp_seconds,
                    check_only: false,
                    source_proto: false,
                    structure_source: false,
                });
        }
        for chunk in &plan.poi_chunks {
            let position = chunk.position;
            groups
                .entry((
                    RegionKind::Poi,
                    chunk.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default()
                .push(RegionChange {
                    position,
                    source_nbt: chunk.source_nbt.clone(),
                    replacement: chunk.replacement.clone(),
                    timestamp: chunk.region_timestamp_seconds,
                    check_only: false,
                    source_proto: false,
                    structure_source: false,
                });
        }
        for observed in &plan.generation_dependencies {
            let position = observed.position;
            let group = groups
                .entry((
                    observed.kind,
                    observed.dimension.clone(),
                    position.x.div_euclid(REGION_SIDE),
                    position.z.div_euclid(REGION_SIDE),
                ))
                .or_default();
            if let Some(change) = group.iter().find(|change| change.position == position) {
                ensure!(
                    change.source_nbt == observed.source_nbt,
                    "generation dependency conflicts with a planned chunk change"
                );
            } else {
                group.push(RegionChange {
                    position,
                    source_nbt: observed.source_nbt.clone(),
                    replacement: None,
                    timestamp: 0,
                    check_only: true,
                    source_proto: false,
                    structure_source: false,
                });
            }
        }

        let backup_root = self.root.join(".minecraft-native-backups");
        match fs::symlink_metadata(&backup_root) {
            Ok(meta) => ensure!(
                meta.is_dir() && !meta.file_type().is_symlink(),
                "backup directory must be an ordinary directory"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&backup_root)?
            }
            Err(error) => return Err(error.into()),
        }
        let backup_root = backup_root.canonicalize()?;
        ensure!(
            backup_root.parent() == Some(self.root.as_path()),
            "backup directory is outside the world"
        );
        let backup = tempfile::Builder::new()
            .prefix("transaction-")
            .tempdir_in(&backup_root)?;
        let mut replacements = Vec::with_capacity(
            groups.len()
                + plan.players.len()
                + plan.world_clocks.is_some() as usize
                + plan.weather.is_some() as usize
                + plan.random_sequences.is_some() as usize
                + plan.scoreboard.is_some() as usize
                + 2 * plan.level_time.is_some() as usize,
        );
        let mut dependencies = BTreeMap::<PathBuf, PathBuf>::new();
        let mut special_dependencies = Vec::new();
        let mut deletions = Vec::new();
        let mut absent_dependencies = Vec::new();
        if named_loot_seed.is_some() || plan.generation_settings.is_some() {
            let (path, bytes, _, seed) = read_generation_settings(&self.root)?;
            if let Some(expected_seed) = named_loot_seed {
                ensure!(
                    seed == expected_seed,
                    "world seed differs from chest loot proof"
                );
            }
            if let Some(snapshot) = &plan.generation_settings {
                ensure!(
                    bytes.as_slice() == snapshot.raw.as_ref(),
                    "world generation settings changed after capture"
                );
            }
            let backup_dir = backup.path().join("world-data");
            fs::create_dir_all(&backup_dir)?;
            let backup_path = backup_dir.join("world_gen_settings.dat");
            copy_sync(&path, &backup_path)?;
            // Bind the parsed bytes to the dependency copy even if another
            // process changes the settings between reading and staging.
            ensure!(
                hash_file(&backup_path)? == <[u8; 32]>::from(Sha256::digest(&bytes)),
                "world generation settings changed during staging"
            );
            dependencies.insert(path, backup_path);
        }
        if let Some(packs) = &plan.generation_packs {
            packs.snapshot.verify()?;
            let expected = packs.snapshot.fingerprint()?;
            ensure!(
                native_resources::datapack_snapshot::source_fingerprint(&self.root)? == expected,
                "world data packs changed after capture"
            );
            let (path, bytes, _, selection) = read_level_pack_settings(&self.root)?;
            ensure!(
                selection == packs.selection,
                "world data pack selection changed after capture"
            );
            if let Some(level) = &plan.level_time {
                ensure!(
                    crate::world::WorldReader::data_pack_settings_from_document(&level.document)?
                        == packs.selection,
                    "planned level data changes the data pack selection"
                );
            } else {
                let backup_dir = backup.path().join("world-data");
                fs::create_dir_all(&backup_dir)?;
                let backup_path = backup_dir.join("level.dat");
                copy_sync(&path, &backup_path)?;
                ensure!(
                    hash_file(&backup_path)? == <[u8; 32]>::from(Sha256::digest(&bytes)),
                    "level data changed during staging"
                );
                special_dependencies.push(crate::save_transaction::Dependency::PackLevel {
                    target: path,
                    backup: backup_path,
                });
            }
            special_dependencies.push(crate::save_transaction::Dependency::PackTree {
                fingerprint: expected,
            });
        }
        let mut extra_directories = BTreeMap::<PathBuf, (bool, bool)>::new();
        for ((kind, dimension, _, _), chunks) in &groups {
            let directory = match kind {
                RegionKind::Blocks => dimension.region_dir(&self.root),
                RegionKind::Entities => dimension.entity_region_dir(&self.root),
                RegionKind::Poi => dimension.poi_region_dir(&self.root),
            };
            let (_, exists) = crate::save_transaction::checked_directory(&self.root, &directory)?;
            if !exists {
                ensure!(
                    chunks.iter().all(|chunk| chunk.source_nbt.is_none()),
                    "region directory changed after its draft was created"
                );
            }
            let entry = extra_directories
                .entry(directory)
                .or_insert((exists, false));
            ensure!(entry.0 == exists, "region directory changed during staging");
            entry.1 |= chunks.iter().any(|chunk| chunk.replacement.is_some());
        }
        for (directory, (exists, needed)) in &extra_directories {
            if !exists && *needed {
                // Only a single, verified final component is created. A failed
                // save can leave this directory empty, never remove outside data.
                fs::create_dir(directory).with_context(|| {
                    format!("cannot create region directory {}", directory.display())
                })?;
                ensure!(
                    crate::save_transaction::checked_directory(&self.root, directory)?.1,
                    "region directory disappeared"
                );
            } else if !exists {
                absent_dependencies.push(crate::save_transaction::Dependency::AbsentDirectory {
                    target: directory.clone(),
                });
            }
        }
        let mut region_paths = Vec::with_capacity(groups.len());
        let mut entity_region_paths = Vec::new();
        let mut poi_region_paths = Vec::new();
        let mut player_paths = Vec::with_capacity(plan.players.len());
        let mut statistics_paths = Vec::with_capacity(plan.statistics.len());
        let mut world_clocks_path = None;
        let mut weather_path = None;
        let mut random_sequences_path = None;
        let mut scoreboard_path = None;
        let mut level_path = None;

        for (group_index, ((kind, dimension, region_x, region_z), chunks)) in
            groups.into_iter().enumerate()
        {
            let directory = match kind {
                RegionKind::Blocks => dimension.region_dir(&self.root),
                RegionKind::Entities => dimension.entity_region_dir(&self.root),
                RegionKind::Poi => dimension.poi_region_dir(&self.root),
            };
            if extra_directories.get(&directory) == Some(&(false, false)) {
                continue;
            }
            let region_dir = directory
                .canonicalize()
                .context("cannot open dimension region directory")?;
            ensure!(
                region_dir.starts_with(&self.root),
                "region directory is outside the world"
            );
            let name = format!("r.{region_x}.{region_z}.mca");
            let region_path = region_dir.join(&name);
            let existing = match fs::symlink_metadata(&region_path) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && ordinary(&metadata),
                        "region must be an ordinary file"
                    );
                    let canonical = region_path.canonicalize()?;
                    ensure!(
                        canonical.parent() == Some(region_dir.as_path()),
                        "region resolves outside its directory"
                    );
                    Some(canonical)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot inspect region {}", region_path.display())
                    });
                }
            };
            if existing.is_none() && chunks.iter().all(|chunk| chunk.replacement.is_none()) {
                ensure!(
                    chunks.iter().all(|chunk| chunk.source_nbt.is_none()),
                    "region changed after its draft was created"
                );
                absent_dependencies.push(crate::save_transaction::Dependency::Absent {
                    target: region_path,
                });
                continue;
            }
            let read_only = chunks.iter().all(|chunk| chunk.check_only);
            let target = existing.clone().unwrap_or_else(|| region_path.clone());

            let mut stage = tempfile::Builder::new()
                .prefix(".native-region-")
                .tempfile_in(&region_dir)?;
            if let Some(path) = &existing {
                let mut original = File::open(path)?;
                let original_length = original.metadata()?.len();
                ensure!(
                    original_length >= HEADER_SIZE
                        && original_length.is_multiple_of(SECTOR_SIZE)
                        && original_length / SECTOR_SIZE <= MAX_OFFSET + 1,
                    "invalid or unsupported region file length"
                );
                std::io::copy(&mut original, stage.as_file_mut())?;
            } else {
                stage.as_file_mut().set_len(HEADER_SIZE)?;
            }
            stage.as_file_mut().flush()?;
            let original_hash = existing
                .as_ref()
                .map(|_| hash_file(stage.path()))
                .transpose()?;
            let external = audit_region(stage.as_file_mut(), &region_dir, region_x, region_z)?;

            let group_backup = backup.path().join(format!("region-{group_index}"));
            fs::create_dir(&group_backup)?;
            if let Some(path) = &existing {
                copy_sync(path, &group_backup.join(&name))?;
            }
            for path in &external {
                let file_name = path.file_name().context("external chunk has no filename")?;
                let backup_path = group_backup.join(file_name);
                if !backup_path.exists() {
                    copy_sync(path, &backup_path)?;
                }
                dependencies.insert(path.clone(), backup_path);
            }

            let mut expected_chunks = Vec::with_capacity(chunks.len());
            for planned in chunks {
                let position = planned.position;
                let original_nbt = RegionReader::open_for_region(stage.path(), region_x, region_z)?
                    .read_chunk_nbt_bytes(position.x, position.z)?;
                ensure!(
                    planned.source_nbt == original_nbt,
                    "chunk changed after its draft was created"
                );
                if let Some(original) = &original_nbt {
                    let source = nbt::read(original)?;
                    match kind {
                        RegionKind::Blocks
                            if planned.check_only
                                || planned.structure_source
                                || planned.source_proto =>
                        {
                            validate_generation_chunk(&source.value, position.x, position.z)?
                        }
                        RegionKind::Blocks => {
                            validate_chunk(&source.value, position.x, position.z)?
                        }
                        RegionKind::Entities => {
                            validate_entity_document(&source, position)?;
                        }
                        RegionKind::Poi => {
                            crate::world::decode_poi_chunk(source, position)?;
                        }
                    }
                }
                if planned.check_only {
                    continue;
                }
                let mut external_replacement = false;
                if let Some(replacement) = &planned.replacement {
                    let draft = nbt::read(replacement).context("invalid chunk draft NBT")?;
                    match kind {
                        RegionKind::Blocks if planned.structure_source => {
                            validate_generation_chunk(&draft.value, position.x, position.z)?
                        }
                        RegionKind::Blocks => validate_chunk(&draft.value, position.x, position.z)?,
                        RegionKind::Entities => {
                            validate_entity_document(&draft, position)?;
                        }
                        RegionKind::Poi => {
                            crate::world::decode_poi_chunk(draft.clone(), position)?;
                        }
                    }
                    ensure!(
                        nbt::write(&draft)? == *replacement,
                        "chunk draft cannot be reserialized without changing its bytes"
                    );
                    let external_path =
                        region_dir.join(format!("c.{}.{}.mcc", position.x, position.z));
                    let retain_external = dependencies.contains_key(&external_path);
                    if let Some(compressed) = write_staged_chunk(
                        stage.as_file_mut(),
                        position.x,
                        position.z,
                        replacement,
                        Some(planned.timestamp),
                        retain_external,
                    )? {
                        let original_backup = dependencies.remove(&external_path);
                        replacements.push(stage_external_chunk(
                            &region_dir,
                            position.x,
                            position.z,
                            &compressed,
                            replacement,
                            original_backup,
                        )?);
                        external_replacement = true;
                    }
                } else if original_nbt.is_some() {
                    let external_file =
                        region_dir.join(format!("c.{}.{}.mcc", position.x, position.z));
                    if let Some(backup) = dependencies.remove(&external_file) {
                        deletions.push(crate::save_transaction::Deletion {
                            target: external_file,
                            backup,
                        });
                    } else {
                        match fs::symlink_metadata(&external_file) {
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Ok(_) => anyhow::bail!("unreferenced external chunk already exists"),
                            Err(error) => return Err(error.into()),
                        }
                    }
                    clear_staged_chunk(
                        stage.as_file_mut(),
                        position.x,
                        position.z,
                        planned.timestamp,
                    )?;
                }
                expected_chunks.push((position, planned.replacement, external_replacement));
            }
            if read_only {
                let backup_path = group_backup.join(&name);
                let expected = original_hash.context("generation dependency region is missing")?;
                ensure!(
                    hash_file(&backup_path)? == expected,
                    "generation dependency region changed during staging"
                );
                dependencies.insert(target, backup_path);
                continue;
            }
            stage.as_file_mut().flush()?;
            stage.as_file().sync_all()?;
            for (position, expected, external_replacement) in expected_chunks {
                if external_replacement {
                    verify_external_marker(stage.as_file_mut(), position.x, position.z)?;
                } else {
                    let saved = RegionReader::open_for_region(stage.path(), region_x, region_z)?
                        .read_chunk_nbt_bytes(position.x, position.z)?;
                    ensure!(
                        saved == expected,
                        "staged chunk failed the NBT round-trip check"
                    );
                }
            }
            replacements.push(crate::save_transaction::Replacement {
                target: target.clone(),
                backup: existing.map(|_| group_backup.join(name)),
                stage,
                original_hash,
            });
            match kind {
                RegionKind::Blocks => region_paths.push(target),
                RegionKind::Entities => entity_region_paths.push(target),
                RegionKind::Poi => poi_region_paths.push(target),
            }
        }

        for planned in &plan.players {
            let mut player_directory = self.root.clone();
            for component in ["players", "data"] {
                player_directory.push(component);
                let (_, exists) =
                    crate::save_transaction::checked_directory(&self.root, &player_directory)?;
                if !exists {
                    ensure!(
                        planned.source_nbt.is_none(),
                        "player data directory changed after its draft was created"
                    );
                    fs::create_dir(&player_directory)?;
                    ensure!(
                        crate::save_transaction::checked_directory(&self.root, &player_directory)?
                            .1,
                        "player data directory disappeared"
                    );
                }
            }
            let player_directory = player_directory.canonicalize()?;
            ensure!(
                player_directory.starts_with(&self.root),
                "player data directory is outside the world"
            );
            let filename = player_data_filename(planned.uuid_words);
            let player_path = player_directory.join(&filename);
            let (target, player_backup, original_hash) = match fs::symlink_metadata(&player_path) {
                Ok(metadata) => {
                    let source = planned
                        .source_nbt
                        .as_ref()
                        .context("new player data already exists")?;
                    ensure!(
                        metadata.is_file() && ordinary(&metadata),
                        "player data must be an ordinary file"
                    );
                    let canonical = player_path.canonicalize()?;
                    ensure!(
                        canonical.parent() == Some(player_directory.as_path()),
                        "player data resolves outside its directory"
                    );
                    let original_bytes = nbt::decompress_limited(File::open(&canonical)?)?;
                    let current = nbt::read_gzip(original_bytes.as_slice())
                        .context("cannot decode current player data")?;
                    ensure!(
                        nbt::write(&current)? == *source,
                        "player data changed after its draft was created"
                    );
                    let original_hash: [u8; 32] = Sha256::digest(&original_bytes).into();
                    let player_backup_dir = backup.path().join("players");
                    fs::create_dir_all(&player_backup_dir)?;
                    let player_backup = player_backup_dir.join(&filename);
                    copy_sync(&canonical, &player_backup)?;
                    (canonical, Some(player_backup), Some(original_hash))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ensure!(
                        planned.source_nbt.is_none(),
                        "player data disappeared after its draft was created"
                    );
                    (player_path, None, None)
                }
                Err(error) => return Err(error).context("cannot inspect player data"),
            };

            let replacement = nbt::write(&planned.document)?;
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&replacement)?;
            let compressed = gzip.finish()?;
            let mut stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&player_directory)?;
            stage.write_all(&compressed)?;
            stage.flush()?;
            stage.as_file().sync_all()?;
            let staged = nbt::read_gzip(File::open(stage.path())?)?;
            ensure!(
                nbt::write(&staged)? == replacement,
                "staged player data failed the NBT round-trip check"
            );
            replacements.push(crate::save_transaction::Replacement {
                target: target.clone(),
                backup: player_backup,
                stage,
                original_hash,
            });
            player_paths.push(target);
        }

        for planned in &plan.statistics {
            let mut directory = self.root.clone();
            for component in ["players", "stats"] {
                directory.push(component);
                let (_, exists) =
                    crate::save_transaction::checked_directory(&self.root, &directory)?;
                if !exists {
                    ensure!(
                        planned.source.is_none(),
                        "statistics directory changed after its draft was created"
                    );
                    fs::create_dir(&directory)?;
                    ensure!(
                        crate::save_transaction::checked_directory(&self.root, &directory)?.1,
                        "statistics directory disappeared"
                    );
                }
            }
            let directory = directory.canonicalize()?;
            ensure!(
                directory.starts_with(&self.root),
                "statistics directory is outside the world"
            );
            let filename = player_data_filename(planned.uuid_words).replace(".dat", ".json");
            let path = directory.join(&filename);
            let (target, statistics_backup, original_hash) = match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    let source = planned
                        .source
                        .as_ref()
                        .context("new statistics already exist")?;
                    ensure!(
                        metadata.is_file() && ordinary(&metadata),
                        "statistics must be an ordinary file"
                    );
                    let canonical = path.canonicalize()?;
                    ensure!(
                        canonical.parent() == Some(directory.as_path()),
                        "statistics resolve outside their directory"
                    );
                    let mut current = Vec::new();
                    File::open(&canonical)?
                        .take(crate::statistics::MAX_STATISTICS_BYTES as u64 + 1)
                        .read_to_end(&mut current)?;
                    ensure!(
                        current == *source,
                        "statistics changed after their draft was created"
                    );
                    let original_hash = Sha256::digest(&current).into();
                    let backup_dir = backup.path().join("player-statistics");
                    fs::create_dir_all(&backup_dir)?;
                    let statistics_backup = backup_dir.join(&filename);
                    copy_sync(&canonical, &statistics_backup)?;
                    (canonical, Some(statistics_backup), Some(original_hash))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ensure!(
                        planned.source.is_none(),
                        "statistics disappeared after their draft was created"
                    );
                    (path, None, None)
                }
                Err(error) => return Err(error).context("cannot inspect player statistics"),
            };
            let mut stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&directory)?;
            stage.write_all(&planned.replacement)?;
            stage.flush()?;
            stage.as_file().sync_all()?;
            let staged = fs::read(stage.path())?;
            ensure!(
                staged == planned.replacement,
                "staged statistics failed the byte comparison"
            );
            crate::statistics::PlayerStatistics::read(Some(&staged))
                .context("cannot reopen staged statistics")?;
            replacements.push(crate::save_transaction::Replacement {
                target: target.clone(),
                backup: statistics_backup,
                stage,
                original_hash,
            });
            statistics_paths.push(target);
        }

        for (planned, filename, label, validate) in [
            (
                &plan.world_clocks,
                "world_clocks.dat",
                "world clock",
                validate_world_clock_document as fn(&nbt::NamedTag) -> Result<()>,
            ),
            (
                &plan.weather,
                "weather.dat",
                "weather",
                validate_weather_document as fn(&nbt::NamedTag) -> Result<()>,
            ),
            (
                &plan.random_sequences,
                "random_sequences.dat",
                "random sequences",
                validate_random_sequences_document,
            ),
            (
                &plan.scoreboard,
                "scoreboard.dat",
                "scoreboard",
                validate_scoreboard_document,
            ),
        ] {
            let Some(planned) = planned else { continue };
            let mut directory = self.root.clone();
            for component in ["data", "minecraft"] {
                directory.push(component);
                let (_, exists) =
                    crate::save_transaction::checked_directory(&self.root, &directory)?;
                if !exists {
                    ensure!(
                        planned.source_nbt.is_none(),
                        "{label} data directory changed after its draft was created"
                    );
                    fs::create_dir(&directory)?;
                    ensure!(
                        crate::save_transaction::checked_directory(&self.root, &directory)?.1,
                        "{label} data directory disappeared"
                    );
                }
            }
            let directory = directory.canonicalize()?;
            ensure!(
                directory.starts_with(&self.root),
                "{label} data directory is outside the world"
            );
            let path = directory.join(filename);
            let current = match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && ordinary(&metadata),
                        "{label} data must be an ordinary file"
                    );
                    let canonical = path.canonicalize()?;
                    ensure!(
                        canonical.parent() == Some(directory.as_path()),
                        "{label} data resolves outside its directory"
                    );
                    let bytes = nbt::decompress_limited(File::open(&canonical)?)?;
                    let compressed = bytes.starts_with(&[0x1f, 0x8b]);
                    let document = if compressed {
                        nbt::read_gzip(bytes.as_slice())?
                    } else {
                        nbt::read(&bytes)?
                    };
                    validate(&document)?;
                    ensure!(
                        planned
                            .source_nbt
                            .as_ref()
                            .is_some_and(|expected| nbt::write(&document)
                                .is_ok_and(|actual| &actual == expected)),
                        "{label} data changed after its draft was created"
                    );
                    let original_hash: [u8; 32] = Sha256::digest(&bytes).into();
                    let backup_dir = backup.path().join("world-data");
                    fs::create_dir_all(&backup_dir)?;
                    let shared_backup = backup_dir.join(filename);
                    copy_sync(&canonical, &shared_backup)?;
                    Some((canonical, shared_backup, original_hash, compressed))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ensure!(
                        planned.source_nbt.is_none(),
                        "{label} data disappeared after its draft was created"
                    );
                    None
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {label} data"));
                }
            };
            let replacement = nbt::write(&planned.document)?;
            let compressed = current
                .as_ref()
                .is_none_or(|(_, _, _, compressed)| *compressed);
            let bytes = if compressed {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&replacement)?;
                gzip.finish()?
            } else {
                replacement.clone()
            };
            let mut stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&directory)?;
            stage.write_all(&bytes)?;
            stage.flush()?;
            stage.as_file().sync_all()?;
            let staged = if compressed {
                nbt::read_gzip(File::open(stage.path())?)?
            } else {
                nbt::read(&bytes)?
            };
            ensure!(
                nbt::write(&staged)? == replacement,
                "staged {label} data failed the NBT round-trip check"
            );
            validate(&staged)?;
            let (target, backup, original_hash) = match current {
                Some((target, backup, hash, _)) => (target, Some(backup), Some(hash)),
                None => (path, None, None),
            };
            replacements.push(crate::save_transaction::Replacement {
                target: target.clone(),
                backup,
                stage,
                original_hash,
            });
            if filename == "world_clocks.dat" {
                world_clocks_path = Some(target);
            } else if filename == "weather.dat" {
                weather_path = Some(target);
            } else if filename == "random_sequences.dat" {
                random_sequences_path = Some(target);
            } else {
                scoreboard_path = Some(target);
            }
        }

        if let Some(planned) = &plan.level_time {
            let path = self.root.join("level.dat");
            let meta = fs::symlink_metadata(&path).context("cannot inspect level data")?;
            ensure!(
                meta.is_file() && ordinary(&meta),
                "level data must be an ordinary file"
            );
            let canonical = path.canonicalize()?;
            ensure!(
                canonical.parent() == Some(self.root.as_path()),
                "level data resolves outside the world"
            );
            let original = nbt::decompress_limited(File::open(&canonical)?)?;
            let current =
                nbt::read_gzip(original.as_slice()).context("cannot decode level data")?;
            crate::world::WorldReader::validate_level_game_time(&current)?;
            if let Some(packs) = &plan.generation_packs {
                ensure!(
                    crate::world::WorldReader::data_pack_settings_from_document(&current)?
                        == packs.selection,
                    "world data pack selection changed during staging"
                );
            }
            ensure!(
                nbt::write(&current)? == planned.source_nbt,
                "level data changed after its draft was created"
            );
            let original_hash: [u8; 32] = Sha256::digest(&original).into();
            let backup_dir = backup.path().join("world-data");
            fs::create_dir_all(&backup_dir)?;
            let level_backup = backup_dir.join("level.dat");
            copy_sync(&canonical, &level_backup)?;

            let old = self.root.join("level.dat_old");
            let old_source = match fs::symlink_metadata(&old) {
                Ok(meta) => {
                    ensure!(
                        meta.is_file() && ordinary(&meta),
                        "level.dat_old must be an ordinary file"
                    );
                    let old = old.canonicalize()?;
                    ensure!(
                        old.parent() == Some(self.root.as_path()),
                        "level.dat_old resolves outside the world"
                    );
                    let hash = hash_file(&old)?;
                    let old_backup = backup_dir.join("level.dat_old");
                    copy_sync(&old, &old_backup)?;
                    Some((old, old_backup, hash))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).context("cannot inspect level.dat_old"),
            };
            let mut old_stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&self.root)?;
            old_stage.write_all(&original)?;
            old_stage.flush()?;
            old_stage.as_file().sync_all()?;
            let (old_target, old_backup, old_hash) = match old_source {
                Some((path, backup, hash)) => (path, Some(backup), Some(hash)),
                None => (old, None, None),
            };
            replacements.push(crate::save_transaction::Replacement {
                target: old_target,
                backup: old_backup,
                stage: old_stage,
                original_hash: old_hash,
            });

            let replacement = nbt::write(&planned.document)?;
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&replacement)?;
            let mut stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&self.root)?;
            stage.write_all(&gzip.finish()?)?;
            stage.flush()?;
            stage.as_file().sync_all()?;
            let staged = nbt::read_gzip(File::open(stage.path())?)?;
            ensure!(
                nbt::write(&staged)? == replacement,
                "staged level data failed the NBT round-trip check"
            );
            crate::world::WorldReader::validate_level_game_time(&staged)?;
            replacements.push(crate::save_transaction::Replacement {
                target: canonical.clone(),
                backup: Some(level_backup),
                stage,
                original_hash: Some(original_hash),
            });
            level_path = Some(canonical);
        }

        let mut note = File::create(backup.path().join("backup.txt"))?;
        writeln!(
            note,
            "Minecraft Native coordinated save backup\nregions={}\nchunks={}\nentity_regions={}\nentity_chunks={}\npoi_regions={}\npoi_chunks={}\nabsent_regions={}\nplayers={}\nstatistics={}\nworld_clocks={}\nweather={}\nrandom_sequences={}\nscoreboard={}\nlevel={}",
            region_paths.len(),
            plan.chunk_count(),
            entity_region_paths.len(),
            plan.entity_chunks.len(),
            poi_region_paths.len(),
            plan.poi_chunks.len(),
            absent_dependencies.len(),
            plan.players.len(),
            plan.statistics.len(),
            plan.world_clocks.is_some() as usize,
            plan.weather.is_some() as usize,
            plan.random_sequences.is_some() as usize,
            plan.scoreboard.is_some() as usize,
            plan.level_time.is_some() as usize
        )?;
        note.sync_all()?;
        let backup_directory = backup.keep();
        let mut dependencies: Vec<_> = dependencies
            .into_iter()
            .map(|(target, backup)| crate::save_transaction::Dependency::Present { target, backup })
            .collect();
        dependencies.extend(absent_dependencies);
        dependencies.extend(special_dependencies);
        crate::save_transaction::commit_with_deletions(
            &self.root,
            &backup_directory,
            replacements,
            dependencies,
            deletions,
        )
        .with_context(|| {
            format!(
                "cannot atomically replace world data; backup retained at {}",
                backup_directory.display()
            )
        })?;

        Ok(WorldSaveResult {
            region_paths,
            entity_region_paths,
            poi_region_paths,
            player_paths,
            statistics_paths,
            world_clocks_path,
            weather_path,
            random_sequences_path,
            scoreboard_path,
            level_path,
            backup_directory,
        })
    }

    fn rewrite_chunk_data(
        &mut self,
        dimension: &DimensionId,
        chunk_x: i32,
        chunk_z: i32,
        expected_nbt: Option<&[u8]>,
        replacement_nbt: Option<&[u8]>,
        timestamp_seconds: Option<u32>,
    ) -> Result<RewriteResult> {
        let region_x = chunk_x.div_euclid(REGION_SIDE);
        let region_z = chunk_z.div_euclid(REGION_SIDE);
        let region_dir = dimension
            .region_dir(&self.root)
            .canonicalize()
            .context("cannot open dimension region directory")?;
        ensure!(
            region_dir.starts_with(&self.root),
            "region directory is outside the world"
        );
        let name = format!("r.{region_x}.{region_z}.mca");
        let region_path = region_dir.join(&name);
        let metadata =
            fs::symlink_metadata(&region_path).context("cannot inspect existing region")?;
        ensure!(
            metadata.is_file() && ordinary(&metadata),
            "region must be an ordinary file"
        );
        let canonical = region_path.canonicalize()?;
        ensure!(
            canonical.parent() == Some(region_dir.as_path()),
            "region resolves outside its directory"
        );

        let mut stage = tempfile::Builder::new()
            .prefix(".native-region-")
            .tempfile_in(&region_dir)
            .context("cannot create region staging file")?;
        let mut original = File::open(&canonical)?;
        let original_length = original.metadata()?.len();
        ensure!(
            original_length >= HEADER_SIZE
                && original_length.is_multiple_of(SECTOR_SIZE)
                && original_length / SECTOR_SIZE <= MAX_OFFSET + 1,
            "invalid or unsupported region file length"
        );
        std::io::copy(&mut original, stage.as_file_mut())
            .context("cannot stage original region")?;
        stage.as_file_mut().flush()?;
        let baseline_hash = hash_file(stage.path())?;
        let external = audit_region(stage.as_file_mut(), &region_dir, region_x, region_z)?;

        let original_nbt = RegionReader::open_for_region(stage.path(), region_x, region_z)?
            .read_chunk_nbt_bytes(chunk_x, chunk_z)?
            .context("cannot rewrite a missing chunk")?;
        let chunk = nbt::read(&original_nbt)?;
        validate_chunk(&chunk.value, chunk_x, chunk_z)?;
        let encoded = match (expected_nbt, replacement_nbt) {
            (None, None) => {
                let encoded = nbt::write(&chunk)?;
                ensure!(
                    encoded == original_nbt,
                    "chunk NBT cannot be reserialized without changing its bytes"
                );
                encoded
            }
            (Some(expected), Some(replacement)) => {
                ensure!(
                    expected == original_nbt,
                    "chunk changed after its draft was created"
                );
                let draft = nbt::read(replacement).context("invalid chunk draft NBT")?;
                validate_chunk(&draft.value, chunk_x, chunk_z)?;
                ensure!(
                    nbt::write(&draft)? == replacement,
                    "chunk draft cannot be reserialized without changing its bytes"
                );
                replacement.to_vec()
            }
            _ => anyhow::bail!("chunk rewrite requires both source and replacement NBT"),
        };
        let backup_directory =
            backup_region(&self.root, dimension, &name, stage.path(), &external)?;
        let external_path = region_dir.join(format!("c.{chunk_x}.{chunk_z}.mcc"));
        let retain_external = external.iter().any(|path| *path == external_path);
        let compressed = write_staged_chunk(
            stage.as_file_mut(),
            chunk_x,
            chunk_z,
            &encoded,
            timestamp_seconds,
            retain_external,
        )?;
        let mut replacements = Vec::new();
        if let Some(compressed) = &compressed {
            let backup = external
                .iter()
                .find(|path| **path == external_path)
                .map(|path| {
                    backup_directory.join(path.file_name().expect("external chunk filename"))
                });
            replacements.push(stage_external_chunk(
                &region_dir,
                chunk_x,
                chunk_z,
                compressed,
                &encoded,
                backup,
            )?);
        }
        stage.as_file_mut().flush()?;
        stage
            .as_file()
            .sync_all()
            .context("cannot flush staged region")?;

        if compressed.is_some() {
            verify_external_marker(stage.as_file_mut(), chunk_x, chunk_z)?;
        } else {
            let verify = RegionReader::open_for_region(stage.path(), region_x, region_z)?
                .read_chunk(chunk_x, chunk_z)?
                .context("staged chunk disappeared")?;
            ensure!(
                nbt::write(&verify)? == encoded,
                "staged chunk failed the NBT round-trip check"
            );
        }
        drop(original);
        let backup = backup_directory.join(&name);
        let dependencies = external
            .iter()
            .filter(|path| compressed.is_none() || **path != external_path)
            .map(|path| {
                let name = path.file_name().context("external chunk has no filename")?;
                Ok(crate::save_transaction::Dependency::Present {
                    target: path.clone(),
                    backup: backup_directory.join(name),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        replacements.push(crate::save_transaction::Replacement {
            target: canonical.clone(),
            backup: Some(backup),
            stage,
            original_hash: Some(baseline_hash),
        });
        crate::save_transaction::commit(&self.root, &backup_directory, replacements, dependencies)
            .with_context(|| {
                format!(
                    "cannot atomically replace region; backup retained at {}",
                    backup_directory.display()
                )
            })?;
        Ok(RewriteResult {
            region_path: canonical,
            backup_directory,
        })
    }
}

fn write_staged_chunk(
    file: &mut File,
    chunk_x: i32,
    chunk_z: i32,
    encoded: &[u8],
    timestamp_seconds: Option<u32>,
    retain_external: bool,
) -> Result<Option<Vec<u8>>> {
    let mut compressor = ZlibEncoder::new(Vec::new(), Compression::default());
    compressor.write_all(encoded)?;
    let compressed = compressor.finish()?;
    let length = compressed
        .len()
        .checked_add(1)
        .context("chunk payload length overflow")?;
    ensure!(
        length <= u32::MAX as usize,
        "chunk payload exceeds 32-bit length"
    );
    let inline_allocation = length
        .checked_add(4)
        .context("chunk allocation overflow")?
        .div_ceil(SECTOR_SIZE as usize);
    let external = retain_external || inline_allocation > 255;
    if external {
        ensure!(
            compressed.len() <= nbt::MAX_NBT_BYTES,
            "compressed external chunk exceeds size limit"
        );
    }
    let allocation = if external { 1 } else { inline_allocation };

    let index = chunk_x.rem_euclid(REGION_SIDE) as u64
        + chunk_z.rem_euclid(REGION_SIDE) as u64 * REGION_SIDE as u64;
    file.seek(SeekFrom::Start(index * 4))?;
    let mut previous_location = [0u8; 4];
    file.read_exact(&mut previous_location)?;
    let previous_location = u32::from_be_bytes(previous_location);
    let previous_offset = u64::from(previous_location >> 8);
    let previous_sectors = u64::from(previous_location & 255);
    ensure!(
        previous_location == 0 || (previous_offset >= 2 && previous_sectors > 0),
        "invalid chunk location"
    );
    let reuse = previous_location != 0 && allocation as u64 <= previous_sectors;
    let offset = if reuse {
        previous_offset
    } else {
        file.metadata()?.len() / SECTOR_SIZE
    };
    let sectors = if reuse && !external {
        previous_sectors
    } else {
        allocation as u64
    };
    ensure!(
        offset <= MAX_OFFSET && offset + sectors <= MAX_OFFSET + 1,
        "region has no addressable space for the rewritten chunk"
    );
    file.seek(SeekFrom::Start(offset * SECTOR_SIZE))?;
    file.write_all(&(if external { 1u32 } else { length as u32 }).to_be_bytes())?;
    file.write_all(&[if external { 0x82 } else { 2 }])?;
    if !external {
        file.write_all(&compressed)?;
    }
    if !reuse {
        let padding = allocation * SECTOR_SIZE as usize - if external { 5 } else { length + 4 };
        file.write_all(&vec![0; padding])?;
    }
    file.seek(SeekFrom::Start(index * 4))?;
    let location = ((offset as u32) << 8) | sectors as u32;
    file.write_all(&location.to_be_bytes())?;
    if let Some(timestamp_seconds) = timestamp_seconds {
        file.seek(SeekFrom::Start(SECTOR_SIZE + index * 4))?;
        file.write_all(&timestamp_seconds.to_be_bytes())?;
    }
    Ok(external.then_some(compressed))
}

fn verify_external_marker(file: &mut File, x: i32, z: i32) -> Result<()> {
    let index =
        x.rem_euclid(REGION_SIDE) as u64 + z.rem_euclid(REGION_SIDE) as u64 * REGION_SIDE as u64;
    file.seek(SeekFrom::Start(index * 4))?;
    let mut location = [0u8; 4];
    file.read_exact(&mut location)?;
    let location = u32::from_be_bytes(location);
    ensure!(
        location >> 8 >= 2 && location & 255 == 1,
        "invalid staged external chunk allocation"
    );
    file.seek(SeekFrom::Start(u64::from(location >> 8) * SECTOR_SIZE))?;
    let mut record = [0u8; 5];
    file.read_exact(&mut record)?;
    ensure!(
        record == [0, 0, 0, 1, 0x82],
        "invalid staged external chunk marker"
    );
    Ok(())
}

fn stage_external_chunk(
    region_dir: &Path,
    x: i32,
    z: i32,
    compressed: &[u8],
    expected: &[u8],
    backup: Option<PathBuf>,
) -> Result<crate::save_transaction::Replacement> {
    let target = region_dir.join(format!("c.{x}.{z}.mcc"));
    let original_hash = if let Some(backup) = &backup {
        let meta =
            fs::symlink_metadata(&target).context("external chunk disappeared during staging")?;
        ensure!(
            meta.is_file() && ordinary(&meta),
            "external chunk must be an ordinary file"
        );
        ensure!(
            target.canonicalize()?.parent() == Some(region_dir),
            "external chunk resolves outside its region directory"
        );
        Some(hash_file(backup)?)
    } else {
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => anyhow::bail!("unreferenced external chunk already exists"),
            Err(error) => return Err(error.into()),
        }
        None
    };
    let mut stage = tempfile::Builder::new()
        .prefix(".native-stage-")
        .tempfile_in(region_dir)?;
    stage.write_all(compressed)?;
    stage.flush()?;
    stage.as_file().sync_all()?;
    let decoded =
        nbt::decompress_limited(flate2::read::ZlibDecoder::new(File::open(stage.path())?))?;
    ensure!(
        decoded == expected,
        "staged external chunk failed the NBT round-trip check"
    );
    Ok(crate::save_transaction::Replacement {
        target,
        backup,
        stage,
        original_hash,
    })
}

fn clear_staged_chunk(file: &mut File, x: i32, z: i32, timestamp: u32) -> Result<()> {
    let index =
        x.rem_euclid(REGION_SIDE) as u64 + z.rem_euclid(REGION_SIDE) as u64 * REGION_SIDE as u64;
    file.seek(SeekFrom::Start(index * 4))?;
    file.write_all(&0u32.to_be_bytes())?;
    file.seek(SeekFrom::Start(SECTOR_SIZE + index * 4))?;
    file.write_all(&timestamp.to_be_bytes())?;
    Ok(())
}

pub(crate) fn validate_chunk(chunk: &Tag, x: i32, z: i32) -> Result<()> {
    validate_generation_chunk(chunk, x, z)?;
    ensure!(
        matches!(chunk.get("Status"), Some(Tag::String(value)) if value.matches("minecraft:full")),
        "only full chunks can be rewritten"
    );
    Ok(())
}

/// Validate a saved generation input without assuming it is a full chunk.
/// This does not establish that its stage-specific data can be imported.
pub(crate) fn validate_generation_chunk(chunk: &Tag, x: i32, z: i32) -> Result<()> {
    let Tag::Compound(fields) = chunk else {
        anyhow::bail!("chunk NBT root is not a compound");
    };
    for name in ["DataVersion", "xPos", "zPos", "Status", "sections"] {
        ensure!(
            fields.iter().filter(|(key, _)| key.matches(name)).count() <= 1,
            "duplicate chunk {name} tags are not supported"
        );
    }
    ensure!(
        matches!(chunk.get("DataVersion"), Some(Tag::Int(value)) if *value == TARGET_DATA_VERSION),
        "chunk is not data version {TARGET_DATA_VERSION}"
    );
    ensure!(
        matches!(chunk.get("xPos"), Some(Tag::Int(value)) if *value == x),
        "chunk X coordinate does not match its region entry"
    );
    ensure!(
        matches!(chunk.get("zPos"), Some(Tag::Int(value)) if *value == z),
        "chunk Z coordinate does not match its region entry"
    );
    const STATUSES: [&str; 10] = [
        "minecraft:empty",
        "minecraft:structure_starts",
        "minecraft:structure_references",
        "minecraft:biomes",
        "minecraft:terrain",
        "minecraft:features",
        "minecraft:initialize_light",
        "minecraft:light",
        "minecraft:spawn",
        "minecraft:full",
    ];
    ensure!(
        matches!(chunk.get("Status"), Some(Tag::String(value)) if STATUSES.iter().any(|status| value.matches(status))),
        "unknown or missing chunk generation status"
    );
    palette::decode_sections(chunk).context("unsupported or invalid chunk section")?;
    palette::validate_26_3_block_states(chunk).context("unsupported 26.3 block-state format")?;
    Ok(())
}

fn audit_region(
    file: &mut File,
    directory: &Path,
    region_x: i32,
    region_z: i32,
) -> Result<Vec<PathBuf>> {
    let length = file.metadata()?.len();
    ensure!(
        length >= HEADER_SIZE && length.is_multiple_of(SECTOR_SIZE),
        "invalid or incomplete region file length"
    );
    ensure!(
        length / SECTOR_SIZE <= MAX_OFFSET + 1,
        "region is larger than the location table supports"
    );
    let mut header = [0u8; HEADER_SIZE as usize];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    let mut intervals = Vec::new();
    let mut external = Vec::new();
    for index in 0..1024usize {
        let offset = index * 4;
        let entry = u32::from_be_bytes(header[offset..offset + 4].try_into()?);
        if entry == 0 {
            continue;
        }
        let start = u64::from(entry >> 8);
        let count = u64::from(entry & 255);
        ensure!(
            start >= 2 && count > 0 && start + count <= length / SECTOR_SIZE,
            "invalid chunk sector allocation at entry {index}"
        );
        intervals.push((start, start + count));
        file.seek(SeekFrom::Start(start * SECTOR_SIZE))?;
        let mut record = [0u8; 5];
        file.read_exact(&mut record)?;
        let stored_length = u64::from(u32::from_be_bytes(record[..4].try_into()?));
        ensure!(
            stored_length >= 1 && stored_length <= count * SECTOR_SIZE - 4,
            "invalid chunk length at entry {index}"
        );
        let compression = record[4] & 0x7f;
        ensure!(
            (1..=4).contains(&compression),
            "unsupported chunk compression {compression} at entry {index}"
        );
        if record[4] & 0x80 != 0 {
            ensure!(
                stored_length == 1,
                "external chunk marker has inline data at entry {index}"
            );
            let x = region_x
                .checked_mul(REGION_SIDE)
                .and_then(|value| value.checked_add((index % 32) as i32))
                .context("external chunk X overflows")?;
            let z = region_z
                .checked_mul(REGION_SIDE)
                .and_then(|value| value.checked_add((index / 32) as i32))
                .context("external chunk Z overflows")?;
            let path = directory.join(format!("c.{x}.{z}.mcc"));
            let metadata = fs::symlink_metadata(&path)
                .with_context(|| format!("external chunk is missing: {}", path.display()))?;
            ensure!(
                metadata.is_file() && ordinary(&metadata),
                "external chunk is not an ordinary file"
            );
            ensure!(
                metadata.len() <= nbt::MAX_NBT_BYTES as u64,
                "external chunk exceeds the supported size limit"
            );
            ensure!(
                path.canonicalize()?.parent() == Some(directory),
                "external chunk resolves outside its region directory"
            );
            external.push(path);
        }
    }
    intervals.sort_unstable();
    ensure!(
        intervals.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "overlapping region chunk allocations"
    );
    Ok(external)
}

fn backup_region(
    root: &Path,
    dimension: &DimensionId,
    name: &str,
    original: &Path,
    external: &[PathBuf],
) -> Result<PathBuf> {
    let backups = root.join(".minecraft-native-backups");
    match fs::symlink_metadata(&backups) {
        Ok(meta) => ensure!(
            meta.is_dir() && ordinary(&meta),
            "backup directory must be an ordinary directory"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&backups)?,
        Err(error) => return Err(error.into()),
    }
    ensure!(
        backups.canonicalize()?.starts_with(root),
        "backup directory is outside the world"
    );
    let dir = tempfile::Builder::new()
        .prefix("region-")
        .tempdir_in(&backups)?;
    copy_sync(original, &dir.path().join(name))?;
    for path in external {
        let file_name = path.file_name().context("external chunk has no filename")?;
        copy_sync(path, &dir.path().join(file_name))?;
    }
    let mut manifest = File::create(dir.path().join("backup.txt"))?;
    writeln!(
        manifest,
        "Minecraft Native region backup\ndimension={}:{}\nregion={name}\nexternal_chunks={}",
        dimension.namespace,
        dimension.path,
        external.len()
    )?;
    manifest.sync_all()?;
    Ok(dir.keep())
}

fn copy_sync(source: &Path, destination: &Path) -> Result<()> {
    let mut input = File::open(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    std::io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    Ok(())
}

pub(crate) fn hash_file(path: &Path) -> Result<[u8; 32]> {
    hash_file_with_checkpoint(path, &mut || Ok(()))
}

fn hash_file_with_checkpoint(
    path: &Path,
    checkpoint: &mut impl FnMut() -> Result<()>,
) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        checkpoint()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(windows)]
struct WorldLock(File);

#[cfg(windows)]
impl WorldLock {
    fn acquire(root: &Path) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION},
            Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
            System::IO::OVERLAPPED,
        };
        let lock_error = |error: std::io::Error| {
            if matches!(error.raw_os_error(), Some(value) if value == ERROR_LOCK_VIOLATION as i32 || value == ERROR_SHARING_VIOLATION as i32)
            {
                anyhow::Error::new(WorldInUse).context(error)
            } else {
                anyhow::Error::new(error).context("session.lock cannot be locked")
            }
        };
        let path = root.join("session.lock");
        if let Ok(meta) = fs::symlink_metadata(&path) {
            ensure!(
                meta.is_file() && !meta.file_type().is_symlink(),
                "session.lock must be an ordinary file"
            );
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(lock_error)?;
        let mut overlap: OVERLAPPED = unsafe { std::mem::zeroed() };
        // Java FileChannel.tryLock() locks [0, Long.MAX_VALUE) on this file.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle() as _,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                u32::MAX,
                0x7fff_ffff,
                &mut overlap,
            )
        };
        if ok == 0 {
            return Err(lock_error(std::io::Error::last_os_error()));
        }
        Ok(Self(file))
    }
}

#[cfg(windows)]
impl Drop for WorldLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{Storage::FileSystem::UnlockFileEx, System::IO::OVERLAPPED};
        let mut overlap: OVERLAPPED = unsafe { std::mem::zeroed() };
        unsafe {
            UnlockFileEx(
                self.0.as_raw_handle() as _,
                0,
                u32::MAX,
                0x7fff_ffff,
                &mut overlap,
            );
        }
    }
}

#[cfg(not(windows))]
struct WorldLock;

#[cfg(not(windows))]
impl WorldLock {
    fn acquire(_root: &Path) -> Result<Self> {
        anyhow::bail!("world writing is currently supported only on Windows")
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::{
        edit::{BlockChange, draft_chunk_blocks},
        heightmap::{BlockHeightFlags, HeightBounds, SpawnHeightmapKind, SpawnHeightmaps},
        nbt::{NamedTag, TagType},
        palette::{self, BlockState},
        world::ChunkPos,
    };
    use flate2::write::{GzEncoder, ZlibEncoder};

    fn test_world() -> tempfile::TempDir {
        // Windows sandboxes may forbid replacement in the system temporary folder.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix("world-")
            .tempdir_in(root)
            .unwrap()
    }

    #[test]
    fn statistics_are_saved_with_player_and_reject_stale_sources() {
        use crate::statistics::{PlayerStatistics, StatisticType};
        for existed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let uuid = [1, -2, 3, 4];
            let player = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                ]),
            };
            let player_dir = world.path().join("players/data");
            fs::create_dir_all(&player_dir).unwrap();
            let player_path = player_dir.join(player_data_filename(uuid));
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&nbt::write(&player).unwrap()).unwrap();
            let original_player = gzip.finish().unwrap();
            fs::write(&player_path, &original_player).unwrap();
            let stats_dir = world.path().join("players/stats");
            fs::create_dir_all(&stats_dir).unwrap();
            let stats_path = stats_dir.join(player_data_filename(uuid).replace(".dat", ".json"));
            let original = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":4}},"future":{"keep":true}}"#;
            if existed {
                fs::write(&stats_path, original).unwrap();
            }
            let mut statistics =
                PlayerStatistics::read(existed.then_some(original.as_slice())).unwrap();
            statistics
                .increment(StatisticType::Used, "shield", 3)
                .unwrap();
            let mut updated = player.clone();
            let Tag::Compound(fields) = &mut updated.value else {
                unreachable!()
            };
            fields.push(("Health".into(), Tag::Float(17.0)));
            let plan = || {
                let mut plan = WorldSavePlan::new();
                plan.add_player_data(uuid, &player, &updated, |_, _| Ok(()))
                    .unwrap();
                plan.add_player_statistics(uuid, &statistics).unwrap();
                assert!(plan.add_player_statistics(uuid, &statistics).is_err());
                plan
            };
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let mut orphan = WorldSavePlan::new();
            orphan
                .add_player_data([7; 4], &player, &updated, |_, _| Ok(()))
                .unwrap();
            orphan.add_player_statistics(uuid, &statistics).unwrap();
            assert!(guard.write_plan(orphan, |_, _| Ok(())).is_err());
            fs::write(&stats_path, b"outside writer").unwrap();
            assert!(guard.write_plan(plan(), |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&player_path).unwrap(), original_player);
            assert_eq!(fs::read(&stats_path).unwrap(), b"outside writer");
            if existed {
                fs::write(&stats_path, original).unwrap();
            } else {
                fs::remove_file(&stats_path).unwrap();
            }
            let result = guard.write_plan(plan(), |_, _| Ok(())).unwrap();
            assert_eq!(
                result.statistics_paths,
                vec![stats_path.canonicalize().unwrap()]
            );
            let saved = fs::read(&stats_path).unwrap();
            assert_eq!(
                PlayerStatistics::read(Some(&saved))
                    .unwrap()
                    .value(StatisticType::Used, "shield")
                    .unwrap(),
                if existed { 7 } else { 3 }
            );
            assert_eq!(
                nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
                updated
            );
            if existed {
                assert!(
                    std::str::from_utf8(&saved)
                        .unwrap()
                        .contains(r#"{"keep":true}"#)
                );
                assert_eq!(
                    fs::read(
                        result
                            .backup_directory
                            .join("player-statistics")
                            .join(stats_path.file_name().unwrap())
                    )
                    .unwrap(),
                    original
                );
            }
        }
    }

    #[test]
    fn missing_world_clocks_are_created_and_existing_files_are_never_overwritten() {
        use crate::world::SavedClock;
        let world = test_world();
        fixture(world.path());
        let id = DimensionId::parse("minecraft:overworld").unwrap();
        let clocks = BTreeMap::from([(
            id.clone(),
            SavedClock {
                total_ticks: 42,
                partial_tick: 0.25,
                rate: 0.5,
                paused: false,
            },
        )]);
        let mut plan = WorldSavePlan::new();
        plan.add_new_world_clocks(&clocks).unwrap();
        assert!(plan.add_new_world_clocks(&clocks).is_err());
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let path = world.path().join("data/minecraft/world_clocks.dat");
        assert_eq!(result.world_clocks_path, Some(path.canonicalize().unwrap()));
        let saved = nbt::read_gzip(File::open(&path).unwrap()).unwrap();
        assert_eq!(crate::world::parse_world_clocks(&saved).unwrap(), clocks);
        let original = fs::read(&path).unwrap();
        let mut stale = WorldSavePlan::new();
        stale.add_new_world_clocks(&clocks).unwrap();
        assert!(guard.write_plan(stale, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn new_singleplayer_is_created_with_level_identity_and_rejects_stale_sources() {
        let world = test_world();
        fixture(world.path());
        let level_path = world.path().join("level.dat");
        let original_level = fs::read(&level_path).unwrap();
        let (_, source) = anvil::read_level_document(world.path()).unwrap();
        let uuid = [1, -2, 3, 4];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                ("future_player".into(), Tag::String("keep".into())),
            ]),
        };
        let mut plan = WorldSavePlan::new();
        plan.add_new_singleplayer(uuid, &source, 123, &player, |_| Ok(()))
            .unwrap();
        assert!(plan.add_level_time(&source, 1).is_err());
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let player_path = world
            .path()
            .join("players/data")
            .join(player_data_filename(uuid));
        assert_eq!(
            result.player_paths,
            vec![player_path.canonicalize().unwrap()]
        );
        assert_eq!(
            nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
            player
        );
        let saved_level = nbt::read_gzip(File::open(&level_path).unwrap()).unwrap();
        assert_eq!(
            saved_level
                .value
                .get("Data")
                .unwrap()
                .get("singleplayer_uuid"),
            Some(&Tag::IntArray(uuid.to_vec()))
        );
        assert_eq!(
            crate::world::WorldReader::validate_level_game_time(&saved_level).unwrap(),
            123
        );
        let reader = crate::world::WorldReader::open(
            world.path(),
            DimensionId::parse("minecraft:overworld").unwrap(),
        )
        .unwrap();
        assert_eq!(reader.singleplayer_uuid_words().unwrap(), Some(uuid));
        assert_eq!(reader.read_player().unwrap(), Some(player.clone()));
        assert_eq!(
            fs::read(world.path().join("level.dat_old")).unwrap(),
            original_level
        );
        assert_eq!(
            fs::read(result.backup_directory.join("world-data/level.dat")).unwrap(),
            original_level
        );
        let player_bytes = fs::read(&player_path).unwrap();
        let level_bytes = fs::read(&level_path).unwrap();
        let mut stale = WorldSavePlan::new();
        stale
            .add_new_singleplayer(uuid, &source, 124, &player, |_| Ok(()))
            .unwrap();
        assert!(guard.write_plan(stale, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(player_path).unwrap(), player_bytes);
        assert_eq!(fs::read(level_path).unwrap(), level_bytes);
    }

    #[test]
    fn new_singleplayer_rejects_conflicts_without_changing_existing_files() {
        let world = test_world();
        fixture(world.path());
        let (_, source) = anvil::read_level_document(world.path()).unwrap();
        let level_path = world.path().join("level.dat");
        let original = fs::read(&level_path).unwrap();
        let uuid = [0, 0, 0, 1];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        };
        let mut invalid = WorldSavePlan::new();
        assert!(
            invalid
                .add_new_singleplayer([0, 0, 0, 2], &source, 0, &player, |_| Ok(()))
                .is_err()
        );
        assert!(!invalid.has_level_time());
        assert!(
            invalid
                .add_new_singleplayer(uuid, &source, 0, &player, |_| anyhow::bail!(
                    "unsupported player data"
                ))
                .is_err()
        );
        assert!(!invalid.has_level_time());
        let dir = world.path().join("players/data");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(player_data_filename(uuid));
        fs::write(&path, b"existing data").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_new_singleplayer(uuid, &source, 0, &player, |_| Ok(()))
            .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(path).unwrap(), b"existing data");
        assert_eq!(fs::read(level_path).unwrap(), original);
        assert!(!world.path().join("level.dat_old").exists());
    }

    #[test]
    fn new_singleplayer_does_not_create_player_when_level_changed() {
        let world = test_world();
        fixture(world.path());
        let (_, source) = anvil::read_level_document(world.path()).unwrap();
        let uuid = [0, 0, 0, 1];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        };
        let mut plan = WorldSavePlan::new();
        plan.add_new_singleplayer(uuid, &source, 5, &player, |_| Ok(()))
            .unwrap();
        let changed = crate::world::WorldReader::update_level_game_time(&source, 2).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&nbt::write(&changed).unwrap()).unwrap();
        let changed_bytes = encoder.finish().unwrap();
        let level_path = world.path().join("level.dat");
        fs::write(&level_path, &changed_bytes).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(level_path).unwrap(), changed_bytes);
        assert!(
            !world
                .path()
                .join("players/data")
                .join(player_data_filename(uuid))
                .exists()
        );
        assert!(!world.path().join("level.dat_old").exists());
    }

    #[test]
    fn level_time_plan_preserves_data_and_rotates_previous_level() {
        for old_exists in [false, true] {
            let world = test_world();
            fixture(world.path());
            let path = world.path().join("level.dat");
            let (_, initial) = anvil::read_level_document(world.path()).unwrap();
            let mut source =
                crate::world::WorldReader::update_level_game_time(&initial, 17).unwrap();
            let Tag::Compound(root) = &mut source.value else {
                unreachable!()
            };
            root.push(("future_root".into(), Tag::Long(42)));
            let Tag::Compound(data) = &mut root
                .iter_mut()
                .find(|(key, _)| key.matches("Data"))
                .unwrap()
                .1
            else {
                unreachable!()
            };
            data.push(("future_data".into(), Tag::String("keep".into())));
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&nbt::write(&source).unwrap()).unwrap();
            let original = gzip.finish().unwrap();
            fs::write(&path, &original).unwrap();
            let old = world.path().join("level.dat_old");
            if old_exists {
                fs::write(&old, b"older backup").unwrap();
            }
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.add_level_time(&source, i64::MIN + 10).unwrap();
            assert!(plan.has_level_time());
            assert!(plan.add_level_time(&source, 1).is_err());
            let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
            assert_eq!(result.level_path, Some(path.canonicalize().unwrap()));
            let saved = nbt::read_gzip(File::open(&path).unwrap()).unwrap();
            assert_eq!(
                crate::world::WorldReader::validate_level_game_time(&saved).unwrap(),
                i64::MIN + 10
            );
            assert_eq!(saved.value.get("future_root"), Some(&Tag::Long(42)));
            assert_eq!(
                saved.value.get("Data").unwrap().get("future_data"),
                Some(&Tag::String("keep".into()))
            );
            assert_eq!(fs::read(&old).unwrap(), original);
            assert_eq!(
                fs::read(result.backup_directory.join("world-data/level.dat")).unwrap(),
                original
            );
            if old_exists {
                assert_eq!(
                    fs::read(result.backup_directory.join("world-data/level.dat_old")).unwrap(),
                    b"older backup"
                );
            }
            let after = fs::read(&path).unwrap();
            let mut stale = WorldSavePlan::new();
            stale.add_level_time(&source, 99).unwrap();
            assert!(guard.write_plan(stale, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&path).unwrap(), after);
            assert_eq!(fs::read(&old).unwrap(), original);
        }
    }

    #[test]
    fn scoreboard_save_preserves_backup_and_rejects_stale_sources_atomically() {
        use crate::statistics::{PlayerStatistics, StatisticType};
        use crate::world::{SavedWeather, WorldReader};
        for compressed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let path = world.path().join("data/minecraft/scoreboard.dat");
            let weather_path = path.parent().unwrap().join("weather.dat");
            let reader =
                WorldReader::open(world.path(), DimensionId::parse("the_nether").unwrap()).unwrap();
            assert!(reader.scoreboard().unwrap().source().is_none());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let source = crate::scoreboard::tests::fixture();
            let bytes = nbt::write(&source).unwrap();
            let original = if compressed {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&bytes).unwrap();
                gzip.finish().unwrap()
            } else {
                bytes
            };
            fs::write(&path, &original).unwrap();
            let weather =
                WorldReader::update_weather_document(None, SavedWeather::default()).unwrap();
            let weather_bytes = nbt::write(&weather).unwrap();
            fs::write(&weather_path, &weather_bytes).unwrap();
            let uuid = [1, -2, 3, 4];
            let player = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                ]),
            };
            let player_path = world
                .path()
                .join("players/data")
                .join(player_data_filename(uuid));
            fs::create_dir_all(player_path.parent().unwrap()).unwrap();
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&nbt::write(&player).unwrap()).unwrap();
            let original_player = gzip.finish().unwrap();
            fs::write(&player_path, &original_player).unwrap();
            let mut player_after = player.clone();
            let Tag::Compound(fields) = &mut player_after.value else {
                unreachable!()
            };
            fields.push(("Health".into(), Tag::Float(17.0)));
            let statistics_path = world
                .path()
                .join("players/stats")
                .join(player_data_filename(uuid).replace(".dat", ".json"));
            fs::create_dir_all(statistics_path.parent().unwrap()).unwrap();
            let original_statistics = br#"{"DataVersion":5023,"stats":{"minecraft:used":{"minecraft:shield":7}}}"#;
            fs::write(&statistics_path, original_statistics).unwrap();
            let mut statistics = PlayerStatistics::read(Some(original_statistics)).unwrap();
            statistics
                .increment(StatisticType::Used, "shield", 1)
                .unwrap();
            let mut scoreboard = reader.scoreboard().unwrap();
            assert_eq!(scoreboard.source(), Some(&source));
            assert_eq!(fs::read(&path).unwrap(), original);
            scoreboard
                .award(Some("Alex"), &[(StatisticType::Used, "shield", 1)])
                .unwrap();
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.add_player_data(uuid, &player, &player_after, |_, _| Ok(()))
                .unwrap();
            plan.add_player_statistics(uuid, &statistics).unwrap();
            plan.add_scoreboard(&scoreboard).unwrap();
            assert!(plan.has_scoreboard());
            assert!(plan.add_scoreboard(&scoreboard).is_err());
            plan.add_weather(
                Some(&weather),
                SavedWeather {
                    raining: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut changed = source.clone();
            let Tag::Compound(root) = &mut changed.value else {
                unreachable!()
            };
            root.push(("other".into(), Tag::Int(1)));
            let stale = nbt::write(&changed).unwrap();
            fs::write(&path, &stale).unwrap();
            assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&path).unwrap(), stale);
            assert_eq!(fs::read(&weather_path).unwrap(), weather_bytes);
            assert_eq!(fs::read(&player_path).unwrap(), original_player);
            assert_eq!(fs::read(&statistics_path).unwrap(), original_statistics);

            fs::write(&path, &original).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.add_player_data(uuid, &player, &player_after, |_, _| Ok(()))
                .unwrap();
            plan.add_player_statistics(uuid, &statistics).unwrap();
            plan.add_scoreboard(&scoreboard).unwrap();
            plan.add_weather(
                Some(&weather),
                SavedWeather {
                    raining: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
            assert_eq!(
                result.scoreboard_path.as_deref(),
                Some(path.canonicalize().unwrap().as_path())
            );
            assert_eq!(
                fs::read(result.backup_directory.join("world-data/scoreboard.dat")).unwrap(),
                original
            );
            let output = fs::read(&path).unwrap();
            assert_eq!(output.starts_with(&[0x1f, 0x8b]), compressed);
            let saved = if compressed {
                nbt::read_gzip(output.as_slice()).unwrap()
            } else {
                nbt::read(&output).unwrap()
            };
            let restored = crate::scoreboard::Scoreboard::read(Some(saved)).unwrap();
            assert_eq!(restored.score("Alex", "used"), Some(i32::MIN));
            assert_eq!(
                restored.source().unwrap().value.get("future_root"),
                Some(&Tag::Long(42))
            );
            assert_eq!(
                nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
                player_after
            );
            let saved_statistics = fs::read(&statistics_path).unwrap();
            assert_eq!(
                PlayerStatistics::read(Some(&saved_statistics))
                    .unwrap()
                    .value(StatisticType::Used, "shield")
                    .unwrap(),
                8
            );
            assert_ne!(fs::read(&weather_path).unwrap(), weather_bytes);
        }
    }

    #[test]
    fn random_sequences_are_saved_with_backup_and_stale_files_abort_the_transaction() {
        use crate::random_sequences::RandomSequences;
        use crate::world::SavedWeather;
        for compressed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let path = world.path().join("data/minecraft/random_sequences.dat");
            let weather_path = path.parent().unwrap().join("weather.dat");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut source = RandomSequences::read(None).unwrap().draft().unwrap();
            let Tag::Compound(root) = &mut source.value else {
                unreachable!()
            };
            root.push(("future".into(), Tag::Int(42)));
            let bytes = nbt::write(&source).unwrap();
            let original = if compressed {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&bytes).unwrap();
                gzip.finish().unwrap()
            } else {
                bytes
            };
            fs::write(&path, &original).unwrap();
            let weather =
                crate::world::WorldReader::update_weather_document(None, SavedWeather::default())
                    .unwrap();
            let weather_bytes = nbt::write(&weather).unwrap();
            fs::write(&weather_path, &weather_bytes).unwrap();
            let mut sequences = RandomSequences::read(Some(source.clone())).unwrap();
            let mut random = sequences
                .get("minecraft:chests/buried_treasure", 99)
                .unwrap();
            random.next_long();
            sequences
                .set("minecraft:chests/buried_treasure", &random)
                .unwrap();
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.add_random_sequences(&sequences).unwrap();
            assert!(plan.has_random_sequences());
            assert!(plan.add_random_sequences(&sequences).is_err());
            plan.add_weather(
                Some(&weather),
                SavedWeather {
                    raining: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut changed = source.clone();
            let Tag::Compound(root) = &mut changed.value else {
                unreachable!()
            };
            root.push(("other".into(), Tag::Int(1)));
            let stale_bytes = nbt::write(&changed).unwrap();
            fs::write(&path, &stale_bytes).unwrap();
            assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&path).unwrap(), stale_bytes);
            assert_eq!(fs::read(&weather_path).unwrap(), weather_bytes);
            fs::write(&path, &original).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.add_random_sequences(&sequences).unwrap();
            plan.add_weather(
                Some(&weather),
                SavedWeather {
                    raining: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
            assert_eq!(
                result.random_sequences_path.as_deref(),
                Some(path.canonicalize().unwrap().as_path())
            );
            let output = fs::read(&path).unwrap();
            assert_eq!(output.starts_with(&[0x1f, 0x8b]), compressed);
            let document = if compressed {
                nbt::read_gzip(output.as_slice()).unwrap()
            } else {
                nbt::read(&output).unwrap()
            };
            assert_eq!(document.value.get("future"), Some(&Tag::Int(42)));
            let restored = RandomSequences::read(Some(document)).unwrap();
            assert_eq!(
                restored
                    .get("minecraft:chests/buried_treasure", 99)
                    .unwrap()
                    .state(),
                random.state()
            );
            assert_eq!(
                fs::read(
                    result
                        .backup_directory
                        .join("world-data/random_sequences.dat")
                )
                .unwrap(),
                original
            );
            assert_eq!(
                crate::world::parse_weather_data(
                    &nbt::read(&fs::read(&weather_path).unwrap()).unwrap()
                )
                .unwrap()
                .raining,
                true
            );
        }
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut region, 0, 2, &terrain, 10);
        fs::write(&region_path, &region).unwrap();
        let path = world.path().join("data/minecraft/random_sequences.dat");
        let mut sequences = RandomSequences::read(None).unwrap();
        let mut random = sequences.get("minecraft:test", 1).unwrap();
        random.next_long();
        sequences.set("minecraft:test", &random).unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_random_sequences(&sequences).unwrap();
        plan.add_chunk(
            DimensionId::parse("overworld").unwrap(),
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            11,
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_ne!(fs::read(&region_path).unwrap(), region);
        assert_eq!(
            result.region_paths,
            vec![region_path.canonicalize().unwrap()]
        );
        assert_eq!(
            result.random_sequences_path.as_deref(),
            Some(path.canonicalize().unwrap().as_path())
        );
        let data = fs::read(&path).unwrap();
        assert!(data.starts_with(&[0x1f, 0x8b]));
        let restored =
            RandomSequences::read(Some(nbt::read_gzip(data.as_slice()).unwrap())).unwrap();
        assert_eq!(
            restored.get("minecraft:test", 1).unwrap().state(),
            random.state()
        );
    }

    #[test]
    fn weather_plan_preserves_unknown_data_and_detects_stale_or_missing_sources() {
        use crate::world::SavedWeather;
        let weather = SavedWeather {
            clear_weather_time: 37,
            rain_time: 239,
            thunder_time: 919,
            raining: true,
            thundering: false,
        };
        for compressed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let path = world.path().join("data/minecraft/weather.dat");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut source =
                crate::world::WorldReader::update_weather_document(None, SavedWeather::default())
                    .unwrap();
            let Tag::Compound(root) = &mut source.value else {
                unreachable!()
            };
            root.push(("future_root".into(), Tag::Long(42)));
            let Tag::Compound(data) = &mut root
                .iter_mut()
                .find(|(key, _)| key.matches("data"))
                .unwrap()
                .1
            else {
                unreachable!()
            };
            data.push(("future_data".into(), Tag::String("keep".into())));
            let raw = nbt::write(&source).unwrap();
            let original = if compressed {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&raw).unwrap();
                gzip.finish().unwrap()
            } else {
                raw
            };
            fs::write(&path, &original).unwrap();
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let mut stale = WorldSavePlan::new();
            stale.add_weather(None, weather).unwrap();
            assert!(guard.write_plan(stale, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&path).unwrap(), original);
            let mut plan = WorldSavePlan::new();
            plan.add_weather(Some(&source), weather).unwrap();
            assert!(plan.add_weather(Some(&source), weather).is_err());
            let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
            assert_eq!(
                result.weather_path.as_deref(),
                Some(path.canonicalize().unwrap().as_path())
            );
            let saved_bytes = fs::read(&path).unwrap();
            assert_eq!(saved_bytes.starts_with(&[0x1f, 0x8b]), compressed);
            let saved = if compressed {
                nbt::read_gzip(saved_bytes.as_slice()).unwrap()
            } else {
                nbt::read(&saved_bytes).unwrap()
            };
            assert_eq!(crate::world::parse_weather_data(&saved).unwrap(), weather);
            assert_eq!(saved.value.get("future_root"), Some(&Tag::Long(42)));
            assert_eq!(
                saved.value.get("data").unwrap().get("future_data"),
                Some(&Tag::String("keep".into()))
            );
            assert_eq!(
                fs::read(result.backup_directory.join("world-data/weather.dat")).unwrap(),
                original
            );
            let mut old = WorldSavePlan::new();
            old.add_weather(Some(&source), weather).unwrap();
            assert!(guard.write_plan(old, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&path).unwrap(), saved_bytes);
            let clock_path = path.parent().unwrap().join("world_clocks.dat");
            let clock = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("data".into(), Tag::Compound(Vec::new())),
                ]),
            };
            let clock_bytes = nbt::write(&clock).unwrap();
            fs::write(&clock_path, &clock_bytes).unwrap();
            let mut stale_multi = WorldSavePlan::new();
            stale_multi
                .add_world_clocks(
                    &clock,
                    &BTreeMap::from([(
                        DimensionId::parse("minecraft:overworld").unwrap(),
                        crate::world::SavedClock::default(),
                    )]),
                )
                .unwrap();
            stale_multi.add_weather(Some(&source), weather).unwrap();
            assert!(guard.write_plan(stale_multi, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&clock_path).unwrap(), clock_bytes);
            assert_eq!(fs::read(&path).unwrap(), saved_bytes);
        }
        let world = test_world();
        fixture(world.path());
        let path = world.path().join("data/minecraft/weather.dat");
        assert!(!path.exists());
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_weather(None, weather).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(
            result.weather_path.as_deref(),
            Some(path.canonicalize().unwrap().as_path())
        );
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.starts_with(&[0x1f, 0x8b]));
        assert_eq!(
            crate::world::parse_weather_data(&nbt::read_gzip(bytes.as_slice()).unwrap()).unwrap(),
            weather
        );
        let mut duplicate = WorldSavePlan::new();
        duplicate.add_weather(None, weather).unwrap();
        assert!(guard.write_plan(duplicate, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    fn chunk(x: i32, marker: &str) -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(x)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ),
                (
                    "unknown".into(),
                    Tag::Compound(vec![("value".into(), Tag::String(marker.into()))]),
                ),
            ]),
        }
    }

    fn editable_chunk(x: i32) -> NamedTag {
        let mut chunk = chunk(x, "target");
        let Tag::Compound(fields) = &mut chunk.value else {
            unreachable!()
        };
        let (_, sections) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("sections"))
            .unwrap();
        *sections = Tag::List {
            element_type: TagType::Compound,
            values: vec![Tag::Compound(vec![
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
                ("unknown_section".into(), Tag::String("keep".into())),
            ])],
        };
        chunk
    }

    fn block_state(name: &str) -> BlockState {
        BlockState {
            name: name.into(),
            properties: Vec::new(),
        }
    }

    #[test]
    fn ambiguous_chunk_fields_cannot_be_rewritten() {
        let original = chunk(0, "preserved");
        assert!(validate_chunk(&original.value, 0, 0).is_ok());
        for name in ["DataVersion", "xPos", "zPos", "Status", "sections"] {
            let mut ambiguous = original.clone();
            let Tag::Compound(fields) = &mut ambiguous.value else {
                unreachable!()
            };
            let duplicate = fields
                .iter()
                .find(|(key, _)| key.matches(name))
                .unwrap()
                .clone();
            fields.push(duplicate);
            assert!(validate_chunk(&ambiguous.value, 0, 0).is_err(), "{name}");
        }
    }

    fn compressed(root: &NamedTag) -> Vec<u8> {
        let mut output = ZlibEncoder::new(Vec::new(), Compression::default());
        output.write_all(&nbt::write(root).unwrap()).unwrap();
        output.finish().unwrap()
    }

    fn store_record(
        region: &mut [u8],
        slot: usize,
        sector: usize,
        root: &NamedTag,
        timestamp: u32,
    ) {
        let bytes = compressed(root);
        assert!(bytes.len() + 5 <= SECTOR_SIZE as usize);
        region[slot * 4..slot * 4 + 4].copy_from_slice(&(((sector as u32) << 8) | 1).to_be_bytes());
        region[SECTOR_SIZE as usize + slot * 4..SECTOR_SIZE as usize + slot * 4 + 4]
            .copy_from_slice(&timestamp.to_be_bytes());
        let start = sector * SECTOR_SIZE as usize;
        region[start..start + 4].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
        region[start + 4] = 2;
        region[start + 5..start + 5 + bytes.len()].copy_from_slice(&bytes);
    }

    fn entity_chunk(x: i32, entities: Vec<Tag>) -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Position".into(), Tag::IntArray(vec![x, 0])),
                (
                    "Entities".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: entities,
                    },
                ),
            ]),
        }
    }

    fn incompressible_bytes(length: usize) -> Vec<u8> {
        let mut seed = 0x913a12d5u32;
        (0..length)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect()
    }

    fn large_entity_chunk() -> NamedTag {
        entity_chunk(
            0,
            vec![Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:item".into())),
                ("UUID".into(), Tag::IntArray(vec![1, 2, 3, 4])),
                (
                    "payload".into(),
                    Tag::ByteArray(incompressible_bytes(1_060_000)),
                ),
            ])],
        )
    }

    #[test]
    fn fresh_regions_validate_and_round_trip_negative_chunks_and_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.-1.0.mca");
        let mut draft = FreshRegionDraft::new(FreshRegionKind::Terrain, -1, 0);
        let first = chunk(-1, "first");
        let second = chunk(-32, "second");
        let p1 = crate::world::ChunkPos { x: -1, z: 0 };
        let p2 = crate::world::ChunkPos { x: -32, z: 0 };
        draft.add(p1, &first, 123).unwrap();
        draft.add(p2, &second, 456).unwrap();
        assert!(draft.add(p1, &first, 999).is_err());
        assert!(
            draft
                .add(crate::world::ChunkPos { x: 0, z: 0 }, &first, 0)
                .is_err()
        );
        let mut invalid = second.clone();
        let Tag::Compound(fields) = &mut invalid.value else {
            unreachable!()
        };
        fields.push(("xPos".into(), Tag::Int(-31)));
        assert!(
            draft
                .add(crate::world::ChunkPos { x: -31, z: 0 }, &invalid, 0)
                .is_err()
        );
        assert_eq!(draft.chunk_count(), 2);
        let mut stage = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        assert!(draft.write_staged(&mut stage).unwrap().is_empty());
        assert!(draft.write_staged(&mut stage).is_err());
        drop(stage);
        let mut reader = RegionReader::open(&path).unwrap();
        assert_eq!(reader.read_chunk(-1, 0).unwrap(), Some(first));
        assert_eq!(reader.read_chunk(-32, 0).unwrap(), Some(second));
        assert_eq!(reader.read_chunk(-31, 0).unwrap(), None);
        let bytes = fs::read(path).unwrap();
        assert_eq!(
            u32::from_be_bytes(bytes[4096 + 31 * 4..4096 + 32 * 4].try_into().unwrap()),
            123
        );
        assert_eq!(
            u32::from_be_bytes(bytes[4096..4100].try_into().unwrap()),
            456
        );
    }

    #[test]
    fn fresh_entity_regions_return_external_payload_and_preserve_empty_documents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.0.0.mca");
        let position = crate::world::ChunkPos { x: 0, z: 0 };
        let mut draft = FreshRegionDraft::new(FreshRegionKind::Entities, 0, 0);
        let large = large_entity_chunk();
        draft.add(position, &large, 10).unwrap();
        let empty = entity_chunk(1, vec![]);
        let empty_position = crate::world::ChunkPos { x: 1, z: 0 };
        draft.add(empty_position, &empty, 11).unwrap();
        let mut stage = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let external = draft.write_staged(&mut stage).unwrap();
        drop(stage);
        assert_eq!(external.len(), 1);
        assert_eq!(external[0].position, position);
        fs::write(dir.path().join("c.0.0.mcc"), &external[0].compressed).unwrap();
        let mut reader = RegionReader::open(&path).unwrap();
        assert_eq!(reader.read_chunk(0, 0).unwrap(), Some(large));
        assert_eq!(reader.read_chunk(1, 0).unwrap(), Some(empty));
        assert_eq!(reader.read_chunk(2, 0).unwrap(), None);
    }

    #[test]
    fn fresh_regions_reject_wrong_kind_or_nonempty_staging_without_writes() {
        let position = crate::world::ChunkPos { x: 0, z: 0 };
        let mut draft = FreshRegionDraft::new(FreshRegionKind::Poi, 0, 0);
        assert!(draft.add(position, &entity_chunk(0, vec![]), 0).is_err());
        assert_eq!(draft.chunk_count(), 0);
        let poi = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Sections".into(), Tag::Compound(vec![])),
            ]),
        };
        draft.add(position, &poi, 0).unwrap();
        let mut stage = tempfile::tempfile().unwrap();
        stage.write_all(b"unchanged").unwrap();
        assert!(draft.write_staged(&mut stage).is_err());
        stage.seek(SeekFrom::Start(0)).unwrap();
        let mut content = Vec::new();
        stage.read_to_end(&mut content).unwrap();
        assert_eq!(content, b"unchanged");
        let mut empty = tempfile::tempfile().unwrap();
        assert!(
            FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0)
                .write_staged(&mut empty)
                .is_err()
        );
        assert_eq!(empty.metadata().unwrap().len(), 0);
    }

    fn fresh_world_metadata() -> (NamedTag, NamedTag, NamedTag, [i32; 4]) {
        let uuid = [1, -2, 3, 4];
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("Time".into(), Tag::Long(0)),
                    ("singleplayer_uuid".into(), Tag::IntArray(uuid.to_vec())),
                    (
                        "spawn".into(),
                        Tag::Compound(vec![
                            (
                                "dimension".into(),
                                Tag::String("minecraft:overworld".into()),
                            ),
                            ("pos".into(), Tag::IntArray(vec![0, 64, 0])),
                            ("yaw".into(), Tag::Float(0.0)),
                            ("pitch".into(), Tag::Float(0.0)),
                        ]),
                    ),
                ]),
            )]),
        };
        let generator = Tag::Compound(vec![("type".into(), Tag::String("minecraft:noise".into()))]);
        let worldgen = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("seed".into(), Tag::Long(42)),
                        (
                            "dimensions".into(),
                            Tag::Compound(vec![(
                                "minecraft:overworld".into(),
                                Tag::Compound(vec![
                                    ("type".into(), Tag::String("minecraft:overworld".into())),
                                    ("generator".into(), generator),
                                ]),
                            )]),
                        ),
                    ]),
                ),
            ]),
        };
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                (
                    "Dimension".into(),
                    Tag::String("minecraft:overworld".into()),
                ),
                (
                    "Pos".into(),
                    Tag::List {
                        element_type: nbt::TagType::Double,
                        values: vec![Tag::Double(0.5), Tag::Double(64.0), Tag::Double(0.5)],
                    },
                ),
            ]),
        };
        (level, worldgen, player, uuid)
    }

    #[test]
    fn fresh_world_stage_round_trips_metadata_and_regions_without_publishing() {
        let parent = tempfile::tempdir().unwrap();
        let sentinel = parent.path().join("existing-world");
        fs::write(&sentinel, b"untouched").unwrap();
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let clocks = BTreeMap::from([(
            DimensionId::parse("minecraft:overworld").unwrap(),
            crate::world::SavedClock::default(),
        )]);
        let mut draft = FreshWorldDraft::new(
            level.clone(),
            worldgen.clone(),
            player.clone(),
            uuid,
            42,
            clocks.clone(),
        )
        .unwrap();
        let mut rules = crate::world::FluidGameRules {
            spawn_mobs: false,
            advance_time: false,
            water_source_conversion: false,
            respawn_radius: 7,
            random_tick_speed: 9,
            ..Default::default()
        };
        rules
            .set_value("mob_griefing", crate::game_rules::RuleValue::Boolean(false))
            .unwrap();
        rules
            .set_value(
                "max_snow_accumulation_height",
                crate::game_rules::RuleValue::Integer(8),
            )
            .unwrap();
        draft.set_game_rules(rules).unwrap();
        let mut sequences = crate::random_sequences::RandomSequences::read(None).unwrap();
        assert!(draft.set_random_sequences(&sequences).is_err());
        let mut random = sequences.get("example:terrain", 42).unwrap();
        random.next_long();
        sequences.set("example:terrain", &random).unwrap();
        let expected_sequences = sequences.draft().unwrap();
        let mut existing =
            crate::random_sequences::RandomSequences::read(Some(expected_sequences.clone()))
                .unwrap();
        let mut existing_random = existing.get("example:terrain", 42).unwrap();
        existing_random.next_long();
        existing.set("example:terrain", &existing_random).unwrap();
        let mut other_draft = FreshWorldDraft::new(
            level.clone(),
            worldgen.clone(),
            player.clone(),
            uuid,
            42,
            clocks.clone(),
        )
        .unwrap();
        assert!(other_draft.set_random_sequences(&existing).is_err());
        draft.set_random_sequences(&sequences).unwrap();
        assert!(draft.set_random_sequences(&sequences).is_err());
        random.next_long();
        sequences.set("example:terrain", &random).unwrap();
        assert!(
            draft
                .set_game_rules(crate::world::FluidGameRules {
                    random_tick_speed: -1,
                    ..rules
                })
                .is_err()
        );
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(
                crate::world::ChunkPos { x: 0, z: 0 },
                &chunk(0, "stage"),
                123,
            )
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        let stage = draft.stage(parent.path()).unwrap();
        let staged_path = stage.path().to_owned();
        assert!(!stage.path().parent().unwrap().join("level.dat").exists());
        let mut reader =
            crate::world::WorldReader::open(stage.path(), DimensionId::parse("overworld").unwrap())
                .unwrap();
        assert_eq!(reader.singleplayer_uuid_words().unwrap(), Some(uuid));
        assert_eq!(reader.saved_world_seed().unwrap(), Some(42));
        assert_eq!(reader.read_player().unwrap(), Some(player));
        assert_eq!(reader.world_clocks().unwrap(), clocks);
        assert_eq!(reader.fluid_game_rules().unwrap(), rules);
        assert_eq!(
            reader.random_sequences().unwrap().source(),
            Some(&expected_sequences)
        );
        assert!(reader.read_chunk(0, 0).unwrap().is_some());
        assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
        drop(reader);
        drop(stage);
        assert!(!staged_path.exists());
        assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
    }

    #[cfg(windows)]
    #[test]
    fn fresh_world_publishes_named_random_sequences_and_rejects_tampering() {
        let parent = test_world();
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(crate::world::ChunkPos { x: 0, z: 0 }, &chunk(0, "stage"), 1)
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        let mut sequences = crate::random_sequences::RandomSequences::read(None).unwrap();
        let mut random = sequences.get("minecraft:blocks/ladder", 42).unwrap();
        random.next_long();
        sequences.set("minecraft:blocks/ladder", &random).unwrap();
        let expected = sequences.draft().unwrap();
        draft.set_random_sequences(&sequences).unwrap();

        let stage = draft.stage(parent.path()).unwrap();
        fs::write(
            stage.path().join("data/minecraft/random_sequences.dat"),
            b"changed",
        )
        .unwrap();
        assert!(
            stage
                .publish(parent.path(), "Changed", "New World")
                .is_err()
        );
        assert!(!parent.path().join("Changed").exists());

        let stage = draft.stage(parent.path()).unwrap();
        let published = stage.publish(parent.path(), "World", "New World").unwrap();
        let reader = crate::world::WorldReader::open_with_session(
            &published.path,
            DimensionId::parse("overworld").unwrap(),
            published.session().clone(),
        )
        .unwrap();
        let saved = reader.random_sequences().unwrap();
        assert_eq!(saved.source(), Some(&expected));
        assert_eq!(
            saved
                .get("minecraft:blocks/ladder", 42)
                .unwrap()
                .next_long(),
            random.next_long()
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn fresh_world_random_sequences_are_decoded_by_java() {
        use std::process::Command;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let parent = test_world();
        let mut paths = vec![version.join("26.3.jar"), parent.path().to_path_buf()];
        for library in metadata["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = parent.path().join("FreshRandomSequencesOracle.java");
        fs::write(
            &source,
            include_str!("../tests/java/FreshRandomSequencesOracle.java"),
        )
        .unwrap();
        let output = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(crate::world::ChunkPos { x: 0, z: 0 }, &chunk(0, "stage"), 1)
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        let mut sequences = crate::random_sequences::RandomSequences::read(None).unwrap();
        let mut random = sequences.get("minecraft:blocks/ladder", 42).unwrap();
        for _ in 0..7 {
            random.next_long();
        }
        sequences.set("minecraft:blocks/ladder", &random).unwrap();
        draft.set_random_sequences(&sequences).unwrap();
        let stage = draft.stage(parent.path()).unwrap();
        let result = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("FreshRandomSequencesOracle")
            .arg(stage.path().join("data/minecraft/random_sequences.dat"))
            .arg("minecraft:blocks/ladder")
            .arg("42")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let stdout = String::from_utf8(result.stdout).unwrap();
        let actual: i64 = stdout
            .lines()
            .find_map(|line| line.strip_prefix("RESULT "))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(actual, random.next_long());
    }

    #[test]
    fn fresh_world_staging_reports_progress_and_cleans_up_on_cancellation() {
        let parent = tempfile::tempdir().unwrap();
        let sentinel = parent.path().join("existing-world");
        fs::write(&sentinel, b"untouched").unwrap();
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut region = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        for x in 0..2 {
            region
                .add(crate::world::ChunkPos { x, z: 0 }, &chunk(x, "stage"), 1)
                .unwrap();
        }
        draft.add_region(dimension.clone(), region).unwrap();

        for cancel_at in [
            "validate",
            "metadata",
            "metadata_partial",
            "write",
            "verify",
            "verify_metadata",
            "seal",
            "seal_partial",
            "finish",
        ] {
            let mut reached = false;
            let mut metadata_calls = 0;
            let mut seal_calls = 0;
            let result = draft.stage_with_progress(parent.path(), |event| {
                let cancel = match event {
                    FreshWorldStageProgress::Validating => cancel_at == "validate",
                    FreshWorldStageProgress::WritingMetadata => {
                        metadata_calls += 1;
                        cancel_at == "metadata"
                            || (cancel_at == "metadata_partial" && metadata_calls == 2)
                    }
                    FreshWorldStageProgress::WritingChunk { position, .. } => {
                        cancel_at == "write" && position.x == 1
                    }
                    FreshWorldStageProgress::VerifyingChunk { position, .. } => {
                        cancel_at == "verify" && position.x == 0
                    }
                    FreshWorldStageProgress::VerifyingMetadata => cancel_at == "verify_metadata",
                    FreshWorldStageProgress::Sealing => {
                        seal_calls += 1;
                        cancel_at == "seal" || (cancel_at == "seal_partial" && seal_calls == 2)
                    }
                    FreshWorldStageProgress::Finished => cancel_at == "finish",
                    FreshWorldStageProgress::WritingExternalChunk { .. } => false,
                };
                if cancel {
                    reached = true;
                    anyhow::bail!("cancelled at {cancel_at}");
                }
                Ok(())
            });
            assert!(reached, "checkpoint {cancel_at} was not reached");
            assert!(format!("{:#}", result.err().expect("cancelled stage")).contains("cancelled"));
            assert_eq!(
                fs::read_dir(parent.path()).unwrap().count(),
                1,
                "{cancel_at}"
            );
            assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
        }

        let mut written = Vec::new();
        let mut verified = Vec::new();
        let mut finished = false;
        let stage = draft
            .stage_with_progress(parent.path(), |event| {
                match event {
                    FreshWorldStageProgress::WritingChunk {
                        dimension: actual,
                        kind,
                        position,
                    } => {
                        assert_eq!(actual, &dimension);
                        assert_eq!(kind, FreshRegionKind::Terrain);
                        written.push(position);
                    }
                    FreshWorldStageProgress::VerifyingChunk { position, .. } => {
                        verified.push(position)
                    }
                    FreshWorldStageProgress::Finished => finished = true,
                    _ => {}
                }
                Ok(())
            })
            .unwrap();
        let expected = vec![
            crate::world::ChunkPos { x: 0, z: 0 },
            crate::world::ChunkPos { x: 1, z: 0 },
        ];
        assert_eq!(written, expected);
        assert_eq!(verified, expected);
        assert!(finished);
        let mut reader = crate::world::WorldReader::open(stage.path(), dimension).unwrap();
        assert!(reader.read_chunk(0, 0).unwrap().is_some());
        assert!(reader.read_chunk(1, 0).unwrap().is_some());
        drop(reader);
        drop(stage);
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
    }

    #[test]
    fn fresh_world_cancellation_before_external_chunk_write_removes_stage() {
        let parent = tempfile::tempdir().unwrap();
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut document = chunk(0, "large");
        let Tag::Compound(fields) = &mut document.value else {
            unreachable!()
        };
        let mut state = 0x1234_5678_u32;
        let bytes = (0..1_200_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        fields.push(("large_test_data".into(), Tag::ByteArray(bytes)));
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(crate::world::ChunkPos { x: 0, z: 0 }, &document, 1)
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        let mut reached = false;
        let result = draft.stage_with_progress(parent.path(), |event| {
            if matches!(event, FreshWorldStageProgress::WritingExternalChunk { .. }) {
                reached = true;
                anyhow::bail!("cancelled external chunk");
            }
            Ok(())
        });
        assert!(reached, "fixture must produce an external chunk");
        assert!(result.is_err());
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn fresh_world_stage_rejects_mismatches_and_missing_spawn_without_leaking_files() {
        let parent = tempfile::tempdir().unwrap();
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        assert!(
            FreshWorldDraft::new(
                level.clone(),
                worldgen.clone(),
                player.clone(),
                uuid,
                43,
                BTreeMap::new()
            )
            .is_err()
        );
        assert!(
            FreshWorldDraft::new(
                level.clone(),
                worldgen.clone(),
                player.clone(),
                [0; 4],
                42,
                BTreeMap::new()
            )
            .is_err()
        );
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        assert!(draft.stage(parent.path()).is_err());
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 1, 0);
        terrain
            .add(
                crate::world::ChunkPos { x: 32, z: 0 },
                &chunk(32, "not-spawn"),
                1,
            )
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        assert!(draft.stage(parent.path()).is_err());
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn fresh_world_requires_player_and_auxiliary_terrain_chunks() {
        let parent = tempfile::tempdir().unwrap();
        let (level, worldgen, mut player, uuid) = fresh_world_metadata();
        let Tag::Compound(fields) = &mut player.value else {
            unreachable!()
        };
        let position = fields
            .iter_mut()
            .find(|(name, _)| name.matches("Pos"))
            .unwrap();
        position.1 = Tag::List {
            element_type: nbt::TagType::Double,
            values: vec![Tag::Double(-0.25), Tag::Double(64.0), Tag::Double(0.5)],
        };
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let overworld = DimensionId::parse("overworld").unwrap();
        let add_terrain = |draft: &mut FreshWorldDraft, x: i32| {
            let mut region = FreshRegionDraft::new(FreshRegionKind::Terrain, x.div_euclid(32), 0);
            region
                .add(crate::world::ChunkPos { x, z: 0 }, &chunk(x, "stage"), 1)
                .unwrap();
            draft.add_region(overworld.clone(), region).unwrap();
        };
        add_terrain(&mut draft, 0);
        assert!(
            format!("{:#}", draft.stage(parent.path()).err().unwrap()).contains("player chunk")
        );
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
        add_terrain(&mut draft, -1);
        drop(draft.stage(parent.path()).unwrap());
        let mut entities = FreshRegionDraft::new(FreshRegionKind::Entities, -2, 0);
        entities
            .add(
                crate::world::ChunkPos { x: -33, z: 0 },
                &entity_chunk(-33, vec![]),
                1,
            )
            .unwrap();
        draft.add_region(overworld.clone(), entities).unwrap();
        assert!(
            format!("{:#}", draft.stage(parent.path()).err().unwrap()).contains("Entities chunk")
        );
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
        add_terrain(&mut draft, -33);
        drop(draft.stage(parent.path()).unwrap());
        let mut poi = FreshRegionDraft::new(FreshRegionKind::Poi, -3, 0);
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("Sections".into(), Tag::Compound(vec![])),
            ]),
        };
        poi.add(crate::world::ChunkPos { x: -65, z: 0 }, &document, 1)
            .unwrap();
        draft.add_region(overworld.clone(), poi).unwrap();
        assert!(format!("{:#}", draft.stage(parent.path()).err().unwrap()).contains("Poi chunk"));
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
        add_terrain(&mut draft, -65);
        drop(draft.stage(parent.path()).unwrap());
    }

    #[test]
    fn fresh_world_rejects_duplicate_entity_and_passenger_uuids_before_staging() {
        fn entity(uuid: Option<[i32; 4]>, passengers: Vec<Tag>) -> Tag {
            let mut fields = vec![("id".into(), Tag::String("minecraft:pig".into()))];
            if let Some(uuid) = uuid {
                fields.push(("UUID".into(), Tag::IntArray(uuid.to_vec())));
            }
            if !passengers.is_empty() {
                fields.push((
                    "Passengers".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: passengers,
                    },
                ));
            }
            Tag::Compound(fields)
        }
        let parent = tempfile::tempdir().unwrap();
        let (level, worldgen, player, player_uuid) = fresh_world_metadata();
        let a = [41, 42, 43, 44];
        let b = [51, 52, 53, 54];
        let cases = [
            (
                vec![entity(Some(a), vec![])],
                vec![entity(Some(a), vec![])],
                true,
            ),
            (
                vec![entity(Some(a), vec![entity(Some(b), vec![])])],
                vec![entity(Some(b), vec![])],
                true,
            ),
            (vec![entity(Some(player_uuid), vec![])], vec![], true),
            (
                vec![entity(Some(a), vec![entity(Some(b), vec![])])],
                vec![entity(None, vec![])],
                false,
            ),
        ];
        for (first, second, duplicate) in cases {
            let mut draft = FreshWorldDraft::new(
                level.clone(),
                worldgen.clone(),
                player.clone(),
                player_uuid,
                42,
                BTreeMap::new(),
            )
            .unwrap();
            let dimension = DimensionId::parse("overworld").unwrap();
            let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
            let mut entities = FreshRegionDraft::new(FreshRegionKind::Entities, 0, 0);
            for (x, records) in [(0, first), (1, second)] {
                let pos = crate::world::ChunkPos { x, z: 0 };
                terrain.add(pos, &chunk(x, "stage"), 1).unwrap();
                entities.add(pos, &entity_chunk(x, records), 1).unwrap();
            }
            draft.add_region(dimension.clone(), terrain).unwrap();
            draft.add_region(dimension, entities).unwrap();
            if duplicate {
                let error = draft.stage(parent.path()).err().unwrap();
                assert!(format!("{error:#}").contains("duplicate generated entity UUID"));
            } else {
                drop(draft.stage(parent.path()).unwrap());
            }
            assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn fresh_entity_identity_checks_are_dimension_scoped_and_reject_ambiguity() {
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mob = Tag::Compound(vec![("UUID".into(), Tag::IntArray(uuid.to_vec()))]);
        let mut nether = FreshRegionDraft::new(FreshRegionKind::Entities, 0, 0);
        nether
            .add(
                crate::world::ChunkPos { x: 0, z: 0 },
                &entity_chunk(0, vec![mob]),
                1,
            )
            .unwrap();
        draft
            .add_region(DimensionId::parse("minecraft:the_nether").unwrap(), nether)
            .unwrap();
        assert!(draft.validate_entity_identities(&mut |_| Ok(())).is_ok());

        let ambiguous = [
            Tag::Compound(vec![("UUID".into(), Tag::IntArray(vec![1, 2, 3]))]),
            Tag::Compound(vec![
                ("UUID".into(), Tag::IntArray(vec![1; 4])),
                ("UUID".into(), Tag::IntArray(vec![2; 4])),
            ]),
            Tag::Compound(vec![("Passengers".into(), Tag::Int(1))]),
        ];
        for invalid in ambiguous {
            let document = entity_chunk(0, vec![invalid]);
            assert!(collect_fresh_entity_identities(&document, &mut BTreeSet::new()).is_err());
        }
    }

    #[test]
    fn fresh_player_location_rejects_invalid_or_ambiguous_data() {
        let (_, _, player, _) = fresh_world_metadata();
        let Tag::Compound(fields) = player.value else {
            unreachable!()
        };
        assert_eq!(
            fresh_player_location(&fields).unwrap().1,
            crate::world::ChunkPos { x: 0, z: 0 }
        );
        for name in ["Pos", "Dimension"] {
            let mut missing = fields.clone();
            missing.retain(|(key, _)| !key.matches(name));
            assert!(fresh_player_location(&missing).is_err());
            let mut duplicate = fields.clone();
            duplicate.push(
                fields
                    .iter()
                    .find(|(key, _)| key.matches(name))
                    .unwrap()
                    .clone(),
            );
            assert!(fresh_player_location(&duplicate).is_err());
        }
        for value in [f64::NAN, f64::INFINITY, 30_000_513.0] {
            let mut invalid = fields.clone();
            invalid
                .iter_mut()
                .find(|(name, _)| name.matches("Pos"))
                .unwrap()
                .1 = Tag::List {
                element_type: nbt::TagType::Double,
                values: vec![Tag::Double(value), Tag::Double(64.0), Tag::Double(0.0)],
            };
            assert!(fresh_player_location(&invalid).is_err());
        }
    }

    #[test]
    fn fresh_player_chunk_must_belong_to_its_saved_dimension() {
        let parent = tempfile::tempdir().unwrap();
        let (level, worldgen, mut player, uuid) = fresh_world_metadata();
        let Tag::Compound(fields) = &mut player.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(name, _)| name.matches("Dimension"))
            .unwrap()
            .1 = Tag::String("minecraft:the_nether".into());
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(
                crate::world::ChunkPos { x: 0, z: 0 },
                &chunk(0, "overworld"),
                1,
            )
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        assert!(
            format!("{:#}", draft.stage(parent.path()).err().unwrap()).contains("player chunk")
        );
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    fn publishable_stage(parent: &Path) -> FreshWorldStage {
        let (level, worldgen, player, uuid) = fresh_world_metadata();
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(crate::world::ChunkPos { x: 0, z: 0 }, &chunk(0, "stage"), 1)
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        draft.stage(parent).unwrap()
    }

    fn stage_with_selected_file_pack(parent: &Path, id: &str) -> FreshWorldStage {
        let (mut level, worldgen, player, uuid) = fresh_world_metadata();
        let Tag::Compound(root) = &mut level.value else {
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
        data.push((
            "DataPacks".into(),
            Tag::Compound(vec![
                (
                    "Enabled".into(),
                    Tag::List {
                        element_type: nbt::TagType::String,
                        values: vec![Tag::String("vanilla".into()), Tag::String(id.into())],
                    },
                ),
                (
                    "Disabled".into(),
                    Tag::List {
                        element_type: nbt::TagType::String,
                        values: vec![],
                    },
                ),
            ]),
        ));
        let mut draft =
            FreshWorldDraft::new(level, worldgen, player, uuid, 42, BTreeMap::new()).unwrap();
        let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        terrain
            .add(crate::world::ChunkPos { x: 0, z: 0 }, &chunk(0, "stage"), 1)
            .unwrap();
        draft
            .add_region(DimensionId::parse("overworld").unwrap(), terrain)
            .unwrap();
        draft.stage(parent).unwrap()
    }

    #[test]
    fn cancelled_pack_copy_cannot_publish_and_a_new_stage_can_retry() {
        let saves = test_world();
        let source = test_world();
        fs::create_dir(source.path().join("datapacks")).unwrap();
        let bytes = vec![17; 256 * 1024];
        fs::write(source.path().join("datapacks/example.zip"), &bytes).unwrap();
        let snapshot =
            native_resources::datapack_snapshot::DataPackSnapshot::capture(source.path()).unwrap();
        let mut stage = stage_with_selected_file_pack(saves.path(), "file/example.zip");
        let partial = stage.path().join("datapacks/example.zip");
        let error = stage
            .install_data_packs_with_checkpoint(&snapshot, || {
                if fs::metadata(&partial).is_ok_and(|m| m.len() > 0 && m.len() < bytes.len() as u64)
                {
                    anyhow::bail!("cancelled during copy");
                }
                Ok(())
            })
            .unwrap_err();
        assert!(error.to_string().contains("cancelled during copy"));
        assert!(stage.verify_ready().is_err());
        assert!(stage.publish(saves.path(), "World", "New World").is_err());
        assert!(!saves.path().join("World").exists());

        let mut retry = stage_with_selected_file_pack(saves.path(), "file/example.zip");
        retry.install_data_packs(&snapshot).unwrap();
        retry.verify_ready().unwrap();
        assert_eq!(
            fs::read(retry.path().join("datapacks/example.zip")).unwrap(),
            bytes
        );
    }

    #[test]
    fn selected_file_packs_are_required_before_publication_and_recovery() {
        let saves = test_world();
        let stage = stage_with_selected_file_pack(saves.path(), "file/example");
        assert!(format!("{:#}", stage.verify_ready().unwrap_err()).contains("file/example"));
        assert!(stage.publish(saves.path(), "World", "New World").is_err());
        assert!(!saves.path().join("World").exists());

        let source = test_world();
        let absent =
            native_resources::datapack_snapshot::DataPackSnapshot::capture(source.path()).unwrap();
        let mut stage = stage_with_selected_file_pack(saves.path(), "file/example");
        assert!(stage.install_data_packs(&absent).is_err());
        assert!(stage.verify_ready().is_err());
        drop(stage);

        let pack = source.path().join("datapacks/example");
        fs::create_dir_all(&pack).unwrap();
        fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"description":"fixture","min_format":121,"max_format":121}}"#,
        )
        .unwrap();
        let snapshot =
            native_resources::datapack_snapshot::DataPackSnapshot::capture(source.path()).unwrap();
        let mut stage = stage_with_selected_file_pack(saves.path(), "file/example");
        stage.install_data_packs(&snapshot).unwrap();
        stage.verify_ready().unwrap();
        fs::write(
            stage.path().join("datapacks/example/pack.mcmeta"),
            b"changed",
        )
        .unwrap();
        assert!(stage.verify_ready().is_err());
        drop(stage);

        let mut stage = stage_with_selected_file_pack(saves.path(), "file/example");
        stage.install_data_packs(&snapshot).unwrap();
        let published = stage
            .publish(saves.path(), "Data Pack World", "New World")
            .unwrap();
        let reader = crate::world::WorldReader::open(
            &published.path,
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        assert_eq!(
            reader.data_pack_settings().unwrap().enabled,
            vec!["vanilla", "file/example"]
        );
        assert_eq!(
            fs::read(published.path.join("datapacks/example/pack.mcmeta")).unwrap(),
            fs::read(pack.join("pack.mcmeta")).unwrap()
        );
        drop(reader);
        drop(published);

        let stage = stage_with_selected_file_pack(saves.path(), "file/example");
        let reserved =
            crate::world_creation::reserve_world_folder(saves.path(), "World", "New World")
                .unwrap();
        let staging = stage._directory.path().to_owned();
        write_fresh_creation_journal(&staging, &reserved.name, &stage.manifest).unwrap();
        let destination = reserved.path.clone();
        drop(reserved);
        assert_eq!(stage._directory.keep(), staging);
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert!(!destination.join("level.dat").exists());

        let mut stage = stage_with_selected_file_pack(saves.path(), "file/example");
        stage.install_data_packs(&snapshot).unwrap();
        let reserved =
            crate::world_creation::reserve_world_folder(saves.path(), "Recovery", "New World")
                .unwrap();
        let staging = stage._directory.path().to_owned();
        write_fresh_creation_journal(&staging, &reserved.name, &stage.manifest).unwrap();
        let destination = reserved.path.clone();
        drop(reserved);
        assert_eq!(stage._directory.keep(), staging);
        let recovered = recover_fresh_world(saves.path(), &staging).unwrap();
        assert_eq!(recovered.path, destination);
        assert_eq!(
            fs::read(destination.join("datapacks/example/pack.mcmeta")).unwrap(),
            fs::read(pack.join("pack.mcmeta")).unwrap()
        );
    }

    #[test]
    fn enabled_file_pack_paths_and_kinds_are_checked() {
        let mut manifest = BTreeMap::new();
        manifest.insert(PathBuf::from("datapacks/directory"), None);
        manifest.insert(
            PathBuf::from("datapacks/directory/pack.mcmeta"),
            Some([1; 32]),
        );
        manifest.insert(PathBuf::from("datapacks/archive.zip"), Some([2; 32]));
        manifest.insert(PathBuf::from("datapacks/plain.txt"), Some([3; 32]));
        for id in ["file/directory", "file/archive.zip", "vanilla"] {
            assert!(
                verify_enabled_file_packs(&manifest, &[id.into()]).is_ok(),
                "{id}"
            );
        }
        for id in [
            "file/missing",
            "file/plain.txt",
            "file/../directory",
            "file/",
            "file/a\\b",
        ] {
            assert!(
                verify_enabled_file_packs(&manifest, &[id.into()]).is_err(),
                "{id}"
            );
        }
        manifest.remove(Path::new("datapacks/directory/pack.mcmeta"));
        assert!(verify_enabled_file_packs(&manifest, &["file/directory".into()]).is_err());
    }

    #[test]
    fn fresh_world_publication_keeps_existing_world_and_session_lock() {
        let saves = test_world();
        let existing = saves.path().join("World");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("marker"), b"original").unwrap();
        let stage = publishable_stage(saves.path());
        let stage_path = stage.path().to_owned();
        let published = stage.publish(saves.path(), "World", "New World").unwrap();
        assert_eq!(published.name, "World (1)");
        assert!(!stage_path.exists());
        assert_eq!(fs::read(existing.join("marker")).unwrap(), b"original");
        assert!(published.path.join("level.dat").is_file());
        assert!(WorldWriteGuard::acquire(&published.path).is_err());
        let writer = published.session().acquire_write().unwrap();
        drop(writer);
        assert!(
            crate::world::WorldReader::open_with_session(
                &existing,
                DimensionId::parse("overworld").unwrap(),
                published.session().clone(),
            )
            .is_err()
        );
        let reader = crate::world::WorldReader::open_with_session(
            &published.path,
            DimensionId::parse("overworld").unwrap(),
            published.session().clone(),
        )
        .unwrap();
        let path = published.path.clone();
        drop(published);
        assert!(WorldWriteGuard::acquire(&path).is_err());
        let shared = reader.session_guard().unwrap();
        assert!(shared.acquire_write().is_ok());
        drop(shared);
        drop(reader);
        assert!(WorldWriteGuard::acquire(&path).is_ok());
    }

    #[test]
    fn fresh_world_publication_rejects_changed_stages_and_other_destinations() {
        let parent = test_world();
        let other = test_world();
        let stage = publishable_stage(parent.path());
        fs::write(stage.path().join("level.dat"), b"changed").unwrap();
        assert!(stage.publish(parent.path(), "World", "New World").is_err());
        assert!(!parent.path().join("World").exists());
        let stage = publishable_stage(parent.path());
        assert!(stage.publish(other.path(), "World", "New World").is_err());
        assert!(!other.path().join("World").exists());
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn recoverable_publication_preserves_stage_until_preflight_succeeds() {
        let saves = test_world();
        let other = test_world();
        let stage = publishable_stage(saves.path());
        let path = stage.path().to_owned();
        let stage = match stage.publish_recoverable(other.path(), "World", "New World") {
            Err(FreshWorldPublishError::Retryable { error, stage }) => {
                assert!(format!("{error:#}").contains("staged inside"));
                stage
            }
            _ => panic!("wrong destination must retain the stage"),
        };
        assert!(path.join("level.dat").is_file());
        assert!(!other.path().join("World").exists());
        let level = fs::read(path.join("level.dat")).unwrap();
        fs::write(path.join("level.dat"), b"changed").unwrap();
        let stage = match stage.publish_recoverable(saves.path(), "World", "New World") {
            Err(FreshWorldPublishError::Retryable { error, stage }) => {
                assert!(format!("{error:#}").contains("staged world changed"));
                stage
            }
            _ => panic!("modified stage must be retained and rejected"),
        };
        assert!(!saves.path().join("World").exists());
        fs::write(path.join("level.dat"), level).unwrap();
        let published = stage
            .publish_recoverable(saves.path(), "World", "New World")
            .unwrap();
        assert!(published.path.join("level.dat").is_file());
        assert!(!path.exists());
    }

    #[test]
    fn publication_cancellation_before_reservation_retains_a_retryable_stage() {
        for cancel_at in [
            FreshWorldPublishCheckpoint::Verifying,
            FreshWorldPublishCheckpoint::BeforeReservation,
        ] {
            let saves = test_world();
            let stage = publishable_stage(saves.path());
            let staged_path = stage.path().to_owned();
            let original = fs::read(staged_path.join("level.dat")).unwrap();
            let mut verification_checks = 0;
            let stage = match stage.publish_recoverable_with_checkpoint(
                saves.path(),
                "World",
                "New World",
                |checkpoint| {
                    if checkpoint == FreshWorldPublishCheckpoint::Verifying {
                        verification_checks += 1;
                    }
                    if checkpoint == cancel_at
                        && (checkpoint != FreshWorldPublishCheckpoint::Verifying
                            || verification_checks == 4)
                    {
                        anyhow::bail!("requested cancellation");
                    }
                    Ok(())
                },
            ) {
                Err(FreshWorldPublishError::Retryable { error, stage }) => {
                    assert!(format!("{error:#}").contains("requested cancellation"));
                    stage
                }
                _ => panic!("cancellation before reservation must retain the stage"),
            };
            assert!(verification_checks >= 4);
            assert_eq!(fs::read(staged_path.join("level.dat")).unwrap(), original);
            assert!(!saves.path().join("World").exists());
            stage.verify_ready().unwrap();
            let published = stage.publish(saves.path(), "World", "New World").unwrap();
            assert!(published.path.join("level.dat").is_file());
            assert!(!staged_path.exists());
        }
    }

    #[test]
    fn publication_worker_retains_cancelled_stage_and_publishes_on_retry() {
        use std::time::{Duration, Instant};

        let saves = test_world();
        let stage = publishable_stage(saves.path());
        let staged_path = stage.path().to_owned();
        let stage = match FreshWorldPublishWorker::start_with_spawner(
            stage,
            saves.path().to_path_buf(),
            "World".into(),
            "New World".into(),
            |_| Err(std::io::Error::other("thread unavailable")),
        ) {
            Err(error) => {
                assert_eq!(error.error.to_string(), "thread unavailable");
                error.stage
            }
            Ok(_) => panic!("failed launch must retain the stage"),
        };
        assert!(staged_path.join("level.dat").is_file());
        let stage = match FreshWorldPublishWorker::start_with_spawner(
            stage,
            saves.path().to_path_buf(),
            "World".into(),
            "New World".into(),
            |task| {
                drop(task);
                Ok(())
            },
        ) {
            Err(error) => {
                assert!(error.error.to_string().contains("before accepting stage"));
                error.stage
            }
            Ok(_) => panic!("a stopped worker must return the stage"),
        };

        let (resume, gate) = std::sync::mpsc::sync_channel::<()>(1);
        let mut worker = FreshWorldPublishWorker::start_with_spawner(
            stage,
            saves.path().to_path_buf(),
            "World".into(),
            "New World".into(),
            |task| {
                std::thread::Builder::new()
                    .spawn(move || {
                        gate.recv().unwrap();
                        task();
                    })
                    .map(|_| ())
            },
        )
        .unwrap();
        assert_eq!(worker.phase(), FreshWorldPublishPhase::Verifying);
        assert!(worker.cancel());
        resume.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let stage = loop {
            match worker.try_result().unwrap() {
                Some(FreshWorldPublishOutcome::Cancelled(stage)) => break stage,
                Some(_) => panic!("cancellation should return the staged world"),
                None => {}
            }
            assert!(
                Instant::now() < deadline,
                "publication cancellation timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(worker.phase(), FreshWorldPublishPhase::Cancelled);
        assert!(!worker.cancel());
        assert!(worker.try_result().unwrap().is_none());
        assert!(!saves.path().join("World").exists());
        assert!(staged_path.join("level.dat").is_file());

        let mut retry = FreshWorldPublishWorker::start(
            stage,
            saves.path().to_path_buf(),
            "World".into(),
            "New World".into(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let published = loop {
            match retry.try_result().unwrap() {
                Some(FreshWorldPublishOutcome::Published(world)) => break world,
                Some(_) => panic!("retry should publish the staged world"),
                None => {}
            }
            assert!(Instant::now() < deadline, "publication retry timed out");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(retry.phase(), FreshWorldPublishPhase::Published);
        assert!(!retry.cancel());
        assert!(retry.try_result().unwrap().is_none());
        assert!(published.path.join("level.dat").is_file());
        assert!(!staged_path.exists());
        assert!(WorldWriteGuard::acquire(&published.path).is_err());
        let path = published.path.clone();
        drop(published);
        assert!(WorldWriteGuard::acquire(&path).is_ok());
    }

    #[test]
    fn publication_worker_reports_recovery_paths_after_reservation() {
        use std::time::{Duration, Instant};

        let saves = test_world();
        let stage = publishable_stage(saves.path());
        let staging = stage._directory.path().to_owned();
        fs::write(staging.join(FRESH_CREATION_JOURNAL), b"existing").unwrap();
        let mut worker = FreshWorldPublishWorker::start(
            stage,
            saves.path().to_path_buf(),
            "World".into(),
            "New World".into(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match worker.try_result().unwrap() {
                Some(FreshWorldPublishOutcome::Failed(
                    FreshWorldPublishError::RecoveryRequired {
                        error,
                        staging: retained,
                        destination,
                    },
                )) => {
                    assert!(format!("{error:#}").contains("staging files remain"));
                    assert_eq!(retained, staging);
                    assert_eq!(
                        destination,
                        saves.path().canonicalize().unwrap().join("World")
                    );
                    assert!(retained.join("world/level.dat").is_file());
                    assert!(!destination.join("level.dat").exists());
                    break;
                }
                Some(_) => panic!("copy failure must return both recovery paths"),
                None => {}
            }
            assert!(Instant::now() < deadline, "publication failure timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(worker.phase(), FreshWorldPublishPhase::Failed);
        assert!(!worker.cancel());
        assert!(worker.try_result().unwrap().is_none());
    }

    #[test]
    fn ordinary_publish_error_retains_stage_across_error_context() {
        let saves = test_world();
        let other = test_world();
        let stage = publishable_stage(saves.path());
        let path = stage.path().to_owned();
        let propagated = stage
            .publish(other.path(), "World", "New World")
            .context("creating world");
        let error = match propagated {
            Ok(_) => panic!("wrong destination must be rejected"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("creating world"));
        let stage = match error.downcast::<FreshWorldPublishError>().unwrap() {
            FreshWorldPublishError::Retryable { stage, .. } => stage,
            FreshWorldPublishError::RecoveryRequired { .. } => {
                panic!("validation failure must allow retry")
            }
        };
        assert!(path.join("level.dat").is_file());
        let published = stage.publish(saves.path(), "World", "New World").unwrap();
        assert!(published.path.join("level.dat").is_file());
        assert!(!path.exists());
    }

    #[test]
    fn recoverable_publication_reports_paths_after_copy_begins() {
        let saves = test_world();
        let stage = publishable_stage(saves.path());
        let staging = stage._directory.path().to_owned();
        fs::write(staging.join(FRESH_CREATION_JOURNAL), b"existing").unwrap();
        match stage.publish_recoverable(saves.path(), "World", "New World") {
            Err(FreshWorldPublishError::RecoveryRequired {
                error,
                staging: retained,
                destination,
            }) => {
                assert!(format!("{error:#}").contains("staging files remain"));
                assert_eq!(retained, staging);
                assert_eq!(
                    destination,
                    saves.path().canonicalize().unwrap().join("World")
                );
                assert!(retained.join("world/level.dat").is_file());
                assert!(!destination.join("level.dat").exists());
            }
            _ => panic!("partially published world must require recovery"),
        }
    }

    #[test]
    fn fresh_world_publication_failure_preserves_staging_and_destination() {
        let saves = test_world();
        let stage = publishable_stage(saves.path());
        let staging = stage._directory.path().to_owned();
        fs::write(staging.join(FRESH_CREATION_JOURNAL), b"existing").unwrap();
        let error = stage
            .publish(saves.path(), "World", "New World")
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("staging files remain"));
        assert_eq!(
            fs::read(staging.join(FRESH_CREATION_JOURNAL)).unwrap(),
            b"existing"
        );
        assert!(staging.join("world/level.dat").is_file());
        assert!(!saves.path().join("World/level.dat").exists());
    }

    #[test]
    fn fresh_world_data_packs_are_sealed_before_publication() {
        let parent = test_world();
        let source = test_world();
        fs::create_dir_all(source.path().join("datapacks/example")).unwrap();
        fs::write(
            source.path().join("datapacks/example/pack.mcmeta"),
            b"original",
        )
        .unwrap();
        let snapshot =
            native_resources::datapack_snapshot::DataPackSnapshot::capture(source.path()).unwrap();
        let mut stage = publishable_stage(parent.path());
        stage.install_data_packs(&snapshot).unwrap();
        fs::write(
            stage.path().join("datapacks/example/pack.mcmeta"),
            b"changed",
        )
        .unwrap();
        assert!(stage.publish(parent.path(), "World", "New World").is_err());
        assert!(!parent.path().join("World").exists());
        let mut stage = publishable_stage(parent.path());
        stage.install_data_packs(&snapshot).unwrap();
        let published = stage.publish(parent.path(), "World", "New World").unwrap();
        assert_eq!(
            fs::read(published.path.join("datapacks/example/pack.mcmeta")).unwrap(),
            b"original"
        );
    }

    #[test]
    fn new_world_copy_never_overwrites_existing_files() {
        let parent = test_world();
        let source = parent.path().join("source");
        fs::write(&source, b"source").unwrap();
        let file = parent.path().join("file");
        fs::write(&file, b"file").unwrap();
        assert!(
            copy_new_verified(&source, &file, parent.path(), hash_file(&source).unwrap()).is_err()
        );
        assert_eq!(fs::read(file).unwrap(), b"file");
        assert_eq!(fs::read(source).unwrap(), b"source");
    }

    fn interrupted_fresh_world(saves: &Path) -> (PathBuf, PathBuf) {
        let stage = publishable_stage(saves);
        let reserved =
            crate::world_creation::reserve_world_folder(saves, "World", "New World").unwrap();
        let staging = stage._directory.path().to_owned();
        write_fresh_creation_journal(&staging, &reserved.name, &stage.manifest).unwrap();
        fs::create_dir(reserved.path.join("data")).unwrap();
        fs::create_dir(reserved.path.join("data/minecraft")).unwrap();
        let relative = Path::new("data/minecraft/world_gen_settings.dat");
        copy_new_verified(
            &stage.root.join(relative),
            &reserved.path.join(relative),
            &staging,
            stage.manifest[relative].unwrap(),
        )
        .unwrap();
        let target = reserved.path.clone();
        drop(reserved);
        let preserved = stage._directory.keep();
        (preserved, target)
    }

    #[test]
    fn fresh_world_recovery_resumes_without_replacing_existing_files() {
        let saves = test_world();
        let (staging, target) = interrupted_fresh_world(saves.path());
        let saved = fs::read(target.join("data/minecraft/world_gen_settings.dat")).unwrap();
        fs::write(staging.join(".re-craft-copy-abandoned"), b"partial").unwrap();
        assert!(!target.join("level.dat").exists());
        let recovered = recover_fresh_world(saves.path(), &staging).unwrap();
        assert_eq!(recovered.path, target);
        assert_eq!(
            fs::read(target.join("data/minecraft/world_gen_settings.dat")).unwrap(),
            saved
        );
        assert!(target.join("level.dat").is_file());
        assert!(WorldSessionGuard::acquire(&target).is_err());
        assert!(staging.exists());
        drop(recovered);
        let recovered_again = recover_fresh_world(saves.path(), &staging).unwrap();
        assert_eq!(recovered_again.path, target);
    }

    #[test]
    fn fresh_world_recovery_rejects_changed_files_and_locks() {
        let saves = test_world();
        let (staging, target) = interrupted_fresh_world(saves.path());
        let lock = WorldSessionGuard::acquire(&target).unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        drop(lock);
        let installed = target.join("data/minecraft/world_gen_settings.dat");
        fs::write(&installed, b"changed").unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"changed");
        assert!(!target.join("level.dat").exists());
        fs::copy(
            staging.join("world/data/minecraft/world_gen_settings.dat"),
            &installed,
        )
        .unwrap();
        fs::write(target.join("unexpected"), b"user file").unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert_eq!(fs::read(target.join("unexpected")).unwrap(), b"user file");
        fs::remove_file(target.join("unexpected")).unwrap();
        fs::write(staging.join("world/level.dat"), b"changed").unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert!(!target.join("level.dat").exists());
    }

    #[test]
    fn fresh_world_recovery_rejects_invalid_journal_paths() {
        let saves = test_world();
        let (staging, target) = interrupted_fresh_world(saves.path());
        let path = staging.join(FRESH_CREATION_JOURNAL);
        let mut journal: FreshCreationJournal =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        journal.target = "../other".into();
        fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert!(!target.join("level.dat").exists());
        journal.target = "World".into();
        journal.entries[0].components = vec![vec![46, 46], vec![101, 118, 105, 108]];
        fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
        assert!(recover_fresh_world(saves.path(), &staging).is_err());
        assert!(!target.join("level.dat").exists());
    }

    #[test]
    fn fresh_world_crash_helper() {
        let Some(saves) = std::env::var_os("RE_CRAFT_FRESH_CRASH_TEST") else {
            return;
        };
        let saves = PathBuf::from(saves);
        let stage = publishable_stage(&saves);
        let reserved =
            crate::world_creation::reserve_world_folder(&saves, "World", "New World").unwrap();
        write_fresh_creation_journal(stage._directory.path(), &reserved.name, &stage.manifest)
            .unwrap();
        fs::create_dir(reserved.path.join("data")).unwrap();
        fs::create_dir(reserved.path.join("data/minecraft")).unwrap();
        let relative = Path::new("data/minecraft/world_gen_settings.dat");
        copy_new_verified(
            &stage.root.join(relative),
            &reserved.path.join(relative),
            stage._directory.path(),
            stage.manifest[relative].unwrap(),
        )
        .unwrap();
        // Terminate without running destructors, like a process interruption.
        std::process::exit(24);
    }

    #[test]
    fn fresh_world_recovery_survives_process_termination() {
        let saves = test_world();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "save::tests::fresh_world_crash_helper"])
            .env("RE_CRAFT_FRESH_CRASH_TEST", saves.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(24));
        let staging = fs::read_dir(saves.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".re-craft-world-")
            })
            .unwrap();
        assert!(!saves.path().join("World/level.dat").exists());
        let recovered = recover_fresh_world(saves.path(), &staging).unwrap();
        assert!(recovered.path.join("level.dat").is_file());
        assert!(WorldSessionGuard::acquire(&recovered.path).is_err());
    }

    #[test]
    fn coordinated_external_chunks_create_replace_and_detect_stale_sources() {
        let world = test_world();
        let (terrain_path, terrain, _) = fixture(world.path());
        let dir = world.path().join("dimensions/minecraft/overworld/entities");
        let region = dir.join("r.0.0.mca");
        let external = dir.join("c.0.0.mcc");
        let dimension = DimensionId::parse("minecraft:overworld").unwrap();
        let position = crate::world::ChunkPos { x: 0, z: 0 };
        let source = large_entity_chunk();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(dimension.clone(), position, None, &source, 123, |_, _| {
            Ok(())
        })
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(fs::read(&terrain_path).unwrap(), terrain);
        let first_region = fs::read(&region).unwrap();
        let first_external = fs::read(&external).unwrap();
        assert!(first_external.len() > 255 * SECTOR_SIZE as usize - 5);
        assert_eq!(
            &first_region[2 * SECTOR_SIZE as usize..2 * SECTOR_SIZE as usize + 5],
            &[0, 0, 0, 1, 0x82]
        );
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            nbt::write(&source).unwrap()
        );
        let mut replacement = source.clone();
        let Tag::Compound(fields) = &mut replacement.value else {
            unreachable!()
        };
        let Tag::List { values, .. } = &mut fields
            .iter_mut()
            .find(|(name, _)| name.matches("Entities"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        let Tag::Compound(entity) = &mut values[0] else {
            unreachable!()
        };
        let Tag::ByteArray(bytes) = &mut entity
            .iter_mut()
            .find(|(name, _)| name.matches("payload"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        bytes[0] ^= 1;
        let make_plan = || {
            let mut plan = WorldSavePlan::new();
            plan.add_entity_chunk(
                dimension.clone(),
                position,
                Some(&source),
                &replacement,
                124,
                |_, _| Ok(()),
            )
            .unwrap();
            plan
        };
        let mut changed_source = source.clone();
        let Tag::Compound(root) = &mut changed_source.value else {
            unreachable!()
        };
        root.push(("outside".into(), Tag::Int(9)));
        let outside = compressed(&changed_source);
        fs::write(&external, &outside).unwrap();
        assert!(guard.write_plan(make_plan(), |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region).unwrap(), first_region);
        assert_eq!(fs::read(&external).unwrap(), outside);
        fs::write(&external, &first_external).unwrap();
        let result = guard.write_plan(make_plan(), |_, _| Ok(())).unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/c.0.0.mcc")).unwrap(),
            first_external
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            first_region
        );
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            nbt::write(&replacement).unwrap()
        );
        let previous_external = fs::read(&external).unwrap();
        let small = entity_chunk(
            0,
            vec![Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:item".into())),
                ("UUID".into(), Tag::IntArray(vec![1, 2, 3, 4])),
            ])],
        );
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            dimension.clone(),
            position,
            Some(&replacement),
            &small,
            125,
            |_, _| Ok(()),
        )
        .unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/c.0.0.mcc")).unwrap(),
            previous_external
        );
        assert!(fs::metadata(&external).unwrap().len() < SECTOR_SIZE);
        let region_bytes = fs::read(&region).unwrap();
        assert_eq!(
            &region_bytes[2 * SECTOR_SIZE as usize..2 * SECTOR_SIZE as usize + 5],
            &[0, 0, 0, 1, 0x82]
        );
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            nbt::write(&small).unwrap()
        );
        let previous_region = fs::read(&region).unwrap();
        let previous_external = fs::read(&external).unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            dimension.clone(),
            position,
            Some(&small),
            &entity_chunk(0, vec![]),
            126,
            |_, _| Ok(()),
        )
        .unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert!(!external.exists());
        assert!(
            RegionReader::open(&region)
                .unwrap()
                .read_chunk(0, 0)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            previous_region
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/c.0.0.mcc")).unwrap(),
            previous_external
        );
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(dimension, position, None, &source, 127, |_, _| Ok(()))
            .unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            nbt::write(&source).unwrap()
        );
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn unreferenced_external_file_is_never_overwritten() {
        let world = test_world();
        fixture(world.path());
        let dir = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir(&dir).unwrap();
        let external = dir.join("c.0.0.mcc");
        fs::write(&external, b"unrelated external data").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            DimensionId::parse("overworld").unwrap(),
            crate::world::ChunkPos { x: 0, z: 0 },
            None,
            &large_entity_chunk(),
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(external).unwrap(), b"unrelated external data");
        assert!(!dir.join("r.0.0.mca").exists());
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn one_region_can_stage_external_and_inline_chunks_together() {
        let world = test_world();
        fixture(world.path());
        let large = large_entity_chunk();
        let small = entity_chunk(
            1,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            dimension.clone(),
            crate::world::ChunkPos { x: 0, z: 0 },
            None,
            &large,
            123,
            |_, _| Ok(()),
        )
        .unwrap();
        plan.add_entity_chunk(
            dimension,
            crate::world::ChunkPos { x: 1, z: 0 },
            None,
            &small,
            124,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        let region = directory.join("r.0.0.mca");
        assert!(directory.join("c.0.0.mcc").is_file());
        assert!(!directory.join("c.1.0.mcc").exists());
        let mut reader = RegionReader::open(&region).unwrap();
        assert_eq!(
            nbt::write(&reader.read_chunk(0, 0).unwrap().unwrap()).unwrap(),
            nbt::write(&large).unwrap()
        );
        assert_eq!(
            nbt::write(&reader.read_chunk(1, 0).unwrap().unwrap()).unwrap(),
            nbt::write(&small).unwrap()
        );
        let bytes = fs::read(region).unwrap();
        assert_eq!(
            &bytes[SECTOR_SIZE as usize..SECTOR_SIZE as usize + 8],
            &[0, 0, 0, 123, 0, 0, 0, 124]
        );
    }

    #[test]
    fn lossless_rewrite_moves_oversized_chunk_to_external_and_replaces_it_safely() {
        let world = test_world();
        let (region, _, _) = fixture(world.path());
        let mut source = chunk(0, "large");
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("payload".into(), Tag::ByteArray(Vec::new())));
        let target_size = 255 * SECTOR_SIZE as usize - 5;
        let filler = target_size - nbt::write(&source).unwrap().len();
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.last_mut().unwrap().1 = Tag::ByteArray(incompressible_bytes(filler));
        let encoded = nbt::write(&source).unwrap();
        assert_eq!(encoded.len(), target_size);
        assert!(compressed(&source).len() + 5 > 255 * SECTOR_SIZE as usize);
        let mut original = vec![0u8; 257 * SECTOR_SIZE as usize];
        original[..4].copy_from_slice(&((2u32 << 8) | 255).to_be_bytes());
        original[SECTOR_SIZE as usize..SECTOR_SIZE as usize + 4]
            .copy_from_slice(&12345u32.to_be_bytes());
        let start = 2 * SECTOR_SIZE as usize;
        original[start..start + 4].copy_from_slice(&((encoded.len() as u32 + 1).to_be_bytes()));
        original[start + 4] = 3;
        original[start + 5..start + 5 + encoded.len()].copy_from_slice(&encoded);
        fs::write(&region, &original).unwrap();
        let external = region.parent().unwrap().join("c.0.0.mcc");
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("r.0.0.mca")).unwrap(),
            original
        );
        let after = fs::read(&region).unwrap();
        assert_eq!(
            u32::from_be_bytes(after[..4].try_into().unwrap()),
            (2 << 8) | 1
        );
        assert_eq!(&after[start..start + 5], &[0, 0, 0, 1, 0x82]);
        assert_eq!(
            &after[SECTOR_SIZE as usize..SECTOR_SIZE as usize + 4],
            &12345u32.to_be_bytes()
        );
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            encoded
        );
        let first_external = fs::read(&external).unwrap();
        let again = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap();
        assert_eq!(
            fs::read(again.backup_directory.join("c.0.0.mcc")).unwrap(),
            first_external
        );
        assert_eq!(
            nbt::write(
                &RegionReader::open(&region)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            encoded
        );
    }

    #[test]
    fn coordinated_save_moves_entity_between_existing_and_absent_chunks() {
        let world = test_world();
        let (block_path, mut block_bytes, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut block_bytes, 0, 2, &terrain, 10);
        fs::write(&block_path, &block_bytes).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let entity = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:item".into())),
            ("UUID".into(), Tag::IntArray(vec![1, 2, 3, 4])),
            ("unrecognized".into(), Tag::Int(7)),
        ]);
        let source = entity_chunk(0, vec![entity.clone()]);
        let untouched = entity_chunk(
            2,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let mut original = vec![0; 4 * SECTOR_SIZE as usize];
        store_record(&mut original, 0, 2, &source, 11);
        store_record(&mut original, 2, 3, &untouched, 12);
        fs::write(&path, &original).unwrap();
        let destination = entity_chunk(1, vec![entity]);
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            100,
        )
        .unwrap();
        plan.add_entity_chunk(
            dimension.clone(),
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &entity_chunk(0, vec![]),
            101,
            |_, _| Ok(()),
        )
        .unwrap();
        plan.add_entity_chunk(
            dimension.clone(),
            ChunkPos { x: 1, z: 0 },
            None,
            &destination,
            102,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(
            result.entity_region_paths,
            vec![path.canonicalize().unwrap()]
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-1/r.0.0.mca")).unwrap(),
            original
        );
        let mut reader = RegionReader::open_for_region(&path, 0, 0).unwrap();
        assert!(reader.read_chunk(0, 0).unwrap().is_none());
        assert_eq!(reader.read_chunk(1, 0).unwrap().unwrap(), destination);
        assert_eq!(reader.read_chunk(2, 0).unwrap().unwrap(), untouched);
        let saved = fs::read(&path).unwrap();
        assert_eq!(
            u32::from_be_bytes(saved[4096..4100].try_into().unwrap()),
            101
        );
        assert_eq!(
            u32::from_be_bytes(saved[4100..4104].try_into().unwrap()),
            102
        );
        assert_ne!(fs::read(&block_path).unwrap(), block_bytes);
    }

    fn poi_document() -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("future_root".into(), Tag::Int(1)),
                (
                    "Sections".into(),
                    Tag::Compound(vec![(
                        "0".into(),
                        Tag::Compound(vec![
                            ("Valid".into(), Tag::Byte(1)),
                            ("future_section".into(), Tag::Int(2)),
                            (
                                "Records".into(),
                                Tag::List {
                                    element_type: TagType::Compound,
                                    values: vec![Tag::Compound(vec![
                                        ("pos".into(), Tag::IntArray(vec![0, 0, 0])),
                                        ("type".into(), Tag::String("minecraft:farmer".into())),
                                        ("free_tickets".into(), Tag::Int(1)),
                                        ("future_record".into(), Tag::Int(3)),
                                    ])],
                                },
                            ),
                        ]),
                    )]),
                ),
            ]),
        }
    }

    fn poi_records_mut(document: &mut NamedTag) -> &mut Vec<Tag> {
        let Tag::Compound(root) = &mut document.value else {
            panic!()
        };
        let Tag::Compound(sections) = &mut root
            .iter_mut()
            .find(|(name, _)| name.matches("Sections"))
            .unwrap()
            .1
        else {
            panic!()
        };
        let Tag::Compound(section) = &mut sections[0].1 else {
            panic!()
        };
        let Tag::List { values, .. } = &mut section
            .iter_mut()
            .find(|(name, _)| name.matches("Records"))
            .unwrap()
            .1
        else {
            panic!()
        };
        values
    }

    #[test]
    fn coordinated_poi_creation_saves_with_terrain_and_backups() {
        let world = test_world();
        let (terrain_path, mut terrain_bytes, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut terrain_bytes, 0, 2, &terrain, 1);
        fs::write(&terrain_path, &terrain_bytes).unwrap();
        let mut plan = WorldSavePlan::new();
        let dimension = DimensionId::parse("overworld").unwrap();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            2,
        )
        .unwrap();
        let poi = poi_document();
        plan.add_poi_chunk(dimension, ChunkPos { x: 0, z: 0 }, None, &poi, 3, |_, _| {
            Ok(())
        })
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let path = world
            .path()
            .join("dimensions/minecraft/overworld/poi/r.0.0.mca");
        assert_eq!(result.poi_region_paths, vec![path.canonicalize().unwrap()]);
        assert_eq!(
            RegionReader::open(&path).unwrap().read_chunk(0, 0).unwrap(),
            Some(poi)
        );
        assert_ne!(fs::read(&terrain_path).unwrap(), terrain_bytes);
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            terrain_bytes
        );
        let manifest =
            fs::read_to_string(result.backup_directory.join("transaction.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&manifest).unwrap()["version"],
            4
        );
    }

    #[test]
    fn poi_preservation_and_stale_sources_stop_coordinated_writes() {
        let world = test_world();
        let (terrain_path, mut terrain_bytes, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut terrain_bytes, 0, 2, &terrain, 1);
        fs::write(&terrain_path, &terrain_bytes).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/poi");
        fs::create_dir(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let source = poi_document();
        let mut poi_bytes = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut poi_bytes, 0, 2, &source, 1);
        fs::write(&path, &poi_bytes).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut deleted = source.clone();
        poi_records_mut(&mut deleted).clear();
        let mut plan = WorldSavePlan::new();
        assert!(
            plan.add_poi_chunk(
                dimension.clone(),
                ChunkPos { x: 0, z: 0 },
                Some(&source),
                &deleted,
                2,
                |_, _| Ok(())
            )
            .is_err()
        );
        let mut edited = source.clone();
        poi_records_mut(&mut edited).push(Tag::Compound(vec![
            ("pos".into(), Tag::IntArray(vec![1, 0, 0])),
            ("type".into(), Tag::String("minecraft:meeting".into())),
            ("free_tickets".into(), Tag::Int(32)),
        ]));
        plan.add_poi_chunk(
            dimension.clone(),
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &edited,
            2,
            |_, _| Ok(()),
        )
        .unwrap();
        plan.add_chunk(
            dimension,
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            2,
        )
        .unwrap();
        let mut outside = source.clone();
        let Tag::Compound(root) = &mut outside.value else {
            panic!()
        };
        root[1].1 = Tag::Int(99);
        store_record(&mut poi_bytes, 0, 2, &outside, 1);
        fs::write(&path, &poi_bytes).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&terrain_path).unwrap(), terrain_bytes);
        assert_eq!(fs::read(&path).unwrap(), poi_bytes);
    }

    #[test]
    fn existing_poi_region_is_backed_up_and_preserves_unknown_fields() {
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/poi");
        fs::create_dir(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let source = poi_document();
        let mut bytes = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut bytes, 0, 2, &source, 1);
        fs::write(&path, &bytes).unwrap();
        let mut edited = source.clone();
        poi_records_mut(&mut edited).push(Tag::Compound(vec![
            ("pos".into(), Tag::IntArray(vec![1, 0, 0])),
            ("type".into(), Tag::String("minecraft:meeting".into())),
            ("free_tickets".into(), Tag::Int(32)),
        ]));
        let mut plan = WorldSavePlan::new();
        plan.add_poi_chunk(
            DimensionId::parse("overworld").unwrap(),
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &edited,
            2,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            bytes
        );
        assert_eq!(
            RegionReader::open(&path).unwrap().read_chunk(0, 0).unwrap(),
            Some(edited)
        );
    }

    #[test]
    fn stale_or_invalid_entity_chunks_never_replace_world_files() {
        let world = test_world();
        let (block_path, mut original_blocks, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut original_blocks, 0, 2, &terrain, 10);
        fs::write(&block_path, &original_blocks).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let entity = Tag::Compound(vec![("id".into(), Tag::String("minecraft:pig".into()))]);
        let source = entity_chunk(0, vec![entity.clone()]);
        let mut original = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut original, 0, 2, &source, 11);
        fs::write(&path, &original).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            100,
        )
        .unwrap();
        assert!(
            plan.add_entity_chunk(
                dimension.clone(),
                ChunkPos { x: 1, z: 0 },
                None,
                &source,
                1,
                |_, _| Ok(())
            )
            .is_err()
        );
        let mut ambiguous = source.clone();
        let Tag::Compound(fields) = &mut ambiguous.value else {
            unreachable!()
        };
        fields.push(("Position".into(), Tag::IntArray(vec![0, 0])));
        assert!(
            plan.add_entity_chunk(
                dimension.clone(),
                ChunkPos { x: 0, z: 0 },
                Some(&source),
                &ambiguous,
                1,
                |_, _| Ok(())
            )
            .is_err()
        );
        let mut duplicate_unknown = source.clone();
        let Tag::Compound(fields) = &mut duplicate_unknown.value else {
            unreachable!()
        };
        fields.push(("future".into(), Tag::Int(1)));
        fields.push(("future".into(), Tag::Int(2)));
        assert!(
            plan.add_entity_chunk(
                dimension.clone(),
                ChunkPos { x: 0, z: 0 },
                Some(&duplicate_unknown),
                &duplicate_unknown,
                1,
                |_, _| Ok(())
            )
            .is_err()
        );
        plan.add_entity_chunk(
            dimension,
            ChunkPos { x: 0, z: 0 },
            None,
            &entity_chunk(0, vec![]),
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&block_path).unwrap(), original_blocks);
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn missing_empty_region_is_checked_without_creating_it() {
        let world = test_world();
        let (block_path, original_blocks, _) = fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&directory).unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            DimensionId::parse("overworld").unwrap(),
            ChunkPos { x: 32, z: 0 },
            None,
            &entity_chunk(32, vec![]),
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert!(!directory.join("r.1.0.mca").exists());
        assert_eq!(fs::read(block_path).unwrap(), original_blocks);
        assert!(!world.path().join(".minecraft-native-pending").exists());
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(result.backup_directory.join("transaction.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["absent_dependencies"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn new_empty_entity_chunk_with_extra_data_is_not_discarded() {
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        assert!(!directory.exists());
        let mut document = entity_chunk(32, vec![]);
        let Tag::Compound(fields) = &mut document.value else {
            unreachable!()
        };
        fields.push(("future".into(), Tag::String("kept".into())));
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            DimensionId::parse("overworld").unwrap(),
            ChunkPos { x: 32, z: 0 },
            None,
            &document,
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let saved = RegionReader::open_for_region(&directory.join("r.1.0.mca"), 1, 0)
            .unwrap()
            .read_chunk(32, 0)
            .unwrap()
            .unwrap();
        assert_eq!(saved, document);
    }

    #[test]
    fn missing_entity_directory_is_an_absent_dependency_when_unchanged() {
        let world = test_world();
        let (block_path, mut original_blocks, _) = fixture(world.path());
        let terrain = editable_chunk(0);
        store_record(&mut original_blocks, 0, 2, &terrain, 10);
        fs::write(&block_path, &original_blocks).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &terrain,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            100,
        )
        .unwrap();
        for x in [0, 32, 64] {
            plan.add_entity_chunk(
                dimension.clone(),
                ChunkPos { x, z: 0 },
                None,
                &entity_chunk(x, vec![]),
                1,
                |_, _| Ok(()),
            )
            .unwrap();
        }
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert!(!directory.exists());
        assert_ne!(fs::read(&block_path).unwrap(), original_blocks);
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(result.backup_directory.join("transaction.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["version"], 3);
        assert_eq!(manifest["absent_directories"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn missing_entity_directory_rejects_expected_existing_source() {
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        let source = entity_chunk(0, vec![]);
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            DimensionId::parse("overworld").unwrap(),
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &source,
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert!(!directory.exists());
    }

    #[test]
    fn failed_staging_preserves_files_and_may_leave_an_empty_entity_directory() {
        let world = test_world();
        let (block_path, mut bytes, _) = fixture(world.path());
        let expected = editable_chunk(0);
        let mut current = expected.clone();
        let Tag::Compound(fields) = &mut current.value else {
            unreachable!()
        };
        fields.push(("external_change".into(), Tag::Int(1)));
        store_record(&mut bytes, 0, 2, &current, 10);
        fs::write(&block_path, &bytes).unwrap();
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &expected,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            100,
        )
        .unwrap();
        plan.add_entity_chunk(
            dimension,
            ChunkPos { x: 0, z: 0 },
            None,
            &entity_chunk(
                0,
                vec![Tag::Compound(vec![(
                    "id".into(),
                    Tag::String("minecraft:pig".into()),
                )])],
            ),
            1,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&block_path).unwrap(), bytes);
        assert!(directory.is_dir());
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn empty_entity_chunk_keeps_unknown_root_fields() {
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let mut source = entity_chunk(
            0,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("future".into(), Tag::Float(f32::NAN)));
        let mut replacement = source.clone();
        let Tag::Compound(fields) = &mut replacement.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(name, _)| name.matches("Entities"))
            .unwrap()
            .1 = Tag::List {
            element_type: TagType::Compound,
            values: vec![],
        };
        let mut bytes = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut bytes, 0, 2, &source, 1);
        fs::write(&path, bytes).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        assert!(
            plan.add_entity_chunk(
                dimension.clone(),
                ChunkPos { x: 0, z: 0 },
                Some(&source),
                &entity_chunk(0, vec![]),
                2,
                |_, _| Ok(())
            )
            .is_err()
        );
        plan.add_entity_chunk(
            dimension,
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &replacement,
            2,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let saved = RegionReader::open_for_region(&path, 0, 0)
            .unwrap()
            .read_chunk(0, 0)
            .unwrap()
            .unwrap();
        assert_eq!(
            nbt::write(&saved).unwrap(),
            nbt::write(&replacement).unwrap()
        );
    }

    #[test]
    fn clearing_entity_chunk_refuses_to_remove_an_external_file() {
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let external = directory.join("c.0.0.mcc");
        let source = entity_chunk(
            0,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let mut bytes = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut bytes, 0, 2, &source, 1);
        fs::write(&path, &bytes).unwrap();
        fs::write(&external, b"unrelated external data").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_entity_chunk(
            DimensionId::parse("overworld").unwrap(),
            ChunkPos { x: 0, z: 0 },
            Some(&source),
            &entity_chunk(0, vec![]),
            2,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(&external).unwrap(), b"unrelated external data");
    }

    fn block_draft(
        original: &NamedTag,
        position: ChunkPos,
        expected: &str,
        replacement: &str,
    ) -> crate::edit::ChunkDraft {
        let change = BlockChange {
            x: position.x * 16,
            y: 0,
            z: position.z * 16,
            expected: block_state(expected),
            replacement: block_state(replacement),
        };
        let mut draft = draft_chunk_blocks(original, position, &[change]).unwrap();
        draft
            .rebuild_heightmaps(
                HeightBounds {
                    min_y: 0,
                    max_y: 16,
                },
                |state| match state.name.to_string_lossy().as_ref() {
                    "minecraft:air" => Ok(BlockHeightFlags {
                        is_air: true,
                        blocks_motion: false,
                        blocks_motion_no_leaves: false,
                        has_fluid: false,
                    }),
                    "minecraft:stone" | "minecraft:dirt" => Ok(BlockHeightFlags {
                        is_air: false,
                        blocks_motion: true,
                        blocks_motion_no_leaves: true,
                        has_fluid: false,
                    }),
                    name => anyhow::bail!("unexpected block state {name}"),
                },
            )
            .unwrap();
        draft
    }

    #[test]
    fn existing_block_changes_can_be_checked_before_any_write() {
        let overworld = DimensionId::parse("overworld").unwrap();
        let nether = DimensionId::parse("the_nether").unwrap();
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            overworld.clone(),
            block_draft(
                &editable_chunk(0),
                first,
                "minecraft:stone",
                "minecraft:dirt",
            ),
            1,
        )
        .unwrap();
        plan.add_chunk(
            nether.clone(),
            block_draft(
                &editable_chunk(1),
                second,
                "minecraft:stone",
                "minecraft:dirt",
            ),
            1,
        )
        .unwrap();
        let mut seen = Vec::new();
        plan.visit_existing_block_changes(|dimension, change| {
            seen.push((dimension.clone(), change.x, change.y, change.z));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, vec![(overworld.clone(), 0, 0, 0), (nether, 16, 0, 0)]);
        assert!(
            plan.visit_existing_block_changes(|_, _| anyhow::bail!("rejected edit"))
                .is_err()
        );
        let third = ChunkPos { x: 3, z: 0 };
        plan.add_generated_chunk(overworld, third, &editable_chunk(3), None, None, 1)
            .unwrap();
        let mut visited = false;
        assert!(
            plan.visit_existing_block_changes(|_, _| {
                visited = true;
                Ok(())
            })
            .is_err()
        );
        assert!(!visited);
    }

    fn fixture(root: &Path) -> (PathBuf, Vec<u8>, Vec<u8>) {
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
            )]),
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&level).unwrap()).unwrap();
        fs::write(root.join("level.dat"), gzip.finish().unwrap()).unwrap();
        let directory = root.join("dimensions/minecraft/overworld/region");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("r.0.0.mca");
        let mut region = vec![0u8; 5 * SECTOR_SIZE as usize];
        for index in 0..3usize {
            region[index * 4..index * 4 + 4]
                .copy_from_slice(&((((index + 2) as u32) << 8) | 1).to_be_bytes());
            region[4096 + index * 4..4096 + index * 4 + 4]
                .copy_from_slice(&(1000 + index as u32).to_be_bytes());
        }
        for x in 0..2usize {
            let bytes = compressed(&chunk(x as i32, if x == 0 { "target" } else { "neighbor" }));
            let start = (x + 2) * SECTOR_SIZE as usize;
            region[start..start + 4].copy_from_slice(&((bytes.len() + 1) as u32).to_be_bytes());
            region[start + 4] = 2;
            region[start + 5..start + 5 + bytes.len()].copy_from_slice(&bytes);
        }
        let start = 4 * SECTOR_SIZE as usize;
        region[start..start + 4].copy_from_slice(&1u32.to_be_bytes());
        region[start + 4] = 0x82;
        let outside = compressed(&chunk(2, "external"));
        fs::write(directory.join("c.2.0.mcc"), &outside).unwrap();
        fs::write(&path, &region).unwrap();
        (path, region, outside)
    }

    #[test]
    fn named_chest_loot_requires_complete_sequence_and_world_seed_transaction() {
        use crate::{
            chest_loot::VerifiedChestLoot, edit::BlockEntityChange,
            random_sequences::RandomSequences,
        };
        use native_core::random::XoroshiroRandom;
        use native_resources::{chest_loot::ChestLootTable, packs::ResourceId};
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let position = ChunkPos { x: 0, z: 0 };
        let mut source = draft_chunk_blocks(
            &editable_chunk(0),
            position,
            &(0..2)
                .map(|x| BlockChange {
                    x,
                    y: 0,
                    z: 0,
                    expected: block_state("minecraft:stone"),
                    replacement: block_state("minecraft:chest"),
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
        .document()
        .clone();
        let list = |values| Tag::List {
            element_type: TagType::Compound,
            values,
        };
        let chest = |x| {
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:chest".into())),
                ("x".into(), Tag::Int(x)),
                ("y".into(), Tag::Int(0)),
                ("z".into(), Tag::Int(0)),
                ("LootTable".into(), Tag::String("example:treasure".into())),
            ])
        };
        let chests = [chest(0), chest(1)];
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("block_entities".into(), list(chests.to_vec())));
        store_record(&mut region, 0, 2, &source, 10);
        fs::write(&region_path, &region).unwrap();
        let changes: Vec<_> = chests
            .iter()
            .map(|chest| {
                let mut replacement = chest.clone();
                let Tag::Compound(fields) = &mut replacement else {
                    unreachable!()
                };
                fields.retain(|(key, _)| !key.matches("LootTable"));
                fields.push(("Items".into(), list(vec![])));
                BlockEntityChange {
                    expected: chest.clone(),
                    replacement,
                }
            })
            .collect();
        let id = ResourceId::parse("example:treasure").unwrap();
        let table = ChestLootTable::decode(&serde_json::json!({
            "type": "minecraft:chest", "random_sequence": "example:treasure",
            "pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:diamond"}]}]
        })).unwrap();
        let mut sequences = RandomSequences::read(None).unwrap();
        let seed = 42;
        let first = VerifiedChestLoot::replay_named(
            &chests[0],
            &id,
            &table,
            seed,
            sequences.get("example:treasure", seed).unwrap().state(),
            |_| Ok(64),
        )
        .unwrap();
        let first_end = first.sequence.as_ref().unwrap().after;
        let second =
            VerifiedChestLoot::replay_named(&chests[1], &id, &table, seed, first_end, |_| Ok(64))
                .unwrap();
        let end = second.sequence.as_ref().unwrap().after;
        sequences
            .set(
                "example:treasure",
                &XoroshiroRandom::from_state(end.0, end.1),
            )
            .unwrap();
        let make_draft = |proofs: &[VerifiedChestLoot]| {
            let mut draft = draft_chunk_blocks(&source, position, &[]).unwrap();
            draft
                .stage_checked_chest_inventories_with_loot(&changes, proofs)
                .unwrap();
            draft
        };
        let proofs = [second.clone(), first.clone()];
        let uuid = [0, 0, 0, 1];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        };
        let mut updated = player.clone();
        let Tag::Compound(fields) = &mut updated.value else {
            unreachable!()
        };
        fields.push((
            "Inventory".into(),
            list(vec![Tag::Compound(vec![
                ("Slot".into(), Tag::Byte(0)),
                ("id".into(), Tag::String("minecraft:diamond".into())),
                ("count".into(), Tag::Int(2)),
            ])]),
        ));
        let player_dir = world.path().join("players/data");
        fs::create_dir_all(&player_dir).unwrap();
        let player_path = player_dir.join(player_data_filename(uuid));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&player).unwrap()).unwrap();
        let player_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &player_bytes).unwrap();
        let data_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&data_dir).unwrap();
        let seed_doc = |seed| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(seed))]),
                ),
            ]),
        };
        let seed_path = data_dir.join("world_gen_settings.dat");
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let plan = |with_sequences: bool, proofs: &[VerifiedChestLoot]| {
            let mut plan = WorldSavePlan::new();
            plan.add_chunk(dimension.clone(), make_draft(proofs), 20)
                .unwrap();
            plan.add_player_data(uuid, &player, &updated, |_, _| Ok(()))
                .unwrap();
            if with_sequences {
                plan.add_random_sequences(&sequences).unwrap();
            }
            plan
        };
        assert!(
            guard
                .write_plan(plan(false, &proofs), |_, _| Ok(()))
                .is_err()
        );
        let mut wrong_sequences = sequences.clone();
        wrong_sequences
            .set("example:treasure", &XoroshiroRandom::from_state(1, 2))
            .unwrap();
        let mut wrong_final = WorldSavePlan::new();
        wrong_final
            .add_chunk(dimension.clone(), make_draft(&proofs), 20)
            .unwrap();
        wrong_final
            .add_player_data(uuid, &player, &updated, |_, _| Ok(()))
            .unwrap();
        wrong_final.add_random_sequences(&wrong_sequences).unwrap();
        assert!(guard.write_plan(wrong_final, |_, _| Ok(())).is_err());
        let broken = VerifiedChestLoot::replay_named(
            &chests[1],
            &id,
            &table,
            seed,
            sequences.get("example:treasure", seed).unwrap().state(),
            |_| Ok(64),
        )
        .unwrap();
        assert!(
            guard
                .write_plan(plan(true, &[first.clone(), broken]), |_, _| Ok(()))
                .is_err()
        );
        fs::write(&seed_path, nbt::write(&seed_doc(seed + 1)).unwrap()).unwrap();
        assert!(
            guard
                .write_plan(plan(true, &proofs), |_, _| Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), region);
        assert_eq!(fs::read(&player_path).unwrap(), player_bytes);
        assert!(!data_dir.join("random_sequences.dat").exists());
        fs::write(&seed_path, nbt::write(&seed_doc(seed)).unwrap()).unwrap();
        let result = guard
            .write_plan(plan(true, &proofs), |_, _| Ok(()))
            .unwrap();
        assert_eq!(
            result.random_sequences_path,
            Some(
                data_dir
                    .join("random_sequences.dat")
                    .canonicalize()
                    .unwrap()
            )
        );
        assert!(
            result
                .backup_directory
                .join("world-data/world_gen_settings.dat")
                .exists()
        );
        let saved_sequences =
            nbt::read_gzip(File::open(data_dir.join("random_sequences.dat")).unwrap()).unwrap();
        assert_eq!(
            RandomSequences::read(Some(saved_sequences))
                .unwrap()
                .get("example:treasure", seed)
                .unwrap()
                .state(),
            end
        );
        assert_ne!(fs::read(&region_path).unwrap(), region);
        assert_ne!(fs::read(&player_path).unwrap(), player_bytes);
    }

    #[test]
    fn fixed_loot_replay_gates_atomic_chest_and_player_save() {
        use crate::{chest_loot::VerifiedFixedChestLoot, edit::BlockEntityChange};
        use native_resources::{chest_loot::ChestLootTable, packs::ResourceId};
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let position = ChunkPos { x: 0, z: 0 };
        let mut source = draft_chunk_blocks(
            &editable_chunk(0),
            position,
            &[BlockChange {
                x: 0,
                y: 0,
                z: 0,
                expected: block_state("minecraft:stone"),
                replacement: block_state("minecraft:chest"),
            }],
        )
        .unwrap()
        .document()
        .clone();
        let list = |values| Tag::List {
            element_type: TagType::Compound,
            values,
        };
        let chest = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:chest".into())),
            ("x".into(), Tag::Int(0)),
            ("y".into(), Tag::Int(0)),
            ("z".into(), Tag::Int(0)),
            ("LootTable".into(), Tag::String("example:treasure".into())),
            ("LootTableSeed".into(), Tag::Long(42)),
            ("future".into(), Tag::Int(17)),
        ]);
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("block_entities".into(), list(vec![chest.clone()])));
        store_record(&mut region, 0, 2, &source, 10);
        fs::write(&region_path, &region).unwrap();
        let mut replacement = chest.clone();
        let Tag::Compound(fields) = &mut replacement else {
            unreachable!()
        };
        fields.retain(|(key, _)| !key.matches("LootTable") && !key.matches("LootTableSeed"));
        fields.push(("Items".into(), list(vec![])));
        let change = BlockEntityChange {
            expected: chest.clone(),
            replacement,
        };
        let id = ResourceId::parse("example:treasure").unwrap();
        let table = ChestLootTable::decode(&serde_json::json!({
            "type": "minecraft:chest", "pools": [{"rolls": 1, "entries": [
                {"type": "minecraft:item", "name": "minecraft:diamond"}
            ]}]
        }))
        .unwrap();
        assert!(
            VerifiedFixedChestLoot::replay(
                &chest,
                &ResourceId::parse("example:other").unwrap(),
                &table,
                |_| Ok(64)
            )
            .is_err()
        );
        let proof = VerifiedFixedChestLoot::replay(&chest, &id, &table, |_| Ok(64)).unwrap();
        let mut zero_seed = chest.clone();
        let Tag::Compound(fields) = &mut zero_seed else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("LootTableSeed"))
            .unwrap()
            .1 = Tag::Long(0);
        assert!(VerifiedFixedChestLoot::replay(&zero_seed, &id, &table, |_| Ok(64)).is_err());
        let mut unproven = draft_chunk_blocks(&source, position, &[]).unwrap();
        assert!(
            unproven
                .stage_checked_chest_inventories(std::slice::from_ref(&change))
                .is_err()
        );
        let mut altered = change.clone();
        let Tag::Compound(fields) = &mut altered.replacement else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("future"))
            .unwrap()
            .1 = Tag::Int(18);
        assert!(
            unproven
                .stage_checked_chest_inventories_with_loot(&[altered], std::slice::from_ref(&proof))
                .is_err()
        );
        let make_draft = || {
            let mut draft = draft_chunk_blocks(&source, position, &[]).unwrap();
            draft
                .stage_checked_chest_inventories_with_loot(
                    std::slice::from_ref(&change),
                    std::slice::from_ref(&proof),
                )
                .unwrap();
            draft
        };
        let uuid = [0, 0, 0, 1];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ]),
        };
        let stack = |count| {
            Tag::Compound(vec![
                ("Slot".into(), Tag::Byte(0)),
                ("id".into(), Tag::String("minecraft:diamond".into())),
                ("count".into(), Tag::Int(count)),
            ])
        };
        let updated = |count| {
            let mut result = player.clone();
            let Tag::Compound(fields) = &mut result.value else {
                unreachable!()
            };
            fields.push(("Inventory".into(), list(vec![stack(count)])));
            result
        };
        let player_dir = world.path().join("players/data");
        fs::create_dir_all(&player_dir).unwrap();
        let player_path = player_dir.join(player_data_filename(uuid));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&player).unwrap()).unwrap();
        let player_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &player_bytes).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let mut wrong = WorldSavePlan::new();
        wrong
            .add_chunk(dimension.clone(), make_draft(), 20)
            .unwrap();
        wrong
            .add_player_data(uuid, &player, &updated(2), |_, _| Ok(()))
            .unwrap();
        assert!(guard.write_plan(wrong, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path).unwrap(), region);
        assert_eq!(fs::read(&player_path).unwrap(), player_bytes);
        let mut valid = WorldSavePlan::new();
        valid.add_chunk(dimension, make_draft(), 20).unwrap();
        valid
            .add_player_data(uuid, &player, &updated(1), |_, _| Ok(()))
            .unwrap();
        guard.write_plan(valid, |_, _| Ok(())).unwrap();
        assert_ne!(fs::read(&region_path).unwrap(), region);
        assert_ne!(fs::read(&player_path).unwrap(), player_bytes);
    }

    #[test]
    fn new_player_chest_transfer_requires_conservation_and_commits_atomically() {
        use crate::edit::BlockEntityChange;
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let (_, level) = anvil::read_level_document(world.path()).unwrap();
        let level_before = fs::read(world.path().join("level.dat")).unwrap();
        let position = ChunkPos { x: 0, z: 0 };
        let mut source = draft_chunk_blocks(
            &editable_chunk(0),
            position,
            &[BlockChange {
                x: 0,
                y: 0,
                z: 0,
                expected: block_state("minecraft:stone"),
                replacement: block_state("minecraft:chest"),
            }],
        )
        .unwrap()
        .document()
        .clone();
        let stack = |slot, count| {
            Tag::Compound(vec![
                ("Slot".into(), Tag::Byte(slot)),
                ("id".into(), Tag::String("minecraft:diamond".into())),
                ("count".into(), Tag::Int(count)),
            ])
        };
        let items = |values| Tag::List {
            element_type: TagType::Compound,
            values,
        };
        let chest = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:chest".into())),
            ("x".into(), Tag::Int(0)),
            ("y".into(), Tag::Int(0)),
            ("z".into(), Tag::Int(0)),
            ("Items".into(), items(vec![stack(3, 5)])),
            ("future".into(), Tag::Int(42)),
        ]);
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("block_entities".into(), items(vec![chest.clone()])));
        store_record(&mut region, 0, 2, &source, 10);
        fs::write(&region_path, &region).unwrap();
        let mut replacement = chest.clone();
        let Tag::Compound(fields) = &mut replacement else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(name, _)| name.matches("Items"))
            .unwrap()
            .1 = items(vec![]);
        let change = BlockEntityChange {
            expected: chest,
            replacement,
        };
        let make_draft = || {
            let mut draft = draft_chunk_blocks(&source, position, &[]).unwrap();
            draft
                .stage_checked_chest_inventories(std::slice::from_ref(&change))
                .unwrap();
            draft
        };
        let uuid = [0, 0, 0, 1];
        let player = |count| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                ("Inventory".into(), items(vec![stack(8, count)])),
            ]),
        };
        let dimension = DimensionId::parse("overworld").unwrap();
        let make_plan = |player: &NamedTag| {
            let mut plan = WorldSavePlan::new();
            plan.add_chunk(dimension.clone(), make_draft(), 20).unwrap();
            plan.add_new_singleplayer(uuid, &level, 42, player, |_| Ok(()))
                .unwrap();
            plan
        };
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let path = world
            .path()
            .join("players/data")
            .join(player_data_filename(uuid));
        assert!(
            guard
                .write_plan(make_plan(&player(6)), |_, _| Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), region);
        assert_eq!(
            fs::read(world.path().join("level.dat")).unwrap(),
            level_before
        );
        assert!(!path.exists());
        let result = guard
            .write_plan(make_plan(&player(5)), |_, _| Ok(()))
            .unwrap();
        assert!(
            result
                .backup_directory
                .join("world-data/level.dat")
                .exists()
        );
        let reader = crate::world::WorldReader::open(world.path(), dimension).unwrap();
        assert_eq!(reader.singleplayer_uuid_words().unwrap(), Some(uuid));
        assert_eq!(reader.read_player().unwrap(), Some(player(5)));
        let saved = RegionReader::open_for_region(&region_path, 0, 0)
            .unwrap()
            .read_chunk(0, 0)
            .unwrap()
            .unwrap();
        let Some(Tag::List { values, .. }) = saved.value.get("block_entities") else {
            panic!("missing chest")
        };
        assert!(
            matches!(values[0].get("Items"), Some(Tag::List { values, .. }) if values.is_empty())
        );
        assert_eq!(values[0].get("future"), Some(&Tag::Int(42)));
    }

    #[test]
    fn checked_chest_and_player_transfer_commit_together_or_not_at_all() {
        use crate::edit::BlockEntityChange;
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let position = ChunkPos { x: 0, z: 0 };
        let terrain = editable_chunk(0);
        let mut source = draft_chunk_blocks(
            &terrain,
            position,
            &[BlockChange {
                x: 0,
                y: 0,
                z: 0,
                expected: block_state("minecraft:stone"),
                replacement: block_state("minecraft:chest"),
            }],
        )
        .unwrap()
        .document()
        .clone();
        let stack = |slot, count| {
            Tag::Compound(vec![
                ("Slot".into(), Tag::Byte(slot)),
                ("id".into(), Tag::String("minecraft:diamond".into())),
                ("count".into(), Tag::Int(count)),
            ])
        };
        let items = |values| Tag::List {
            element_type: TagType::Compound,
            values,
        };
        let chest = Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:chest".into())),
            ("x".into(), Tag::Int(0)),
            ("y".into(), Tag::Int(0)),
            ("z".into(), Tag::Int(0)),
            ("Items".into(), items(vec![stack(3, 5)])),
            ("future".into(), Tag::Int(42)),
        ]);
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields.push(("block_entities".into(), items(vec![chest.clone()])));
        store_record(&mut region, 0, 2, &source, 10);
        fs::write(&region_path, &region).unwrap();
        let mut new_chest = chest.clone();
        let Tag::Compound(fields) = &mut new_chest else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("Items"))
            .unwrap()
            .1 = items(vec![]);
        let change = BlockEntityChange {
            expected: chest,
            replacement: new_chest.clone(),
        };
        let make_draft = || {
            let mut draft = draft_chunk_blocks(&source, position, &[]).unwrap();
            draft
                .stage_checked_chest_inventories(std::slice::from_ref(&change))
                .unwrap();
            draft
        };
        let uuid = [0, 0, 0, 1];
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("UUID".into(), Tag::IntArray(uuid.to_vec())),
                ("future_player".into(), Tag::Int(17)),
            ]),
        };
        let mut updated = player.clone();
        let Tag::Compound(fields) = &mut updated.value else {
            unreachable!()
        };
        fields.push(("Inventory".into(), items(vec![stack(8, 5)])));
        let player_dir = world.path().join("players/data");
        fs::create_dir_all(&player_dir).unwrap();
        let player_path = player_dir.join(player_data_filename(uuid));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&player).unwrap()).unwrap();
        let player_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &player_bytes).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let mut missing_player = WorldSavePlan::new();
        missing_player
            .add_chunk(dimension.clone(), make_draft(), 20)
            .unwrap();
        assert!(guard.write_plan(missing_player, |_, _| Ok(())).is_err());
        let mut wrong = updated.clone();
        let Tag::Compound(fields) = &mut wrong.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("Inventory"))
            .unwrap()
            .1 = items(vec![stack(8, 6)]);
        let mut unbalanced = WorldSavePlan::new();
        unbalanced
            .add_chunk(dimension.clone(), make_draft(), 20)
            .unwrap();
        unbalanced
            .add_player_data(uuid, &player, &wrong, |_, _| Ok(()))
            .unwrap();
        assert!(guard.write_plan(unbalanced, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path).unwrap(), region);
        assert_eq!(fs::read(&player_path).unwrap(), player_bytes);
        let mut stale_plan = WorldSavePlan::new();
        stale_plan
            .add_chunk(dimension.clone(), make_draft(), 20)
            .unwrap();
        stale_plan
            .add_player_data(uuid, &player, &updated, |_, _| Ok(()))
            .unwrap();
        let mut changed_player = player.clone();
        let Tag::Compound(fields) = &mut changed_player.value else {
            unreachable!()
        };
        fields.push(("outside_change".into(), Tag::Int(1)));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&changed_player).unwrap())
            .unwrap();
        let changed_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &changed_bytes).unwrap();
        assert!(guard.write_plan(stale_plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path).unwrap(), region);
        assert_eq!(fs::read(&player_path).unwrap(), changed_bytes);
        fs::write(&player_path, &player_bytes).unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(dimension.clone(), make_draft(), 20).unwrap();
        plan.add_player_data(uuid, &player, &updated, |_, _| Ok(()))
            .unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let saved = RegionReader::open_for_region(&region_path, 0, 0)
            .unwrap()
            .read_chunk(0, 0)
            .unwrap()
            .unwrap();
        assert!(
            matches!(saved.value.get("block_entities"), Some(Tag::List { values, .. }) if values == &vec![new_chest])
        );
        assert_eq!(
            nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
            updated
        );
        assert_eq!(
            fs::read(
                result
                    .backup_directory
                    .join("players")
                    .join(player_data_filename(uuid))
            )
            .unwrap(),
            player_bytes
        );
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn uncoordinated_chest_aborts_entire_save_before_staging() {
        use crate::edit::BlockEntityMutation;

        let world = test_world();
        let (path, mut region, outside) = fixture(world.path());
        let level = fs::read(world.path().join("level.dat")).unwrap();
        let first = editable_chunk(0);
        let second = editable_chunk(1);
        store_record(&mut region, 0, 2, &first, 1);
        store_record(&mut region, 1, 2, &second, 1);
        fs::write(&path, &region).unwrap();

        let good = block_draft(
            &first,
            ChunkPos { x: 0, z: 0 },
            "minecraft:stone",
            "minecraft:dirt",
        );
        let mut chest = draft_chunk_blocks(
            &second,
            ChunkPos { x: 1, z: 0 },
            &[BlockChange {
                x: 16,
                y: 0,
                z: 0,
                expected: block_state("minecraft:stone"),
                replacement: block_state("minecraft:chest"),
            }],
        )
        .unwrap();
        chest
            .rebuild_heightmaps(
                HeightBounds {
                    min_y: 0,
                    max_y: 16,
                },
                |state| {
                    let is_air = state.name.matches("minecraft:air");
                    Ok(BlockHeightFlags {
                        is_air,
                        blocks_motion: !is_air,
                        blocks_motion_no_leaves: !is_air,
                        has_fluid: false,
                    })
                },
            )
            .unwrap();
        chest
            .stage_block_entity_mutations(&[BlockEntityMutation {
                expected: None,
                replacement: Some(Tag::Compound(vec![
                    ("id".into(), Tag::String("minecraft:chest".into())),
                    ("x".into(), Tag::Int(16)),
                    ("y".into(), Tag::Int(0)),
                    ("z".into(), Tag::Int(0)),
                ])),
            }])
            .unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(dimension.clone(), good, 2).unwrap();
        plan.add_chunk(dimension, chest, 2).unwrap();
        let mut sequences = crate::random_sequences::RandomSequences::read(None).unwrap();
        let mut random = sequences
            .get("minecraft:chests/buried_treasure", 7)
            .unwrap();
        random.next_long();
        sequences
            .set("minecraft:chests/buried_treasure", &random)
            .unwrap();
        plan.add_random_sequences(&sequences).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let error = guard.write_plan(plan, |_, _| Ok(())).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("block entity edits require a coordinated world save")
        );
        assert_eq!(fs::read(&path).unwrap(), region);
        assert_eq!(fs::read(path.with_file_name("c.2.0.mcc")).unwrap(), outside);
        assert_eq!(fs::read(world.path().join("level.dat")).unwrap(), level);
        assert!(
            !world
                .path()
                .join("data/minecraft/random_sequences.dat")
                .exists()
        );
        assert!(!world.path().join(".minecraft-native-backups").exists());
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn playable_reader_shares_lock_until_last_session_owner_is_dropped() {
        use crate::world::WorldReader;
        let world = test_world();
        let (region, original, external) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut reader = WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        assert!(reader.read_chunk(0, 0).unwrap().is_some());
        let error = WorldReader::open_for_session(world.path(), dimension)
            .err()
            .unwrap();
        assert!(error.downcast_ref::<WorldInUse>().is_some());
        assert!(
            WorldWriteGuard::acquire(world.path())
                .err()
                .unwrap()
                .downcast_ref::<WorldInUse>()
                .is_some()
        );
        let shared = reader.session_guard().unwrap();
        drop(reader);
        assert!(WorldWriteGuard::acquire(world.path()).is_err());
        drop(shared);
        assert!(WorldWriteGuard::acquire(world.path()).is_ok());
        assert_eq!(fs::read(region).unwrap(), original);
        assert_eq!(
            fs::read(
                world
                    .path()
                    .join("dimensions/minecraft/overworld/region/c.2.0.mcc")
            )
            .unwrap(),
            external
        );
    }

    #[test]
    fn active_session_can_share_its_lock_with_one_writer() {
        use crate::world::WorldReader;
        let world = test_world();
        let (region, original, external) = fixture(world.path());
        let reader =
            WorldReader::open_for_session(world.path(), DimensionId::parse("overworld").unwrap())
                .unwrap();
        let session = reader.session_guard().unwrap();
        let mut writer = session.acquire_write().unwrap();
        assert!(session.acquire_write().is_err());
        assert!(WorldWriteGuard::acquire(world.path()).is_err());
        let result = writer
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("r.0.0.mca")).unwrap(),
            original
        );
        assert_eq!(
            fs::read(result.backup_directory.join("c.2.0.mcc")).unwrap(),
            external
        );
        assert!(region.is_file());
        drop(writer);
        assert!(session.acquire_write().is_ok());
        drop(reader);
        assert!(WorldWriteGuard::acquire(world.path()).is_err());
        drop(session);
        assert!(WorldWriteGuard::acquire(world.path()).is_ok());
    }

    #[test]
    fn writer_waits_for_read_attachment_and_invalidates_old_stamps() {
        use std::{
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };
        let world = test_world();
        fixture(world.path());
        let reader = crate::world::WorldReader::open_for_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        let session = reader.session_guard().unwrap();
        let stamp = session.read_stamp().unwrap();
        let capture = session.acquire_capture().unwrap();
        assert!(session.read_stamp().err().unwrap().is::<WorldIoBusy>());
        assert!(stamp.is_current());
        assert!(stamp.lock_current().is_ok());
        assert!(session.acquire_write().is_err());
        drop(capture);
        assert!(
            stamp.is_current(),
            "read-only capture must not invalidate results"
        );
        let lease = stamp.lock_current().unwrap();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer_session = session.clone();
        let writer = thread::spawn(move || {
            let _guard = writer_session.acquire_write().unwrap();
            acquired_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.shared.writer_active.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "writer did not start");
            thread::yield_now();
        }
        assert!(acquired_rx.try_recv().is_err());
        drop(lease);
        acquired_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!stamp.is_current());
        assert!(stamp.lock_current().is_err());
        assert!(session.read_stamp().err().unwrap().is::<WorldIoBusy>());
        release_tx.send(()).unwrap();
        writer.join().unwrap();
        let fresh = session.read_stamp().unwrap();
        assert_ne!(stamp.epoch(), fresh.epoch());
        assert!(fresh.lock_current().is_ok());
    }

    #[test]
    fn stamped_writer_rejects_stale_capture_without_reserving_or_invalidating() {
        let world = test_world();
        let (region, original, _) = fixture(world.path());
        let reader = crate::world::WorldReader::open_for_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        let session = reader.session_guard().unwrap();
        let stale = session.read_stamp().unwrap();
        let writer = stale.acquire_write_if_current().unwrap();
        assert!(!stale.is_current());
        assert!(session.read_stamp().err().unwrap().is::<WorldIoBusy>());
        drop(writer);

        let fresh = session.read_stamp().unwrap();
        assert!(stale.acquire_write_if_current().is_err());
        assert_eq!(session.read_stamp().unwrap().epoch(), fresh.epoch());
        assert!(fresh.is_current());
        assert_eq!(fs::read(region).unwrap(), original);

        let writer = fresh.acquire_write_if_current().unwrap();
        assert!(!fresh.is_current());
        drop(writer);
        assert!(session.read_stamp().is_ok());
    }

    #[test]
    fn lossless_rewrite_keeps_untouched_records_and_backups_external_chunks() {
        let world = test_world();
        let (region_path, old_region, outside) = fixture(world.path());
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(WorldWriteGuard::acquire(world.path()).is_err());
        let result = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("r.0.0.mca")).unwrap(),
            old_region
        );
        assert_eq!(
            fs::read(result.backup_directory.join("c.2.0.mcc")).unwrap(),
            outside
        );
        let new_region = fs::read(&region_path).unwrap();
        assert_eq!(
            &new_region[..HEADER_SIZE as usize],
            &old_region[..HEADER_SIZE as usize]
        );
        assert_eq!(
            &new_region[3 * SECTOR_SIZE as usize..],
            &old_region[3 * SECTOR_SIZE as usize..]
        );
        assert_eq!(new_region.len(), old_region.len());
        let mut reader = RegionReader::open(&region_path).unwrap();
        for x in 0..3 {
            let expected = chunk(x, ["target", "neighbor", "external"][x as usize]);
            assert_eq!(
                nbt::write(&reader.read_chunk(x, 0).unwrap().unwrap()).unwrap(),
                nbt::write(&expected).unwrap()
            );
        }
        drop(guard);
        assert!(WorldWriteGuard::acquire(world.path()).is_ok());
    }

    #[test]
    fn validated_chunk_draft_is_backed_up_written_and_reopened() {
        let world = test_world();
        let (region_path, old_region, outside) = fixture(world.path());
        let original = editable_chunk(0);
        let mut region = old_region;
        let encoded = compressed(&original);
        assert!(encoded.len() + 5 <= SECTOR_SIZE as usize);
        let start = 2 * SECTOR_SIZE as usize;
        region[start..start + 4].copy_from_slice(&((encoded.len() + 1) as u32).to_be_bytes());
        region[start + 4] = 2;
        region[start + 5..start + 5 + encoded.len()].copy_from_slice(&encoded);
        fs::write(&region_path, &region).unwrap();
        let source_region = fs::read(&region_path).unwrap();

        let position = ChunkPos { x: 0, z: 0 };
        let change = BlockChange {
            x: 0,
            y: 0,
            z: 0,
            expected: block_state("minecraft:stone"),
            replacement: block_state("minecraft:dirt"),
        };
        let mut draft = draft_chunk_blocks(&original, position, &[change]).unwrap();
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let classify = |state: &BlockState| {
            if state.name.matches("minecraft:air") {
                Ok(BlockHeightFlags {
                    is_air: true,
                    blocks_motion: false,
                    blocks_motion_no_leaves: false,
                    has_fluid: false,
                })
            } else if state.name.matches("minecraft:stone") || state.name.matches("minecraft:dirt")
            {
                Ok(BlockHeightFlags {
                    is_air: false,
                    blocks_motion: true,
                    blocks_motion_no_leaves: true,
                    has_fluid: false,
                })
            } else {
                anyhow::bail!("unexpected block state {}", state.name.to_string_lossy())
            }
        };
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(
            guard
                .write_chunk_draft(
                    &DimensionId::parse("overworld").unwrap(),
                    &draft,
                    7_777,
                    |_| Ok(()),
                )
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), source_region);

        draft.rebuild_heightmaps(bounds, classify).unwrap();
        assert!(
            guard
                .write_chunk_draft(
                    &DimensionId::parse("overworld").unwrap(),
                    &draft,
                    7_777,
                    |_| anyhow::bail!("registry rejected the edit"),
                )
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), source_region);

        let mut changed_source = original.clone();
        let Tag::Compound(fields) = &mut changed_source.value else {
            unreachable!()
        };
        let (_, unknown) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("unknown"))
            .unwrap();
        let Tag::Compound(fields) = unknown else {
            unreachable!()
        };
        let (_, marker) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("value"))
            .unwrap();
        *marker = Tag::String("changed outside draft".into());
        let changed_bytes = compressed(&changed_source);
        let mut stale_region = source_region.clone();
        stale_region[start..start + 4]
            .copy_from_slice(&((changed_bytes.len() + 1) as u32).to_be_bytes());
        stale_region[start + 5..start + 5 + changed_bytes.len()].copy_from_slice(&changed_bytes);
        fs::write(&region_path, &stale_region).unwrap();
        assert!(
            guard
                .write_chunk_draft(
                    &DimensionId::parse("overworld").unwrap(),
                    &draft,
                    7_777,
                    |_| Ok(()),
                )
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), stale_region);
        fs::write(&region_path, &source_region).unwrap();

        let result = guard
            .write_chunk_draft(
                &DimensionId::parse("overworld").unwrap(),
                &draft,
                7_777,
                |change| {
                    anyhow::ensure!(
                        change.expected == block_state("minecraft:stone")
                            && change.replacement == block_state("minecraft:dirt"),
                        "unexpected edit reached the validator"
                    );
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("r.0.0.mca")).unwrap(),
            source_region
        );
        assert_eq!(
            fs::read(result.backup_directory.join("c.2.0.mcc")).unwrap(),
            outside
        );

        let bytes = fs::read(&region_path).unwrap();
        assert_eq!(bytes.len(), source_region.len());
        assert_eq!(
            &bytes[..SECTOR_SIZE as usize],
            &source_region[..SECTOR_SIZE as usize]
        );
        assert_eq!(
            &bytes[SECTOR_SIZE as usize + 4..HEADER_SIZE as usize],
            &source_region[SECTOR_SIZE as usize + 4..HEADER_SIZE as usize]
        );
        assert_eq!(
            u32::from_be_bytes(
                bytes[SECTOR_SIZE as usize..SECTOR_SIZE as usize + 4]
                    .try_into()
                    .unwrap()
            ),
            7_777
        );

        let mut reader = RegionReader::open(&region_path).unwrap();
        let saved = reader.read_chunk(0, 0).unwrap().unwrap();
        assert_eq!(saved.value.get("unknown"), original.value.get("unknown"));
        let Tag::List {
            values: saved_sections,
            ..
        } = saved.value.get("sections").unwrap()
        else {
            panic!("saved chunk has no sections")
        };
        let Tag::List {
            values: original_sections,
            ..
        } = original.value.get("sections").unwrap()
        else {
            panic!("original chunk has no sections")
        };
        assert_eq!(
            saved_sections[0].get("unknown_section"),
            original_sections[0].get("unknown_section")
        );
        let sections = palette::decode_sections(&saved.value).unwrap();
        let blocks = sections[0].blocks.as_ref().unwrap();
        assert!(
            blocks
                .block(0, 0, 0)
                .unwrap()
                .name
                .matches("minecraft:dirt")
        );
        assert!(
            blocks
                .block(1, 0, 0)
                .unwrap()
                .name
                .matches("minecraft:stone")
        );
        let maps = SpawnHeightmaps::read(&saved, bounds).unwrap();
        assert_eq!(
            maps.highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(15)
        );

        assert_eq!(
            reader.read_chunk(1, 0).unwrap().unwrap(),
            chunk(1, "neighbor")
        );
        assert_eq!(
            reader.read_chunk(2, 0).unwrap().unwrap(),
            chunk(2, "external")
        );
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn world_save_plan_commits_multiple_chunks_across_regions_atomically() {
        let world = test_world();
        let (region_zero, original_zero, outside) = fixture(world.path());
        let level_path = world.path().join("level.dat");
        let original_level_bytes = fs::read(&level_path).unwrap();
        let (_, level_source) = anvil::read_level_document(world.path()).unwrap();
        let player_data_dir = world.path().join("players/data");
        fs::create_dir_all(&player_data_dir).unwrap();
        let player_uuid = [0x1234_5678, 0x2345_6789, 0x3456_789a, 0x4567_89ab];
        let player_filename = player_data_filename(player_uuid);
        assert_eq!(player_filename, "12345678-2345-6789-3456-789a456789ab.dat");
        let player_path = player_data_dir.join(&player_filename);
        let player_source = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "Pos".into(),
                    Tag::List {
                        element_type: TagType::Double,
                        values: vec![Tag::Double(1.0), Tag::Double(64.0), Tag::Double(2.0)],
                    },
                ),
                ("unknown_player_data".into(), Tag::Long(99)),
            ]),
        };
        let mut player_replacement = player_source.clone();
        let Tag::Compound(fields) = &mut player_replacement.value else {
            unreachable!()
        };
        let (_, position) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("Pos"))
            .unwrap();
        *position = Tag::List {
            element_type: TagType::Double,
            values: vec![Tag::Double(8.5), Tag::Double(65.0), Tag::Double(2.5)],
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&player_source).unwrap())
            .unwrap();
        let original_player_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &original_player_bytes).unwrap();
        let clock_path = world.path().join("data/minecraft/world_clocks.dat");
        fs::create_dir_all(clock_path.parent().unwrap()).unwrap();
        let clock_source = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![(
                        "minecraft:overworld".into(),
                        Tag::Compound(vec![
                            ("total_ticks".into(), Tag::Long(1_000)),
                            ("future_clock_field".into(), Tag::String("preserved".into())),
                        ]),
                    )]),
                ),
                ("future_root_field".into(), Tag::Int(42)),
            ]),
        };
        let mut clock_gzip = GzEncoder::new(Vec::new(), Compression::default());
        clock_gzip
            .write_all(&nbt::write(&clock_source).unwrap())
            .unwrap();
        let original_clock_bytes = clock_gzip.finish().unwrap();
        fs::write(&clock_path, &original_clock_bytes).unwrap();
        let weather_path = world.path().join("data/minecraft/weather.dat");
        let weather_source = crate::world::WorldReader::update_weather_document(
            None,
            crate::world::SavedWeather::default(),
        )
        .unwrap();
        let mut weather_gzip = GzEncoder::new(Vec::new(), Compression::default());
        weather_gzip
            .write_all(&nbt::write(&weather_source).unwrap())
            .unwrap();
        let original_weather_bytes = weather_gzip.finish().unwrap();
        fs::write(&weather_path, &original_weather_bytes).unwrap();
        let weather = crate::world::SavedWeather {
            clear_weather_time: 9,
            rain_time: 31,
            thunder_time: 47,
            raining: true,
            thundering: false,
        };
        let clock_states = BTreeMap::from([(
            DimensionId::parse("overworld").unwrap(),
            crate::world::SavedClock {
                total_ticks: 1_001,
                partial_tick: 0.25,
                rate: 1.0,
                paused: false,
            },
        )]);
        let mut source_zero = original_zero;
        let chunk_zero = editable_chunk(0);
        let chunk_one = editable_chunk(1);
        store_record(&mut source_zero, 0, 2, &chunk_zero, 1_000);
        store_record(&mut source_zero, 1, 3, &chunk_one, 1_001);
        fs::write(&region_zero, &source_zero).unwrap();

        let region_directory = region_zero.parent().unwrap();
        let region_one = region_directory.join("r.1.0.mca");
        let mut source_one = vec![0; 3 * SECTOR_SIZE as usize];
        let chunk_thirty_two = editable_chunk(32);
        store_record(&mut source_one, 0, 2, &chunk_thirty_two, 1_002);
        fs::write(&region_one, &source_one).unwrap();
        let before_zero = fs::read(&region_zero).unwrap();

        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &chunk_zero,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            7_000,
        )
        .unwrap();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &chunk_one,
                ChunkPos { x: 1, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            7_001,
        )
        .unwrap();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &chunk_thirty_two,
                ChunkPos { x: 32, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            7_002,
        )
        .unwrap();
        plan.add_player_data(
            player_uuid,
            &player_source,
            &player_replacement,
            |source, replacement| {
                anyhow::ensure!(source == &player_source);
                anyhow::ensure!(replacement == &player_replacement);
                Ok(())
            },
        )
        .unwrap();
        plan.add_world_clocks(&clock_source, &clock_states).unwrap();
        plan.add_weather(Some(&weather_source), weather).unwrap();
        plan.add_level_time(&level_source, 12345).unwrap();
        assert_eq!(plan.chunk_count(), 3);

        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard
            .write_plan(plan, |target_dimension, change| {
                anyhow::ensure!(target_dimension == &dimension);
                anyhow::ensure!(
                    change.expected == block_state("minecraft:stone")
                        && change.replacement == block_state("minecraft:dirt")
                );
                Ok(())
            })
            .unwrap();
        assert_eq!(
            result.region_paths,
            vec![
                region_zero.canonicalize().unwrap(),
                region_one.canonicalize().unwrap()
            ]
        );
        assert_eq!(
            result.player_paths,
            vec![player_path.canonicalize().unwrap()]
        );
        assert_eq!(
            result.world_clocks_path,
            Some(clock_path.canonicalize().unwrap())
        );
        assert_eq!(result.level_path, Some(level_path.canonicalize().unwrap()));
        assert_eq!(
            fs::read(world.path().join("level.dat_old")).unwrap(),
            original_level_bytes
        );
        assert_eq!(
            crate::world::WorldReader::validate_level_game_time(
                &nbt::read_gzip(File::open(&level_path).unwrap()).unwrap()
            )
            .unwrap(),
            12345
        );
        assert_eq!(
            result.weather_path,
            Some(weather_path.canonicalize().unwrap())
        );
        assert_eq!(
            fs::read(result.backup_directory.join("world-data/weather.dat")).unwrap(),
            original_weather_bytes
        );
        assert_eq!(
            crate::world::parse_weather_data(
                &nbt::read_gzip(File::open(weather_path).unwrap()).unwrap()
            )
            .unwrap(),
            weather
        );
        assert_eq!(
            fs::read(result.backup_directory.join("world-data/world_clocks.dat")).unwrap(),
            original_clock_bytes
        );
        let saved_clock_file = nbt::read_gzip(File::open(&clock_path).unwrap()).unwrap();
        assert_eq!(
            saved_clock_file.value.get("future_root_field"),
            Some(&Tag::Int(42))
        );
        assert_eq!(
            saved_clock_file
                .value
                .get("data")
                .unwrap()
                .get("minecraft:overworld")
                .unwrap()
                .get("future_clock_field"),
            Some(&Tag::String("preserved".into()))
        );
        assert_eq!(
            crate::world::WorldReader::update_world_clock_document(&clock_source, &clock_states)
                .unwrap(),
            saved_clock_file
        );
        assert_eq!(
            fs::read(
                result
                    .backup_directory
                    .join("players")
                    .join(&player_filename)
            )
            .unwrap(),
            original_player_bytes
        );
        assert_eq!(
            nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
            player_replacement
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            before_zero
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-1/r.1.0.mca")).unwrap(),
            source_one
        );
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/c.2.0.mcc")).unwrap(),
            outside
        );

        let mut reader = RegionReader::open(&region_zero).unwrap();
        for x in [0, 1] {
            let saved = reader.read_chunk(x, 0).unwrap().unwrap();
            let section = palette::decode_sections(&saved.value).unwrap().remove(0);
            assert!(
                section
                    .blocks
                    .unwrap()
                    .block(0, 0, 0)
                    .unwrap()
                    .name
                    .matches("minecraft:dirt")
            );
        }
        assert_eq!(
            reader.read_chunk(2, 0).unwrap().unwrap(),
            chunk(2, "external")
        );
        drop(reader);
        let mut reader = RegionReader::open(&region_one).unwrap();
        let saved = reader.read_chunk(32, 0).unwrap().unwrap();
        assert!(
            palette::decode_sections(&saved.value)
                .unwrap()
                .remove(0)
                .blocks
                .unwrap()
                .block(0, 0, 0)
                .unwrap()
                .name
                .matches("minecraft:dirt")
        );

        // A stale source in a later region aborts the entire plan before any
        // region replacement, even after earlier regions were staged.
        let current_zero = reader_chunk(&region_zero, 0);
        let current_thirty_two = reader_chunk(&region_one, 32);
        let mut stale_plan = WorldSavePlan::new();
        stale_plan
            .add_chunk(
                dimension.clone(),
                block_draft(
                    &current_zero,
                    ChunkPos { x: 0, z: 0 },
                    "minecraft:dirt",
                    "minecraft:stone",
                ),
                8_000,
            )
            .unwrap();
        stale_plan
            .add_player_data(player_uuid, &player_replacement, &player_source, |_, _| {
                Ok(())
            })
            .unwrap();
        stale_plan
            .add_chunk(
                dimension,
                block_draft(
                    &current_thirty_two,
                    ChunkPos { x: 32, z: 0 },
                    "minecraft:dirt",
                    "minecraft:stone",
                ),
                8_001,
            )
            .unwrap();
        let mut stale_region = fs::read(&region_one).unwrap();
        let mut stale_chunk = current_thirty_two;
        let Tag::Compound(fields) = &mut stale_chunk.value else {
            unreachable!()
        };
        let (_, unknown) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("unknown"))
            .unwrap();
        let Tag::Compound(fields) = unknown else {
            unreachable!()
        };
        let (_, marker) = fields
            .iter_mut()
            .find(|(name, _)| name.matches("value"))
            .unwrap();
        *marker = Tag::String("stale after draft".into());
        store_record(&mut stale_region, 0, 2, &stale_chunk, 7_002);
        fs::write(&region_one, &stale_region).unwrap();
        let before_failed_plan_zero = fs::read(&region_zero).unwrap();
        assert!(guard.write_plan(stale_plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_zero).unwrap(), before_failed_plan_zero);
        assert_eq!(fs::read(&region_one).unwrap(), stale_region);
        assert_eq!(
            nbt::read_gzip(File::open(&player_path).unwrap()).unwrap(),
            player_replacement
        );
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn captured_mixed_structure_sources_commit_atomically() -> Result<()> {
        use crate::mineshaft_source::SavedMineshaftChange;
        use crate::ocean_ruin_source::{SavedOceanRuinMove, SavedOceanRuinPieceMove};
        use crate::shipwreck_source::SavedShipwreckMove;
        use native_resources::packs::ResourceId;

        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld")?;
        let source_pos = ChunkPos { x: 1, z: 0 };
        let generated_pos = ChunkPos { x: 32, z: 0 };
        let generated_region = region_path.parent().unwrap().join("r.1.0.mca");
        let mut source = editable_chunk(source_pos.x);
        let Tag::Compound(root) = &mut source.value else {
            unreachable!()
        };
        root.iter_mut()
            .find(|(name, _)| name.matches("Status"))
            .unwrap()
            .1 = Tag::String("minecraft:biomes".into());
        root.push(("future_nan".into(), Tag::Float(f32::from_bits(0x7fc0_0001))));
        let start = |id: &str, piece: Tag| {
            Tag::Compound(vec![
                ("id".into(), Tag::String(id.into())),
                ("ChunkX".into(), Tag::Int(source_pos.x)),
                ("ChunkZ".into(), Tag::Int(source_pos.z)),
                ("references".into(), Tag::Int(2)),
                ("future_start".into(), Tag::String("preserve".into())),
                (
                    "Children".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![piece],
                    },
                ),
            ])
        };
        let treasure = start(
            "minecraft:buried_treasure",
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:btp".into())),
                ("BB".into(), Tag::IntArray(vec![25, 90, 8, 25, 90, 8])),
                ("O".into(), Tag::Int(-1)),
                ("GD".into(), Tag::Int(0)),
            ]),
        );
        let wreck = start(
            "minecraft:shipwreck",
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:shipwreck".into())),
                ("BB".into(), Tag::IntArray(vec![16, 90, 0, 22, 93, 4])),
                ("O".into(), Tag::Int(2)),
                ("GD".into(), Tag::Int(0)),
                ("TPX".into(), Tag::Int(16)),
                ("TPY".into(), Tag::Int(90)),
                ("TPZ".into(), Tag::Int(0)),
                (
                    "Template".into(),
                    Tag::String("minecraft:shipwreck/with_mast".into()),
                ),
                ("Rot".into(), Tag::String("NONE".into())),
                ("isBeached".into(), Tag::Byte(0)),
                ("height_adjusted".into(), Tag::Byte(0)),
            ]),
        );
        let mine = start(
            "minecraft:mineshaft",
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:mscorridor".into())),
                ("BB".into(), Tag::IntArray(vec![16, 20, 0, 18, 22, 9])),
                ("O".into(), Tag::Int(0)),
                ("GD".into(), Tag::Int(1)),
                ("MST".into(), Tag::Int(0)),
                ("hr".into(), Tag::Byte(0)),
                ("sc".into(), Tag::Byte(1)),
                ("hps".into(), Tag::Byte(0)),
                ("Num".into(), Tag::Int(2)),
            ]),
        );
        let ocean = start(
            "minecraft:ocean_ruin_warm",
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:orp".into())),
                ("BB".into(), Tag::IntArray(vec![16, 90, 0, 22, 93, 4])),
                ("O".into(), Tag::Int(2)),
                ("GD".into(), Tag::Int(0)),
                ("TPX".into(), Tag::Int(16)),
                ("TPY".into(), Tag::Int(90)),
                ("TPZ".into(), Tag::Int(0)),
                ("Template".into(), Tag::String("minecraft:underwater_ruin/warm_1".into())),
                ("Rot".into(), Tag::String("NONE".into())),
                ("Integrity".into(), Tag::Float(0.7)),
                ("BiomeType".into(), Tag::String("WARM".into())),
                ("IsLarge".into(), Tag::Byte(0)),
            ]),
        );
        root.push((
            "structures".into(),
            Tag::Compound(vec![(
                "starts".into(),
                Tag::Compound(vec![
                    ("minecraft:buried_treasure".into(), treasure),
                    ("minecraft:shipwreck".into(), wreck),
                    ("minecraft:mineshaft".into(), mine),
                    ("minecraft:ocean_ruin_warm".into(), ocean),
                ]),
            )]),
        ));
        store_record(&mut region, 1, 3, &source, 1_001);
        fs::write(&region_path, &region)?;
        let settings_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&settings_dir)?;
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&settings)?,
        )?;

        let treasure_moves = [SavedTreasureMove {
            structure_id: ResourceId::parse("minecraft:buried_treasure")?,
            new_y: 64,
        }];
        let shipwreck_moves = [SavedShipwreckMove {
            structure_id: ResourceId::parse("minecraft:shipwreck")?,
            template_size: [7, 4, 5],
            new_y: 60,
        }];
        let mineshaft_changes = [SavedMineshaftChange {
            structure_id: ResourceId::parse("minecraft:mineshaft")?,
            spawner_pieces: vec![0],
        }];
        let ocean_ruin_moves = [SavedOceanRuinMove {
            structure_id: ResourceId::parse("minecraft:ocean_ruin_warm")?,
            pieces: vec![SavedOceanRuinPieceMove {
                index: 0,
                template_size: [7, 4, 5],
                new_y: 51,
            }],
        }];
        let mut expected = source.clone();
        let starts = unique_treasure_field_mut(
            unique_treasure_field_mut(&mut expected.value, "structures")?,
            "starts",
        )?;
        for (name, bounds, height) in [
            (
                "minecraft:buried_treasure",
                vec![25, 64, 8, 25, 64, 8],
                None,
            ),
            ("minecraft:shipwreck", vec![16, 60, 0, 22, 63, 4], Some(60)),
        ] {
            let start = unique_treasure_field_mut(starts, name)?;
            let Tag::List { values, .. } = unique_treasure_field_mut(start, "Children")? else {
                unreachable!()
            };
            *unique_treasure_field_mut(&mut values[0], "BB")? = Tag::IntArray(bounds);
            if let Some(y) = height {
                *unique_treasure_field_mut(&mut values[0], "TPY")? = Tag::Int(y);
                *unique_treasure_field_mut(&mut values[0], "height_adjusted")? = Tag::Byte(1);
            }
        }
        let mine = unique_treasure_field_mut(starts, "minecraft:mineshaft")?;
        let Tag::List { values, .. } = unique_treasure_field_mut(mine, "Children")? else {
            unreachable!()
        };
        *unique_treasure_field_mut(&mut values[0], "hps")? = Tag::Byte(1);
        let ocean = unique_treasure_field_mut(starts, "minecraft:ocean_ruin_warm")?;
        let Tag::List { values, .. } = unique_treasure_field_mut(ocean, "Children")? else {
            unreachable!()
        };
        *unique_treasure_field_mut(&mut values[0], "TPY")? = Tag::Int(51);
        *unique_treasure_field_mut(&mut values[0], "BB")? =
            Tag::IntArray(vec![16, 51, 0, 22, 54, 4]);
        let entry = || SavedStructureSource {
            position: source_pos,
            source: &source,
            treasure_moves: &treasure_moves,
            shipwreck_moves: &shipwreck_moves,
            mineshaft_changes: &mineshaft_changes,
            ocean_ruin_moves: &ocean_ruin_moves,
            expected: &expected,
            region_timestamp_seconds: 10,
        };
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone())?;
        let session = reader.session_guard().context("session missing")?;
        let capture = reader.capture_generation_context([source_pos, generated_pos])?;
        let generated = editable_chunk(generated_pos.x);
        let chunk = || CapturedGeneratedChunk {
            position: generated_pos,
            source_terrain: None,
            source_entities: None,
            source_poi: None,
            terrain: &generated,
            entities: None,
            poi: None,
            region_timestamp_seconds: 11,
        };
        let build = || -> Result<WorldSavePlan> {
            let mut plan = WorldSavePlan::new();
            plan.add_generation_context(&capture)?;
            plan.add_captured_generated_chunks(dimension.clone(), &[chunk()])?;
            Ok(plan)
        };
        let mut plan = build()?;
        assert!(
            plan.add_captured_structure_sources(dimension.clone(), &[entry(), entry()])
                .is_err()
        );
        let mut wrong = expected.clone();
        *unique_treasure_field_mut(&mut wrong.value, "future_nan")? =
            Tag::Float(f32::from_bits(0x7fc0_0002));
        assert!(
            plan.add_captured_structure_sources(
                dimension.clone(),
                &[SavedStructureSource {
                    expected: &wrong,
                    ..entry()
                }]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        let duplicate = [SavedShipwreckMove {
            structure_id: treasure_moves[0].structure_id.clone(),
            template_size: [7, 4, 5],
            new_y: 60,
        }];
        assert!(
            plan.add_captured_structure_sources(
                dimension.clone(),
                &[SavedStructureSource {
                    shipwreck_moves: &duplicate,
                    ..entry()
                }]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        let invalid_mineshaft = [SavedMineshaftChange {
            structure_id: mineshaft_changes[0].structure_id.clone(),
            spawner_pieces: vec![0, 0],
        }];
        assert!(
            plan.add_captured_structure_sources(
                dimension.clone(),
                &[SavedStructureSource {
                    mineshaft_changes: &invalid_mineshaft,
                    ..entry()
                }]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        let invalid_ocean = [SavedOceanRuinMove {
            structure_id: ocean_ruin_moves[0].structure_id.clone(),
            pieces: vec![SavedOceanRuinPieceMove {
                index: 3,
                template_size: [7, 4, 5],
                new_y: 51,
            }],
        }];
        assert!(
            plan.add_captured_structure_sources(
                dimension.clone(),
                &[SavedStructureSource {
                    ocean_ruin_moves: &invalid_ocean,
                    ..entry()
                }]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        plan.add_captured_structure_sources(dimension.clone(), &[entry()])?;
        let mut changed = source.clone();
        *unique_treasure_field_mut(&mut changed.value, "future_nan")? = Tag::Float(1.0);
        store_record(&mut region, 1, 3, &changed, 1_002);
        fs::write(&region_path, &region)?;
        let mut writer = session.acquire_write()?;
        assert!(writer.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        assert!(!generated_region.exists());
        drop(writer);

        store_record(&mut region, 1, 3, &source, 1_001);
        fs::write(&region_path, &region)?;
        let mut plan = build()?;
        plan.add_captured_structure_sources(dimension.clone(), &[entry()])?;
        let mut writer = session.acquire_write()?;
        let result = writer.write_plan(plan, |_, _| Ok(()))?;
        assert!(result.backup_directory.exists());
        assert!(generated_region.exists());
        drop(writer);
        let mut check = crate::world::WorldReader::open(world.path(), dimension)?;
        let saved = check
            .read_chunk(source_pos.x, source_pos.z)?
            .unwrap()
            .document;
        assert_eq!(saved.name, expected.name);
        assert!(saved.value.exact_eq(&expected.value));
        assert_eq!(
            *check
                .read_chunk(generated_pos.x, generated_pos.z)?
                .unwrap()
                .document,
            generated
        );
        Ok(())
    }

    #[test]
    fn generated_regions_and_saved_treasure_sources_commit_together() -> Result<()> {
        use native_resources::packs::ResourceId;

        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld")?;
        let source_pos = ChunkPos { x: 1, z: 0 };
        let generated_pos = ChunkPos { x: 32, z: 0 };
        let generated_region = region_path.parent().unwrap().join("r.1.0.mca");
        let mut source = editable_chunk(source_pos.x);
        let Tag::Compound(root) = &mut source.value else {
            unreachable!()
        };
        root.iter_mut()
            .find(|(name, _)| name.matches("Status"))
            .unwrap()
            .1 = Tag::String("minecraft:biomes".into());
        root.push((
            "structures".into(),
            Tag::Compound(vec![(
                "starts".into(),
                Tag::Compound(vec![(
                    "minecraft:buried_treasure".into(),
                    Tag::Compound(vec![
                        ("id".into(), Tag::String("minecraft:buried_treasure".into())),
                        ("ChunkX".into(), Tag::Int(source_pos.x)),
                        ("ChunkZ".into(), Tag::Int(source_pos.z)),
                        ("references".into(), Tag::Int(2)),
                        ("future_start".into(), Tag::String("keep".into())),
                        (
                            "Children".into(),
                            Tag::List {
                                element_type: TagType::Compound,
                                values: vec![Tag::Compound(vec![
                                    ("id".into(), Tag::String("minecraft:btp".into())),
                                    ("BB".into(), Tag::IntArray(vec![25, 90, 8, 25, 90, 8])),
                                    ("O".into(), Tag::Int(-1)),
                                    ("GD".into(), Tag::Int(0)),
                                ])],
                            },
                        ),
                    ]),
                )]),
            )]),
        ));
        store_record(&mut region, 1, 3, &source, 1_001);
        fs::write(&region_path, &region)?;
        let settings_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&settings_dir)?;
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&settings)?,
        )?;
        let moves = [SavedTreasureMove {
            structure_id: ResourceId::parse("minecraft:buried_treasure")?,
            new_y: 64,
        }];
        assert!(draft_treasure_source(&source, generated_pos, &moves).is_err());
        let duplicate_moves = [
            SavedTreasureMove {
                structure_id: moves[0].structure_id.clone(),
                new_y: 64,
            },
            SavedTreasureMove {
                structure_id: moves[0].structure_id.clone(),
                new_y: 65,
            },
        ];
        assert!(draft_treasure_source(&source, source_pos, &duplicate_moves).is_err());
        let mut unsupported = source.clone();
        let starts = unique_treasure_field_mut(
            unique_treasure_field_mut(&mut unsupported.value, "structures")?,
            "starts",
        )?;
        let start = unique_treasure_field_mut(starts, "minecraft:buried_treasure")?;
        let Tag::List { values, .. } = unique_treasure_field_mut(start, "Children")? else {
            unreachable!()
        };
        let Tag::Compound(fields) = &mut values[0] else {
            unreachable!()
        };
        fields.push(("unknown_piece".into(), Tag::Int(1)));
        assert!(draft_treasure_source(&unsupported, source_pos, &moves).is_err());
        let mut expected = source.clone();
        let starts = unique_treasure_field_mut(
            unique_treasure_field_mut(&mut expected.value, "structures")?,
            "starts",
        )?;
        let start = unique_treasure_field_mut(starts, "minecraft:buried_treasure")?;
        let Tag::List { values, .. } = unique_treasure_field_mut(start, "Children")? else {
            unreachable!()
        };
        *unique_treasure_field_mut(&mut values[0], "BB")? =
            Tag::IntArray(vec![25, 64, 8, 25, 64, 8]);
        let entry = || SavedTreasureSource {
            position: source_pos,
            source: &source,
            moves: &moves,
            expected: &expected,
            region_timestamp_seconds: 10,
        };
        let make_regions = || -> Result<Vec<FreshRegionDraft>> {
            let mut terrain = FreshRegionDraft::new(FreshRegionKind::Terrain, 1, 0);
            terrain.add(generated_pos, &editable_chunk(generated_pos.x), 11)?;
            Ok(vec![terrain])
        };
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone())?;
        let session = reader.session_guard().context("session missing")?;
        let capture = reader.capture_generation_context([source_pos, generated_pos])?;
        let mut no_context = WorldSavePlan::new();
        assert!(
            no_context
                .add_captured_treasure_sources(dimension.clone(), &[entry()])
                .is_err()
        );
        no_context.add_generated_regions_with_treasure_sources(
            dimension.clone(),
            make_regions()?,
            &[entry()],
        )?;
        let mut writer = session.acquire_write()?;
        assert!(writer.write_plan(no_context, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        drop(writer);
        let incomplete_capture = reader.capture_generation_context([source_pos])?;
        let mut incomplete = WorldSavePlan::new();
        incomplete.add_generation_context(&incomplete_capture)?;
        incomplete.add_generated_regions_with_treasure_sources(
            dimension.clone(),
            make_regions()?,
            &[entry()],
        )?;
        let mut writer = session.acquire_write()?;
        assert!(writer.write_plan(incomplete, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        drop(writer);
        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&capture)?;
        assert!(
            plan.add_generated_regions_with_treasure_sources(
                dimension.clone(),
                make_regions()?,
                &[entry(), entry()],
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        let mut wrong = expected.clone();
        let Tag::Compound(fields) = &mut wrong.value else {
            unreachable!()
        };
        fields.push(("unsupported_change".into(), Tag::Int(1)));
        let invalid = SavedTreasureSource {
            expected: &wrong,
            ..entry()
        };
        assert!(
            plan.add_generated_regions_with_treasure_sources(
                dimension.clone(),
                make_regions()?,
                &[invalid]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        plan.add_generated_regions_with_treasure_sources(
            dimension.clone(),
            make_regions()?,
            &[entry()],
        )?;
        assert_eq!(plan.chunk_count(), 2);
        assert!(
            plan.add_generated_regions_with_treasure_sources(
                dimension.clone(),
                make_regions()?,
                &[entry()]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 2);
        let mut changed = source.clone();
        let Tag::Compound(fields) = &mut changed.value else {
            unreachable!()
        };
        fields.push(("intervening".into(), Tag::Int(1)));
        store_record(&mut region, 1, 3, &changed, 1_002);
        fs::write(&region_path, &region)?;
        let mut writer = session.acquire_write()?;
        assert!(writer.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        assert!(!generated_region.exists());
        drop(writer);
        store_record(&mut region, 1, 3, &source, 1_001);
        fs::write(&region_path, &region)?;
        let generated = editable_chunk(generated_pos.x);
        let captured_chunk = CapturedGeneratedChunk {
            position: generated_pos,
            source_terrain: None,
            source_entities: None,
            source_poi: None,
            terrain: &generated,
            entities: None,
            poi: None,
            region_timestamp_seconds: 11,
        };
        let missing_source_capture = reader.capture_generation_context([generated_pos])?;
        let mut missing_source = WorldSavePlan::new();
        missing_source.add_generation_context(&missing_source_capture)?;
        missing_source.add_captured_generated_chunks(dimension.clone(), &[captured_chunk])?;
        assert!(
            missing_source
                .add_captured_treasure_sources(dimension.clone(), &[entry()])
                .is_err()
        );
        assert_eq!(missing_source.chunk_count(), 1);
        let captured_chunk = CapturedGeneratedChunk {
            position: generated_pos,
            source_terrain: None,
            source_entities: None,
            source_poi: None,
            terrain: &generated,
            entities: None,
            poi: None,
            region_timestamp_seconds: 11,
        };
        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&capture)?;
        plan.add_captured_generated_chunks(dimension.clone(), &[captured_chunk])?;
        assert!(
            plan.add_captured_treasure_sources(dimension.clone(), &[entry(), entry()])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        let changed_entry = SavedTreasureSource {
            source: &changed,
            ..entry()
        };
        assert!(
            plan.add_captured_treasure_sources(dimension.clone(), &[changed_entry])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        let invalid_entry = SavedTreasureSource {
            expected: &wrong,
            ..entry()
        };
        assert!(
            plan.add_captured_treasure_sources(dimension.clone(), &[invalid_entry])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 1);
        plan.add_captured_treasure_sources(dimension.clone(), &[entry()])?;
        assert_eq!(plan.chunk_count(), 2);
        assert!(
            plan.add_captured_treasure_sources(dimension.clone(), &[entry()])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 2);
        let mut writer = session.acquire_write()?;
        writer.write_plan(plan, |_, _| Ok(()))?;
        assert!(generated_region.exists());
        drop(writer);
        let mut check = crate::world::WorldReader::open(world.path(), dimension)?;
        assert_eq!(
            *check
                .read_chunk(source_pos.x, source_pos.z)?
                .unwrap()
                .document,
            expected
        );
        assert_eq!(
            *check
                .read_chunk(generated_pos.x, generated_pos.z)?
                .unwrap()
                .document,
            editable_chunk(generated_pos.x)
        );
        Ok(())
    }

    #[test]
    fn decoded_captured_generation_preserves_sidecars_and_rejects_bad_entries() -> Result<()> {
        let dimension = DimensionId::parse("overworld")?;
        let position = ChunkPos { x: 0, z: 0 };
        let terrain = editable_chunk(0);
        let source_entities = entity_chunk(0, vec![]);
        let source_poi = poi_document();
        let source_entities_bytes = nbt::write(&source_entities)?;
        let source_poi_bytes = nbt::write(&source_poi)?;
        let mut plan = WorldSavePlan::new();
        plan.generated_chunks.push(PlannedGeneratedChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: None,
            captured: true,
            document: nbt::write(&terrain)?,
            region_timestamp_seconds: 7,
        });
        // A non-captured entry is not part of the preview, even when it has
        // no sidecars. External structure changes are also separate.
        plan.generated_chunks.push(PlannedGeneratedChunk {
            dimension: dimension.clone(),
            position: ChunkPos { x: 2, z: 0 },
            source_nbt: None,
            captured: false,
            document: nbt::write(&editable_chunk(2))?,
            region_timestamp_seconds: 7,
        });
        plan.entity_chunks.push(PlannedEntityChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: Some(source_entities_bytes.clone()),
            replacement: None,
            region_timestamp_seconds: 7,
        });
        plan.poi_chunks.push(PlannedEntityChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: Some(source_poi_bytes.clone()),
            replacement: Some(source_poi_bytes.clone()),
            region_timestamp_seconds: 7,
        });
        let outputs = plan.decode_captured_generated_chunks(|| Ok(()))?;
        assert_eq!(outputs.len(), 1);
        let output = &outputs[0];
        assert_eq!(output.terrain.document.as_ref(), &terrain);
        assert_eq!(
            output.source_entities,
            Some(source_entities_bytes.as_slice())
        );
        assert!(output.entities.is_none());
        assert_eq!(output.source_poi, Some(source_poi_bytes.as_slice()));
        assert_eq!(output.poi.as_ref().unwrap().document.as_ref(), &source_poi);
        assert_eq!(output.poi.as_ref().unwrap().sections[&0].records.len(), 1);
        drop(outputs);

        let mut invalid_poi = source_poi.clone();
        let Tag::Compound(record) = &mut poi_records_mut(&mut invalid_poi)[0] else {
            unreachable!()
        };
        record
            .iter_mut()
            .find(|(name, _)| name.matches("pos"))
            .unwrap()
            .1 = Tag::IntArray(vec![16, 0, 0]);
        plan.poi_chunks[0].replacement = Some(nbt::write(&invalid_poi)?);
        assert!(plan.decode_captured_generated_chunks(|| Ok(())).is_err());
        plan.poi_chunks[0].replacement = Some(source_poi_bytes);
        plan.entity_chunks.push(PlannedEntityChunk {
            dimension,
            position,
            source_nbt: None,
            replacement: None,
            region_timestamp_seconds: 7,
        });
        assert!(plan.decode_captured_generated_chunks(|| Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn captured_generation_timing_changes_are_atomic_and_preserve_other_data() -> Result<()> {
        let dimension = DimensionId::parse("overworld")?;
        let old = ChunkPos { x: 0, z: 0 };
        let new = ChunkPos { x: 1, z: 0 };
        let tick = |id: &str, x: i32, delay: i32| {
            Tag::Compound(vec![
                ("i".into(), Tag::String(id.into())),
                ("x".into(), Tag::Int(x)),
                ("y".into(), Tag::Int(1)),
                ("z".into(), Tag::Int(0)),
                ("t".into(), Tag::Int(delay)),
                ("p".into(), Tag::Int(0)),
            ])
        };
        let list = |values: Vec<Tag>| Tag::List {
            element_type: if values.is_empty() {
                TagType::End
            } else {
                TagType::Compound
            },
            values,
        };
        let original_blocks = list(vec![
            tick("minecraft:sand", 0, 7),
            tick("minecraft:sand", 0, 7),
        ]);
        let original_fluids = list(vec![tick("minecraft:water", 16, 5)]);
        let mut plan = WorldSavePlan::new();
        let mut source = editable_chunk(old.x);
        *unique_treasure_field_mut(&mut source.value, "Status")? =
            Tag::String("minecraft:spawn".into());
        let source_bytes = nbt::write(&source)?;
        let entities = nbt::write(&entity_chunk(old.x, vec![]))?;
        let poi = nbt::write(&poi_document())?;
        for position in [old, new] {
            let mut document = editable_chunk(position.x);
            let Tag::Compound(fields) = &mut document.value else {
                unreachable!()
            };
            fields.push(("LastUpdate".into(), Tag::Long(100)));
            fields.push((
                "block_ticks".into(),
                if position == old {
                    original_blocks.clone()
                } else {
                    list(vec![])
                },
            ));
            fields.push((
                "fluid_ticks".into(),
                if position == new {
                    original_fluids.clone()
                } else {
                    list(vec![])
                },
            ));
            plan.generated_chunks.push(PlannedGeneratedChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: (position == old).then(|| source_bytes.clone()),
                captured: true,
                document: nbt::write(&document)?,
                region_timestamp_seconds: 7,
            });
            plan.entity_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: (position == old).then(|| entities.clone()),
                replacement: (position == old).then(|| entities.clone()),
                region_timestamp_seconds: 7,
            });
            plan.poi_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: (position == old).then(|| poi.clone()),
                replacement: (position == old).then(|| poi.clone()),
                region_timestamp_seconds: 7,
            });
        }
        let mut preview =
            plan.materialize_captured_generated_chunks(&dimension, &BTreeMap::new(), || Ok(()))?;
        let documents: Vec<_> = plan
            .generated_chunks
            .iter()
            .map(|entry| entry.document.clone())
            .collect();
        let original_runtime = Arc::clone(&preview.chunks[&old].terrain);
        let mut changes = vec![
            CapturedGeneratedTimingChange {
                position: old,
                expected_time: 100,
                expected_block_ticks: original_blocks,
                expected_fluid_ticks: list(vec![]),
                time: 105,
                block_ticks: list(vec![
                    tick("minecraft:sand", 0, 2),
                    tick("minecraft:sand", 0, 2),
                ]),
                fluid_ticks: list(vec![]),
            },
            CapturedGeneratedTimingChange {
                position: new,
                expected_time: 100,
                expected_block_ticks: list(vec![]),
                expected_fluid_ticks: original_fluids,
                time: 105,
                block_ticks: list(vec![]),
                fluid_ticks: list(vec![tick("minecraft:water", 16, 0)]),
            },
        ];
        assert!(
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes[..1], || Ok(()))
                .is_err()
        );
        changes[1].expected_time = 99;
        assert!(
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || Ok(()))
                .is_err()
        );
        changes[1].expected_time = 100;
        changes[1].position = old;
        assert!(
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || Ok(()))
                .is_err()
        );
        changes[1].position = new;
        let valid_ticks = std::mem::replace(
            &mut changes[1].fluid_ticks,
            list(vec![tick("minecraft:water", 0, 0)]),
        );
        assert!(
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || Ok(()))
                .is_err()
        );
        changes[1].fluid_ticks = valid_ticks;
        let mut calls = 0;
        assert!(
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || {
                calls += 1;
                ensure!(calls < 3, "cancelled");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(
            plan.generated_chunks
                .iter()
                .map(|entry| &entry.document)
                .collect::<Vec<_>>(),
            documents.iter().collect::<Vec<_>>()
        );
        assert!(Arc::ptr_eq(
            &preview.chunks[&old].terrain,
            &original_runtime
        ));

        let prepared =
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || Ok(()))?;
        let stale =
            plan.prepare_captured_generation_timing(&dimension, &preview, &changes, || Ok(()))?;
        preview.chunks.get_mut(&old).unwrap().terrain = Arc::new((*original_runtime).clone());
        let (prepared, _) = match plan.begin_captured_generation_timing(&mut preview, prepared) {
            Ok(_) => panic!("changed preview was accepted"),
            Err(error) => error,
        };
        preview.chunks.get_mut(&old).unwrap().terrain = Arc::clone(&original_runtime);
        plan.generated_chunks[1].document.push(0);
        let (prepared, _) = match plan.begin_captured_generation_timing(&mut preview, prepared) {
            Ok(_) => panic!("changed candidate was accepted"),
            Err(error) => error,
        };
        plan.generated_chunks[1].document = documents[1].clone();
        let prepared = plan
            .begin_captured_generation_timing(&mut preview, prepared)
            .map_err(|(_, error)| error)?
            .cancel();
        assert_eq!(plan.generated_chunks[0].document, documents[0]);
        let retired = plan
            .begin_captured_generation_timing(&mut preview, prepared)
            .map_err(|(_, error)| error)?
            .commit();
        assert_eq!(retired.len(), 2);
        for (index, change) in changes.iter().enumerate() {
            let mut expected = nbt::read(&documents[index])?;
            *unique_treasure_field_mut(&mut expected.value, "LastUpdate")? = Tag::Long(change.time);
            *unique_treasure_field_mut(&mut expected.value, "block_ticks")? =
                change.block_ticks.clone();
            *unique_treasure_field_mut(&mut expected.value, "fluid_ticks")? =
                change.fluid_ticks.clone();
            assert_eq!(nbt::read(&plan.generated_chunks[index].document)?, expected);
            assert_eq!(*preview.chunks[&change.position].terrain.document, expected);
        }
        assert_eq!(
            plan.generated_chunks[0].source_nbt.as_deref(),
            Some(source_bytes.as_slice())
        );
        assert_eq!(
            plan.entity_chunks[0].source_nbt.as_deref(),
            Some(entities.as_slice())
        );
        assert_eq!(
            plan.poi_chunks[0].source_nbt.as_deref(),
            Some(poi.as_slice())
        );
        assert!(
            plan.begin_captured_generation_timing(&mut preview, stale)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn materialized_generation_keeps_saved_and_generated_inputs_separate() -> Result<()> {
        use native_world::loaded::{ChunkPos as RuntimePos, SavedBlockEntities};

        let dimension = DimensionId::parse("overworld")?;
        let old = ChunkPos { x: 0, z: 0 };
        let new = ChunkPos { x: 1, z: 0 };
        let tick = |id: &str, x: i32, delay: i32| {
            Tag::Compound(vec![
                ("i".into(), Tag::String(id.into())),
                ("x".into(), Tag::Int(x)),
                ("y".into(), Tag::Int(1)),
                ("z".into(), Tag::Int(0)),
                ("t".into(), Tag::Int(delay)),
                ("p".into(), Tag::Int(0)),
            ])
        };
        let entities = |id: &str| Tag::List {
            element_type: TagType::Compound,
            values: vec![Tag::Compound(vec![("id".into(), Tag::String(id.into()))])],
        };
        let add = |document: &mut NamedTag, key: &str, value| {
            let Tag::Compound(fields) = &mut document.value else {
                unreachable!()
            };
            fields.push((key.into(), value));
        };
        let mut source = editable_chunk(old.x);
        *unique_treasure_field_mut(&mut source.value, "Status")? =
            Tag::String("minecraft:spawn".into());
        add(
            &mut source,
            "block_ticks",
            Tag::List {
                element_type: TagType::Compound,
                values: vec![tick("minecraft:sand", 0, 7)],
            },
        );
        add(
            &mut source,
            "fluid_ticks",
            Tag::List {
                element_type: TagType::Compound,
                values: vec![tick("minecraft:water", 0, 8)],
            },
        );
        add(&mut source, "block_entities", entities("minecraft:chest"));
        let mut generated = editable_chunk(old.x);
        add(
            &mut generated,
            "block_ticks",
            Tag::List {
                element_type: TagType::Compound,
                values: vec![tick("minecraft:air", 0, 2)],
            },
        );
        add(
            &mut generated,
            "block_entities",
            entities("minecraft:furnace"),
        );
        let mut fresh = editable_chunk(new.x);
        add(
            &mut fresh,
            "fluid_ticks",
            Tag::List {
                element_type: TagType::Compound,
                values: vec![tick("minecraft:water", 16, 3)],
            },
        );
        let original_entities = entity_chunk(old.x, vec![]);
        let generated_entities = entity_chunk(
            old.x,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let original_poi = poi_document();
        let mut plan = WorldSavePlan::new();
        for (position, terrain, original) in [(old, &generated, Some(&source)), (new, &fresh, None)]
        {
            plan.generated_chunks.push(PlannedGeneratedChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: original.map(nbt::write).transpose()?,
                captured: true,
                document: nbt::write(terrain)?,
                region_timestamp_seconds: 7,
            });
            plan.entity_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: (position == old)
                    .then(|| nbt::write(&original_entities))
                    .transpose()?,
                replacement: (position == old)
                    .then(|| nbt::write(&generated_entities))
                    .transpose()?,
                region_timestamp_seconds: 7,
            });
            plan.poi_chunks.push(PlannedEntityChunk {
                dimension: dimension.clone(),
                position,
                source_nbt: (position == old)
                    .then(|| nbt::write(&original_poi))
                    .transpose()?,
                replacement: (position == old)
                    .then(|| nbt::write(&original_poi))
                    .transpose()?,
                region_timestamp_seconds: 7,
            });
        }
        let defaults = BTreeMap::from([(
            "minecraft:stone".to_owned(),
            BTreeMap::from([("example".to_owned(), "default".to_owned())]),
        )]);
        let mut calls = 0;
        let prepared = plan.materialize_captured_generated_chunks(&dimension, &defaults, || {
            calls += 1;
            Ok(())
        })?;
        let old_runtime = RuntimePos { x: 0, z: 0 };
        let new_runtime = RuntimePos { x: 1, z: 0 };
        assert_eq!(prepared.world.chunks.len(), 2);
        assert_eq!(
            prepared.world.block(0, 0, 0).unwrap().name,
            "minecraft:stone"
        );
        assert_eq!(
            prepared.world.block(16, 0, 0).unwrap().properties["example"],
            "default"
        );
        assert_eq!(
            prepared.world.saved_chunk_source(old_runtime),
            Some(nbt::fingerprint(&source)?)
        );
        assert!(prepared.world.saved_chunk_activation(old_runtime).is_some());
        assert_eq!(prepared.world.saved_chunk_source(new_runtime), None);
        assert_eq!(prepared.world.saved_chunk_activation(new_runtime), None);
        assert_eq!(prepared.world.saved_block_ticks[&old_runtime][0].delay, 7);
        assert_eq!(prepared.world.saved_fluid_ticks[&old_runtime][0].delay, 8);
        assert!(!prepared.world.saved_block_ticks.contains_key(&new_runtime));
        assert!(!prepared.world.saved_fluid_ticks.contains_key(&new_runtime));
        let decode = |data: &SavedBlockEntities| -> Result<Tag> {
            let SavedBlockEntities::Encoded(bytes) = data else {
                anyhow::bail!("expected encoded block entities")
            };
            Ok(nbt::read(bytes)?.value)
        };
        assert_eq!(
            decode(&prepared.world.saved_block_entities[&old_runtime])?,
            entities("minecraft:chest")
        );
        assert_eq!(
            decode(&prepared.world.live_block_entities[&old_runtime])?,
            entities("minecraft:furnace")
        );
        assert!(
            !prepared
                .world
                .saved_block_entities
                .contains_key(&new_runtime)
        );
        assert_eq!(
            prepared.world.live_block_entities[&new_runtime],
            SavedBlockEntities::Empty
        );
        let old_chunk = &prepared.chunks[&old];
        assert_eq!(old_chunk.terrain.document.as_ref(), &generated);
        assert_eq!(old_chunk.source_terrain.as_ref().unwrap().as_ref(), &source);
        assert_eq!(
            old_chunk
                .source_entities
                .as_ref()
                .unwrap()
                .document
                .as_ref(),
            &original_entities
        );
        assert_eq!(
            old_chunk.entities.as_ref().unwrap().document.as_ref(),
            &generated_entities
        );
        assert_eq!(
            old_chunk.source_poi.as_ref().unwrap().document.as_ref(),
            &original_poi
        );
        assert_eq!(
            old_chunk.poi.as_ref().unwrap().document.as_ref(),
            &original_poi
        );
        let new_chunk = &prepared.chunks[&new];
        assert_eq!(new_chunk.terrain.document.as_ref(), &fresh);
        assert!(new_chunk.source_terrain.is_none());
        assert!(new_chunk.source_entities.is_none() && new_chunk.entities.is_none());
        assert!(new_chunk.source_poi.is_none() && new_chunk.poi.is_none());

        assert!(
            plan.materialize_captured_generated_chunks(
                &DimensionId::parse("the_nether")?,
                &defaults,
                || Ok(())
            )
            .is_err()
        );
        for fail_at in 1..=calls {
            let mut attempt = 0;
            assert!(
                plan.materialize_captured_generated_chunks(&dimension, &defaults, || {
                    attempt += 1;
                    ensure!(attempt != fail_at, "cancelled");
                    Ok(())
                })
                .is_err(),
                "cancellation at check {fail_at} was ignored"
            );
        }
        let old_source = plan.generated_chunks[0].source_nbt.take();
        let mut wrong_position = source.clone();
        *unique_treasure_field_mut(&mut wrong_position.value, "xPos")? = Tag::Int(9);
        plan.generated_chunks[0].source_nbt = Some(nbt::write(&wrong_position)?);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_err()
        );
        let mut bad_block_entities = source.clone();
        *unique_treasure_field_mut(&mut bad_block_entities.value, "block_entities")? =
            Tag::String("invalid".into());
        plan.generated_chunks[0].source_nbt = Some(nbt::write(&bad_block_entities)?);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_err()
        );
        let mut bad_tick = source.clone();
        let Tag::List { values, .. } =
            unique_treasure_field_mut(&mut bad_tick.value, "block_ticks")?
        else {
            unreachable!()
        };
        let Tag::Compound(fields) = &mut values[0] else {
            unreachable!()
        };
        fields.push(("unknown".into(), Tag::Int(1)));
        plan.generated_chunks[0].source_nbt = Some(nbt::write(&bad_tick)?);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_err()
        );
        let mut bad_tick = source.clone();
        let Tag::List { values, .. } =
            unique_treasure_field_mut(&mut bad_tick.value, "fluid_ticks")?
        else {
            unreachable!()
        };
        *unique_treasure_field_mut(&mut values[0], "p")? = Tag::Int(4);
        plan.generated_chunks[0].source_nbt = Some(nbt::write(&bad_tick)?);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_err()
        );
        plan.generated_chunks[0].source_nbt = old_source;
        let entity_source = plan.entity_chunks[0].source_nbt.take();
        plan.entity_chunks[0].source_nbt = Some(nbt::write(&entity_chunk(9, vec![]))?);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_err()
        );
        plan.entity_chunks[0].source_nbt = entity_source;
        assert_eq!(plan.chunk_count(), 2);
        assert!(
            plan.materialize_captured_generated_chunks(&dimension, &defaults, || Ok(()))
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn captured_generated_batch_replaces_proto_and_rejects_stale_sources() -> Result<()> {
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld")?;
        let saved_pos = ChunkPos { x: 1, z: 0 };
        let new_pos = ChunkPos { x: 32, z: 0 };
        let mut source = editable_chunk(saved_pos.x);
        *unique_treasure_field_mut(&mut source.value, "Status")? =
            Tag::String("minecraft:biomes".into());
        store_record(&mut region, 1, 3, &source, 1001);
        fs::write(&region_path, &region)?;
        let settings_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&settings_dir)?;
        fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                    ),
                ]),
            })?,
        )?;
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone())?;
        let session = reader.session_guard().context("session missing")?;
        let capture = reader.capture_generation_context([saved_pos, new_pos])?;
        let saved_full = editable_chunk(saved_pos.x);
        let new_full = editable_chunk(new_pos.x);
        let saved_entities = entity_chunk(
            saved_pos.x,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let entries = || {
            [
                CapturedGeneratedChunk {
                    position: saved_pos,
                    source_terrain: Some(&source),
                    source_entities: None,
                    source_poi: None,
                    terrain: &saved_full,
                    entities: Some(&saved_entities),
                    poi: None,
                    region_timestamp_seconds: 17,
                },
                CapturedGeneratedChunk {
                    position: new_pos,
                    source_terrain: None,
                    source_entities: None,
                    source_poi: None,
                    terrain: &new_full,
                    entities: None,
                    poi: None,
                    region_timestamp_seconds: 18,
                },
            ]
        };
        let mut unbound = WorldSavePlan::new();
        assert!(
            unbound
                .add_captured_generated_chunks(dimension.clone(), &entries())
                .is_err()
        );
        assert_eq!(unbound.chunk_count(), 0);
        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&capture)?;
        let mut invalid = entries();
        invalid[1].source_terrain = Some(&new_full);
        assert!(
            plan.add_captured_generated_chunks(dimension.clone(), &invalid)
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        plan.add_captured_generated_chunks(dimension.clone(), &entries())?;
        assert_eq!(plan.chunk_count(), 2);
        let outputs = plan.decode_captured_generated_chunks(|| Ok(()))?;
        assert_eq!(outputs.len(), 2);
        let saved_output = outputs
            .iter()
            .find(|output| output.position == saved_pos)
            .unwrap();
        assert_eq!(saved_output.dimension, &dimension);
        assert_eq!(
            saved_output.source_terrain,
            Some(nbt::write(&source)?.as_slice())
        );
        assert!(saved_output.source_entities.is_none());
        assert!(saved_output.source_poi.is_none());
        assert_eq!(saved_output.terrain.document.as_ref(), &saved_full);
        assert_eq!(
            saved_output.entities.as_ref().unwrap().document.as_ref(),
            &saved_entities
        );
        assert!(saved_output.poi.is_none());
        let new_output = outputs
            .iter()
            .find(|output| output.position == new_pos)
            .unwrap();
        assert!(new_output.source_terrain.is_none());
        assert_eq!(new_output.terrain.document.as_ref(), &new_full);
        assert!(new_output.entities.is_none());
        assert!(new_output.poi.is_none());
        drop(outputs);
        let mut checks = 0;
        assert!(
            plan.decode_captured_generated_chunks(|| {
                checks += 1;
                ensure!(checks < 3, "cancelled");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 2);
        let sidecar = plan.poi_chunks.pop().unwrap();
        assert!(plan.decode_captured_generated_chunks(|| Ok(())).is_err());
        plan.poi_chunks.push(sidecar);
        plan.entity_chunks[0].region_timestamp_seconds += 1;
        assert!(plan.decode_captured_generated_chunks(|| Ok(())).is_err());
        plan.entity_chunks[0].region_timestamp_seconds -= 1;
        let encoded = std::mem::take(&mut plan.generated_chunks[0].document);
        assert!(plan.decode_captured_generated_chunks(|| Ok(())).is_err());
        plan.generated_chunks[0].document = encoded;
        assert!(
            plan.add_captured_generated_chunks(dimension.clone(), &entries())
                .is_err()
        );
        let mut changed = source.clone();
        let Tag::Compound(fields) = &mut changed.value else {
            unreachable!()
        };
        fields.push(("intervening".into(), Tag::Int(1)));
        store_record(&mut region, 1, 3, &changed, 1002);
        fs::write(&region_path, &region)?;
        let mut writer = session.acquire_write()?;
        assert!(writer.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        assert!(
            !world
                .path()
                .join("dimensions/minecraft/overworld/region/r.1.0.mca")
                .exists()
        );
        store_record(&mut region, 1, 3, &source, 1001);
        fs::write(&region_path, &region)?;
        let entity_dir = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&entity_dir)?;
        let entity_path = entity_dir.join("r.0.0.mca");
        let mut appeared = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut appeared, 1, 2, &entity_chunk(saved_pos.x, vec![]), 1);
        fs::write(&entity_path, &appeared)?;
        let mut sidecar_conflict = WorldSavePlan::new();
        sidecar_conflict.add_generation_context(&capture)?;
        sidecar_conflict.add_captured_generated_chunks(dimension.clone(), &entries())?;
        assert!(writer.write_plan(sidecar_conflict, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        assert_eq!(fs::read(&entity_path)?, appeared);
        fs::remove_file(&entity_path)?;

        let poi_dir = world.path().join("dimensions/minecraft/overworld/poi");
        fs::create_dir_all(&poi_dir)?;
        let poi_path = poi_dir.join("r.0.0.mca");
        let mut appeared_poi = poi_document();
        let Tag::Compound(record) = &mut poi_records_mut(&mut appeared_poi)[0] else {
            unreachable!()
        };
        record
            .iter_mut()
            .find(|(name, _)| name.matches("pos"))
            .unwrap()
            .1 = Tag::IntArray(vec![16, 0, 0]);
        let mut poi_region = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut poi_region, 1, 2, &appeared_poi, 1);
        fs::write(&poi_path, &poi_region)?;
        let mut poi_conflict = WorldSavePlan::new();
        poi_conflict.add_generation_context(&capture)?;
        poi_conflict.add_captured_generated_chunks(dimension.clone(), &entries())?;
        assert!(writer.write_plan(poi_conflict, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path)?, region);
        assert_eq!(fs::read(&poi_path)?, poi_region);
        fs::remove_file(&poi_path)?;

        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&capture)?;
        plan.add_captured_generated_chunks(dimension.clone(), &entries())?;
        let result = writer.write_plan(plan, |_, _| Ok(()))?;
        assert!(!result.backup_directory.as_os_str().is_empty());
        drop(writer);
        let mut check = crate::world::WorldReader::open(world.path(), dimension)?;
        assert_eq!(
            *check
                .read_chunk(saved_pos.x, saved_pos.z)?
                .unwrap()
                .document,
            saved_full
        );
        assert_eq!(
            *check.read_chunk(new_pos.x, new_pos.z)?.unwrap().document,
            new_full
        );
        assert_eq!(
            *check
                .read_entity_chunk(saved_pos.x, saved_pos.z)?
                .unwrap()
                .document,
            saved_entities
        );
        assert!(check.read_entity_chunk(new_pos.x, new_pos.z)?.is_none());
        Ok(())
    }

    #[test]
    fn captured_generated_batch_rejects_known_cross_chunk_uuid_conflicts() -> Result<()> {
        let world = test_world();
        let (region_path, mut original_region, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld")?;
        let positions = [2, 32, 33, 34].map(|x| ChunkPos { x, z: 0 });
        let settings_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&settings_dir)?;
        fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                    ),
                ]),
            })?,
        )?;
        let entity = |uuid: i32| {
            Tag::Compound(vec![
                ("id".into(), Tag::String("minecraft:pig".into())),
                ("UUID".into(), Tag::IntArray(vec![0, 0, 0, uuid])),
            ])
        };
        let mut proto_entity = entity(5);
        let Tag::Compound(fields) = &mut proto_entity else {
            unreachable!()
        };
        fields.push((
            "Passengers".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![entity(4)],
            },
        ));
        let mut proto = editable_chunk(1);
        *unique_treasure_field_mut(&mut proto.value, "Status")? =
            Tag::String("minecraft:biomes".into());
        let Tag::Compound(fields) = &mut proto.value else {
            unreachable!()
        };
        fields.push((
            "entities".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![proto_entity.clone()],
            },
        ));
        store_record(&mut original_region, 1, 3, &proto, 1001);
        let mut full_neighbor = editable_chunk(0);
        let Tag::Compound(fields) = &mut full_neighbor.value else {
            unreachable!()
        };
        fields.push(("entities".into(), Tag::Int(123)));
        store_record(&mut original_region, 0, 2, &full_neighbor, 1000);
        fs::write(&region_path, &original_region)?;
        let existing = entity_chunk(2, vec![entity(1)]);
        let entity_dir = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir_all(&entity_dir)?;
        let entity_path = entity_dir.join("r.0.0.mca");
        let mut region = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut region, 2, 2, &existing, 1);
        fs::write(&entity_path, &region)?;
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone())?;
        let session = reader.session_guard().context("session missing")?;
        let proto_pos = ChunkPos { x: 1, z: 0 };
        let capture = reader.capture_generation_context(
            positions
                .into_iter()
                .chain([proto_pos, ChunkPos { x: 0, z: 0 }]),
        )?;
        let identities = capture.capture_entity_identities_checked(|| Ok(()))?;
        assert_eq!(
            identities.ids(),
            &BTreeSet::from([[0, 0, 0, 1], [0, 0, 0, 4], [0, 0, 0, 5]])
        );
        assert!(identities.is_current_for(&capture));
        assert!(identities.covers([proto_pos, positions[0]]));
        assert!(!identities.covers([ChunkPos { x: 99, z: 0 }]));
        let terrain_a = editable_chunk(32);
        let terrain_b = editable_chunk(33);
        let terrain_c = editable_chunk(34);
        let conflicts_existing = entity_chunk(32, vec![entity(1)]);
        let conflicts_proto = entity_chunk(32, vec![entity(4)]);
        let entities_a = entity_chunk(32, vec![entity(2)]);
        let entities_b = entity_chunk(33, vec![entity(3)]);
        let duplicate_b = entity_chunk(33, vec![entity(2)]);
        let duplicate_c = entity_chunk(34, vec![entity(2)]);
        fn entry<'a>(
            position: ChunkPos,
            terrain: &'a NamedTag,
            entities: &'a NamedTag,
        ) -> CapturedGeneratedChunk<'a> {
            CapturedGeneratedChunk {
                position,
                source_terrain: None,
                source_entities: None,
                source_poi: None,
                terrain,
                entities: Some(entities),
                poi: None,
                region_timestamp_seconds: 1,
            }
        }
        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&capture)?;
        assert!(
            plan.add_captured_generated_chunks(
                dimension.clone(),
                &[entry(positions[1], &terrain_a, &conflicts_existing),]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        let error = plan
            .add_captured_generated_chunks(
                dimension.clone(),
                &[entry(positions[1], &terrain_a, &conflicts_proto)],
            )
            .err()
            .context("protochunk passenger UUID conflict was accepted")?;
        assert!(format!("{error:#}").contains("entity identities conflict"));
        assert_eq!(plan.chunk_count(), 0);
        assert!(
            plan.add_captured_generated_chunks(
                dimension.clone(),
                &[
                    entry(positions[1], &terrain_a, &entities_a),
                    entry(positions[2], &terrain_b, &duplicate_b),
                ]
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        let proto_full = editable_chunk(1);
        let proto_entities = entity_chunk(1, vec![proto_entity]);
        let mut converted = WorldSavePlan::new();
        converted.add_generation_context(&capture)?;
        converted.add_captured_generated_chunks(
            dimension.clone(),
            &[CapturedGeneratedChunk {
                position: proto_pos,
                source_terrain: Some(&proto),
                source_entities: None,
                source_poi: None,
                terrain: &proto_full,
                entities: Some(&proto_entities),
                poi: None,
                region_timestamp_seconds: 1,
            }],
        )?;
        plan.add_captured_generated_chunks(
            dimension.clone(),
            &[
                entry(positions[1], &terrain_a, &entities_a),
                entry(positions[2], &terrain_b, &entities_b),
            ],
        )?;
        plan.add_generated_chunk(
            dimension.clone(),
            positions[3],
            &terrain_c,
            Some(&duplicate_c),
            None,
            1,
        )?;
        let mut writer = session.acquire_write()?;
        let error = writer
            .write_plan(plan, |_, _| Ok(()))
            .err()
            .context("UUID conflict was accepted")?;
        assert!(format!("{error:#}").contains("entity identities conflict"));
        assert_eq!(fs::read(&region_path)?, original_region);
        assert_eq!(fs::read(&entity_path)?, region);
        assert!(
            !world
                .path()
                .join("dimensions/minecraft/overworld/region/r.1.0.mca")
                .exists()
        );
        let mut valid = WorldSavePlan::new();
        valid.add_generation_context(&capture)?;
        valid.add_captured_generated_chunks(
            dimension,
            &[
                entry(positions[1], &terrain_a, &entities_a),
                entry(positions[2], &terrain_b, &entities_b),
            ],
        )?;
        writer.write_plan(valid, |_, _| Ok(()))?;
        Ok(())
    }

    #[test]
    fn captured_entity_identity_cache_keeps_snapshot_and_deferred_errors() -> Result<()> {
        let dimension = DimensionId::parse("overworld")?;
        let position = ChunkPos { x: 0, z: 0 };
        let entity =
            |uuid| Tag::Compound(vec![("UUID".into(), Tag::IntArray(vec![0, 0, 0, uuid]))]);
        let mut proto = editable_chunk(0);
        *unique_treasure_field_mut(&mut proto.value, "Status")? =
            Tag::String("minecraft:biomes".into());
        let Tag::Compound(fields) = &mut proto.value else {
            unreachable!()
        };
        fields.push((
            "entities".into(),
            Tag::List {
                element_type: TagType::Compound,
                values: vec![entity(1)],
            },
        ));
        let captured = PlannedGenerationDependency::capture(
            dimension.clone(),
            RegionKind::Blocks,
            position,
            Some(&proto),
        )?;
        let Tag::Compound(fields) = &mut proto.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(name, _)| name.matches("entities"))
            .unwrap()
            .1 = Tag::List {
            element_type: TagType::Compound,
            values: vec![entity(2)],
        };
        let planned_entity = |uuid| -> Result<PlannedEntityChunk> {
            Ok(PlannedEntityChunk {
                dimension: dimension.clone(),
                position: ChunkPos { x: 1, z: 0 },
                source_nbt: None,
                replacement: Some(nbt::write(&entity_chunk(1, vec![entity(uuid)]))?),
                region_timestamp_seconds: 0,
            })
        };
        assert!(
            validate_known_generation_entity_identities(
                &dimension,
                std::slice::from_ref(&captured),
                std::iter::empty(),
                &[planned_entity(1)?]
            )
            .is_err()
        );
        validate_known_generation_entity_identities(
            &dimension,
            std::slice::from_ref(&captured),
            std::iter::empty(),
            &[planned_entity(2)?],
        )?;

        let Tag::Compound(fields) = &mut proto.value else {
            unreachable!()
        };
        fields.push(("entities".into(), Tag::Int(7)));
        let ambiguous = PlannedGenerationDependency::capture(
            dimension.clone(),
            RegionKind::Blocks,
            position,
            Some(&proto),
        )?;
        assert!(
            validate_known_generation_entity_identities(
                &dimension,
                std::slice::from_ref(&ambiguous),
                std::iter::empty(),
                std::iter::empty()
            )
            .is_err()
        );
        let replacement = PlannedGeneratedChunk {
            dimension: dimension.clone(),
            position,
            source_nbt: None,
            captured: true,
            document: nbt::write(&editable_chunk(0))?,
            region_timestamp_seconds: 0,
        };
        validate_known_generation_entity_identities(
            &dimension,
            &[ambiguous],
            &[replacement],
            std::iter::empty(),
        )?;
        Ok(())
    }

    #[test]
    #[ignore = "manual captured-entity identity scan performance measurement"]
    fn captured_entity_identity_scan_performance() -> Result<()> {
        let dimension = DimensionId::parse("overworld")?;
        let mut dependencies = Vec::new();
        for x in 0..256 {
            let mut document = editable_chunk(x);
            if x % 2 == 0 {
                *unique_treasure_field_mut(&mut document.value, "Status")? =
                    Tag::String("minecraft:biomes".into());
            }
            let Tag::Compound(fields) = &mut document.value else {
                unreachable!()
            };
            fields.push(("example:payload".into(), Tag::ByteArray(vec![0; 32 * 1024])));
            if x % 2 == 0 {
                fields.push((
                    "entities".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![(
                            "UUID".into(),
                            Tag::IntArray(vec![0, 0, 0, x]),
                        )])],
                    },
                ));
            }
            dependencies.push(PlannedGenerationDependency::capture(
                dimension.clone(),
                RegionKind::Blocks,
                ChunkPos { x, z: 0 },
                Some(&document),
            )?);
        }
        let iterations = 25;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            validate_known_generation_entity_identities(
                &dimension,
                std::hint::black_box(&dependencies),
                std::iter::empty::<&PlannedGeneratedChunk>(),
                std::iter::empty::<&PlannedEntityChunk>(),
            )?;
        }
        eprintln!(
            "captured identity scan: {iterations} iterations, 256 chunks, 32 KiB payload each: {:?}",
            start.elapsed()
        );
        Ok(())
    }

    #[test]
    fn generated_chunks_are_added_with_sidecars_across_regions() {
        let world = test_world();
        let (region, original, external) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let first = ChunkPos { x: 3, z: 0 };
        let second = ChunkPos { x: 32, z: 0 };
        let terrain = editable_chunk(first.x);
        let far_terrain = editable_chunk(second.x);
        let entities = entity_chunk(
            first.x,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let mut poi = poi_document();
        let Tag::Compound(record) = &mut poi_records_mut(&mut poi)[0] else {
            panic!()
        };
        record
            .iter_mut()
            .find(|(key, _)| key.matches("pos"))
            .unwrap()
            .1 = Tag::IntArray(vec![48, 0, 0]);
        let mut plan = WorldSavePlan::new();
        assert!(
            plan.add_generated_chunk(
                dimension.clone(),
                first,
                &terrain,
                Some(&entity_chunk(4, vec![])),
                Some(&poi),
                10,
            )
            .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        assert_eq!(plan.poi_chunk_count(), 0);
        plan.add_generated_chunk(
            dimension.clone(),
            first,
            &terrain,
            Some(&entities),
            Some(&poi),
            10,
        )
        .unwrap();
        plan.add_generated_chunk(dimension.clone(), second, &far_terrain, None, None, 11)
            .unwrap();
        assert_eq!(plan.chunk_count(), 2);
        assert!(
            plan.add_generated_chunk(dimension.clone(), first, &terrain, None, None, 12)
                .is_err()
        );
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert_eq!(result.region_paths.len(), 2);
        assert_eq!(result.entity_region_paths.len(), 1);
        assert_eq!(result.poi_region_paths.len(), 1);
        assert_eq!(
            fs::read(result.backup_directory.join("region-0/r.0.0.mca")).unwrap(),
            original
        );
        assert_eq!(
            fs::read(region.parent().unwrap().join("c.2.0.mcc")).unwrap(),
            external
        );
        let mut reader = crate::world::WorldReader::open(world.path(), dimension).unwrap();
        assert_eq!(*reader.read_chunk(3, 0).unwrap().unwrap().document, terrain);
        assert_eq!(
            *reader.read_chunk(32, 0).unwrap().unwrap().document,
            far_terrain
        );
        assert_eq!(
            *reader.read_entity_chunk(3, 0).unwrap().unwrap().document,
            entities
        );
        assert_eq!(*reader.read_poi_chunk(3, 0).unwrap().unwrap().document, poi);
        assert!(reader.read_entity_chunk(32, 0).unwrap().is_none());
        assert!(reader.read_poi_chunk(32, 0).unwrap().is_none());
    }

    #[test]
    fn generated_chunk_conflicts_abort_the_whole_save() {
        let world = test_world();
        let (region, original, external) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let sidecar_dir = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir(&sidecar_dir).unwrap();
        let sidecar_path = sidecar_dir.join("r.0.0.mca");
        let mut sidecar = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut sidecar, 3, 2, &entity_chunk(3, vec![]), 1);
        fs::write(&sidecar_path, &sidecar).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        for conflict in [ChunkPos { x: 0, z: 0 }, ChunkPos { x: 3, z: 0 }] {
            let mut plan = WorldSavePlan::new();
            plan.add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 32, z: 0 },
                &editable_chunk(32),
                None,
                None,
                1,
            )
            .unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                conflict,
                &editable_chunk(conflict.x),
                None,
                None,
                1,
            )
            .unwrap();
            assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
            assert_eq!(fs::read(&region).unwrap(), original);
            assert_eq!(fs::read(&sidecar_path).unwrap(), sidecar);
            assert_eq!(
                fs::read(region.parent().unwrap().join("c.2.0.mcc")).unwrap(),
                external
            );
            assert!(!region.parent().unwrap().join("r.1.0.mca").exists());
        }
    }

    #[test]
    fn generated_chunk_creates_a_missing_terrain_directory() {
        let world = test_world();
        let (region, _, _) = fixture(world.path());
        let directory = region.parent().unwrap();
        fs::remove_file(directory.join("c.2.0.mcc")).unwrap();
        fs::remove_file(&region).unwrap();
        fs::remove_dir(directory).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let position = ChunkPos { x: 0, z: 0 };
        let terrain = editable_chunk(0);
        let mut plan = WorldSavePlan::new();
        plan.add_generated_chunk(dimension.clone(), position, &terrain, None, None, 123)
            .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let mut reader = crate::world::WorldReader::open(world.path(), dimension).unwrap();
        assert_eq!(*reader.read_chunk(0, 0).unwrap().unwrap().document, terrain);
    }

    #[test]
    fn generated_region_batch_is_atomic_and_preserves_sidecars() {
        let world = test_world();
        fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let first = ChunkPos { x: 3, z: 0 };
        let second = ChunkPos { x: 32, z: 0 };
        let mut plan = WorldSavePlan::new();
        let mut orphan = FreshRegionDraft::new(FreshRegionKind::Entities, 0, 0);
        orphan.add(first, &entity_chunk(3, vec![]), 4).unwrap();
        assert!(
            plan.add_generated_regions(dimension.clone(), [orphan])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 0);
        assert_eq!(plan.poi_chunk_count(), 0);

        let mut terrain_a = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        let mut terrain_b = FreshRegionDraft::new(FreshRegionKind::Terrain, 1, 0);
        let mut entities = FreshRegionDraft::new(FreshRegionKind::Entities, 0, 0);
        let mut poi = FreshRegionDraft::new(FreshRegionKind::Poi, 0, 0);
        let first_terrain = editable_chunk(3);
        let second_terrain = editable_chunk(32);
        let entity = entity_chunk(
            3,
            vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:pig".into()),
            )])],
        );
        let mut poi_doc = poi_document();
        let Tag::Compound(record) = &mut poi_records_mut(&mut poi_doc)[0] else {
            panic!()
        };
        record
            .iter_mut()
            .find(|(name, _)| name.matches("pos"))
            .unwrap()
            .1 = Tag::IntArray(vec![48, 0, 0]);
        terrain_a.add(first, &first_terrain, 10).unwrap();
        terrain_b.add(second, &second_terrain, 11).unwrap();
        entities.add(first, &entity, 12).unwrap();
        poi.add(first, &poi_doc, 13).unwrap();
        plan.add_generated_regions(dimension.clone(), [poi, terrain_b, entities, terrain_a])
            .unwrap();
        assert_eq!(plan.chunk_count(), 2);
        assert_eq!(plan.poi_chunk_count(), 2);
        let mut duplicate = FreshRegionDraft::new(FreshRegionKind::Terrain, 0, 0);
        duplicate.add(first, &first_terrain, 15).unwrap();
        assert!(
            plan.add_generated_regions(dimension.clone(), [duplicate])
                .is_err()
        );
        assert_eq!(plan.chunk_count(), 2);
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        let mut reader = crate::world::WorldReader::open(world.path(), dimension).unwrap();
        assert_eq!(
            *reader.read_chunk(3, 0).unwrap().unwrap().document,
            first_terrain
        );
        assert_eq!(
            *reader.read_chunk(32, 0).unwrap().unwrap().document,
            second_terrain
        );
        assert_eq!(
            *reader.read_entity_chunk(3, 0).unwrap().unwrap().document,
            entity
        );
        assert_eq!(
            *reader.read_poi_chunk(3, 0).unwrap().unwrap().document,
            poi_doc
        );
        assert!(reader.read_entity_chunk(32, 0).unwrap().is_none());
        assert!(reader.read_poi_chunk(32, 0).unwrap().is_none());
    }

    #[test]
    fn generation_dependencies_preserve_existing_neighbors_and_reject_stale_inputs() {
        let world = test_world();
        let (region, original, external) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let neighbor = ChunkPos { x: 1, z: 0 };
        let generated = ChunkPos { x: 32, z: 0 };
        let source = chunk(1, "neighbor");
        let make_plan = || {
            let mut plan = WorldSavePlan::new();
            plan.add_generation_dependency(
                dimension.clone(),
                FreshRegionKind::Terrain,
                neighbor,
                Some(&source),
            )
            .unwrap();
            plan.add_generation_dependency(
                dimension.clone(),
                FreshRegionKind::Entities,
                neighbor,
                None,
            )
            .unwrap();
            plan.add_generation_dependency(dimension.clone(), FreshRegionKind::Poi, neighbor, None)
                .unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                generated,
                &editable_chunk(32),
                None,
                None,
                5,
            )
            .unwrap();
            plan
        };
        let stale = make_plan();
        let mut changed = original.clone();
        store_record(&mut changed, 1, 3, &chunk(1, "changed"), 77);
        fs::write(&region, &changed).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(stale, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region).unwrap(), changed);
        assert!(!region.parent().unwrap().join("r.1.0.mca").exists());
        fs::write(&region, &original).unwrap();
        let result = guard.write_plan(make_plan(), |_, _| Ok(())).unwrap();
        assert_eq!(result.region_paths.len(), 1);
        assert_eq!(fs::read(&region).unwrap(), original);
        assert_eq!(
            fs::read(region.parent().unwrap().join("c.2.0.mcc")).unwrap(),
            external
        );
        let mut reader = crate::world::WorldReader::open(world.path(), dimension).unwrap();
        assert_eq!(*reader.read_chunk(1, 0).unwrap().unwrap().document, source);
        assert_eq!(
            *reader.read_chunk(32, 0).unwrap().unwrap().document,
            editable_chunk(32)
        );
    }

    #[test]
    fn partial_generation_neighbors_are_preserved_and_guarded() {
        let world = test_world();
        let (region, mut bytes, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let neighbor = ChunkPos { x: 1, z: 0 };
        let mut source = chunk(1, "partial");
        for name in [
            "empty",
            "structure_starts",
            "structure_references",
            "biomes",
            "terrain",
            "features",
            "initialize_light",
            "light",
            "spawn",
        ] {
            let Tag::Compound(fields) = &mut source.value else {
                unreachable!()
            };
            fields
                .iter_mut()
                .find(|(key, _)| key.matches("Status"))
                .unwrap()
                .1 = Tag::String(format!("minecraft:{name}").as_str().into());
            assert!(
                validate_generation_chunk(&source.value, 1, 0).is_ok(),
                "{name}"
            );
            assert!(validate_chunk(&source.value, 1, 0).is_err(), "{name}");
        }
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("Status"))
            .unwrap()
            .1 = Tag::String("example:unknown".into());
        assert!(validate_generation_chunk(&source.value, 1, 0).is_err());
        let Tag::Compound(fields) = &mut source.value else {
            unreachable!()
        };
        fields
            .iter_mut()
            .find(|(key, _)| key.matches("Status"))
            .unwrap()
            .1 = Tag::String("minecraft:features".into());
        store_record(&mut bytes, 1, 3, &source, 77);
        fs::write(&region, &bytes).unwrap();
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        let captured = reader.capture_generation_sources([neighbor]).unwrap();
        assert_eq!(
            *captured.chunks()[&neighbor]
                .terrain
                .as_ref()
                .unwrap()
                .document,
            source
        );
        let make_plan = || {
            let mut plan = WorldSavePlan::new();
            plan.add_generation_sources(&captured).unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 3, z: 0 },
                &editable_chunk(3),
                None,
                None,
                8,
            )
            .unwrap();
            plan
        };
        let mut changed = bytes.clone();
        store_record(&mut changed, 1, 3, &chunk(1, "changed"), 77);
        fs::write(&region, &changed).unwrap();
        let mut guard = captured.session_guard().acquire_write().unwrap();
        assert!(guard.write_plan(make_plan(), |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region).unwrap(), changed);
        fs::write(&region, &bytes).unwrap();
        guard.write_plan(make_plan(), |_, _| Ok(())).unwrap();
        drop(guard);
        assert_eq!(*reader.read_chunk(1, 0).unwrap().unwrap().document, source);
        assert!(reader.read_chunk(3, 0).unwrap().is_some());
    }

    #[test]
    fn generation_dependencies_work_in_modified_and_missing_regions() {
        let world = test_world();
        let (region, _, _) = fixture(world.path());
        let overworld = DimensionId::parse("overworld").unwrap();
        let nether = DimensionId::parse("the_nether").unwrap();
        fs::create_dir_all(world.path().join("dimensions/minecraft/the_nether")).unwrap();
        let source = chunk(1, "neighbor");
        let mut plan = WorldSavePlan::new();
        plan.add_generation_dependency(
            overworld.clone(),
            FreshRegionKind::Terrain,
            ChunkPos { x: 1, z: 0 },
            Some(&source),
        )
        .unwrap();
        plan.add_generation_dependency(
            nether,
            FreshRegionKind::Terrain,
            ChunkPos { x: 0, z: 0 },
            None,
        )
        .unwrap();
        plan.add_generation_dependency(
            overworld.clone(),
            FreshRegionKind::Terrain,
            ChunkPos { x: 96, z: 0 },
            None,
        )
        .unwrap();
        plan.add_generated_chunk(
            overworld.clone(),
            ChunkPos { x: 3, z: 0 },
            &editable_chunk(3),
            None,
            None,
            8,
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        guard.write_plan(plan, |_, _| Ok(())).unwrap();
        assert!(
            !world
                .path()
                .join("dimensions/minecraft/the_nether/region")
                .exists()
        );
        assert!(!region.parent().unwrap().join("r.3.0.mca").exists());
        let mut reader = crate::world::WorldReader::open(world.path(), overworld).unwrap();
        assert_eq!(*reader.read_chunk(1, 0).unwrap().unwrap().document, source);
        assert!(reader.read_chunk(3, 0).unwrap().is_some());
    }

    #[test]
    fn generation_dependency_conflicting_with_a_planned_change_is_rejected() {
        let world = test_world();
        let (region, original, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_generation_dependency(
            dimension.clone(),
            FreshRegionKind::Terrain,
            ChunkPos { x: 3, z: 0 },
            Some(&chunk(3, "other")),
        )
        .unwrap();
        plan.add_generated_chunk(
            dimension,
            ChunkPos { x: 3, z: 0 },
            &editable_chunk(3),
            None,
            None,
            8,
        )
        .unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(region).unwrap(), original);
    }

    #[test]
    fn generation_dependency_rejects_a_previously_absent_chunk() {
        let world = test_world();
        let (region, original, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_generation_dependency(
            dimension.clone(),
            FreshRegionKind::Terrain,
            ChunkPos { x: 96, z: 0 },
            None,
        )
        .unwrap();
        plan.add_generated_chunk(
            dimension,
            ChunkPos { x: 3, z: 0 },
            &editable_chunk(3),
            None,
            None,
            8,
        )
        .unwrap();
        let mut appeared = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut appeared, 0, 2, &chunk(96, "new"), 7);
        let new_region = region.parent().unwrap().join("r.3.0.mca");
        fs::write(&new_region, &appeared).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(region).unwrap(), original);
        assert_eq!(fs::read(new_region).unwrap(), appeared);
    }

    #[test]
    fn generation_dependencies_detect_changed_entity_and_poi_sources() {
        let world = test_world();
        let (terrain, original, _) = fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let position = ChunkPos { x: 1, z: 0 };
        let entities_dir = world.path().join("dimensions/minecraft/overworld/entities");
        let poi_dir = world.path().join("dimensions/minecraft/overworld/poi");
        fs::create_dir(&entities_dir).unwrap();
        fs::create_dir(&poi_dir).unwrap();
        let entity = entity_chunk(1, vec![]);
        let mut poi = poi_document();
        let Tag::Compound(record) = &mut poi_records_mut(&mut poi)[0] else {
            panic!()
        };
        record
            .iter_mut()
            .find(|(name, _)| name.matches("pos"))
            .unwrap()
            .1 = Tag::IntArray(vec![16, 0, 0]);
        let mut entity_region = vec![0; 3 * SECTOR_SIZE as usize];
        let mut poi_region = vec![0; 3 * SECTOR_SIZE as usize];
        store_record(&mut entity_region, 1, 2, &entity, 1);
        store_record(&mut poi_region, 1, 2, &poi, 1);
        let entity_path = entities_dir.join("r.0.0.mca");
        let poi_path = poi_dir.join("r.0.0.mca");
        fs::write(&entity_path, &entity_region).unwrap();
        fs::write(&poi_path, &poi_region).unwrap();
        let make_plan = || {
            let mut plan = WorldSavePlan::new();
            plan.add_generation_dependency(
                dimension.clone(),
                FreshRegionKind::Entities,
                position,
                Some(&entity),
            )
            .unwrap();
            plan.add_generation_dependency(
                dimension.clone(),
                FreshRegionKind::Poi,
                position,
                Some(&poi),
            )
            .unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 32, z: 0 },
                &editable_chunk(32),
                None,
                None,
                1,
            )
            .unwrap();
            plan
        };
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let mut changed_entity = entity_region.clone();
        store_record(
            &mut changed_entity,
            1,
            2,
            &entity_chunk(
                1,
                vec![Tag::Compound(vec![(
                    "id".into(),
                    Tag::String("minecraft:pig".into()),
                )])],
            ),
            2,
        );
        fs::write(&entity_path, &changed_entity).unwrap();
        assert!(guard.write_plan(make_plan(), |_, _| Ok(())).is_err());
        assert!(!terrain.parent().unwrap().join("r.1.0.mca").exists());
        fs::write(&entity_path, &entity_region).unwrap();
        let mut changed_poi_doc = poi.clone();
        let Tag::Compound(record) = &mut poi_records_mut(&mut changed_poi_doc)[0] else {
            panic!()
        };
        record
            .iter_mut()
            .find(|(name, _)| name.matches("free_tickets"))
            .unwrap()
            .1 = Tag::Int(0);
        let mut changed_poi = poi_region.clone();
        store_record(&mut changed_poi, 1, 2, &changed_poi_doc, 2);
        fs::write(&poi_path, &changed_poi).unwrap();
        assert!(guard.write_plan(make_plan(), |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&terrain).unwrap(), original);
        assert!(!terrain.parent().unwrap().join("r.1.0.mca").exists());
        fs::write(&poi_path, &poi_region).unwrap();
        guard.write_plan(make_plan(), |_, _| Ok(())).unwrap();
        assert_eq!(fs::read(entity_path).unwrap(), entity_region);
        assert_eq!(fs::read(poi_path).unwrap(), poi_region);
    }

    #[test]
    fn generation_settings_capture_protects_generated_chunk_transaction() {
        let world = test_world();
        let (region_path, original_region, _) = fixture(world.path());
        let directory = world.path().join("data/minecraft");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("world_gen_settings.dat");
        let settings = |structures: bool| NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![
                        ("seed".into(), Tag::Long(42)),
                        ("generate_features".into(), Tag::Byte(i8::from(structures))),
                    ]),
                ),
            ]),
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&settings(true)).unwrap())
            .unwrap();
        let original = gzip.finish().unwrap();
        fs::write(&path, &original).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        let session = reader.session_guard().unwrap();
        let captured = session.capture_generation_settings().unwrap();
        assert_eq!(captured.seed(), 42);
        assert_eq!(captured.document(), &settings(true));
        let sources = reader
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        let make_plan = || {
            let mut plan = WorldSavePlan::new();
            plan.require_generation_settings(&captured).unwrap();
            plan.add_generation_sources(&sources).unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 3, z: 0 },
                &editable_chunk(3),
                None,
                None,
                1,
            )
            .unwrap();
            plan
        };
        let mut duplicate = WorldSavePlan::new();
        duplicate.require_generation_settings(&captured).unwrap();
        assert!(duplicate.require_generation_settings(&captured).is_err());
        fs::write(&path, nbt::write(&settings(false)).unwrap()).unwrap();
        let mut writer = session.acquire_write().unwrap();
        assert!(session.capture_generation_settings().is_err());
        let error = writer.write_plan(make_plan(), |_, _| Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("settings changed after capture"));
        assert_eq!(fs::read(&region_path).unwrap(), original_region);
        fs::write(&path, &original).unwrap();
        let result = writer.write_plan(make_plan(), |_, _| Ok(())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            fs::read(
                result
                    .backup_directory
                    .join("world-data/world_gen_settings.dat")
            )
            .unwrap(),
            original
        );
        drop(writer);
        assert!(reader.read_chunk(3, 0).unwrap().is_some());
    }

    #[test]
    fn generation_settings_reject_invalid_documents_and_other_sessions() {
        let first = test_world();
        fixture(first.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut reader =
            crate::world::WorldReader::open_for_session(first.path(), dimension.clone()).unwrap();
        let session = reader.session_guard().unwrap();
        assert!(session.capture_generation_settings().is_err());
        let directory = first.path().join("data/minecraft");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("world_gen_settings.dat");
        fs::write(&path, b"bad nbt").unwrap();
        assert!(session.capture_generation_settings().is_err());
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        fs::write(&path, nbt::write(&settings).unwrap()).unwrap();
        let captured = session.capture_generation_settings().unwrap();
        let other = test_world();
        fixture(other.path());
        let mut other_reader =
            crate::world::WorldReader::open_for_session(other.path(), dimension).unwrap();
        let other_sources = other_reader
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        let mut plan = WorldSavePlan::new();
        plan.require_generation_settings(&captured).unwrap();
        assert!(plan.add_generation_sources(&other_sources).is_err());
        assert!(plan.generation_dependencies.is_empty());
        let mut plan = WorldSavePlan::new();
        plan.add_generation_sources(&other_sources).unwrap();
        assert!(plan.require_generation_settings(&captured).is_err());
        assert!(plan.generation_settings.is_none());
        assert!(
            reader
                .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
                .is_ok()
        );
    }

    #[test]
    fn generation_inputs_capture_and_save_as_one_coherent_set() {
        let world = test_world();
        let (region_path, original_region, _) = fixture(world.path());
        let directory = world.path().join("data/minecraft");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("world_gen_settings.dat");
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(-42))]),
                ),
            ]),
        };
        let original_settings = nbt::write(&settings).unwrap();
        fs::write(&path, &original_settings).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut unlocked =
            crate::world::WorldReader::open(world.path(), dimension.clone()).unwrap();
        assert!(
            unlocked
                .capture_generation_inputs([ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        drop(unlocked);
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        let session = reader.session_guard().unwrap();
        let writer = session.acquire_write().unwrap();
        assert!(
            reader
                .capture_generation_inputs([ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        drop(writer);
        assert!(reader.capture_generation_inputs([]).is_err());
        let positions = [ChunkPos { x: 1, z: 0 }, ChunkPos { x: 4, z: 0 }];
        let inputs = reader.capture_generation_inputs(positions).unwrap();
        assert_eq!(inputs.settings().seed(), -42);
        assert_eq!(inputs.settings().document(), &settings);
        assert!(inputs.sources().chunks()[&positions[0]].terrain.is_some());
        assert!(inputs.sources().chunks()[&positions[1]].terrain.is_none());
        let mut duplicate = WorldSavePlan::new();
        duplicate.add_generation_sources(inputs.sources()).unwrap();
        assert!(duplicate.add_generation_inputs(&inputs).is_err());
        assert_eq!(duplicate.generation_dependencies.len(), 6);
        assert!(duplicate.generation_settings.is_none());
        let other = test_world();
        fixture(other.path());
        let mut other_reader =
            crate::world::WorldReader::open_for_session(other.path(), dimension.clone()).unwrap();
        let other_sources = other_reader
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        let mut different_session = WorldSavePlan::new();
        different_session
            .add_generation_sources(&other_sources)
            .unwrap();
        assert!(different_session.add_generation_inputs(&inputs).is_err());
        assert_eq!(different_session.generation_dependencies.len(), 3);
        assert!(different_session.generation_settings.is_none());
        let make_plan = |inputs: &crate::world::GenerationInputSnapshot| {
            let mut plan = WorldSavePlan::new();
            plan.add_generation_inputs(inputs).unwrap();
            plan.add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 3, z: 0 },
                &editable_chunk(3),
                None,
                None,
                1,
            )
            .unwrap();
            plan
        };
        fs::write(&path, b"changed").unwrap();
        let mut writer = session.acquire_write().unwrap();
        assert!(
            writer
                .write_plan(make_plan(&inputs), |_, _| Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(&region_path).unwrap(), original_region);
        fs::write(&path, &original_settings).unwrap();
        let mut intervening = WorldSavePlan::new();
        intervening
            .add_generated_chunk(
                dimension.clone(),
                positions[1],
                &editable_chunk(4),
                None,
                None,
                1,
            )
            .unwrap();
        writer.write_plan(intervening, |_, _| Ok(())).unwrap();
        assert!(
            writer
                .write_plan(make_plan(&inputs), |_, _| Ok(()))
                .is_err()
        );
        drop(writer);
        assert!(reader.read_chunk(3, 0).unwrap().is_none());
        let refreshed = reader.capture_generation_inputs(positions).unwrap();
        assert!(
            refreshed.sources().chunks()[&positions[1]]
                .terrain
                .is_some()
        );
        let mut writer = session.acquire_write().unwrap();
        writer
            .write_plan(make_plan(&refreshed), |_, _| Ok(()))
            .unwrap();
        drop(writer);
        assert!(reader.read_chunk(3, 0).unwrap().is_some());
        assert_eq!(fs::read(path).unwrap(), original_settings);
    }

    #[test]
    fn generation_inputs_exclude_writers_during_the_entire_capture() {
        use std::{sync::mpsc, time::Duration};
        struct PausedPosition {
            ready: Option<mpsc::SyncSender<()>>,
            resume: mpsc::Receiver<()>,
        }
        impl Iterator for PausedPosition {
            type Item = ChunkPos;
            fn next(&mut self) -> Option<Self::Item> {
                let ready = self.ready.take()?;
                ready.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(10)).unwrap();
                Some(ChunkPos { x: 1, z: 0 })
            }
        }
        let world = test_world();
        fixture(world.path());
        let directory = world.path().join("data/minecraft");
        fs::create_dir_all(&directory).unwrap();
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        fs::write(
            directory.join("world_gen_settings.dat"),
            nbt::write(&settings).unwrap(),
        )
        .unwrap();
        let mut reader = crate::world::WorldReader::open_for_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
        )
        .unwrap();
        let session = reader.session_guard().unwrap();
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (resume_tx, resume_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            reader.capture_generation_inputs(PausedPosition {
                ready: Some(ready_tx),
                resume: resume_rx,
            })
        });
        ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(session.acquire_write().is_err());
        resume_tx.send(()).unwrap();
        let inputs = worker.join().unwrap().unwrap();
        assert_eq!(inputs.settings().seed(), 42);
        assert!(
            inputs.sources().chunks()[&ChunkPos { x: 1, z: 0 }]
                .terrain
                .is_some()
        );
        assert!(session.acquire_write().is_ok());
    }

    fn generation_extension_fixture() -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let world = test_world();
        let (region_path, mut region, _) = fixture(world.path());
        let mut original = chunk(0, "original");
        let Tag::Compound(fields) = &mut original.value else {
            unreachable!()
        };
        fields.push((
            "unknown_nan".into(),
            Tag::Float(f32::from_bits(0x7fc0_1234)),
        ));
        store_record(&mut region, 0, 2, &original, 1);
        fs::write(&region_path, &region).unwrap();
        let settings_dir = world.path().join("data/minecraft");
        fs::create_dir_all(&settings_dir).unwrap();
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&settings).unwrap(),
        )
        .unwrap();
        let pack = world.path().join("datapacks/test.zip");
        fs::create_dir_all(pack.parent().unwrap()).unwrap();
        fs::write(pack, b"original pack").unwrap();
        for (name, document) in [
            ("entities", entity_chunk(0, vec![])),
            ("poi", poi_document()),
        ] {
            let dir = world
                .path()
                .join("dimensions/minecraft/overworld")
                .join(name);
            fs::create_dir_all(&dir).unwrap();
            let mut sidecar = vec![0u8; 3 * SECTOR_SIZE as usize];
            store_record(&mut sidecar, 0, 2, &document, 1);
            fs::write(dir.join("r.0.0.mca"), sidecar).unwrap();
        }
        (world, region_path, region)
    }

    #[test]
    fn generation_context_extension_retains_original_inputs_and_rejects_stale_results() -> Result<()>
    {
        use crate::world::WorldReader;
        let (world, _, _) = generation_extension_fixture();
        let mut reader =
            WorldReader::open_for_session(world.path(), DimensionId::parse("overworld")?)?;
        let session = reader.session_guard().context("session missing")?;
        let stamp = session.read_stamp()?;
        let original = ChunkPos { x: 0, z: 0 };
        let absent = ChunkPos { x: 3, z: 0 };
        let first = ChunkPos { x: 1, z: 0 };
        let second = ChunkPos { x: 4, z: 0 };
        let external = ChunkPos { x: 2, z: 0 };
        let mut context = reader.capture_generation_context([original, absent])?;
        assert!(context.stamp().same_revision(&stamp));
        let identities = context.capture_entity_identities_checked(|| Ok(()))?;
        assert!(identities.is_current_for(&context));
        assert!(identities.covers([original, absent]));
        assert!(!identities.covers([first]));
        assert!(identities.sources().is_none());
        let source_identities = context.capture_entity_identity_sources_checked(|| Ok(()))?;
        assert!(source_identities.is_current_for(&context));
        let sources = source_identities
            .sources()
            .context("identity sources missing")?;
        assert!(sources[&original].proto_ids().is_empty());
        assert!(sources[&original].sidecar_ids().is_empty());
        assert!(Arc::ptr_eq(
            sources[&original]
                .sidecar_document()
                .context("sidecar missing")?,
            &context.inputs().sources().chunks()[&original]
                .entities
                .as_ref()
                .context("original sidecar missing")?
                .document,
        ));
        assert!(sources[&absent].sidecar_document().is_none());
        assert!(
            context
                .capture_entity_identity_sources_checked(|| {
                    anyhow::bail!("injected source identity cancellation")
                })
                .is_err()
        );
        let mut checks = 0;
        assert!(
            context
                .capture_entity_identities_checked(|| {
                    checks += 1;
                    ensure!(checks < 2, "injected identity cancellation");
                    Ok(())
                })
                .is_err()
        );
        assert!(identities.is_current_for(&context));
        let original_document = Arc::clone(
            &context.inputs().sources().chunks()[&original]
                .terrain
                .as_ref()
                .context("original terrain missing")?
                .document,
        );
        let packs = Arc::clone(context.packs());
        let extension = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [first, second],
            || Ok(()),
        )?;
        assert_eq!(
            extension.additions().keys().copied().collect::<Vec<_>>(),
            vec![first, second]
        );
        assert!(extension.additions()[&first].terrain.is_some());
        assert!(extension.additions()[&second].terrain.is_none());
        assert_eq!(context.inputs().sources().chunks().len(), 2);

        let pending = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [external],
            || Ok(()),
        )?;
        let noop = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [original],
            || Ok(()),
        )?;
        assert!(noop.attach(&mut context)?.is_empty());
        assert!(pending.is_current_for(&context));
        let mut other = reader.capture_generation_context([original])?;
        assert!(!identities.is_current_for(&other));
        assert!(!source_identities.is_current_for(&other));
        let wrong = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [second],
            || Ok(()),
        )?;
        assert!(wrong.attach(&mut other).is_err());
        assert_eq!(other.inputs().sources().chunks().len(), 1);

        assert_eq!(extension.attach(&mut context)?, vec![first, second]);
        assert!(!identities.is_current_for(&context));
        assert!(!source_identities.is_current_for(&context));
        let expanded_identities = context.capture_entity_identities_checked(|| Ok(()))?;
        let expanded_sources = context.capture_entity_identity_sources_checked(|| Ok(()))?;
        assert!(expanded_identities.is_current_for(&context));
        assert!(expanded_identities.covers([original, absent, first, second]));
        assert!(!pending.is_current_for(&context));
        assert!(pending.attach(&mut context).is_err());
        assert_eq!(context.inputs().sources().chunks().len(), 4);
        assert!(Arc::ptr_eq(&packs, context.packs()));
        assert!(Arc::ptr_eq(
            &original_document,
            &context.inputs().sources().chunks()[&original]
                .terrain
                .as_ref()
                .unwrap()
                .document,
        ));
        let external_capture = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [external],
            || Ok(()),
        )?;
        assert_eq!(external_capture.attach(&mut context)?, vec![external]);
        let mut plan = WorldSavePlan::new();
        plan.add_generation_context(&context)?;
        assert_eq!(plan.generation_dependencies.len(), 15);

        let pending = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [ChunkPos { x: 5, z: 0 }],
            || Ok(()),
        )?;
        drop(session.acquire_write()?);
        assert!(!expanded_identities.is_current_for(&context));
        assert!(!expanded_sources.is_current_for(&context));
        assert!(context.capture_entity_identities_checked(|| Ok(())).is_err());
        assert!(
            context
                .capture_entity_identity_sources_checked(|| Ok(()))
                .is_err()
        );
        assert!(!pending.is_current_for(&context));
        assert!(pending.attach(&mut context).is_err());
        assert_eq!(context.inputs().sources().chunks().len(), 5);
        Ok(())
    }

    #[test]
    fn captured_entity_identities_retain_sources_and_reject_invalid_uuids() -> Result<()> {
        use crate::world::WorldReader;

        for case in ["disjoint", "full", "duplicate", "missing"] {
            let (world, region_path, mut region) = generation_extension_fixture();
            let id = Tag::Compound(vec![("UUID".into(), Tag::IntArray(vec![1, 2, 3, 4]))]);
            let mut proto = editable_chunk(0);
            *unique_treasure_field_mut(&mut proto.value, "Status")? = Tag::String(
                if case == "full" {
                    "minecraft:full"
                } else {
                    "minecraft:biomes"
                }
                .into(),
            );
            let Tag::Compound(fields) = &mut proto.value else {
                unreachable!()
            };
            fields.push((
                "entities".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![id.clone()],
                },
            ));
            store_record(&mut region, 0, 2, &proto, 1);
            fs::write(region_path, region)?;
            let record = match case {
                "full" | "duplicate" => id,
                "disjoint" => Tag::Compound(vec![
                    ("UUID".into(), Tag::IntArray(vec![5, 6, 7, 8])),
                    (
                        "Passengers".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![Tag::Compound(vec![(
                                "UUID".into(),
                                Tag::IntArray(vec![9, 10, 11, 12]),
                            )])],
                        },
                    ),
                ]),
                _ => Tag::Compound(vec![]),
            };
            let document = entity_chunk(0, vec![record]);
            let mut sidecar = vec![0u8; 3 * SECTOR_SIZE as usize];
            store_record(&mut sidecar, 0, 2, &document, 1);
            fs::write(
                world.path().join("dimensions/minecraft/overworld/entities/r.0.0.mca"),
                sidecar,
            )?;
            let mut reader = WorldReader::open_for_session(
                world.path(),
                DimensionId::parse("overworld")?,
            )?;
            let position = ChunkPos { x: 0, z: 0 };
            let context = reader.capture_generation_context([position])?;
            let aggregate = context.capture_entity_identities_checked(|| Ok(()));
            let separated = context.capture_entity_identity_sources_checked(|| Ok(()));
            if case == "disjoint" {
                let aggregate = aggregate?;
                let separated = separated?;
                assert_eq!(aggregate.ids(), separated.ids());
                assert_eq!(
                    separated.ids(),
                    &[[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]]
                        .into_iter()
                        .collect(),
                );
                let source = &separated.sources().context("identity sources missing")?[&position];
                assert_eq!(source.proto_ids(), &[[1, 2, 3, 4]].into_iter().collect());
                assert_eq!(
                    source.sidecar_ids(),
                    &[[5, 6, 7, 8], [9, 10, 11, 12]].into_iter().collect(),
                );
                assert!(Arc::ptr_eq(
                    source.sidecar_document().context("sidecar missing")?,
                    &context.inputs().sources().chunks()[&position]
                        .entities
                        .as_ref()
                        .context("sidecar source missing")?
                        .document,
                ));
            } else if case == "full" {
                let aggregate = aggregate?;
                let separated = separated?;
                assert_eq!(aggregate.ids(), separated.ids());
                let source = &separated.sources().context("identity sources missing")?[&position];
                assert!(source.proto_ids().is_empty());
                assert_eq!(source.sidecar_ids(), &[[1, 2, 3, 4]].into_iter().collect());
            } else {
                assert!(aggregate.is_err(), "{case} aggregate identity was accepted");
                assert!(separated.is_err(), "{case} source identity was accepted");
            }
            assert_eq!(context.inputs().sources().chunks().len(), 1);
        }
        Ok(())
    }

    #[test]
    fn generation_context_extension_is_atomic_when_inputs_change_or_cancel() -> Result<()> {
        use crate::world::WorldReader;
        for change in [
            "terrain",
            "entities",
            "poi",
            "settings",
            "pack",
            "selection",
            "epoch",
            "cancel",
            "duplicate",
        ] {
            let (world, region_path, mut region) = generation_extension_fixture();
            let mut reader =
                WorldReader::open_for_session(world.path(), DimensionId::parse("overworld")?)?;
            let session = reader.session_guard().context("session missing")?;
            let stamp = session.read_stamp()?;
            let original = ChunkPos { x: 0, z: 0 };
            let absent = ChunkPos { x: 3, z: 0 };
            let context = reader.capture_generation_context([original, absent])?;
            let old_document = Arc::clone(
                &context.inputs().sources().chunks()[&original]
                    .terrain
                    .as_ref()
                    .unwrap()
                    .document,
            );
            match change {
                "terrain" => {
                    store_record(&mut region, 0, 2, &chunk(0, "changed"), 2);
                    fs::write(&region_path, &region)?;
                }
                "entities" | "poi" => {
                    let mut document = if change == "entities" {
                        entity_chunk(0, vec![])
                    } else {
                        poi_document()
                    };
                    let Tag::Compound(fields) = &mut document.value else {
                        unreachable!()
                    };
                    fields.push(("extension_changed".into(), Tag::Int(1)));
                    let mut sidecar = vec![0u8; 3 * SECTOR_SIZE as usize];
                    store_record(&mut sidecar, 0, 2, &document, 2);
                    fs::write(
                        world
                            .path()
                            .join("dimensions/minecraft/overworld")
                            .join(change)
                            .join("r.0.0.mca"),
                        sidecar,
                    )?;
                }
                "settings" => {
                    let settings = NamedTag {
                        name: "".into(),
                        value: Tag::Compound(vec![
                            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                            (
                                "data".into(),
                                Tag::Compound(vec![("seed".into(), Tag::Long(43))]),
                            ),
                        ]),
                    };
                    fs::write(
                        world.path().join("data/minecraft/world_gen_settings.dat"),
                        nbt::write(&settings)?,
                    )?;
                }
                "pack" => fs::write(world.path().join("datapacks/test.zip"), b"changed pack")?,
                "selection" => {
                    let (_, mut level) = crate::anvil::read_level_document(world.path())?;
                    let Tag::Compound(root) = &mut level.value else {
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
                    data.push((
                        "enabled_features".into(),
                        Tag::List {
                            element_type: TagType::String,
                            values: vec![
                                Tag::String("minecraft:vanilla".into()),
                                Tag::String("minecraft:trade_rebalance".into()),
                            ],
                        },
                    ));
                    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                    gzip.write_all(&nbt::write(&level)?)?;
                    fs::write(world.path().join("level.dat"), gzip.finish()?)?;
                }
                "epoch" => drop(session.acquire_write()?),
                "cancel" | "duplicate" => {}
                _ => unreachable!(),
            }
            let positions = if change == "duplicate" {
                vec![ChunkPos { x: 4, z: 0 }, ChunkPos { x: 4, z: 0 }]
            } else {
                vec![ChunkPos { x: 1, z: 0 }, ChunkPos { x: 4, z: 0 }]
            };
            let mut checks = 0;
            let result = reader.capture_generation_context_extension_checked(
                &context,
                &stamp,
                positions,
                || {
                    checks += 1;
                    ensure!(change != "cancel" || checks < 5, "cancelled by test");
                    Ok(())
                },
            );
            let error = match result {
                Ok(_) => anyhow::bail!("{change} was accepted"),
                Err(error) => format!("{error:#}"),
            };
            let expected = match change {
                "terrain" => "terrain source changed",
                "entities" => "entities source changed",
                "poi" => "POI source changed",
                "settings" => "settings changed",
                "pack" => "source data packs changed",
                "selection" => "selection changed",
                "epoch" => "stale",
                "cancel" => "cancelled by test",
                "duplicate" => "duplicate",
                _ => unreachable!(),
            };
            assert!(error.contains(expected), "{change}: {error}");
            assert_eq!(context.inputs().sources().chunks().len(), 2, "{change}");
            assert!(
                Arc::ptr_eq(
                    &old_document,
                    &context.inputs().sources().chunks()[&original]
                        .terrain
                        .as_ref()
                        .unwrap()
                        .document
                ),
                "{change}"
            );
        }
        Ok(())
    }

    #[test]
    fn generation_context_extension_checks_world_dimension_and_capture_lease() -> Result<()> {
        use crate::world::WorldReader;
        let (world, _, _) = generation_extension_fixture();
        let (other_world, _, _) = generation_extension_fixture();
        let dimension = DimensionId::parse("overworld")?;
        let mut reader = WorldReader::open_for_session(world.path(), dimension.clone())?;
        let mut other = WorldReader::open_for_session(other_world.path(), dimension)?;
        let session = reader.session_guard().context("session missing")?;
        let stamp = session.read_stamp()?;
        let position = ChunkPos { x: 0, z: 0 };
        let context = reader.capture_generation_context([position])?;
        let other_stamp = other
            .session_guard()
            .context("other session missing")?
            .read_stamp()?;
        assert!(
            other
                .capture_generation_context_extension_checked(&context, &stamp, [position], || Ok(
                    ()
                ))
                .is_err()
        );
        assert!(
            reader
                .capture_generation_context_extension_checked(
                    &context,
                    &other_stamp,
                    [position],
                    || Ok(())
                )
                .is_err()
        );
        let mut nether = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("the_nether")?,
            session.clone(),
        )?;
        assert!(
            nether
                .capture_generation_context_extension_checked(&context, &stamp, [position], || Ok(
                    ()
                ))
                .is_err()
        );
        let mut checked_lease = false;
        let mut checks = 0;
        let extension = reader.capture_generation_context_extension_checked(
            &context,
            &stamp,
            [ChunkPos { x: 1, z: 0 }],
            || {
                checks += 1;
                if checks == 3 {
                    ensure!(
                        session.acquire_write().is_err(),
                        "writer entered during capture"
                    );
                    checked_lease = true;
                }
                Ok(())
            },
        )?;
        assert!(checked_lease, "capture did not exclude the writer");
        assert!(extension.is_current_for(&context));
        assert_eq!(context.inputs().sources().chunks().len(), 1);
        Ok(())
    }

    #[test]
    fn generation_context_rejects_pack_or_selection_changes_during_capture() {
        use std::{sync::mpsc, time::Duration};
        struct PausedPosition {
            ready: Option<mpsc::SyncSender<()>>,
            resume: mpsc::Receiver<()>,
        }
        impl Iterator for PausedPosition {
            type Item = ChunkPos;
            fn next(&mut self) -> Option<Self::Item> {
                self.ready.take()?.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(10)).unwrap();
                Some(ChunkPos { x: 1, z: 0 })
            }
        }
        for change_selection in [false, true] {
            let world = test_world();
            fixture(world.path());
            let dir = world.path().join("data/minecraft");
            fs::create_dir_all(&dir).unwrap();
            let settings = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                    ),
                ]),
            };
            fs::write(
                dir.join("world_gen_settings.dat"),
                nbt::write(&settings).unwrap(),
            )
            .unwrap();
            let pack = world.path().join("datapacks/test.zip");
            fs::create_dir_all(pack.parent().unwrap()).unwrap();
            fs::write(&pack, b"before").unwrap();
            let mut reader = crate::world::WorldReader::open_for_session(
                world.path(),
                DimensionId::parse("overworld").unwrap(),
            )
            .unwrap();
            let session = reader.session_guard().unwrap();
            let (ready_tx, ready_rx) = mpsc::sync_channel(0);
            let (resume_tx, resume_rx) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                reader.capture_generation_context(PausedPosition {
                    ready: Some(ready_tx),
                    resume: resume_rx,
                })
            });
            ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(session.acquire_write().is_err());
            if change_selection {
                let (_, mut level) = crate::anvil::read_level_document(world.path()).unwrap();
                let Tag::Compound(root) = &mut level.value else {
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
                data.push((
                    "enabled_features".into(),
                    Tag::List {
                        element_type: TagType::String,
                        values: vec![
                            Tag::String("minecraft:vanilla".into()),
                            Tag::String("minecraft:trade_rebalance".into()),
                        ],
                    },
                ));
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&nbt::write(&level).unwrap()).unwrap();
                fs::write(world.path().join("level.dat"), gzip.finish().unwrap()).unwrap();
            } else {
                fs::write(&pack, b"after").unwrap();
            }
            resume_tx.send(()).unwrap();
            let result = worker.join().unwrap();
            let error = match result {
                Ok(_) => panic!("changed generation context was accepted"),
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains(if change_selection {
                    "selection changed"
                } else {
                    "source data packs changed"
                }),
                "{error}"
            );
            assert!(session.acquire_write().is_ok());
        }
    }

    #[test]
    fn generation_context_guards_pack_files_and_selection_when_saving() {
        for change in [
            "edit",
            "add",
            "remove",
            "appear",
            "folder_remove",
            "selection",
            "unrelated_level",
            "level_time",
        ] {
            let world = test_world();
            let (region_path, original_region, _) = fixture(world.path());
            let dir = world.path().join("data/minecraft");
            fs::create_dir_all(&dir).unwrap();
            let settings = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                    ),
                ]),
            };
            fs::write(
                dir.join("world_gen_settings.dat"),
                nbt::write(&settings).unwrap(),
            )
            .unwrap();
            let pack_dir = world.path().join("datapacks");
            let pack = pack_dir.join("test.zip");
            if change != "appear" {
                fs::create_dir(&pack_dir).unwrap();
                fs::write(&pack, b"before").unwrap();
            }
            let dimension = DimensionId::parse("overworld").unwrap();
            let mut reader =
                crate::world::WorldReader::open_for_session(world.path(), dimension.clone())
                    .unwrap();
            let session = reader.session_guard().unwrap();
            let captured = reader
                .capture_generation_context([ChunkPos { x: 1, z: 0 }])
                .unwrap();
            let mut conflict = WorldSavePlan::new();
            conflict
                .add_generation_sources(captured.inputs().sources())
                .unwrap();
            assert!(conflict.add_generation_context(&captured).is_err());
            assert!(conflict.generation_settings.is_none() && conflict.generation_packs.is_none());
            assert_eq!(conflict.generation_dependencies.len(), 3);
            let mut plan = WorldSavePlan::new();
            plan.add_generation_context(&captured).unwrap();
            assert!(plan.add_generation_context(&captured).is_err());
            plan.add_generated_chunk(
                dimension,
                ChunkPos { x: 3, z: 0 },
                &editable_chunk(3),
                None,
                None,
                1,
            )
            .unwrap();
            if change == "level_time" {
                let (_, source) = crate::anvil::read_level_document(world.path()).unwrap();
                plan.add_level_time(&source, 57).unwrap();
            } else if change == "selection" || change == "unrelated_level" {
                let (_, mut level) = crate::anvil::read_level_document(world.path()).unwrap();
                let Tag::Compound(root) = &mut level.value else {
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
                if change == "selection" {
                    data.push((
                        "enabled_features".into(),
                        Tag::List {
                            element_type: TagType::String,
                            values: vec![
                                Tag::String("minecraft:vanilla".into()),
                                Tag::String("minecraft:trade_rebalance".into()),
                            ],
                        },
                    ));
                } else {
                    data.push(("Time".into(), Tag::Long(9)));
                }
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&nbt::write(&level).unwrap()).unwrap();
                fs::write(world.path().join("level.dat"), gzip.finish().unwrap()).unwrap();
            } else {
                match change {
                    "edit" => fs::write(&pack, b"after!").unwrap(),
                    "add" => fs::write(pack_dir.join("new.zip"), b"new").unwrap(),
                    "remove" => fs::remove_file(&pack).unwrap(),
                    "appear" => fs::create_dir(&pack_dir).unwrap(),
                    "folder_remove" => {
                        fs::remove_file(&pack).unwrap();
                        fs::remove_dir(&pack_dir).unwrap();
                    }
                    _ => unreachable!(),
                }
            }
            let mut writer = session.acquire_write().unwrap();
            let result = writer.write_plan(plan, |_, _| Ok(()));
            if matches!(change, "unrelated_level" | "level_time") {
                result.unwrap_or_else(|error| panic!("{change}: {error:#}"));
            } else {
                assert!(result.is_err(), "{change}");
                assert_eq!(fs::read(&region_path).unwrap(), original_region, "{change}");
            }
            drop(writer);
            assert_eq!(
                reader.read_chunk(3, 0).unwrap().is_some(),
                matches!(change, "unrelated_level" | "level_time"),
                "{change}"
            );
            if change == "level_time" {
                let (_, saved) = crate::anvil::read_level_document(world.path()).unwrap();
                assert_eq!(
                    crate::world::WorldReader::validate_level_game_time(&saved).unwrap(),
                    57
                );
            }
        }
    }

    #[test]
    fn session_pack_capture_guards_the_save_transaction() {
        for changed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let pack = world.path().join("datapacks/example.zip");
            fs::create_dir_all(pack.parent().unwrap()).unwrap();
            fs::write(&pack, b"before").unwrap();
            let dimension = DimensionId::parse("overworld").unwrap();
            let reader =
                crate::world::WorldReader::open_for_session(world.path(), dimension).unwrap();
            let session = reader.session_guard().unwrap();
            let packs = reader.capture_world_data_packs().unwrap();
            if !changed {
                let other = test_world();
                fixture(other.path());
                let mut other_reader = crate::world::WorldReader::open_for_session(
                    other.path(),
                    DimensionId::parse("overworld").unwrap(),
                )
                .unwrap();
                let sources = other_reader
                    .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
                    .unwrap();
                let mut conflict = WorldSavePlan::new();
                conflict.add_generation_sources(&sources).unwrap();
                assert!(conflict.require_world_data_packs(&packs).is_err());
                assert!(conflict.generation_packs.is_none());
            }
            let level_path = world.path().join("level.dat");
            let original = fs::read(&level_path).unwrap();
            let mut plan = WorldSavePlan::new();
            plan.require_world_data_packs(&packs).unwrap();
            assert!(plan.require_world_data_packs(&packs).is_err());
            plan.add_level_time(&reader.level, 42).unwrap();
            if changed {
                fs::write(&pack, b"after").unwrap();
            }
            let mut writer = session.acquire_write().unwrap();
            let result = writer.write_plan(plan, |_, _| Ok(()));
            if changed {
                assert!(result.is_err());
                assert_eq!(fs::read(&level_path).unwrap(), original);
            } else {
                result.unwrap();
                let saved = nbt::read_gzip(File::open(&level_path).unwrap()).unwrap();
                assert_eq!(
                    crate::world::WorldReader::validate_level_game_time(&saved).unwrap(),
                    42
                );
            }
            drop(writer);
            let mut stale = WorldSavePlan::new();
            assert!(stale.require_world_data_packs(&packs).is_err());
        }
    }

    #[test]
    fn session_pack_capture_composes_with_matching_generation_context() {
        for changed in [false, true] {
            let world = test_world();
            fixture(world.path());
            let data = world.path().join("data/minecraft");
            fs::create_dir_all(&data).unwrap();
            let settings = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    (
                        "data".into(),
                        Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                    ),
                ]),
            };
            fs::write(
                data.join("world_gen_settings.dat"),
                nbt::write(&settings).unwrap(),
            )
            .unwrap();
            let pack = world.path().join("datapacks/example.zip");
            fs::create_dir_all(pack.parent().unwrap()).unwrap();
            fs::write(&pack, b"before").unwrap();
            let mut reader = crate::world::WorldReader::open_for_session(
                world.path(),
                DimensionId::parse("overworld").unwrap(),
            )
            .unwrap();
            let packs = reader.capture_world_data_packs().unwrap();
            if changed {
                fs::write(&pack, b"after").unwrap();
            }
            let context = reader
                .capture_generation_context([ChunkPos { x: 1, z: 0 }])
                .unwrap();
            let mut plan = WorldSavePlan::new();
            plan.require_world_data_packs(&packs).unwrap();
            let result = plan.add_generation_context(&context);
            assert_eq!(result.is_ok(), !changed);
            if changed {
                assert!(plan.generation_settings.is_none());
                assert!(plan.generation_dependencies.is_empty());
            }
        }
    }

    #[test]
    fn locked_generation_capture_refreshes_regions_and_detects_later_changes() {
        let world = test_world();
        fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        let session = reader.session_guard().unwrap();
        let mut second_reader = crate::world::WorldReader::open_with_session(
            world.path(),
            dimension.clone(),
            session.clone(),
        )
        .unwrap();
        assert!(reader.read_chunk(3, 0).unwrap().is_none());
        assert!(second_reader.read_chunk(0, 0).unwrap().is_some());
        let mut writer = session.acquire_write().unwrap();
        assert!(second_reader.read_chunk(0, 0).is_err());
        assert!(
            reader
                .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        let mut first = WorldSavePlan::new();
        first
            .add_generated_chunk(
                dimension.clone(),
                ChunkPos { x: 3, z: 0 },
                &editable_chunk(3),
                None,
                None,
                1,
            )
            .unwrap();
        writer.write_plan(first, |_, _| Ok(())).unwrap();
        drop(writer);
        assert!(second_reader.read_chunk(3, 0).unwrap().is_some());
        let snapshot = reader
            .capture_generation_sources([
                ChunkPos { x: 1, z: 0 },
                ChunkPos { x: 3, z: 0 },
                ChunkPos { x: 50, z: 0 },
            ])
            .unwrap();
        assert_eq!(snapshot.dimension(), &dimension);
        assert!(
            snapshot.chunks()[&ChunkPos { x: 3, z: 0 }]
                .terrain
                .is_some()
        );
        assert!(
            snapshot.chunks()[&ChunkPos { x: 50, z: 0 }]
                .terrain
                .is_none()
        );
        let mut plan = WorldSavePlan::new();
        plan.add_generation_sources(&snapshot).unwrap();
        assert_eq!(plan.generation_dependencies.len(), 9);
        assert!(plan.add_generation_sources(&snapshot).is_err());
        assert_eq!(plan.generation_dependencies.len(), 9);
        plan.add_generated_chunk(
            dimension.clone(),
            ChunkPos { x: 96, z: 0 },
            &editable_chunk(96),
            None,
            None,
            1,
        )
        .unwrap();
        let mut writer = snapshot.session_guard().acquire_write().unwrap();
        let mut intervening = WorldSavePlan::new();
        intervening
            .add_generated_chunk(
                dimension,
                ChunkPos { x: 50, z: 0 },
                &editable_chunk(50),
                None,
                None,
                1,
            )
            .unwrap();
        writer.write_plan(intervening, |_, _| Ok(())).unwrap();
        assert!(writer.write_plan(plan, |_, _| Ok(())).is_err());
        assert!(
            !world
                .path()
                .join("dimensions/minecraft/overworld/region/r.3.0.mca")
                .exists()
        );
    }

    #[test]
    fn generation_capture_rejects_unlocked_or_wrong_world_sessions() {
        let world = test_world();
        fixture(world.path());
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut unlocked =
            crate::world::WorldReader::open(world.path(), dimension.clone()).unwrap();
        assert!(
            unlocked
                .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        drop(unlocked);
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension.clone()).unwrap();
        assert!(reader.capture_generation_sources([]).is_err());
        assert!(
            reader
                .capture_generation_sources([ChunkPos { x: 1, z: 0 }, ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        let snapshot = reader
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        let other = test_world();
        fixture(other.path());
        let mut other_locked =
            crate::world::WorldReader::open_for_session(other.path(), dimension.clone()).unwrap();
        let other_snapshot = other_locked
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_generation_sources(&snapshot).unwrap();
        assert!(plan.add_generation_sources(&other_snapshot).is_err());
        assert_eq!(plan.generation_dependencies.len(), 3);
        plan.add_generated_chunk(
            dimension,
            ChunkPos { x: 3, z: 0 },
            &editable_chunk(3),
            None,
            None,
            1,
        )
        .unwrap();
        let mut writer = other_locked
            .session_guard()
            .unwrap()
            .acquire_write()
            .unwrap();
        assert!(writer.write_plan(plan, |_, _| Ok(())).is_err());
        let mut other_reader =
            crate::world::WorldReader::open(other.path(), DimensionId::parse("overworld").unwrap())
                .unwrap();
        assert!(other_reader.read_chunk(3, 0).unwrap().is_none());
        drop(reader);
        assert!(WorldWriteGuard::acquire(world.path()).is_err());
        drop(snapshot);
        assert!(WorldWriteGuard::acquire(world.path()).is_ok());
    }

    #[test]
    fn failed_generation_capture_releases_writer_and_does_not_guess_missing_data() {
        let world = test_world();
        fixture(world.path());
        let entities = world.path().join("dimensions/minecraft/overworld/entities");
        fs::create_dir(&entities).unwrap();
        let path = entities.join("r.0.0.mca");
        fs::write(&path, [1_u8, 2, 3]).unwrap();
        let dimension = DimensionId::parse("overworld").unwrap();
        let mut reader =
            crate::world::WorldReader::open_for_session(world.path(), dimension).unwrap();
        assert!(
            reader
                .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
                .is_err()
        );
        let session = reader.session_guard().unwrap();
        let writer = session.acquire_write().unwrap();
        drop(writer);
        fs::remove_file(path).unwrap();
        let snapshot = reader
            .capture_generation_sources([ChunkPos { x: 1, z: 0 }])
            .unwrap();
        assert!(
            snapshot.chunks()[&ChunkPos { x: 1, z: 0 }]
                .entities
                .is_none()
        );
    }

    #[test]
    fn world_save_plan_rejects_stale_player_before_replacing_chunks() {
        let world = test_world();
        let (region_path, mut original_region, _) = fixture(world.path());
        let source_chunk = editable_chunk(0);
        store_record(&mut original_region, 0, 2, &source_chunk, 1_000);
        fs::write(&region_path, &original_region).unwrap();
        let player_data_dir = world.path().join("players/data");
        fs::create_dir_all(&player_data_dir).unwrap();
        let player_uuid = [0x1234_5678, 0x2345_6789, 0x3456_789a, 0x4567_89ab];
        let player_path = player_data_dir.join(player_data_filename(player_uuid));
        let player_source = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
        };
        let player_replacement = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("changed".into(), Tag::Byte(1)),
            ]),
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&player_source).unwrap())
            .unwrap();
        fs::write(&player_path, gzip.finish().unwrap()).unwrap();

        let dimension = DimensionId::parse("overworld").unwrap();
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(
            dimension.clone(),
            block_draft(
                &source_chunk,
                ChunkPos { x: 0, z: 0 },
                "minecraft:stone",
                "minecraft:dirt",
            ),
            7_000,
        )
        .unwrap();
        plan.add_player_data(player_uuid, &player_source, &player_replacement, |_, _| {
            Ok(())
        })
        .unwrap();
        let mut stale_player = player_source.clone();
        let Tag::Compound(fields) = &mut stale_player.value else {
            unreachable!()
        };
        fields.push(("external_change".into(), Tag::Int(1)));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&stale_player).unwrap()).unwrap();
        let stale_player_bytes = gzip.finish().unwrap();
        fs::write(&player_path, &stale_player_bytes).unwrap();

        let before_region = fs::read(&region_path).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&region_path).unwrap(), before_region);
        assert_eq!(fs::read(&player_path).unwrap(), stale_player_bytes);
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    #[test]
    fn world_save_plan_rejects_stale_clocks_before_replacement() {
        let world = test_world();
        let (region_path, original_region, _) = fixture(world.path());
        let clock_path = world.path().join("data/minecraft/world_clocks.dat");
        fs::create_dir_all(clock_path.parent().unwrap()).unwrap();
        let clock_source = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![(
                        "minecraft:overworld".into(),
                        Tag::Compound(vec![("total_ticks".into(), Tag::Long(10))]),
                    )]),
                ),
            ]),
        };
        let write_clock = |document: &NamedTag| {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
            gzip.write_all(&nbt::write(document).unwrap()).unwrap();
            fs::write(&clock_path, gzip.finish().unwrap()).unwrap();
        };
        write_clock(&clock_source);
        let clocks = BTreeMap::from([(
            DimensionId::parse("overworld").unwrap(),
            crate::world::SavedClock {
                total_ticks: 11,
                ..crate::world::SavedClock::default()
            },
        )]);
        let mut plan = WorldSavePlan::new();
        plan.add_world_clocks(&clock_source, &clocks).unwrap();

        let stale_clock = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![(
                        "minecraft:overworld".into(),
                        Tag::Compound(vec![("total_ticks".into(), Tag::Long(12))]),
                    )]),
                ),
            ]),
        };
        write_clock(&stale_clock);
        let stale_clock_bytes = fs::read(&clock_path).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        assert!(guard.write_plan(plan, |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&clock_path).unwrap(), stale_clock_bytes);
        assert_eq!(fs::read(&region_path).unwrap(), original_region);
        assert!(!world.path().join(".minecraft-native-pending").exists());
    }

    fn reader_chunk(path: &Path, x: i32) -> NamedTag {
        RegionReader::open(path)
            .unwrap()
            .read_chunk(x, 0)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn unsupported_and_overlapping_records_stop_before_replacement() {
        let world = test_world();
        let (path, mut bytes, _) = fixture(world.path());
        let dim = DimensionId::parse("overworld").unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let original_entry = bytes[0..4].to_vec();
        bytes[4..8].copy_from_slice(&original_entry);
        fs::write(&path, &bytes).unwrap();
        assert!(
            guard
                .rewrite_chunk_losslessly(&dim, 0, 0)
                .unwrap_err()
                .to_string()
                .contains("overlapping")
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!world.path().join(".minecraft-native-backups").exists());
        bytes[4..8].copy_from_slice(&((3u32 << 8) | 1).to_be_bytes());
        bytes[3 * SECTOR_SIZE as usize + 4] = 99;
        fs::write(&path, &bytes).unwrap();
        assert!(
            guard
                .rewrite_chunk_losslessly(&dim, 0, 0)
                .unwrap_err()
                .to_string()
                .contains("unsupported chunk compression")
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!world.path().join(".minecraft-native-backups").exists());
    }

    #[test]
    fn legacy_shaped_palette_is_not_written_as_26_3() {
        let world = test_world();
        let (path, mut bytes, _) = fixture(world.path());
        let mut target = chunk(0, "target");
        let Tag::Compound(fields) = &mut target.value else {
            unreachable!()
        };
        let sections = fields
            .iter_mut()
            .find(|(name, _)| name.matches("sections"))
            .unwrap();
        sections.1 = Tag::List {
            element_type: TagType::Compound,
            values: vec![Tag::Compound(vec![
                ("Y".into(), Tag::Byte(0)),
                (
                    "block_states".into(),
                    Tag::Compound(vec![(
                        "palette".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![Tag::Compound(vec![(
                                "Name".into(),
                                Tag::String("minecraft:stone".into()),
                            )])],
                        },
                    )]),
                ),
            ])],
        };
        let compressed = compressed(&target);
        let start = 2 * SECTOR_SIZE as usize;
        bytes[start..start + SECTOR_SIZE as usize].fill(0);
        bytes[start..start + 4].copy_from_slice(&((compressed.len() + 1) as u32).to_be_bytes());
        bytes[start + 4] = 2;
        bytes[start + 5..start + 5 + compressed.len()].copy_from_slice(&compressed);
        fs::write(&path, &bytes).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let error = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap_err();
        assert!(format!("{error:#}").contains("legacy block-state format"));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!world.path().join(".minecraft-native-backups").exists());
    }

    #[test]
    fn duplicate_biome_or_light_fields_leave_region_untouched() {
        for name in ["biomes", "BlockLight", "SkyLight", "palette", "data"] {
            let world = test_world();
            let (path, mut bytes, _) = fixture(world.path());
            let mut biome_fields = vec![
                (
                    "palette".into(),
                    Tag::List {
                        element_type: TagType::String,
                        values: vec![Tag::String("minecraft:plains".into())],
                    },
                ),
                ("data".into(), Tag::LongArray(vec![0])),
            ];
            if matches!(name, "palette" | "data") {
                biome_fields.push(
                    biome_fields
                        .iter()
                        .find(|(key, _): &&(crate::nbt::JavaString, Tag)| key.matches(name))
                        .unwrap()
                        .clone(),
                );
            }
            let mut section = vec![
                ("Y".into(), Tag::Byte(0)),
                ("biomes".into(), Tag::Compound(biome_fields)),
                ("BlockLight".into(), Tag::ByteArray(vec![0; 2048])),
                ("SkyLight".into(), Tag::ByteArray(vec![0; 2048])),
            ];
            if !matches!(name, "palette" | "data") {
                section.push(
                    section
                        .iter()
                        .find(|(key, _): &&(crate::nbt::JavaString, Tag)| key.matches(name))
                        .unwrap()
                        .clone(),
                );
            }
            let mut target = chunk(0, "target");
            let Tag::Compound(fields) = &mut target.value else {
                unreachable!()
            };
            fields
                .iter_mut()
                .find(|(key, _)| key.matches("sections"))
                .unwrap()
                .1 = Tag::List {
                element_type: TagType::Compound,
                values: vec![Tag::Compound(section)],
            };
            let payload = compressed(&target);
            let start = 2 * SECTOR_SIZE as usize;
            bytes[start..start + SECTOR_SIZE as usize].fill(0);
            bytes[start..start + 4].copy_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
            bytes[start + 4] = 2;
            bytes[start + 5..start + 5 + payload.len()].copy_from_slice(&payload);
            fs::write(&path, &bytes).unwrap();
            let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
            let error = guard
                .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("duplicate"),
                "{name}: {error:#}"
            );
            assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
            assert!(!world.path().join(".minecraft-native-backups").exists());
        }
    }

    #[test]
    fn missing_external_chunk_and_noncanonical_nbt_stop_without_a_save() {
        let world = test_world();
        let (path, mut bytes, outside) = fixture(world.path());
        let dim = DimensionId::parse("overworld").unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let external_path = path.parent().unwrap().join("c.2.0.mcc");
        fs::remove_file(&external_path).unwrap();
        assert!(
            format!(
                "{:#}",
                guard.rewrite_chunk_losslessly(&dim, 0, 0).unwrap_err()
            )
            .contains("external chunk is missing")
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::write(external_path, outside).unwrap();

        let mut raw = nbt::write(&chunk(0, "\0")).unwrap();
        let string = raw
            .windows(4)
            .rposition(|part| part == [0, 2, 0xc0, 0x80])
            .unwrap();
        raw.splice(string..string + 4, [0, 1, 0]);
        let start = 2 * SECTOR_SIZE as usize;
        bytes[start..start + SECTOR_SIZE as usize].fill(0);
        bytes[start..start + 4].copy_from_slice(&((raw.len() + 1) as u32).to_be_bytes());
        bytes[start + 4] = 3;
        bytes[start + 5..start + 5 + raw.len()].copy_from_slice(&raw);
        fs::write(&path, &bytes).unwrap();
        assert!(
            format!(
                "{:#}",
                guard.rewrite_chunk_losslessly(&dim, 0, 0).unwrap_err()
            )
            .contains("reserialized without changing its bytes")
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!world.path().join(".minecraft-native-backups").exists());
    }

    #[test]
    fn rewrite_allocates_new_sectors_when_recompressed_chunk_grows() {
        let world = test_world();
        let (path, mut region, _) = fixture(world.path());
        let mut target = chunk(0, "target");
        let Tag::Compound(entries) = &mut target.value else {
            unreachable!()
        };
        entries.push(("random_data".into(), Tag::ByteArray(Vec::new())));
        let filler = 4091 - nbt::write(&target).unwrap().len();
        let Tag::Compound(entries) = &mut target.value else {
            unreachable!()
        };
        let mut seed = 0x913a12d5u32;
        let data = (0..filler)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        entries.last_mut().unwrap().1 = Tag::ByteArray(data);
        let raw = nbt::write(&target).unwrap();
        assert_eq!(raw.len(), 4091);
        assert!(compressed(&target).len() + 5 > SECTOR_SIZE as usize);
        let start = 2 * SECTOR_SIZE as usize;
        region[start..start + SECTOR_SIZE as usize].fill(0);
        region[start..start + 4].copy_from_slice(&((raw.len() + 1) as u32).to_be_bytes());
        region[start + 4] = 3;
        region[start + 5..start + 5 + raw.len()].copy_from_slice(&raw);
        fs::write(&path, &region).unwrap();
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let result = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap();
        assert_eq!(
            fs::read(result.backup_directory.join("r.0.0.mca")).unwrap(),
            region
        );
        let updated = fs::read(&path).unwrap();
        assert_eq!(
            u32::from_be_bytes(updated[..4].try_into().unwrap()),
            (5 << 8) | 2
        );
        assert_eq!(&updated[4..region.len()], &region[4..]);
        assert_eq!(
            nbt::write(
                &RegionReader::open(&path)
                    .unwrap()
                    .read_chunk(0, 0)
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            raw
        );
    }

    #[test]
    fn failed_replace_keeps_original_and_a_complete_backup() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let world = test_world();
        let (path, old_region, outside) = fixture(world.path());
        let mut guard = WorldWriteGuard::acquire(world.path()).unwrap();
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)
            .unwrap();
        let error = guard
            .rewrite_chunk_losslessly(&DimensionId::parse("overworld").unwrap(), 0, 0)
            .unwrap_err();
        assert!(format!("{error:#}").contains("cannot atomically replace"));
        assert_eq!(fs::read(&path).unwrap(), old_region);
        let dirs: Vec<_> = fs::read_dir(world.path().join(".minecraft-native-backups"))
            .unwrap()
            .collect();
        assert_eq!(dirs.len(), 1);
        let backup = dirs[0].as_ref().unwrap().path();
        assert_eq!(fs::read(backup.join("r.0.0.mca")).unwrap(), old_region);
        assert_eq!(fs::read(backup.join("c.2.0.mcc")).unwrap(), outside);
        drop(blocker);
    }
}
