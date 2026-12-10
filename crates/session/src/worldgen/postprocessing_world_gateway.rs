//! Validate fresh End gateways staged in unlit protochunks.

use super::*;

pub(super) fn validate_fresh_gateways(
    source: &super::super::CarvedTerrainWorld,
    candidate: &super::super::CarvedTerrainWorld,
    writes: &[CapturedGenerationBlockWrite],
    converted: &BTreeSet<ChunkPos>,
    light_only: &BTreeSet<ChunkPos>,
    unlit_arrivals: &BTreeSet<ChunkPos>,
) -> Result<()> {
    use super::super::{CapturedFeatureWriteKind, GeneratedMonsterRoomEntity};

    ensure!(
        source.generated_monster_entities.is_empty()
            && !candidate.generated_monster_entities.is_empty(),
        "gateway source has other generated block entities"
    );
    let max_y = source
        .min_y
        .checked_add(source.height)
        .context("gateway build height overflow")?;
    let mut pending = source.generated_pending_order.clone();
    let mut live = source.generated_entity_order.clone();
    let mut placed = BTreeSet::new();
    for write in writes {
        let pos = write.position;
        ensure!(
            !placed.contains(&pos),
            "gateway was changed after placement"
        );
        let new = candidate
            .world
            .state(write.after)
            .context("gateway replacement state is missing")?;
        if new.name != "minecraft:end_gateway" {
            continue;
        }
        let old = candidate
            .world
            .state(write.before)
            .context("gateway source state is missing")?;
        let chunk = ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        ensure!(
            matches!(
                write.kind,
                CapturedGenerationWriteKind::Feature(CapturedFeatureWriteKind::ChunkSetBlock)
            ) && !write.converted
                && !converted.contains(&chunk)
                && !light_only.contains(&chunk)
                && unlit_arrivals.contains(&chunk)
                && pos[1] >= source.min_y
                && pos[1] < max_y
                && source.world.chunks.contains_key(&chunk)
                && old.name == "minecraft:air"
                && old.properties.is_empty()
                && new.properties.is_empty(),
            "gateway write needs separate reconciliation"
        );
        let saved = source.world.saved_block_entities.get(&chunk);
        let loaded = source.world.live_block_entities.get(&chunk);
        ensure!(
            (source.world.saved_chunk_source(chunk).is_none()
                || matches!(saved, Some(SavedBlockEntities::Empty)))
                && saved.is_none_or(|value| matches!(value, SavedBlockEntities::Empty))
                && loaded.is_none_or(|value| matches!(value, SavedBlockEntities::Empty)),
            "gateway source block entities are not known to be empty"
        );
        ensure!(
            !source.generated_bee_nests.contains_key(&pos)
                && pending
                    .get(&chunk)
                    .is_none_or(|order| !order.members().contains(&pos))
                && live.get(&chunk).is_none_or(|order| !order.contains(pos)),
            "gateway would replace another generated block entity"
        );
        let materialized = match candidate.generated_monster_entities.get(&pos) {
            Some(Some(GeneratedMonsterRoomEntity::PendingGateway { position }))
                if *position == pos =>
            {
                false
            }
            Some(Some(GeneratedMonsterRoomEntity::Gateway {
                position,
                exit,
                exact,
            })) if *position == pos && (exit.is_some() || !exact) => true,
            _ => bail!("gateway block entity differs from its placement"),
        };
        ensure!(
            candidate.world.block(pos[0], pos[1], pos[2]) == Some(new),
            "gateway block differs from its placement"
        );
        ensure!(placed.insert(pos), "duplicate gateway placement");
        Arc::make_mut(pending.entry(chunk).or_default()).insert(pos);
        if materialized {
            Arc::make_mut(pending.get_mut(&chunk).expect("inserted pending order")).remove(pos);
            Arc::make_mut(live.entry(chunk).or_default()).insert(pos);
        }
    }
    ensure!(
        candidate.generated_monster_entities.len() == placed.len()
            && candidate
                .generated_monster_entities
                .keys()
                .all(|pos| placed.contains(pos)),
        "gateway block entity history differs"
    );
    ensure!(
        candidate.generated_pending_order == pending && candidate.generated_entity_order == live,
        "gateway block entity order differs"
    );
    Ok(())
}
