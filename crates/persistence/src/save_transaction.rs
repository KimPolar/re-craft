//! Recoverable replacement of already validated world files.
//!
//! The caller owns the vanilla world lock and validates gameplay data. A durable
//! pending record is installed only after every original has a verified backup.
//! An interrupted transaction is rolled back rather than exposing mixed files.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::save::hash_file;

const PENDING: &str = ".minecraft-native-pending";
const MANIFEST: &str = "transaction.json";
const COMPLETED: &str = "transaction-complete";
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;

pub(crate) struct Replacement {
    pub target: PathBuf,
    pub backup: Option<PathBuf>,
    pub stage: NamedTempFile,
    pub original_hash: Option<[u8; 32]>,
}

pub(crate) struct Deletion {
    pub target: PathBuf,
    pub backup: PathBuf,
}

pub(crate) enum Dependency {
    Present {
        target: PathBuf,
        backup: PathBuf,
    },
    Absent {
        target: PathBuf,
    },
    AbsentDirectory {
        target: PathBuf,
    },
    /// The source tree is read-only and must match through commit. Recovery
    /// does not restore or require it because no transaction file is inside it.
    PackTree {
        fingerprint: [u8; 32],
    },
    /// Read-only level.dat used for pack selection; never restored by recovery.
    PackLevel {
        target: PathBuf,
        backup: PathBuf,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    files: Vec<FileRecord>,
    dependencies: Vec<DependencyRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    absent_dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    absent_directories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deletions: Vec<DependencyRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pack_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pack_level: Option<DependencyRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original: Option<String>,
    replacement: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DependencyRecord {
    target: String,
    backup: String,
    original: String,
}

struct Prepared {
    backup_dir: PathBuf,
    manifest: Manifest,
    files: Vec<Replacement>,
}

pub(crate) fn ensure_no_pending(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root.join(PENDING)) {
        Ok(_) => Err(crate::save::InterruptedWorldSave.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("cannot inspect the world save recovery record"),
    }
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

/// Reject traversal, reparse points and non-regular files before opening them.
fn checked_path(
    base: &Path,
    relative: &str,
    target: bool,
    allow_absent: bool,
) -> Result<(PathBuf, bool)> {
    ensure!(
        !relative.is_empty() && relative.len() <= 4096,
        "invalid transaction path length"
    );
    let mut path = base.to_path_buf();
    let mut components = Path::new(relative).components().peekable();
    let mut first = true;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            bail!("invalid transaction path component")
        };
        if target && first {
            let name = name.to_string_lossy().to_ascii_lowercase();
            ensure!(
                name != "session.lock" && !name.starts_with(".minecraft-native-"),
                "protected transaction target"
            );
        }
        first = false;
        path.push(name);
        let metadata = match fs::symlink_metadata(&path) {
            Err(error)
                if allow_absent
                    && components.peek().is_none()
                    && error.kind() == std::io::ErrorKind::NotFound =>
            {
                let parent = path
                    .parent()
                    .context("transaction target has no parent")?
                    .canonicalize()?;
                ensure!(
                    parent.starts_with(base),
                    "transaction path escapes its directory"
                );
                return Ok((path, false));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
            }
            Ok(metadata) => metadata,
        };
        ensure!(
            ordinary(&metadata),
            "transaction path contains a link or reparse point"
        );
        if components.peek().is_some() {
            ensure!(metadata.is_dir(), "transaction parent is not a directory");
        } else {
            ensure!(
                metadata.is_file(),
                "transaction file is not an ordinary file"
            );
        }
    }
    ensure!(!first, "empty transaction path");
    ensure!(
        path.canonicalize()?.starts_with(base),
        "transaction path escapes its directory"
    );
    Ok((path, true))
}

fn checked_file(base: &Path, relative: &str, target: bool) -> Result<PathBuf> {
    Ok(checked_path(base, relative, target, false)?.0)
}

pub(crate) fn checked_target(base: &Path, relative: &str) -> Result<(PathBuf, bool)> {
    checked_path(base, relative, true, true)
}

/// Inspect a directory without following links; only its final component may
/// be absent. Callers must still use create_dir rather than create_dir_all.
pub(crate) fn checked_directory(base: &Path, path: &Path) -> Result<(PathBuf, bool)> {
    let relative = relative(base, path)?;
    relative_path_key(&relative)?;
    let mut current = base.to_path_buf();
    let mut parts = Path::new(&relative).components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            bail!("invalid directory path")
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Err(error)
                if parts.peek().is_none() && error.kind() == std::io::ErrorKind::NotFound =>
            {
                ensure!(
                    current
                        .parent()
                        .context("directory has no parent")?
                        .canonicalize()?
                        .starts_with(base),
                    "directory escapes the world"
                );
                return Ok((current, false));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", current.display()));
            }
            Ok(metadata) => ensure!(
                metadata.is_dir() && ordinary(&metadata),
                "directory path contains a link or non-directory"
            ),
        }
    }
    ensure!(
        current.canonicalize()?.starts_with(base),
        "directory escapes the world"
    );
    Ok((current, true))
}

fn relative(base: &Path, path: &Path) -> Result<String> {
    let path = path
        .strip_prefix(base)
        .context("transaction path is outside its directory")?;
    let text = path
        .to_str()
        .context("transaction path is not valid Unicode")?;
    ensure!(!text.is_empty(), "empty transaction path");
    Ok(text.to_owned())
}

