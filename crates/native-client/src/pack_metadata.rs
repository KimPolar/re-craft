//! Check pack metadata before loading or copying a selected pack.
use std::{io::Read, path::Path};

use anyhow::{Context, Result, ensure};

pub(crate) fn validate(path: &Path) -> Result<()> {
    const MAX_METADATA: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    if path.is_dir() {
        std::fs::File::open(path.join("pack.mcmeta"))
            .context("Pack is missing pack.mcmeta")?
            .take(MAX_METADATA + 1)
            .read_to_end(&mut bytes)?;
    } else {
        let mut zip =
            zip::ZipArchive::new(std::fs::File::open(path)?).context("Pack is not a valid ZIP")?;
        zip.by_name("pack.mcmeta")
            .context("Pack is missing pack.mcmeta")?
            .take(MAX_METADATA + 1)
            .read_to_end(&mut bytes)?;
    }
    ensure!(
        bytes.len() as u64 <= MAX_METADATA,
        "Pack metadata is too large"
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&bytes).context("Invalid pack metadata")?;
    ensure!(
        metadata
            .get("pack")
            .is_some_and(serde_json::Value::is_object),
        "Pack metadata has no pack section"
    );
    Ok(())
}
