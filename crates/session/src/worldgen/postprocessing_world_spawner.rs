//! Validate cave-spider spawners staged in unlit protochunks.

use super::*;

pub(super) fn validate_cave_spider_spawners(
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
        "spawner source has other generated block entities"
    );
    let max_y = source
        .min_y
        .checked_add(source.height)
        .context("spawner build height overflow")?;
    let mut expected_order = source.generated_entity_order.clone();
    let mut placed = BTreeSet::new();
    for write in writes {
        let pos = write.position;
        ensure!(
            !placed.contains(&pos),
            "spawner was changed after its placement"
        );
        let new = candidate
            .world
            .state(write.after)
            .context("spawner replacement state is missing")?;
        if new.name != "minecraft:spawner" {
            continue;
        }
        let old = candidate
            .world
            .state(write.before)
            .context("spawner source state is missing")?;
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
                && matches!(
                    old.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:cobweb"
                )
                && old.properties.is_empty()
                && new.properties.is_empty(),
            "spawner write needs separate reconciliation"
        );
        let saved = source.world.saved_block_entities.get(&chunk);
        let live = source.world.live_block_entities.get(&chunk);
        ensure!(
            (source.world.saved_chunk_source(chunk).is_none()
                || matches!(saved, Some(SavedBlockEntities::Empty)))
                && saved.is_none_or(|value| matches!(value, SavedBlockEntities::Empty))
                && live.is_none_or(|value| matches!(value, SavedBlockEntities::Empty)),
            "spawner source block entities are not known to be empty"
        );
        ensure!(
            !source.generated_bee_nests.contains_key(&pos)
                && source
                    .generated_pending_order
                    .get(&chunk)
                    .is_none_or(|order| !order.members().contains(&pos))
                && source
                    .generated_entity_order
                    .get(&chunk)
                    .is_none_or(|order| !order.contains(pos)),
            "spawner would replace another generated block entity"
        );
        ensure!(
            matches!(
                candidate.generated_monster_entities.get(&pos),
                Some(Some(GeneratedMonsterRoomEntity::CaveSpiderSpawner(spawner)))
                    if spawner.position == pos
            ) && candidate.world.block(pos[0], pos[1], pos[2]) == Some(new),
            "spawner block entity differs from its placement"
        );
        ensure!(placed.insert(pos), "duplicate spawner placement");
        Arc::make_mut(expected_order.entry(chunk).or_default()).insert(pos);
    }
    ensure!(
        candidate.generated_monster_entities.len() == placed.len()
            && candidate
                .generated_monster_entities
                .keys()
                .all(|pos| placed.contains(pos)),
        "spawner block entity history differs"
    );
    ensure!(
        candidate.generated_entity_order == expected_order
            && candidate.generated_pending_order == source.generated_pending_order,
        "spawner block entity order differs"
    );
    Ok(())
}