fn digest(path: &Path) -> Result<String> {
    Ok(format!(
        "{:x}",
        sha2::digest::Output::<sha2::Sha256>::from(hash_file(path)?)
    ))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn relative_path_key(value: &str) -> Result<String> {
    let components: Option<Vec<_>> = Path::new(value)
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let components = components.context("invalid transaction path")?;
    ensure!(!components.is_empty(), "empty transaction path");
    let normalized = components.join(std::path::MAIN_SEPARATOR_STR);
    ensure!(
        normalized == value.replace('/', std::path::MAIN_SEPARATOR_STR),
        "non-normalized transaction path"
    );
    Ok(normalized.to_lowercase())
}

/// A corrupt recovery record must not turn rollback into deletion of an
/// arbitrary world file. Only explicitly supported region paths are allowed.
fn valid_created_region(value: &str, kind: &str) -> bool {
    let components: Option<Vec<_>> = Path::new(value)
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let Some(parts) = components else {
        return false;
    };
    if parts.join(std::path::MAIN_SEPARATOR_STR)
        != value.replace('/', std::path::MAIN_SEPARATOR_STR)
    {
        return false;
    }
    if parts.len() < 5 || parts[0] != "dimensions" || parts[parts.len() - 2] != kind {
        return false;
    }
    let namespace = parts[1];
    let dimension_path = parts[2..parts.len() - 2].join("/");
    if crate::world::DimensionId::parse(&format!("{namespace}:{dimension_path}")).is_err() {
        return false;
    }
    let name = parts[parts.len() - 1];
    let pieces: Vec<_> = name.split('.').collect();
    if pieces.len() != 4 || pieces[0] != "r" || pieces[3] != "mca" {
        return false;
    }
    let (Ok(x), Ok(z)) = (pieces[1].parse::<i32>(), pieces[2].parse::<i32>()) else {
        return false;
    };
    name == format!("r.{x}.{z}.mca")
}

fn valid_created_entity_region(value: &str) -> bool {
    valid_created_region(value, "entities")
}

fn valid_created_poi_region(value: &str) -> bool {
    valid_created_region(value, "poi")
}

fn valid_created_terrain_region(value: &str) -> bool {
    valid_created_region(value, "region")
}

/// A new external chunk is only recoverable as part of its owning region's
/// transaction. Keep the canonical spelling to avoid aliases during recovery.
fn external_chunk_region(value: &str) -> Option<String> {
    let parts: Vec<_> = Path::new(value)
        .components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<_>>()?;
    if parts.len() < 5
        || parts[0] != "dimensions"
        || !matches!(parts[parts.len() - 2], "region" | "entities" | "poi")
        || parts.join(std::path::MAIN_SEPARATOR_STR)
            != value.replace('/', std::path::MAIN_SEPARATOR_STR)
    {
        return None;
    }
    let dimension = parts[2..parts.len() - 2].join("/");
    crate::world::DimensionId::parse(&format!("{}:{dimension}", parts[1])).ok()?;
    let name = parts[parts.len() - 1];
    let pieces: Vec<_> = name.split('.').collect();
    if pieces.len() != 4 || pieces[0] != "c" || pieces[3] != "mcc" {
        return None;
    }
    let x = pieces[1].parse::<i32>().ok()?;
    let z = pieces[2].parse::<i32>().ok()?;
    if name != format!("c.{x}.{z}.mcc") {
        return None;
    }
    let mut region = parts[..parts.len() - 1].join(std::path::MAIN_SEPARATOR_STR);
    region.push(std::path::MAIN_SEPARATOR);
    region.push_str(&format!("r.{}.{}.mca", x.div_euclid(32), z.div_euclid(32)));
    Some(region)
}

fn valid_entity_directory(value: &str) -> bool {
    valid_created_entity_region(&format!("{value}{}r.0.0.mca", std::path::MAIN_SEPARATOR))
}

fn valid_poi_directory(value: &str) -> bool {
    valid_created_poi_region(&format!("{value}{}r.0.0.mca", std::path::MAIN_SEPARATOR))
}

fn valid_terrain_directory(value: &str) -> bool {
    valid_created_terrain_region(&format!("{value}{}r.0.0.mca", std::path::MAIN_SEPARATOR))
}

fn valid_created_target(value: &str, version: u32) -> bool {
    valid_created_entity_region(value)
        || (version >= 4 && valid_created_poi_region(value))
        || (version >= 5 && valid_created_weather(value))
        || (version >= 6 && value == "level.dat_old")
        || (version >= 7 && valid_created_random_sequences(value))
        || (version >= 8 && external_chunk_region(value).is_some())
        || (version >= 10 && valid_created_player(value))
        || (version >= 11 && valid_created_world_clocks(value))
        || (version >= 12 && valid_created_terrain_region(value))
        || (version >= 15 && statistics_player_target(value).is_some())
}

fn valid_created_world_clocks(value: &str) -> bool {
    Path::new(value).components().collect::<Vec<_>>()
        == [
            Component::Normal("data".as_ref()),
            Component::Normal("minecraft".as_ref()),
            Component::Normal("world_clocks.dat".as_ref()),
        ]
        && value.replace('/', std::path::MAIN_SEPARATOR_STR)
            == ["data", "minecraft", "world_clocks.dat"].join(std::path::MAIN_SEPARATOR_STR)
}

/// Limit recovery of a newly created player to canonical UUID filenames.
fn valid_created_player(value: &str) -> bool {
    let parts: Vec<_> = Path::new(value).components().collect();
    let [
        Component::Normal(players),
        Component::Normal(data),
        Component::Normal(file),
    ] = parts.as_slice()
    else {
        return false;
    };
    if *players != "players" || *data != "data" {
        return false;
    }
    let Some(name) = file.to_str() else {
        return false;
    };
    let Some(uuid) = name.strip_suffix(".dat") else {
        return false;
    };
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
        && ["players", "data", name].join(std::path::MAIN_SEPARATOR_STR)
            == value.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// A statistics replacement must share a transaction with the matching player.
fn statistics_player_target(value: &str) -> Option<String> {
    let parts = Path::new(value).components().collect::<Vec<_>>();
    let [
        Component::Normal(players),
        Component::Normal(stats),
        Component::Normal(file),
    ] = parts.as_slice()
    else {
        return None;
    };
    if *players != "players" || *stats != "stats" {
        return None;
    }
    let name = file.to_str()?;
    let uuid = name.strip_suffix(".json")?;
    if ["players", "stats", name].join(std::path::MAIN_SEPARATOR_STR)
        != value.replace('/', std::path::MAIN_SEPARATOR_STR)
    {
        return None;
    }
    let player = ["players", "data", &format!("{uuid}.dat")].join(std::path::MAIN_SEPARATOR_STR);
    valid_created_player(&player).then_some(player)
}

fn valid_created_random_sequences(value: &str) -> bool {
    Path::new(value).components().collect::<Vec<_>>()
        == [
            Component::Normal("data".as_ref()),
            Component::Normal("minecraft".as_ref()),
            Component::Normal("random_sequences.dat".as_ref()),
        ]
}

fn valid_created_weather(value: &str) -> bool {
    let components: Vec<_> = Path::new(value).components().collect();
    components
        == [
            Component::Normal("data".as_ref()),
            Component::Normal("minecraft".as_ref()),
            Component::Normal("weather.dat".as_ref()),
        ]
}

fn valid_absent_directory(value: &str, version: u32) -> bool {
    valid_entity_directory(value)
        || (version >= 4 && valid_poi_directory(value))
        || (version >= 13 && valid_terrain_directory(value))
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    ensure!(
        matches!(
            manifest.version,
            1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15
        ),
        "unsupported transaction version"
    );
    ensure!(
        (!manifest.files.is_empty()
            || !manifest.absent_dependencies.is_empty()
            || !manifest.absent_directories.is_empty())
            && manifest.files.len()
                + manifest.dependencies.len()
                + manifest.absent_dependencies.len()
                + manifest.absent_directories.len()
                + manifest.deletions.len()
                <= 4096,
        "invalid transaction file count"
    );
    let mut targets = BTreeSet::new();
    let mut backups = BTreeSet::new();
    let file_targets = manifest
        .files
        .iter()
        .map(|record| relative_path_key(&record.target))
        .collect::<Result<BTreeSet<_>>>()?;
    if let Some(fingerprint) = &manifest.pack_tree {
        ensure!(
            manifest.version >= 14 && valid_digest(fingerprint),
            "invalid pack tree dependency"
        );
        let prefix = format!("datapacks{}", std::path::MAIN_SEPARATOR);
        for target in manifest
            .files
            .iter()
            .map(|r| &r.target)
            .chain(manifest.dependencies.iter().map(|r| &r.target))
            .chain(manifest.deletions.iter().map(|r| &r.target))
            .chain(manifest.absent_dependencies.iter())
            .chain(manifest.absent_directories.iter())
        {
            let key = relative_path_key(target)?;
            ensure!(
                key != "datapacks" && !key.starts_with(&prefix),
                "pack tree overlaps a transaction target"
            );
        }
    }
    for record in &manifest.files {
        ensure!(
            targets.insert(relative_path_key(&record.target)?),
            "duplicate transaction target"
        );
        ensure!(
            valid_digest(&record.replacement),
            "invalid transaction hash"
        );
        match (&record.backup, &record.original) {
            (Some(backup), Some(original)) => {
                ensure!(
                    backups.insert(relative_path_key(backup)?),
                    "duplicate transaction backup"
                );
                ensure!(valid_digest(original), "invalid transaction hash");
            }
            (None, None) if manifest.version >= 2 => ensure!(
                valid_created_target(&record.target, manifest.version),
                "invalid created file path"
            ),
            _ => bail!("invalid transaction original"),
        }
        if record.original.is_none()
            && let Some(region) = external_chunk_region(&record.target)
        {
            ensure!(
                file_targets.contains(&relative_path_key(&region)?),
                "created external chunk requires its region in the same transaction"
            );
        }
        if record.original.is_none() && valid_created_player(&record.target) {
            ensure!(
                manifest
                    .files
                    .iter()
                    .any(|level| level.target == "level.dat" && level.original.is_some()),
                "created player requires level.dat in the same transaction"
            );
        }
        if manifest.version >= 15
            && let Some(player) = statistics_player_target(&record.target)
        {
            ensure!(
                file_targets.contains(&relative_path_key(&player)?),
                "statistics require matching player data in the same transaction"
            );
        }
    }
    for record in &manifest.dependencies {
        ensure!(
            targets.insert(relative_path_key(&record.target)?),
            "duplicate transaction target"
        );
        ensure!(
            backups.insert(relative_path_key(&record.backup)?),
            "duplicate transaction backup"
        );
        ensure!(valid_digest(&record.original), "invalid transaction hash");
    }
    if let Some(record) = &manifest.pack_level {
        ensure!(
            manifest.version >= 14 && manifest.pack_tree.is_some() && record.target == "level.dat",
            "invalid pack selection dependency"
        );
        ensure!(
            targets.insert(relative_path_key(&record.target)?)
                && backups.insert(relative_path_key(&record.backup)?)
                && valid_digest(&record.original),
            "duplicate or invalid pack selection dependency"
        );
    }
    ensure!(
        manifest.version >= 9 || manifest.deletions.is_empty(),
        "invalid transaction version for deletions"
    );
    for record in &manifest.deletions {
        let region =
            external_chunk_region(&record.target).context("invalid deleted external chunk path")?;
        ensure!(
            file_targets.contains(&relative_path_key(&region)?),
            "deleted external chunk requires its region in the same transaction"
        );
        ensure!(
            targets.insert(relative_path_key(&record.target)?),
            "duplicate transaction target"
        );
        ensure!(
            backups.insert(relative_path_key(&record.backup)?),
            "duplicate transaction backup"
        );
        ensure!(valid_digest(&record.original), "invalid transaction hash");
    }
    ensure!(
        manifest.version >= 2 || manifest.absent_dependencies.is_empty(),
        "invalid transaction version for absent dependencies"
    );
    for target in &manifest.absent_dependencies {
        ensure!(
            valid_created_target(target, manifest.version),
            "invalid absent region path"
        );
        ensure!(
            targets.insert(relative_path_key(target)?),
            "duplicate transaction target"
        );
    }
    ensure!(
        manifest.version >= 3 || manifest.absent_directories.is_empty(),
        "invalid transaction version for absent directories"
    );
    for directory in &manifest.absent_directories {
        ensure!(
            valid_absent_directory(directory, manifest.version),
            "invalid absent region directory path"
        );
        let key = relative_path_key(directory)?;
        ensure!(targets.insert(key.clone()), "duplicate transaction target");
        let prefix = format!("{key}{}", std::path::MAIN_SEPARATOR);
        ensure!(
            !targets.iter().any(|target| target.starts_with(&prefix)),
            "absent directory overlaps a transaction target"
        );
    }
    let mut stages = BTreeSet::new();
    for record in &manifest.files {
        let Some(stage) = &record.stage else { continue };
        let stage_path = Path::new(stage);
        let target_path = Path::new(&record.target);
        ensure!(
            stage_path.parent() == target_path.parent(),
            "staged file is outside the target directory"
        );
        let name = stage_path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid staged filename")?;
        ensure!(
            name.starts_with(".native-region-") || name.starts_with(".native-stage-"),
            "invalid staged filename"
        );
        ensure!(
            stages.insert(relative_path_key(stage)?)
                && !targets.contains(&relative_path_key(stage)?),
            "duplicate staged file"
        );
    }
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("transaction file has no parent")?;
    let mut stage = tempfile::Builder::new()
        .prefix(".native-record-")
        .tempfile_in(parent)?;
    stage.write_all(bytes)?;
    stage.as_file().sync_all()?;
    stage.persist_noclobber(path).map_err(|error| error.error)?;
    Ok(())
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut result)?;
    ensure!(
        result.len() as u64 <= limit,
        "transaction record is too large"
    );
    Ok(result)
}

#[cfg(test)]
fn prepare(
    root: &Path,
    backup_dir: &Path,
    files: Vec<Replacement>,
    dependencies: Vec<Dependency>,
) -> Result<Prepared> {
    prepare_with_deletions(root, backup_dir, files, dependencies, Vec::new())
}

fn prepare_with_deletions(
    root: &Path,
    backup_dir: &Path,
    files: Vec<Replacement>,
    dependencies: Vec<Dependency>,
    deletions: Vec<Deletion>,
) -> Result<Prepared> {
    ensure_no_pending(root)?;
    let backups = root.join(".minecraft-native-backups");
    let backup_root = backups
        .canonicalize()
        .context("backup directory is missing")?;
    ensure!(
        backup_root.parent() == Some(root),
        "backup directory is outside the world"
    );
    let meta = fs::symlink_metadata(&backups)?;
    ensure!(
        meta.is_dir() && ordinary(&meta),
        "backup directory is not ordinary"
    );
    let backup_meta = fs::symlink_metadata(backup_dir)?;
    ensure!(
        backup_meta.is_dir() && ordinary(&backup_meta),
        "transaction backup is not an ordinary directory"
    );
    let backup_dir = backup_dir
        .canonicalize()
        .context("transaction backup is missing")?;
    ensure!(
        backup_dir.parent() == Some(backup_root.as_path()),
        "transaction backup is outside the backup directory"
    );
    let mut records = Vec::with_capacity(files.len());
    for file in &files {
        let target = relative(root, &file.target)?;
        let (path, exists) = checked_target(root, &target)?;
        let (backup, original) = match (&file.backup, file.original_hash) {
            (Some(backup), Some(hash)) => {
                let backup = relative(&backup_dir, backup)?;
                let original = format!("{:x}", sha2::digest::Output::<sha2::Sha256>::from(hash));
                ensure!(
                    exists && digest(&path)? == original,
                    "world file changed during staging"
                );
                ensure!(
                    digest(&checked_file(&backup_dir, &backup, false)?)? == original,
                    "world backup does not match the original"
                );
                (Some(backup), Some(original))
            }
            (None, None) => {
                ensure!(!exists, "world file appeared during staging");
                (None, None)
            }
            _ => bail!("transaction original and backup must both be present or absent"),
        };
        ensure!(
            file.stage.path().parent() == file.target.parent(),
            "staged file is not in the target directory"
        );
        file.stage.as_file().sync_all()?;
        records.push(FileRecord {
            target,
            backup,
            original,
            replacement: digest(file.stage.path())?,
            stage: Some(relative(root, file.stage.path())?),
        });
    }
    let mut dependency_records = Vec::with_capacity(dependencies.len());
    let mut absent_dependencies = Vec::new();
    let mut absent_directories = Vec::new();
    let mut pack_tree = None;
    let mut pack_level = None;
    for dependency in &dependencies {
        match dependency {
            Dependency::Present { target, backup } => {
                let target = relative(root, target)?;
                let backup = relative(&backup_dir, backup)?;
                let original = digest(&checked_file(&backup_dir, &backup, false)?)?;
                ensure!(
                    digest(&checked_file(root, &target, true)?)? == original,
                    "world dependency changed during staging"
                );
                dependency_records.push(DependencyRecord {
                    target,
                    backup,
                    original,
                });
            }
            Dependency::Absent { target } => {
                let target = relative(root, target)?;
                ensure!(
                    valid_created_entity_region(&target)
                        || valid_created_poi_region(&target)
                        || valid_created_terrain_region(&target),
                    "invalid absent region path"
                );
                ensure!(
                    !checked_target(root, &target)?.1,
                    "absent world dependency appeared during staging"
                );
                absent_dependencies.push(target);
            }
            Dependency::AbsentDirectory { target } => {
                let target_relative = relative(root, target)?;
                ensure!(
                    valid_absent_directory(&target_relative, 13),
                    "invalid absent region directory path"
                );
                ensure!(
                    !checked_directory(root, target)?.1,
                    "absent entity directory appeared during staging"
                );
                absent_directories.push(target_relative);
            }
            Dependency::PackTree { fingerprint } => {
                ensure!(pack_tree.is_none(), "duplicate pack tree dependency");
                ensure!(
                    native_resources::datapack_snapshot::source_fingerprint(root)? == *fingerprint,
                    "world data packs changed during staging"
                );
                pack_tree = Some(format!(
                    "{:x}",
                    sha2::digest::Output::<sha2::Sha256>::from(*fingerprint)
                ));
            }
            Dependency::PackLevel { target, backup } => {
                ensure!(pack_level.is_none(), "duplicate pack selection dependency");
                let target = relative(root, target)?;
                ensure!(target == "level.dat", "invalid pack selection target");
                let backup = relative(&backup_dir, backup)?;
                let original = digest(&checked_file(&backup_dir, &backup, false)?)?;
                ensure!(
                    digest(&checked_file(root, &target, true)?)? == original,
                    "pack selection changed during staging"
                );
                pack_level = Some(DependencyRecord {
                    target,
                    backup,
                    original,
                });
            }
        }
    }
    let mut deleted_records = Vec::with_capacity(deletions.len());
    for deletion in &deletions {
        let target = relative(root, &deletion.target)?;
        let backup = relative(&backup_dir, &deletion.backup)?;
        let original = digest(&checked_file(&backup_dir, &backup, false)?)?;
        ensure!(
            digest(&checked_file(root, &target, true)?)? == original,
            "world file changed during deletion staging"
        );
        deleted_records.push(DependencyRecord {
            target,
            backup,
            original,
        });
    }
    let manifest = Manifest {
        version: if records
            .iter()
            .any(|record| statistics_player_target(&record.target).is_some())
        {
            15
        } else if pack_tree.is_some() {
            14
        } else if absent_directories
            .iter()
            .any(|target| valid_terrain_directory(target))
        {
            13
        } else if absent_dependencies
            .iter()
            .any(|target| valid_created_terrain_region(target))
            || records.iter().any(|record| {
                record.original.is_none() && valid_created_terrain_region(&record.target)
            })
        {
            12
        } else if records
            .iter()
            .any(|record| record.original.is_none() && valid_created_world_clocks(&record.target))
        {
            11
        } else if records
            .iter()
            .any(|record| record.original.is_none() && valid_created_player(&record.target))
        {
            10
        } else if !deleted_records.is_empty() {
            9
        } else if records.iter().any(|record| {
            record.original.is_none() && external_chunk_region(&record.target).is_some()
        }) {
            8
        } else if records.iter().any(|record| {
            record.original.is_none() && valid_created_random_sequences(&record.target)
        }) {
            7
        } else if records
            .iter()
            .any(|record| record.original.is_none() && record.target == "level.dat_old")
        {
            6
        } else if records
            .iter()
            .any(|record| record.original.is_none() && valid_created_weather(&record.target))
        {
            5
        } else if records
            .iter()
            .any(|record| record.original.is_none() && valid_created_poi_region(&record.target))
            || absent_dependencies
                .iter()
                .any(|target| valid_created_poi_region(target))
            || absent_directories
                .iter()
                .any(|target| valid_poi_directory(target))
        {
            4
        } else if !absent_directories.is_empty() {
            3
        } else if !absent_dependencies.is_empty()
            || records.iter().any(|record| record.original.is_none())
        {
            2
        } else {
            1
        },
        files: records,
        dependencies: dependency_records,
        absent_dependencies,
        absent_directories,
        deletions: deleted_records,
        pack_tree,
        pack_level,
    };
    validate_manifest(&manifest)?;
    let bytes = serde_json::to_vec(&manifest)?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST,
        "transaction record is too large"
    );
    write_new(&backup_dir.join(MANIFEST), &bytes)?;
    let name = backup_dir
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid backup directory name")?;
    ensure!(valid_backup_name(name), "invalid transaction backup name");
    write_new(&root.join(PENDING), name.as_bytes())?;
    Ok(Prepared {
        backup_dir,
        manifest,
        files,
    })
}

