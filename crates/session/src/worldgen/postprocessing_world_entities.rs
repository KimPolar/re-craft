//! Validate minecart records appended by a detached feature pass.

use super::*;
use native_persistence::nbt::{Tag, TagType};

pub(super) fn validate_minecarts(
    source: &super::super::CarvedTerrainWorld,
    checkpoint: &World,
    candidate: &super::super::CarvedTerrainWorld,
    converted: &BTreeSet<ChunkPos>,
    allowed: &BTreeSet<ChunkPos>,
    known_ids: &BTreeSet<[i32; 4]>,
) -> Result<BTreeSet<[i32; 4]>> {
    let before = &source.generated_entities;
    let after = &candidate.generated_entities;
    if Arc::ptr_eq(before, after) {
        return Ok(BTreeSet::new());
    }
    ensure!(
        before.keys().all(|position| after.contains_key(position)),
        "feature removed a generated entity list"
    );
    let mut added = BTreeSet::new();
    let max_y = source
        .min_y
        .checked_add(source.height)
        .context("entity height overflow")?;
    for (&position, records) in after.iter() {
        let previous = before.get(&position);
        if previous.is_some_and(|previous| Arc::ptr_eq(previous, records)) {
            continue;
        }
        let old = previous.map_or(&[][..], |values| values.as_slice());
        ensure!(
            records.len() >= old.len()
                && old
                    .iter()
                    .zip(records.iter())
                    .all(|(left, right)| same_entity_tag(left, right)),
            "feature entity list is not an ordered extension"
        );
        if records.len() == old.len() {
            ensure!(previous.is_some(), "feature added an empty entity list");
            continue;
        }
        ensure!(
            allowed.contains(&position) && !converted.contains(&position),
            "minecart targets an unapproved or converted chunk"
        );
        let original = source
            .world
            .chunks
            .get(&position)
            .context("minecart source chunk is missing")?;
        let captured = checkpoint
            .chunks
            .get(&position)
            .context("minecart checkpoint chunk is missing")?;
        let current = candidate
            .world
            .chunks
            .get(&position)
            .context("minecart candidate chunk is missing")?;
        let status = original
            .status
            .as_deref()
            .and_then(super::super::schedule::GenerationStage::from_id);
        ensure!(
            original.position == position
                && captured.position == position
                && current.position == position
                && original.status == captured.status
                && captured.status == current.status
                && status.is_some_and(|status| status
                    >= super::super::schedule::GenerationStage::Terrain
                    && status < super::super::schedule::GenerationStage::Full)
                && !source.world.missing_chunks.contains(&position)
                && !checkpoint.missing_chunks.contains(&position)
                && !candidate.world.missing_chunks.contains(&position)
                && source.world.saved_chunk_source(position)
                    == checkpoint.saved_chunk_source(position)
                && source.world.saved_chunk_activation(position)
                    == checkpoint.saved_chunk_activation(position),
            "minecart source is stale or not a known protochunk"
        );
        for record in &records[old.len()..] {
            let (uuid, pos) = canonical_minecart(record)?;
            ensure!(
                pos.iter().all(|value| *value - value.floor() == 0.5)
                    && (pos[0].floor() as i32).div_euclid(16) == position.x
                    && (pos[2].floor() as i32).div_euclid(16) == position.z
                    && pos[1].floor() >= f64::from(source.min_y)
                    && pos[1].floor() < f64::from(max_y),
                "minecart position is outside its destination"
            );
            ensure!(
                !known_ids.contains(&uuid) && added.insert(uuid),
                "minecart UUID conflicts with an observed entity"
            );
        }
    }
    Ok(added)
}

fn canonical_minecart(record: &Tag) -> Result<([i32; 4], [f64; 3])> {
    let uuid = match record.get("UUID") {
        Some(Tag::IntArray(words)) => words
            .as_slice()
            .try_into()
            .context("invalid minecart UUID")?,
        _ => bail!("minecart UUID is missing"),
    };
    let position = match record.get("Pos") {
        Some(Tag::List {
            element_type: TagType::Double,
            values,
        }) if values.len() == 3 => {
            let mut position = [0.0; 3];
            for (index, value) in values.iter().enumerate() {
                let Tag::Double(value) = value else {
                    bail!("invalid minecart position")
                };
                position[index] = *value;
            }
            position
        }
        _ => bail!("minecart position is missing"),
    };
    let loot_seed = match record.get("LootTableSeed") {
        Some(Tag::Long(seed)) => *seed,
        None => 0,
        _ => bail!("invalid minecart loot seed"),
    };
    let expected = super::super::draft_fresh_mineshaft_chest_minecart(uuid, position, loot_seed)?;
    ensure!(
        same_entity_tag(record, &expected),
        "unsupported minecart record"
    );
    Ok((uuid, position))
}
