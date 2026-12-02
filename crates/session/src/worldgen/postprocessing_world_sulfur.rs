//! Reconcile protochunk sulfur placeholders without losing their map history.

use super::*;

/// Validate the complete block and pending-map transition for sulfur records.
/// Other generated block-entity types need their own reconciliation.
pub(super) fn validate_pending_sulfur(
    source: &super::super::CarvedTerrainWorld,
    candidate: &super::super::CarvedTerrainWorld,
    writes: &[CapturedGenerationBlockWrite],
    converted: &BTreeSet<ChunkPos>,
    light_only: &BTreeSet<ChunkPos>,
) -> Result<()> {
    use super::super::{CapturedFeatureWriteKind, GeneratedMonsterRoomEntity};

    let mut expected = BTreeMap::<[i32; 3], BlockState>::new();
    let mut pending = source.generated_pending_order.clone();
    for (&pos, value) in source.generated_monster_entities.iter() {
        let Some(GeneratedMonsterRoomEntity::PendingPotentSulfur { position, state }) = value
        else {
            bail!("another generated block entity needs reconciliation")
        };
        ensure!(
            *position == pos && super::super::generated_potent_sulfur::is_valid_state(state),
            "source sulfur placeholder is invalid"
        );
        let chunk = ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        ensure!(
            pending
                .get(&chunk)
                .is_some_and(|order| order.members().contains(&pos)),
            "source sulfur placeholder lacks pending history"
        );
        expected.insert(pos, state.clone());
    }

    for write in writes {
        let old = candidate
            .world
            .state(write.before)
            .context("sulfur source state is missing")?;
        let new = candidate
            .world
            .state(write.after)
            .context("sulfur replacement state is missing")?;
        let old_sulfur = old.name == "minecraft:potent_sulfur";
        let new_sulfur = new.name == "minecraft:potent_sulfur";
        if !old_sulfur && !new_sulfur {
            continue;
        }
        let pos = write.position;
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
                && !light_only.contains(&chunk),
            "sulfur write needs converted or saved-light reconciliation"
        );
        ensure!(
            (!old_sulfur || super::super::generated_potent_sulfur::is_valid_state(old))
                && (!new_sulfur || super::super::generated_potent_sulfur::is_valid_state(new))
                && native_world::block_light::same_light_behavior(old, new) == Some(true)
                && native_world::block_light::skips_light_check_for_edit(old, new) == Some(true)
                && native_world::poi::change(old, new).is_none(),
            "sulfur write requires light or POI reconciliation"
        );
        if old_sulfur {
            ensure!(
                expected.remove(&pos).as_ref() == Some(old),
                "sulfur source placeholder differs"
            );
        } else {
            ensure!(
                !expected.contains_key(&pos)
                    && pending
                        .get(&chunk)
                        .is_none_or(|order| !order.members().contains(&pos)),
                "sulfur would replace another pending entity"
            );
        }
        if new_sulfur {
            expected.insert(pos, new.clone());
            Arc::make_mut(pending.entry(chunk).or_default()).insert(pos);
        } else if let Some(order) = pending.get_mut(&chunk) {
            Arc::make_mut(order).remove(pos);
        }
    }
    ensure!(
        candidate.generated_monster_entities.len() == expected.len()
            && candidate.generated_monster_entities.iter().all(|(pos, value)| {
                matches!(value, Some(GeneratedMonsterRoomEntity::PendingPotentSulfur { position, state }) if pos == position && expected.get(pos) == Some(state))
            }),
        "sulfur placeholder history differs"
    );
    ensure!(
        candidate.generated_pending_order == pending,
        "sulfur pending order differs"
    );
    Ok(())
}