fn valid_backup_name(name: &str) -> bool {
    (name.starts_with("region-") || name.starts_with("transaction-"))
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn check_dependencies(root: &Path, manifest: &Manifest) -> Result<()> {
    for dependency in &manifest.dependencies {
        let path = checked_file(root, &dependency.target, true)?;
        ensure!(
            digest(&path)? == dependency.original,
            "world dependency changed: {}",
            path.display()
        );
    }
    for relative in &manifest.absent_dependencies {
        let (path, exists) = checked_target(root, relative)?;
        ensure!(
            !exists,
            "absent world dependency appeared: {}",
            path.display()
        );
    }
    for relative in &manifest.absent_directories {
        let (path, exists) = checked_directory(root, &root.join(relative))?;
        ensure!(
            !exists,
            "absent entity directory appeared: {}",
            path.display()
        );
    }
    Ok(())
}

fn check_pack_tree(root: &Path, manifest: &Manifest) -> Result<()> {
    if let Some(expected) = &manifest.pack_tree {
        let actual = native_resources::datapack_snapshot::source_fingerprint(root)?;
        let actual = format!("{:x}", sha2::digest::Output::<sha2::Sha256>::from(actual));
        ensure!(
            actual == *expected,
            "world data packs changed during transaction"
        );
    }
    if let Some(level) = &manifest.pack_level {
        let path = checked_file(root, &level.target, true)?;
        ensure!(
            digest(&path)? == level.original,
            "world data pack selection changed during transaction"
        );
    }
    Ok(())
}

fn replace_one(root: &Path, record: &FileRecord, file: Replacement) -> Result<()> {
    let (target, exists) = checked_target(root, &record.target)?;
    match &record.original {
        Some(original) => ensure!(
            exists && digest(&target)? == *original,
            "world file changed before replacement: {}",
            target.display()
        ),
        None => ensure!(
            !exists,
            "world file appeared before creation: {}",
            target.display()
        ),
    }
    ensure!(
        digest(file.stage.path())? == record.replacement,
        "staged world file changed"
    );
    if record.original.is_some() {
        file.stage.persist(&target).map_err(|error| error.error)
    } else {
        file.stage
            .persist_noclobber(&target)
            .map_err(|error| error.error)
    }
    .with_context(|| format!("cannot atomically install {}", target.display()))?;
    Ok(())
}

pub(crate) fn commit(
    root: &Path,
    backup_dir: &Path,
    files: Vec<Replacement>,
    dependencies: Vec<Dependency>,
) -> Result<()> {
    commit_with_deletions(root, backup_dir, files, dependencies, Vec::new())
}

pub(crate) fn commit_with_deletions(
    root: &Path,
    backup_dir: &Path,
    files: Vec<Replacement>,
    dependencies: Vec<Dependency>,
    deletions: Vec<Deletion>,
) -> Result<()> {
    let prepared = prepare_with_deletions(root, backup_dir, files, dependencies, deletions)?;
    let result = (|| -> Result<()> {
        check_dependencies(root, &prepared.manifest)?;
        check_pack_tree(root, &prepared.manifest)?;
        for (record, file) in prepared.manifest.files.iter().zip(prepared.files) {
            replace_one(root, record, file)?;
        }
        for record in &prepared.manifest.deletions {
            let target = checked_file(root, &record.target, true)?;
            ensure!(
                digest(&target)? == record.original,
                "world file changed before deletion: {}",
                target.display()
            );
            fs::remove_file(&target).context("cannot delete external chunk")?;
        }
        for record in &prepared.manifest.files {
            let target = checked_file(root, &record.target, true)?;
            ensure!(
                digest(&target)? == record.replacement,
                "replaced world file changed"
            );
        }
        for record in &prepared.manifest.deletions {
            ensure!(
                !checked_target(root, &record.target)?.1,
                "deleted world file reappeared"
            );
        }
        check_dependencies(root, &prepared.manifest)?;
        check_pack_tree(root, &prepared.manifest)?;
        write_new(&prepared.backup_dir.join(COMPLETED), b"committed\n")?;
        fs::remove_file(root.join(PENDING)).context("cannot clear completed transaction record")?;
        Ok(())
    })();
    if let Err(error) = result {
        let committed = fs::read(prepared.backup_dir.join(COMPLETED))
            .is_ok_and(|content| content == b"committed\n");
        return match recover(root) {
            Ok(_) if committed => Ok(()),
            Ok(_) => Err(error),
            Err(recovery) => {
                let status = if committed {
                    "the transaction was committed; cleanup stopped"
                } else {
                    "automatic recovery stopped"
                };
                Err(error.context(format!(
                    "{status}: {recovery:#}; backup retained at {}",
                    prepared.backup_dir.display()
                )))
            }
        };
    }
    Ok(())
}

/// Idempotently restore every original, provided no target was changed by an
/// outside writer. A partial restore is safe to retry after another interruption.
pub(crate) fn recover(root: &Path) -> Result<bool> {
    Ok(recover_with_status(root)? != crate::save::WorldSaveRecovery::NoPending)
}

/// Recover while retaining whether a save had already committed. A caller
/// holding a frozen live session must not resume it after a committed write.
pub(crate) fn recover_with_status(root: &Path) -> Result<crate::save::WorldSaveRecovery> {
    use crate::save::WorldSaveRecovery;
    let marker = root.join(PENDING);
    match fs::symlink_metadata(&marker) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorldSaveRecovery::NoPending);
        }
        Err(error) => return Err(error.into()),
        Ok(meta) => ensure!(
            meta.is_file() && ordinary(&meta),
            "invalid pending transaction record"
        ),
    }
    let name = String::from_utf8(read_limited(&marker, 128)?)?;
    ensure!(
        valid_backup_name(&name),
        "invalid pending backup directory name"
    );
    let backups = root.join(".minecraft-native-backups");
    let backup_meta =
        fs::symlink_metadata(&backups).context("recovery backup directory is unavailable")?;
    ensure!(
        backup_meta.is_dir() && ordinary(&backup_meta),
        "backup directory is not ordinary"
    );
    let backups = backups.canonicalize()?;
    ensure!(
        backups.parent() == Some(root),
        "backup directory is outside the world"
    );
    let backup_dir = backups.join(name);
    let metadata = fs::symlink_metadata(&backup_dir).context("recovery backup is unavailable")?;
    ensure!(
        metadata.is_dir() && ordinary(&metadata),
        "transaction backup is not an ordinary directory"
    );
    let backup_dir = backup_dir.canonicalize()?;
    ensure!(
        backup_dir.parent() == Some(backups.as_path()),
        "transaction backup is outside the backup directory"
    );
    let manifest_path = checked_file(&backup_dir, MANIFEST, false)?;
    let manifest: Manifest = serde_json::from_slice(&read_limited(&manifest_path, MAX_MANIFEST)?)
        .context("invalid transaction manifest")?;
    validate_manifest(&manifest)?;
    let finished = backup_dir.join(COMPLETED);
    match fs::symlink_metadata(&finished) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && ordinary(&meta),
                "invalid completed transaction record"
            );
            let content = read_limited(&finished, 32)?;
            ensure!(
                content == b"committed\n" || content == b"rolled_back\n",
                "invalid completed transaction record"
            );
            fs::remove_file(&marker)?;
            return Ok(if content == b"committed\n" {
                WorldSaveRecovery::Committed
            } else {
                WorldSaveRecovery::RolledBack
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Check everything before replacing anything, including unchanged external
    // chunk dependencies. Never overwrite a file altered by another writer.
    check_dependencies(root, &manifest)?;
    for record in &manifest.dependencies {
        ensure!(
            digest(&checked_file(&backup_dir, &record.backup, false)?)? == record.original,
            "dependency backup changed"
        );
    }
    for record in &manifest.deletions {
        let (target, exists) = checked_target(root, &record.target)?;
        ensure!(
            !exists || digest(&target)? == record.original,
            "deleted world file was changed outside the transaction: {}",
            target.display()
        );
        ensure!(
            digest(&checked_file(&backup_dir, &record.backup, false)?)? == record.original,
            "deleted world file backup changed"
        );
    }
    for record in &manifest.files {
        let (target, exists) = checked_target(root, &record.target)?;
        match (&record.original, &record.backup) {
            (Some(original), Some(backup)) => {
                ensure!(
                    exists,
                    "world file was changed outside the transaction: {}",
                    target.display()
                );
                let actual = digest(&target)?;
                ensure!(
                    actual == *original || actual == record.replacement,
                    "world file was changed outside the transaction: {}",
                    target.display()
                );
                ensure!(
                    digest(&checked_file(&backup_dir, backup, false)?)? == *original,
                    "world backup changed"
                );
            }
            (None, None) => ensure!(
                !exists || digest(&target)? == record.replacement,
                "world file was changed outside the transaction: {}",
                target.display()
            ),
            _ => bail!("invalid transaction original"),
        }
    }
    for record in &manifest.deletions {
        let (target, exists) = checked_target(root, &record.target)?;
        if exists {
            ensure!(
                digest(&target)? == record.original,
                "world file changed during recovery"
            );
            continue;
        }
        let backup = checked_file(&backup_dir, &record.backup, false)?;
        let mut stage = tempfile::Builder::new()
            .prefix(".native-restore-")
            .tempfile_in(target.parent().context("target has no parent")?)?;
        std::io::copy(&mut File::open(backup)?, stage.as_file_mut())?;
        stage.as_file().sync_all()?;
        ensure!(
            digest(stage.path())? == record.original,
            "restored backup failed verification"
        );
        stage
            .persist_noclobber(&target)
            .map_err(|error| error.error)
            .context("cannot restore deleted external chunk")?;
    }
    for record in &manifest.files {
        let (target, exists) = checked_target(root, &record.target)?;
        let Some(original) = &record.original else {
            if exists {
                ensure!(
                    digest(&target)? == record.replacement,
                    "world file changed during recovery"
                );
                fs::remove_file(&target).context("cannot remove created transaction file")?;
            }
            continue;
        };
        ensure!(exists, "world file changed during recovery");
        let actual = digest(&target)?;
        if actual == *original {
            continue;
        }
        ensure!(
            actual == record.replacement,
            "world file changed during recovery"
        );
        let backup = checked_file(
            &backup_dir,
            record
                .backup
                .as_deref()
                .context("missing transaction backup")?,
            false,
        )?;
        let mut stage = tempfile::Builder::new()
            .prefix(".native-restore-")
            .tempfile_in(target.parent().context("target has no parent")?)?;
        std::io::copy(&mut File::open(backup)?, stage.as_file_mut())?;
        stage.as_file().sync_all()?;
        ensure!(
            digest(stage.path())? == *original,
            "restored backup failed verification"
        );
        stage
            .persist(&target)
            .map_err(|error| error.error)
            .context("cannot restore transaction backup")?;
    }
    for record in &manifest.files {
        let Some(relative) = &record.stage else {
            continue;
        };
        let path = root.join(relative);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(meta) if !meta.is_file() || !ordinary(&meta) => continue,
            Ok(_) => {}
        }
        let stage = checked_file(root, relative, true)?;
        // A modified temporary file may belong to somebody else; keep it.
        if digest(&stage)? == record.replacement {
            fs::remove_file(stage).context("cannot remove a recovered staging file")?;
        }
    }
    check_dependencies(root, &manifest)?;
    for record in &manifest.files {
        let (target, exists) = checked_target(root, &record.target)?;
        let unchanged = match &record.original {
            Some(original) => exists && digest(&target)? == *original,
            None => !exists,
        };
        ensure!(
            unchanged,
            "world file changed during recovery: {}",
            target.display()
        );
    }
    for record in &manifest.deletions {
        let target = checked_file(root, &record.target, true)?;
        ensure!(
            digest(&target)? == record.original,
            "world file changed during recovery: {}",
            target.display()
        );
    }
    write_new(&finished, b"rolled_back\n")?;
    fs::remove_file(&marker)?;
    Ok(WorldSaveRecovery::RolledBack)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{
        save::WorldWriteGuard,
        world::{DimensionId, WorldReader},
    };

    const OLD_REGION: &[u8] = b"original region data";
    const NEW_REGION: &[u8] = b"replacement region data";
    const OLD_PLAYER: &[u8] = b"original player data";
    const NEW_PLAYER: &[u8] = b"replacement player data";
    const EXTERNAL: &[u8] = b"external chunk data";

    fn fixture() -> tempfile::TempDir {
        let parent =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/transaction-test-temp");
        fs::create_dir_all(&parent).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("world-")
            .tempdir_in(parent)
            .unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("dimensions/minecraft/overworld/region")).unwrap();
        fs::create_dir_all(root.join("dimensions/minecraft/overworld/entities")).unwrap();
        fs::create_dir_all(root.join("players/data")).unwrap();
        fs::create_dir_all(root.join(".minecraft-native-backups/transaction-fixture")).unwrap();
        fs::write(
            root.join("dimensions/minecraft/overworld/region/r.0.0.mca"),
            OLD_REGION,
        )
        .unwrap();
        fs::write(
            root.join("dimensions/minecraft/overworld/region/c.2.0.mcc"),
            EXTERNAL,
        )
        .unwrap();
        fs::write(root.join("players/data/player.dat"), OLD_PLAYER).unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        fs::write(backup.join("region-original"), OLD_REGION).unwrap();
        fs::write(backup.join("player-original"), OLD_PLAYER).unwrap();
        fs::write(backup.join("external-original"), EXTERNAL).unwrap();
        dir
    }

    fn replacements(root: &Path) -> (Vec<Replacement>, Vec<Dependency>) {
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let values = [
            (
                "dimensions/minecraft/overworld/region/r.0.0.mca",
                "region-original",
                NEW_REGION,
            ),
            ("players/data/player.dat", "player-original", NEW_PLAYER),
        ];
        let files = values
            .into_iter()
            .map(|(target, backup_name, value)| {
                let target = root.join(target);
                let original_hash = hash_file(&target).unwrap();
                let mut stage = tempfile::Builder::new()
                    .prefix(".native-stage-")
                    .tempfile_in(target.parent().unwrap())
                    .unwrap();
                stage.write_all(value).unwrap();
                Replacement {
                    target,
                    backup: Some(backup.join(backup_name)),
                    stage,
                    original_hash: Some(original_hash),
                }
            })
            .collect();
        let deps = vec![Dependency::Present {
            target: root.join("dimensions/minecraft/overworld/region/c.2.0.mcc"),
            backup: backup.join("external-original"),
        }];
        (files, deps)
    }

    fn start(root: &Path) -> Prepared {
        let (files, dependencies) = replacements(root);
        prepare(
            root,
            &root.join(".minecraft-native-backups/transaction-fixture"),
            files,
            dependencies,
        )
        .unwrap()
    }

    fn created_region(root: &Path) -> Replacement {
        let target = root.join("dimensions/minecraft/overworld/entities/r.1.0.mca");
        let mut stage = tempfile::Builder::new()
            .prefix(".native-region-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new region").unwrap();
        Replacement {
            target,
            backup: None,
            original_hash: None,
            stage,
        }
    }

    fn created_poi_region(root: &Path) -> Replacement {
        let target = root.join("dimensions/minecraft/overworld/poi/r.-1.0.mca");
        let mut stage = tempfile::Builder::new()
            .prefix(".native-region-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new poi region").unwrap();
        Replacement {
            target,
            backup: None,
            original_hash: None,
            stage,
        }
    }

    #[test]
    fn new_file_commits_without_overwriting_an_existing_target() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let new = created_region(&root);
        let path = new.target.clone();
        commit(&root, &backup, vec![new], vec![]).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new region");
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(backup.join(MANIFEST)).unwrap()).unwrap();
        assert_eq!(manifest.version, 2);
        assert!(manifest.files[0].original.is_none());
    }

    #[test]
    fn new_file_creation_never_clobbers_an_outside_writer() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let new = created_region(&root);
        let path = new.target.clone();
        let mut prepared = prepare(&root, &backup, vec![new], vec![]).unwrap();
        fs::write(&path, b"outside writer").unwrap();
        assert!(replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).is_err());
        drop(prepared);
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"outside writer");
        fs::remove_file(&path).unwrap();
        assert!(recover(&root).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn changed_existing_source_is_rejected_before_transaction_is_recorded() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (files, dependencies) = replacements(&root);
        let target = files[0].target.clone();
        fs::write(&target, b"outside writer").unwrap();
        assert!(prepare(&root, &backup, files, dependencies).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        assert!(!root.join(PENDING).exists());
    }

    #[test]
    fn pack_tree_change_is_checked_and_recovery_preserves_the_new_pack() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let pack = root.join("datapacks/test.zip");
        fs::create_dir(root.join("datapacks")).unwrap();
        fs::write(&pack, b"original pack").unwrap();
        let level = root.join("level.dat");
        let level_backup = backup.join("pack-level-original");
        fs::write(&level, b"original selection").unwrap();
        fs::copy(&level, &level_backup).unwrap();
        let fingerprint = native_resources::datapack_snapshot::source_fingerprint(&root).unwrap();
        let (files, mut dependencies) = replacements(&root);
        dependencies.push(Dependency::PackTree { fingerprint });
        dependencies.push(Dependency::PackLevel {
            target: level.clone(),
            backup: level_backup,
        });
        let mut prepared = prepare(&root, &backup, files, dependencies).unwrap();
        assert_eq!(prepared.manifest.version, 14);
        assert!(check_pack_tree(&root, &prepared.manifest).is_ok());
        fs::write(&level, b"changed selection").unwrap();
        assert!(check_pack_tree(&root, &prepared.manifest).is_err());
        fs::write(&level, b"original selection").unwrap();
        prepared.manifest.version = 13;
        assert!(validate_manifest(&prepared.manifest).is_err());
        prepared.manifest.version = 14;
        let original_target = prepared.manifest.files[0].target.clone();
        prepared.manifest.files[0].target = "datapacks/test.zip".into();
        assert!(
            format!("{:#}", validate_manifest(&prepared.manifest).unwrap_err())
                .contains("pack tree overlaps")
        );
        prepared.manifest.files[0].target = original_target;
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        fs::write(&pack, b"changed pack").unwrap();
        fs::write(&level, b"changed selection").unwrap();
        assert!(check_pack_tree(&root, &prepared.manifest).is_err());
        drop(prepared);
        assert!(recover(&root).unwrap());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
        assert_eq!(fs::read(&pack).unwrap(), b"changed pack");
        assert_eq!(fs::read(&level).unwrap(), b"changed selection");
    }

    #[test]
    fn created_terrain_region_has_versioned_paths_and_recovers_after_interruption() {
        let region = "dimensions/minecraft/overworld/region/r.-1.2.mca";
        assert!(!valid_created_target(region, 11));
        assert!(valid_created_target(region, 12));
        for invalid in [
            "dimensions/minecraft/overworld/region/r.01.0.mca",
            "dimensions/minecraft/../region/r.0.0.mca",
            "dimensions/minecraft/overworld/region/session.lock",
            "players/data/r.0.0.mca",
        ] {
            assert!(!valid_created_target(invalid, 12), "{invalid}");
        }
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join(region);
        let mut stage = tempfile::Builder::new()
            .prefix(".native-region-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"generated terrain").unwrap();
        let file = Replacement {
            target: target.clone(),
            backup: None,
            stage,
            original_hash: None,
        };
        let mut prepared = prepare(&root, &backup, vec![file], vec![]).unwrap();
        assert_eq!(prepared.manifest.version, 12);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        assert_eq!(fs::read(&target).unwrap(), b"generated terrain");
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
    }

    #[test]
    fn created_world_clocks_recover_only_the_expected_canonical_file() {
        let clock = "data/minecraft/world_clocks.dat";
        assert!(!valid_created_target(clock, 10));
        assert!(valid_created_target(clock, 11));
        for invalid in [
            "data/minecraft/world_clocks.dat_old",
            "data/example/world_clocks.dat",
            "data/minecraft/../world_clocks.dat",
            "players/data/world_clocks.dat",
        ] {
            assert!(!valid_created_target(invalid, 11), "{invalid}");
        }
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join(clock);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new world clocks").unwrap();
        let file = Replacement {
            target: target.clone(),
            backup: None,
            stage,
            original_hash: None,
        };
        let mut prepared = prepare(&root, &backup, vec![file], vec![]).unwrap();
        assert_eq!(prepared.manifest.version, 11);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(&target, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        fs::write(&target, b"new world clocks").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
    }

    #[test]
    fn statistics_recovery_requires_matching_player_and_canonical_path() {
        let stats = "players/stats/00000001-ffff-fffe-0000-000300000004.json";
        let player = "players/data/00000001-ffff-fffe-0000-000300000004.dat";
        assert!(!valid_created_target(stats, 14));
        assert!(valid_created_target(stats, 15));
        for invalid in [
            "players/stats/player.json",
            "players/stats/00000001-FFFF-fffe-0000-000300000004.json",
            "players/stats/00000001-ffff-fffe-0000-000300000004.json.old",
            "players/stats/../00000001-ffff-fffe-0000-000300000004.json",
            "players/other/00000001-ffff-fffe-0000-000300000004.json",
        ] {
            assert!(!valid_created_target(invalid, 15), "{invalid}");
        }
        for replace_player in [false, true] {
            let dir = fixture();
            let root = dir.path().canonicalize().unwrap();
            let backup = root.join(".minecraft-native-backups/transaction-fixture");
            fs::create_dir_all(root.join("players/stats")).unwrap();
            let player_path = root.join(player);
            let stats_path = root.join(stats);
            fs::write(&player_path, OLD_PLAYER).unwrap();
            let player_backup = backup.join("matching-player");
            fs::copy(&player_path, &player_backup).unwrap();
            let mut stats_stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(stats_path.parent().unwrap())
                .unwrap();
            stats_stage.write_all(b"new statistics").unwrap();
            let mut player_stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(player_path.parent().unwrap())
                .unwrap();
            player_stage.write_all(NEW_PLAYER).unwrap();
            let files = vec![
                Replacement {
                    target: stats_path.clone(),
                    backup: None,
                    stage: stats_stage,
                    original_hash: None,
                },
                Replacement {
                    target: player_path.clone(),
                    backup: Some(player_backup),
                    stage: player_stage,
                    original_hash: Some(hash_file(&player_path).unwrap()),
                },
            ];
            let mut prepared = prepare(&root, &backup, files, vec![]).unwrap();
            assert_eq!(prepared.manifest.version, 15);
            let player_record = prepared.manifest.files.pop().unwrap();
            assert!(validate_manifest(&prepared.manifest).is_err());
            prepared.manifest.files.push(player_record);
            replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
            if replace_player {
                replace_one(&root, &prepared.manifest.files[1], prepared.files.remove(0)).unwrap();
            }
            drop(prepared);
            fs::write(&stats_path, b"outside writer").unwrap();
            assert!(recover(&root).is_err());
            assert_eq!(fs::read(&stats_path).unwrap(), b"outside writer");
            fs::write(&stats_path, b"new statistics").unwrap();
            assert!(recover(&root).unwrap());
            assert!(!stats_path.exists());
            assert_eq!(fs::read(&player_path).unwrap(), OLD_PLAYER);
        }
    }

    #[test]
    fn created_player_recovery_requires_canonical_uuid_and_level_transaction() {
        let player = "players/data/00000001-ffff-fffe-0000-000300000004.dat";
        assert!(!valid_created_target(player, 9));
        assert!(valid_created_target(player, 10));
        for invalid in [
            "players/data/player.dat",
            "players/data/00000001-FFFF-fffe-0000-000300000004.dat",
            "players/data/00000001-ffff-fffe-0000-000300000004.dat.old",
            "players/data/../00000001-ffff-fffe-0000-000300000004.dat",
            "players/other/00000001-ffff-fffe-0000-000300000004.dat",
        ] {
            assert!(!valid_created_target(invalid, 10), "{invalid}");
        }
        for replace_level in [false, true] {
            let dir = fixture();
            let root = dir.path().canonicalize().unwrap();
            let backup = root.join(".minecraft-native-backups/transaction-fixture");
            let level = root.join("level.dat");
            fs::write(&level, b"original level").unwrap();
            let level_backup = backup.join("level-original");
            fs::copy(&level, &level_backup).unwrap();
            let target = root.join(player);
            let mut player_stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(target.parent().unwrap())
                .unwrap();
            player_stage.write_all(b"new player").unwrap();
            let mut level_stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(&root)
                .unwrap();
            level_stage.write_all(b"new level").unwrap();
            let files = vec![
                Replacement {
                    target: target.clone(),
                    backup: None,
                    stage: player_stage,
                    original_hash: None,
                },
                Replacement {
                    target: level.clone(),
                    backup: Some(level_backup),
                    stage: level_stage,
                    original_hash: Some(hash_file(&level).unwrap()),
                },
            ];
            let mut prepared = prepare(&root, &backup, files, vec![]).unwrap();
            assert_eq!(prepared.manifest.version, 10);
            let level_record = prepared.manifest.files.pop().unwrap();
            assert!(validate_manifest(&prepared.manifest).is_err());
            prepared.manifest.files.push(level_record);
            replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
            if replace_level {
                replace_one(&root, &prepared.manifest.files[1], prepared.files.remove(0)).unwrap();
            }
            drop(prepared);
            fs::write(&target, b"outside writer").unwrap();
            assert!(recover(&root).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"outside writer");
            fs::write(&target, b"new player").unwrap();
            assert!(recover(&root).unwrap());
            assert!(!target.exists());
            assert_eq!(fs::read(&level).unwrap(), b"original level");
        }
    }

    #[test]
    fn created_weather_recovery_is_versioned_and_refuses_unrelated_paths() {
        let weather = "data/minecraft/weather.dat";
        assert!(!valid_created_target(weather, 4));
        assert!(valid_created_target(weather, 5));
        for invalid in [
            "data/minecraft/game_rules.dat",
            "data/minecraft/world_clocks.dat",
            "data/example/weather.dat",
            "players/data/weather.dat",
            "data/minecraft/../weather.dat",
        ] {
            assert!(!valid_created_target(invalid, 5), "{invalid}");
        }
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join(weather);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new weather").unwrap();
        let file = Replacement {
            target: target.clone(),
            backup: None,
            stage,
            original_hash: None,
        };
        let mut prepared = prepare(&root, &backup, vec![file], vec![]).unwrap();
        assert_eq!(prepared.manifest.version, 5);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(&target, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        fs::write(&target, b"new weather").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
    }

    #[test]
    fn created_random_sequences_recovery_is_versioned_and_safe() {
        let target_path = "data/minecraft/random_sequences.dat";
        assert!(!valid_created_target(target_path, 6));
        assert!(valid_created_target(target_path, 7));
        for invalid in [
            "data/minecraft/random_sequences.dat_old",
            "data/example/random_sequences.dat",
            "data/minecraft/../random_sequences.dat",
        ] {
            assert!(!valid_created_target(invalid, 7));
        }
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join(target_path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new sequences").unwrap();
        let file = Replacement {
            target: target.clone(),
            backup: None,
            stage,
            original_hash: None,
        };
        let mut prepared = prepare(&root, &backup, vec![file], vec![]).unwrap();
        assert_eq!(prepared.manifest.version, 7);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(&target, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        fs::write(&target, b"new sequences").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
    }

    #[test]
    fn created_external_chunks_are_versioned_bound_to_regions_and_recoverable() {
        let path = "dimensions/minecraft/overworld/region/c.3.0.mcc";
        assert!(!valid_created_target(path, 7));
        assert!(valid_created_target(path, 8));
        assert_eq!(
            external_chunk_region("dimensions/example/nested/dimension/entities/c.-1.-33.mcc"),
            Some(format!(
                "dimensions{0}example{0}nested{0}dimension{0}entities{0}r.-1.-2.mca",
                std::path::MAIN_SEPARATOR
            ))
        );
        for invalid in [
            "dimensions/minecraft/overworld/region/c.+3.0.mcc",
            "dimensions/minecraft/overworld/region/c.03.0.mcc",
            "dimensions/minecraft/overworld/region/c.3.0.mcc.old",
            "dimensions/minecraft/overworld/other/c.3.0.mcc",
            "dimensions/minecraft/../region/c.3.0.mcc",
            "players/data/c.3.0.mcc",
        ] {
            assert!(!valid_created_target(invalid, 8), "{invalid}");
        }
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join(path);
        let make_external = || {
            let mut stage = tempfile::Builder::new()
                .prefix(".native-stage-")
                .tempfile_in(target.parent().unwrap())
                .unwrap();
            stage.write_all(b"new external").unwrap();
            Replacement {
                target: target.clone(),
                backup: None,
                stage,
                original_hash: None,
            }
        };
        assert!(prepare(&root, &backup, vec![make_external()], vec![]).is_err());
        assert!(!root.join(PENDING).exists());
        let (mut files, deps) = replacements(&root);
        files.push(make_external());
        let mut prepared = prepare(&root, &backup, files, deps).unwrap();
        assert_eq!(prepared.manifest.version, 8);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(1)).unwrap();
        drop(prepared);
        assert_eq!(fs::read(&target).unwrap(), b"new external");
        fs::write(&target, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        fs::write(&target, b"new external").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
    }

    #[test]
    fn external_chunk_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_EXTERNAL_CHUNK_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let phase = std::env::var("NATIVE_EXTERNAL_CHUNK_CRASH_PHASE").unwrap();
        let (mut files, dependencies) = replacements(&root);
        let target = root.join("dimensions/minecraft/overworld/region/c.3.0.mcc");
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"new external").unwrap();
        files.push(Replacement {
            target,
            backup: None,
            stage,
            original_hash: None,
        });
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let mut prepared = prepare(&root, &backup, files, dependencies).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(2)).unwrap();
        if phase == "both" {
            replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        }
        std::process::exit(24);
    }

    #[test]
    fn interrupted_external_chunk_creation_recovers_across_processes() {
        for phase in ["external", "both"] {
            let dir = fixture();
            let root = dir.path().canonicalize().unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "save_transaction::tests::external_chunk_crash_helper",
                    "--nocapture",
                ])
                .env("NATIVE_EXTERNAL_CHUNK_CRASH_FIXTURE", &root)
                .env("NATIVE_EXTERNAL_CHUNK_CRASH_PHASE", phase)
                .output()
                .unwrap();
            assert_eq!(
                child.status.code(),
                Some(24),
                "{}",
                String::from_utf8_lossy(&child.stderr)
            );
            let external = root.join("dimensions/minecraft/overworld/region/c.3.0.mcc");
            let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
            assert_eq!(fs::read(&external).unwrap(), b"new external");
            assert_eq!(
                fs::read(&region).unwrap(),
                if phase == "both" {
                    NEW_REGION
                } else {
                    OLD_REGION
                }
            );
            assert!(recover(&root).unwrap());
            assert!(!external.exists());
            assert_eq!(fs::read(region).unwrap(), OLD_REGION);
            assert_eq!(
                fs::read(root.join("players/data/player.dat")).unwrap(),
                OLD_PLAYER
            );
            assert!(!root.join(PENDING).exists());
        }
    }

    #[test]
    fn interrupted_existing_external_replacement_restores_both_files() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (mut files, _) = replacements(&root);
        let target = root.join("dimensions/minecraft/overworld/region/c.2.0.mcc");
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(target.parent().unwrap())
            .unwrap();
        stage.write_all(b"replacement external").unwrap();
        files.push(Replacement {
            original_hash: Some(hash_file(&target).unwrap()),
            target: target.clone(),
            backup: Some(backup.join("external-original")),
            stage,
        });
        let mut prepared = prepare(&root, &backup, files, vec![]).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(2)).unwrap();
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        assert_eq!(fs::read(&target).unwrap(), b"replacement external");
        assert!(recover(&root).unwrap());
        assert_eq!(fs::read(&target).unwrap(), EXTERNAL);
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
    }

    #[test]
    fn external_deletion_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_EXTERNAL_DELETE_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let phase = std::env::var("NATIVE_EXTERNAL_DELETE_CRASH_PHASE").unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (files, _) = replacements(&root);
        let target = root.join("dimensions/minecraft/overworld/region/c.2.0.mcc");
        let deletions = vec![Deletion {
            target: target.clone(),
            backup: backup.join("external-original"),
        }];
        let mut prepared =
            prepare_with_deletions(&root, &backup, files, vec![], deletions).unwrap();
        assert_eq!(prepared.manifest.version, 9);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        if phase == "deleted" {
            fs::remove_file(target).unwrap();
        }
        std::process::exit(25);
    }

    #[test]
    fn interrupted_external_deletion_recovers_and_respects_conflicts() {
        for phase in ["region", "deleted"] {
            let dir = fixture();
            let root = dir.path().canonicalize().unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "save_transaction::tests::external_deletion_crash_helper",
                    "--nocapture",
                ])
                .env("NATIVE_EXTERNAL_DELETE_CRASH_FIXTURE", &root)
                .env("NATIVE_EXTERNAL_DELETE_CRASH_PHASE", phase)
                .output()
                .unwrap();
            assert_eq!(
                child.status.code(),
                Some(25),
                "{}",
                String::from_utf8_lossy(&child.stderr)
            );
            let target = root.join("dimensions/minecraft/overworld/region/c.2.0.mcc");
            let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
            assert_eq!(target.exists(), phase == "region");
            fs::write(&target, b"outside writer").unwrap();
            assert!(recover(&root).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"outside writer");
            assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
            if phase == "region" {
                fs::write(&target, EXTERNAL).unwrap();
            } else {
                fs::remove_file(&target).unwrap();
            }
            assert!(recover(&root).unwrap());
            assert_eq!(fs::read(target).unwrap(), EXTERNAL);
            assert_eq!(fs::read(region).unwrap(), OLD_REGION);
            assert!(!root.join(PENDING).exists());
        }
    }

    #[test]
    fn external_deletion_requires_owning_region_and_valid_paths() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (mut files, _) = replacements(&root);
        files.remove(0);
        let deletions = vec![Deletion {
            target: root.join("dimensions/minecraft/overworld/region/c.2.0.mcc"),
            backup: backup.join("external-original"),
        }];
        assert!(prepare_with_deletions(&root, &backup, files, vec![], deletions).is_err());
        assert!(!root.join(PENDING).exists());
    }

    #[test]
    fn external_deletion_manifest_rejects_invalid_versions_paths_and_backups() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (files, _) = replacements(&root);
        let deletions = vec![Deletion {
            target: root.join("dimensions/minecraft/overworld/region/c.2.0.mcc"),
            backup: backup.join("external-original"),
        }];
        let mut prepared =
            prepare_with_deletions(&root, &backup, files, vec![], deletions).unwrap();
        assert!(validate_manifest(&prepared.manifest).is_ok());
        prepared.manifest.version = 8;
        assert!(validate_manifest(&prepared.manifest).is_err());
        prepared.manifest.version = 9;
        let valid = prepared.manifest.deletions[0].target.clone();
        for invalid in [
            "players/data/c.2.0.mcc",
            "dimensions/minecraft/overworld/region/c.32.0.mcc",
            "dimensions/minecraft/overworld/region/c.02.0.mcc",
        ] {
            prepared.manifest.deletions[0].target = invalid.into();
            assert!(validate_manifest(&prepared.manifest).is_err(), "{invalid}");
        }
        prepared.manifest.deletions[0].target = valid;
        prepared.manifest.deletions[0].backup = prepared.manifest.files[0].backup.clone().unwrap();
        assert!(validate_manifest(&prepared.manifest).is_err());
    }

    #[test]
    fn created_level_backup_is_versioned_and_rolled_back_without_clobbering() {
        assert!(!valid_created_target("level.dat_old", 5));
        assert!(valid_created_target("level.dat_old", 6));
        assert!(!valid_created_target("level.dat", 6));
        assert!(!valid_created_target("level.dat_old_extra", 6));
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let target = root.join("level.dat_old");
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(&root)
            .unwrap();
        stage.write_all(b"new backup").unwrap();
        let file = Replacement {
            target: target.clone(),
            backup: None,
            stage,
            original_hash: None,
        };
        let mut prepared = prepare(&root, &backup, vec![file], vec![]).unwrap();
        assert_eq!(prepared.manifest.version, 6);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(&target, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"outside writer");
        fs::write(&target, b"new backup").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!target.exists());
    }

    #[test]
    fn interrupted_level_rotation_restores_level_and_terrain_together() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let level = root.join("level.dat");
        let old = root.join("level.dat_old");
        fs::write(&level, b"original level").unwrap();
        fs::write(backup.join("level-original"), b"original level").unwrap();
        let (mut files, dependencies) = replacements(&root);
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(&root)
            .unwrap();
        stage.write_all(b"new level").unwrap();
        files.push(Replacement {
            target: level.clone(),
            backup: Some(backup.join("level-original")),
            stage,
            original_hash: Some(hash_file(&level).unwrap()),
        });
        let mut stage = tempfile::Builder::new()
            .prefix(".native-stage-")
            .tempfile_in(&root)
            .unwrap();
        stage.write_all(b"original level").unwrap();
        files.push(Replacement {
            target: old.clone(),
            backup: None,
            stage,
            original_hash: None,
        });
        let mut prepared = prepare(&root, &backup, files, dependencies).unwrap();
        assert_eq!(prepared.manifest.version, 6);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        replace_one(&root, &prepared.manifest.files[3], prepared.files.remove(2)).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(1)).unwrap();
        assert_eq!(fs::read(&level).unwrap(), b"new level");
        drop(prepared);
        assert!(recover(&root).unwrap());
        assert_eq!(fs::read(&level).unwrap(), b"original level");
        assert!(!old.exists());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
    }

    #[test]
    fn recovery_records_only_allow_new_entity_region_paths() {
        assert!(valid_created_entity_region(
            "dimensions/minecraft/overworld/entities/r.-1.0.mca"
        ));
        assert!(valid_created_entity_region(
            "dimensions/example/deep/world/entities/r.5.-9.mca"
        ));
        for invalid in [
            "players/data/player.dat",
            "dimensions/minecraft/overworld/region/r.0.0.mca",
            "dimensions/minecraft/overworld/entities/r.01.0.mca",
            "dimensions/minecraft/../entities/r.0.0.mca",
            "dimensions/minecraft/./overworld/entities/r.0.0.mca",
            "dimensions/minecraft/overworld/entities/session.lock",
        ] {
            assert!(!valid_created_entity_region(invalid), "{invalid}");
        }
        assert!(relative_path_key("dimensions/minecraft/./overworld/entities/r.0.0.mca").is_err());
        assert_eq!(
            relative_path_key("dimensions/minecraft/overworld/entities/r.0.0.mca").unwrap(),
            relative_path_key("dimensions\\minecraft\\overworld\\entities\\r.0.0.mca").unwrap()
        );
    }

    #[test]
    fn poi_creation_paths_require_new_manifest_and_stay_inside_dimension() {
        let poi = "dimensions/minecraft/overworld/poi/r.-1.0.mca";
        assert!(valid_created_poi_region(poi));
        assert!(valid_created_target(poi, 4));
        assert!(!valid_created_target(poi, 3));
        assert!(valid_poi_directory("dimensions/example/deep/world/poi"));
        assert!(!valid_absent_directory(
            "dimensions/example/deep/world/poi",
            3
        ));
        for invalid in [
            "players/data/r.0.0.mca",
            "dimensions/minecraft/overworld/region/r.0.0.mca",
            "dimensions/minecraft/overworld/poi/r.01.0.mca",
            "dimensions/minecraft/../poi/r.0.0.mca",
            "dimensions/minecraft/overworld/poi/session.lock",
        ] {
            assert!(!valid_created_target(invalid, 4), "{invalid}");
        }
        let mut manifest = Manifest {
            version: 3,
            files: vec![FileRecord {
                target: poi.into(),
                backup: None,
                original: None,
                replacement: "0".repeat(64),
                stage: None,
            }],
            dependencies: vec![],
            absent_dependencies: vec![],
            absent_directories: vec![],
            deletions: vec![],
            pack_tree: None,
            pack_level: None,
        };
        assert!(validate_manifest(&manifest).is_err());
        manifest.version = 4;
        assert!(validate_manifest(&manifest).is_ok());
    }

    #[test]
    fn absent_poi_directory_is_checked_before_recovery() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let (files, mut dependencies) = replacements(&root);
        let missing = root.join("dimensions/minecraft/overworld/poi");
        dependencies.push(Dependency::AbsentDirectory {
            target: missing.clone(),
        });
        let mut prepared = prepare(&root, &backup, files, dependencies).unwrap();
        assert_eq!(prepared.manifest.version, 4);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::create_dir(&missing).unwrap();
        assert!(recover(&root).is_err());
        fs::remove_dir(&missing).unwrap();
        assert!(recover(&root).unwrap());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
    }

    #[test]
    fn absent_terrain_directory_is_versioned_and_checked_during_recovery() {
        let path = "dimensions/minecraft/the_nether/region";
        assert!(!valid_absent_directory(path, 12));
        assert!(valid_absent_directory(path, 13));
        assert!(!valid_absent_directory(
            "dimensions/minecraft/../region",
            13
        ));
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        fs::create_dir_all(root.join("dimensions/minecraft/the_nether")).unwrap();
        let missing = root.join(path);
        let (files, mut dependencies) = replacements(&root);
        dependencies.push(Dependency::AbsentDirectory {
            target: missing.clone(),
        });
        let mut prepared = prepare(&root, &backup, files, dependencies).unwrap();
        assert_eq!(prepared.manifest.version, 13);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::create_dir(&missing).unwrap();
        assert!(recover(&root).is_err());
        fs::remove_dir(&missing).unwrap();
        assert!(recover(&root).unwrap());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
    }

    #[test]
    fn new_poi_region_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_POI_REGION_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let (mut files, deps) = replacements(&root);
        files.push(created_poi_region(&root));
        let mut prepared = prepare(
            &root,
            &root.join(".minecraft-native-backups/transaction-fixture"),
            files,
            deps,
        )
        .unwrap();
        assert_eq!(prepared.manifest.version, 4);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(1)).unwrap();
        std::process::exit(24);
    }

    #[test]
    fn crash_recovery_restores_terrain_and_removes_created_poi_region() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("dimensions/minecraft/overworld/poi")).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "save_transaction::tests::new_poi_region_crash_helper",
                "--nocapture",
            ])
            .env("NATIVE_POI_REGION_CRASH_FIXTURE", &root)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(24),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let poi = root.join("dimensions/minecraft/overworld/poi/r.-1.0.mca");
        let terrain = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        assert_eq!(fs::read(&poi).unwrap(), b"new poi region");
        assert_eq!(fs::read(&terrain).unwrap(), NEW_REGION);
        fs::write(&poi, b"outside writer").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&terrain).unwrap(), NEW_REGION);
        fs::write(&poi, b"new poi region").unwrap();
        assert!(recover(&root).unwrap());
        assert!(!poi.exists());
        assert_eq!(fs::read(terrain).unwrap(), OLD_REGION);
    }

    #[test]
    fn absent_region_dependency_is_checked_at_commit_and_recovery() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let missing = root.join("dimensions/minecraft/overworld/entities/r.1.0.mca");
        let (files, mut deps) = replacements(&root);
        deps.push(Dependency::Absent {
            target: missing.clone(),
        });
        let mut prepared = prepare(&root, &backup, files, deps).unwrap();
        assert_eq!(prepared.manifest.version, 2);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(&missing, b"created by another writer").unwrap();
        assert!(format!("{:#}", recover(&root).unwrap_err()).contains("dependency appeared"));
        assert_eq!(fs::read(&missing).unwrap(), b"created by another writer");
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        fs::remove_file(&missing).unwrap();
        assert!(recover(&root).unwrap());
        assert_eq!(fs::read(region).unwrap(), OLD_REGION);
        assert!(!missing.exists());
    }

    #[test]
    fn absent_region_dependency_is_not_allowed_to_alias_a_replacement() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        let new = created_region(&root);
        let path = new.target.clone();
        assert!(
            prepare(
                &root,
                &backup,
                vec![new],
                vec![Dependency::Absent {
                    target: path.clone()
                }]
            )
            .is_err()
        );
        assert!(!path.exists());
        assert!(ensure_no_pending(&root).is_ok());
    }

    #[test]
    fn absent_dependency_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_ABSENT_DEPENDENCY_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let (files, mut deps) = replacements(&root);
        deps.push(Dependency::Absent {
            target: root.join("dimensions/minecraft/overworld/entities/r.1.0.mca"),
        });
        let mut prepared = prepare(
            &root,
            &root.join(".minecraft-native-backups/transaction-fixture"),
            files,
            deps,
        )
        .unwrap();
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        std::process::exit(25);
    }

    #[test]
    fn interrupted_save_rechecks_absent_region_before_rollback() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "save_transaction::tests::absent_dependency_crash_helper",
                "--nocapture",
            ])
            .env("NATIVE_ABSENT_DEPENDENCY_CRASH_FIXTURE", &root)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(25),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let missing = root.join("dimensions/minecraft/overworld/entities/r.1.0.mca");
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        fs::write(&missing, b"outside").unwrap();
        assert!(WorldWriteGuard::recover_interrupted(&root).is_err());
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        assert_eq!(fs::read(&missing).unwrap(), b"outside");
        fs::remove_file(missing).unwrap();
        assert!(WorldWriteGuard::recover_interrupted(&root).unwrap());
        assert_eq!(fs::read(region).unwrap(), OLD_REGION);
    }

    #[test]
    fn absent_entity_directory_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_ABSENT_DIRECTORY_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let (files, mut deps) = replacements(&root);
        deps.push(Dependency::AbsentDirectory {
            target: root.join("dimensions/minecraft/overworld/entities"),
        });
        let mut prepared = prepare(
            &root,
            &root.join(".minecraft-native-backups/transaction-fixture"),
            files,
            deps,
        )
        .unwrap();
        assert_eq!(prepared.manifest.version, 3);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        std::process::exit(26);
    }

    #[test]
    fn recovery_detects_an_entity_directory_created_after_interruption() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let absent = root.join("dimensions/minecraft/overworld/entities");
        fs::remove_dir(&absent).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "save_transaction::tests::absent_entity_directory_crash_helper",
                "--nocapture",
            ])
            .env("NATIVE_ABSENT_DIRECTORY_CRASH_FIXTURE", &root)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(26),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        fs::create_dir(&absent).unwrap();
        fs::write(absent.join("outside.dat"), b"outside").unwrap();
        assert!(WorldWriteGuard::recover_interrupted(&root).is_err());
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        assert_eq!(fs::read(absent.join("outside.dat")).unwrap(), b"outside");
        fs::remove_file(absent.join("outside.dat")).unwrap();
        fs::remove_dir(&absent).unwrap();
        assert!(WorldWriteGuard::recover_interrupted(&root).unwrap());
        assert_eq!(fs::read(region).unwrap(), OLD_REGION);
    }

    #[test]
    fn new_region_crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_NEW_REGION_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let (mut files, deps) = replacements(&root);
        files.push(created_region(&root));
        let mut prepared = prepare(
            &root,
            &root.join(".minecraft-native-backups/transaction-fixture"),
            files,
            deps,
        )
        .unwrap();
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        replace_one(&root, &prepared.manifest.files[2], prepared.files.remove(1)).unwrap();
        std::process::exit(24);
    }

    #[test]
    fn crash_recovery_removes_new_region_and_restores_existing_files() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "save_transaction::tests::new_region_crash_helper",
                "--nocapture",
            ])
            .env("NATIVE_NEW_REGION_CRASH_FIXTURE", &root)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(24),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let new = root.join("dimensions/minecraft/overworld/entities/r.1.0.mca");
        let existing = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        assert_eq!(fs::read(&new).unwrap(), b"new region");
        assert_eq!(fs::read(&existing).unwrap(), NEW_REGION);
        fs::write(&new, b"changed elsewhere").unwrap();
        assert!(recover(&root).is_err());
        assert_eq!(fs::read(&existing).unwrap(), NEW_REGION);
        assert_eq!(fs::read(&new).unwrap(), b"changed elsewhere");
        fs::write(&new, b"new region").unwrap();
        assert!(WorldWriteGuard::recover_interrupted(&root).unwrap());
        assert!(!new.exists());
        assert_eq!(fs::read(existing).unwrap(), OLD_REGION);
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            OLD_PLAYER
        );
        assert!(!WorldWriteGuard::recover_interrupted(&root).unwrap());
    }

    #[test]
    fn commits_multiple_files_and_keeps_originals() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let (files, dependencies) = replacements(&root);
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        commit(&root, &backup, files, dependencies).unwrap();
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            NEW_REGION
        );
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            NEW_PLAYER
        );
        assert_eq!(
            fs::read(backup.join("region-original")).unwrap(),
            OLD_REGION
        );
        assert_eq!(
            fs::read(backup.join("player-original")).unwrap(),
            OLD_PLAYER
        );
        assert_eq!(
            fs::read(backup.join("external-original")).unwrap(),
            EXTERNAL
        );
        assert!(
            !fs::read_dir(root.join("players/data"))
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".native-stage-"))
        );
        assert_eq!(fs::read(backup.join(COMPLETED)).unwrap(), b"committed\n");
        assert!(!recover(&root).unwrap());
    }

    #[test]
    fn crash_helper() {
        let Some(root) = std::env::var_os("NATIVE_TRANSACTION_CRASH_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root).canonicalize().unwrap();
        let mut prepared = start(&root);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        // Simulate abrupt process termination without running destructors.
        std::process::exit(23);
    }

    #[test]
    fn process_interruption_blocks_world_open_and_restores_all_originals() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "save_transaction::tests::crash_helper",
                "--nocapture",
            ])
            .env("NATIVE_TRANSACTION_CRASH_FIXTURE", &root)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(23),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            NEW_REGION
        );
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            OLD_PLAYER
        );
        let error = WorldReader::open(&root, DimensionId::parse("overworld").unwrap())
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("needs recovery"));
        assert!(WorldWriteGuard::acquire(&root).is_err());
        assert!(WorldWriteGuard::recover_interrupted(&root).unwrap());
        assert!(!WorldWriteGuard::recover_interrupted(&root).unwrap());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            OLD_PLAYER
        );
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        assert_eq!(fs::read(backup.join(COMPLETED)).unwrap(), b"rolled_back\n");
        assert_eq!(
            fs::read(backup.join("external-original")).unwrap(),
            EXTERNAL
        );
        assert!(
            !fs::read_dir(root.join("players/data"))
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".native-stage-"))
        );
    }

    #[test]
    fn session_recovery_retains_the_lock_and_rejects_outside_changes() {
        use crate::save::{WorldSaveRecovery, WorldSessionGuard};
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let session = WorldSessionGuard::acquire(&root).unwrap();
        let before = session.read_stamp().unwrap();
        let mut prepared = start(&root);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        let player = root.join("players/data/player.dat");
        assert!(WorldWriteGuard::recover_interrupted(&root).is_err());
        fs::write(&player, b"changed elsewhere").unwrap();
        assert!(session.recover_interrupted().is_err());
        assert!(!before.is_current());
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        assert_eq!(fs::read(&player).unwrap(), b"changed elsewhere");
        fs::write(&player, OLD_PLAYER).unwrap();
        assert_eq!(
            session.recover_interrupted().unwrap(),
            WorldSaveRecovery::RolledBack
        );
        assert_eq!(fs::read(&region).unwrap(), OLD_REGION);
        assert_eq!(fs::read(&player).unwrap(), OLD_PLAYER);
        assert_eq!(
            session.recover_interrupted().unwrap(),
            WorldSaveRecovery::NoPending
        );
        assert!(WorldWriteGuard::recover_interrupted(&root).is_err());
    }

    #[test]
    fn session_recovery_reports_a_committed_save_without_rolling_it_back() {
        use crate::save::{WorldSaveRecovery, WorldSessionGuard};
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let session = WorldSessionGuard::acquire(&root).unwrap();
        let prepared = start(&root);
        for (record, file) in prepared.manifest.files.iter().zip(prepared.files) {
            replace_one(&root, record, file).unwrap();
        }
        write_new(&prepared.backup_dir.join(COMPLETED), b"committed\n").unwrap();
        assert_eq!(
            session.recover_interrupted().unwrap(),
            WorldSaveRecovery::Committed
        );
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            NEW_REGION
        );
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            NEW_PLAYER
        );
    }

    #[test]
    fn outside_changes_or_damaged_backups_stop_recovery_without_overwrite() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let mut prepared = start(&root);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        let player = root.join("players/data/player.dat");
        fs::write(&player, b"changed elsewhere").unwrap();
        assert!(format!("{:#}", recover(&root).unwrap_err()).contains("outside the transaction"));
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        assert_eq!(fs::read(&player).unwrap(), b"changed elsewhere");
        fs::write(&player, OLD_PLAYER).unwrap();
        let backup = root.join(".minecraft-native-backups/transaction-fixture/region-original");
        fs::write(&backup, b"damaged backup").unwrap();
        assert!(format!("{:#}", recover(&root).unwrap_err()).contains("backup changed"));
        assert_eq!(fs::read(&region).unwrap(), NEW_REGION);
        fs::write(&backup, OLD_REGION).unwrap();
        assert!(recover(&root).unwrap());
        assert_eq!(fs::read(&region).unwrap(), OLD_REGION);
    }

    #[test]
    fn completed_record_survives_interruption_before_marker_cleanup() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let prepared = start(&root);
        for (record, file) in prepared.manifest.files.iter().zip(prepared.files) {
            replace_one(&root, record, file).unwrap();
        }
        write_new(&prepared.backup_dir.join(COMPLETED), b"committed\n").unwrap();
        assert!(recover(&root).unwrap());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            NEW_REGION
        );
        assert_eq!(
            fs::read(root.join("players/data/player.dat")).unwrap(),
            NEW_PLAYER
        );
    }

    #[test]
    fn interrupted_rollback_can_be_retried_after_one_file_was_restored() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let prepared = start(&root);
        for (record, file) in prepared.manifest.files.iter().zip(prepared.files) {
            replace_one(&root, record, file).unwrap();
        }
        let region = root.join("dimensions/minecraft/overworld/region/r.0.0.mca");
        let player = root.join("players/data/player.dat");
        // One rollback replacement completed before the process was stopped.
        fs::write(&region, OLD_REGION).unwrap();
        assert_eq!(fs::read(&player).unwrap(), NEW_PLAYER);
        assert!(recover(&root).unwrap());
        assert_eq!(fs::read(&region).unwrap(), OLD_REGION);
        assert_eq!(fs::read(&player).unwrap(), OLD_PLAYER);
    }

    #[test]
    fn failed_second_replace_restores_first_and_keeps_backups() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let player = root.join("players/data/player.dat");
        let blocker = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&player)
            .unwrap();
        let (files, dependencies) = replacements(&root);
        let backup = root.join(".minecraft-native-backups/transaction-fixture");
        assert!(commit(&root, &backup, files, dependencies).is_err());
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            OLD_REGION
        );
        assert_eq!(fs::read(&player).unwrap(), OLD_PLAYER);
        assert_eq!(
            fs::read(backup.join("region-original")).unwrap(),
            OLD_REGION
        );
        assert!(ensure_no_pending(&root).is_ok());
        drop(blocker);
    }

    #[test]
    fn rejects_escaped_targets_and_changed_external_dependency() {
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        assert!(checked_file(&root, "../escape", true).is_err());
        assert!(checked_file(&root, "session.lock", true).is_err());
        let mut prepared = start(&root);
        replace_one(&root, &prepared.manifest.files[0], prepared.files.remove(0)).unwrap();
        drop(prepared);
        fs::write(
            root.join("dimensions/minecraft/overworld/region/c.2.0.mcc"),
            b"external changed",
        )
        .unwrap();
        assert!(format!("{:#}", recover(&root).unwrap_err()).contains("dependency changed"));
        assert_eq!(
            fs::read(root.join("dimensions/minecraft/overworld/region/r.0.0.mca")).unwrap(),
            NEW_REGION
        );
    }
}
