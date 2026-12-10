//! Isolated postprocessing over the actual generated block snapshot.
//!
//! More block and fluid callbacks are needed before this can produce a
//! playable or saveable chunk. Unknown callbacks fail the entire attempt.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use native_resources::tree_leaf_update::ShapeEdgeWorld;
use native_world::{
    generation_light::VisibleLightSnapshot,
    loaded::{BlockPosition, BlockState, BlockStateId, ChunkPos, SavedBlockEntities, World},
};

use super::{
    chunk_ticks::{RegionTicks, ScheduleOutcome, TickRegistry},
    entity_order::{LivePositions, PendingPositions},
    postprocessing::{
        ConvertedPostprocessingRegion, PostprocessingChunk, PostprocessingWorld,
        update_from_neighbor_shapes,
    },
};

#[path = "postprocessing_world_ticks.rs"]
mod feature_ticks;
#[path = "postprocessing_world_entities.rs"]
mod feature_entities;
#[path = "postprocessing_world_sulfur.rs"]
mod sulfur;
#[path = "postprocessing_world_spawner.rs"]
mod spawner;
#[path = "postprocessing_world_gateway.rs"]
mod gateway;

#[cfg(test)]
#[path = "postprocessing_world_kelp_tests.rs"]
mod kelp_shape_tests;

#[cfg(test)]
#[path = "postprocessing_world_feature_input_tests.rs"]
mod feature_input_tests;

#[cfg(test)]
#[path = "postprocessing_world_section_feature_tests.rs"]
mod section_feature_tests;

#[cfg(test)]
#[path = "postprocessing_world_proto_mushroom_tests.rs"]
mod proto_mushroom_tests;

#[cfg(test)]
#[path = "postprocessing_world_tall_tests.rs"]
mod tall_shape_tests;

#[cfg(test)]
#[path = "postprocessing_world_torch_tests.rs"]
mod torch_shape_tests;

#[cfg(test)]
#[path = "postprocessing_world_litter_tests.rs"]
mod litter_shape_tests;

#[cfg(test)]
#[path = "postprocessing_world_short_grass_tests.rs"]
mod short_grass_shape_tests;

#[cfg(test)]
#[path = "postprocessing_world_grass_tests.rs"]
mod grass_water_tests;

#[cfg(test)]
#[path = "postprocessing_world_wall_tests.rs"]
mod wall_shape_tests;

/// Block entities owned by the converted LevelChunk, isolated from the protochunk.
#[derive(Clone, Default)]
pub(super) struct ConvertedBlockEntities {
    live_records: BTreeMap<[i32; 3], native_persistence::nbt::Tag>,
    pending_records: BTreeMap<[i32; 3], native_persistence::nbt::Tag>,
    pending: PendingPositions,
    live: LivePositions,
}

// Preserve the exact captured NBT, including signed zero and NaN payloads.
// Compound order is retained as part of the source snapshot.
fn same_entity_tag(
    left: &native_persistence::nbt::Tag,
    right: &native_persistence::nbt::Tag,
) -> bool {
    left.exact_eq(right)
}

fn same_entity_records(
    left: &BTreeMap<[i32; 3], native_persistence::nbt::Tag>,
    right: &BTreeMap<[i32; 3], native_persistence::nbt::Tag>,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((a_pos, a), (b_pos, b))| a_pos == b_pos && same_entity_tag(a, b))
}

pub(super) fn validate_beehive_state(state: &BlockState) -> Result<()> {
    ensure!(
        matches!(
            state.name.as_str(),
            "minecraft:bee_nest" | "minecraft:beehive"
        ) && state.properties.len() == 2
            && matches!(
                state.properties.get("facing").map(String::as_str),
                Some("north" | "south" | "east" | "west")
            )
            && matches!(
                state.properties.get("honey_level").map(String::as_str),
                Some("0" | "1" | "2" | "3" | "4" | "5")
            ),
        "invalid beehive block state"
    );
    Ok(())
}

fn materialize_pending_block_entity(
    pos: [i32; 3],
    state: BlockState,
) -> Result<native_persistence::nbt::Tag> {
    match state.name.as_str() {
        "minecraft:chest" => Ok(super::GeneratedEmptyChest {
            position: pos,
            state,
        }
        .block_entity()),
        "minecraft:bee_nest" | "minecraft:beehive" => {
            validate_beehive_state(&state)?;
            Ok(super::GeneratedBeeNest::empty_block_entity(pos))
        }
        "minecraft:potent_sulfur" => {
            Ok(super::GeneratedPotentSulfur::new(pos, state)?.block_entity())
        }
        "minecraft:suspicious_sand" | "minecraft:suspicious_gravel" => {
            super::GeneratedBrushable::empty_block_entity(pos, &state)
        }
        _ => bail!(
            "unsupported pending generated block entity {} at {pos:?}",
            state.name
        ),
    }
}

fn validate_unique_entity_fields(tag: &native_persistence::nbt::Tag) -> Result<()> {
    use native_persistence::nbt::Tag;
    match tag {
        Tag::Compound(fields) => {
            let mut names = BTreeSet::new();
            for (name, value) in fields {
                ensure!(names.insert(&name.0), "duplicate saved block entity field");
                validate_unique_entity_fields(value)?;
            }
        }
        Tag::List { values, .. } => {
            for value in values {
                validate_unique_entity_fields(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn materialize_saved_beehive(
    pos: [i32; 3],
    state: &BlockState,
    original: &native_persistence::nbt::Tag,
) -> Result<native_persistence::nbt::Tag> {
    use native_persistence::nbt::{Tag, TagType};
    validate_beehive_state(state)?;
    validate_unique_entity_fields(original)?;
    let Tag::Compound(fields) = original else {
        bail!("invalid saved beehive")
    };
    ensure!(
        fields.iter().all(
            |(name, _)| ["id", "x", "y", "z", "bees", "components", "flower_pos"]
                .iter()
                .any(|allowed| name.matches(allowed))
        ),
        "unsupported saved beehive field"
    );
    ensure!(
        matches!(original.get("id"), Some(Tag::String(id)) if id.matches("minecraft:beehive"))
            && original.get("x") == Some(&Tag::Int(pos[0]))
            && original.get("y") == Some(&Tag::Int(pos[1]))
            && original.get("z") == Some(&Tag::Int(pos[2]))
            && matches!(original.get("components"), Some(Tag::Compound(components)) if components.is_empty()),
        "unsupported saved beehive metadata"
    );
    match original.get("flower_pos") {
        None => {}
        Some(Tag::IntArray(position)) if position.len() == 3 => {}
        _ => bail!("unsupported saved beehive flower position"),
    }
    let Some(Tag::List {
        element_type,
        values,
    }) = original.get("bees")
    else {
        bail!("saved beehive occupants are missing")
    };
    ensure!(
        (*element_type == TagType::End && values.is_empty())
            || (*element_type == TagType::Compound && !values.is_empty()),
        "invalid saved beehive occupant list"
    );
    for occupant in values {
        let Tag::Compound(fields) = occupant else {
            bail!("invalid saved beehive occupant")
        };
        ensure!(
            fields.len() == 3
                && matches!(occupant.get("ticks_in_hive"), Some(Tag::Int(_)))
                && matches!(occupant.get("min_ticks_in_hive"), Some(Tag::Int(_)))
                && matches!(occupant.get("entity_data"), Some(Tag::Compound(_)))
                && matches!(
                    occupant.get("entity_data").and_then(|data| data.get("id")),
                    Some(Tag::String(id)) if id.matches("minecraft:bee")
                ),
            "unsupported saved beehive occupant"
        );
    }
    Ok(original.clone())
}

/// Reproduce the lossless saved form for supported non-placeholder entities.
/// A loot chest must keep its table and seed until Java would unpack the loot.
fn materialize_saved_block_entity(
    pos: [i32; 3],
    state: BlockState,
    original: &native_persistence::nbt::Tag,
) -> Result<native_persistence::nbt::Tag> {
    use native_persistence::nbt::Tag;
    if matches!(
        state.name.as_str(),
        "minecraft:bee_nest" | "minecraft:beehive"
    ) {
        return materialize_saved_beehive(pos, &state, original);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:suspicious_sand" | "minecraft:suspicious_gravel"
    ) && original.get("LootTable").is_some()
    {
        let Some(Tag::String(table)) = original.get("LootTable") else {
            bail!("invalid saved brushable loot table")
        };
        let table = String::from_utf16(&table.0).context("invalid saved brushable loot table")?;
        let seed = match original.get("LootTableSeed") {
            None => 0,
            Some(Tag::Long(seed)) => *seed,
            _ => bail!("invalid saved brushable loot seed"),
        };
        return Ok(
            super::GeneratedBrushable::from_saved_loot(pos, state, &table, seed)?.block_entity(),
        );
    }
    if state.name == "minecraft:chest" && original.get("LootTable").is_some() {
        let Some(Tag::String(table)) = original.get("LootTable") else {
            bail!("invalid saved chest loot table")
        };
        let table = String::from_utf16(&table.0).context("invalid saved chest loot table")?;
        let seed = match original.get("LootTableSeed") {
            None => 0,
            Some(Tag::Long(seed)) => *seed,
            _ => bail!("invalid saved chest loot seed"),
        };
        return Ok(super::GeneratedLootChest::new(
            pos,
            native_resources::structure_start::HorizontalDirection::North,
            &table,
            seed,
        )?
        .block_entity());
    }
    materialize_pending_block_entity(pos, state)
}

impl ConvertedBlockEntities {
    fn same_snapshot(&self, other: &Self) -> bool {
        self.live == other.live
            && self.pending == other.pending
            && same_entity_records(&self.live_records, &other.live_records)
            && same_entity_records(&self.pending_records, &other.pending_records)
    }

    pub(super) fn has_live(&self, pos: [i32; 3]) -> bool {
        self.live_records.contains_key(&pos)
    }

    pub(super) fn needs_worldgen_promotion(&self, pos: [i32; 3]) -> bool {
        !self.has_live(pos) && self.pending.members().contains(&pos)
    }

    pub(super) fn promote_worldgen_chest(
        &mut self,
        pos: [i32; 3],
        state: BlockState,
    ) -> Result<()> {
        ensure!(
            self.needs_worldgen_promotion(pos),
            "converted pending chest is missing"
        );
        self.promote(pos, state)
    }

    pub(super) fn worldgen_set_chest(&mut self, pos: [i32; 3], state: BlockState) {
        self.live_records.insert(
            pos,
            super::GeneratedEmptyChest {
                position: pos,
                state,
            }
            .block_entity(),
        );
        self.live.insert(pos);
    }

    pub(super) fn worldgen_prepare_entity_write(
        &mut self,
        pos: [i32; 3],
        state: BlockState,
        expected_type: &str,
    ) -> Result<()> {
        use native_persistence::nbt::Tag;

        // LevelChunk checks and may promote pending NBT before WorldGenRegion
        // replaces the live entity. A live record shadows the pending record.
        if self.needs_worldgen_promotion(pos) {
            self.promote(pos, state)?;
        }
        if let Some(entity) = self.live_records.get(&pos) {
            ensure!(
                matches!(entity.get("id"), Some(Tag::String(id)) if id.matches(expected_type)),
                "converted block entity replacement effects are unsupported"
            );
        }
        Ok(())
    }

    pub(super) fn worldgen_set_beehive(&mut self, pos: [i32; 3]) {
        self.live_records
            .insert(pos, super::GeneratedBeeNest::empty_block_entity(pos));
        self.live.insert(pos);
    }

    pub(super) fn worldgen_update_beehive(&mut self, nest: &super::GeneratedBeeNest) -> Result<()> {
        let current = self
            .live_records
            .get(&nest.position)
            .context("converted live beehive is missing")?;
        ensure!(
            crate::inventory::equal_tag(
                current,
                &super::GeneratedBeeNest::empty_block_entity(nest.position)
            ),
            "converted beehive is not freshly empty"
        );
        self.live_records.insert(nest.position, nest.block_entity());
        Ok(())
    }

    pub(super) fn worldgen_remove_live(&mut self, pos: [i32; 3]) {
        if self.live_records.remove(&pos).is_some() {
            self.live.remove(pos);
        }
    }

    pub(super) fn worldgen_resolve_chest(
        &self,
        pos: [i32; 3],
        state: BlockState,
    ) -> Result<Option<super::GeneratedMonsterRoomEntity>> {
        use native_persistence::nbt::Tag;

        let Some(tag) = self.live_records.get(&pos) else {
            return Ok(None);
        };
        if !matches!(tag.get("id"), Some(Tag::String(id)) if id.matches("minecraft:chest")) {
            bail!("converted chest entity type is unsupported");
        }
        let expected = materialize_saved_block_entity(pos, state.clone(), tag)?;
        ensure!(
            crate::inventory::equal_tag(tag, &expected),
            "converted chest contents are unsupported"
        );
        let chest = super::GeneratedEmptyChest {
            position: pos,
            state,
        };
        match tag.get("LootTable") {
            Some(Tag::String(table)) => {
                let table = String::from_utf16(&table.0).context("invalid chest loot table")?;
                let seed = match tag.get("LootTableSeed") {
                    None => 0,
                    Some(Tag::Long(seed)) => *seed,
                    _ => bail!("invalid chest loot seed"),
                };
                Ok(Some(super::GeneratedMonsterRoomEntity::Chest(
                    chest.with_loot(&table, seed)?,
                )))
            }
            None => Ok(Some(super::GeneratedMonsterRoomEntity::EmptyChest(chest))),
            _ => bail!("invalid chest loot table"),
        }
    }

    pub(super) fn worldgen_update_chest(
        &mut self,
        pos: [i32; 3],
        tag: native_persistence::nbt::Tag,
    ) -> Result<()> {
        use native_persistence::nbt::Tag;
        ensure!(
            matches!(self.live_records.get(&pos).and_then(|value| value.get("id")),
                Some(Tag::String(id)) if id.matches("minecraft:chest")),
            "converted live chest is missing"
        );
        self.live_records.insert(pos, tag);
        Ok(())
    }

    fn validate_pending_records(&self) -> Result<()> {
        ensure!(
            self.pending_records
                .keys()
                .eq(self.pending.members().iter()),
            "pending block entity records do not match their order"
        );
        Ok(())
    }

    /// Restore the saved FULL chunk's actual insertion histories. Only records
    /// whose complete contents can be reproduced are admitted here.
    pub(super) fn from_saved(
        data: &SavedBlockEntities,
        world: &World,
        chunk: ChunkPos,
        bounds: crate::loaded::BuildBounds,
    ) -> Result<Self> {
        use native_persistence::nbt::{Tag, TagType};

        let values = match data {
            SavedBlockEntities::Empty => return Ok(Self::default()),
            SavedBlockEntities::Unavailable => bail!("saved block entities are unavailable"),
            SavedBlockEntities::Encoded(bytes) => match native_persistence::nbt::read(bytes)?.value
            {
                Tag::List {
                    element_type: TagType::Compound,
                    values,
                } => values,
                _ => bail!("invalid saved block entity list"),
            },
        };
        let mut result = Self::default();
        for mut tag in values {
            validate_unique_entity_fields(&tag)?;
            let Tag::Compound(fields) = &mut tag else {
                bail!("invalid saved block entity record")
            };
            let packed = match fields.iter().find(|(name, _)| name.matches("keepPacked")) {
                None | Some((_, Tag::Byte(0))) => false,
                Some((_, Tag::Byte(_))) => true,
                _ => bail!("invalid saved block entity keepPacked"),
            };
            fields.retain(|(name, _)| !name.matches("keepPacked"));
            let number = |name| match tag.get(name) {
                Some(Tag::Int(value)) => Ok(*value),
                _ => bail!("saved block entity coordinate is missing"),
            };
            let pos = [number("x")?, number("y")?, number("z")?];
            ensure!(
                pos[0].div_euclid(16) == chunk.x
                    && pos[2].div_euclid(16) == chunk.z
                    && (bounds.min_y..bounds.max_y).contains(&pos[1]),
                "saved block entity lies outside its chunk"
            );
            let state = world
                .block(pos[0], pos[1], pos[2])
                .context("saved block entity state is missing")?;
            if state.name == "minecraft:chest" {
                ensure!(
                    state.properties.len() == 3
                        && matches!(
                            state.properties.get("facing").map(String::as_str),
                            Some("north" | "south" | "east" | "west")
                        )
                        && matches!(
                            state.properties.get("type").map(String::as_str),
                            Some("single" | "left" | "right")
                        )
                        && matches!(
                            state.properties.get("waterlogged").map(String::as_str),
                            Some("true" | "false")
                        ),
                    "invalid saved chest state"
                );
            }
            let dummy = matches!(tag.get("id"), Some(Tag::String(id)) if id.matches("DUMMY"));
            if dummy {
                materialize_pending_block_entity(pos, state.clone())?;
                ensure!(packed, "unpacked DUMMY block entity");
                let Tag::Compound(fields) = &tag else {
                    unreachable!()
                };
                ensure!(fields.len() == 4, "unsupported DUMMY block entity data");
            } else {
                let expected = materialize_saved_block_entity(pos, state.clone(), &tag)?;
                ensure!(
                    crate::inventory::equal_tag(&tag, &expected),
                    "unsupported saved block entity contents"
                );
            }
            ensure!(
                !result.live_records.contains_key(&pos)
                    && !result.pending_records.contains_key(&pos),
                "duplicate saved block entity position"
            );
            if packed {
                result.pending_records.insert(pos, tag);
                result.pending.insert(pos);
            } else {
                result.live_records.insert(pos, tag);
                result.live.insert(pos);
            }
        }
        // Detect hash-tree histories that cannot be reproduced before any work.
        result.pending.positions()?;
        Ok(result)
    }

    fn promote(&mut self, pos: [i32; 3], state: BlockState) -> Result<()> {
        use native_persistence::nbt::Tag;
        // A live entity shadows, but does not remove, a pending entry.
        if self.live_records.contains_key(&pos) {
            return Ok(());
        }
        let original = self
            .pending_records
            .get(&pos)
            .context("pending block entity is missing")?;
        let dummy = matches!(original.get("id"), Some(Tag::String(id)) if id.matches("DUMMY"));
        let entity = if dummy {
            materialize_pending_block_entity(pos, state)?
        } else {
            let entity = materialize_saved_block_entity(pos, state, original)?;
            ensure!(
                crate::inventory::equal_tag(original, &entity),
                "pending block entity no longer matches its block"
            );
            entity
        };
        self.pending_records.remove(&pos);
        self.pending.remove(pos);
        self.live_records.insert(pos, entity);
        self.live.insert(pos);
        Ok(())
    }

    pub(super) fn from_proto(
        data: native_persistence::nbt::Tag,
        live: Option<&LivePositions>,
        pending: Option<&PendingPositions>,
    ) -> Result<Self> {
        use native_persistence::nbt::Tag;
        let Tag::List { values, .. } = data else {
            bail!("invalid generated block entity list")
        };
        let mut records = BTreeMap::new();
        let mut pending_keys = BTreeSet::new();
        for tag in values {
            let number = |name| match tag.get(name) {
                Some(Tag::Int(value)) => Ok(*value),
                _ => bail!("generated block entity coordinate is missing"),
            };
            let pos = [number("x")?, number("y")?, number("z")?];
            if matches!(tag.get("id"), Some(Tag::String(id)) if id.matches("DUMMY")) {
                pending_keys.insert(pos);
            }
            ensure!(
                records.insert(pos, tag).is_none(),
                "duplicate generated block entity"
            );
        }
        ensure!(
            pending.map_or(pending_keys.is_empty(), |history| history.members()
                == &pending_keys),
            "pending block entities do not match history"
        );
        let pending = pending
            .map(PendingPositions::converted_copy)
            .transpose()?
            .unwrap_or_default();
        let live = live.map(LivePositions::converted_copy).unwrap_or_default();
        let live_keys: BTreeSet<_> = live.saving_order()?.into_iter().collect();
        ensure!(
            live_keys.len() + pending_keys.len() == records.len()
                && live_keys
                    .iter()
                    .all(|pos| records.contains_key(pos) && !pending_keys.contains(pos)),
            "materialized block entities do not match history"
        );
        let mut pending_records = BTreeMap::new();
        for pos in &pending_keys {
            pending_records.insert(*pos, records.remove(pos).expect("validated pending entity"));
        }
        Ok(Self {
            live_records: records,
            pending_records,
            pending,
            live,
        })
    }

    fn saved(&self) -> Result<native_persistence::nbt::Tag> {
        ensure!(
            self.pending.members().is_empty() && self.pending_records.is_empty(),
            "postprocessed block entities remain pending"
        );
        self.saved_in_order(self.live.saving_order()?)
    }

    fn saved_in_order(&self, order: Vec<[i32; 3]>) -> Result<native_persistence::nbt::Tag> {
        use native_persistence::nbt::{Tag, TagType};
        let values = order
            .into_iter()
            .map(|pos| {
                let mut data = self
                    .live_records
                    .get(&pos)
                    .context("postprocessed block entity is missing")?
                    .clone();
                let Tag::Compound(fields) = &mut data else {
                    bail!("invalid postprocessed block entity")
                };
                ensure!(
                    !fields.iter().any(|(name, _)| name.matches("keepPacked")),
                    "duplicate keepPacked field"
                );
                fields.push(("keepPacked".into(), Tag::Byte(0)));
                Ok(data)
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            values.len() == self.live_records.len(),
            "postprocessed block entity order is incomplete"
        );
        Ok(Tag::List {
            element_type: TagType::Compound,
            values,
        })
    }
}

/// An isolated attempt. The source snapshot is immutable, and no ticks are
/// returned if a callback fails or if any chunk remains unfinished.
#[derive(Clone)]
pub struct GeneratedPostprocessing {
    pub(super) world: Arc<World>,
    pub(super) source: Arc<World>,
    pub(super) batch_revision: Option<u64>,
    min_y: i32,
    max_y: i32,
    pub(super) region: ConvertedPostprocessingRegion,
    required: BTreeSet<ChunkPos>,
    completed: BTreeSet<ChunkPos>,
    active: Option<ChunkPos>,
    pub(super) failed: bool,
    pub(super) light: Option<VisibleLightSnapshot>,
    pub(super) light_checkpoint: Option<PostprocessingLightCheckpoint>,
    mushroom_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    aquatic_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    leaf_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    snow_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    vegetation_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    fence_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    wall_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    speleothem_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    bubble_tags: Option<Arc<native_resources::fluid_tags::BubbleColumnTags>>,
    washed_blocks: Option<Arc<BTreeSet<String>>>,
    lava_fluids: Option<Arc<BTreeSet<String>>>,
    water_fluids: Option<Arc<BTreeSet<String>>>,
    water_source_conversion: Option<bool>,
    lava_rules: Option<GeneratedLavaRules>,
    lava_fizz: Vec<BlockPosition>,
    block_drops: Option<super::postprocessing_drops::GeneratedBlockDrops>,
    edits: Vec<BlockPosition>,
    edit_states: Vec<(BlockStateId, BlockStateId)>,
    feature_edit_kinds: BTreeMap<usize, super::CapturedFeatureWriteKind>,
    read_chunks: RefCell<BTreeSet<ChunkPos>>,
    light_reads: RefCell<BTreeSet<ChunkPos>>,
    pub(super) light_checks: Vec<BlockPosition>,
    pub(super) light_section_statuses: Vec<(ChunkPos, i32, bool)>,
    heightmaps: BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps>,
    worldgen_surface: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    worldgen_ocean: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    heightmap_tags: Option<Arc<native_resources::heightmap_tags::HeightmapTags>>,
    block_entities: BTreeMap<ChunkPos, ConvertedBlockEntities>,
    pub(super) entity_candidates:
        BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    block_entity_edits: BTreeMap<BlockPosition, (BlockState, BlockState)>,
    bonus_chest_attempted: bool,
}

/// A private append-only terrain expansion for a paused captured pass.
/// Neither the original terrain nor the pass changes while it is prepared.
pub struct CapturedTerrainAppend<'a> {
    before: &'a super::CarvedTerrainWorld,
    stage: &'a GeneratedPostprocessing,
    terrain: super::CarvedTerrainWorld,
    added: BTreeSet<ChunkPos>,
}

/// Evidence that an expansion preserved the original terrain chunks. This
/// does not prove light, feature ordering, live state, or save safety.
pub struct GeneratedTerrainAppendProof {
    pub(super) before: Arc<World>,
    pub(super) after: Arc<World>,
}

/// Evidence for the exact terrain snapshots returned by a successful private
/// feature reconciliation. Writes preserve light behavior and air occupancy;
/// supported protochunk sulfur writes also preserve their pending entities
/// and do not enqueue a Java light check.
/// The caller must still prove feature scheduling, live inputs and spawn order.
pub struct GeneratedLightInvariantFeatureProof {
    pub(super) before: Arc<World>,
    pub(super) after: Arc<World>,
    pub(super) changed_protochunks: BTreeSet<ChunkPos>,
}

/// Evidence for terrain changes that require no new light task in the
/// returned terrain baseline. Converted chunk changes remain in the separate
/// postprocessing history, including any pending light callbacks. This can
/// include explicitly validated writes to newly generated protochunks before
/// light initialization; the observed engine must validate those separately.
pub struct GeneratedNoLightTaskFeatureProof {
    pub(super) before: Arc<World>,
    pub(super) after: Arc<World>,
    pub(super) changed_protochunks: BTreeSet<ChunkPos>,
    pub(super) unlit_callbacks: BTreeSet<ChunkPos>,
    minecart_uuids: BTreeSet<[i32; 4]>,
}

impl GeneratedNoLightTaskFeatureProof {
    /// Minecart identities admitted in this private transition. The caller
    /// must still validate live and uncaptured identities before publication.
    pub fn minecart_uuids(&self) -> &BTreeSet<[i32; 4]> {
        &self.minecart_uuids
    }
}

#[derive(Clone, Copy)]
struct FeatureMinecartChecks<'a> {
    allowed: &'a BTreeSet<ChunkPos>,
    known_ids: &'a BTreeSet<[i32; 4]>,
}

/// Private structure and feature results returned after terrain and observed
/// light reconciliation. Structure sources and live publication still require
/// independent validation by the caller.
pub struct ObservedMixedFeatureEffects<R> {
    pub placements: Vec<bool>,
    pub starts: Vec<Vec<super::PreparedStructureStart>>,
    pub placement: R,
}

/// A detached view of terrain after the captured LevelChunk conversions.
/// Only explicitly supported feature effects can be reconciled into a new
/// postprocessing draft. Light-changing effects require an observed engine;
/// converted callbacks remain in the stage, while uninitialized protochunks
/// require separate provenance. Publication needs further validation.
pub struct CapturedPostprocessingFeatureInput {
    terrain: super::CarvedTerrainWorld,
    source: Arc<World>,
    processed: Arc<World>,
    converted: BTreeSet<ChunkPos>,
    source_ticks: Arc<super::FeatureTickContext>,
    source_entities: Arc<super::FeatureBlockEntities>,
    feature_light: Option<VisibleLightSnapshot>,
    feature_light_reads: BTreeSet<ChunkPos>,
    source_terrain: super::CarvedTerrainWorld,
    source_tasks: BTreeMap<ChunkPos, super::postprocessing::PostprocessingTask>,
    source_required: BTreeSet<ChunkPos>,
    source_completed: BTreeSet<ChunkPos>,
    source_active: Option<ChunkPos>,
    source_heightmaps: BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps>,
    source_worldgen_surface: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    source_worldgen_ocean: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    source_light: Option<VisibleLightSnapshot>,
    source_light_checkpoint: Option<PostprocessingLightCheckpoint>,
    source_edits: Vec<BlockPosition>,
    source_edit_states: Vec<(BlockStateId, BlockStateId)>,
    source_feature_edit_kinds: BTreeMap<usize, super::CapturedFeatureWriteKind>,
    source_light_checks: Vec<BlockPosition>,
    source_light_section_statuses: Vec<(ChunkPos, i32, bool)>,
    source_entity_candidates: BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    source_block_entity_edits: BTreeMap<BlockPosition, (BlockState, BlockState)>,
    source_lava_rules: Option<GeneratedLavaRules>,
    source_water_conversion: Option<bool>,
    source_bonus_chest_attempted: bool,
}

/// The block-writing operation that produced a transition in a captured
/// postprocessing pass followed by feature placement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedGenerationWriteKind {
    Postprocessing,
    Feature(super::CapturedFeatureWriteKind),
}

/// An ordered state change. IDs belong to the resulting feature world.
/// No-op calls and non-block effects are deliberately not represented.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedGenerationBlockWrite {
    pub position: [i32; 3],
    pub before: BlockStateId,
    pub after: BlockStateId,
    pub kind: CapturedGenerationWriteKind,
    pub converted: bool,
}

/// Validate every changed block in the shared snapshots, including changes
/// missing from the journal. Unchanged chunk and section arrays are skipped.
fn validate_block_delta(
    before: &World,
    after: &World,
    latest: &BTreeMap<[i32; 3], BlockStateId>,
) -> Result<()> {
    ensure!(
        before.dimension == after.dimension
            && before.chunks.keys().eq(after.chunks.keys())
            && before
                .states()
                .all(|(id, state)| after.state(id) == Some(state)),
        "captured block snapshots differ"
    );
    for (position, old_chunk) in &before.chunks {
        let new_chunk = &after.chunks[position];
        if Arc::ptr_eq(old_chunk, new_chunk) {
            continue;
        }
        ensure!(
            old_chunk.sections.keys().eq(new_chunk.sections.keys()),
            "captured block sections differ"
        );
        for (&section_y, old_section) in &old_chunk.sections {
            let new_section = &new_chunk.sections[&section_y];
            if Arc::ptr_eq(old_section, new_section) {
                continue;
            }
            match (&old_section.blocks, &new_section.blocks) {
                (None, None) => continue,
                (Some(old), Some(new)) => {
                    for (index, (&old, &new)) in old.iter().zip(new.iter()).enumerate() {
                        if old == new {
                            continue;
                        }
                        let x = position
                            .x
                            .checked_mul(16)
                            .and_then(|base| base.checked_add((index % 16) as i32))
                            .context("captured block X overflow")?;
                        let y = i32::from(section_y) * 16 + (index / 256) as i32;
                        let z = position
                            .z
                            .checked_mul(16)
                            .and_then(|base| base.checked_add(((index % 256) / 16) as i32))
                            .context("captured block Z overflow")?;
                        ensure!(
                            latest.get(&[x, y, z]) == Some(&new),
                            "captured block change is absent from its history"
                        );
                    }
                }
                _ => bail!("captured block section availability changed"),
            }
        }
    }
    Ok(())
}

fn same_shared_map<K: Ord, V: ?Sized>(
    left: &BTreeMap<K, Arc<V>>,
    right: &BTreeMap<K, Arc<V>>,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((a_key, a), (b_key, b))| a_key == b_key && Arc::ptr_eq(a, b))
}

fn same_candidate_records(
    left: &BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    right: &BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|((a_pos, a), (b_pos, b))| {
            a_pos == b_pos
                && match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                }
        })
}

fn same_light_checkpoint(
    left: &Option<PostprocessingLightCheckpoint>,
    right: &Option<PostprocessingLightCheckpoint>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            Arc::ptr_eq(&a.world, &b.world)
                && a.visible == b.visible
                && same_shared_map(&a.sky_sources, &b.sky_sources)
                && a.drained_checks == b.drained_checks
                && a.drained_statuses == b.drained_statuses
                && match (&a.origin, &b.origin) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
                && match (&a.queued, &b.queued) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        }
        _ => false,
    }
}

fn same_feature_source(
    left: &super::CarvedTerrainWorld,
    right: &super::CarvedTerrainWorld,
) -> bool {
    Arc::ptr_eq(&left.world, &right.world)
        && left.seed == right.seed
        && left.min_y == right.min_y
        && left.height == right.height
        && left.completed_decoration == right.completed_decoration
        && left.has_published_light == right.has_published_light
        && Arc::ptr_eq(
            &left.converted_feature_chunks,
            &right.converted_feature_chunks,
        )
        && left.feature_write_journal.is_none()
        && right.feature_write_journal.is_none()
        && left.feature_tick_context.is_none()
        && right.feature_tick_context.is_none()
        && left.feature_block_entities.is_none()
        && right.feature_block_entities.is_none()
        && same_shared_map(
            &left.ore_ocean_floor_heights,
            &right.ore_ocean_floor_heights,
        )
        && same_shared_map(
            &left.feature_world_surface_heights,
            &right.feature_world_surface_heights,
        )
        && same_shared_map(&left.final_heightmaps, &right.final_heightmaps)
        && same_shared_map(&left.postprocessing, &right.postprocessing)
        && same_shared_map(&left.noise_postprocessing, &right.noise_postprocessing)
        && same_shared_map(&left.surface_postprocessing, &right.surface_postprocessing)
        && same_shared_map(&left.carver_postprocessing, &right.carver_postprocessing)
        && same_shared_map(&left.feature_postprocessing, &right.feature_postprocessing)
        && Arc::ptr_eq(&left.generated_bee_nests, &right.generated_bee_nests)
        && Arc::ptr_eq(
            &left.generated_monster_entities,
            &right.generated_monster_entities,
        )
        && same_shared_map(&left.generated_entity_order, &right.generated_entity_order)
        && same_shared_map(
            &left.generated_pending_order,
            &right.generated_pending_order,
        )
        && Arc::ptr_eq(&left.generated_entities, &right.generated_entities)
        && Arc::ptr_eq(&left.generated_poi_changes, &right.generated_poi_changes)
}

impl CapturedPostprocessingFeatureInput {
    /// Read converted blocks and their copied final heightmaps, alongside
    /// unchanged unconverted terrain. The snapshot shares immutable chunks.
    pub fn terrain(&self) -> &super::CarvedTerrainWorld {
        &self.terrain
    }

    /// Validate appended fresh mineshaft minecarts on this detached candidate.
    /// `known_ids` must include every identity observed by the caller, and
    /// `allowed` must be the feature pass's proven writable destinations.
    /// This check does not reconcile or publish entities, prove global UUID
    /// uniqueness, or establish the feature and light execution order.
    pub fn validate_mineshaft_minecarts(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        allowed: &BTreeSet<ChunkPos>,
        known_ids: &BTreeSet<[i32; 4]>,
    ) -> Result<BTreeSet<[i32; 4]>> {
        ensure!(
            self.has_current_block_snapshot(terrain, stage)
                && same_feature_source(&self.source_terrain, terrain)
                && same_candidate_records(&self.source_entity_candidates, &stage.entity_candidates),
            "minecart feature source is stale"
        );
        feature_entities::validate_minecarts(
            terrain,
            &self.processed,
            &self.terrain,
            &self.converted,
            allowed,
            known_ids,
        )
    }

    /// Converted queues after feature schedules. Protochunk ticks remain in
    /// `terrain()`; all other effects and live ordering require reconciliation.
    pub fn ticks(&self) -> &RegionTicks {
        &self
            .terrain
            .feature_tick_context
            .as_ref()
            .expect("captured feature tick context")
            .ticks
    }

    /// Inspect a live chest without promoting a pending entry.
    #[cfg(test)]
    pub(crate) fn live_chest(
        &self,
        pos: [i32; 3],
    ) -> Result<Option<&native_persistence::nbt::Tag>> {
        use native_persistence::nbt::Tag;
        let chunk = ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        ensure!(
            self.converted.contains(&chunk),
            "chest chunk is not converted"
        );
        let context = self
            .terrain
            .feature_block_entities
            .as_ref()
            .context("converted feature block entities missing")?;
        ensure!(
            !context.is_unknown(pos),
            "converted chest effects are unknown"
        );
        let entities = context
            .chunks
            .get(&chunk)
            .context("converted block entity chunk missing")?;
        let Some(tag) = entities.live_records.get(&pos) else {
            return Ok(None);
        };
        ensure!(
            matches!(tag.get("id"), Some(Tag::String(id)) if id.matches("minecraft:chest")),
            "converted chest entity type is unsupported"
        );
        Ok(Some(tag))
    }

    /// Check the captured tick queues and lava-delay rule independently of
    /// block, light, entity and other postprocessing dependencies.
    pub fn has_current_tick_snapshot(&self, stage: &GeneratedPostprocessing) -> bool {
        !stage.failed
            && Arc::ptr_eq(&self.source, &stage.source)
            && self.converted.iter().eq(stage.region.tasks.keys())
            && stage.region.ticks == self.source_ticks.ticks
            && stage.lava_rules.map(|rules| rules.fast_lava) == self.source_ticks.fast_lava
    }

    /// Check the exact live and pending block-entity contents and Java map
    /// histories. Blocks, ticks, lighting and other state need separate checks.
    pub fn has_current_block_entity_snapshot(&self, stage: &GeneratedPostprocessing) -> bool {
        !stage.failed
            && Arc::ptr_eq(&self.source, &stage.source)
            && self.converted.iter().eq(stage.region.tasks.keys())
            && self.source_entities.chunks.len() == stage.block_entities.len()
            && self
                .source_entities
                .chunks
                .iter()
                .zip(&stage.block_entities)
                .all(|((source_pos, source), (current_pos, current))| {
                    source_pos == current_pos && source.same_snapshot(current)
                })
    }

    /// Reconcile light-invariant direct writes and verified protochunk sulfur
    /// writes. Converted writes stay in the callback history; protochunk
    /// writes become part of the new terrain baseline. Other chunk block
    /// updates still need callback reconciliation.
    /// Both inputs stay intact, and callers must validate live state, light and
    /// earlier observations before using either returned snapshot.
    pub fn reconcile_light_invariant_features(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(super::CarvedTerrainWorld, GeneratedPostprocessing)> {
        let (terrain, stage, _) =
            self.reconcile_light_invariant_features_with_proof(terrain, stage, registry)?;
        Ok((terrain, stage))
    }

    /// Reconcile the same supported effects and retain a proof tied to the
    /// returned terrain. The proof does not establish feature order or safety
    /// of publishing the result to a live session.
    pub fn reconcile_light_invariant_features_with_proof(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        GeneratedLightInvariantFeatureProof,
    )> {
        self.reconcile_light_invariant_features_proved_with(
            terrain,
            stage,
            &BTreeSet::new(),
            &mut |state| {
                if !registry.is_canonical_state(&state.name, &state.properties) {
                    return None;
                }
                Some((
                    super::generated_state_is_air(registry, state)?,
                    registry.has_block_entity(&state.name)?,
                ))
            },
        )
    }

    #[cfg(test)]
    fn reconcile_light_invariant_features_with(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(super::CarvedTerrainWorld, GeneratedPostprocessing)> {
        let (terrain, stage, _) = self.reconcile_light_invariant_features_proved_with(
            terrain,
            stage,
            &BTreeSet::new(),
            classify,
        )?;
        Ok((terrain, stage))
    }

    fn reconcile_light_invariant_features_proved_with(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        light_only: &BTreeSet<ChunkPos>,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        GeneratedLightInvariantFeatureProof,
    )> {
        let (terrain, stage, proof) = self.reconcile_features_without_light_tasks_proved_with(
            terrain,
            stage,
            light_only,
            &BTreeSet::new(),
            classify,
        )?;
        debug_assert!(proof.unlit_callbacks.is_empty());
        Ok((
            terrain,
            stage,
            GeneratedLightInvariantFeatureProof {
                before: proof.before,
                after: proof.after,
                changed_protochunks: proof.changed_protochunks,
            },
        ))
    }

    fn reconcile_features_without_light_tasks_proved_with(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        light_only: &BTreeSet<ChunkPos>,
        unlit_arrivals: &BTreeSet<ChunkPos>,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.reconcile_features_without_light_tasks_with_minecarts(
            terrain,
            stage,
            light_only,
            unlit_arrivals,
            classify,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_features_without_light_tasks_with_minecarts(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        light_only: &BTreeSet<ChunkPos>,
        unlit_arrivals: &BTreeSet<ChunkPos>,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
        record_converted_mushroom_light: bool,
        minecarts: Option<FeatureMinecartChecks<'_>>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        GeneratedNoLightTaskFeatureProof,
    )> {
        ensure!(
            self.has_current_block_snapshot(terrain, stage)
                && self.has_current_tick_snapshot(stage)
                && self.has_current_block_entity_snapshot(stage)
                && same_feature_source(&self.source_terrain, terrain)
                && self.source_tasks == stage.region.tasks
                && self.source_required == stage.required
                && self.source_completed == stage.completed
                && self.source_active == stage.active
                && self.source_heightmaps == stage.heightmaps
                && same_shared_map(&self.source_worldgen_surface, &stage.worldgen_surface)
                && same_shared_map(&self.source_worldgen_ocean, &stage.worldgen_ocean)
                && self.source_light == stage.light
                && same_light_checkpoint(&self.source_light_checkpoint, &stage.light_checkpoint)
                && self.source_edits == stage.edits
                && self.source_edit_states == stage.edit_states
                && self.source_feature_edit_kinds == stage.feature_edit_kinds
                && self.source_light_checks == stage.light_checks
                && self.source_light_section_statuses == stage.light_section_statuses
                && same_candidate_records(&self.source_entity_candidates, &stage.entity_candidates)
                && self.source_block_entity_edits == stage.block_entity_edits
                && self.source_lava_rules == stage.lava_rules
                && self.source_water_conversion == stage.water_source_conversion
                && self.source_bonus_chest_attempted == stage.bonus_chest_attempted,
            "captured feature source is stale"
        );
        let candidate = &self.terrain;
        let source = &self.source_terrain;
        ensure!(
            candidate.seed == source.seed
                && candidate.min_y == source.min_y
                && candidate.height == source.height
                && candidate.has_published_light == source.has_published_light,
            "feature terrain metadata needs separate reconciliation"
        );
        ensure!(
            same_shared_map(&candidate.postprocessing, &source.postprocessing)
                && same_shared_map(
                    &candidate.noise_postprocessing,
                    &source.noise_postprocessing
                )
                && same_shared_map(
                    &candidate.surface_postprocessing,
                    &source.surface_postprocessing
                )
                && same_shared_map(
                    &candidate.carver_postprocessing,
                    &source.carver_postprocessing
                ),
            "earlier postprocessing marks need separate reconciliation"
        );
        ensure!(
            source
                .feature_postprocessing
                .keys()
                .all(|pos| candidate.feature_postprocessing.contains_key(pos)),
            "feature postprocessing marks were removed"
        );
        let mut changed_marks = Vec::new();
        let max_y = source
            .min_y
            .checked_add(source.height)
            .context("feature postprocessing bounds overflow")?;
        for (&pos, marks) in &candidate.feature_postprocessing {
            let previous = source.feature_postprocessing.get(&pos);
            if previous.is_some_and(|previous| Arc::ptr_eq(previous, marks)) {
                continue;
            }
            ensure!(
                !self.converted.contains(&pos) && !light_only.contains(&pos),
                "feature postprocessing marks changed a converted or saved-light chunk"
            );
            let chunk = terrain
                .world
                .chunks
                .get(&pos)
                .context("feature postprocessing chunk is missing from terrain")?;
            let processed = self
                .processed
                .chunks
                .get(&pos)
                .context("feature postprocessing chunk is missing from the pass")?;
            let status = chunk
                .status
                .as_deref()
                .and_then(super::schedule::GenerationStage::from_id);
            ensure!(
                chunk.position == pos
                    && processed.position == pos
                    && chunk.status == processed.status
                    && status.is_some_and(|status| {
                        status >= super::schedule::GenerationStage::Terrain
                            && status < super::schedule::GenerationStage::Full
                    }),
                "feature postprocessing chunk is not a known protochunk"
            );
            ensure!(
                marks.bounds() == (source.min_y, max_y)
                    && previous.is_none_or(|previous| {
                        previous.bounds() == marks.bounds()
                            && previous.sections().len() == marks.sections().len()
                            && previous
                                .sections()
                                .iter()
                                .zip(marks.sections())
                                .all(|(old, new)| new.starts_with(old))
                    }),
                "feature postprocessing marks are not an ordered extension"
            );
            changed_marks.push((pos, Arc::clone(marks)));
        }
        ensure!(
            Arc::ptr_eq(&candidate.generated_bee_nests, &source.generated_bee_nests),
            "feature bee nests need separate reconciliation"
        );
        let combined = self.ordered_block_writes(terrain, stage)?;
        let sulfur_sidecars = if !Arc::ptr_eq(
            &candidate.generated_monster_entities,
            &source.generated_monster_entities,
        ) || !same_shared_map(
            &candidate.generated_pending_order,
            &source.generated_pending_order,
        ) {
            let sulfur_only = source
                .generated_monster_entities
                .values()
                .chain(candidate.generated_monster_entities.values())
                .all(|value| {
                    matches!(
                        value,
                        Some(super::GeneratedMonsterRoomEntity::PendingPotentSulfur { .. })
                    )
                });
            if sulfur_only {
                sulfur::validate_pending_sulfur(
                    source,
                    candidate,
                    &combined[stage.edits.len()..],
                    &self.converted,
                    light_only,
                )?;
            }
            sulfur_only
        } else {
            false
        };
        let spawner_sidecars = !sulfur_sidecars
            && !Arc::ptr_eq(
                &candidate.generated_monster_entities,
                &source.generated_monster_entities,
            )
            && source.generated_monster_entities.is_empty()
            && !candidate.generated_monster_entities.is_empty()
            && candidate.generated_monster_entities.values().all(|value| {
                matches!(
                    value,
                    Some(super::GeneratedMonsterRoomEntity::CaveSpiderSpawner(_))
                )
            });
        if spawner_sidecars {
            spawner::validate_cave_spider_spawners(
                source,
                candidate,
                &combined[stage.edits.len()..],
                &self.converted,
                light_only,
                unlit_arrivals,
            )?;
        }
        let gateway_sidecars = !sulfur_sidecars
            && !spawner_sidecars
            && !Arc::ptr_eq(
                &candidate.generated_monster_entities,
                &source.generated_monster_entities,
            )
            && source.generated_monster_entities.is_empty()
            && !candidate.generated_monster_entities.is_empty()
            && candidate.generated_monster_entities.values().all(|value| {
                matches!(
                    value,
                    Some(
                        super::GeneratedMonsterRoomEntity::Gateway { .. }
                            | super::GeneratedMonsterRoomEntity::PendingGateway { .. }
                    )
                )
            });
        if gateway_sidecars {
            gateway::validate_fresh_gateways(
                source,
                candidate,
                &combined[stage.edits.len()..],
                &self.converted,
                light_only,
                unlit_arrivals,
            )?;
        }
        ensure!(
            sulfur_sidecars
                || spawner_sidecars
                || gateway_sidecars
                || Arc::ptr_eq(
                    &candidate.generated_monster_entities,
                    &source.generated_monster_entities
                ),
            "feature generated block entities need separate reconciliation ({} before, {} after; new: {})",
            source.generated_monster_entities.len(),
            candidate.generated_monster_entities.len(),
            candidate
                .generated_monster_entities
                .iter()
                .find(|(pos, _)| !source.generated_monster_entities.contains_key(*pos))
                .map_or("none", |(_, entity)| match entity {
                    None => "unfinished",
                    Some(super::GeneratedMonsterRoomEntity::Chest(_)) => "chest",
                    Some(super::GeneratedMonsterRoomEntity::EmptyChest(_)) => "empty chest",
                    Some(super::GeneratedMonsterRoomEntity::Spawner(_)) => "spawner",
                    Some(super::GeneratedMonsterRoomEntity::CaveSpiderSpawner(_)) =>
                        "cave spider spawner",
                    Some(super::GeneratedMonsterRoomEntity::Brushable(_)) => "brushable",
                    Some(super::GeneratedMonsterRoomEntity::Vault(_)) => "vault",
                    Some(super::GeneratedMonsterRoomEntity::DecoratedPot(_)) => "decorated pot",
                    Some(super::GeneratedMonsterRoomEntity::Barrel(_)) => "barrel",
                    Some(super::GeneratedMonsterRoomEntity::Hopper(_)) => "hopper",
                    Some(super::GeneratedMonsterRoomEntity::Dispenser(_)) => "dispenser",
                    Some(super::GeneratedMonsterRoomEntity::TrialSpawner(_)) => "trial spawner",
                    Some(super::GeneratedMonsterRoomEntity::PendingChest { .. }) => "pending chest",
                    Some(super::GeneratedMonsterRoomEntity::PendingPotentSulfur { .. }) =>
                        "pending potent sulfur",
                    Some(super::GeneratedMonsterRoomEntity::Gateway { .. }) => "gateway",
                    Some(super::GeneratedMonsterRoomEntity::PendingGateway { .. }) =>
                        "pending gateway",
                })
        );
        ensure!(
            (spawner_sidecars
                || gateway_sidecars
                || same_shared_map(
                    &candidate.generated_entity_order,
                    &source.generated_entity_order
                )) && (sulfur_sidecars
                || gateway_sidecars
                || same_shared_map(
                    &candidate.generated_pending_order,
                    &source.generated_pending_order
                )),
            "feature entities need separate reconciliation"
        );
        let minecart_uuids = if let Some(checks) = minecarts {
            ensure!(
                checks.allowed.is_disjoint(light_only),
                "minecart destination overlaps saved-light context"
            );
            feature_entities::validate_minecarts(
                terrain,
                &self.processed,
                candidate,
                &self.converted,
                checks.allowed,
                checks.known_ids,
            )?
        } else {
            ensure!(
                Arc::ptr_eq(&candidate.generated_entities, &source.generated_entities),
                "feature entities need separate reconciliation"
            );
            BTreeSet::new()
        };
        ensure!(
            Arc::ptr_eq(
                &candidate.generated_poi_changes,
                &source.generated_poi_changes
            ),
            "feature points of interest need separate reconciliation"
        );
        let before = &self.processed;
        let after = &candidate.world;
        ensure!(
            before.dimension == after.dimension
                && before.dimension_type == after.dimension_type
                && before.inline_dimension_type == after.inline_dimension_type
                && before.biome_zoom_seed() == after.biome_zoom_seed()
                && before.biome_count() == after.biome_count()
                && before.missing_chunks == after.missing_chunks,
            "feature world metadata needs separate reconciliation"
        );
        let (block_ticks, fluid_ticks) = feature_ticks::validate_proto_ticks(
            &terrain.world,
            before,
            after,
            &self.converted,
            light_only,
        )?;
        ensure!(
            before.saved_block_entities == after.saved_block_entities
                && before.live_block_entities == after.live_block_entities,
            "feature saved block entities need separate reconciliation"
        );
        ensure!(
            Arc::ptr_eq(
                &before.block_edits_snapshot(),
                &after.block_edits_snapshot()
            ),
            "feature live block edits need separate reconciliation"
        );
        let mut feature_writes = Vec::new();
        let mut changed_protochunks = BTreeSet::new();
        let mut unlit_callbacks = BTreeSet::new();
        let mut section_counts = BTreeMap::new();
        let mut feature_light_checks = Vec::new();
        let mut feature_light_statuses = Vec::new();
        for write in combined.into_iter().skip(stage.edits.len()) {
            let [x, _, z] = write.position;
            let position = ChunkPos {
                x: x.div_euclid(16),
                z: z.div_euclid(16),
            };
            ensure!(
                !light_only.contains(&position),
                "feature wrote to an auxiliary saved-light chunk"
            );
            ensure!(
                matches!(write.kind, CapturedGenerationWriteKind::Feature(_)),
                "feature write kind is missing"
            );
            let old = after
                .state(write.before)
                .context("feature source state is missing")?;
            let new = after
                .state(write.after)
                .context("feature replacement state is missing")?;
            let (old_air, old_entity) = classify(old).context("unknown feature source state")?;
            let (new_air, new_entity) =
                classify(new).context("unknown feature replacement state")?;
            let sulfur_write = sulfur_sidecars
                && !write.converted
                && (old.name == "minecraft:potent_sulfur" || new.name == "minecraft:potent_sulfur")
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let known_solid = (matches!(
                old.name.as_str(),
                "minecraft:sulfur" | "minecraft:stone" | "minecraft:cinnabar"
            ) && old.properties.is_empty())
                || (old.name == "minecraft:deepslate"
                    && old.properties.len() == 1
                    && old.properties.get("axis").map(String::as_str) == Some("y"));
            let solid_sulfur_write = !write.converted
                && known_solid
                && new.name == "minecraft:sulfur"
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::skips_light_check_for_edit(old, new) == Some(true);
            let waterlogged_spike_write = !write.converted
                && old.name == "minecraft:water"
                && old.properties.len() == 1
                && old.properties.get("level").map(String::as_str) == Some("0")
                && new.name == "minecraft:sulfur_spike"
                && new.properties.get("waterlogged").map(String::as_str) == Some("true")
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::skips_light_check_for_edit(old, new) == Some(true);
            let water_aquatic_write = !write.converted
                && old.name == "minecraft:water"
                && old.properties.len() == 1
                && old.properties.get("level").map(String::as_str) == Some("0")
                && ((matches!(new.name.as_str(), "minecraft:seagrass" | "minecraft:kelp_plant")
                    && new.properties.is_empty())
                    || (new.name == "minecraft:tall_seagrass"
                        && new.properties.len() == 1
                        && matches!(
                            new.properties.get("half").map(String::as_str),
                            Some("lower" | "upper")
                        ))
                    || (new.name == "minecraft:kelp"
                        && new.properties.len() == 1
                        && new.properties.contains_key("age")))
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::skips_light_check_for_edit(old, new) == Some(true);
            let dry_spike_write = !write.converted
                && matches!(old.name.as_str(), "minecraft:air" | "minecraft:cave_air")
                && old.properties.is_empty()
                && new.name == "minecraft:sulfur_spike"
                && new.properties.get("waterlogged").map(String::as_str) == Some("false")
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::skips_light_check_for_edit(old, new) == Some(true);
            // On a converted LevelChunk, mushroom onPlace and air removal
            // callbacks are inert; section status and light checks still apply.
            let mushroom_transition = matches!(
                old.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            ) && old.properties.is_empty()
                && matches!(
                    new.name.as_str(),
                    "minecraft:brown_mushroom" | "minecraft:red_mushroom"
                )
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::skips_light_check_for_edit(old, new)
                    == Some(new.name == "minecraft:red_mushroom");
            let mushroom_write =
                record_converted_mushroom_light && write.converted && mushroom_transition;
            // Before INITIALIZE_LIGHT, ProtoChunk does not report section
            // changes or enqueue block checks, even for an emitting mushroom.
            let unlit_mushroom_write =
                !write.converted && unlit_arrivals.contains(&position) && mushroom_transition;
            let unlit_liquid_write = !write.converted
                && unlit_arrivals.contains(&position)
                && known_solid
                && matches!(new.name.as_str(), "minecraft:water" | "minecraft:lava")
                && new.properties.len() == 1
                && new.properties.get("level").map(String::as_str) == Some("0")
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let unlit_cave_air_write = !write.converted
                && unlit_arrivals.contains(&position)
                && known_solid
                && new.name == "minecraft:cave_air"
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let unlit_air_variant_write = !write.converted
                && unlit_arrivals.contains(&position)
                && old.name == "minecraft:air"
                && old.properties.is_empty()
                && new.name == "minecraft:cave_air"
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let dry_lichen_faces = |state: &BlockState| -> Option<u8> {
                if !super::ore::valid_lichen(state)
                    || state.properties.get("waterlogged").map(String::as_str) != Some("false")
                {
                    return None;
                }
                Some(
                    ["down", "up", "north", "south", "west", "east"]
                        .into_iter()
                        .enumerate()
                        .fold(0, |mask, (index, face)| {
                            mask | (u8::from(state.properties[face] == "true") << index)
                        }),
                )
            };
            let old_lichen_faces = dry_lichen_faces(old);
            let new_lichen_faces = dry_lichen_faces(new);
            let unlit_lichen_write = !write.converted
                && unlit_arrivals.contains(&position)
                && matches!(old.name.as_str(), "minecraft:air" | "minecraft:cave_air")
                && old.properties.is_empty()
                && new_lichen_faces.is_some_and(|faces| faces != 0)
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let unlit_cobweb_write = !write.converted
                && unlit_arrivals.contains(&position)
                && matches!(old.name.as_str(), "minecraft:air" | "minecraft:cave_air")
                && old.properties.is_empty()
                && new.name == "minecraft:cobweb"
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let unlit_spawner_write = spawner_sidecars
                && !write.converted
                && unlit_arrivals.contains(&position)
                && matches!(
                    old.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:cobweb"
                )
                && old.properties.is_empty()
                && new.name == "minecraft:spawner"
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            let unlit_gateway_write = gateway_sidecars
                && !write.converted
                && unlit_arrivals.contains(&position)
                && old.name == "minecraft:air"
                && old.properties.is_empty()
                && matches!(new.name.as_str(), "minecraft:bedrock" | "minecraft:end_gateway")
                && new.properties.is_empty()
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                );
            // Every dry lichen state is shape-independent for Java light
            // checks; adding one face to an emissive state queues no check.
            let lichen_face_write = !write.converted
                && old_lichen_faces.zip(new_lichen_faces).is_some_and(|(before, after)| {
                    before != 0 && before & after == before && (before ^ after).count_ones() == 1
                })
                && matches!(
                    write.kind,
                    CapturedGenerationWriteKind::Feature(
                        super::CapturedFeatureWriteKind::ChunkSetBlock
                    )
                )
                && native_world::block_light::same_light_behavior(old, new) == Some(true);
            let unlit_write = unlit_liquid_write
                || unlit_cave_air_write
                || unlit_air_variant_write
                || unlit_lichen_write
                || unlit_cobweb_write
                || unlit_mushroom_write
                || unlit_spawner_write
                || unlit_gateway_write;
            if unlit_write {
                let chunk = before
                    .chunks
                    .get(&position)
                    .context("unlit feature chunk is missing")?;
                ensure!(
                    chunk.status.as_deref() == Some("minecraft:terrain")
                        && !chunk.block_light_correct
                        && chunk
                            .sections
                            .values()
                            .all(|section| section.block_light.is_none()
                                && section.sky_light.is_none()),
                    "feature source is not an unlit terrain protochunk"
                );
                unlit_callbacks.insert(position);
            }
            if unlit_cave_air_write
                || unlit_air_variant_write
                || dry_spike_write
                || mushroom_write
                || unlit_lichen_write
                || unlit_cobweb_write
                || unlit_spawner_write
                || unlit_gateway_write
            {
                let chunk = before
                    .chunks
                    .get(&position)
                    .context("feature chunk is missing")?;
                let section_y = i8::try_from(write.position[1].div_euclid(16))
                    .context("feature section is out of range")?;
                let key = (position, section_y);
                if !section_counts.contains_key(&key) {
                    let blocks = chunk
                        .sections
                        .get(&section_y)
                        .and_then(|section| section.blocks.as_deref())
                        .context("feature section is missing")?;
                    let mut states = BTreeMap::<BlockStateId, usize>::new();
                    for &state in blocks.iter() {
                        *states.entry(state).or_default() += 1;
                    }
                    let mut non_air = 0;
                    for (id, count) in states {
                        let state = before
                            .state(id)
                            .context("feature section state is missing")?;
                        let (air, _) = classify(state).context("unknown feature section state")?;
                        if !air {
                            non_air += count;
                        }
                    }
                    section_counts.insert(key, non_air);
                }
                let count = section_counts.get_mut(&key).expect("checked section");
                if unlit_cave_air_write {
                    ensure!(
                        *count > 1,
                        "feature would empty an unlit protochunk section"
                    );
                    *count -= 1;
                } else if mushroom_write {
                    ensure!(*count < 4096, "feature section is already full");
                    if *count == 0 {
                        feature_light_statuses.push((position, i32::from(section_y), true));
                    }
                    *count += 1;
                    if new.name == "minecraft:brown_mushroom" {
                        let [x, y, z] = write.position;
                        feature_light_checks.push(BlockPosition { x, y, z });
                    }
                } else if dry_spike_write
                    || unlit_lichen_write
                    || unlit_cobweb_write
                    || unlit_gateway_write
                    || (unlit_spawner_write && old_air)
                {
                    ensure!(
                        *count > 0 && *count < 4096,
                        "feature writes a non-air block in an empty or full protochunk section"
                    );
                    *count += 1;
                } else {
                    ensure!(
                        *count > 0,
                        "feature writes air in an empty protochunk section"
                    );
                }
            }
            ensure!(
                sulfur_write
                    || solid_sulfur_write
                    || waterlogged_spike_write
                    || water_aquatic_write
                    || dry_spike_write
                    || mushroom_write
                    || lichen_face_write
                    || unlit_write
                    || matches!(
                        write.kind,
                        CapturedGenerationWriteKind::Feature(
                            super::CapturedFeatureWriteKind::DirectSection
                        )
                    ),
                "feature block updates need callback reconciliation at {:?}: {}{:?} -> {}{:?} (converted: {})",
                write.position,
                old.name,
                old.properties,
                new.name,
                new.properties,
                write.converted
            );
            ensure!(
                (if sulfur_write {
                    old_entity == (old.name == "minecraft:potent_sulfur")
                        && new_entity == (new.name == "minecraft:potent_sulfur")
                } else if unlit_spawner_write {
                    !old_entity && new_entity
                } else if unlit_gateway_write {
                    !old_entity && new_entity == (new.name == "minecraft:end_gateway")
                } else {
                    !old_entity && !new_entity
                }) && (old_air == new_air
                    || (unlit_cave_air_write && !old_air && new_air)
                    || ((dry_spike_write
                        || mushroom_write
                        || unlit_mushroom_write
                        || unlit_lichen_write
                        || unlit_cobweb_write
                        || unlit_spawner_write
                        || unlit_gateway_write)
                        && old_air
                        && !new_air))
                    && (!unlit_write
                        || !old_air
                        || (unlit_air_variant_write && new_air)
                        || ((unlit_lichen_write
                            || unlit_cobweb_write
                            || unlit_mushroom_write
                            || unlit_spawner_write
                            || unlit_gateway_write)
                            && !new_air))
                    && native_world::block_light::same_light_behavior(old, new)
                        == Some(if mushroom_write || unlit_mushroom_write {
                            new.name == "minecraft:red_mushroom"
                        } else {
                            !unlit_write
                                || unlit_air_variant_write
                                || (unlit_spawner_write && !old_air)
                        })
                    && native_world::poi::change(old, new).is_none(),
                "feature transition needs light, POI or block-entity reconciliation"
            );
            if write.converted {
                feature_writes.push(write);
            } else {
                changed_protochunks.insert(position);
            }
        }
        let entities = candidate
            .feature_block_entities
            .as_ref()
            .context("converted feature block entities are missing")?;
        ensure!(
            entities.chunks.keys().eq(self.converted.iter())
                && entities
                    .unknown
                    .values()
                    .chain(entities.pending_unknown.values())
                    .all(|bits| bits.iter().all(|word| *word == 0)),
            "converted feature block-entity effects are incomplete"
        );
        let ticks = candidate
            .feature_tick_context
            .as_ref()
            .context("converted feature tick context is missing")?;
        ensure!(
            ticks.fast_lava == self.source_ticks.fast_lava,
            "feature lava rule changed"
        );

        ensure!(
            light_only.is_disjoint(&self.converted)
                && light_only.iter().all(|pos| before.chunks.contains_key(pos)),
            "invalid light-only feature context"
        );
        let mut world = (**after).clone();
        for (&pos, old_chunk) in &before.chunks {
            let new_chunk = world.chunks.get(&pos).context("feature chunk is missing")?;
            if !self.converted.contains(&pos) && !light_only.contains(&pos) {
                let status = old_chunk
                    .status
                    .as_deref()
                    .and_then(super::schedule::GenerationStage::from_id);
                ensure!(
                    old_chunk.position == pos
                        && status.is_some_and(|status| {
                            status >= super::schedule::GenerationStage::Terrain
                                && status < super::schedule::GenerationStage::Full
                        }),
                    "feature chunk {pos:?} is not a known terrain-stage protochunk (position: {:?}, status: {:?})",
                    old_chunk.position,
                    old_chunk.status
                );
            }
            ensure!(
                old_chunk.position == new_chunk.position
                    && old_chunk.status == new_chunk.status
                    && old_chunk.sections.keys().eq(new_chunk.sections.keys())
                    && before.saved_chunk_source(pos) == after.saved_chunk_source(pos)
                    && before.saved_chunk_activation(pos) == after.saved_chunk_activation(pos),
                "feature chunk metadata changed"
            );
            let mut restore = Vec::new();
            for (&y, old_section) in &old_chunk.sections {
                let new_section = &new_chunk.sections[&y];
                ensure!(
                    old_section.biomes == new_section.biomes,
                    "feature biomes changed"
                );
                if old_section.block_light != new_section.block_light
                    || old_section.sky_light != new_section.sky_light
                {
                    restore.push(y);
                }
            }
            if old_chunk.block_light_correct != new_chunk.block_light_correct || !restore.is_empty()
            {
                let chunk = Arc::make_mut(
                    world
                        .chunks
                        .get_mut(&pos)
                        .context("feature chunk disappeared")?,
                );
                chunk.block_light_correct = old_chunk.block_light_correct;
                for y in restore {
                    let section = Arc::make_mut(
                        chunk
                            .sections
                            .get_mut(&y)
                            .context("feature section disappeared")?,
                    );
                    section.block_light = old_chunk.sections[&y].block_light.clone();
                    section.sky_light = old_chunk.sections[&y].sky_light.clone();
                }
            }
        }
        let mut next_terrain = terrain.clone();
        if !minecart_uuids.is_empty() {
            next_terrain.generated_entities = Arc::clone(&candidate.generated_entities);
        }
        if sulfur_sidecars {
            next_terrain.generated_monster_entities =
                Arc::clone(&candidate.generated_monster_entities);
            next_terrain.generated_pending_order = candidate.generated_pending_order.clone();
        }
        if spawner_sidecars {
            next_terrain.generated_monster_entities =
                Arc::clone(&candidate.generated_monster_entities);
            next_terrain.generated_entity_order = candidate.generated_entity_order.clone();
        }
        if gateway_sidecars {
            next_terrain.generated_monster_entities =
                Arc::clone(&candidate.generated_monster_entities);
            next_terrain.generated_entity_order = candidate.generated_entity_order.clone();
            next_terrain.generated_pending_order = candidate.generated_pending_order.clone();
        }
        for (pos, marks) in changed_marks {
            next_terrain.feature_postprocessing.insert(pos, marks);
        }
        if !changed_protochunks.is_empty() || !block_ticks.is_empty() || !fluid_ticks.is_empty() {
            let baseline = Arc::make_mut(&mut next_terrain.world);
            ensure!(
                baseline.adopt_registries_snapshot(&world.registries_snapshot()),
                "feature registry does not extend the terrain"
            );
            for &position in &changed_protochunks {
                ensure!(
                    !self.converted.contains(&position),
                    "feature protochunk was already converted"
                );
                let source_chunk = terrain
                    .world
                    .chunks
                    .get(&position)
                    .context("feature protochunk source is missing")?;
                let processed_chunk = before
                    .chunks
                    .get(&position)
                    .context("feature protochunk snapshot is missing")?;
                let proto_status = source_chunk
                    .status
                    .as_deref()
                    .and_then(super::schedule::GenerationStage::from_id);
                ensure!(
                    source_chunk.position == position
                        && processed_chunk.position == position
                        && proto_status.is_some_and(|status| {
                            status >= super::schedule::GenerationStage::Terrain
                                && status < super::schedule::GenerationStage::Full
                        }),
                    "feature chunk {position:?} is not a known terrain-stage protochunk (source position: {:?}, snapshot position: {:?}, source status: {:?})",
                    source_chunk.position,
                    processed_chunk.position,
                    source_chunk.status
                );
                ensure!(
                    (Arc::ptr_eq(source_chunk, processed_chunk)
                        || (source_chunk.status == processed_chunk.status
                            && source_chunk.block_light_correct
                                == processed_chunk.block_light_correct
                            && source_chunk
                                .sections
                                .keys()
                                .eq(processed_chunk.sections.keys())
                            && source_chunk.sections.iter().all(|(y, section)| {
                                let processed = &processed_chunk.sections[y];
                                Arc::ptr_eq(section, processed)
                                    || (section.biomes == processed.biomes
                                        && section.block_light == processed.block_light
                                        && section.sky_light == processed.sky_light)
                            })))
                        && terrain.world.missing_chunks.contains(&position)
                            == before.missing_chunks.contains(&position)
                        && terrain.world.saved_block_ticks.get(&position)
                            == before.saved_block_ticks.get(&position)
                        && terrain.world.saved_fluid_ticks.get(&position)
                            == before.saved_fluid_ticks.get(&position)
                        && terrain.world.saved_block_entities.get(&position)
                            == before.saved_block_entities.get(&position)
                        && terrain.world.live_block_entities.get(&position)
                            == before.live_block_entities.get(&position)
                        && terrain.world.saved_chunk_source(position)
                            == before.saved_chunk_source(position)
                        && terrain.world.saved_chunk_activation(position)
                            == before.saved_chunk_activation(position),
                    "feature protochunk sidecars differ from the terrain baseline"
                );
                baseline
                    .restore_chunk_view_from(&world, position)
                    .context("cannot restore feature protochunk into terrain")?;
            }
            for position in block_ticks {
                baseline
                    .saved_block_ticks
                    .insert(position, after.saved_block_ticks[&position].clone());
            }
            for position in fluid_ticks {
                baseline
                    .saved_fluid_ticks
                    .insert(position, after.saved_fluid_ticks[&position].clone());
            }
        }

        let mut result = stage.clone();
        result.source = Arc::clone(&next_terrain.world);
        result.world = Arc::new(world);
        if !self.feature_light_reads.is_empty() {
            let light = self
                .feature_light
                .as_ref()
                .context("feature light revision is missing")?;
            ensure!(
                result
                    .light
                    .as_ref()
                    .is_none_or(|current| light.contains_visible_snapshot(current)),
                "feature light revision differs from postprocessing"
            );
            result.light = Some(light.clone());
            result
                .light_reads
                .borrow_mut()
                .extend(self.feature_light_reads.iter().copied());
        }
        result.region.ticks = ticks.ticks.clone();
        result.block_entities = entities
            .chunks
            .iter()
            .map(|(&pos, value)| (pos, (**value).clone()))
            .collect();
        for (&pos, maps) in &mut result.heightmaps {
            let final_maps = candidate
                .final_heightmaps
                .get(&pos)
                .context("converted feature heightmaps are missing")?;
            ensure!(
                final_maps.primed == 0b1111,
                "converted feature heightmaps are incomplete"
            );
            maps.replace_first_available(&final_maps.values)?;
        }
        result.worldgen_surface = candidate
            .feature_world_surface_heights
            .iter()
            .filter(|(pos, _)| self.converted.contains(pos))
            .map(|(&pos, maps)| (pos, Arc::clone(maps)))
            .collect();
        result.worldgen_ocean = candidate
            .ore_ocean_floor_heights
            .iter()
            .filter(|(pos, _)| self.converted.contains(pos))
            .map(|(&pos, maps)| (pos, Arc::clone(maps)))
            .collect();
        for write in feature_writes {
            let [x, y, z] = write.position;
            let CapturedGenerationWriteKind::Feature(kind) = write.kind else {
                unreachable!("feature transitions were validated above");
            };
            result.feature_edit_kinds.insert(result.edits.len(), kind);
            result.edits.push(BlockPosition { x, y, z });
            result.edit_states.push((write.before, write.after));
        }
        result.light_checks.extend(feature_light_checks);
        result.light_section_statuses.extend(feature_light_statuses);
        result.read_chunks.borrow_mut().extend(
            before
                .chunks
                .keys()
                .filter(|pos| !light_only.contains(pos))
                .copied(),
        );

        next_terrain.completed_decoration = candidate.completed_decoration.clone();
        next_terrain
            .feature_world_surface_heights
            .retain(|pos, _| self.converted.contains(pos));
        next_terrain.feature_world_surface_heights.extend(
            candidate
                .feature_world_surface_heights
                .iter()
                .filter(|(pos, _)| !self.converted.contains(pos))
                .map(|(&pos, heights)| (pos, Arc::clone(heights))),
        );
        next_terrain
            .ore_ocean_floor_heights
            .retain(|pos, _| self.converted.contains(pos));
        next_terrain.ore_ocean_floor_heights.extend(
            candidate
                .ore_ocean_floor_heights
                .iter()
                .filter(|(pos, _)| !self.converted.contains(pos))
                .map(|(&pos, heights)| (pos, Arc::clone(heights))),
        );
        next_terrain
            .final_heightmaps
            .retain(|pos, _| self.converted.contains(pos));
        next_terrain.final_heightmaps.extend(
            candidate
                .final_heightmaps
                .iter()
                .filter(|(pos, _)| !self.converted.contains(pos))
                .map(|(&pos, heights)| (pos, Arc::clone(heights))),
        );
        let proof = GeneratedNoLightTaskFeatureProof {
            before: Arc::clone(&terrain.world),
            after: Arc::clone(&next_terrain.world),
            changed_protochunks,
            unlit_callbacks,
            minecart_uuids,
        };
        Ok((next_terrain, result, proof))
    }

    /// Validate block transitions against the captured and resulting worlds,
    /// then return them in execution order. The IDs resolve in `terrain()`.
    /// Ticks, POIs, lighting and block-entity effects are separate inputs.
    pub fn block_writes(&self) -> Result<Vec<super::CapturedFeatureBlockWrite>> {
        let writes = self
            .terrain
            .feature_write_journal
            .as_ref()
            .context("captured feature write history is missing")?
            .writes();
        let before = &self.processed;
        let after = &self.terrain.world;
        ensure!(
            self.converted
                .iter()
                .eq(self.terrain.converted_feature_chunks.iter()),
            "captured feature conversion membership changed"
        );
        let mut latest = BTreeMap::<[i32; 3], BlockStateId>::new();
        for write in &writes {
            let [x, y, z] = write.position;
            let chunk = ChunkPos {
                x: x.div_euclid(16),
                z: z.div_euclid(16),
            };
            ensure!(
                write.converted == self.converted.contains(&chunk)
                    && write.before != write.after
                    && after.state(write.before).is_some()
                    && after.state(write.after).is_some(),
                "invalid captured feature block transition"
            );
            let expected = latest
                .get(&write.position)
                .copied()
                .or_else(|| before.block_id(x, y, z))
                .context("captured feature source block is missing")?;
            ensure!(
                expected == write.before,
                "captured feature block history is discontinuous"
            );
            latest.insert(write.position, write.after);
        }
        for (&position, &state) in &latest {
            ensure!(
                after.block_id(position[0], position[1], position[2]) == Some(state),
                "captured feature block history result differs"
            );
        }
        validate_block_delta(before, after, &latest)?;
        Ok(writes)
    }

    /// Validate and combine all earlier postprocessing transitions with this
    /// feature input's transitions. The original pass and both snapshots are
    /// unchanged. Heightmaps, light, ticks, entities and POIs need separate
    /// reconciliation before this history can be published.
    pub fn ordered_block_writes(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
    ) -> Result<Vec<CapturedGenerationBlockWrite>> {
        ensure!(
            self.has_current_block_snapshot(terrain, stage),
            "postprocessing block snapshot is stale"
        );
        ensure!(
            stage.edits.len() == stage.edit_states.len()
                && stage
                    .feature_edit_kinds
                    .keys()
                    .all(|&index| index < stage.edits.len()),
            "postprocessing block history is incomplete"
        );
        let feature_writes = self.block_writes()?;
        let mut result = Vec::with_capacity(stage.edits.len().saturating_add(feature_writes.len()));
        let mut latest = BTreeMap::<[i32; 3], BlockStateId>::new();
        for (index, (position, &(before, after))) in
            stage.edits.iter().zip(&stage.edit_states).enumerate()
        {
            let coords = [position.x, position.y, position.z];
            ensure!(
                self.converted.contains(&position.chunk())
                    && before != after
                    && self.processed.state(before).is_some()
                    && self.processed.state(after).is_some(),
                "invalid postprocessing block transition"
            );
            let expected = latest
                .get(&coords)
                .copied()
                .or_else(|| self.source.block_id(coords[0], coords[1], coords[2]))
                .context("postprocessing source block is missing")?;
            ensure!(
                expected == before,
                "postprocessing block history is discontinuous"
            );
            latest.insert(coords, after);
            result.push(CapturedGenerationBlockWrite {
                position: coords,
                before,
                after,
                kind: stage
                    .feature_edit_kinds
                    .get(&index)
                    .copied()
                    .map(CapturedGenerationWriteKind::Feature)
                    .unwrap_or(CapturedGenerationWriteKind::Postprocessing),
                converted: true,
            });
        }
        for (&coords, &state) in &latest {
            ensure!(
                self.processed.block_id(coords[0], coords[1], coords[2]) == Some(state),
                "postprocessing block history result differs"
            );
        }
        validate_block_delta(&self.source, &self.processed, &latest)?;
        result.extend(
            feature_writes
                .into_iter()
                .map(|write| CapturedGenerationBlockWrite {
                    position: write.position,
                    before: write.before,
                    after: write.after,
                    kind: CapturedGenerationWriteKind::Feature(write.kind),
                    converted: write.converted,
                }),
        );
        Ok(result)
    }

    /// Execute feature placement on this detached candidate. Converted chunk
    /// block and heightmap writes use LevelChunk rules; callers must still
    /// reconcile block entities, light, ticks, POIs and live-world effects.
    pub fn decoration_region<'a>(
        &'a mut self,
        tags: &'a native_resources::ore_feature::OreBlockTags,
        motion: &'a native_resources::heightmap_tags::HeightmapTags,
        writable: BTreeSet<ChunkPos>,
    ) -> Result<super::DecorationRegion<'a>> {
        self.terrain.decoration_region(tags, motion, writable)
    }

    /// Run a complete prepared feature schedule on this private candidate.
    /// Callers must still reconcile converted chunk side effects before use.
    pub fn execute_prepared(
        &mut self,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
    ) -> Result<Vec<bool>> {
        prepared.execute(&mut self.terrain, structures_enabled)
    }

    /// Run the same private schedule against a fixed visible light revision.
    /// The caller must establish that no light drain occurs during the pass;
    /// reconciliation still has to reject changes that would invalidate it.
    pub fn execute_prepared_with_visible_light(
        &mut self,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        light: &VisibleLightSnapshot,
    ) -> Result<Vec<bool>> {
        self.execute_with_tracked_visible_light(light, |terrain, block, raw| {
            prepared.execute_with_lighting(terrain, structures_enabled, block, raw)
        })
    }

    /// Run structures and features on this private candidate while recording
    /// visible-light reads. The returned placement state is a private candidate;
    /// callers must reconcile every world and structure effect before use.
    pub fn execute_mixed_with_visible_light<R: super::MixedOceanRuinPlacement + Clone>(
        &mut self,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures: &[super::structure_batch::PlannedMixedStructureDecoration<'_>],
        placement: &R,
        light: &VisibleLightSnapshot,
    ) -> Result<(Vec<bool>, Vec<Vec<super::PreparedStructureStart>>, R)> {
        let mut candidate = placement.clone();
        let (features, starts) =
            self.execute_with_tracked_visible_light(light, |terrain, block, raw| {
                prepared.execute_mixed_with_lighting(terrain, structures, &mut candidate, block, raw)
            })?;
        Ok((features, starts, candidate))
    }

    fn execute_with_tracked_visible_light<T>(
        &mut self,
        light: &VisibleLightSnapshot,
        execute: impl FnOnce(
            &mut super::CarvedTerrainWorld,
            &dyn Fn([i32; 3]) -> Result<u8>,
            &dyn Fn(&World, [i32; 3]) -> Result<u8>,
        ) -> Result<T>,
    ) -> Result<T> {
        if let Some(checkpoint) = &self.source_light_checkpoint {
            ensure!(
                checkpoint.origin.is_some()
                    && checkpoint.drained_checks <= self.source_light_checks.len()
                    && checkpoint.drained_statuses <= self.source_light_section_statuses.len()
                    && light.contains_visible_snapshot(&checkpoint.visible),
                "postprocessing light drain needs separate reconciliation"
            );
        }
        ensure!(
            self.source_light
                .as_ref()
                .is_none_or(|source| light.contains_visible_snapshot(source))
                && self
                    .feature_light
                    .as_ref()
                    .is_none_or(|source| source == light),
            "feature light revision differs from earlier work"
        );
        let reads = RefCell::new(BTreeSet::new());
        let block = |position: [i32; 3]| {
            let chunk = ChunkPos {
                x: position[0].div_euclid(16),
                z: position[2].div_euclid(16),
            };
            ensure!(
                light.column(chunk).is_some(),
                "block-light column not captured"
            );
            let value = light
                .block_light(position)
                .context("block-light column not captured")?;
            reads.borrow_mut().insert(chunk);
            Ok(value)
        };
        let raw = |_: &World, position: [i32; 3]| {
            let chunk = ChunkPos {
                x: position[0].div_euclid(16),
                z: position[2].div_euclid(16),
            };
            ensure!(
                light.column(chunk).is_some(),
                "raw-brightness column not captured"
            );
            let value = light
                .raw_brightness(position, 0)
                .context("raw-brightness column not captured")?;
            reads.borrow_mut().insert(chunk);
            Ok(value)
        };
        let result = execute(&mut self.terrain, &block, &raw)?;
        let reads = reads.into_inner();
        if !reads.is_empty() {
            self.feature_light = Some(light.clone());
            self.feature_light_reads.extend(reads);
        }
        Ok(result)
    }

    /// Prime generation maps from the blocks visible at this checkpoint.
    /// A converted chunk has no generation maps until they are requested.
    pub fn prime_worldgen_heightmaps(
        &mut self,
        pos: ChunkPos,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<()> {
        self.terrain.ensure_worldgen_heightmaps(pos, tags)
    }

    /// Prime just one map when the other has not yet been read by a feature.
    pub fn prime_worldgen_heightmap(
        &mut self,
        pos: ChunkPos,
        kind: super::WorldgenHeightmapKind,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<()> {
        self.terrain.ensure_worldgen_heightmap(pos, kind, tags)
    }

    /// Check only the block snapshots and conversion membership. Heightmaps,
    /// ticks, light, and other live inputs still need separate validation.
    pub fn has_current_block_snapshot(
        &self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
    ) -> bool {
        !stage.failed
            && Arc::ptr_eq(&self.source, &terrain.world)
            && Arc::ptr_eq(&self.source, &stage.source)
            && Arc::ptr_eq(&self.processed, &stage.world)
            && self.converted.iter().eq(stage.region.tasks.keys())
    }

    /// Execute one prepared pass on this captured input after any required
    /// heightmap priming. The returned proof lets the caller validate earlier
    /// spawn and heightmap revisions against the new terrain. Scheduling,
    /// structure placement and the real light-event order remain the caller's
    /// responsibility. Converted mushroom writes may add pending light tasks
    /// to the returned postprocessing stage. The returned engine remains at
    /// its earlier revision; callers must explicitly drain the stage before
    /// reading the newer light. Failures leave both inputs untouched.
    pub fn execute_prepared_with_observed_light_and_proof(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        engine: &super::QueuedGenerationLightEngine,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        Vec<bool>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.execute_prepared_with_observed_light_using(
            terrain,
            stage,
            prepared,
            structures_enabled,
            engine,
            &mut |state| {
                if !registry.is_canonical_state(&state.name, &state.properties) {
                    return None;
                }
                Some((
                    super::generated_state_is_air(registry, state)?,
                    registry.has_block_entity(&state.name)?,
                ))
            },
        )
    }

    fn execute_prepared_with_observed_light_using(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        engine: &super::QueuedGenerationLightEngine,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        Vec<bool>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.execute_with_observed_light_using(
            terrain,
            stage,
            prepared,
            !structures_enabled,
            engine,
            classify,
            None,
            |input, visible| {
                input.execute_prepared_with_visible_light(prepared, structures_enabled, visible)
            },
        )
    }

    /// Reconcile a mixed structure pass with the observed light revision.
    /// The returned structure and placement state is still a private draft:
    /// callers must validate its sources, scheduling, spawn order, live state,
    /// and eventual save before applying it.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_mixed_with_observed_light_and_proof<R: super::MixedOceanRuinPlacement + Clone>(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures: &[super::structure_batch::PlannedMixedStructureDecoration<'_>],
        placement: &R,
        engine: &super::QueuedGenerationLightEngine,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        ObservedMixedFeatureEffects<R>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.execute_mixed_with_observed_light_using(
            terrain,
            stage,
            prepared,
            structures,
            placement,
            engine,
            &mut |state| {
                if !registry.is_canonical_state(&state.name, &state.properties) {
                    return None;
                }
                Some((
                    super::generated_state_is_air(registry, state)?,
                    registry.has_block_entity(&state.name)?,
                ))
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_mixed_with_observed_light_using<R: super::MixedOceanRuinPlacement + Clone>(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures: &[super::structure_batch::PlannedMixedStructureDecoration<'_>],
        placement: &R,
        engine: &super::QueuedGenerationLightEngine,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        ObservedMixedFeatureEffects<R>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.execute_mixed_with_observed_minecarts_using(
            terrain, stage, prepared, structures, placement, engine, classify, None,
        )
    }

    /// Reconcile a mixed pass including newly recorded mineshaft minecarts.
    /// `known_ids` must cover captured, generated, spawned, dropped, and live
    /// entity identities. Only the feature center may receive a new minecart.
    /// Structure sources, actual ordering, uncaptured identities and save
    /// safety remain the caller's responsibility.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_mixed_with_observed_light_and_minecarts<
        R: super::MixedOceanRuinPlacement + Clone,
    >(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures: &[super::structure_batch::PlannedMixedStructureDecoration<'_>],
        placement: &R,
        engine: &super::QueuedGenerationLightEngine,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        known_ids: &BTreeSet<[i32; 4]>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        ObservedMixedFeatureEffects<R>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        self.execute_mixed_with_observed_minecarts_using(
            terrain,
            stage,
            prepared,
            structures,
            placement,
            engine,
            &mut |state| {
                if !registry.is_canonical_state(&state.name, &state.properties) {
                    return None;
                }
                Some((
                    super::generated_state_is_air(registry, state)?,
                    registry.has_block_entity(&state.name)?,
                ))
            },
            Some(known_ids),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_mixed_with_observed_minecarts_using<R: super::MixedOceanRuinPlacement + Clone>(
        self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures: &[super::structure_batch::PlannedMixedStructureDecoration<'_>],
        placement: &R,
        engine: &super::QueuedGenerationLightEngine,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
        known_ids: Option<&BTreeSet<[i32; 4]>>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        ObservedMixedFeatureEffects<R>,
        GeneratedNoLightTaskFeatureProof,
    )> {
        // Structure reads need a separate audit before FULL chunks can be
        // hidden from this private generation view.
        let allowed = known_ids.map(|_| BTreeSet::from([prepared.center_chunk()]));
        let minecarts = known_ids
            .zip(allowed.as_ref())
            .map(|(known_ids, allowed)| FeatureMinecartChecks { allowed, known_ids });
        self.execute_with_observed_light_using(
            terrain,
            stage,
            prepared,
            false,
            engine,
            classify,
            minecarts,
            |input, visible| {
                let (placements, starts, placement) = input.execute_mixed_with_visible_light(
                    prepared, structures, placement, visible,
                )?;
                Ok(ObservedMixedFeatureEffects {
                    placements,
                    starts,
                    placement,
                })
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_with_observed_light_using<T>(
        mut self,
        terrain: &super::CarvedTerrainWorld,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        isolate_full: bool,
        engine: &super::QueuedGenerationLightEngine,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
        minecarts: Option<FeatureMinecartChecks<'_>>,
        execute: impl FnOnce(&mut Self, &VisibleLightSnapshot) -> Result<T>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        T,
        GeneratedNoLightTaskFeatureProof,
    )> {
        ensure!(
            self.has_current_block_snapshot(terrain, stage)
                && Arc::ptr_eq(&self.terrain.world, &stage.world)
                && self.terrain.completed_decoration == self.source_terrain.completed_decoration
                && self.feature_light.is_none()
                && self.feature_light_reads.is_empty()
                && self
                    .terrain
                    .feature_write_journal
                    .as_ref()
                    .is_some_and(|journal| journal.len == 0),
            "feature input is stale or already executed"
        );
        engine.verify_terrain(terrain)?;
        let visible = stage.observed_feature_light(engine)?;
        ensure!(
            stage
                .light
                .as_ref()
                .is_none_or(|light| visible.contains_visible_snapshot(light)),
            "postprocessing and feature light revisions differ"
        );
        let mut light_only = BTreeSet::new();
        if let Some(context) = &engine.feature_context {
            let center = prepared.center_chunk();
            for &pos in &context.auxiliary {
                ensure!(
                    (pos.x.abs_diff(center.x) > 1 || pos.z.abs_diff(center.z) > 1)
                        && !stage.region.tasks.contains_key(&pos)
                        && !context.generation_world.chunks.contains_key(&pos)
                        && stage.world.chunks.contains_key(&pos)
                        && !self.terrain.final_heightmaps.contains_key(&pos)
                        && !self
                            .terrain
                            .feature_world_surface_heights
                            .contains_key(&pos)
                        && !self.terrain.ore_ocean_floor_heights.contains_key(&pos),
                    "feature needs an auxiliary saved-light chunk"
                );
                Arc::make_mut(&mut self.terrain.world)
                    .restore_chunk_view_from(&context.generation_world, pos)
                    .context("cannot isolate auxiliary saved-light chunk")?;
                light_only.insert(pos);
            }
        }
        // FULL chunks can be present in the generation snapshot as well as
        // the saved-light context. A feature may read them even beyond its
        // write radius, so remove only distant, otherwise unreferenced chunks
        // from this private view. A successful pass must not read their blocks,
        // heightmaps or light, and must leave their absent views intact.
        let center = prepared.center_chunk();
        let mut isolated_full: BTreeSet<_> = stage
            .world
            .chunks
            .iter()
            .filter_map(|(&pos, chunk)| {
                (isolate_full
                    && chunk.position == pos
                    && chunk.status.as_deref() == Some("minecraft:full")
                    // This also avoids the light-invalidation halo around a
                    // writable chunk; distance alone does not prove no read.
                    && (pos.x.abs_diff(center.x) > 2 || pos.z.abs_diff(center.z) > 2)
                    && !light_only.contains(&pos)
                    && !stage.world.missing_chunks.contains(&pos)
                    && !stage.region.tasks.contains_key(&pos)
                    && stage.region.ticks.chunk(pos).is_none()
                    && !stage.heightmaps.contains_key(&pos)
                    && !stage.worldgen_surface.contains_key(&pos)
                    && !stage.worldgen_ocean.contains_key(&pos)
                    && !stage.block_entities.contains_key(&pos)
                    && !stage.entity_candidates.contains_key(&pos)
                    && (Arc::ptr_eq(&terrain.world, &stage.world)
                        || same_isolated_full_source(&terrain.world, &stage.world, pos))
                    && !self.terrain.feature_postprocessing.contains_key(&pos))
                .then_some(pos)
            })
            .collect();
        if !isolated_full.is_empty() {
            let mut generated_sidecars = BTreeSet::new();
            generated_sidecars.extend(
                self.terrain
                    .generated_bee_nests
                    .keys()
                    .chain(self.terrain.generated_monster_entities.keys())
                    .map(|p| ChunkPos {
                        x: p[0].div_euclid(16),
                        z: p[2].div_euclid(16),
                    }),
            );
            generated_sidecars.extend(self.terrain.generated_entity_order.keys().copied());
            generated_sidecars.extend(self.terrain.generated_pending_order.keys().copied());
            generated_sidecars.extend(self.terrain.generated_entities.keys().copied());
            generated_sidecars.extend(self.terrain.generated_poi_changes.keys().copied());
            isolated_full.retain(|pos| !generated_sidecars.contains(pos));
        }
        let mut isolated_heightmaps = BTreeMap::new();
        for &pos in &isolated_full {
            isolated_heightmaps.insert(
                pos,
                (
                    self.terrain.final_heightmaps.remove(&pos),
                    self.terrain.feature_world_surface_heights.remove(&pos),
                    self.terrain.ore_ocean_floor_heights.remove(&pos),
                ),
            );
        }
        if !isolated_full.is_empty() {
            let world = Arc::make_mut(&mut self.terrain.world);
            for &pos in &isolated_full {
                world.chunks.remove(&pos);
                world.saved_block_ticks.remove(&pos);
                world.saved_fluid_ticks.remove(&pos);
                world.saved_block_entities.remove(&pos);
                world.live_block_entities.remove(&pos);
                world.forget_saved_chunk_source(pos);
                light_only.insert(pos);
            }
        }
        let effects = execute(&mut self, visible)?;
        ensure!(
            self.feature_light_reads.is_disjoint(&light_only),
            "feature queried an isolated saved-light chunk"
        );
        for &pos in &light_only {
            let unchanged = match &engine.feature_context {
                Some(context) if context.auxiliary.contains(&pos) => {
                    super::ore::unchanged_auxiliary_generation_view(
                        &self.terrain.world,
                        &context.generation_world,
                        pos,
                    )
                }
                _ => {
                    isolated_full.contains(&pos)
                        && unchanged_isolated_full_view(&self.terrain.world, &stage.world, pos)
                }
            };
            ensure!(
                unchanged
                    && !self.terrain.final_heightmaps.contains_key(&pos)
                    && !self.terrain.feature_world_surface_heights.contains_key(&pos)
                    && !self.terrain.ore_ocean_floor_heights.contains_key(&pos),
                "feature modified an isolated chunk view"
            );
            Arc::make_mut(&mut self.terrain.world)
                .restore_chunk_view_from(&stage.world, pos)
                .context("cannot restore isolated saved-light chunk")?;
            if isolated_full.contains(&pos) {
                let (final_maps, surface, ocean) = isolated_heightmaps
                    .remove(&pos)
                    .context("isolated FULL chunk heightmaps are missing")?;
                if let Some(maps) = final_maps {
                    self.terrain.final_heightmaps.insert(pos, maps);
                }
                if let Some(heights) = surface {
                    self.terrain.feature_world_surface_heights.insert(pos, heights);
                }
                if let Some(heights) = ocean {
                    self.terrain.ore_ocean_floor_heights.insert(pos, heights);
                }
            }
        }
        let empty_arrivals = BTreeSet::new();
        let arrivals = engine
            .feature_context
            .as_ref()
            .map_or(&empty_arrivals, |context| &context.unlit_arrivals);
        let (next_terrain, mut next_stage, proof) = self
            .reconcile_features_without_light_tasks_with_minecarts(
                terrain,
                stage,
                &light_only,
                arrivals,
                classify,
                true,
                minecarts,
            )?;
        // Retain the original generation dependencies, including any biome
        // inputs supplied separately from the hidden block view.
        next_stage
            .read_chunks
            .borrow_mut()
            .extend(isolated_full.iter().copied());
        // This also validates retained and queued saved-light history before
        // cloning or returning any updated engine state.
        let rebound =
            engine.rebase_after_features_without_light_tasks(&proof, terrain, &next_terrain)?;
        if stage.light_checkpoint.is_none()
            && (!next_stage.light_section_statuses.is_empty()
                || !next_stage.light_checks.is_empty())
        {
            // The feature observed the old visible revision while section
            // callbacks were still pending. Bind that exact engine history
            // before a later caller is allowed to drain those callbacks.
            let queued = Arc::new(rebound.tracker().clone());
            let origin = PostprocessingLightOrigin {
                registered: rebound.registered.keys().copied().collect(),
                sections: queued.data_sections().clone(),
                active: queued.active_chunks().clone(),
                sky_sources: rebound.sky_sources().clone(),
                queued: Some(Arc::clone(&queued)),
            };
            next_stage.light_checkpoint = Some(PostprocessingLightCheckpoint {
                world: Arc::clone(&next_terrain.world),
                visible: queued.snapshot().clone(),
                sky_sources: rebound.sky_sources().clone(),
                drained_checks: 0,
                drained_statuses: 0,
                origin: Some(Arc::new(origin)),
                queued: Some(queued),
            });
        }
        Ok((next_terrain, next_stage, rebound, effects, proof))
    }
}

fn same_isolated_full_source(source: &World, processed: &World, pos: ChunkPos) -> bool {
    let Some(source_chunk) = source.chunks.get(&pos) else {
        return false;
    };
    let Some(processed_chunk) = processed.chunks.get(&pos) else {
        return false;
    };
    let source_edits = source.block_edits_snapshot();
    let processed_edits = processed.block_edits_snapshot();
    Arc::ptr_eq(source_chunk, processed_chunk)
        && source.missing_chunks.contains(&pos) == processed.missing_chunks.contains(&pos)
        && source.saved_block_ticks.get(&pos) == processed.saved_block_ticks.get(&pos)
        && source.saved_fluid_ticks.get(&pos) == processed.saved_fluid_ticks.get(&pos)
        && source.saved_block_entities.get(&pos) == processed.saved_block_entities.get(&pos)
        && source.live_block_entities.get(&pos) == processed.live_block_entities.get(&pos)
        && source.saved_chunk_source(pos) == processed.saved_chunk_source(pos)
        && source.saved_chunk_activation(pos) == processed.saved_chunk_activation(pos)
        && (Arc::ptr_eq(&source_edits, &processed_edits)
            || source
                .block_edits_in_chunk(pos)
                .eq(processed.block_edits_in_chunk(pos)))
}

fn unchanged_isolated_full_view(world: &World, source: &World, pos: ChunkPos) -> bool {
    let edits = world.block_edits_snapshot();
    let source_edits = source.block_edits_snapshot();
    !world.chunks.contains_key(&pos)
        && world.missing_chunks.contains(&pos) == source.missing_chunks.contains(&pos)
        && !world.saved_block_ticks.contains_key(&pos)
        && !world.saved_fluid_ticks.contains_key(&pos)
        && !world.saved_block_entities.contains_key(&pos)
        && !world.live_block_entities.contains_key(&pos)
        && world.saved_chunk_source(pos).is_none()
        && world.saved_chunk_activation(pos).is_none()
        && (Arc::ptr_eq(&edits, &source_edits)
            || world.block_edits_in_chunk(pos).eq(source.block_edits_in_chunk(pos)))
}

impl super::CarvedTerrainWorld {
    /// Run a complete prepared feature schedule on a detached postprocessing
    /// snapshot and reconcile the supported light-invariant effects.
    /// The original terrain and pass are unchanged if placement or any
    /// reconciliation check fails.
    pub fn execute_postprocessing_features_light_invariant(
        &self,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        Vec<bool>,
    )> {
        let (terrain, stage, placements, _) = self
            .execute_postprocessing_features_light_invariant_with_proof(
                stage,
                prepared,
                structures_enabled,
                registry,
            )?;
        Ok((terrain, stage, placements))
    }

    /// Execute and reconcile while retaining the terrain-transition proof.
    /// The caller still validates scheduling, live inputs and light provenance.
    pub fn execute_postprocessing_features_light_invariant_with_proof(
        &self,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        Vec<bool>,
        GeneratedLightInvariantFeatureProof,
    )> {
        let mut input = self.captured_postprocessing_feature_input(stage)?;
        let placements = input.execute_prepared(prepared, structures_enabled)?;
        let (terrain, stage, proof) =
            input.reconcile_light_invariant_features_with_proof(self, stage, registry)?;
        Ok((terrain, stage, placements, proof))
    }

    /// Execute a private feature pass against an observed, unchanged visible
    /// light revision and rebind the engine only after every effect has passed
    /// reconciliation. The caller must establish the actual task/drain order,
    /// validate live inputs and retain prior spawn and scheduling evidence.
    /// Structure-enabled passes still require a separate structure plan.
    pub fn execute_postprocessing_features_with_observed_light(
        &self,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        engine: &super::QueuedGenerationLightEngine,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        Vec<bool>,
    )> {
        let (terrain, stage, engine, placements, _) = self
            .captured_postprocessing_feature_input(stage)?
            .execute_prepared_with_observed_light_and_proof(
                self,
                stage,
                prepared,
                structures_enabled,
                engine,
                registry,
            )?;
        Ok((terrain, stage, engine, placements))
    }

    #[cfg(test)]
    fn execute_postprocessing_features_with_observed_light_using(
        &self,
        stage: &GeneratedPostprocessing,
        prepared: &super::PreparedDecoration<'_, '_>,
        structures_enabled: bool,
        engine: &super::QueuedGenerationLightEngine,
        classify: &mut impl FnMut(&BlockState) -> Option<(bool, bool)>,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        super::QueuedGenerationLightEngine,
        Vec<bool>,
    )> {
        let (terrain, stage, rebound, placements, _) = self
            .captured_postprocessing_feature_input(stage)?
            .execute_prepared_with_observed_light_using(
                self,
                stage,
                prepared,
                structures_enabled,
                engine,
                classify,
            )?;
        Ok((terrain, stage, rebound, placements))
    }

    /// Capture the blocks and heightmaps a later feature would observe after
    /// these conversions. Java copies the four FULL maps, including stale
    /// values, but discards the two world-generation maps on conversion.
    /// Unconverted chunks retain their existing maps and shared block data.
    /// This does not authorize executing or merging feature effects.
    pub fn captured_postprocessing_feature_input(
        &self,
        stage: &GeneratedPostprocessing,
    ) -> Result<CapturedPostprocessingFeatureInput> {
        ensure!(!stage.failed, "postprocessing attempt failed");
        ensure!(
            stage.batch_revision.is_none(),
            "postprocessing belongs to a fresh batch"
        );
        ensure!(
            Arc::ptr_eq(&self.world, &stage.source),
            "postprocessing terrain revision differs"
        );
        ensure!(
            stage.min_y == self.min_y && self.min_y.checked_add(self.height) == Some(stage.max_y),
            "postprocessing terrain bounds differ"
        );
        ensure!(
            stage.region.tasks.keys().eq(stage.heightmaps.keys()),
            "converted chunk heightmap coverage differs"
        );
        ensure!(
            stage.region.tasks.keys().eq(stage.block_entities.keys()),
            "converted block entity coverage differs"
        );
        for entities in stage.block_entities.values() {
            entities.validate_pending_records()?;
        }
        ensure!(
            stage
                .region
                .tasks
                .keys()
                .all(|pos| stage.region.ticks.chunk(*pos).is_some()),
            "converted chunk tick containers are missing"
        );

        let mut terrain = self.clone();
        terrain.world = Arc::clone(&stage.world);
        terrain.converted_feature_chunks = Arc::new(stage.region.tasks.keys().copied().collect());
        terrain.feature_write_journal = Some(super::FeatureWriteJournal::default());
        let source_ticks = Arc::new(super::FeatureTickContext {
            ticks: stage.region.ticks.clone(),
            fast_lava: stage.lava_rules.map(|rules| rules.fast_lava),
        });
        terrain.feature_tick_context = Some(Arc::clone(&source_ticks));
        let source_entities = Arc::new(super::FeatureBlockEntities {
            chunks: stage
                .block_entities
                .iter()
                .map(|(&pos, entities)| (pos, Arc::new(entities.clone())))
                .collect(),
            unknown: BTreeMap::new(),
            pending_unknown: BTreeMap::new(),
        });
        terrain.feature_block_entities = Some(Arc::clone(&source_entities));
        for (&pos, maps) in &stage.heightmaps {
            ensure!(
                terrain.world.chunks.contains_key(&pos),
                "converted chunk is missing from postprocessing terrain"
            );
            ensure!(
                maps.bounds()
                    == (native_persistence::heightmap::HeightBounds {
                        min_y: stage.min_y,
                        max_y: stage.max_y,
                    }),
                "converted chunk heightmap bounds differ"
            );
            let mut values = Box::new([[self.min_y; 256]; 4]);
            for index in 0..256 {
                let heights =
                    maps.first_available_heights((index % 16) as i32, (index / 16) as i32);
                for kind in 0..4 {
                    values[kind][index] = heights[kind];
                }
            }
            terrain.final_heightmaps.insert(
                pos,
                Arc::new(super::ore::FinalHeightmaps {
                    values,
                    primed: 0b1111,
                }),
            );
            terrain.feature_world_surface_heights.remove(&pos);
            terrain.ore_ocean_floor_heights.remove(&pos);
            if let Some(heights) = stage.worldgen_surface.get(&pos) {
                terrain
                    .feature_world_surface_heights
                    .insert(pos, Arc::clone(heights));
            }
            if let Some(heights) = stage.worldgen_ocean.get(&pos) {
                terrain
                    .ore_ocean_floor_heights
                    .insert(pos, Arc::clone(heights));
            }
        }
        Ok(CapturedPostprocessingFeatureInput {
            terrain,
            source: Arc::clone(&self.world),
            processed: Arc::clone(&stage.world),
            converted: stage.region.tasks.keys().copied().collect(),
            source_ticks,
            source_entities,
            feature_light: None,
            feature_light_reads: BTreeSet::new(),
            source_terrain: self.clone(),
            source_tasks: stage.region.tasks.clone(),
            source_required: stage.required.clone(),
            source_completed: stage.completed.clone(),
            source_active: stage.active,
            source_heightmaps: stage.heightmaps.clone(),
            source_worldgen_surface: stage.worldgen_surface.clone(),
            source_worldgen_ocean: stage.worldgen_ocean.clone(),
            source_light: stage.light.clone(),
            source_light_checkpoint: stage.light_checkpoint.clone(),
            source_edits: stage.edits.clone(),
            source_edit_states: stage.edit_states.clone(),
            source_feature_edit_kinds: stage.feature_edit_kinds.clone(),
            source_light_checks: stage.light_checks.clone(),
            source_light_section_statuses: stage.light_section_statuses.clone(),
            source_entity_candidates: stage.entity_candidates.clone(),
            source_block_entity_edits: stage.block_entity_edits.clone(),
            source_lava_rules: stage.lava_rules,
            source_water_conversion: stage.water_source_conversion,
            source_bonus_chest_attempted: stage.bonus_chest_attempted,
        })
    }

    /// Start an isolated expansion using the paused pass's registry order.
    /// The caller must separately validate generation inputs and lighting.
    pub fn begin_captured_postprocessing_append<'a>(
        &'a self,
        stage: &'a GeneratedPostprocessing,
    ) -> Result<CapturedTerrainAppend<'a>> {
        ensure!(!stage.failed, "postprocessing attempt failed");
        ensure!(
            stage.batch_revision.is_none(),
            "postprocessing belongs to a fresh batch"
        );
        ensure!(
            Arc::ptr_eq(&self.world, &stage.source),
            "postprocessing terrain revision differs"
        );
        ensure!(
            stage.min_y == self.min_y && self.min_y.checked_add(self.height) == Some(stage.max_y),
            "postprocessing terrain bounds differ"
        );
        let mut terrain = self.clone();
        ensure!(
            Arc::make_mut(&mut terrain.world)
                .adopt_registries_snapshot(&stage.world.registries_snapshot()),
            "postprocessing registry does not extend the terrain"
        );
        Ok(CapturedTerrainAppend {
            before: self,
            stage,
            terrain,
            added: BTreeSet::new(),
        })
    }
}

impl CapturedTerrainAppend<'_> {
    fn check_new_chunk(&self, position: ChunkPos) -> Result<()> {
        ensure!(
            !self.terrain.world.chunks.contains_key(&position)
                && !self.stage.world.chunks.contains_key(&position)
                && !self.stage.read_chunks.borrow().contains(&position)
                && !self.stage.light_reads.borrow().contains(&position)
                && !self.stage.region.tasks.contains_key(&position)
                && self.stage.region.ticks.chunk(position).is_none()
                && !self.stage.heightmaps.contains_key(&position)
                && !self.stage.worldgen_surface.contains_key(&position)
                && !self.stage.worldgen_ocean.contains_key(&position)
                && !self.stage.block_entities.contains_key(&position)
                && !self.stage.entity_candidates.contains_key(&position),
            "new terrain chunk was already present or observed"
        );
        Ok(())
    }

    /// Import one generated or resumed protochunk, retaining its ordered marks.
    pub fn insert(&mut self, terrain: &super::MaterializedTerrain) -> Result<()> {
        let position = terrain.position;
        self.check_new_chunk(position)?;
        self.terrain.insert(terrain)?;
        self.added.insert(position);
        Ok(())
    }

    /// Import captured saved terrain. The caller supplies its verified live
    /// overlay and saved generation maps rather than inferring them here.
    pub fn insert_saved_chunk(
        &mut self,
        source: &World,
        position: ChunkPos,
        heightmaps: &native_persistence::heightmap::SavedGenerationHeightmaps,
        marks: Option<&native_core::postprocessing::PostProcessing>,
    ) -> Result<()> {
        self.check_new_chunk(position)?;
        self.terrain
            .insert_saved_chunk(source, position, heightmaps, marks)?;
        self.added.insert(position);
        Ok(())
    }

    /// Finish into detached snapshots. Existing tick queues, edits, and
    /// historical light and destruction snapshots remain unchanged.
    pub fn finish(
        self,
    ) -> Result<(
        super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        GeneratedTerrainAppendProof,
    )> {
        ensure!(!self.added.is_empty(), "no terrain chunks were added");
        let mut stage = self.stage.clone();
        if Arc::ptr_eq(&stage.world, &self.before.world) {
            stage.world = Arc::clone(&self.terrain.world);
        } else {
            let world = Arc::make_mut(&mut stage.world);
            ensure!(
                world.adopt_registries_snapshot(&self.terrain.world.registries_snapshot()),
                "expanded terrain registry differs from postprocessing"
            );
            for &position in &self.added {
                world
                    .restore_chunk_view_from(&self.terrain.world, position)
                    .context("cannot restore added chunk in postprocessing")?;
            }
        }
        stage.source = Arc::clone(&self.terrain.world);
        let proof = GeneratedTerrainAppendProof {
            before: Arc::clone(&self.before.world),
            after: Arc::clone(&self.terrain.world),
        };
        Ok((self.terrain, stage, proof))
    }
}

/// A bonus attempt either completed or needs another converted chunk. A
/// missing chunk leaves both the postprocessing stage and RNG untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialBonusChestAttempt {
    Complete(Option<[i32; 3]>),
    NeedsChunk(ChunkPos),
}

/// Result of an isolated bounded postprocessing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostprocessingAttempt {
    Progress { complete: bool },
    NeedsChunk(ChunkPos),
}

/// Fixed settings for one isolated postprocessing pass. The caller must sample
/// the active environment and game rule from the same world snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeneratedLavaRules {
    pub fast_lava: bool,
    pub source_conversion: bool,
}

#[derive(Debug)]
struct MissingPostprocessingChunk(ChunkPos);

impl std::fmt::Display for MissingPostprocessingChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "postprocessing neighbor is not converted: {}, {}",
            self.0.x, self.0.z
        )
    }
}

impl std::error::Error for MissingPostprocessingChunk {}

/// Completed callbacks for supported blocks only. Other conversion, lighting,
/// entity and world-save requirements must still be validated.
pub struct PostprocessedGeneratedRegion {
    pub(super) identity: Arc<()>,
    pub world: Arc<World>,
    pub(super) ticks: RegionTicks,
    pub chunks: BTreeSet<ChunkPos>,
    pub(super) deferred_tasks: BTreeMap<ChunkPos, super::postprocessing::PostprocessingTask>,
    /// Ordered block changes from postprocessing and reconciled features.
    pub edits: Vec<BlockPosition>,
    pub(super) read_chunks: BTreeSet<ChunkPos>,
    pub(super) sealed_read_chunks: BTreeSet<ChunkPos>,
    pub(super) light_reads: BTreeSet<ChunkPos>,
    pub(super) sealed_light_reads: BTreeSet<ChunkPos>,
    // Retain only the visible columns that affected completed callbacks or
    // feature placement. Layer arrays remain shared with the source snapshot.
    pub(super) observed_light: Option<VisibleLightSnapshot>,
    /// These light checks must be processed before publishing the result.
    pub light_checks: Vec<BlockPosition>,
    pub(super) light_section_statuses: Vec<(ChunkPos, i32, bool)>,
    /// Updated FULL maps; other chunk and world validation remains necessary.
    pub(super) heightmaps: BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps>,
    worldgen_surface: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    worldgen_ocean: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    pub(super) source: Arc<World>,
    pub(super) sealed_world: Arc<World>,
    pub(super) sealed_edits: Vec<BlockPosition>,
    pub(super) edit_states: Vec<(BlockStateId, BlockStateId)>,
    feature_edit_kinds: BTreeMap<usize, super::CapturedFeatureWriteKind>,
    pub(super) sealed_checks: Vec<BlockPosition>,
    pub(super) sealed_chunks: BTreeSet<ChunkPos>,
    pub(super) batch_revision: Option<u64>,
    pub(super) min_y: i32,
    pub(super) max_y: i32,
    pub(super) light_checkpoint: Option<PostprocessingLightCheckpoint>,
    pub(super) mushroom_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) aquatic_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) leaf_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) snow_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) vegetation_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) fence_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) wall_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) speleothem_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    pub(super) bubble_tags: Option<Arc<native_resources::fluid_tags::BubbleColumnTags>>,
    pub(super) washed_blocks: Option<Arc<BTreeSet<String>>>,
    pub(super) lava_fluids: Option<Arc<BTreeSet<String>>>,
    pub(super) water_fluids: Option<Arc<BTreeSet<String>>>,
    pub(super) heightmap_tags: Option<Arc<native_resources::heightmap_tags::HeightmapTags>>,
    water_source_conversion: Option<bool>,
    lava_rules: Option<GeneratedLavaRules>,
    lava_fizz: Vec<BlockPosition>,
    block_drops: Option<super::postprocessing_drops::GeneratedBlockDrops>,
    block_entities: BTreeMap<ChunkPos, ConvertedBlockEntities>,
    entity_candidates: BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    block_entity_edits: BTreeMap<BlockPosition, (BlockState, BlockState)>,
    bonus_chest_attempted: bool,
}

/// A generated-only queue rebased on a worker and bound to its source pass.
/// Live queues and all other effects must still be reconciled separately.
pub struct PreparedPostprocessedTickRebase {
    source: Arc<()>,
    ticks: RegionTicks,
}

impl PreparedPostprocessedTickRebase {
    pub fn ticks(&self) -> &RegionTicks {
        &self.ticks
    }
}

/// A checked, uncommitted tick replacement. Dropping or cancelling the guard
/// leaves the completed pass untouched.
pub struct PostprocessedTickRebase<'a> {
    region: &'a mut PostprocessedGeneratedRegion,
    prepared: PreparedPostprocessedTickRebase,
}

impl PostprocessedTickRebase<'_> {
    pub fn cancel(self) -> PreparedPostprocessedTickRebase {
        self.prepared
    }

    /// Return the old queues so a caller can dispose of them off the event loop.
    pub fn commit(self) -> RegionTicks {
        let previous = std::mem::replace(&mut self.region.ticks, self.prepared.ticks);
        // Derived checkpoints made before the replacement must not be reused.
        self.region.identity = Arc::new(());
        previous
    }
}

#[derive(Eq, PartialEq)]
pub(super) struct PostprocessingLightOrigin {
    registered: BTreeSet<ChunkPos>,
    sections: BTreeSet<(ChunkPos, i32)>,
    active: BTreeSet<ChunkPos>,
    sky_sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    queued: Option<Arc<native_world::generation_light::QueuedSectionLightTracker>>,
}

impl PostprocessingLightOrigin {
    fn validate(
        &self,
        context: super::PostprocessingSectionLightContext<'_>,
        active: &BTreeSet<ChunkPos>,
        initial_sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    ) -> Result<()> {
        let same_sources = self.sky_sources.len() == initial_sources.len()
            && self.sky_sources.iter().zip(initial_sources).all(
                |((a_pos, a), (b_pos, b))| {
                    a_pos == b_pos && (Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref())
                },
            );
        let same_queue = match (&self.queued, context.queued) {
            (Some(a), Some(b)) => a.as_ref() == b,
            (None, None) => true,
            _ => false,
        };
        ensure!(
            self.registered.iter().copied().eq(context.registered.keys().copied())
                && &self.sections == context.data_sections
                && &self.active == active
                && same_sources
                && same_queue,
            "postprocessing light history changed"
        );
        Ok(())
    }

    fn update_sections(
        &self,
        sections: &mut BTreeSet<(ChunkPos, i32)>,
        updates: &[(ChunkPos, i32, bool)],
    ) -> Result<()> {
        for &(chunk, y, nonempty) in updates {
            ensure!(
                self.registered.contains(&chunk),
                "light section chunk is not registered"
            );
            let changed = if nonempty {
                sections.insert((chunk, y))
            } else {
                sections.remove(&(chunk, y))
            };
            ensure!(changed, "light section status history differs");
        }
        Ok(())
    }
}

/// An observed light revision and the world revision it covered. Checks and
/// section callbacks before the saved offsets have already been applied.
#[derive(Clone)]
pub(super) struct PostprocessingLightCheckpoint {
    pub(super) world: Arc<World>,
    pub(super) visible: VisibleLightSnapshot,
    pub(super) sky_sources: BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    pub(super) drained_checks: usize,
    pub(super) drained_statuses: usize,
    pub(super) origin: Option<Arc<PostprocessingLightOrigin>>,
    pub(super) queued: Option<Arc<native_world::generation_light::QueuedSectionLightTracker>>,
}

impl PostprocessingLightCheckpoint {
    fn is_undrained_observed_baseline(&self, source: &Arc<World>) -> bool {
        let (Some(origin), Some(queued)) = (&self.origin, &self.queued) else {
            return false;
        };
        self.drained_checks == 0
            && self.drained_statuses == 0
            && Arc::ptr_eq(&self.world, source)
            && origin.queued.as_ref().is_some_and(|initial| Arc::ptr_eq(initial, queued))
            && queued.data_sections() == &origin.sections
            && queued.active_chunks() == &origin.active
            && queued.snapshot() == &self.visible
            && same_shared_map(&self.sky_sources, &origin.sky_sources)
    }
}

impl PostprocessedGeneratedRegion {
    pub(super) fn validate_observed_light(&self, light: &VisibleLightSnapshot) -> Result<()> {
        match &self.observed_light {
            Some(observed) => ensure!(
                light.contains_visible_snapshot(observed),
                "previously observed postprocessing light changed"
            ),
            None => ensure!(
                self.light_reads.is_empty(),
                "postprocessing light observations are missing"
            ),
        }
        Ok(())
    }

    /// Prepare a scheduling-clock change without changing the completed pass.
    /// Run on a worker; this can replay every recorded scheduling operation.
    pub fn prepare_tick_rebase(
        &self,
        game_time: i64,
        next_sub_tick: i64,
    ) -> Result<PreparedPostprocessedTickRebase> {
        Ok(PreparedPostprocessedTickRebase {
            source: Arc::clone(&self.identity),
            ticks: self.ticks.rebase_generated(game_time, next_sub_tick)?,
        })
    }

    /// Stage a replacement only for the same completed pass. The returned
    /// guard commits infallibly after the caller's other updates succeed.
    pub fn begin_tick_rebase(
        &mut self,
        prepared: PreparedPostprocessedTickRebase,
    ) -> std::result::Result<PostprocessedTickRebase<'_>, PreparedPostprocessedTickRebase> {
        if !Arc::ptr_eq(&self.identity, &prepared.source) {
            return Err(prepared);
        }
        Ok(PostprocessedTickRebase {
            region: self,
            prepared,
        })
    }

    /// Candidate proto-entity records captured by the pass. These do not by
    /// themselves establish complete sidecars or unchanged live entities.
    pub fn recorded_entity_candidates(
        &self,
        position: ChunkPos,
    ) -> Option<Option<&Arc<Vec<native_persistence::nbt::Tag>>>> {
        self.entity_candidates.get(&position).map(Option::as_ref)
    }

    /// Ordered block transitions for a converted chunk. The caller must first
    /// validate the completed pass and still reconcile POIs and live tickets.
    pub fn block_changes_for_chunk(
        &self,
        pos: ChunkPos,
    ) -> Result<Vec<native_persistence::poi::PoiBlockChange>> {
        ensure!(
            self.chunks.contains(&pos) || self.deferred_tasks.contains_key(&pos),
            "block change chunk was not converted"
        );
        self.block_changes_matching(Some(pos))
    }

    /// Validate and retain the global order, including transitions into
    /// neighboring chunks and repeated changes to the same position.
    pub(crate) fn ordered_block_changes(
        &self,
    ) -> Result<Vec<native_persistence::poi::PoiBlockChange>> {
        self.block_changes_matching(None)
    }

    fn block_changes_matching(
        &self,
        only: Option<ChunkPos>,
    ) -> Result<Vec<native_persistence::poi::PoiBlockChange>> {
        ensure!(
            self.edits == self.sealed_edits && self.edits.len() == self.edit_states.len(),
            "postprocessing block history differs"
        );
        let mut changes = if only.is_none() {
            Vec::with_capacity(self.edits.len())
        } else {
            Vec::new()
        };
        let mut latest = BTreeMap::new();
        for (position, &(before, after)) in self.edits.iter().zip(&self.edit_states) {
            if only.is_some_and(|chunk| chunk != position.chunk()) {
                continue;
            }
            ensure!(
                self.chunks.contains(&position.chunk())
                    || self.deferred_tasks.contains_key(&position.chunk()),
                "postprocessing block change is outside the converted chunks"
            );
            let before = self
                .world
                .state(before)
                .context("original block state is missing")?;
            let after = self
                .world
                .state(after)
                .context("replacement block state is missing")?;
            let coords = [position.x, position.y, position.z];
            if let Some(previous) = latest.insert(coords, after) {
                ensure!(
                    previous == before,
                    "postprocessing block history is discontinuous"
                );
            } else {
                ensure!(
                    self.source.block(coords[0], coords[1], coords[2]) == Some(before),
                    "postprocessing block history source differs"
                );
            }
            changes.push(native_persistence::poi::PoiBlockChange {
                position: coords,
                expected: before.clone(),
                replacement: after.clone(),
            });
        }
        for (coords, state) in latest {
            let actual = self.world.block(coords[0], coords[1], coords[2]);
            ensure!(
                actual == Some(state),
                "postprocessing block history result differs at {coords:?}: expected {state:?}, found {actual:?}"
            );
        }
        Ok(changes)
    }

    pub(super) fn ensure_poi_unchanged(
        &self,
        pos: ChunkPos,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        for change in self.block_changes_for_chunk(pos)? {
            for state in [&change.expected, &change.replacement] {
                ensure!(
                    registry.is_canonical_state(&state.name, &state.properties),
                    "unknown postprocessing POI block state"
                );
            }
            ensure!(
                native_world::poi::change(&change.expected, &change.replacement).is_none(),
                "postprocessing POI transitions require ordered reconciliation"
            );
        }
        Ok(())
    }

    pub(super) fn permits_block_entity_edit(
        &self,
        pos: BlockPosition,
        old: &BlockState,
        new: &BlockState,
    ) -> bool {
        self.block_entity_edits
            .get(&pos)
            .is_some_and(|(before, after)| before == old && after == new)
    }

    pub(super) fn has_block_entity_edits(&self) -> bool {
        !self.block_entity_edits.is_empty()
    }
    /// Block entities after this chunk's post-generation promotions and writes.
    pub fn block_entity_data(&self, pos: ChunkPos) -> Result<native_persistence::nbt::Tag> {
        ensure!(
            self.chunks.contains(&pos),
            "chunk block entities were not postprocessed"
        );
        self.block_entities
            .get(&pos)
            .context("converted block entities are missing")?
            .saved()
    }
    /// Read the completed tick containers without changing their snapshot.
    pub fn ticks(&self) -> &RegionTicks {
        &self.ticks
    }

    /// Converted chunks retained for a later postprocessing pass.
    pub fn deferred_chunks(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.deferred_tasks.keys().copied()
    }

    /// The untouched FULL chunk's ordered postprocessing lists for serialization.
    pub fn deferred_postprocessing_data(
        &self,
        pos: ChunkPos,
    ) -> Result<native_persistence::nbt::Tag> {
        let task = self
            .deferred_tasks
            .get(&pos)
            .context("chunk has no deferred postprocessing")?;
        ensure!(
            task.upgrade_ticks().is_empty(),
            "deferred upgrade ticks require separate serialization"
        );
        Ok(native_persistence::postprocessing::encode(
            task.unstarted_marks()?,
        ))
    }

    /// Read the heightmaps produced by the same postprocessing pass.
    pub fn heightmaps(&self) -> &BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps> {
        &self.heightmaps
    }

    /// The explicit rule used for this pass, if supplied by its caller.
    pub fn water_source_conversion(&self) -> Option<bool> {
        self.water_source_conversion
    }

    /// Lava settings used by this postprocessing pass, when supplied.
    pub fn lava_rules(&self) -> Option<GeneratedLavaRules> {
        self.lava_rules
    }

    /// Ordered lava fizz level events accumulated across this pass and any
    /// resumed passes. Callers generating chunks in a running world must
    /// deliver newly produced events at the corresponding time.
    pub fn lava_fizz_events(&self) -> &[BlockPosition] {
        &self.lava_fizz
    }

    /// Intermediate drop records and random streams from this pass. The
    /// caller must merge these records into complete entity chunks and carry
    /// both random streams into the live level before publishing it.
    pub fn block_drops(&self) -> Option<&super::postprocessing_drops::GeneratedBlockDrops> {
        self.block_drops.as_ref()
    }

    #[cfg(test)]
    pub(super) fn set_block_drops_for_test(
        &mut self,
        drops: super::postprocessing_drops::GeneratedBlockDrops,
    ) {
        self.block_drops = Some(drops);
    }

    /// Prepare a combined entity snapshot without authorizing world saving.
    /// `original` must cover all entity chunks whose UUIDs can conflict.
    pub fn merge_complete_entity_records(
        &self,
        original: &BTreeMap<ChunkPos, Arc<Vec<native_persistence::nbt::Tag>>>,
    ) -> Result<BTreeMap<ChunkPos, Arc<Vec<native_persistence::nbt::Tag>>>> {
        match &self.block_drops {
            Some(drops) => drops.merge_complete_entities(original),
            None => Ok(original.clone()),
        }
    }

    pub(super) fn ensure_drops_integrated_for_save(&self) -> Result<()> {
        ensure!(
            self.block_drops
                .as_ref()
                .is_none_or(|drops| drops.operations() == 0),
            "postprocessed block drops require entity and random-stream save integration"
        );
        Ok(())
    }

    pub(super) fn ensure_inert_drops_for_region_draft(
        &self,
        proof: &super::postprocessing_drops::InertGeneratedDestroyEvents,
    ) -> Result<()> {
        let drops = self
            .block_drops
            .as_ref()
            .context("block drop checkpoint is missing")?;
        ensure!(
            drops.verify_inert_proof(proof),
            "generated destroy event proof does not match"
        );
        Ok(())
    }
}

/// Apply one explicitly chosen light-engine drain to a complete input
/// revision. Source heights already include all edits affecting direct sky.
pub(super) fn drain_postprocessing_light(
    world: &World,
    bounds: native_world::block_light::LightBounds,
    before: &VisibleLightSnapshot,
    active: &BTreeSet<ChunkPos>,
    sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    checks: &[[i32; 3]],
) -> Result<VisibleLightSnapshot> {
    let block = native_world::generation_block_light::check_generated_block_light(
        world, bounds, before, active, checks,
    )
    .context("postprocessing block-light inputs are incomplete or unsupported")?;
    if before.has_sky_channel() {
        native_world::generation_sky_light::check_generated_sky_blocks(
            world, bounds, &block, active, checks, sources,
        )
        .context("postprocessing sky-light inputs are incomplete or unsupported")
    } else {
        Ok(block)
    }
}

type DrainedPostprocessingLight = (
    VisibleLightSnapshot,
    Option<Arc<PostprocessingLightOrigin>>,
    Option<Arc<native_world::generation_light::QueuedSectionLightTracker>>,
);

/// Apply section callbacks and checks at one caller-selected engine drain.
/// The source history is retained across checkpoints, including saved queues.
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_postprocessing_light_with_sections(
    world: &World,
    bounds: native_world::block_light::LightBounds,
    before: &VisibleLightSnapshot,
    active: &BTreeSet<ChunkPos>,
    sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    initial_sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    checks: &[[i32; 3]],
    statuses: &[(ChunkPos, i32, bool)],
    checkpoint: Option<&PostprocessingLightCheckpoint>,
    context: Option<super::PostprocessingSectionLightContext<'_>>,
    capture_queue: bool,
) -> Result<DrainedPostprocessingLight> {
    if checkpoint.is_none() && statuses.is_empty() && !capture_queue {
        return Ok((
            drain_postprocessing_light(world, bounds, before, active, sources, checks)?,
            None,
            None,
        ));
    }
    let drained = checkpoint.map_or(0, |saved| saved.drained_statuses);
    let prior = statuses
        .get(..drained)
        .context("invalid section light checkpoint")?;
    let pending = statuses
        .get(drained..)
        .context("invalid section light checkpoint")?;
    let origin = match context {
        Some(context) => match checkpoint {
            Some(saved) => match &saved.origin {
                Some(origin) => {
                    origin.validate(context, active, initial_sources)?;
                    Some(Arc::clone(origin))
                }
                None => {
                    ensure!(statuses.is_empty(), "section light history is missing");
                    None
                }
            },
            None => Some(Arc::new(PostprocessingLightOrigin {
                registered: context.registered.keys().copied().collect(),
                sections: context.data_sections.clone(),
                active: active.clone(),
                sky_sources: initial_sources.clone(),
                queued: context.queued.map(|queued| Arc::new(queued.clone())),
            })),
        },
        None => {
            ensure!(
                statuses.is_empty() && checkpoint.is_none_or(|saved| saved.origin.is_none()),
                "section light history is missing"
            );
            None
        }
    };

    if let (Some(context), Some(origin)) = (context, origin.as_ref()) {
        if let Some(source) = context.queued {
            if capture_queue
                || !statuses.is_empty()
                || checkpoint.is_some_and(|c| c.queued.is_some())
            {
                let mut tracker = match checkpoint {
                    Some(saved) => saved
                        .queued
                        .as_deref()
                        .cloned()
                        .context("queued light history is missing")?,
                    None => source.clone(),
                };
                ensure!(
                    tracker.snapshot().contains_visible_snapshot(before),
                    "queued light revision differs from postprocessing"
                );
                let mut sections = tracker.data_sections().clone();
                origin.update_sections(&mut sections, pending)?;
                let events: Vec<_> = pending
                    .iter()
                    .map(|&(position, section_y, nonempty)| {
                        native_world::generation_light::QueuedLightEvent::SectionStatus {
                            position,
                            section_y,
                            nonempty,
                        }
                    })
                    .collect();
                if !events.is_empty() || !checks.is_empty() {
                    tracker
                        .apply_changes(world, bounds, &events, checks, sources)
                        .context("queued postprocessing light inputs are incomplete or unsupported")?;
                }
                let snapshot = tracker.snapshot();
                let mut visible = VisibleLightSnapshot::new(
                    snapshot.has_block_channel(),
                    snapshot.has_sky_channel(),
                );
                for position in before.covered_chunks() {
                    visible.insert_complete_column(
                        position,
                        snapshot
                            .complete_column(position)
                            .context("queued light column missing")?,
                    );
                }
                return Ok((visible, Some(Arc::clone(origin)), Some(Arc::new(tracker))));
            }
        } else if !statuses.is_empty() {
            let mut sections = origin.sections.clone();
            origin.update_sections(&mut sections, prior)?;
            let mut expected = sections.clone();
            origin.update_sections(&mut expected, pending)?;
            let mut tracker = native_world::generation_light::SectionLightTracker::new(
                before.clone(),
                sections,
                active.clone(),
            )
            .context("postprocessing section light history differs")?;
            tracker
                .apply_changes(world, bounds, pending, checks, sources)
                .context("postprocessing section light inputs are incomplete or unsupported")?;
            return Ok((tracker.snapshot().clone(), Some(Arc::clone(origin)), None));
        }
    }
    ensure!(statuses.is_empty(), "section light history is missing");
    let visible = drain_postprocessing_light(world, bounds, before, active, sources, checks)?;
    Ok((visible, origin, None))
}

impl GeneratedPostprocessing {
    /// Select the visible revision at the feature's caller-supplied drain
    /// boundary, retaining and validating the original observed engine.
    fn observed_feature_light<'a>(
        &'a self,
        engine: &'a super::QueuedGenerationLightEngine,
    ) -> Result<&'a VisibleLightSnapshot> {
        let Some(checkpoint) = &self.light_checkpoint else {
            return Ok(engine.tracker().snapshot());
        };
        let origin = checkpoint
            .origin
            .as_ref()
            .context("postprocessing light history is missing")?;
        let context = super::PostprocessingSectionLightContext {
            registered: &engine.registered,
            data_sections: engine.tracker().data_sections(),
            queued: Some(engine.tracker()),
        };
        origin.validate(context, engine.tracker().active_chunks(), engine.sky_sources())?;
        self.light_checks
            .get(..checkpoint.drained_checks)
            .context("invalid postprocessing light checkpoint")?;
        let prior = self
            .light_section_statuses
            .get(..checkpoint.drained_statuses)
            .context("invalid section light checkpoint")?;
        let queued = checkpoint
            .queued
            .as_deref()
            .context("queued postprocessing light history is missing")?;
        let mut sections = origin.sections.clone();
        origin.update_sections(&mut sections, prior)?;
        ensure!(
            queued.data_sections() == &sections
                && queued.active_chunks() == &origin.active
                && queued.snapshot().contains_visible_snapshot(&checkpoint.visible),
            "postprocessing light checkpoint differs"
        );
        Ok(queued.snapshot())
    }

    /// The private queues accumulated by completed callbacks so far.
    pub fn ticks(&self) -> &RegionTicks {
        &self.region.ticks
    }

    /// Rebase the partial tick history on a worker while retaining the
    /// interrupted callback and world. Both checks run before replacing the
    /// queues; `commit_other` must leave its state unchanged on error.
    pub fn rebase_tick_clock(
        &mut self,
        game_time: i64,
        next_sub_tick: i64,
        validate: impl FnOnce(&RegionTicks) -> Result<()>,
        commit_other: impl FnOnce() -> Result<()>,
    ) -> Result<RegionTicks> {
        ensure!(!self.failed, "postprocessing attempt failed");
        let rebased = self
            .region
            .ticks
            .rebase_generated(game_time, next_sub_tick)?;
        validate(&rebased)?;
        commit_other()?;
        Ok(std::mem::replace(&mut self.region.ticks, rebased))
    }

    /// Compare later creature reads with this private terrain revision. Until
    /// a light drain occurs, queued checks do not alter published light. A
    /// caller must additionally bind the guard to the same captured engine.
    pub fn creature_spawn_terrain_guard(&self) -> Option<super::GeneratedCreatureTerrainGuard> {
        if self.failed
            || self
                .light_checkpoint
                .as_ref()
                .is_some_and(|checkpoint| !checkpoint.is_undrained_observed_baseline(&self.source))
        {
            return None;
        }
        let mut changed_heights = BTreeMap::new();
        for position in &self.edits {
            let chunk = position.chunk();
            let maps = self.heightmaps.get(&chunk)?;
            changed_heights.insert(
                (position.x, position.z),
                maps.first_available_heights(position.x, position.z),
            );
        }
        Some(super::GeneratedCreatureTerrainGuard::new(
            Arc::clone(&self.world),
            self.heightmaps.keys().copied().collect(),
            changed_heights,
            self.min_y,
        ))
    }

    /// Drop UUIDs produced so far must also be excluded from later spawns.
    pub fn generated_drop_uuids(&self) -> impl Iterator<Item = [i32; 4]> + '_ {
        self.block_drops
            .iter()
            .flat_map(|drops| drops.uuids().iter().copied())
    }

    pub(super) fn initial_heightmaps(
        &self,
    ) -> &BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps> {
        &self.heightmaps
    }

    pub(super) fn initial_heightmap_tags(
        &self,
    ) -> Option<&native_resources::heightmap_tags::HeightmapTags> {
        self.heightmap_tags.as_deref()
    }

    /// Recorded candidates for a registered chunk. A missing outer option
    /// means the chunk is not registered; an inner `None` means unknown.
    /// These records alone do not prove sidecar or live-entity completeness.
    pub fn recorded_entity_candidates(
        &self,
        position: ChunkPos,
    ) -> Option<Option<&[native_persistence::nbt::Tag]>> {
        self.entity_candidates
            .get(&position)
            .map(|records| records.as_deref().map(Vec::as_slice))
    }

    /// Try a bounded pass without exposing partial callbacks on failure.
    /// The caller must preserve Java's callback order when supplying a missing
    /// chunk; merely processing that chunk first is not always equivalent.
    pub fn try_poll(&mut self, pos: ChunkPos, budget: usize) -> Result<PostprocessingAttempt> {
        let mut attempt = self.clone();
        match attempt.poll(pos, budget) {
            Ok(complete) => {
                *self = attempt;
                Ok(PostprocessingAttempt::Progress { complete })
            }
            Err(error) => match error.downcast_ref::<MissingPostprocessingChunk>() {
                Some(missing) => Ok(PostprocessingAttempt::NeedsChunk(missing.0)),
                None => Err(error),
            },
        }
    }

    /// Attempt placement on an isolated fork. Missing neighbors are reported
    /// without publishing partial blocks, ticks, block entities or RNG changes.
    pub fn try_place_initial_bonus_chest<
        R: native_resources::bonus_chest::BonusChestRandom + Clone,
    >(
        &mut self,
        feature: &native_resources::bonus_chest::BonusChestFeature,
        random: &mut R,
        origin: [i32; 3],
    ) -> Result<InitialBonusChestAttempt> {
        let mut attempt = self.clone();
        let mut trial_random = random.clone();
        match attempt.place_initial_bonus_chest(feature, &mut trial_random, origin) {
            Ok(pos) => {
                *self = attempt;
                *random = trial_random;
                Ok(InitialBonusChestAttempt::Complete(pos))
            }
            Err(error) => {
                if let Some(missing) = error.downcast_ref::<MissingPostprocessingChunk>() {
                    Ok(InitialBonusChestAttempt::NeedsChunk(missing.0))
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Use the postprocessing checkpoint's level stream for bonus placement.
    /// A missing chunk or unsupported callback leaves the entire stage intact.
    pub fn try_place_initial_bonus_chest_with_drops(
        &mut self,
        feature: &native_resources::bonus_chest::BonusChestFeature,
        origin: [i32; 3],
    ) -> Result<InitialBonusChestAttempt> {
        let drops = self
            .block_drops
            .as_ref()
            .context("block drop checkpoint is missing")?;
        let operations = drops.operations();
        let mut random = drops.level_random().clone();
        let mut attempt = self.clone();
        match attempt.place_initial_bonus_chest_impl(feature, &mut random, origin) {
            Ok(pos) => {
                let drops = attempt
                    .block_drops
                    .as_mut()
                    .context("block drop checkpoint is missing")?;
                ensure!(
                    drops.operations() == operations,
                    "bonus chest callbacks consumed the block drop stream"
                );
                drops.set_level_random(random);
                *self = attempt;
                Ok(InitialBonusChestAttempt::Complete(pos))
            }
            Err(error) => match error.downcast_ref::<MissingPostprocessingChunk>() {
                Some(missing) => Ok(InitialBonusChestAttempt::NeedsChunk(missing.0)),
                None => Err(error),
            },
        }
    }

    pub(super) fn new(
        world: Arc<World>,
        min_y: i32,
        max_y: i32,
        region: ConvertedPostprocessingRegion,
        light: Option<VisibleLightSnapshot>,
        mushroom_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
        heightmaps: BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps>,
        heightmap_tags: Option<Arc<native_resources::heightmap_tags::HeightmapTags>>,
    ) -> Self {
        let block_entities = region
            .tasks
            .keys()
            .copied()
            .map(|pos| (pos, ConvertedBlockEntities::default()))
            .collect();
        let required = region.tasks.keys().copied().collect();
        let entity_candidates = region
            .tasks
            .keys()
            .copied()
            .map(|pos| (pos, None))
            .collect();
        Self {
            source: Arc::clone(&world),
            world,
            batch_revision: None,
            min_y,
            max_y,
            region,
            required,
            completed: BTreeSet::new(),
            active: None,
            failed: false,
            light,
            light_checkpoint: None,
            mushroom_tags,
            aquatic_tags: None,
            leaf_tags: None,
            snow_tags: None,
            vegetation_tags: None,
            fence_tags: None,
            wall_tags: None,
            speleothem_tags: None,
            bubble_tags: None,
            washed_blocks: None,
            lava_fluids: None,
            water_fluids: None,
            water_source_conversion: None,
            lava_rules: None,
            lava_fizz: Vec::new(),
            block_drops: None,
            edits: Vec::new(),
            edit_states: Vec::new(),
            feature_edit_kinds: BTreeMap::new(),
            read_chunks: RefCell::new(BTreeSet::new()),
            light_reads: RefCell::new(BTreeSet::new()),
            light_checks: Vec::new(),
            light_section_statuses: Vec::new(),
            heightmaps,
            worldgen_surface: BTreeMap::new(),
            worldgen_ocean: BTreeMap::new(),
            heightmap_tags,
            block_entities,
            entity_candidates,
            block_entity_edits: BTreeMap::new(),
            bonus_chest_attempted: false,
        }
    }

    pub(super) fn set_block_entities(
        &mut self,
        entities: BTreeMap<ChunkPos, ConvertedBlockEntities>,
    ) -> Result<()> {
        ensure!(
            entities.keys().eq(self.region.tasks.keys()),
            "converted block entity chunk set differs"
        );
        self.block_entities = entities;
        Ok(())
    }

    pub(super) fn set_entity_candidates(
        &mut self,
        candidates: BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    ) -> Result<()> {
        ensure!(
            candidates.keys().eq(self.region.tasks.keys())
                && self.completed.is_empty()
                && self.active.is_none()
                && !self.failed,
            "converted entity candidate chunks differ"
        );
        self.entity_candidates = candidates;
        Ok(())
    }

    pub(super) fn set_registered_entity_candidates(
        &mut self,
        pos: ChunkPos,
        candidates: Arc<Vec<native_persistence::nbt::Tag>>,
    ) {
        *self
            .entity_candidates
            .get_mut(&pos)
            .expect("registered entity chunk") = Some(candidates);
    }

    pub(super) fn bind_batch_revision(&mut self, revision: u64) {
        self.batch_revision = Some(revision);
    }

    /// Restore the already completed chunks without running their callbacks a
    /// second time. The caller validates the source and supplies its light.
    pub(super) fn from_completed(
        completed: &PostprocessedGeneratedRegion,
        light: Option<VisibleLightSnapshot>,
        mushroom_tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
        heightmap_tags: Arc<native_resources::heightmap_tags::HeightmapTags>,
    ) -> Result<Self> {
        if !completed.light_reads.is_empty() {
            completed.validate_observed_light(
                light
                    .as_ref()
                    .context("previously observed light is unavailable")?,
            )?;
        }
        let height = completed
            .max_y
            .checked_sub(completed.min_y)
            .context("invalid postprocessing height")?;
        let marks = Arc::new(
            native_core::postprocessing::PostProcessing::new(completed.min_y, height)
                .context("unsupported postprocessing height")?,
        );
        let mut tasks: BTreeMap<_, _> = completed
            .chunks
            .iter()
            .copied()
            .map(|pos| {
                (
                    pos,
                    super::postprocessing::PostprocessingTask::new(Arc::clone(&marks), pos),
                )
            })
            .collect();
        for (&pos, task) in &completed.deferred_tasks {
            ensure!(
                tasks.insert(pos, task.clone()).is_none(),
                "deferred chunk was already processed"
            );
        }
        let region = ConvertedPostprocessingRegion {
            tasks,
            ticks: completed.ticks.clone(),
        };
        let mut stage = Self::new(
            Arc::clone(&completed.world),
            completed.min_y,
            completed.max_y,
            region,
            light,
            mushroom_tags,
            completed.heightmaps.clone(),
            Some(heightmap_tags),
        );
        stage.source = Arc::clone(&completed.source);
        stage.batch_revision = completed.batch_revision;
        stage.completed = completed.chunks.clone();
        stage.required = completed.chunks.clone();
        stage.light_checkpoint = completed.light_checkpoint.clone();
        stage.worldgen_surface = completed.worldgen_surface.clone();
        stage.worldgen_ocean = completed.worldgen_ocean.clone();
        stage.leaf_tags = completed.leaf_tags.clone();
        stage.aquatic_tags = completed.aquatic_tags.clone();
        stage.snow_tags = completed.snow_tags.clone();
        stage.vegetation_tags = completed.vegetation_tags.clone();
        stage.fence_tags = completed.fence_tags.clone();
        stage.wall_tags = completed.wall_tags.clone();
        stage.speleothem_tags = completed.speleothem_tags.clone();
        stage.bubble_tags = completed.bubble_tags.clone();
        stage.washed_blocks = completed.washed_blocks.clone();
        stage.lava_fluids = completed.lava_fluids.clone();
        stage.water_fluids = completed.water_fluids.clone();
        stage.water_source_conversion = completed.water_source_conversion;
        stage.lava_rules = completed.lava_rules;
        stage.lava_fizz = completed.lava_fizz.clone();
        stage.block_drops = completed.block_drops.clone();
        stage.edits = completed.edits.clone();
        stage.edit_states = completed.edit_states.clone();
        stage.feature_edit_kinds = completed.feature_edit_kinds.clone();
        stage.read_chunks = RefCell::new(completed.read_chunks.clone());
        stage.light_reads = RefCell::new(completed.light_reads.clone());
        stage.light_checks = completed.light_checks.clone();
        stage.light_section_statuses = completed.light_section_statuses.clone();
        stage.block_entities = completed.block_entities.clone();
        stage.entity_candidates = completed.entity_candidates.clone();
        stage.block_entity_edits = completed.block_entity_edits.clone();
        stage.bonus_chest_attempted = completed.bonus_chest_attempted;
        Ok(stage)
    }

    pub(super) fn check_registration(&self, pos: ChunkPos) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none() && self.completed == self.required,
            "finish existing postprocessing before registering a chunk"
        );
        ensure!(
            !self.region.tasks.contains_key(&pos)
                && !self.heightmaps.contains_key(&pos)
                && !self.worldgen_surface.contains_key(&pos)
                && !self.worldgen_ocean.contains_key(&pos)
                && !self.block_entities.contains_key(&pos)
                && self.region.ticks.chunk(pos).is_none(),
            "postprocessing chunk is already registered"
        );
        Ok(())
    }

    /// Existing registered columns and earlier light reads must remain
    /// available when a resumed pass is given a larger light snapshot.
    pub(super) fn light_input_positions(&self) -> BTreeSet<ChunkPos> {
        self.region
            .tasks
            .keys()
            .copied()
            .chain(self.light_reads.borrow().iter().copied())
            .collect()
    }

    pub(super) fn validate_light_input(&self, light: &VisibleLightSnapshot) -> Result<()> {
        if let Some(previous) = &self.light {
            ensure!(
                previous.has_block_channel() == light.has_block_channel()
                    && previous.has_sky_channel() == light.has_sky_channel(),
                "postprocessing light channels differ"
            );
            for position in self.light_input_positions() {
                ensure!(
                    previous.same_complete_column(light, position) == Some(true),
                    "previously observed postprocessing light changed at {position:?}"
                );
            }
        } else {
            ensure!(
                self.light_reads.borrow().is_empty(),
                "previously observed postprocessing light is unavailable"
            );
        }
        Ok(())
    }

    pub(super) fn register_converted_chunk(
        &mut self,
        pos: ChunkPos,
        converted: super::postprocessing::ConvertedChunkPostprocessing,
        entities: ConvertedBlockEntities,
        heightmaps: native_persistence::heightmap::FullHeightmaps,
        light: Option<VisibleLightSnapshot>,
    ) -> Result<()> {
        self.register_converted_chunk_inner(pos, converted, entities, heightmaps, light, true)
    }

    pub(super) fn register_converted_chunk_inner(
        &mut self,
        pos: ChunkPos,
        converted: super::postprocessing::ConvertedChunkPostprocessing,
        entities: ConvertedBlockEntities,
        heightmaps: native_persistence::heightmap::FullHeightmaps,
        light: Option<VisibleLightSnapshot>,
        required: bool,
    ) -> Result<()> {
        self.check_registration(pos)?;
        self.region.ticks.register_chunk(pos, converted.ticks)?;
        self.region.tasks.insert(pos, converted.task);
        if required {
            self.required.insert(pos);
        }
        self.block_entities.insert(pos, entities);
        self.entity_candidates.insert(pos, None);
        self.heightmaps.insert(pos, heightmaps);
        if let Some(light) = light {
            self.light = Some(light);
        }
        Ok(())
    }

    /// Register an independently validated missing neighbor between bounded
    /// callback attempts. The caller must establish that the preceding
    /// isolated attempt requested this exact chunk and that `light` preserves
    /// all already registered columns.
    pub(super) fn register_retry_neighbor(
        &mut self,
        pos: ChunkPos,
        converted: super::postprocessing::ConvertedChunkPostprocessing,
        entities: ConvertedBlockEntities,
        heightmaps: native_persistence::heightmap::FullHeightmaps,
        light: Option<VisibleLightSnapshot>,
    ) -> Result<()> {
        ensure!(!self.failed, "generated postprocessing attempt failed");
        ensure!(
            !self.region.tasks.contains_key(&pos)
                && !self.heightmaps.contains_key(&pos)
                && !self.block_entities.contains_key(&pos)
                && self.region.ticks.chunk(pos).is_none(),
            "postprocessing chunk is already registered"
        );
        self.region.ticks.register_chunk(pos, converted.ticks)?;
        self.region.tasks.insert(pos, converted.task);
        self.block_entities.insert(pos, entities);
        self.entity_candidates.insert(pos, None);
        self.heightmaps.insert(pos, heightmaps);
        if let Some(light) = light {
            self.light = Some(light);
        }
        Ok(())
    }

    /// `before` must include the last checkpoint plus every newly needed
    /// column; callers are responsible for validating its batch revision.
    #[cfg(test)]
    pub(super) fn drain_recorded_light(
        &mut self,
        before: VisibleLightSnapshot,
        active: &BTreeSet<ChunkPos>,
        initial_sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
    ) -> Result<bool> {
        self.drain_recorded_light_with_sections(before, active, initial_sources, None)
    }

    pub(super) fn drain_recorded_light_with_sections(
        &mut self,
        before: VisibleLightSnapshot,
        active: &BTreeSet<ChunkPos>,
        initial_sources: &BTreeMap<ChunkPos, Arc<[i32; 256]>>,
        context: Option<super::PostprocessingSectionLightContext<'_>>,
    ) -> Result<bool> {
        ensure!(!self.failed, "generated postprocessing attempt failed");
        let checkpoint = self.light_checkpoint.as_ref();
        let drained = checkpoint.map_or(0, |saved| saved.drained_checks);
        let pending = self
            .light_checks
            .get(drained..)
            .context("invalid postprocessing light checkpoint")?;
        let drained_statuses = checkpoint.map_or(0, |saved| saved.drained_statuses);
        let pending_statuses = self
            .light_section_statuses
            .get(drained_statuses..)
            .context("invalid section light checkpoint")?;
        if pending.is_empty() && pending_statuses.is_empty() {
            return Ok(false);
        }
        let bounds = native_world::block_light::LightBounds::new(self.min_y, self.max_y)
            .context("unsupported postprocessing light bounds")?;
        let previous_world = checkpoint.map_or(self.source.as_ref(), |saved| saved.world.as_ref());
        let previous_sources = checkpoint.map_or(initial_sources, |saved| &saved.sky_sources);
        let updated_sources = if before.has_sky_channel() {
            super::terrain_batch::updated_postprocessing_sky_sources(
                previous_world,
                &self.world,
                pending,
                bounds,
                previous_sources,
            )?
        } else {
            None
        };
        let sources = updated_sources.unwrap_or_else(|| previous_sources.clone());
        let checks: Vec<_> = pending.iter().map(|pos| [pos.x, pos.y, pos.z]).collect();
        let (visible, origin, queued) = drain_postprocessing_light_with_sections(
            &self.world,
            bounds,
            &before,
            active,
            &sources,
            initial_sources,
            &checks,
            &self.light_section_statuses,
            checkpoint,
            context,
            true,
        )?;
        self.light = Some(visible.clone());
        self.light_checkpoint = Some(PostprocessingLightCheckpoint {
            world: Arc::clone(&self.world),
            visible,
            sky_sources: sources,
            drained_checks: self.light_checks.len(),
            drained_statuses: self.light_section_statuses.len(),
            origin,
            queued,
        });
        Ok(true)
    }

    pub(super) fn set_leaf_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.leaf_tags = tags;
    }

    pub(super) fn set_aquatic_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.aquatic_tags = tags;
    }

    pub(super) fn set_snow_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.snow_tags = tags;
    }

    pub(super) fn set_vegetation_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.vegetation_tags = tags;
    }

    pub(super) fn set_fence_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.fence_tags = tags;
    }

    pub(super) fn set_wall_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.wall_tags = tags;
    }

    pub(super) fn set_speleothem_tags(
        &mut self,
        tags: Option<Arc<native_resources::ore_feature::OreBlockTags>>,
    ) {
        self.speleothem_tags = tags;
    }

    pub(super) fn set_bubble_tags(
        &mut self,
        tags: Option<Arc<native_resources::fluid_tags::BubbleColumnTags>>,
    ) {
        self.bubble_tags = tags;
    }

    pub(super) fn set_fluid_tags(
        &mut self,
        washed: Option<Arc<BTreeSet<String>>>,
        lava: Option<Arc<BTreeSet<String>>>,
    ) {
        self.washed_blocks = washed;
        self.lava_fluids = lava;
    }

    pub(super) fn set_water_fluid_tags(&mut self, water: Option<Arc<BTreeSet<String>>>) {
        self.water_fluids = water;
    }

    /// Bind the actual lava rule and sampled environment before any chunk runs.
    pub fn set_lava_rules(&mut self, rules: GeneratedLavaRules) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none() && self.completed.is_empty(),
            "lava rules must be set before postprocessing begins"
        );
        self.lava_rules = Some(rules);
        Ok(())
    }

    /// Supply the level's actual gamerule before executing any chunk. The
    /// caller must keep it fixed while this isolated generation pass runs.
    pub fn set_water_source_conversion(&mut self, enabled: bool) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none() && self.completed.is_empty(),
            "water source conversion must be set before postprocessing begins"
        );
        self.water_source_conversion = Some(enabled);
        Ok(())
    }

    /// Freeze drop rules and RNG streams before the first chunk callback.
    pub fn set_block_drops(
        &mut self,
        drops: super::postprocessing_drops::GeneratedBlockDrops,
    ) -> Result<()> {
        ensure!(
            !self.failed
                && self.active.is_none()
                && self.completed.is_empty()
                && self.block_drops.is_none(),
            "block drops must be set once before postprocessing begins"
        );
        ensure!(
            drops.operations() == 0,
            "new postprocessing drop context was already used"
        );
        self.block_drops = Some(drops);
        Ok(())
    }

    /// Choose which converted chunks run now; other registered chunks remain
    /// available as deferred neighbors until explicitly requested.
    pub fn select_initial_targets(&mut self, targets: BTreeSet<ChunkPos>) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none() && self.completed.is_empty(),
            "postprocessing already started"
        );
        ensure!(!targets.is_empty(), "no postprocessing targets");
        ensure!(
            targets
                .iter()
                .all(|pos| self.region.tasks.contains_key(pos)),
            "postprocessing target is not converted"
        );
        self.required = targets;
        Ok(())
    }

    /// Request postprocessing of an already converted neighbor between passes.
    pub fn request_converted_chunk(&mut self, pos: ChunkPos) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none(),
            "cannot request a chunk during postprocessing"
        );
        ensure!(
            self.region.tasks.contains_key(&pos),
            "postprocessing chunk is not converted"
        );
        ensure!(
            self.required.insert(pos),
            "postprocessing chunk was already requested"
        );
        Ok(())
    }

    pub(super) fn postprocessing_completed(&self, pos: ChunkPos) -> bool {
        self.completed.contains(&pos)
    }

    /// Unpack saved ticks only after the corresponding callback has finished.
    /// Later callbacks in the same isolated pass observe the activated queues.
    pub(super) fn unpack_saved_ticks(&mut self, pos: ChunkPos) -> Result<()> {
        ensure!(
            !self.failed && self.active.is_none() && self.completed.contains(&pos),
            "postprocessing must complete before saved ticks are unpacked"
        );
        self.region.ticks.unpack_chunk(pos)
    }

    /// Capture a deferred chunk's block entities as a Java FULL chunk save does.
    /// Saving may promote pending entities; successful promotions remain in the
    /// stage for subsequent callbacks. Unsupported entities leave it unchanged.
    /// The returned data is an intermediate snapshot, not permission to save.
    pub fn capture_deferred_block_entities(
        &mut self,
        pos: ChunkPos,
    ) -> Result<native_persistence::nbt::Tag> {
        ensure!(
            !self.failed && self.active.is_none(),
            "cannot capture block entities during postprocessing"
        );
        ensure!(!self.required.contains(&pos), "chunk is not deferred");
        self.region
            .tasks
            .get(&pos)
            .context("chunk is not converted")?
            .unstarted_marks()?;
        let mut entities = self
            .block_entities
            .get(&pos)
            .context("converted block entities are missing")?
            .clone();
        entities.validate_pending_records()?;
        let order = entities
            .live
            .saving_order_with_pending(Some(&entities.pending))?;
        let mut read_world = false;
        for &position in &order {
            if !entities.pending.members().contains(&position)
                || entities.live_records.contains_key(&position)
            {
                continue;
            }
            ensure!(
                position[0].div_euclid(16) == pos.x && position[2].div_euclid(16) == pos.z,
                "pending block entity belongs to another chunk"
            );
            let state = self
                .world
                .block(position[0], position[1], position[2])
                .context("pending block entity state is missing")?
                .clone();
            entities.promote(position, state)?;
            read_world = true;
        }
        ensure!(
            entities
                .pending
                .members()
                .iter()
                .all(|pos| entities.live_records.contains_key(pos)),
            "unresolved pending block entities remain"
        );
        let saved = entities.saved_in_order(order)?;
        self.block_entities.insert(pos, entities);
        if read_world {
            self.read_chunks.borrow_mut().insert(pos);
        }
        Ok(saved)
    }

    /// Run a bounded number of callbacks without interleaving another chunk.
    /// Java runs each chunk's pass synchronously against its live neighbors.
    pub fn poll(&mut self, pos: ChunkPos, budget: usize) -> Result<bool> {
        ensure!(!self.failed, "generated postprocessing attempt failed");
        ensure!(
            !self.completed.contains(&pos),
            "chunk was already processed"
        );
        ensure!(
            self.required.contains(&pos),
            "converted chunk was not requested for postprocessing"
        );
        ensure!(
            self.active.is_none_or(|active| active == pos),
            "another chunk is being processed"
        );
        let task = self
            .region
            .tasks
            .get_mut(&pos)
            .context("chunk is not in the converted region")?;
        let upgrade_ticks = Arc::clone(task.upgrade_ticks());
        self.active = Some(pos);
        self.failed = true;
        let mut entities = self
            .block_entities
            .remove(&pos)
            .context("converted block entities are missing")?;
        let mut view = GeneratedBlockView {
            chunk: pos,
            upgrade_ticks: Some(upgrade_ticks),
            block_entities: &mut entities,
            other_block_entities: &self.block_entities,
            entity_candidates: &self.entity_candidates,
            block_entity_edits: &mut self.block_entity_edits,
            world: &mut self.world,
            read_chunks: &self.read_chunks,
            light_reads: &self.light_reads,
            min_y: self.min_y,
            max_y: self.max_y,
            ticks: &mut self.region.ticks,
            light: self.light.as_ref(),
            mushroom_tags: self.mushroom_tags.as_deref(),
            aquatic_tags: self.aquatic_tags.as_deref(),
            leaf_tags: self.leaf_tags.as_deref(),
            snow_tags: self.snow_tags.as_deref(),
            vegetation_tags: self.vegetation_tags.as_deref(),
            fence_tags: self.fence_tags.as_deref(),
            wall_tags: self.wall_tags.as_deref(),
            speleothem_tags: self.speleothem_tags.as_deref(),
            bubble_tags: self.bubble_tags.as_deref(),
            washed_blocks: self.washed_blocks.as_deref(),
            lava_fluids: self.lava_fluids.as_deref(),
            water_fluids: self.water_fluids.as_deref(),
            water_source_conversion: self.water_source_conversion,
            lava_rules: self.lava_rules,
            lava_fizz: &mut self.lava_fizz,
            block_drops: &mut self.block_drops,
            edits: &mut self.edits,
            edit_states: &mut self.edit_states,
            light_checks: &mut self.light_checks,
            light_section_statuses: &mut self.light_section_statuses,
            heightmaps: &mut self.heightmaps,
            heightmap_tags: self.heightmap_tags.as_deref(),
            destroyed_plant_during_mark: BTreeSet::new(),
        };
        let result = task.poll(&mut view, budget);
        self.block_entities.insert(pos, entities);
        let done = result?;
        if done {
            self.completed.insert(pos);
            self.active = None;
        }
        self.failed = false;
        Ok(done)
    }

    /// Place the initial bonus chest after all selected LevelChunks finish
    /// postprocessing. The isolated stage is discarded on an unsupported write.
    /// The caller controls the server-level RNG and must invoke this before the
    /// first player-spawn collision search. Its clone must have independent
    /// state so an unsuccessful attempt cannot advance the original stream.
    pub fn place_initial_bonus_chest<R: native_resources::bonus_chest::BonusChestRandom + Clone>(
        &mut self,
        feature: &native_resources::bonus_chest::BonusChestFeature,
        random: &mut R,
        origin: [i32; 3],
    ) -> Result<Option<[i32; 3]>> {
        ensure!(
            self.block_drops.is_none(),
            "bonus chest requires the shared block drop random stream"
        );
        self.place_initial_bonus_chest_impl(feature, random, origin)
    }

    fn place_initial_bonus_chest_impl<
        R: native_resources::bonus_chest::BonusChestRandom + Clone,
    >(
        &mut self,
        feature: &native_resources::bonus_chest::BonusChestFeature,
        random: &mut R,
        origin: [i32; 3],
    ) -> Result<Option<[i32; 3]>> {
        ensure!(
            !self.failed
                && self.active.is_none()
                && self.completed.len() == self.region.tasks.len(),
            "complete postprocessing before the bonus chest"
        );
        ensure!(
            !self.bonus_chest_attempted,
            "bonus chest was already attempted"
        );
        let pos = ChunkPos {
            x: origin[0].div_euclid(16),
            z: origin[2].div_euclid(16),
        };
        ensure!(
            self.completed.contains(&pos),
            "bonus chest spawn chunk is not postprocessed"
        );
        let mut staged_random = random.clone();
        self.failed = true;
        let mut entities = self
            .block_entities
            .remove(&pos)
            .context("converted block entities are missing")?;
        let mut view = GeneratedBlockView {
            chunk: pos,
            upgrade_ticks: None,
            block_entities: &mut entities,
            other_block_entities: &self.block_entities,
            entity_candidates: &self.entity_candidates,
            block_entity_edits: &mut self.block_entity_edits,
            world: &mut self.world,
            read_chunks: &self.read_chunks,
            light_reads: &self.light_reads,
            min_y: self.min_y,
            max_y: self.max_y,
            ticks: &mut self.region.ticks,
            light: self.light.as_ref(),
            mushroom_tags: self.mushroom_tags.as_deref(),
            aquatic_tags: self.aquatic_tags.as_deref(),
            leaf_tags: self.leaf_tags.as_deref(),
            snow_tags: self.snow_tags.as_deref(),
            vegetation_tags: self.vegetation_tags.as_deref(),
            fence_tags: self.fence_tags.as_deref(),
            wall_tags: self.wall_tags.as_deref(),
            speleothem_tags: self.speleothem_tags.as_deref(),
            bubble_tags: self.bubble_tags.as_deref(),
            washed_blocks: self.washed_blocks.as_deref(),
            lava_fluids: self.lava_fluids.as_deref(),
            water_fluids: self.water_fluids.as_deref(),
            water_source_conversion: self.water_source_conversion,
            lava_rules: self.lava_rules,
            lava_fizz: &mut self.lava_fizz,
            block_drops: &mut self.block_drops,
            edits: &mut self.edits,
            edit_states: &mut self.edit_states,
            light_checks: &mut self.light_checks,
            light_section_statuses: &mut self.light_section_statuses,
            heightmaps: &mut self.heightmaps,
            heightmap_tags: self.heightmap_tags.as_deref(),
            destroyed_plant_during_mark: BTreeSet::new(),
        };
        let result = feature.place(&mut view, &mut staged_random, origin);
        self.block_entities.insert(pos, entities);
        let placed = result?;
        *random = staged_random;
        self.bonus_chest_attempted = true;
        self.failed = false;
        Ok(placed)
    }

    pub fn finish(self) -> Result<PostprocessedGeneratedRegion> {
        ensure!(!self.failed, "generated postprocessing attempt failed");
        ensure!(
            self.completed == self.required,
            "generated postprocessing is incomplete"
        );
        let read_chunks = self.read_chunks.into_inner();
        let light_reads = self.light_reads.into_inner();
        let observed_light = if light_reads.is_empty() {
            None
        } else {
            let source = self
                .light
                .as_ref()
                .context("observed light is unavailable")?;
            let mut light =
                VisibleLightSnapshot::new(source.has_block_channel(), source.has_sky_channel());
            for &position in &light_reads {
                light.insert_complete_column(
                    position,
                    source
                        .complete_column(position)
                        .context("observed light column is unavailable")?,
                );
            }
            Some(light)
        };
        Ok(PostprocessedGeneratedRegion {
            identity: Arc::new(()),
            sealed_world: Arc::clone(&self.world),
            world: self.world,
            ticks: self.region.ticks,
            sealed_chunks: self.completed.clone(),
            deferred_tasks: self
                .region
                .tasks
                .into_iter()
                .filter(|(pos, _)| !self.completed.contains(pos))
                .collect(),
            chunks: self.completed,
            sealed_edits: self.edits.clone(),
            edits: self.edits,
            edit_states: self.edit_states,
            feature_edit_kinds: self.feature_edit_kinds,
            sealed_read_chunks: read_chunks.clone(),
            read_chunks,
            sealed_light_reads: light_reads.clone(),
            light_reads,
            observed_light,
            sealed_checks: self.light_checks.clone(),
            light_checks: self.light_checks,
            light_section_statuses: self.light_section_statuses,
            heightmaps: self.heightmaps,
            worldgen_surface: self.worldgen_surface,
            worldgen_ocean: self.worldgen_ocean,
            source: self.source,
            batch_revision: self.batch_revision,
            min_y: self.min_y,
            max_y: self.max_y,
            light_checkpoint: self.light_checkpoint,
            mushroom_tags: self.mushroom_tags,
            aquatic_tags: self.aquatic_tags,
            leaf_tags: self.leaf_tags,
            snow_tags: self.snow_tags,
            vegetation_tags: self.vegetation_tags,
            fence_tags: self.fence_tags,
            wall_tags: self.wall_tags,
            speleothem_tags: self.speleothem_tags,
            bubble_tags: self.bubble_tags,
            washed_blocks: self.washed_blocks,
            lava_fluids: self.lava_fluids,
            water_fluids: self.water_fluids,
            heightmap_tags: self.heightmap_tags,
            water_source_conversion: self.water_source_conversion,
            lava_rules: self.lava_rules,
            lava_fizz: self.lava_fizz,
            block_drops: self.block_drops,
            block_entities: self.block_entities,
            entity_candidates: self.entity_candidates,
            block_entity_edits: self.block_entity_edits,
            bonus_chest_attempted: self.bonus_chest_attempted,
        })
    }
}

struct GeneratedBlockView<'a> {
    chunk: ChunkPos,
    upgrade_ticks: Option<Arc<super::postprocessing::UpgradeTicks>>,
    block_entities: &'a mut ConvertedBlockEntities,
    other_block_entities: &'a BTreeMap<ChunkPos, ConvertedBlockEntities>,
    entity_candidates: &'a BTreeMap<ChunkPos, Option<Arc<Vec<native_persistence::nbt::Tag>>>>,
    block_entity_edits: &'a mut BTreeMap<BlockPosition, (BlockState, BlockState)>,
    world: &'a mut Arc<World>,
    read_chunks: &'a RefCell<BTreeSet<ChunkPos>>,
    light_reads: &'a RefCell<BTreeSet<ChunkPos>>,
    min_y: i32,
    max_y: i32,
    ticks: &'a mut RegionTicks,
    light: Option<&'a VisibleLightSnapshot>,
    mushroom_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    aquatic_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    leaf_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    snow_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    vegetation_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    fence_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    wall_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    speleothem_tags: Option<&'a native_resources::ore_feature::OreBlockTags>,
    bubble_tags: Option<&'a native_resources::fluid_tags::BubbleColumnTags>,
    washed_blocks: Option<&'a BTreeSet<String>>,
    lava_fluids: Option<&'a BTreeSet<String>>,
    water_fluids: Option<&'a BTreeSet<String>>,
    water_source_conversion: Option<bool>,
    lava_rules: Option<GeneratedLavaRules>,
    lava_fizz: &'a mut Vec<BlockPosition>,
    block_drops: &'a mut Option<super::postprocessing_drops::GeneratedBlockDrops>,
    edits: &'a mut Vec<BlockPosition>,
    edit_states: &'a mut Vec<(BlockStateId, BlockStateId)>,
    light_checks: &'a mut Vec<BlockPosition>,
    light_section_statuses: &'a mut Vec<(ChunkPos, i32, bool)>,
    heightmaps: &'a mut BTreeMap<ChunkPos, native_persistence::heightmap::FullHeightmaps>,
    heightmap_tags: Option<&'a native_resources::heightmap_tags::HeightmapTags>,
    destroyed_plant_during_mark: BTreeSet<[i32; 3]>,
}

/// Capture materialized block entities in the sections visited by Java's
/// BLOCK_DESTROY dispatcher. Pending protochunk entities are not listeners.
fn event_block_entities(
    position: [i32; 3],
    registered: &[ChunkPos],
    current_chunk: ChunkPos,
    current: &ConvertedBlockEntities,
    others: &BTreeMap<ChunkPos, ConvertedBlockEntities>,
) -> Result<BTreeMap<ChunkPos, Vec<native_persistence::nbt::Tag>>> {
    const RADIUS: i64 = 16;
    let section_range = |value: i32| {
        let value = i64::from(value);
        (
            (value - RADIUS).div_euclid(16),
            (value + RADIUS).div_euclid(16),
        )
    };
    let (min_x, max_x) = section_range(position[0]);
    let (min_y, max_y) = section_range(position[1]);
    let (min_z, max_z) = section_range(position[2]);
    let mut result = BTreeMap::new();
    for &chunk in registered {
        if !(min_x..=max_x).contains(&i64::from(chunk.x))
            || !(min_z..=max_z).contains(&i64::from(chunk.z))
        {
            continue;
        }
        let entities = if chunk == current_chunk {
            current
        } else {
            others
                .get(&chunk)
                .context("event block entity chunk is missing")?
        };
        let mut records = Vec::new();
        for (&pos, record) in &entities.live_records {
            ensure!(
                pos[0].div_euclid(16) == chunk.x && pos[2].div_euclid(16) == chunk.z,
                "event block entity belongs to another chunk"
            );
            if (min_y..=max_y).contains(&i64::from(pos[1]).div_euclid(16)) {
                records.push(record.clone());
            }
        }
        ensure!(
            result.insert(chunk, records).is_none(),
            "duplicate event chunk"
        );
    }
    Ok(result)
}

#[derive(Clone, Copy)]
enum DryBlock {
    Plain,
    Falling,
    Mushroom,
    Leaves,
    LeafLitter,
    Vegetation,
    Snowy,
    WallTorch,
    FloorTorch,
}

// Full cubes whose block states have no properties and whose Java shape
// callbacks are inert. Keep this explicit: other blocks can schedule ticks,
// hold fluids, or expose non-full collision faces.
pub(crate) fn inert_generated_full_cube(name: &str) -> bool {
    matches!(
        name,
        "minecraft:stone"
            | "minecraft:sulfur"
            | "minecraft:cinnabar"
            | "minecraft:magma_block"
            | "minecraft:granite"
            | "minecraft:diorite"
            | "minecraft:andesite"
            | "minecraft:tuff"
            | "minecraft:calcite"
            | "minecraft:dripstone_block"
            | "minecraft:cobblestone"
            | "minecraft:mossy_cobblestone"
            | "minecraft:dirt"
            | "minecraft:coarse_dirt"
            | "minecraft:rooted_dirt"
            | "minecraft:moss_block"
            | "minecraft:clay"
            | "minecraft:pumpkin"
            | "minecraft:bedrock"
            | "minecraft:netherrack"
            | "minecraft:soul_soil"
            | "minecraft:end_stone"
            | "minecraft:blackstone"
            | "minecraft:obsidian"
            | "minecraft:crying_obsidian"
            | "minecraft:coal_ore"
            | "minecraft:iron_ore"
            | "minecraft:copper_ore"
            | "minecraft:gold_ore"
            | "minecraft:lapis_ore"
            | "minecraft:diamond_ore"
            | "minecraft:emerald_ore"
            | "minecraft:deepslate_coal_ore"
            | "minecraft:deepslate_iron_ore"
            | "minecraft:deepslate_copper_ore"
            | "minecraft:deepslate_gold_ore"
            | "minecraft:deepslate_lapis_ore"
            | "minecraft:deepslate_diamond_ore"
            | "minecraft:deepslate_emerald_ore"
            | "minecraft:nether_gold_ore"
            | "minecraft:nether_quartz_ore"
            | "minecraft:ancient_debris"
            | "minecraft:polished_granite"
            | "minecraft:polished_diorite"
            | "minecraft:polished_andesite"
            | "minecraft:cobbled_deepslate"
            | "minecraft:polished_deepslate"
            | "minecraft:deepslate_bricks"
            | "minecraft:cracked_deepslate_bricks"
            | "minecraft:deepslate_tiles"
            | "minecraft:cracked_deepslate_tiles"
            | "minecraft:chiseled_deepslate"
            | "minecraft:polished_tuff"
            | "minecraft:tuff_bricks"
            | "minecraft:chiseled_tuff"
            | "minecraft:chiseled_tuff_bricks"
            | "minecraft:smooth_stone"
            | "minecraft:stone_bricks"
            | "minecraft:mossy_stone_bricks"
            | "minecraft:cracked_stone_bricks"
            | "minecraft:chiseled_stone_bricks"
            | "minecraft:bricks"
            | "minecraft:packed_mud"
            | "minecraft:mud_bricks"
            | "minecraft:sandstone"
            | "minecraft:chiseled_sandstone"
            | "minecraft:cut_sandstone"
            | "minecraft:smooth_sandstone"
            | "minecraft:red_sandstone"
            | "minecraft:chiseled_red_sandstone"
            | "minecraft:cut_red_sandstone"
            | "minecraft:smooth_red_sandstone"
            | "minecraft:prismarine"
            | "minecraft:prismarine_bricks"
            | "minecraft:dark_prismarine"
            | "minecraft:nether_bricks"
            | "minecraft:cracked_nether_bricks"
            | "minecraft:chiseled_nether_bricks"
            | "minecraft:red_nether_bricks"
            | "minecraft:polished_blackstone"
            | "minecraft:polished_blackstone_bricks"
            | "minecraft:cracked_polished_blackstone_bricks"
            | "minecraft:chiseled_polished_blackstone"
            | "minecraft:smooth_basalt"
            | "minecraft:end_stone_bricks"
            | "minecraft:purpur_block"
            | "minecraft:terracotta"
            | "minecraft:packed_ice"
            | "minecraft:blue_ice"
            | "minecraft:coal_block"
            | "minecraft:iron_block"
            | "minecraft:gold_block"
            | "minecraft:diamond_block"
            | "minecraft:emerald_block"
            | "minecraft:lapis_block"
            | "minecraft:quartz_block"
            | "minecraft:chiseled_quartz_block"
    ) || name.strip_prefix("minecraft:").is_some_and(|name| {
        if let Some(wood) = name.strip_suffix("_planks") {
            return matches!(
                wood,
                "oak"
                    | "spruce"
                    | "birch"
                    | "jungle"
                    | "acacia"
                    | "dark_oak"
                    | "mangrove"
                    | "cherry"
                    | "pale_oak"
                    | "bamboo"
                    | "crimson"
                    | "warped"
            );
        }
        ["_wool", "_concrete", "_terracotta"]
            .into_iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .is_some_and(|color| {
                matches!(
                    color,
                    "white"
                        | "orange"
                        | "magenta"
                        | "light_blue"
                        | "yellow"
                        | "lime"
                        | "pink"
                        | "gray"
                        | "light_gray"
                        | "cyan"
                        | "purple"
                        | "blue"
                        | "brown"
                        | "green"
                        | "red"
                        | "black"
                )
            })
    })
}

// These snowy surfaces have full fluid-occlusion faces in either state.
pub(super) fn snowy_fluid_barrier(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
    ) && state.properties.len() == 1
        && matches!(
            state.properties.get("snowy").map(String::as_str),
            Some("true" | "false")
        )
}

pub(super) fn snowy_shape_update(
    state: &BlockState,
    direction: [i32; 3],
    neighbor: &BlockState,
    tags: Option<&native_resources::ore_feature::OreBlockTags>,
) -> Result<BlockState> {
    ensure!(snowy_fluid_barrier(state), "invalid snowy surface state");
    if direction != [0, 1, 0] {
        return Ok(state.clone());
    }
    static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
        std::sync::OnceLock::new();
    let tag = TAG.get_or_init(|| {
        native_resources::packs::ResourceId::parse("minecraft:snow").expect("static tag identifier")
    });
    let snowy = tags
        .context("snow block tags unavailable")?
        .contains(tag, &neighbor.name)?;
    let mut updated = state.clone();
    updated.properties.insert("snowy".into(), snowy.to_string());
    Ok(updated)
}

// These vanilla pillars have exactly one axis property, no contained fluid,
// full faces, and no neighbor-shape side effects in Java 26.3.
pub(crate) fn inert_generated_pillar(state: &BlockState) -> bool {
    if state.properties.len() != 1
        || !matches!(
            state.properties.get("axis").map(String::as_str),
            Some("x" | "y" | "z")
        )
    {
        return false;
    }
    let Some(name) = state.name.strip_prefix("minecraft:") else {
        return false;
    };
    if matches!(
        name,
        "deepslate" | "basalt" | "polished_basalt" | "bone_block" | "quartz_pillar"
    ) {
        return true;
    }
    let name = name.strip_prefix("stripped_").unwrap_or(name);
    if name == "bamboo_block" {
        return true;
    }
    if let Some(species) = name
        .strip_suffix("_log")
        .or_else(|| name.strip_suffix("_wood"))
    {
        return matches!(
            species,
            "oak"
                | "spruce"
                | "birch"
                | "jungle"
                | "acacia"
                | "dark_oak"
                | "mangrove"
                | "cherry"
                | "pale_oak"
        );
    }
    name.strip_suffix("_stem")
        .or_else(|| name.strip_suffix("_hyphae"))
        .is_some_and(|species| matches!(species, "crimson" | "warped"))
}

fn leaf_distance(state: &BlockState) -> Result<Option<u8>> {
    if !matches!(
        state.name.as_str(),
        "minecraft:oak_leaves"
            | "minecraft:spruce_leaves"
            | "minecraft:birch_leaves"
            | "minecraft:jungle_leaves"
            | "minecraft:acacia_leaves"
            | "minecraft:dark_oak_leaves"
            | "minecraft:mangrove_leaves"
            | "minecraft:cherry_leaves"
            | "minecraft:pale_oak_leaves"
            | "minecraft:azalea_leaves"
            | "minecraft:flowering_azalea_leaves"
    ) {
        return Ok(None);
    }
    ensure!(
        state.properties.len() == 3
            && matches!(
                state.properties.get("persistent").map(String::as_str),
                Some("true" | "false")
            )
            && matches!(
                state.properties.get("waterlogged").map(String::as_str),
                Some("true" | "false")
            ),
        "invalid generated leaf state"
    );
    let raw = state
        .properties
        .get("distance")
        .context("missing leaf distance")?;
    let distance = raw
        .parse::<u8>()
        .ok()
        .filter(|distance| (1..=7).contains(distance) && distance.to_string() == *raw)
        .context("invalid leaf distance")?;
    Ok(Some(distance))
}

fn supported_postprocessing_block(state: &BlockState) -> Result<DryBlock> {
    if matches!(
        state.name.as_str(),
        "minecraft:short_grass" | "minecraft:fern" | "minecraft:dandelion" | "minecraft:poppy"
    ) {
        ensure!(state.properties.is_empty(), "invalid generated vegetation state");
        return Ok(DryBlock::Vegetation);
    }
    if state.name == "minecraft:leaf_litter" {
        ensure!(
            native_world::collision::valid_leaf_litter(state),
            "invalid generated leaf litter state"
        );
        return Ok(DryBlock::LeafLitter);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:wall_torch" | "minecraft:soul_wall_torch"
    ) {
        ensure!(
            wall_torch_facing(state).is_some(),
            "invalid wall torch state"
        );
        return Ok(DryBlock::WallTorch);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:torch" | "minecraft:soul_torch"
    ) {
        ensure!(state.properties.is_empty(), "invalid floor torch state");
        return Ok(DryBlock::FloorTorch);
    }
    if leaf_distance(state)?.is_some() {
        return Ok(DryBlock::Leaves);
    }
    if inert_generated_pillar(state) {
        return Ok(DryBlock::Plain);
    }
    if snowy_fluid_barrier(state) {
        return Ok(DryBlock::Snowy);
    }
    ensure!(
        state.properties.is_empty(),
        "unsupported generated postprocessing block state: {state:?}"
    );
    match state.name.as_str() {
        "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel" => Ok(DryBlock::Falling),
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => Ok(DryBlock::Mushroom),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" => Ok(DryBlock::Plain),
        name if inert_generated_full_cube(name) => Ok(DryBlock::Plain),
        _ => bail!("unsupported generated postprocessing block {}", state.name),
    }
}

fn wall_torch_facing(state: &BlockState) -> Option<[i32; 3]> {
    if !matches!(
        state.name.as_str(),
        "minecraft:wall_torch" | "minecraft:soul_wall_torch"
    ) || state.properties.len() != 1
    {
        return None;
    }
    Some(match state.properties.get("facing")?.as_str() {
        "north" => [0, 0, -1],
        "south" => [0, 0, 1],
        "west" => [-1, 0, 0],
        "east" => [1, 0, 0],
        _ => return None,
    })
}

/// Java's upward CENTER support differs from a full sturdy face. Do not
/// infer unknown support shapes from collision geometry alone.
fn floor_torch_support(
    state: &BlockState,
    registry: Option<&native_resources::heightmap_tags::HeightmapTags>,
) -> Result<bool> {
    use native_world::{collision, wall};

    if let Some(wall) = wall::Wall::from_state(state) {
        return Ok(wall.shape.up
            || wall
                .shape
                .sides
                .iter()
                .any(|side| *side != wall::Side::None));
    }
    if collision::fence_waterlogged(state).is_some() || collision::pane_waterlogged(state).is_some()
    {
        return Ok(true);
    }
    if collision::slab_stair_solid(state).is_some() {
        // The shape helper accepts a name suffix; require the active block
        // registry to confirm that the identifier is a real block.
        registry
            .context("floor torch support registry is unavailable")?
            .for_block(&state.name)?;
        return collision::button_support_face(state, glam::IVec3::Y)
            .context("floor torch slab or stair support is unavailable");
    }
    if let Some((open, _)) = collision::trapdoor_state(state) {
        return Ok(!open
            && state
                .properties
                .get("half")
                .is_some_and(|half| half == "top"));
    }
    if state.name == "minecraft:iron_chain" {
        collision::block_shape(state).context("invalid floor torch chain support")?;
        return Ok(state.properties.get("axis").is_some_and(|axis| axis == "y"));
    }
    if leaf_distance(state)?.is_some() || liquid_state(state)?.is_some() {
        return Ok(false);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:dirt_path"
            | "minecraft:cobweb"
    ) {
        ensure!(
            state.properties.is_empty(),
            "invalid floor torch support state"
        );
        return Ok(false);
    }
    if state.name == "minecraft:farmland" {
        let moisture = state
            .properties
            .get("moisture")
            .context("farmland moisture missing")?;
        ensure!(
            state.properties.len() == 1
                && moisture
                    .parse::<u8>()
                    .is_ok_and(|value| value <= 7 && value.to_string() == *moisture),
            "invalid farmland support state"
        );
        return Ok(false);
    }
    if matches!(
        state.name.as_str(),
        "minecraft:lantern" | "minecraft:soul_lantern"
    ) {
        ensure!(
            collision::button_support_face(state, glam::IVec3::Y) == Some(false),
            "invalid floor torch lantern support"
        );
        return Ok(false);
    }
    ensure!(
        native_world::block_light::same_light_behavior(state, state) == Some(true),
        "unknown floor torch support state: {state:?}"
    );
    if collision::button_support_face(state, glam::IVec3::Y) == Some(true)
        || super::ore::generation_face_sturdy(state, [0, 1, 0])?
    {
        return Ok(true);
    }
    bail!("unsupported floor torch center support: {state:?}")
}

fn ladder_state(state: &BlockState) -> Option<(glam::IVec3, bool)> {
    let (facing, waterlogged) = native_world::collision::ladder_state(state)?;
    let facing = match facing {
        "north" => glam::IVec3::NEG_Z,
        "south" => glam::IVec3::Z,
        "west" => glam::IVec3::NEG_X,
        "east" => glam::IVec3::X,
        _ => return None,
    };
    Some((facing, waterlogged))
}

fn liquid_state(state: &BlockState) -> Result<Option<native_world::fluid::FluidState>> {
    if !matches!(state.name.as_str(), "minecraft:water" | "minecraft:lava") {
        return Ok(None);
    }
    let raw = state
        .properties
        .get("level")
        .context("liquid level missing")?;
    ensure!(
        state.properties.len() == 1
            && raw
                .parse::<u8>()
                .ok()
                .is_some_and(|level| level <= 15 && level.to_string() == *raw),
        "invalid generated liquid state"
    );
    native_world::fluid::FluidState::from_block(state).map_err(anyhow::Error::msg)
}

fn bubble_column_drag(state: &BlockState) -> Option<bool> {
    if state.name != "minecraft:bubble_column" || state.properties.len() != 1 {
        return None;
    }
    match state.properties.get("drag")?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn tall_seagrass_state(state: &BlockState) -> bool {
    state.name == "minecraft:tall_seagrass"
        && native_world::block_light::same_light_behavior(state, state) == Some(true)
}

fn short_seagrass(state: &BlockState) -> bool {
    state.name == "minecraft:seagrass" && state.properties.is_empty()
}

fn supported_speleothem(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:pointed_dripstone" | "minecraft:sulfur_spike"
    ) && native_world::block_light::same_light_behavior(state, state).is_some()
}

/// Calculate the thickness used by SpeleothemBlock's vertical shape update.
/// The block behind the tip is queried only when Java needs it.
pub(crate) fn speleothem_thickness(
    state: &BlockState,
    tip: &BlockState,
    base: impl FnOnce() -> Result<BlockState>,
    in_direction: impl Fn(&BlockState, &str) -> Result<bool>,
) -> Result<&'static str> {
    let facing = state
        .properties
        .get("vertical_direction")
        .context("missing speleothem direction")?;
    let opposite = match facing.as_str() {
        "down" => "up",
        "up" => "down",
        _ => anyhow::bail!("invalid speleothem direction"),
    };
    if in_direction(tip, opposite)? && tip.name == state.name {
        return Ok(
            if state.properties.get("thickness").map(String::as_str) == Some("tip_merge")
                || tip.properties.get("thickness").map(String::as_str) == Some("tip_merge")
            {
                "tip_merge"
            } else {
                "tip"
            },
        );
    }
    if !in_direction(tip, facing)? {
        return Ok("tip");
    }
    if matches!(
        tip.properties.get("thickness").map(String::as_str),
        Some("tip" | "tip_merge")
    ) {
        return Ok("frustum");
    }
    Ok(if in_direction(&base()?, facing)? {
        "middle"
    } else {
        "base"
    })
}

fn bonus_water_shape_schedules(state: &BlockState) -> Result<bool> {
    Ok(liquid_state(state)?
        .is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Water && fluid.source))
}

fn bonus_falling_shape_schedules(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
    ) && state.properties.is_empty()
}

fn fence_gate_connection(neighbor: &BlockState, direction: [i32; 3]) -> Result<Option<bool>> {
    let gate = neighbor
        .name
        .strip_prefix("minecraft:")
        .and_then(|name| name.strip_suffix("_fence_gate"))
        .is_some_and(|family| {
            native_core::wood::Planks::ALL.into_iter().any(|wood| {
                wood.id()
                    .strip_prefix("minecraft:")
                    .and_then(|id| id.strip_suffix("_planks"))
                    == Some(family)
            })
        });
    if gate {
        ensure!(
            neighbor.properties.len() == 4
                && ["in_wall", "open", "powered"].iter().all(|key| matches!(
                    neighbor.properties.get(*key).map(String::as_str),
                    Some("true" | "false")
                )),
            "invalid fence gate state"
        );
        let gate_x = match neighbor.properties.get("facing").map(String::as_str) {
            Some("east" | "west") => true,
            Some("north" | "south") => false,
            _ => anyhow::bail!("invalid fence gate facing"),
        };
        return Ok(Some(gate_x != (direction[0] != 0)));
    }
    Ok(None)
}

pub(crate) fn fence_connection(
    tags: &native_resources::ore_feature::OreBlockTags,
    state: &BlockState,
    neighbor: &BlockState,
    direction: [i32; 3],
) -> Result<bool> {
    use native_resources::packs::ResourceId;
    let fences = ResourceId::parse("minecraft:fences")?;
    let wooden = ResourceId::parse("minecraft:wooden_fences")?;
    let shulkers = ResourceId::parse("minecraft:shulker_boxes")?;
    if tags.contains(&fences, &neighbor.name)?
        && tags.contains(&wooden, &neighbor.name)? == tags.contains(&wooden, &state.name)?
    {
        return Ok(true);
    }
    if let Some(connected) = fence_gate_connection(neighbor, direction)? {
        return Ok(connected);
    }
    if super::ore::generation_rail_state(neighbor) {
        return Ok(false);
    }
    if neighbor.name == "minecraft:cobweb" && neighbor.properties.is_empty() {
        return Ok(false);
    }
    let except = leaf_distance(neighbor)?.is_some()
        || matches!(
            neighbor.name.as_str(),
            "minecraft:barrier"
                | "minecraft:carved_pumpkin"
                | "minecraft:jack_o_lantern"
                | "minecraft:melon"
                | "minecraft:pumpkin"
        )
        || tags.contains(&shulkers, &neighbor.name)?;
    if except {
        return Ok(false);
    }
    if neighbor.properties.is_empty()
        && matches!(
            neighbor.name.as_str(),
            "minecraft:sulfur"
                | "minecraft:cinnabar"
                | "minecraft:calcite"
                | "minecraft:smooth_basalt"
                | "minecraft:amethyst_block"
                | "minecraft:budding_amethyst"
                | "minecraft:spawner"
        )
    {
        return Ok(true);
    }
    let face = glam::IVec3::new(-direction[0], -direction[1], -direction[2]);
    native_world::collision::button_support_face(neighbor, face)
        .with_context(|| format!("unsupported fence neighbor support: {}", neighbor.name))
}

fn wall_connection(
    tags: &native_resources::ore_feature::OreBlockTags,
    neighbor: &BlockState,
    direction: [i32; 3],
) -> Result<bool> {
    use native_resources::packs::ResourceId;
    let wall = native_world::wall::Wall::from_state(neighbor);
    let pane = native_world::collision::pane_waterlogged(neighbor);
    let gate = fence_gate_connection(neighbor, direction)?;
    let liquid = liquid_state(neighbor)?;
    let shape = native_world::collision::block_shape(neighbor);
    let except_kind = matches!(
        neighbor.name.as_str(),
        "minecraft:barrier"
            | "minecraft:carved_pumpkin"
            | "minecraft:jack_o_lantern"
            | "minecraft:melon"
            | "minecraft:pumpkin"
    );
    let plain_exception = neighbor.properties.is_empty()
        && matches!(
            neighbor.name.as_str(),
            "minecraft:barrier" | "minecraft:melon" | "minecraft:pumpkin"
        );
    ensure!(
        wall.is_some()
            || pane.is_some()
            || gate.is_some()
            || liquid.is_some()
            || shape.is_some()
            || plain_exception
            || (neighbor.properties.is_empty() && inert_generated_full_cube(&neighbor.name)),
        "unsupported wall neighbor state: {neighbor:?}"
    );
    if tags.contains(&ResourceId::parse("minecraft:walls")?, &neighbor.name)? {
        return Ok(true);
    }
    if pane.is_some() {
        return Ok(true);
    }
    if let Some(connected) = gate {
        return Ok(connected);
    }
    if wall.is_some() {
        return Ok(false);
    }
    let except = leaf_distance(neighbor)?.is_some()
        || except_kind
        || tags.contains(
            &ResourceId::parse("minecraft:shulker_boxes")?,
            &neighbor.name,
        )?;
    if except || liquid.is_some() {
        return Ok(false);
    }
    if neighbor.properties.is_empty() && inert_generated_full_cube(&neighbor.name) {
        return Ok(true);
    }
    let face = glam::IVec3::new(-direction[0], -direction[1], -direction[2]);
    native_world::collision::button_support_face(neighbor, face)
        .with_context(|| format!("unsupported wall neighbor support: {}", neighbor.name))
}

/// Compute a wall shape after one neighbor change. Scheduling and cascading
/// writes remain the caller's responsibility.
pub(crate) fn wall_shape_after_neighbor(
    tags: &native_resources::ore_feature::OreBlockTags,
    state: &BlockState,
    direction: [i32; 3],
    neighbor: &BlockState,
    above: &BlockState,
    above_pos: [i32; 3],
) -> Result<BlockState> {
    use native_world::wall::{Above, Side, Wall};
    let wall = Wall::from_state(state).context("invalid wall state")?;
    if direction == [0, -1, 0] {
        return Ok(state.clone());
    }
    let changed = match direction {
        [0, 0, -1] => Some(0),
        [1, 0, 0] => Some(1),
        [0, 0, 1] => Some(2),
        [-1, 0, 0] => Some(3),
        [0, 1, 0] => None,
        _ => bail!("invalid wall update direction"),
    };
    let mut connected = wall.shape.sides.map(|side| side != Side::None);
    if let Some(index) = changed {
        connected[index] = wall_connection(tags, neighbor, direction)?;
    }
    let boxes = if supported_speleothem(above) {
        native_world::collision::positioned_speleothem_shape(
            above,
            glam::IVec3::from_array(above_pos),
        )
        .map(<[_]>::to_vec)
    } else {
        native_world::collision::block_shape(above)
    }
    .or_else(|| {
        (above.properties.is_empty() && inert_generated_full_cube(&above.name)).then(|| {
            vec![native_world::collision::Aabb {
                min: glam::Vec3::ZERO,
                max: glam::Vec3::ONE,
            }]
        })
    })
    .with_context(|| format!("unsupported collision above wall: {above:?}"))?;
    let post_override = tags.contains(
        &native_resources::packs::ResourceId::parse("minecraft:wall_post_override")?,
        &above.name,
    )?;
    let top = Above::from_collision(
        &boxes,
        Wall::from_state(above).is_some_and(|value| value.shape.up),
        post_override,
    );
    let shape = native_world::wall::shape(connected, top);
    let mut next = state.clone();
    for (name, side) in ["north", "east", "south", "west"]
        .into_iter()
        .zip(shape.sides)
    {
        next.properties.insert(
            name.into(),
            match side {
                Side::None => "none",
                Side::Low => "low",
                Side::Tall => "tall",
            }
            .into(),
        );
    }
    next.properties.insert("up".into(), shape.up.to_string());
    Ok(next)
}

impl GeneratedBlockView<'_> {
    fn update_generated_wall_shape(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        direction: [i32; 3],
        neighbor: &BlockState,
    ) -> Result<BlockState> {
        let wall = native_world::wall::Wall::from_state(state).context("invalid wall state")?;
        if wall.waterlogged {
            self.schedule_contained_water(pos)?;
        }
        if direction == [0, -1, 0] {
            return Ok(state.clone());
        }
        let tags = self.wall_tags.context("wall connection tags unavailable")?;
        let above_pos = [pos[0], pos[1].wrapping_add(1), pos[2]];
        let above = if direction == [0, 1, 0] {
            neighbor.clone()
        } else {
            self.read(above_pos)?
        };
        wall_shape_after_neighbor(tags, state, direction, neighbor, &above, above_pos)
    }

    fn speleothem_in_direction(&self, state: &BlockState, direction: &str) -> Result<bool> {
        static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
            std::sync::OnceLock::new();
        let tag = TAG.get_or_init(|| {
            native_resources::packs::ResourceId::parse("minecraft:speleothems")
                .expect("static tag identifier")
        });
        if !self
            .speleothem_tags
            .context("speleothem block tags unavailable")?
            .contains(tag, &state.name)?
        {
            return Ok(false);
        }
        let actual = state
            .properties
            .get("vertical_direction")
            .context("tagged speleothem has no vertical direction")?;
        ensure!(
            matches!(actual.as_str(), "up" | "down"),
            "invalid speleothem direction"
        );
        Ok(actual == direction)
    }

    fn slab(&self, state: &BlockState) -> Option<(bool, bool)> {
        if !state.name.starts_with("minecraft:")
            || !state.name.ends_with("_slab")
            || self.heightmap_tags?.for_block(&state.name).is_err()
            || native_world::collision::slab_stair_solid(state) != Some(true)
        {
            return None;
        }
        let top = match state.properties.get("type")?.as_str() {
            "top" => true,
            "bottom" => false,
            _ => return None,
        };
        Some((top, state.properties.get("waterlogged")? == "true"))
    }

    fn stair(&self, state: &BlockState) -> Option<(u8, bool)> {
        if !state.name.starts_with("minecraft:")
            || !state.name.ends_with("_stairs")
            || self.heightmap_tags?.for_block(&state.name).is_err()
            || native_world::collision::slab_stair_solid(state) != Some(true)
        {
            return None;
        }
        let shape = native_world::collision::block_shape(state)?;
        Some((
            native_world::fluid_sim::octants(&shape)?,
            state.properties.get("waterlogged")? == "true",
        ))
    }

    fn read(&self, pos: [i32; 3]) -> Result<BlockState> {
        if !(self.min_y..self.max_y).contains(&pos[1]) {
            return Ok(BlockState {
                name: "minecraft:void_air".into(),
                properties: Default::default(),
            });
        }
        let chunk = ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        self.read_chunks.borrow_mut().insert(chunk);
        if self.ticks.chunk(chunk).is_none() {
            return Err(MissingPostprocessingChunk(chunk).into());
        }
        self.world
            .block(pos[0], pos[1], pos[2])
            .cloned()
            .context("generated postprocessing block is missing")
    }

    fn fluid_cell(&self, pos: glam::IVec3) -> native_world::fluid_sim::Cell {
        use native_world::fluid_sim::Cell;
        let Ok(state) = self.read(pos.to_array()) else {
            return Cell::Unknown;
        };
        self.fluid_cell_from_state(&state, pos)
    }

    fn fluid_cell_from_state(
        &self,
        state: &BlockState,
        pos: glam::IVec3,
    ) -> native_world::fluid_sim::Cell {
        use native_world::fluid_sim::Cell;
        if let Some(cell) = native_world::fluid_sim::speleothem_cell(state, pos) {
            return cell;
        }
        if let Some((facing, waterlogged)) = ladder_state(state) {
            return Cell::Ladder {
                facing,
                waterlogged,
            };
        }
        if native_world::collision::fence_waterlogged(state) == Some(true) {
            return Cell::FenceWater(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            });
        }
        if native_world::collision::fence_waterlogged(state) == Some(false) {
            return Cell::FenceDry;
        }
        if let Some(wall) = native_world::wall::Wall::from_state(state) {
            return if wall.waterlogged {
                Cell::FenceWater(native_world::fluid::FluidState {
                    kind: native_world::fluid::FluidKind::Water,
                    amount: 8,
                    source: true,
                    falling: false,
                })
            } else {
                Cell::FenceDry
            };
        }
        if super::ore::valid_lichen(state) {
            return if state.properties["waterlogged"] == "true" {
                Cell::OpenWater(native_world::fluid::FluidState {
                    kind: native_world::fluid::FluidKind::Water,
                    amount: 8,
                    source: true,
                    falling: false,
                })
            } else {
                Cell::OpenDry
            };
        }
        if short_seagrass(state)
            || tall_seagrass_state(state)
            || super::ore::valid_generated_kelp(state)
        {
            return Cell::OpenWater(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            });
        }
        if bubble_column_drag(state).is_some() {
            return Cell::BubbleWater(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            });
        }
        if let Some((top, waterlogged)) = self.slab(state) {
            return Cell::Slab { top, waterlogged };
        }
        if let Some((voxels, waterlogged)) = self.stair(state) {
            return Cell::Stairs {
                voxels,
                waterlogged,
            };
        }
        if leaf_distance(state).ok().flatten().is_some()
            && state
                .properties
                .get("waterlogged")
                .is_some_and(|value| value == "true")
        {
            return Cell::GrateWater(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            });
        }
        if matches!(state.name.as_str(), "minecraft:water" | "minecraft:lava") {
            return liquid_state(state)
                .ok()
                .flatten()
                .map_or(Cell::Unknown, Cell::Fluid);
        }
        if inert_generated_pillar(state)
            || snowy_fluid_barrier(state)
            || super::generated_potent_sulfur::is_valid_state(state)
        {
            return Cell::Solid;
        }
        if !state.properties.is_empty() {
            return Cell::Unknown;
        }
        match state.name.as_str() {
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air" => Cell::Air,
            "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel" => Cell::Solid,
            name if inert_generated_full_cube(name) => Cell::Solid,
            _ => Cell::Unknown,
        }
    }

    fn fluid_cell_for_spread(&self, pos: glam::IVec3) -> native_world::fluid_sim::Cell {
        use native_world::{fluid::FluidKind, fluid_sim::Cell};
        let cell = self.fluid_cell(pos);
        match cell {
            Cell::Unknown => {
                let Ok(state) = self.read(pos.to_array()) else {
                    return Cell::Unknown;
                };
                if state.name == "minecraft:short_grass"
                    && state.properties.is_empty()
                    && self
                        .washed_blocks
                        .is_some_and(|tags| tags.contains(&state.name))
                {
                    Cell::Air
                } else {
                    Cell::Unknown
                }
            }
            Cell::Fluid(fluid) if fluid.kind == FluidKind::Lava => {
                if self.lava_rules.is_some()
                    && self.water_fluids.is_some_and(|tags| {
                        tags.contains("minecraft:water")
                            && tags.contains("minecraft:flowing_water")
                            && !tags.contains("minecraft:empty")
                            && !tags.contains("minecraft:lava")
                            && !tags.contains("minecraft:flowing_lava")
                    })
                    && self.lava_fluids.is_some_and(|tags| {
                        tags.contains("minecraft:lava")
                            && tags.contains("minecraft:flowing_lava")
                            && !tags.contains("minecraft:water")
                            && !tags.contains("minecraft:flowing_water")
                    })
                {
                    cell
                } else {
                    Cell::Unknown
                }
            }
            Cell::Air | Cell::Fluid(_) => {
                let Ok(state) = self.read(pos.to_array()) else {
                    return Cell::Unknown;
                };
                if !self
                    .washed_blocks
                    .is_some_and(|tags| tags.contains(&state.name))
                {
                    return Cell::Unknown;
                }
                cell
            }
            _ => cell,
        }
    }

    fn tick_generated_fluid(
        &mut self,
        pos: [i32; 3],
        fluid: native_world::fluid::FluidState,
    ) -> Result<()> {
        use native_world::{
            fluid::FluidKind,
            fluid_sim::{Cell, Settings, try_tick},
        };
        // A source enclosed on the bottom and all four sides cannot flow,
        // regardless of gamerules or the dimension's lava speed.
        if fluid.source
            && pos
                .iter()
                .all(|value| value.checked_sub(6).is_some() && value.checked_add(6).is_some())
            && self
                .fluid_cell(glam::IVec3::from_array(pos))
                .contained_fluid()
                == Some(fluid)
            && [[0, -1, 0], [-1, 0, 0], [1, 0, 0], [0, 0, -1], [0, 0, 1]]
                .into_iter()
                .all(|delta| {
                    self.fluid_cell(glam::IVec3::new(
                        pos[0] + delta[0],
                        pos[1] + delta[1],
                        pos[2] + delta[2],
                    )) == Cell::Solid
                })
        {
            return Ok(());
        }
        // Unknown rules must yield the same plan for both possible values.
        // Water's delay is fixed and never samples lava's delay RNG.
        let mut planned = None;
        for converts in [false, true] {
            if fluid.kind == FluidKind::Water
                && self
                    .water_source_conversion
                    .is_some_and(|rule| rule != converts)
            {
                continue;
            }
            if fluid.kind == FluidKind::Lava
                && self
                    .lava_rules
                    .is_some_and(|rules| rules.source_conversion != converts)
            {
                continue;
            }
            for fast_lava in [false, true] {
                if fluid.kind == FluidKind::Water && fast_lava {
                    continue;
                }
                if fluid.kind == FluidKind::Lava
                    && self
                        .lava_rules
                        .is_some_and(|rules| rules.fast_lava != fast_lava)
                {
                    continue;
                }
                let settings = Settings {
                    water_source_conversion: converts,
                    lava_source_conversion: converts,
                    fast_lava,
                };
                let changes = try_tick(
                    &|p| match self.fluid_cell(p) {
                        Cell::Unknown if fluid.kind == FluidKind::Lava => {
                            self.lava_cell_for_spread(p)
                        }
                        Cell::Unknown if fluid.kind == FluidKind::Water => {
                            let Ok(state) = self.read(p.to_array()) else {
                                return Cell::Unknown;
                            };
                            if state.name == "minecraft:short_grass" && state.properties.is_empty() {
                                self.fluid_cell_for_spread(p)
                            } else {
                                Cell::Unknown
                            }
                        }
                        cell => cell,
                    },
                    glam::IVec3::from_array(pos),
                    fluid,
                    settings,
                )
                .map_err(|error| self.fluid_incomplete_error(error, "generated fluid tick"))?;
                if let Some(previous) = &planned {
                    ensure!(
                        *previous == changes,
                        "generated fluid tick depends on unavailable settings"
                    );
                } else {
                    planned = Some(changes);
                }
            }
        }
        let planned = planned.context("fluid settings were not evaluated")?;
        if planned.is_empty() {
            return Ok(());
        }
        use native_world::fluid_sim::ChangedBlock;
        if fluid.kind == FluidKind::Lava
            && !fluid.source
            && self.lava_rules.is_none()
            && planned.len() == 1
            && planned[0].position == glam::IVec3::from_array(pos)
            && matches!(planned[0].block, ChangedBlock::Air)
        {
            return self.remove_exhausted_lava(pos, fluid);
        }
        if fluid.kind == FluidKind::Lava {
            return self.tick_generated_lava(pos, fluid, &planned);
        }
        ensure!(
            fluid.kind == FluidKind::Water,
            "generated lava callbacks are unsupported"
        );
        let origin = glam::IVec3::from_array(pos);
        for converts in [false, true] {
            if self
                .water_source_conversion
                .is_some_and(|rule| rule != converts)
            {
                continue;
            }
            let settings = Settings {
                water_source_conversion: converts,
                ..Settings::default()
            };
            let strict = try_tick(&|p| self.fluid_cell_for_spread(p), origin, fluid, settings)
                .map_err(|error| self.fluid_incomplete_error(error, "generated water path"))?;
            ensure!(
                strict == planned,
                "water path differs under active replacement tags"
            );
        }
        for change in &planned {
            let direction = change.position - origin;
            if direction == glam::IVec3::ZERO {
                ensure!(
                    !fluid.source
                        && (matches!(change.block, ChangedBlock::Air)
                            || matches!(change.block, ChangedBlock::Fluid(next)
                            if next.kind == FluidKind::Water && (1..=8).contains(&next.amount)
                                && (!next.source || (next.amount == 8 && !next.falling)))),
                    "unsupported generated water origin update"
                );
                continue;
            }
            let valid_direction = direction == glam::IVec3::NEG_Y
                || [
                    glam::IVec3::NEG_X,
                    glam::IVec3::X,
                    glam::IVec3::NEG_Z,
                    glam::IVec3::Z,
                ]
                .contains(&direction);
            let valid_target = match change.block {
                ChangedBlock::Fluid(next) => {
                    matches!(self.fluid_cell_for_spread(change.position), Cell::Air)
                        && next.kind == FluidKind::Water
                        && ((direction == glam::IVec3::NEG_Y
                            && !next.source
                            && next.falling
                            && next.amount == 8)
                            || (direction != glam::IVec3::NEG_Y
                                && ((!next.source && next.falling && next.amount == 8)
                                    || (!next.falling
                                        && ((next.source && next.amount == 8)
                                            || (!next.source && (1..=7).contains(&next.amount)))))))
                }
                ChangedBlock::WaterloggedSlab { top } => matches!(
                    self.fluid_cell_for_spread(change.position),
                    Cell::Slab { top: actual, waterlogged: false } if actual == top
                ),
                ChangedBlock::WaterloggedStairs { voxels } => matches!(
                    self.fluid_cell_for_spread(change.position),
                    Cell::Stairs { voxels: actual, waterlogged: false } if actual == voxels
                ),
                ChangedBlock::WaterloggedFence => {
                    matches!(self.fluid_cell_for_spread(change.position), Cell::FenceDry)
                }
                ChangedBlock::WaterloggedOpen => {
                    matches!(self.fluid_cell_for_spread(change.position), Cell::OpenDry)
                }
                ChangedBlock::WaterloggedSpeleothem { faces } => matches!(
                    self.fluid_cell_for_spread(change.position),
                    Cell::Speleothem { faces: actual, waterlogged: false } if actual == faces
                ),
                ChangedBlock::WaterloggedLadder { facing } => matches!(
                    self.fluid_cell_for_spread(change.position),
                    Cell::Ladder { facing: actual, waterlogged: false } if actual == facing
                ),
                _ => false,
            };
            ensure!(
                valid_direction && valid_target,
                "generated fluid tick requires unsupported block callbacks: {change:?}"
            );
        }
        let settings = Settings {
            water_source_conversion: self.water_source_conversion.unwrap_or(true),
            ..Settings::default()
        };
        let mut live = GeneratedWaterTick {
            view: self,
            origin: glam::IVec3::from_array(pos),
        };
        let result = native_world::fluid_sim::tick_live(
            &mut live,
            glam::IVec3::from_array(pos),
            fluid,
            settings,
        );
        match result {
            Ok(()) => {}
            Err(native_world::fluid_sim::LiveTickError::World(error)) => {
                return Err(error.context("generated water tick failed"));
            }
            Err(native_world::fluid_sim::LiveTickError::Incomplete(error)) => {
                return Err(live
                    .view
                    .fluid_incomplete_error(error, "generated water tick"));
            }
        }
        Ok(())
    }

    fn lava_cell_for_spread(&self, pos: glam::IVec3) -> native_world::fluid_sim::Cell {
        use native_world::{fluid::FluidKind, fluid_sim::Cell};
        let tagged_water = || {
            self.water_fluids.is_some_and(|tags| {
                tags.contains("minecraft:water")
                    && tags.contains("minecraft:flowing_water")
                    && !tags.contains("minecraft:empty")
                    && !tags.contains("minecraft:lava")
                    && !tags.contains("minecraft:flowing_lava")
            }) && self.lava_fluids.is_some_and(|tags| {
                tags.contains("minecraft:lava")
                    && tags.contains("minecraft:flowing_lava")
                    && !tags.contains("minecraft:water")
                    && !tags.contains("minecraft:flowing_water")
                    && !tags.contains("minecraft:empty")
            })
        };
        match self.fluid_cell(pos) {
            Cell::Air => Cell::Air,
            Cell::Solid => {
                if self
                    .read(pos.to_array())
                    .is_ok_and(|state| super::generated_potent_sulfur::is_valid_state(&state))
                {
                    Cell::Unknown
                } else {
                    Cell::Solid
                }
            }
            cell @ (Cell::Slab {
                waterlogged: false, ..
            }
            | Cell::Stairs {
                waterlogged: false, ..
            }
            | Cell::Ladder {
                waterlogged: false, ..
            }
            | Cell::Speleothem {
                waterlogged: false, ..
            }
            | Cell::FenceDry
            | Cell::OpenDry) => cell,
            Cell::Fluid(fluid) if fluid.kind == FluidKind::Lava => Cell::Fluid(fluid),
            Cell::Fluid(fluid) if fluid.kind == FluidKind::Water && tagged_water() => {
                Cell::Fluid(fluid)
            }
            cell @ (Cell::Slab {
                waterlogged: true, ..
            }
            | Cell::Stairs {
                waterlogged: true, ..
            }
            | Cell::Ladder {
                waterlogged: true, ..
            }
            | Cell::Speleothem {
                waterlogged: true, ..
            }
            | Cell::FenceWater(_)
            | Cell::OpenWater(_)
            | Cell::GrateWater(_))
                if tagged_water() =>
            {
                cell
            }
            Cell::Unknown => {
                if self.read(pos.to_array()).is_ok_and(|state| {
                    leaf_distance(&state).ok().flatten().is_some()
                        && state
                            .properties
                            .get("waterlogged")
                            .is_some_and(|v| v == "false")
                }) {
                    Cell::Solid
                } else {
                    Cell::Unknown
                }
            }
            _ => Cell::Unknown,
        }
    }

    fn lava_shape_neighbor(&self, state: &BlockState) -> bool {
        self.slab(state).is_some()
            || self.stair(state).is_some()
            || native_world::collision::fence_waterlogged(state).is_some()
            || ladder_state(state).is_some()
            || super::ore::valid_lichen(state)
            || leaf_distance(state).ok().flatten().is_some()
            || matches!(supported_postprocessing_block(state), Ok(DryBlock::Falling))
    }

    fn tick_generated_lava(
        &mut self,
        pos: [i32; 3],
        fluid: native_world::fluid::FluidState,
        planned: &[native_world::fluid_sim::Change],
    ) -> Result<()> {
        use native_world::fluid_sim::{ChangedBlock, Settings, try_tick};
        let rules = self
            .lava_rules
            .context("generated lava settings unavailable")?;
        let water = self.water_fluids.context("water fluid tags unavailable")?;
        ensure!(
            !water.contains("minecraft:empty")
                && !water.contains("minecraft:lava")
                && !water.contains("minecraft:flowing_lava"),
            "empty fluid or lava is in the water fluid tag"
        );
        let bubble = self.bubble_tags.context("bubble-column tags unavailable")?;
        ensure!(
            !bubble.can_occupy_fluid("minecraft:lava")
                && !bubble.can_occupy_fluid("minecraft:flowing_lava"),
            "lava can trigger bubble-column callbacks"
        );
        self.lava_fluids.context("lava fluid tags unavailable")?;
        let settings = Settings {
            water_source_conversion: false,
            lava_source_conversion: rules.source_conversion,
            fast_lava: rules.fast_lava,
        };
        let origin = glam::IVec3::from_array(pos);
        let strict = try_tick(&|p| self.lava_cell_for_spread(p), origin, fluid, settings)
            .map_err(|error| self.fluid_incomplete_error(error, "generated lava path"))?;
        ensure!(
            strict == planned,
            "lava path uses unsupported block callbacks"
        );
        for change in planned {
            ensure!(
                matches!(
                    change.block,
                    ChangedBlock::Air
                        | ChangedBlock::Fluid(_)
                        | ChangedBlock::Solid(native_world::fluid_sim::Solidified::Stone)
                ),
                "lava reaction requires unsupported callbacks"
            );
        }
        let mut live = GeneratedLavaTick {
            view: self,
            origin,
            settings,
        };
        match native_world::fluid_sim::tick_live(&mut live, origin, fluid, settings) {
            Ok(()) => Ok(()),
            Err(native_world::fluid_sim::LiveTickError::World(error)) => {
                Err(error.context("generated lava tick failed"))
            }
            Err(native_world::fluid_sim::LiveTickError::Incomplete(error)) => Err(live
                .view
                .fluid_incomplete_error(error, "generated lava tick")),
        }
    }

    fn validate_lava_neighbors(&self, target: glam::IVec3) -> Result<()> {
        for delta in [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
        ] {
            let pos = target + delta;
            let state = self.read(pos.to_array())?;
            if liquid_state(&state)?.is_none() {
                ensure!(
                    matches!(supported_postprocessing_block(&state), Ok(DryBlock::Plain))
                        || self.lava_shape_neighbor(&state),
                    "lava requires unsupported neighbor callbacks"
                );
            }
        }
        Ok(())
    }

    fn update_lava_shape_neighbor(
        &mut self,
        pos: glam::IVec3,
        state: &BlockState,
        changed_pos: glam::IVec3,
        changed: &BlockState,
        depth: usize,
    ) -> Result<()> {
        ensure!(
            depth > 0 && self.lava_shape_neighbor(state),
            "unsupported lava neighbor shape"
        );
        let direction = changed_pos - pos;
        let updated = self.update_shape(
            pos.to_array(),
            state,
            direction.to_array(),
            changed_pos.to_array(),
            changed,
        )?;
        if updated == *state {
            return Ok(());
        }
        if ladder_state(state).is_some() {
            self.destroy_ladder(pos.to_array(), state, depth - 1)?;
        } else if super::ore::valid_lichen(state) {
            self.update_water_lichen(pos.to_array(), &updated, depth - 1)?;
        } else {
            self.write_postprocessed_state(pos.to_array(), state, &updated)?;
            self.update_water_shape_neighbors(pos.to_array(), &updated, depth - 1)?;
        }
        Ok(())
    }

    /// Lava flowing down into an ordinary water block creates stone. The
    /// completed fizz event remains available to the caller for delivery.
    fn lava_turn_water_to_stone(&mut self, target: glam::IVec3, delay: u64) -> Result<()> {
        use native_world::fluid::FluidKind;
        let old = self.read(target.to_array())?;
        ensure!(
            liquid_state(&old)?.is_some_and(|fluid| fluid.kind == FluidKind::Water),
            "lava target is not ordinary water"
        );
        self.solidify_lava_or_water(target, &old, "minecraft:stone", delay, 512)
    }

    /// Apply LiquidBlock.shouldSpreadLiquid with active fluid tags.
    fn react_generated_lava(&mut self, pos: glam::IVec3, delay: u64, depth: usize) -> Result<bool> {
        use native_world::{
            fluid::FluidKind,
            fluid_sim::{self, LavaNeighbor, Solidified},
        };
        ensure!(depth > 0, "lava reaction update depth exceeded");
        let state = self.read(pos.to_array())?;
        let lava = liquid_state(&state)?.context("lava reaction origin has no fluid")?;
        ensure!(
            lava.kind == FluidKind::Lava,
            "lava reaction origin is not lava"
        );
        let lava_tags = self.lava_fluids.context("lava fluid tags unavailable")?;
        // LiquidBlock's registered fluid is the source lava object even when
        // the current block state contains flowing lava.
        if !lava_tags.contains("minecraft:lava") {
            return Ok(false);
        }
        let water_tags = self.water_fluids.context("water fluid tags unavailable")?;
        ensure!(
            !water_tags.contains("minecraft:empty")
                && !water_tags.contains("minecraft:lava")
                && !water_tags.contains("minecraft:flowing_lava"),
            "unsupported water fluid tags"
        );
        let mut neighbors = [(glam::IVec3::ZERO, LavaNeighbor::Other); 6];
        for (index, delta) in [
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
            glam::IVec3::NEG_X,
            glam::IVec3::X,
        ]
        .into_iter()
        .enumerate()
        {
            let p = pos + delta;
            let state = self.read(p.to_array())?;
            let contained = self.fluid_cell_from_state(&state, p).contained_fluid();
            let kind = if let Some(fluid) = contained {
                let id = match (fluid.kind, fluid.source) {
                    (FluidKind::Water, true) => "minecraft:water",
                    (FluidKind::Water, false) => "minecraft:flowing_water",
                    (FluidKind::Lava, true) => "minecraft:lava",
                    (FluidKind::Lava, false) => "minecraft:flowing_lava",
                };
                if water_tags.contains(id) {
                    LavaNeighbor::Water
                } else {
                    LavaNeighbor::Other
                }
            } else {
                ensure!(
                    matches!(supported_postprocessing_block(&state), Ok(DryBlock::Plain))
                        || self.lava_shape_neighbor(&state),
                    "lava reaction encounters unsupported neighbor"
                );
                match state.name.as_str() {
                    "minecraft:blue_ice" => LavaNeighbor::BlueIce,
                    "minecraft:soul_soil" => LavaNeighbor::SoulSoil,
                    _ => LavaNeighbor::Other,
                }
            };
            neighbors[index] = (p, kind);
        }
        let reaction = fluid_sim::lava_reaction(
            &|p| {
                neighbors
                    .iter()
                    .find_map(|(position, kind)| (*position == p).then_some(*kind))
                    .unwrap_or(LavaNeighbor::Other)
            },
            pos,
            lava,
        );
        let Some(reaction) = reaction else {
            return Ok(false);
        };
        let name = match reaction {
            Solidified::Obsidian => "minecraft:obsidian",
            Solidified::Cobblestone => "minecraft:cobblestone",
            Solidified::Basalt => "minecraft:basalt",
            Solidified::Stone => unreachable!("stone is produced by downward lava spread"),
        };
        self.solidify_lava_or_water(pos, &state, name, delay, depth - 1)?;
        Ok(true)
    }

    fn solidify_lava_or_water(
        &mut self,
        target: glam::IVec3,
        old: &BlockState,
        name: &str,
        delay: u64,
        depth: usize,
    ) -> Result<()> {
        use native_world::fluid::FluidKind;
        ensure!(depth > 0, "lava reaction update depth exceeded");
        let directions = [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
        ];
        self.validate_lava_neighbors(target)?;
        let solid = BlockState {
            name: name.into(),
            properties: if name == "minecraft:basalt" {
                BTreeMap::from([("axis".into(), "y".into())])
            } else {
                BTreeMap::new()
            },
        };
        self.write_postprocessed_state(target.to_array(), old, &solid)?;
        for delta in directions {
            let pos = target + delta;
            let state = self.read(pos.to_array())?;
            if let Some(fluid) = liquid_state(&state)? {
                match fluid.kind {
                    FluidKind::Lava => {
                        if !self.react_generated_lava(pos, delay, depth - 1)? {
                            self.schedule_lava(pos, fluid, delay)?;
                        }
                    }
                    FluidKind::Water => {
                        let lava_tags = self.lava_fluids.context("lava fluid tags unavailable")?;
                        ensure!(
                            !lava_tags.contains("minecraft:water")
                                && !lava_tags.contains("minecraft:flowing_water"),
                            "water uses unsupported lava callbacks"
                        );
                        self.schedule_water(pos.to_array(), &state)?;
                        self.schedule_water_bubble(pos.to_array(), &state)?;
                    }
                }
            }
        }
        for delta in [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
        ] {
            let pos = target + delta;
            let state = self.read(pos.to_array())?;
            if let Some(fluid) = liquid_state(&state)? {
                if fluid.source {
                    match fluid.kind {
                        FluidKind::Lava => self.schedule_lava(pos, fluid, delay)?,
                        FluidKind::Water => {
                            self.schedule_water(pos.to_array(), &state)?;
                            if delta == glam::IVec3::Y {
                                let tags =
                                    self.bubble_tags.context("bubble-column tags unavailable")?;
                                if tags.can_occupy_fluid("minecraft:water")
                                    && tags.enables(&solid.name)
                                {
                                    ensure!(
                                        self.ticks.schedule(
                                            TickRegistry::Block,
                                            "minecraft:water",
                                            pos.to_array(),
                                            20,
                                            0
                                        )? != ScheduleOutcome::MissingChunk,
                                        "bubble tick container is missing"
                                    );
                                }
                            }
                        }
                    }
                }
            } else if self.lava_shape_neighbor(&state) {
                self.update_lava_shape_neighbor(pos, &state, target, &solid, depth - 1)?;
            }
        }
        self.lava_fizz.push(BlockPosition {
            x: target.x,
            y: target.y,
            z: target.z,
        });
        Ok(())
    }

    fn schedule_lava(
        &mut self,
        pos: glam::IVec3,
        fluid: native_world::fluid::FluidState,
        delay: u64,
    ) -> Result<()> {
        use native_world::fluid::FluidKind;
        ensure!(fluid.kind == FluidKind::Lava, "scheduled fluid is not lava");
        let id = if fluid.source {
            "minecraft:lava"
        } else {
            "minecraft:flowing_lava"
        };
        let delay = i32::try_from(delay).context("lava delay is out of range")?;
        ensure!(
            self.ticks
                .schedule(TickRegistry::Fluid, id, pos.to_array(), delay, 0)?
                != ScheduleOutcome::MissingChunk,
            "lava tick container is missing"
        );
        Ok(())
    }

    fn apply_lava_change(
        &mut self,
        target: glam::IVec3,
        next: Option<native_world::fluid::FluidState>,
        delay: u64,
    ) -> Result<()> {
        use native_world::fluid::FluidKind;
        let old = self.read(target.to_array())?;
        let old_air = matches!(
            old.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ) && old.properties.is_empty();
        ensure!(
            old_air || liquid_state(&old)?.is_some_and(|fluid| fluid.kind == FluidKind::Lava),
            "lava replacement requires unsupported callbacks"
        );
        if let Some(fluid) = next {
            ensure!(
                fluid.kind == FluidKind::Lava
                    && (1..=8).contains(&fluid.amount)
                    && (!fluid.source || (fluid.amount == 8 && !fluid.falling)),
                "invalid lava state"
            );
        }
        let next_state = match next {
            Some(fluid) => BlockState {
                name: "minecraft:lava".into(),
                properties: BTreeMap::from([(
                    "level".into(),
                    (8 - fluid.amount + if fluid.falling { 8 } else { 0 }).to_string(),
                )]),
            },
            None => BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            },
        };
        self.validate_lava_neighbors(target)?;
        let directions = [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
        ];
        for delta in directions {
            let p = target + delta;
            if liquid_state(&self.read(p.to_array())?)?.is_some() {
                self.validate_lava_neighbors(p)?;
            }
        }
        self.write_postprocessed_state(target.to_array(), &old, &next_state)?;
        if let Some(fluid) = next {
            if !self.react_generated_lava(target, delay, 512)? {
                self.schedule_lava(target, fluid, delay)?;
            }
        }
        for delta in directions {
            let p = target + delta;
            let state = self.read(p.to_array())?;
            if let Some(fluid) = liquid_state(&state)? {
                match fluid.kind {
                    FluidKind::Lava => {
                        if !self.react_generated_lava(p, delay, 512)? {
                            self.schedule_lava(p, fluid, delay)?;
                        }
                    }
                    FluidKind::Water => {
                        let lava_tags = self.lava_fluids.context("lava fluid tags unavailable")?;
                        ensure!(
                            !lava_tags.contains("minecraft:water")
                                && !lava_tags.contains("minecraft:flowing_water"),
                            "water uses unsupported lava callbacks"
                        );
                        self.schedule_water(p.to_array(), &state)?;
                        self.schedule_water_bubble(p.to_array(), &state)?;
                    }
                }
            }
        }
        for delta in [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
        ] {
            let p = target + delta;
            let state = self.read(p.to_array())?;
            if let Some(fluid) = liquid_state(&state)? {
                if fluid.source || next.is_some_and(|value| value.source) {
                    match fluid.kind {
                        FluidKind::Lava => self.schedule_lava(p, fluid, delay)?,
                        FluidKind::Water => {
                            self.schedule_water(p.to_array(), &state)?;
                            if delta == glam::IVec3::Y && fluid.source {
                                let tags =
                                    self.bubble_tags.context("bubble-column tags unavailable")?;
                                if tags.can_occupy_fluid("minecraft:water")
                                    && tags.enables(&next_state.name)
                                {
                                    ensure!(
                                        self.ticks.schedule(
                                            TickRegistry::Block,
                                            "minecraft:water",
                                            p.to_array(),
                                            20,
                                            0
                                        )? != ScheduleOutcome::MissingChunk,
                                        "bubble tick container is missing"
                                    );
                                }
                            }
                        }
                    }
                }
            } else if self.lava_shape_neighbor(&state) {
                self.update_lava_shape_neighbor(p, &state, target, &next_state, 511)?;
            }
        }
        Ok(())
    }

    /// A flowing lava block with no incoming fluid disappears before spreading.
    fn remove_exhausted_lava(
        &mut self,
        pos: [i32; 3],
        fluid: native_world::fluid::FluidState,
    ) -> Result<()> {
        let old = self.read(pos)?;
        ensure!(liquid_state(&old)? == Some(fluid), "lava origin changed");
        let mut has_water_neighbor = false;
        for delta in [
            [-1, 0, 0],
            [1, 0, 0],
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, -1],
            [0, 0, 1],
        ] {
            let neighbor = [pos[0] + delta[0], pos[1] + delta[1], pos[2] + delta[2]];
            let state = self.read(neighbor)?;
            if let Some(other) = liquid_state(&state)? {
                ensure!(
                    other.kind == native_world::fluid::FluidKind::Water,
                    "generated lava settings unavailable"
                );
                has_water_neighbor = true;
            } else {
                ensure!(
                    matches!(
                        supported_postprocessing_block(&state),
                        Ok(DryBlock::Plain | DryBlock::Falling)
                    ) || self.lava_shape_neighbor(&state),
                    "exhausted lava requires unsupported neighbor callbacks"
                );
            }
        }
        if has_water_neighbor {
            let water = self.water_fluids.context("water fluid tags unavailable")?;
            ensure!(
                !water.contains("minecraft:empty")
                    && !water.contains("minecraft:lava")
                    && !water.contains("minecraft:flowing_lava"),
                "empty fluid or lava is in the water fluid tag"
            );
            let bubble = self.bubble_tags.context("bubble-column tags unavailable")?;
            ensure!(
                !bubble.can_occupy_fluid("minecraft:lava")
                    && !bubble.can_occupy_fluid("minecraft:flowing_lava"),
                "lava can trigger bubble-column callbacks"
            );
            // No neighboring lava can be scheduled, so its unknown delay is unused.
            return self.apply_lava_change(glam::IVec3::from_array(pos), None, 0);
        }
        let air = BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        };
        self.write_postprocessed_state(pos, &old, &air)?;
        let target = glam::IVec3::from_array(pos);
        for delta in [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
            glam::IVec3::NEG_Y,
            glam::IVec3::Y,
        ] {
            let neighbor = target + delta;
            let state = self.read(neighbor.to_array())?;
            if self.lava_shape_neighbor(&state) {
                self.update_lava_shape_neighbor(neighbor, &state, target, &air, 511)?;
            }
        }
        Ok(())
    }

    fn fluid_incomplete_error(
        &self,
        error: native_world::fluid_sim::IncompleteTick,
        context: &str,
    ) -> anyhow::Error {
        if let native_world::fluid_sim::IncompleteTick::Unknown(pos) = error {
            match self.read(pos.to_array()) {
                Err(cause) => return cause.context(context.to_owned()),
                Ok(state) => {
                    return anyhow::anyhow!(
                        "{context} is incomplete at {pos:?}: unsupported block state {state:?}"
                    );
                }
            }
        }
        anyhow::anyhow!("{context} is incomplete: {error:?}")
    }

    fn schedule_water(&mut self, pos: [i32; 3], state: &BlockState) -> Result<()> {
        let fluid = liquid_state(state)?.context("water callback has no fluid")?;
        ensure!(
            fluid.kind == native_world::fluid::FluidKind::Water,
            "unsupported fluid callback"
        );
        let id = if fluid.source {
            "minecraft:water"
        } else {
            "minecraft:flowing_water"
        };
        ensure!(
            self.ticks.schedule(TickRegistry::Fluid, id, pos, 5, 0)?
                != ScheduleOutcome::MissingChunk,
            "water tick container is missing"
        );
        Ok(())
    }

    fn schedule_water_bubble(&mut self, pos: [i32; 3], state: &BlockState) -> Result<()> {
        let fluid = liquid_state(state)?.context("water callback has no fluid")?;
        let tags = self.bubble_tags.context("bubble-column tags unavailable")?;
        if fluid.source && tags.can_occupy_fluid("minecraft:water") {
            let support = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
            if tags.enables(&support.name) {
                ensure!(
                    self.ticks
                        .schedule(TickRegistry::Block, "minecraft:water", pos, 20, 0)?
                        != ScheduleOutcome::MissingChunk,
                    "bubble tick container is missing"
                );
            }
        }
        Ok(())
    }

    fn spread_water(
        &mut self,
        target: glam::IVec3,
        fluid: native_world::fluid::FluidState,
    ) -> Result<()> {
        use native_world::fluid_sim::Cell;
        let old = self.read(target.to_array())?;
        if matches!(
            self.fluid_cell(target),
            Cell::Slab {
                waterlogged: false,
                ..
            } | Cell::Stairs {
                waterlogged: false,
                ..
            } | Cell::FenceDry
                | Cell::OpenDry
                | Cell::Speleothem {
                    waterlogged: false,
                    ..
                }
                | Cell::Ladder {
                    waterlogged: false,
                    ..
                }
        ) {
            ensure!(
                fluid.source && !fluid.falling,
                "block requires source water"
            );
            let mut next = old.clone();
            next.properties.insert("waterlogged".into(), "true".into());
            self.apply_water_change(target, &old, &next)?;
            self.schedule_contained_water(target.to_array())?;
            return Ok(());
        }
        let short_grass = old.name == "minecraft:short_grass" && old.properties.is_empty();
        ensure!(matches!(self.fluid_cell(target), Cell::Air) || short_grass,
            "water target is not replaceable air or short grass");
        ensure!(
            self.washed_blocks
                .context("fluid replacement tags unavailable")?
                .contains(&old.name),
            "water target is not tagged as washable"
        );
        let next = BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([(
                "level".into(),
                (8 - fluid.amount + if fluid.falling { 8 } else { 0 }).to_string(),
            )]),
        };
        if short_grass {
            self.block_drops
                .as_mut()
                .context("short grass destruction requires block drops")?
                .drop_water_washed_short_grass(target, &old)?;
        }
        self.apply_water_change(target, &old, &next)
    }

    fn schedule_contained_water(&mut self, pos: [i32; 3]) -> Result<()> {
        ensure!(
            self.ticks
                .schedule(TickRegistry::Fluid, "minecraft:water", pos, 5, 0)?
                != ScheduleOutcome::MissingChunk,
            "contained water tick container is missing"
        );
        Ok(())
    }

    fn apply_water_change(
        &mut self,
        target: glam::IVec3,
        old: &BlockState,
        next: &BlockState,
    ) -> Result<()> {
        self.apply_water_change_with_depth(target, old, next, 512)
    }

    fn apply_water_change_with_depth(
        &mut self,
        target: glam::IVec3,
        old: &BlockState,
        next: &BlockState,
        depth: usize,
    ) -> Result<()> {
        ensure!(depth > 0, "water update depth exceeded");
        use native_world::fluid_sim::Cell;
        let lava_tags = self.lava_fluids.context("lava fluid tags unavailable")?;
        ensure!(
            !lava_tags.contains("minecraft:water")
                && !lava_tags.contains("minecraft:flowing_water"),
            "water uses unsupported lava callbacks"
        );
        let next_fluid = liquid_state(next)?;
        let next_slab = self.slab(next);
        let next_stair = self.stair(next);
        let next_fence = native_world::collision::fence_waterlogged(next);
        let next_wall = native_world::wall::Wall::from_state(next);
        let next_ladder = ladder_state(next);
        let next_lichen =
            super::ore::valid_lichen(next) && next.properties["waterlogged"] == "true";
        let next_speleothem =
            supported_speleothem(next) && next.properties["waterlogged"] == "true";
        let contained_source = next_slab.is_some_and(|(_, wet)| wet)
            || next_stair.is_some_and(|(_, wet)| wet)
            || next_fence == Some(true)
            || next_wall.is_some_and(|wall| wall.waterlogged)
            || next_ladder.is_some_and(|(_, wet)| wet)
            || next_lichen
            || next_speleothem;
        ensure!(
            next_fluid.is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Water)
                || (next.name == "minecraft:air" && next.properties.is_empty())
                || contained_source,
            "unsupported water replacement state"
        );
        let old_air = matches!(
            old.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        );
        ensure!(
            old_air
                || (old.name == "minecraft:short_grass"
                    && old.properties.is_empty()
                    && next_fluid.is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Water))
                || liquid_state(old)?
                    .is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Water)
                || (self.slab(old).is_some_and(|(_, wet)| !wet)
                    && next_slab.is_some_and(|(_, wet)| wet))
                || (self.stair(old).is_some_and(|(_, wet)| !wet)
                    && next_stair.is_some_and(|(_, wet)| wet))
                || (native_world::collision::fence_waterlogged(old) == Some(false)
                    && next_fence == Some(true)
                    && old.name == next.name)
                || (native_world::wall::Wall::from_state(old)
                    .is_some_and(|wall| !wall.waterlogged)
                    && next_wall.is_some_and(|wall| wall.waterlogged)
                    && {
                        let mut expected = old.clone();
                        expected
                            .properties
                            .insert("waterlogged".into(), "true".into());
                        *next == expected
                    })
                || (ladder_state(old)
                    .is_some_and(|(facing, wet)| !wet && next_ladder == Some((facing, true)))
                    && old.name == next.name)
                || (super::ore::valid_lichen(old)
                    && old.properties["waterlogged"] == "false"
                    && next_lichen
                    && {
                        let mut expected = old.clone();
                        expected
                            .properties
                            .insert("waterlogged".into(), "true".into());
                        *next == expected
                    })
                || (supported_speleothem(old)
                    && old.properties["waterlogged"] == "false"
                    && next_speleothem
                    && {
                        let mut expected = old.clone();
                        expected
                            .properties
                            .insert("waterlogged".into(), "true".into());
                        *next == expected
                    })
                || ladder_state(old).is_some_and(|(_, wet)| {
                    if wet {
                        next.name == "minecraft:water"
                            && next_fluid.is_some_and(|fluid| fluid.source)
                    } else {
                        next.name == "minecraft:air" && next.properties.is_empty()
                    }
                })
                || (super::ore::valid_lichen(old)
                    && if old.properties["waterlogged"] == "true" {
                        next.name == "minecraft:water"
                            && next_fluid.is_some_and(|fluid| fluid.source)
                    } else {
                        next.name == "minecraft:air" && next.properties.is_empty()
                    })
                || ((short_seagrass(old) || tall_seagrass_state(old))
                    && next.name == "minecraft:water"
                    && next_fluid.is_some_and(|fluid| fluid.source)),
            "unsupported original water state"
        );
        let directions = [
            [-1, 0, 0],
            [1, 0, 0],
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, -1],
            [0, 0, 1],
        ];
        for d in directions {
            let p = target + glam::IVec3::from_array(d);
            let state = self.read(p.to_array())?;
            ensure!(
                !super::generated_potent_sulfur::is_valid_state(&state),
                "water change needs potent sulfur neighbor callbacks"
            );
            ensure!(
                matches!(
                    self.fluid_cell(p),
                    Cell::Air
                        | Cell::Solid
                        | Cell::Fluid(_)
                        | Cell::BubbleWater(_)
                        | Cell::FenceDry
                        | Cell::FenceWater(_)
                        | Cell::Ladder { .. }
                        | Cell::OpenWater(_)
                        | Cell::OpenDry
                        | Cell::Speleothem { .. }
                        | Cell::Slab { .. }
                        | Cell::Stairs { .. }
                ),
                "unsupported water neighbor callback"
            );
            if liquid_state(&state)?
                .is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Lava)
            {
                self.lava_rules
                    .context("generated lava settings unavailable")?;
            }
        }
        self.write_postprocessed_state(target.to_array(), old, next)?;
        if let Some(fluid) = next_fluid {
            self.schedule_water(target.to_array(), next)?;
            if fluid.source {
                self.schedule_water_bubble(target.to_array(), next)?;
            }
        }
        // Redstone neighbor callbacks precede shape updates.
        for d in directions {
            let p = target + glam::IVec3::from_array(d);
            let state = self.read(p.to_array())?;
            if let Some(fluid) = liquid_state(&state)? {
                match fluid.kind {
                    native_world::fluid::FluidKind::Water => {
                        self.schedule_water(p.to_array(), &state)?;
                        self.schedule_water_bubble(p.to_array(), &state)?;
                    }
                    native_world::fluid::FluidKind::Lava => {
                        let rules = self
                            .lava_rules
                            .context("generated lava settings unavailable")?;
                        let delay = if rules.fast_lava { 10 } else { 30 };
                        if !self.react_generated_lava(p, delay, depth - 1)? {
                            self.schedule_lava(p, fluid, delay)?;
                        }
                    }
                }
            }
        }
        for d in [
            [-1, 0, 0],
            [1, 0, 0],
            [0, 0, -1],
            [0, 0, 1],
            [0, -1, 0],
            [0, 1, 0],
        ] {
            let p = target + glam::IVec3::from_array(d);
            let state = self.read(p.to_array())?;
            if let Some(neighbor_fluid) = liquid_state(&state)? {
                if neighbor_fluid.source
                    || contained_source
                    || next_fluid.is_some_and(|fluid| fluid.source)
                {
                    match neighbor_fluid.kind {
                        native_world::fluid::FluidKind::Water => {
                            self.schedule_water(p.to_array(), &state)?
                        }
                        native_world::fluid::FluidKind::Lava => {
                            let rules = self
                                .lava_rules
                                .context("generated lava settings unavailable")?;
                            self.schedule_lava(
                                p,
                                neighbor_fluid,
                                if rules.fast_lava { 10 } else { 30 },
                            )?;
                        }
                    }
                }
                if neighbor_fluid.kind == native_world::fluid::FluidKind::Water
                    && neighbor_fluid.source
                {
                    let tags = self.bubble_tags.context("bubble-column tags unavailable")?;
                    if d == [0, 1, 0]
                        && tags.can_occupy_fluid("minecraft:water")
                        && tags.enables(&next.name)
                    {
                        ensure!(
                            self.ticks.schedule(
                                TickRegistry::Block,
                                "minecraft:water",
                                p.to_array(),
                                20,
                                0
                            )? != ScheduleOutcome::MissingChunk,
                            "bubble tick container is missing"
                        );
                    }
                }
            } else if ladder_state(&state).is_some() {
                let updated = self.update_shape(
                    p.to_array(),
                    &state,
                    [-d[0], -d[1], -d[2]],
                    target.to_array(),
                    next,
                )?;
                if updated != state {
                    self.destroy_ladder(p.to_array(), &state, depth - 1)?;
                }
            } else if bubble_column_drag(&state).is_some() {
                let direction = [-d[0], -d[1], -d[2]];
                self.update_shape(p.to_array(), &state, direction, target.to_array(), next)?;
            } else if supported_speleothem(&state) {
                let direction = [-d[0], -d[1], -d[2]];
                let updated =
                    self.update_shape(p.to_array(), &state, direction, target.to_array(), next)?;
                if updated != state {
                    self.write_postprocessed_state(p.to_array(), &state, &updated)?;
                    self.update_water_shape_neighbors(p.to_array(), &updated, depth - 1)?;
                }
            } else if native_world::collision::fence_waterlogged(&state).is_some() {
                let direction = [-d[0], -d[1], -d[2]];
                let updated =
                    self.update_shape(p.to_array(), &state, direction, target.to_array(), next)?;
                if updated != state {
                    self.write_postprocessed_state(p.to_array(), &state, &updated)?;
                    self.update_water_shape_neighbors(p.to_array(), &updated, depth - 1)?;
                }
            } else if native_world::wall::Wall::from_state(&state).is_some() {
                let direction = [-d[0], -d[1], -d[2]];
                let updated =
                    self.update_shape(p.to_array(), &state, direction, target.to_array(), next)?;
                if updated != state {
                    self.write_postprocessed_state(p.to_array(), &state, &updated)?;
                    self.update_water_shape_neighbors(p.to_array(), &updated, depth - 1)?;
                }
            } else if d == [0, -1, 0] && snowy_fluid_barrier(&state) {
                let updated =
                    self.update_shape(p.to_array(), &state, [0, 1, 0], target.to_array(), next)?;
                if updated != state {
                    self.write_postprocessed_state(p.to_array(), &state, &updated)?;
                    self.update_water_shape_neighbors(p.to_array(), &updated, depth - 1)?;
                }
            } else if super::ore::valid_lichen(&state) {
                let direction = [-d[0], -d[1], -d[2]];
                let updated =
                    self.update_shape(p.to_array(), &state, direction, target.to_array(), next)?;
                if updated != state {
                    self.update_water_lichen(p.to_array(), &updated, depth - 1)?;
                }
            } else if short_seagrass(&state) || tall_seagrass_state(&state) {
                let direction = [-d[0], -d[1], -d[2]];
                self.update_water_aquatic_vegetation(
                    p.to_array(),
                    &state,
                    direction,
                    target.to_array(),
                    next,
                    depth - 1,
                )?;
            } else if super::ore::valid_generated_kelp(&state) {
                self.update_water_kelp(
                    p.to_array(),
                    &state,
                    [-d[0], -d[1], -d[2]],
                    target.to_array(),
                    next,
                    depth - 1,
                )?;
            } else if self.slab(&state).is_some_and(|(_, wet)| wet)
                || self.stair(&state).is_some_and(|(_, wet)| wet)
            {
                self.schedule_contained_water(p.to_array())?;
            } else if matches!(
                state.name.as_str(),
                "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
            ) {
                ensure!(
                    self.ticks
                        .schedule(TickRegistry::Block, &state.name, p.to_array(), 2, 0)?
                        != ScheduleOutcome::MissingChunk,
                    "falling tick container is missing"
                );
            }
        }
        Ok(())
    }

    fn destroy_ladder(&mut self, pos: [i32; 3], state: &BlockState, depth: usize) -> Result<()> {
        let (_, wet) = ladder_state(state).context("invalid ladder state")?;
        self.destroy_water_contained_block(pos, state, wet, depth)
    }

    fn destroy_water_contained_block(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        wet: bool,
        depth: usize,
    ) -> Result<()> {
        let missing_drops = if ladder_state(state).is_some() {
            "ladder destruction requires block drops"
        } else if short_seagrass(state) {
            "seagrass destruction requires block drops"
        } else if tall_seagrass_state(state) {
            "tall seagrass destruction requires block drops"
        } else {
            "lichen destruction requires block drops"
        };
        self.block_drops
            .as_mut()
            .context(missing_drops)?
            .drop_block(glam::IVec3::from_array(pos), state)?;
        let replacement = if wet {
            BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            }
        } else {
            BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            }
        };
        self.apply_water_change_with_depth(
            glam::IVec3::from_array(pos),
            state,
            &replacement,
            depth,
        )?;
        let block_entities = event_block_entities(
            pos,
            self.ticks.registration_order(),
            self.chunk,
            self.block_entities,
            self.other_block_entities,
        )?;
        let entities = block_entities
            .keys()
            .map(|&chunk| {
                Ok((
                    chunk,
                    self.entity_candidates
                        .get(&chunk)
                        .context("event entity candidate chunk is missing")?
                        .clone(),
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        self.block_drops
            .as_mut()
            .context(missing_drops)?
            .record_destroy_event(
                pos,
                state,
                Arc::clone(self.world),
                self.ticks.registration_order(),
                block_entities,
                entities,
            );
        Ok(())
    }

    /// A shape-update write has Java's flag 2: shape notifications, but no
    /// redstone neighbor notifications. Each nested write runs before the
    /// remaining shape callbacks of the enclosing update.
    fn update_water_shape_neighbors(
        &mut self,
        pos: [i32; 3],
        changed: &BlockState,
        depth: usize,
    ) -> Result<()> {
        use native_world::fluid_sim::Cell;
        ensure!(depth > 0, "water shape update depth exceeded");
        for d in [
            [-1, 0, 0],
            [1, 0, 0],
            [0, 0, -1],
            [0, 0, 1],
            [0, -1, 0],
            [0, 1, 0],
        ] {
            let neighbor = [
                pos[0].wrapping_add(d[0]),
                pos[1].wrapping_add(d[1]),
                pos[2].wrapping_add(d[2]),
            ];
            let state = self.read(neighbor)?;
            ensure!(
                !super::generated_potent_sulfur::is_valid_state(&state),
                "water shape update needs potent sulfur neighbor callbacks"
            );
            let cell = self.fluid_cell(glam::IVec3::from_array(neighbor));
            ensure!(
                matches!(
                    cell,
                    Cell::Air
                        | Cell::Solid
                        | Cell::Fluid(_)
                        | Cell::BubbleWater(_)
                        | Cell::FenceDry
                        | Cell::FenceWater(_)
                        | Cell::Ladder { .. }
                        | Cell::OpenWater(_)
                        | Cell::OpenDry
                        | Cell::Speleothem { .. }
                        | Cell::Slab { .. }
                        | Cell::Stairs { .. }
                ),
                "unsupported fence neighbor shape callback: {}",
                state.name
            );
            if let Some(fluid) = liquid_state(&state)? {
                ensure!(
                    fluid.kind == native_world::fluid::FluidKind::Water,
                    "fence touches unsupported liquid"
                );
                // LiquidBlock schedules a shape tick only when either the
                // liquid or the changed neighbor contains source water.
                let neighbor_source = self.fluid(changed)?.is_some_and(|fluid| {
                    fluid.kind == native_world::fluid::FluidKind::Water && fluid.source
                });
                if fluid.source || neighbor_source {
                    self.schedule_water(neighbor, &state)?;
                }
                if fluid.source && d == [0, 1, 0] {
                    let tags = self.bubble_tags.context("bubble-column tags unavailable")?;
                    if tags.can_occupy_fluid("minecraft:water") && tags.enables(&changed.name) {
                        ensure!(
                            self.ticks.schedule(
                                TickRegistry::Block,
                                "minecraft:water",
                                neighbor,
                                20,
                                0
                            )? != ScheduleOutcome::MissingChunk,
                            "bubble tick container is missing"
                        );
                    }
                }
            } else if ladder_state(&state).is_some() {
                let updated =
                    self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
                if updated != state {
                    self.destroy_ladder(neighbor, &state, depth - 1)?;
                }
            } else if bubble_column_drag(&state).is_some() {
                self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
            } else if supported_speleothem(&state) {
                let updated =
                    self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
                if updated != state {
                    self.write_postprocessed_state(neighbor, &state, &updated)?;
                    self.update_water_shape_neighbors(neighbor, &updated, depth - 1)?;
                }
            } else if native_world::collision::fence_waterlogged(&state).is_some() {
                let next =
                    self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
                if next != state {
                    self.write_postprocessed_state(neighbor, &state, &next)?;
                    self.update_water_shape_neighbors(neighbor, &next, depth - 1)?;
                }
            } else if native_world::wall::Wall::from_state(&state).is_some() {
                let next =
                    self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
                if next != state {
                    self.write_postprocessed_state(neighbor, &state, &next)?;
                    self.update_water_shape_neighbors(neighbor, &next, depth - 1)?;
                }
            } else if d == [0, -1, 0] && snowy_fluid_barrier(&state) {
                let next = self.update_shape(neighbor, &state, [0, 1, 0], pos, changed)?;
                if next != state {
                    self.write_postprocessed_state(neighbor, &state, &next)?;
                    self.update_water_shape_neighbors(neighbor, &next, depth - 1)?;
                }
            } else if super::ore::valid_lichen(&state) {
                let next =
                    self.update_shape(neighbor, &state, [-d[0], -d[1], -d[2]], pos, changed)?;
                if next != state {
                    self.update_water_lichen(neighbor, &next, depth - 1)?;
                }
            } else if short_seagrass(&state) || tall_seagrass_state(&state) {
                self.update_water_aquatic_vegetation(
                    neighbor,
                    &state,
                    [-d[0], -d[1], -d[2]],
                    pos,
                    changed,
                    depth - 1,
                )?;
            } else if super::ore::valid_generated_kelp(&state) {
                self.update_water_kelp(
                    neighbor,
                    &state,
                    [-d[0], -d[1], -d[2]],
                    pos,
                    changed,
                    depth - 1,
                )?;
            } else if self.slab(&state).is_some_and(|(_, wet)| wet)
                || self.stair(&state).is_some_and(|(_, wet)| wet)
            {
                self.schedule_contained_water(neighbor)?;
            } else if matches!(
                state.name.as_str(),
                "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
            ) {
                ensure!(
                    self.ticks
                        .schedule(TickRegistry::Block, &state.name, neighbor, 2, 0)?
                        != ScheduleOutcome::MissingChunk,
                    "falling tick container is missing"
                );
            }
        }
        Ok(())
    }

    fn update_water_lichen(
        &mut self,
        pos: [i32; 3],
        next: &BlockState,
        depth: usize,
    ) -> Result<()> {
        if next.name == "minecraft:air" && next.properties.is_empty() {
            let old = self.read(pos)?;
            ensure!(super::ore::valid_lichen(&old), "invalid lichen state");
            self.destroy_water_contained_block(
                pos,
                &old,
                old.properties["waterlogged"] == "true",
                depth,
            )?;
            self.destroyed_plant_during_mark.insert(pos);
            return Ok(());
        }
        ensure!(
            super::ore::valid_lichen(next),
            "invalid lichen shape update"
        );
        self.replace_postprocessed_shape(pos, next, 276)?;
        self.update_water_shape_neighbors(pos, next, depth)
    }

    fn update_water_aquatic_vegetation(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        direction: [i32; 3],
        changed_pos: [i32; 3],
        changed: &BlockState,
        depth: usize,
    ) -> Result<()> {
        let next = self.update_shape(pos, state, direction, changed_pos, changed)?;
        if next != *state {
            ensure!(
                next.name == "minecraft:air" && next.properties.is_empty(),
                "unsupported aquatic vegetation update"
            );
            self.destroy_water_contained_block(pos, state, true, depth)?;
            self.destroyed_plant_during_mark.insert(pos);
        }
        Ok(())
    }

    fn update_water_kelp(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        direction: [i32; 3],
        changed_pos: [i32; 3],
        changed: &BlockState,
        depth: usize,
    ) -> Result<()> {
        let next = self.update_shape(pos, state, direction, changed_pos, changed)?;
        if next != *state {
            ensure!(
                super::ore::valid_generated_kelp(&next),
                "invalid kelp shape update"
            );
            self.write_postprocessed_state(pos, state, &next)?;
            self.update_water_shape_neighbors(pos, &next, depth)?;
        }
        Ok(())
    }

    fn seagrass_support(&self, pos: [i32; 3]) -> Result<bool> {
        let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
        if !super::ore::generation_face_sturdy(&below, [0, 1, 0])? {
            return Ok(false);
        }
        static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
            std::sync::OnceLock::new();
        let tag = TAG.get_or_init(|| {
            native_resources::packs::ResourceId::parse("minecraft:cannot_support_seagrass")
                .expect("static tag identifier")
        });
        Ok(!self
            .aquatic_tags
            .context("seagrass support tags unavailable")?
            .contains(tag, &below.name)?)
    }

    fn tall_seagrass_survives(&mut self, pos: [i32; 3], state: &BlockState) -> Result<bool> {
        if state.properties["half"] == "upper" {
            let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
            if below.name == "minecraft:tall_seagrass" {
                ensure!(
                    tall_seagrass_state(&below),
                    "invalid tall seagrass lower half"
                );
                return Ok(below.properties["half"] == "lower");
            }
            return Ok(false);
        }
        if !self.seagrass_support(pos)? {
            return Ok(false);
        }
        let live = self.read(pos)?;
        let Some(fluid) = self.fluid(&live)? else {
            return Ok(false);
        };
        let id = match (fluid.kind, fluid.source) {
            (native_world::fluid::FluidKind::Water, true) => "minecraft:water",
            (native_world::fluid::FluidKind::Water, false) => "minecraft:flowing_water",
            (native_world::fluid::FluidKind::Lava, true) => "minecraft:lava",
            (native_world::fluid::FluidKind::Lava, false) => "minecraft:flowing_lava",
        };
        Ok(self
            .water_fluids
            .context("water fluid tags unavailable")?
            .contains(id)
            && fluid.amount == 8)
    }

    fn mushroom_survives(&self, pos: [i32; 3]) -> Result<bool> {
        let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
        static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
            std::sync::OnceLock::new();
        let tag = TAG.get_or_init(|| {
            native_resources::packs::ResourceId::parse(
                "minecraft:overrides_mushroom_light_requirement",
            )
            .expect("static tag identifier")
        });
        if self
            .mushroom_tags
            .context("mushroom support tags unavailable")?
            .contains(tag, &below.name)?
        {
            return Ok(true);
        }
        self.light_reads.borrow_mut().insert(ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        });
        let brightness = self
            .light
            .context("mushroom lighting unavailable")?
            .raw_brightness(pos, 0)
            .context("mushroom light column unavailable")?;
        if brightness >= 13 {
            return Ok(false);
        }
        if matches!(
            below.name.as_str(),
            "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
        ) {
            ensure!(
                below.properties.len() == 1
                    && matches!(
                        below.properties.get("snowy").map(String::as_str),
                        Some("true" | "false")
                    ),
                "invalid mushroom support state"
            );
            return Ok(true);
        }
        if matches!(
            below.name.as_str(),
            "minecraft:crimson_nylium" | "minecraft:warped_nylium"
        ) {
            ensure!(
                below.properties.is_empty(),
                "invalid mushroom support state"
            );
            return Ok(true);
        }
        Ok(super::ore::monster_block_flags(&below)?.1)
    }

    fn replace_postprocessed_shape(
        &mut self,
        pos: [i32; 3],
        next: &BlockState,
        flags: i32,
    ) -> Result<()> {
        let old = self.read(pos)?;
        // The fluid tick can already have applied the shape computed from the
        // original marked state. Java's setBlock accepts this as a no-op.
        if flags == 276 && old == *next {
            return Ok(());
        }
        if flags == 276
            && next.name == "minecraft:air"
            && next.properties.is_empty()
            && self.destroyed_plant_during_mark.remove(&pos)
            && liquid_state(&old)?.is_some_and(|fluid| {
                fluid.kind == native_world::fluid::FluidKind::Water && fluid.source
            })
        {
            return self.write_postprocessed_state(pos, &old, next);
        }
        if super::ore::valid_generated_kelp(&old) && super::ore::valid_generated_kelp(next) {
            ensure!(flags == 276, "unsupported generated kelp shape write");
            return self.write_postprocessed_state(pos, &old, next);
        }
        if ladder_state(&old).is_some() || short_seagrass(&old) || tall_seagrass_state(&old) {
            ensure!(
                flags == 276 && next.name == "minecraft:air" && next.properties.is_empty(),
                "unsupported generated ladder shape write"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        if snowy_fluid_barrier(&old) && snowy_fluid_barrier(next) {
            ensure!(
                flags == 276 && old.name == next.name,
                "unsupported generated snowy surface write"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        if super::ore::valid_lichen(&old) {
            let faces = ["down", "up", "north", "south", "west", "east"];
            let valid = if super::ore::valid_lichen(next) {
                old.properties["waterlogged"] == next.properties["waterlogged"]
                    && faces.iter().all(|face| {
                        old.properties[*face] == "true" || next.properties[*face] == "false"
                    })
                    && faces.iter().any(|face| next.properties[*face] == "true")
            } else {
                next.name == "minecraft:air" && next.properties.is_empty()
            };
            ensure!(flags == 276 && valid, "unsupported generated lichen write");
            return self.write_postprocessed_state(pos, &old, next);
        }
        if native_world::wall::Wall::from_state(&old).is_some()
            && native_world::wall::Wall::from_state(next).is_some()
        {
            let mut expected = old.clone();
            for side in ["north", "east", "south", "west", "up"] {
                expected
                    .properties
                    .insert(side.into(), next.properties[side].clone());
            }
            ensure!(
                flags == 276 && *next == expected,
                "unsupported generated wall write"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        if native_world::collision::fence_waterlogged(&old).is_some()
            && native_world::collision::fence_waterlogged(next).is_some()
        {
            let mut expected = old.clone();
            for side in ["north", "east", "south", "west"] {
                expected
                    .properties
                    .insert(side.into(), next.properties[side].clone());
            }
            ensure!(
                flags == 276 && *next == expected,
                "unsupported generated fence write"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        if self.stair(&old).is_some() && self.stair(next).is_some() {
            let mut expected = old.clone();
            expected
                .properties
                .insert("shape".into(), next.properties["shape"].clone());
            ensure!(
                flags == 276 && *next == expected,
                "unsupported generated stair write"
            );
            // LevelChunk queues lighting checks. The batch drains them after
            // postprocessing at an explicitly chosen light-engine boundary.
            return self.write_postprocessed_state(pos, &old, next);
        }
        if supported_speleothem(&old) && supported_speleothem(next) {
            let mut expected = old.clone();
            expected
                .properties
                .insert("thickness".into(), next.properties["thickness"].clone());
            ensure!(
                flags == 276 && *next == expected,
                "unsupported generated speleothem write"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        ensure!(
            flags == 276 && next.name == "minecraft:air" && next.properties.is_empty(),
            "unsupported generated postprocessing write"
        );
        if wall_torch_facing(&old).is_some()
            || matches!(
                supported_postprocessing_block(&old),
                Ok(DryBlock::FloorTorch)
            )
        {
            ensure!(
                native_world::sky_light::same_sky_behavior(&old, next) == Some(true),
                "torch removal changes direct sky sources"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        if matches!(
            supported_postprocessing_block(&old)?,
            DryBlock::LeafLitter | DryBlock::Vegetation
        ) {
            ensure!(
                native_world::block_light::same_light_behavior(&old, next) == Some(true)
                    && native_world::sky_light::same_sky_behavior(&old, next) == Some(true),
                "plant removal changes light behavior"
            );
            return self.write_postprocessed_state(pos, &old, next);
        }
        ensure!(
            matches!(supported_postprocessing_block(&old)?, DryBlock::Mushroom),
            "postprocessing source is not a mushroom"
        );
        let same_light = native_world::block_light::same_light_behavior(&old, next)
            .context("mushroom light behavior unavailable")?;
        ensure!(
            native_world::sky_light::same_sky_behavior(&old, next) == Some(true),
            "mushroom removal changes direct sky sources"
        );
        if !same_light {
            let change = native_world::block_light::light_change(&old, next)
                .context("mushroom light change unavailable")?;
            ensure!(
                change.radius() == 0,
                "mushroom light change requires propagation during postprocessing"
            );
        }
        self.write_postprocessed_state(pos, &old, next)
    }

    fn write_postprocessed_state(
        &mut self,
        pos: [i32; 3],
        old: &BlockState,
        next: &BlockState,
    ) -> Result<()> {
        let same_light = native_world::block_light::same_light_behavior(old, next)
            .context("postprocessing light behavior unavailable")?;
        let is_air = |state: &BlockState| -> Result<bool> {
            let air = matches!(
                state.name.as_str(),
                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
            );
            ensure!(
                !air || state.properties.is_empty(),
                "invalid generated air state"
            );
            Ok(air)
        };
        let old_air = is_air(old)?;
        let next_air = is_air(next)?;
        let section_status = if old_air != next_air {
            let chunk = ChunkPos {
                x: pos[0].div_euclid(16),
                z: pos[2].div_euclid(16),
            };
            let section_y = pos[1].div_euclid(16);
            let section = i8::try_from(section_y).context("postprocessing section out of range")?;
            let blocks = self
                .world
                .chunks
                .get(&chunk)
                .and_then(|chunk| chunk.sections.get(&section))
                .and_then(|section| section.blocks.as_ref())
                .context("postprocessing section unavailable")?;
            let mut nonempty = 0;
            for id in blocks.iter() {
                let state = self.world.state(*id).context("section state missing")?;
                if !is_air(state)? {
                    nonempty += 1;
                    if nonempty >= if old_air { 1 } else { 2 } {
                        break;
                    }
                }
            }
            ensure!(old_air || nonempty != 0, "original section status differs");
            let changed = if old_air {
                nonempty == 0
            } else {
                nonempty == 1
            };
            changed.then_some((chunk, section_y, !next_air))
        } else {
            None
        };
        let world = Arc::make_mut(self.world);
        let previous = world
            .block_id(pos[0], pos[1], pos[2])
            .context("postprocessing original block is unavailable")?;
        ensure!(
            world.state(previous) == Some(old),
            "postprocessing original block differs"
        );
        let id = world.intern_state(next.clone());
        ensure!(
            world
                .set_block_id(pos[0], pos[1], pos[2], id)
                .map_err(|error| anyhow::anyhow!("cannot update generated block: {error:?}"))?,
            "generated block write was unchanged"
        );
        let tags = self
            .heightmap_tags
            .context("generated heightmap tags unavailable")?;
        let chunk = ChunkPos {
            x: pos[0].div_euclid(16),
            z: pos[2].div_euclid(16),
        };
        let maps = self
            .heightmaps
            .get_mut(&chunk)
            .context("generated FULL heightmaps unavailable")?;
        let base_x = pos[0] - pos[0].rem_euclid(16);
        let base_z = pos[2] - pos[2].rem_euclid(16);
        maps.update_after_change(
            pos[0],
            pos[1],
            pos[2],
            crate::spawn_heightmaps::classify(next, tags)?,
            |x, y, z| {
                let block = world
                    .block(base_x + x, y, base_z + z)
                    .context("heightmap scan block unavailable")?;
                crate::spawn_heightmaps::classify(block, tags)
            },
        )?;
        let position = BlockPosition {
            x: pos[0],
            y: pos[1],
            z: pos[2],
        };
        self.edits.push(position);
        self.edit_states.push((previous, id));
        if let Some(status) = section_status {
            self.light_section_statuses.push(status);
        }
        if !same_light {
            self.light_checks.push(position);
        }
        Ok(())
    }
}

struct GeneratedLavaTick<'a, 'b> {
    view: &'a mut GeneratedBlockView<'b>,
    origin: glam::IVec3,
    settings: native_world::fluid_sim::Settings,
}

impl native_world::fluid_sim::LiveFluidWorld for GeneratedLavaTick<'_, '_> {
    type Error = anyhow::Error;

    fn cell(&self, pos: glam::IVec3) -> native_world::fluid_sim::Cell {
        self.view.lava_cell_for_spread(pos)
    }

    fn delay(
        &mut self,
        pos: glam::IVec3,
        old: native_world::fluid::FluidState,
        next: Option<native_world::fluid::FluidState>,
    ) -> Result<u64> {
        use native_world::{
            fluid::FluidKind,
            fluid_sim::{self, Cell},
        };
        let above = self.cell(pos + glam::IVec3::Y);
        ensure!(above != Cell::Unknown, "lava height above is unavailable");
        let same_above = matches!(above, Cell::Fluid(value) if value.kind == FluidKind::Lava);
        let mut random = self
            .view
            .block_drops
            .as_ref()
            .map(|drops| drops.level_random().clone());
        let mut missing = false;
        let delay = fluid_sim::spread_delay(
            self.settings,
            FluidKind::Lava,
            Some(old),
            next,
            same_above,
            || {
                if let Some(random) = random.as_mut() {
                    random.next_int_bound(4).expect("positive bound") as u32
                } else {
                    missing = true;
                    0
                }
            },
        );
        ensure!(
            !missing,
            "lava delay requires the shared level random stream"
        );
        if let (Some(drops), Some(random)) = (self.view.block_drops.as_mut(), random) {
            drops.set_level_random(random);
        }
        Ok(delay)
    }

    fn update_origin(
        &mut self,
        pos: glam::IVec3,
        next: Option<native_world::fluid::FluidState>,
    ) -> Result<()> {
        ensure!(pos == self.origin, "lava origin changed unexpectedly");
        self.view.apply_lava_change(
            pos,
            next,
            self.settings.delay(native_world::fluid::FluidKind::Lava),
        )
    }

    fn schedule(
        &mut self,
        pos: glam::IVec3,
        fluid: native_world::fluid::FluidState,
        delay: u64,
    ) -> Result<()> {
        ensure!(pos == self.origin, "lava schedule is not at the origin");
        self.view.schedule_lava(pos, fluid, delay)
    }

    fn spread_to(
        &mut self,
        pos: glam::IVec3,
        old: native_world::fluid_sim::Cell,
        fluid: native_world::fluid::FluidState,
        direction: glam::IVec3,
    ) -> Result<()> {
        use native_world::{fluid::FluidKind, fluid_sim::Cell};
        if pos == self.origin + glam::IVec3::NEG_Y
            && direction == glam::IVec3::NEG_Y
            && fluid.kind == FluidKind::Lava
            && matches!(old, Cell::Fluid(value) if value.kind == FluidKind::Water)
        {
            return self
                .view
                .lava_turn_water_to_stone(pos, self.settings.delay(FluidKind::Lava));
        }
        ensure!(
            pos == self.origin + direction && old == Cell::Air && fluid.kind == FluidKind::Lava,
            "lava spread requires unsupported callbacks"
        );
        self.view
            .apply_lava_change(pos, Some(fluid), self.settings.delay(FluidKind::Lava))
    }
}

struct GeneratedWaterTick<'a, 'b> {
    view: &'a mut GeneratedBlockView<'b>,
    origin: glam::IVec3,
}

impl native_world::fluid_sim::LiveFluidWorld for GeneratedWaterTick<'_, '_> {
    type Error = anyhow::Error;

    fn cell(&self, pos: glam::IVec3) -> native_world::fluid_sim::Cell {
        self.view.fluid_cell_for_spread(pos)
    }

    fn delay(
        &mut self,
        _: glam::IVec3,
        old: native_world::fluid::FluidState,
        _: Option<native_world::fluid::FluidState>,
    ) -> Result<u64> {
        ensure!(
            old.kind == native_world::fluid::FluidKind::Water,
            "unsupported fluid delay"
        );
        Ok(5)
    }

    fn update_origin(
        &mut self,
        pos: glam::IVec3,
        next: Option<native_world::fluid::FluidState>,
    ) -> Result<()> {
        ensure!(pos == self.origin, "water origin changed unexpectedly");
        let old = self.view.read(pos.to_array())?;
        ensure!(
            liquid_state(&old)?.is_some_and(|fluid| fluid.kind
                == native_world::fluid::FluidKind::Water
                && !fluid.source),
            "water origin is no longer flowing"
        );
        let replacement = if let Some(fluid) = next {
            ensure!(
                fluid.kind == native_world::fluid::FluidKind::Water
                    && (1..=8).contains(&fluid.amount)
                    && (!fluid.source || (fluid.amount == 8 && !fluid.falling)),
                "invalid recalculated water"
            );
            BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([(
                    "level".into(),
                    (8 - fluid.amount + if fluid.falling { 8 } else { 0 }).to_string(),
                )]),
            }
        } else {
            BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            }
        };
        self.view.apply_water_change(pos, &old, &replacement)
    }

    fn schedule(
        &mut self,
        pos: glam::IVec3,
        fluid: native_world::fluid::FluidState,
        delay: u64,
    ) -> Result<()> {
        ensure!(
            pos == self.origin && delay == 5,
            "unsupported flowing water schedule"
        );
        let current = self.view.read(pos.to_array())?;
        ensure!(
            liquid_state(&current)? == Some(fluid),
            "flowing water changed before scheduling"
        );
        self.view.schedule_water(pos.to_array(), &current)
    }

    fn spread_to(
        &mut self,
        pos: glam::IVec3,
        old: native_world::fluid_sim::Cell,
        fluid: native_world::fluid::FluidState,
        direction: glam::IVec3,
    ) -> Result<()> {
        use native_world::{fluid::FluidKind, fluid_sim::Cell};
        let horizontal = [
            glam::IVec3::NEG_X,
            glam::IVec3::X,
            glam::IVec3::NEG_Z,
            glam::IVec3::Z,
        ]
        .contains(&direction);
        let dry_water_container = matches!(
            old,
            Cell::Slab {
                waterlogged: false,
                ..
            } | Cell::Stairs {
                waterlogged: false,
                ..
            } | Cell::FenceDry
                | Cell::OpenDry
                | Cell::Speleothem {
                    waterlogged: false,
                    ..
                }
                | Cell::Ladder {
                    waterlogged: false,
                    ..
                }
        );
        ensure!(
            (old == Cell::Air || dry_water_container && fluid.source)
                && pos == self.origin + direction
                && fluid.kind == FluidKind::Water
                && ((direction == glam::IVec3::NEG_Y
                    && !fluid.source
                    && fluid.falling
                    && fluid.amount == 8)
                    || (direction == glam::IVec3::NEG_Y
                        && dry_water_container
                        && fluid.source
                        && !fluid.falling
                        && fluid.amount == 8)
                    || (horizontal
                        && ((!fluid.source && fluid.falling && fluid.amount == 8)
                            || (!fluid.falling
                                && ((fluid.source && fluid.amount == 8)
                                    || (!fluid.source && (1..=7).contains(&fluid.amount))))))),
            "unsupported generated water spread"
        );
        self.view.spread_water(pos, fluid)
    }
}

impl ShapeEdgeWorld for GeneratedBlockView<'_> {
    type State = BlockState;

    fn block(&mut self, pos: [i32; 3]) -> Result<BlockState> {
        self.read(pos)
    }

    fn update_shape(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        direction: [i32; 3],
        _: [i32; 3],
        neighbor: &BlockState,
    ) -> Result<BlockState> {
        if native_world::wall::Wall::from_state(state).is_some() {
            return self.update_generated_wall_shape(pos, state, direction, neighbor);
        }
        if super::ore::valid_generated_kelp(state) {
            ensure!(
                matches!(
                    direction,
                    [0, -1, 0] | [0, 1, 0] | [0, 0, -1] | [0, 0, 1] | [-1, 0, 0] | [1, 0, 0]
                ),
                "invalid kelp update direction"
            );
            let body = state.name == "minecraft:kelp_plant";
            if direction == [0, -1, 0] {
                let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
                let is_kelp = matches!(
                    below.name.as_str(),
                    "minecraft:kelp" | "minecraft:kelp_plant"
                );
                if is_kelp {
                    ensure!(
                        super::ore::valid_generated_kelp(&below),
                        "invalid kelp support state"
                    );
                }
                static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
                    std::sync::OnceLock::new();
                let tag = TAG.get_or_init(|| {
                    native_resources::packs::ResourceId::parse("minecraft:cannot_support_kelp")
                        .expect("static tag identifier")
                });
                let forbidden = self
                    .aquatic_tags
                    .context("kelp support tags unavailable")?
                    .contains(tag, &below.name)?;
                let survives = !forbidden
                    && (is_kelp || super::ore::generation_face_sturdy(&below, [0, 1, 0])?);
                if !survives {
                    ensure!(
                        self.ticks
                            .schedule(TickRegistry::Block, &state.name, pos, 1, 0)?
                            != ScheduleOutcome::MissingChunk,
                        "kelp block tick container is missing"
                    );
                } else if !body {
                    let above = self.read([pos[0], pos[1].wrapping_add(1), pos[2]])?;
                    if matches!(
                        above.name.as_str(),
                        "minecraft:kelp" | "minecraft:kelp_plant"
                    ) {
                        ensure!(
                            super::ore::valid_generated_kelp(&above),
                            "invalid kelp above head"
                        );
                        return Ok(BlockState {
                            name: "minecraft:kelp_plant".into(),
                            properties: BTreeMap::new(),
                        });
                    }
                }
            }
            if direction == [0, 1, 0] {
                let neighbor_is_kelp = matches!(
                    neighbor.name.as_str(),
                    "minecraft:kelp" | "minecraft:kelp_plant"
                );
                if neighbor_is_kelp {
                    ensure!(
                        super::ore::valid_generated_kelp(neighbor),
                        "invalid kelp neighbor"
                    );
                }
                if body && !neighbor_is_kelp {
                    let drops = self
                        .block_drops
                        .as_mut()
                        .context("kelp conversion requires the shared level random stream")?;
                    let mut random = drops.level_random().clone();
                    let age = random
                        .next_int_bound(25)
                        .context("invalid kelp age bound")?;
                    drops.set_level_random(random);
                    return Ok(BlockState {
                        name: "minecraft:kelp".into(),
                        properties: BTreeMap::from([("age".into(), age.to_string())]),
                    });
                }
                if !body && neighbor_is_kelp {
                    return Ok(BlockState {
                        name: "minecraft:kelp_plant".into(),
                        properties: BTreeMap::new(),
                    });
                }
            }
            self.schedule_contained_water(pos)?;
            return Ok(state.clone());
        }
        if tall_seagrass_state(state) {
            ensure!(
                matches!(
                    direction,
                    [0, -1, 0] | [0, 1, 0] | [0, 0, -1] | [0, 0, 1] | [-1, 0, 0] | [1, 0, 0]
                ),
                "invalid tall seagrass update direction"
            );
            let half = state.properties["half"].as_str();
            let paired_direction = if half == "lower" {
                [0, 1, 0]
            } else {
                [0, -1, 0]
            };
            if direction == paired_direction {
                if neighbor.name == "minecraft:tall_seagrass" {
                    ensure!(
                        tall_seagrass_state(neighbor),
                        "invalid tall seagrass neighbor"
                    );
                }
                if !tall_seagrass_state(neighbor) || neighbor.properties["half"] == half {
                    return Ok(BlockState {
                        name: "minecraft:air".into(),
                        properties: BTreeMap::new(),
                    });
                }
            }
            if !self.tall_seagrass_survives(pos, state)? {
                return Ok(BlockState {
                    name: "minecraft:air".into(),
                    properties: BTreeMap::new(),
                });
            }
            return Ok(state.clone());
        }
        if short_seagrass(state) {
            if !self.seagrass_support(pos)? {
                return Ok(BlockState {
                    name: "minecraft:air".into(),
                    properties: BTreeMap::new(),
                });
            }
            self.schedule_contained_water(pos)?;
            return Ok(state.clone());
        }
        if bubble_column_drag(state).is_some() {
            self.schedule_contained_water(pos)?;
            let support = self.read([
                pos[0],
                pos[1].checked_sub(1).context("bubble support overflow")?,
                pos[2],
            ])?;
            ensure!(
                support.name != "minecraft:bubble_column" || bubble_column_drag(&support).is_some(),
                "invalid bubble support state"
            );
            let tags = self.bubble_tags.context("bubble-column tags unavailable")?;
            let survives = bubble_column_drag(&support).is_some() || tags.enables(&support.name);
            let changed_below = direction == [0, -1, 0];
            let occupiable_above = direction == [0, 1, 0]
                && neighbor.name != "minecraft:bubble_column"
                && crate::bubble_column::can_occupy(neighbor, tags)?;
            if !survives || changed_below || occupiable_above {
                ensure!(
                    self.ticks.schedule(
                        TickRegistry::Block,
                        "minecraft:bubble_column",
                        pos,
                        5,
                        0
                    )? != ScheduleOutcome::MissingChunk,
                    "bubble tick container is missing"
                );
            }
            return Ok(state.clone());
        }
        if supported_speleothem(state) {
            if state.properties["waterlogged"] == "true" {
                self.schedule_contained_water(pos)?;
            }
            if direction[1] == 0 {
                ensure!(
                    matches!(direction, [-1, 0, 0] | [1, 0, 0] | [0, 0, -1] | [0, 0, 1]),
                    "invalid speleothem update direction"
                );
                return Ok(state.clone());
            }
            ensure!(
                matches!(direction, [0, -1, 0] | [0, 1, 0]),
                "invalid speleothem update direction"
            );
            let facing = state.properties["vertical_direction"].as_str();
            let down = facing == "down";
            let offset = if down { -1 } else { 1 };
            if down {
                let chunk = ChunkPos {
                    x: pos[0].div_euclid(16),
                    z: pos[2].div_euclid(16),
                };
                if self
                    .ticks
                    .chunk(chunk)
                    .context("speleothem tick container is missing")?
                    .blocks
                    .contains(&state.name, pos)?
                {
                    return Ok(state.clone());
                }
            }
            if direction == [0, -offset, 0] {
                let same_support =
                    self.speleothem_in_direction(neighbor, facing)? && neighbor.name == state.name;
                let sturdy = if same_support {
                    true
                } else if neighbor.properties.is_empty()
                    && inert_generated_full_cube(&neighbor.name)
                {
                    true
                } else {
                    native_world::collision::button_support_face(
                        neighbor,
                        glam::IVec3::new(0, offset, 0),
                    )
                    .context("speleothem support face unavailable")?
                };
                if !sturdy {
                    ensure!(
                        self.ticks.schedule(
                            TickRegistry::Block,
                            &state.name,
                            pos,
                            if down { 2 } else { 1 },
                            0
                        )? != ScheduleOutcome::MissingChunk,
                        "speleothem tick container is missing"
                    );
                    return Ok(state.clone());
                }
            }
            let tip = self.read([
                pos[0],
                pos[1]
                    .checked_add(offset)
                    .context("speleothem Y overflow")?,
                pos[2],
            ])?;
            let thickness = speleothem_thickness(
                state,
                &tip,
                || {
                    self.read([
                        pos[0],
                        pos[1]
                            .checked_sub(offset)
                            .context("speleothem Y overflow")?,
                        pos[2],
                    ])
                },
                |neighbor, facing| self.speleothem_in_direction(neighbor, facing),
            )?;
            let mut next = state.clone();
            next.properties.insert("thickness".into(), thickness.into());
            return Ok(next);
        }
        if let Some((facing, wet)) = ladder_state(state) {
            let changed = glam::IVec3::from_array(direction);
            if changed == -facing {
                let sturdy = native_world::collision::button_support_face(neighbor, facing)
                    .context("ladder support face is unavailable")?;
                if !sturdy {
                    return Ok(BlockState {
                        name: "minecraft:air".into(),
                        properties: Default::default(),
                    });
                }
            }
            if wet {
                self.schedule_contained_water(pos)?;
            }
            return Ok(state.clone());
        }
        if super::ore::valid_lichen(state) {
            if state.properties["waterlogged"] == "true" {
                self.schedule_contained_water(pos)?;
            }
            let faces = ["down", "up", "north", "south", "west", "east"];
            if !faces.iter().any(|face| state.properties[*face] == "true") {
                return Ok(BlockState {
                    name: "minecraft:air".into(),
                    properties: Default::default(),
                });
            }
            let face = match direction {
                [-1, 0, 0] => "west",
                [1, 0, 0] => "east",
                [0, 0, -1] => "north",
                [0, 0, 1] => "south",
                [0, -1, 0] => "down",
                [0, 1, 0] => "up",
                _ => anyhow::bail!("invalid lichen update direction"),
            };
            if state.properties[face] == "false"
                || super::ore::directional_multiface_support(neighbor, direction)?
            {
                return Ok(state.clone());
            }
            let mut updated = state.clone();
            updated.properties.insert(face.into(), "false".into());
            return if faces.iter().any(|face| updated.properties[*face] == "true") {
                Ok(updated)
            } else {
                Ok(BlockState {
                    name: "minecraft:air".into(),
                    properties: Default::default(),
                })
            };
        }
        if let Some(waterlogged) = native_world::collision::fence_waterlogged(state) {
            if waterlogged {
                self.schedule_contained_water(pos)?;
            }
            let side = match direction {
                [-1, 0, 0] => Some("west"),
                [1, 0, 0] => Some("east"),
                [0, 0, -1] => Some("north"),
                [0, 0, 1] => Some("south"),
                [0, -1, 0] | [0, 1, 0] => None,
                _ => anyhow::bail!("invalid fence update direction"),
            };
            if let Some(side) = side {
                let mut updated = state.clone();
                updated.properties.insert(
                    side.into(),
                    fence_connection(
                        self.fence_tags
                            .context("fence connection tags unavailable")?,
                        state,
                        neighbor,
                        direction,
                    )?
                    .to_string(),
                );
                return Ok(updated);
            }
            return Ok(state.clone());
        }
        if let Some((_, waterlogged)) = self.slab(state) {
            if waterlogged {
                self.schedule_contained_water(pos)?;
            }
            return Ok(state.clone());
        }
        if let Some((_, waterlogged)) = self.stair(state) {
            if waterlogged {
                self.schedule_contained_water(pos)?;
            }
            if direction[1] != 0 {
                return Ok(state.clone());
            }
            let stair = native_world::stairs::Stair::from_state(state)
                .context("invalid generated stair")?;
            let base = glam::IVec3::from_array(pos);
            let shape = native_world::stairs::shape(stair, |offset| {
                let Some(x) = base.x.checked_add(offset.x) else {
                    return native_world::stairs::Neighbor::Unknown;
                };
                let Some(z) = base.z.checked_add(offset.z) else {
                    return native_world::stairs::Neighbor::Unknown;
                };
                let Ok(other) = self.read([x, base.y, z]) else {
                    return native_world::stairs::Neighbor::Unknown;
                };
                if let Some((_, _)) = self.stair(&other) {
                    native_world::stairs::Stair::from_state(&other).map_or(
                        native_world::stairs::Neighbor::Unknown,
                        native_world::stairs::Neighbor::Stair,
                    )
                } else if other.name.ends_with("_stairs") {
                    native_world::stairs::Neighbor::Unknown
                } else {
                    native_world::stairs::Neighbor::Other
                }
            })
            .context("stair shape needs unavailable neighbors")?;
            let mut updated = state.clone();
            updated.properties.insert("shape".into(), shape.into());
            return Ok(updated);
        }
        match supported_postprocessing_block(state)? {
            DryBlock::Falling => {
                ensure!(
                    self.ticks
                        .schedule(TickRegistry::Block, &state.name, pos, 2, 0)?
                        != ScheduleOutcome::MissingChunk,
                    "falling block tick container is missing"
                );
            }
            DryBlock::Mushroom if !self.mushroom_survives(pos)? => {
                return Ok(BlockState {
                    name: "minecraft:air".into(),
                    properties: Default::default(),
                });
            }
            DryBlock::LeafLitter => {
                let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
                if !super::ore::generation_face_sturdy(&below, [0, 1, 0])? {
                    return Ok(BlockState {
                        name: "minecraft:air".into(),
                        properties: Default::default(),
                    });
                }
            }
            DryBlock::Vegetation if direction == [0, -1, 0] => {
                let tags = self.vegetation_tags.context("vegetation support tag unavailable")?;
                let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
                if !tags.contains(
                    &native_resources::packs::ResourceId::parse("minecraft:supports_vegetation")?,
                    &below.name,
                )? {
                    return Ok(BlockState {
                        name: "minecraft:air".into(),
                        properties: Default::default(),
                    });
                }
            }
            DryBlock::Leaves => {
                if state.properties["waterlogged"] == "true" {
                    self.schedule_contained_water(pos)?;
                }
                static TAG: std::sync::OnceLock<native_resources::packs::ResourceId> =
                    std::sync::OnceLock::new();
                let tag = TAG.get_or_init(|| {
                    native_resources::packs::ResourceId::parse(
                        "minecraft:prevents_nearby_leaf_decay",
                    )
                    .expect("static tag identifier")
                });
                let tagged = self
                    .leaf_tags
                    .context("leaf support tags unavailable")?
                    .contains(tag, &neighbor.name)?;
                // A non-tagged neighbor's leaf distance is at least one;
                // only a tagged neighbor can produce distance zero.
                if !tagged || state.properties["distance"] != "1" {
                    ensure!(
                        self.ticks
                            .schedule(TickRegistry::Block, &state.name, pos, 1, 0)?
                            != ScheduleOutcome::MissingChunk,
                        "leaf tick container is missing"
                    );
                }
            }
            DryBlock::Snowy => {
                return snowy_shape_update(state, direction, neighbor, self.snow_tags);
            }
            DryBlock::WallTorch => {
                let facing = wall_torch_facing(state).context("invalid wall torch state")?;
                if direction == [-facing[0], -facing[1], -facing[2]] {
                    let support =
                        self.read(std::array::from_fn(|i| pos[i].wrapping_add(direction[i])))?;
                    if !super::ore::generation_face_sturdy(&support, facing)? {
                        return Ok(BlockState {
                            name: "minecraft:air".into(),
                            properties: Default::default(),
                        });
                    }
                }
            }
            DryBlock::FloorTorch => {
                if direction == [0, -1, 0] {
                    let support = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
                    if !floor_torch_support(&support, self.heightmap_tags)? {
                        return Ok(BlockState {
                            name: "minecraft:air".into(),
                            properties: Default::default(),
                        });
                    }
                }
            }
            DryBlock::Plain | DryBlock::Mushroom | DryBlock::Vegetation => {}
        }
        Ok(state.clone())
    }

    fn set_block(&mut self, pos: [i32; 3], state: &BlockState, flags: i32) -> Result<()> {
        self.replace_postprocessed_shape(pos, state, flags)
    }
}

impl PostprocessingWorld for GeneratedBlockView<'_> {
    type State = BlockState;
    type Fluid = native_world::fluid::FluidState;

    fn block(&mut self, pos: [i32; 3]) -> Result<BlockState> {
        self.destroyed_plant_during_mark.clear();
        self.read(pos)
    }
    fn fluid(&mut self, state: &BlockState) -> Result<Option<Self::Fluid>> {
        if short_seagrass(state)
            || tall_seagrass_state(state)
            || super::ore::valid_generated_kelp(state)
        {
            return Ok(self
                .fluid_cell_from_state(state, glam::IVec3::ZERO)
                .contained_fluid());
        }
        if bubble_column_drag(state).is_some() {
            return Ok(self
                .fluid_cell_from_state(state, glam::IVec3::ZERO)
                .contained_fluid());
        }
        if supported_speleothem(state) {
            return Ok(self
                .fluid_cell_from_state(state, glam::IVec3::ZERO)
                .contained_fluid());
        }
        if let Some((facing, waterlogged)) = ladder_state(state) {
            return Ok(native_world::fluid_sim::Cell::Ladder {
                facing,
                waterlogged,
            }
            .contained_fluid());
        }
        if super::ore::valid_lichen(state) {
            return Ok((state.properties["waterlogged"] == "true").then_some(
                native_world::fluid::FluidState {
                    kind: native_world::fluid::FluidKind::Water,
                    amount: 8,
                    source: true,
                    falling: false,
                },
            ));
        }
        if let Some(fluid) = liquid_state(state)? {
            return Ok(Some(fluid));
        }
        if let Some(waterlogged) = native_world::collision::fence_waterlogged(state) {
            return Ok(waterlogged.then_some(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            }));
        }
        if let Some(wall) = native_world::wall::Wall::from_state(state) {
            return Ok(wall.waterlogged.then_some(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            }));
        }
        if let Some((top, waterlogged)) = self.slab(state) {
            return Ok(native_world::fluid_sim::Cell::Slab { top, waterlogged }.contained_fluid());
        }
        if let Some((voxels, waterlogged)) = self.stair(state) {
            return Ok(native_world::fluid_sim::Cell::Stairs {
                voxels,
                waterlogged,
            }
            .contained_fluid());
        }
        if leaf_distance(state)?.is_some() && state.properties["waterlogged"] == "true" {
            return Ok(Some(native_world::fluid::FluidState {
                kind: native_world::fluid::FluidKind::Water,
                amount: 8,
                source: true,
                falling: false,
            }));
        }
        supported_postprocessing_block(state)?;
        Ok(None)
    }
    fn tick_fluid(
        &mut self,
        pos: [i32; 3],
        _state: &BlockState,
        fluid: &Self::Fluid,
    ) -> Result<()> {
        self.tick_generated_fluid(pos, *fluid)
    }
    fn is_liquid_block(&mut self, state: &BlockState) -> Result<bool> {
        Ok(liquid_state(state)?.is_some())
    }
    fn tick_liquid_block(&mut self, pos: [i32; 3], state: &BlockState) -> Result<()> {
        let tags = self.bubble_tags.context("bubble-column tags unavailable")?;
        crate::bubble_column::tick_liquid_block(self, glam::IVec3::from_array(pos), state, tags)
    }
    fn update_neighbor_shapes(&mut self, pos: [i32; 3], state: &BlockState) -> Result<BlockState> {
        update_from_neighbor_shapes(self, pos, state)
    }
    fn set_block(&mut self, pos: [i32; 3], state: &BlockState, flags: i32) -> Result<()> {
        self.replace_postprocessed_shape(pos, state, flags)
    }
    fn clear_processed_section(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
}

impl crate::bubble_column::ColumnWorld for GeneratedBlockView<'_> {
    fn block(&mut self, pos: glam::IVec3) -> Result<BlockState> {
        self.read(pos.to_array())
    }

    fn set_block(&mut self, pos: glam::IVec3, state: &BlockState) -> Result<bool> {
        let old = self.read(pos.to_array())?;
        if old == *state {
            return Ok(false);
        }
        let source_water = |block: &BlockState| {
            liquid_state(block).is_ok_and(|fluid| {
                fluid.is_some_and(|fluid| {
                    fluid.kind == native_world::fluid::FluidKind::Water && fluid.source
                })
            })
        };
        ensure!(
            source_water(&old) || bubble_column_drag(&old).is_some(),
            "unsupported bubble source"
        );
        ensure!(
            source_water(state) || bubble_column_drag(state).is_some(),
            "unsupported bubble replacement"
        );
        ensure!(
            native_world::block_light::same_light_behavior(&old, state) == Some(true)
                && native_world::sky_light::same_sky_behavior(&old, state) == Some(true),
            "bubble conversion changes light behavior"
        );
        self.write_postprocessed_state(pos.to_array(), &old, state)?;
        if source_water(state) {
            self.schedule_water(pos.to_array(), state)?;
            self.schedule_water_bubble(pos.to_array(), state)?;
        }
        self.update_water_shape_neighbors(pos.to_array(), state, 512)?;
        Ok(true)
    }
}

impl PostprocessingChunk for GeneratedBlockView<'_> {
    fn pending_block_entity_positions(&mut self) -> Result<Vec<[i32; 3]>> {
        self.block_entities.pending.positions()
    }
    fn promote_pending_block_entity(&mut self, pos: [i32; 3]) -> Result<()> {
        ensure!(
            pos[0].div_euclid(16) == self.chunk.x && pos[2].div_euclid(16) == self.chunk.z,
            "pending block entity belongs to another chunk"
        );
        ensure!(
            self.block_entities.pending.members().contains(&pos),
            "pending block entity is missing"
        );
        if self.block_entities.live_records.contains_key(&pos) {
            return Ok(());
        }
        let state = self.read(pos)?;
        self.block_entities.promote(pos, state)?;
        Ok(())
    }
    fn clear_pending_block_entities(&mut self) -> Result<()> {
        self.block_entities.validate_pending_records()?;
        ensure!(
            self.block_entities
                .pending
                .members()
                .iter()
                .all(|pos| self.block_entities.live_records.contains_key(pos)),
            "unresolved pending generated block entities remain"
        );
        self.block_entities.pending_records.clear();
        self.block_entities.pending.clear();
        Ok(())
    }
    fn apply_upgrade_data(&mut self) -> Result<()> {
        use native_world::fluid::FluidKind;
        let Some(upgrade) = self.upgrade_ticks.clone() else {
            return Ok(());
        };
        for (registry, ticks) in [
            (TickRegistry::Block, &upgrade.blocks),
            (TickRegistry::Fluid, &upgrade.fluids),
        ] {
            for tick in ticks {
                let pos = tick.position;
                let chunk = ChunkPos {
                    x: pos[0].div_euclid(16),
                    z: pos[2].div_euclid(16),
                };
                if self.ticks.chunk(chunk).is_none() {
                    return Err(MissingPostprocessingChunk(chunk).into());
                }
                let resolved = match (registry, tick.kind.as_str()) {
                    (TickRegistry::Block, "minecraft:air") => self.read(pos)?.name,
                    (TickRegistry::Fluid, "minecraft:empty") => {
                        let state = self.read(pos)?;
                        match PostprocessingWorld::fluid(self, &state)? {
                            None => "minecraft:empty",
                            Some(fluid) => match (fluid.kind, fluid.source) {
                                (FluidKind::Water, true) => "minecraft:water",
                                (FluidKind::Water, false) => "minecraft:flowing_water",
                                (FluidKind::Lava, true) => "minecraft:lava",
                                (FluidKind::Lava, false) => "minecraft:flowing_lava",
                            },
                        }
                        .to_owned()
                    }
                    _ => tick.kind.clone(),
                };
                self.ticks
                    .schedule(registry, &resolved, pos, tick.delay, tick.priority)?;
            }
        }
        Ok(())
    }
}

impl native_resources::bonus_chest::BonusChestWorld for GeneratedBlockView<'_> {
    fn motion_blocking_no_leaves(&mut self, x: i32, z: i32) -> Result<[i32; 3]> {
        let chunk = ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        let map = self
            .heightmaps
            .get(&chunk)
            .context("bonus chest heightmap is missing")?;
        Ok([x, map.motion_blocking_no_leaves(x, z), z])
    }

    fn is_empty_block(&mut self, pos: [i32; 3]) -> Result<bool> {
        let state = self.read(pos)?;
        Ok(matches!(
            state.name.as_str(),
            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
        ))
    }

    fn collision_shape_empty(&mut self, pos: [i32; 3]) -> Result<bool> {
        let state = self.read(pos)?;
        Ok(native_world::collision::block_shape(&state)
            .context("bonus chest collision shape is unavailable")?
            .is_empty())
    }

    fn set_chest(&mut self, pos: [i32; 3]) -> Result<()> {
        ensure!(
            pos[0].div_euclid(16) == self.chunk.x && pos[2].div_euclid(16) == self.chunk.z,
            "bonus chest is outside its spawn chunk"
        );
        let old = self.read(pos)?;
        ensure!(
            matches!(old.name.as_str(), "minecraft:air" | "minecraft:cave_air"),
            "bonus chest replacement effects are unsupported"
        );
        ensure!(
            !self.block_entities.live_records.contains_key(&pos)
                && !self.block_entities.pending_records.contains_key(&pos),
            "bonus chest entity already exists"
        );
        let state = BlockState {
            name: "minecraft:chest".into(),
            properties: BTreeMap::from([
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        };
        self.check_bonus_neighbors(pos, false)?;
        self.write_postprocessed_state(pos, &old, &state)?;
        let entity = super::GeneratedEmptyChest {
            position: pos,
            state: state.clone(),
        };
        self.block_entities
            .live_records
            .insert(pos, entity.block_entity());
        self.block_entities.live.insert(pos);
        self.block_entity_edits.insert(
            BlockPosition {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            },
            (old, state),
        );
        self.update_bonus_neighbors(pos)?;
        Ok(())
    }

    fn has_randomizable_container(&mut self, pos: [i32; 3]) -> Result<bool> {
        Ok(self.block_entities.live_records.contains_key(&pos))
    }

    fn set_bonus_chest_loot(&mut self, pos: [i32; 3], seed: i64) -> Result<()> {
        ensure!(
            self.block_entities.live_records.contains_key(&pos),
            "bonus chest entity is missing"
        );
        let chest = super::GeneratedLootChest::new(
            pos,
            native_resources::structure_start::HorizontalDirection::North,
            native_resources::bonus_chest::BONUS_CHEST_LOOT_TABLE,
            seed,
        )?;
        self.block_entities
            .live_records
            .insert(pos, chest.block_entity());
        Ok(())
    }

    fn torch_can_survive(&mut self, pos: [i32; 3]) -> Result<bool> {
        let below = self.read([pos[0], pos[1].wrapping_sub(1), pos[2]])?;
        floor_torch_support(&below, self.heightmap_tags)
    }

    fn set_torch(&mut self, pos: [i32; 3]) -> Result<()> {
        let old = self.read(pos)?;
        let torch = BlockState {
            name: "minecraft:torch".into(),
            properties: BTreeMap::new(),
        };
        if old == torch {
            return Ok(());
        }
        ensure!(
            matches!(old.name.as_str(), "minecraft:air" | "minecraft:cave_air"),
            "bonus torch replacement effects are unsupported"
        );
        self.check_bonus_neighbors(pos, true)?;
        self.write_postprocessed_state(pos, &old, &torch)?;
        self.update_bonus_neighbors(pos)
    }
}

impl GeneratedBlockView<'_> {
    /// Flags=2 still updates neighboring shapes. Admit only callbacks that
    /// are modeled for these specific changes.
    fn check_bonus_neighbors(&self, pos: [i32; 3], torch: bool) -> Result<()> {
        for [dx, dy, dz] in [
            [-1i32, 0i32, 0i32],
            [1, 0, 0],
            [0, 0, -1],
            [0, 0, 1],
            [0, -1, 0],
            [0, 1, 0],
        ] {
            let neighbor = [
                pos[0].wrapping_add(dx),
                pos[1].wrapping_add(dy),
                pos[2].wrapping_add(dz),
            ];
            let state = self.read(neighbor)?;
            let inert = matches!(
                state.name.as_str(),
                "minecraft:air"
                    | "minecraft:cave_air"
                    | "minecraft:void_air"
                    | "minecraft:stone"
                    | "minecraft:dirt"
                    | "minecraft:coarse_dirt"
                    | "minecraft:rooted_dirt"
                    | "minecraft:cobblestone"
            ) && state.properties.is_empty();
            let same_height_torch =
                torch && dy == 0 && state.name == "minecraft:torch" && state.properties.is_empty();
            let same_height_new_chest = torch
                && dy == 0
                && self.block_entity_edits.contains_key(&BlockPosition {
                    x: neighbor[0],
                    y: neighbor[1],
                    z: neighbor[2],
                })
                && state.name == "minecraft:chest";
            let water = liquid_state(&state)?
                .is_some_and(|fluid| fluid.kind == native_world::fluid::FluidKind::Water);
            ensure!(
                inert
                    || same_height_torch
                    || same_height_new_chest
                    || water
                    || bonus_falling_shape_schedules(&state)
                    || snowy_bonus_neighbor_inert(&state, dy)
                    || snowy_bonus_neighbor_changes(&state, dy),
                "bonus chest neighbor shape callback is unsupported: {}",
                state.name
            );
        }
        Ok(())
    }

    /// Apply shape callbacks in Java's neighbor-update order. Water sources
    /// and falling blocks schedule ticks; flowing water remains unchanged.
    fn update_bonus_neighbors(&mut self, pos: [i32; 3]) -> Result<()> {
        for [dx, dy, dz] in [
            [-1i32, 0i32, 0i32],
            [1, 0, 0],
            [0, 0, -1],
            [0, 0, 1],
            [0, -1, 0],
            [0, 1, 0],
        ] {
            let neighbor = [
                pos[0].wrapping_add(dx),
                pos[1].wrapping_add(dy),
                pos[2].wrapping_add(dz),
            ];
            let state = self.read(neighbor)?;
            if bonus_water_shape_schedules(&state)? {
                self.schedule_water(neighbor, &state)?;
            } else if bonus_falling_shape_schedules(&state) {
                ensure!(
                    self.ticks
                        .schedule(TickRegistry::Block, &state.name, neighbor, 2, 0)?
                        != ScheduleOutcome::MissingChunk,
                    "falling tick container is missing"
                );
            }
            if dy == -1 {
                self.update_snowy_bonus_support(pos)?;
            }
        }
        Ok(())
    }

    /// The placement's lower neighbor sees the new block on its upper face.
    /// A snowy surface changes to false and performs its own shape updates.
    fn update_snowy_bonus_support(&mut self, pos: [i32; 3]) -> Result<()> {
        let below = [pos[0], pos[1].wrapping_sub(1), pos[2]];
        let old = self.read(below)?;
        if !snowy_bonus_neighbor_changes(&old, -1) {
            return Ok(());
        }
        for [dx, dy, dz] in [
            [-1i32, 0i32, 0i32],
            [1, 0, 0],
            [0, 0, -1],
            [0, 0, 1],
            [0, -1, 0],
            [0, 1, 0],
        ] {
            let p = [
                below[0].wrapping_add(dx),
                below[1].wrapping_add(dy),
                below[2].wrapping_add(dz),
            ];
            let state = self.read(p)?;
            let inert = matches!(
                state.name.as_str(),
                "minecraft:air"
                    | "minecraft:cave_air"
                    | "minecraft:void_air"
                    | "minecraft:stone"
                    | "minecraft:dirt"
                    | "minecraft:coarse_dirt"
                    | "minecraft:rooted_dirt"
                    | "minecraft:cobblestone"
            ) && state.properties.is_empty();
            let placed_above = p == pos
                && dy == 1
                && matches!(state.name.as_str(), "minecraft:chest" | "minecraft:torch");
            ensure!(
                inert || placed_above || snowy_bonus_neighbor_inert(&state, dy),
                "snowy bonus support neighbor callback is unsupported: {}",
                state.name
            );
        }
        let mut next = old.clone();
        next.properties.insert("snowy".into(), "false".into());
        self.write_postprocessed_state(below, &old, &next)
    }
}

/// SnowyBlock only changes its snowy flag when its upper neighbor changes.
/// Both bonus chest and torch are non-snow blocks.
fn snowy_bonus_neighbor_inert(state: &BlockState, dy: i32) -> bool {
    if !matches!(
        state.name.as_str(),
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
    ) || state.properties.len() != 1
    {
        return false;
    }
    match state.properties.get("snowy").map(String::as_str) {
        Some("false") => true,
        Some("true") => dy != -1,
        _ => false,
    }
}

fn snowy_bonus_neighbor_changes(state: &BlockState, dy: i32) -> bool {
    dy == -1
        && matches!(
            state.name.as_str(),
            "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
        )
        && state.properties.len() == 1
        && state
            .properties
            .get("snowy")
            .is_some_and(|value| value == "true")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::worldgen::{
        chunk_ticks::{ChunkTicks, ConvertedChunkTicks, SavedTick},
        postprocessing::PostprocessingTask,
    };
    use native_core::postprocessing::PostProcessing;
    use native_world::loaded::{BLOCK_COUNT, Chunk, Section};
    use std::collections::BTreeMap;

    #[test]
    fn inert_region_proof_is_bound_to_the_exact_drop_checkpoint() {
        use native_core::random::{LegacyRandom, XoroshiroRandom};
        use native_resources::packs::ResourceProvider;
        struct Loot;
        impl ResourceProvider for Loot {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/minecraft/loot_table/blocks/ladder.json").then(||
                    br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:ladder"}]}]}"#.to_vec()))
            }
        }
        let mut drops = super::super::postprocessing_drops::GeneratedBlockDrops::new(
            Arc::new(native_resources::loot::BlockLootTables::load(&mut Loot).unwrap()),
            42,
            native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
            LegacyRandom::new(1),
            XoroshiroRandom::new(2),
            true,
        );
        let ladder = BlockState {
            name: "minecraft:ladder".into(),
            properties: BTreeMap::new(),
        };
        drops
            .drop_block(glam::IVec3::new(1, 5, 1), &ladder)
            .unwrap();
        let chunks: Vec<_> = (-1..=1)
            .flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z }))
            .collect();
        let mut world = World::new("minecraft:overworld");
        for &pos in &chunks {
            world.chunks.insert(
                pos,
                Arc::new(Chunk {
                    position: pos,
                    status: Some("minecraft:full".into()),
                    block_light_correct: true,
                    sections: BTreeMap::new(),
                }),
            );
        }
        let blocks = chunks
            .iter()
            .copied()
            .map(|pos| (pos, Vec::new()))
            .collect();
        let entities = chunks
            .iter()
            .copied()
            .map(|pos| (pos, Some(Arc::new(Vec::new()))))
            .collect();
        drops.record_destroy_event(
            [1, 5, 1],
            &ladder,
            Arc::new(world),
            &chunks,
            blocks,
            entities,
        );
        let proof = drops.certify_inert_events(|_| Ok(true)).unwrap();
        let (mut stage, _, chunk) = fixture(false);
        while !stage.poll(chunk, 10).unwrap() {}
        let mut result = stage.finish().unwrap();
        assert!(result.ensure_inert_drops_for_region_draft(&proof).is_err());
        result.set_block_drops_for_test(drops.clone());
        assert!(result.ensure_drops_integrated_for_save().is_err());
        result.ensure_inert_drops_for_region_draft(&proof).unwrap();
        drops
            .drop_block(glam::IVec3::new(2, 5, 1), &ladder)
            .unwrap();
        result.set_block_drops_for_test(drops);
        assert!(result.ensure_inert_drops_for_region_draft(&proof).is_err());
    }

    #[test]
    fn destroy_event_captures_only_materialized_entities_in_dispatch_sections() {
        use native_persistence::nbt::Tag;
        let current_pos = ChunkPos { x: -1, z: 0 };
        let west = ChunkPos { x: -2, z: 0 };
        let distant = ChunkPos { x: 1, z: 0 };
        let tag = |id: &str| Tag::Compound(vec![("id".into(), Tag::String(id.into()))]);
        let mut current = ConvertedBlockEntities::default();
        current.live_records.insert([-1, 1, 1], tag("live"));
        current.live.insert([-1, 1, 1]);
        current.pending_records.insert([-1, 1, 1], tag("shadowed"));
        current.pending.insert([-1, 1, 1]);
        current.pending_records.insert([-2, 1, 1], tag("pending"));
        current.pending.insert([-2, 1, 1]);
        current.live_records.insert([-1, 32, 1], tag("above"));
        current.live.insert([-1, 32, 1]);
        let mut neighbor = ConvertedBlockEntities::default();
        neighbor.live_records.insert([-17, 1, 1], tag("neighbor"));
        neighbor.live.insert([-17, 1, 1]);
        let others = BTreeMap::from([(west, neighbor)]);
        let captured = event_block_entities(
            [-1, 0, 0],
            &[west, current_pos, distant],
            current_pos,
            &current,
            &others,
        )
        .unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[&current_pos], vec![tag("live")]);
        assert_eq!(captured[&west], vec![tag("neighbor")]);
        current.live_records.insert([-1, 1, 1], tag("later"));
        assert_eq!(captured[&current_pos], vec![tag("live")]);
        assert!(
            event_block_entities(
                [-1, 0, 0],
                &[current_pos, ChunkPos { x: 0, z: 0 }],
                current_pos,
                &current,
                &others,
            )
            .is_err()
        );
    }

    fn shadowed_block_entity_scenario() -> Vec<String> {
        use native_persistence::nbt::{Tag, TagType};

        let (mut stage, _, chunk) = fixture(false);
        let state = BlockState {
            name: "minecraft:chest".into(),
            properties: BTreeMap::from([
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        };
        let world = Arc::make_mut(&mut stage.world);
        let id = world.intern_state(state.clone());
        for i in 0..24 {
            assert!(world.set_block_id(i % 16, 8, i / 16, id).unwrap());
        }
        stage.source = Arc::clone(&stage.world);

        let mut pending = PendingPositions::default();
        let mut pending_records = BTreeMap::new();
        let mut live = LivePositions::default();
        let mut live_records = BTreeMap::new();
        for i in 0..24 {
            let pos = [i % 16, 8, i / 16];
            pending.insert(pos);
            pending_records.insert(
                pos,
                Tag::Compound(vec![
                    ("id".into(), Tag::String("DUMMY".into())),
                    ("x".into(), Tag::Int(pos[0])),
                    ("y".into(), Tag::Int(pos[1])),
                    ("z".into(), Tag::Int(pos[2])),
                ]),
            );
            if i % 2 == 0 {
                live.insert(pos);
                live_records.insert(
                    pos,
                    super::super::GeneratedEmptyChest {
                        position: pos,
                        state: state.clone(),
                    }
                    .block_entity(),
                );
            }
        }
        let entities = ConvertedBlockEntities {
            live_records,
            pending_records,
            pending: pending.converted_copy().unwrap(),
            live,
        };
        stage
            .set_block_entities(BTreeMap::from([(chunk, entities)]))
            .unwrap();
        let format_positions = |positions: Vec<[i32; 3]>| {
            positions
                .into_iter()
                .map(|pos| (pos[0] + pos[2] * 16).to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let format_saved = |value: Tag| {
            let Tag::List {
                element_type: TagType::Compound,
                values,
            } = value
            else {
                panic!("missing saved block entity list")
            };
            let positions = values
                .into_iter()
                .map(|tag| {
                    assert_eq!(tag.get("id"), Some(&Tag::String("minecraft:chest".into())));
                    assert_eq!(tag.get("keepPacked"), Some(&Tag::Byte(0)));
                    let number = |name| match tag.get(name) {
                        Some(Tag::Int(value)) => *value,
                        _ => panic!("missing saved entity coordinate"),
                    };
                    [number("x"), number("y"), number("z")]
                })
                .collect();
            format_positions(positions)
        };

        let mut rows = vec![format!(
            "pending_before {}",
            format_positions(stage.block_entities[&chunk].pending.positions().unwrap())
        )];
        stage.required.clear();
        let saved = stage.capture_deferred_block_entities(chunk).unwrap();
        rows.push(format!("save {}", format_saved(saved)));
        let entities = &stage.block_entities[&chunk];
        assert_eq!(entities.live_records.len(), 24);
        assert_eq!(entities.pending_records.len(), 12);
        assert!(
            entities
                .pending
                .members()
                .iter()
                .all(|pos| entities.live_records.contains_key(pos))
        );
        rows.push(format!(
            "pending_after_save {}",
            format_positions(entities.pending.positions().unwrap())
        ));

        stage.required.insert(chunk);
        while !stage.poll(chunk, 10).unwrap() {}
        let entities = &stage.block_entities[&chunk];
        assert!(entities.pending_records.is_empty());
        rows.push(format!(
            "pending_after_post {}",
            format_positions(entities.pending.positions().unwrap())
        ));
        rows.push(format!(
            "post_save {}",
            format_saved(entities.saved().unwrap())
        ));
        let mut pending_after_post = entities.pending.clone();
        stage.finish().unwrap();
        for pos in [
            [0, 8, 2],
            [11, 0, 0],
            [9, 8, 1],
            [11, 8, 1],
            [14, 8, 1],
            [15, 8, 1],
        ] {
            pending_after_post.insert(pos);
        }
        rows.push(format!(
            "pending_reinsert {}",
            format_positions(pending_after_post.positions().unwrap())
        ));
        rows
    }

    #[test]
    fn shadowed_pending_entities_survive_save_and_clear_after_postprocessing() {
        let rows = shadowed_block_entity_scenario();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[3], "pending_after_post ");
        assert_eq!(rows[5], "pending_reinsert 25,27,30,31,11,32");
    }

    #[test]
    fn inconsistent_pending_records_cannot_be_saved_or_discarded() {
        use native_persistence::nbt::Tag;

        let (mut stage, _, chunk) = fixture(false);
        let position = [1, 8, 1];
        stage
            .block_entities
            .get_mut(&chunk)
            .unwrap()
            .pending_records
            .insert(position, Tag::Compound(vec![]));
        assert!(stage.block_entities[&chunk].saved().is_err());
        stage.required.clear();
        assert!(stage.capture_deferred_block_entities(chunk).is_err());
        assert!(
            stage.block_entities[&chunk]
                .pending_records
                .contains_key(&position)
        );
        stage.required.insert(chunk);
        assert!(stage.poll(chunk, 100).is_err());
        assert!(
            stage.block_entities[&chunk]
                .pending_records
                .contains_key(&position)
        );
        assert!(stage.finish().is_err());
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn shadowed_pending_entities_match_java_level_chunk() {
        let java = java_results(
            "ConvertedBlockEntityShadowOracle",
            include_str!("../../tests/java/ConvertedBlockEntityShadowOracle.java"),
        );
        assert_eq!(java[0], "replaced true");
        assert_eq!(java[1..], shadowed_block_entity_scenario());
    }

    #[test]
    fn missing_block_entity_storage_invalidates_direct_postprocessing() {
        let (mut stage, _, chunk) = fixture(false);
        stage.block_entities.remove(&chunk);
        assert!(stage.poll(chunk, 1).is_err());
        assert!(stage.finish().is_err());

        let (mut stage, _) = bonus_chest_fixture();
        let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !stage.poll(chunk, 10).unwrap() {}
        }
        stage.block_entities.remove(&ChunkPos { x: 0, z: 0 });
        assert!(
            stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut native_core::random::LegacyRandom::new(4),
                    [0, 8, 0],
                )
                .is_err()
        );
        assert!(stage.finish().is_err());
    }

    fn snowy_test_tags(tagged: bool) -> Arc<native_resources::ore_feature::OreBlockTags> {
        use native_resources::{
            ore_feature::OreBlockTags,
            packs::{ResourceId, ResourceProvider},
        };
        struct Tags(bool);
        impl ResourceProvider for Tags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/minecraft/tags/block/snow.json" {
                    Ok(Some(if self.0 {
                        br#"{"values":["minecraft:stone","minecraft:water","minecraft:snow","minecraft:oak_fence"]}"#
                            .to_vec()
                    } else {
                        br#"{"values":[]}"#.to_vec()
                    }))
                } else {
                    Ok(None)
                }
            }
        }
        let registry = [
            "minecraft:stone",
            "minecraft:water",
            "minecraft:snow",
            "minecraft:oak_fence",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let ids = BTreeSet::from([ResourceId::parse("minecraft:snow").unwrap()]);
        Arc::new(OreBlockTags::load(&mut Tags(tagged), &registry, &ids).unwrap())
    }

    fn snowy_shape_trace() -> Vec<String> {
        let directions = [
            ("down", [0, -1, 0]),
            ("up", [0, 1, 0]),
            ("north", [0, 0, -1]),
            ("south", [0, 0, 1]),
            ("west", [-1, 0, 0]),
            ("east", [1, 0, 0]),
        ];
        let mut result = Vec::new();
        for tagged in [false, true] {
            let tags = snowy_test_tags(tagged);
            for name in ["grass_block", "podzol", "mycelium"] {
                for snowy in [false, true] {
                    let state = BlockState {
                        name: format!("minecraft:{name}"),
                        properties: BTreeMap::from([("snowy".into(), snowy.to_string())]),
                    };
                    for (direction_name, direction) in directions {
                        for neighbor_name in ["stone", "water", "snow"] {
                            let neighbor = BlockState {
                                name: format!("minecraft:{neighbor_name}"),
                                properties: BTreeMap::new(),
                            };
                            let next =
                                snowy_shape_update(&state, direction, &neighbor, Some(&tags))
                                    .unwrap();
                            result.push(format!(
                                "{tagged} {name} {snowy} {direction_name} {neighbor_name} {} {}",
                                next.properties["snowy"],
                                native_core::random::LegacyRandom::new(42).next_long()
                            ));
                        }
                    }
                }
            }
        }
        result
    }

    #[test]
    fn snowy_shape_requires_known_tags_only_for_upper_neighbor() {
        let state = BlockState {
            name: "minecraft:grass_block".into(),
            properties: BTreeMap::from([("snowy".into(), "true".into())]),
        };
        let neighbor = BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        };
        assert_eq!(
            snowy_shape_update(&state, [1, 0, 0], &neighbor, None).unwrap(),
            state
        );
        assert!(snowy_shape_update(&state, [0, 1, 0], &neighbor, None).is_err());
        assert_eq!(snowy_shape_trace().len(), 216);
    }

    #[test]
    fn marked_snowy_surface_uses_active_snow_tag() {
        use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};
        struct HeightTags;
        impl ResourceProvider for HeightTags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path.ends_with("blocks_motion_in_heightmap.json")
                    || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
                {
                    Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:grass_block"]}"#.to_vec(),
                    ))
                } else {
                    Ok(None)
                }
            }
        }
        let registry = ["minecraft:stone", "minecraft:grass_block"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        for tagged in [false, true] {
            let (mut stage, _, chunk) = fixture(false);
            let world = Arc::make_mut(&mut stage.world);
            let stone = world.block_id(0, 0, 0).unwrap();
            Arc::make_mut(
                Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                    .sections
                    .get_mut(&0)
                    .unwrap(),
            )
            .blocks
            .as_mut()
            .unwrap()
            .fill(stone);
            let grass = world.intern_state(BlockState {
                name: "minecraft:grass_block".into(),
                properties: BTreeMap::from([("snowy".into(), "false".into())]),
            });
            world.set_block_id(8, 8, 8, grass).unwrap();
            stage.source = Arc::clone(&stage.world);
            stage.set_snow_tags(Some(snowy_test_tags(tagged)));
            stage.heightmap_tags = Some(Arc::new(
                HeightmapTags::load(&mut HeightTags, &registry).unwrap(),
            ));
            let mut marks = PostProcessing::new(0, 16).unwrap();
            marks.mark(8, 8, 8);
            stage
                .region
                .tasks
                .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
            let original = stage.source.block(8, 8, 8).unwrap().clone();
            while !stage.poll(chunk, 1).unwrap() {}
            let guard = stage.creature_spawn_terrain_guard().unwrap();
            assert_eq!(
                guard
                    .check_block(glam::IVec3::new(8, 8, 8), &original)
                    .is_ok(),
                !tagged
            );
            let height = stage.heightmaps[&chunk].first_available_heights(8, 8)[0];
            assert!(
                guard
                    .check_height(
                        8,
                        8,
                        native_resources::mob_spawn_placement::MobSpawnHeightmap::WorldSurface,
                        true,
                        height,
                    )
                    .is_ok()
            );
            if tagged {
                assert!(
                    guard
                        .check_height(
                            8,
                            8,
                            native_resources::mob_spawn_placement::MobSpawnHeightmap::WorldSurface,
                            true,
                            height - 1,
                        )
                        .is_err()
                );
            }
            assert!(
                guard
                    .check_block(glam::IVec3::ZERO, stage.source.block(0, 0, 0).unwrap(),)
                    .is_ok()
            );
            assert!(
                guard
                    .check_height(
                        0,
                        0,
                        native_resources::mob_spawn_placement::MobSpawnHeightmap::WorldSurface,
                        false,
                        0,
                    )
                    .is_ok()
            );
            assert!(
                guard
                    .check_height(
                        0,
                        0,
                        native_resources::mob_spawn_placement::MobSpawnHeightmap::WorldSurface,
                        false,
                        16,
                    )
                    .is_err()
            );
            let result = stage.finish().unwrap();
            assert_eq!(
                result.world.block(8, 8, 8).unwrap().properties["snowy"],
                tagged.to_string()
            );
            assert_eq!(result.edits.len(), usize::from(tagged));
        }
    }

    fn resumed_creature_height_trace() -> Vec<String> {
        use native_persistence::heightmap::{
            BlockHeightFlags, FullHeightmaps, GeneratedHeightmaps, HeightBounds,
            encode_generated_heightmaps, generated_full_heightmaps,
        };
        use native_resources::mob_spawn_placement::MobSpawnHeightmap;

        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let mut original = [0; 256];
        original[0] = 8;
        let kinds = [
            (MobSpawnHeightmap::WorldSurface, "WORLD_SURFACE"),
            (MobSpawnHeightmap::OceanFloor, "OCEAN_FLOOR"),
            (MobSpawnHeightmap::MotionBlocking, "MOTION_BLOCKING"),
            (
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                "MOTION_BLOCKING_NO_LEAVES",
            ),
        ];
        let mut trace = Vec::new();
        for primed in [false, true] {
            for edit in ["none", "same", "raised", "liquid"] {
                let present = primed.then_some(&original);
                let source = encode_generated_heightmaps(
                    bounds,
                    &GeneratedHeightmaps {
                        world_surface: present,
                        ocean_floor: present,
                        motion_blocking: present,
                        motion_blocking_no_leaves: present,
                        ..Default::default()
                    },
                )
                .unwrap();
                let converted = generated_full_heightmaps(bounds, &source).unwrap();
                let mut maps = FullHeightmaps::from_converted(bounds, &converted).unwrap();
                if edit != "none" {
                    let y = if edit == "same" { 7 } else { 10 };
                    maps.update_after_change(
                        0,
                        y,
                        0,
                        BlockHeightFlags {
                            is_air: false,
                            blocks_motion: edit != "liquid",
                            blocks_motion_no_leaves: edit != "liquid",
                            has_fluid: edit == "liquid",
                        },
                        |_, _, _| unreachable!(),
                    )
                    .unwrap();
                }
                let heights = maps.first_available_heights(0, 0);
                let guard = super::super::GeneratedCreatureTerrainGuard::new(
                    Arc::new(World::new("minecraft:overworld")),
                    BTreeSet::from([ChunkPos { x: 0, z: 0 }]),
                    if edit == "none" {
                        BTreeMap::new()
                    } else {
                        BTreeMap::from([((0, 0), heights)])
                    },
                    0,
                );
                for ((kind, name), height) in kinds.into_iter().zip(heights) {
                    assert_eq!(
                        guard.check_height(0, 0, kind, primed, 8).is_ok(),
                        height == 8,
                        "{primed} {edit} {name}"
                    );
                    trace.push(format!("{primed} {edit} {name} 8 {height}"));
                }
            }
        }
        trace
    }

    #[test]
    fn resumed_creature_height_guard_checks_converted_maps() {
        let trace = resumed_creature_height_trace();
        assert_eq!(trace.len(), 32);
        assert!(trace.contains(&"false none WORLD_SURFACE 8 0".into()));
        assert!(trace.contains(&"false same WORLD_SURFACE 8 8".into()));
        assert!(trace.contains(&"true raised MOTION_BLOCKING_NO_LEAVES 8 11".into()));
        assert!(trace.contains(&"true liquid OCEAN_FLOOR 8 8".into()));
        assert!(trace.contains(&"true liquid WORLD_SURFACE 8 11".into()));
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn resumed_creature_height_maps_match_java() {
        assert_eq!(
            java_results(
                "ResumedCreatureHeightOracle",
                include_str!("../../tests/java/ResumedCreatureHeightOracle.java"),
            ),
            resumed_creature_height_trace()
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn snowy_shape_updates_match_java_and_active_tags() {
        assert_eq!(
            java_results(
                "GeneratedSnowyShapeOracle",
                include_str!("../../tests/java/GeneratedSnowyShapeOracle.java")
            ),
            snowy_shape_trace()
        );
    }

    pub(super) fn fixture_maps(surface: i32) -> native_persistence::heightmap::FullHeightmaps {
        use native_persistence::heightmap::{
            FullHeightmaps, GeneratedHeightmaps, HeightBounds, encode_generated_heightmaps,
            generated_full_heightmaps,
        };
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let mut heights = [0; 256];
        heights[8 + 8 * 16] = surface;
        let source = encode_generated_heightmaps(
            bounds,
            &GeneratedHeightmaps {
                world_surface: Some(&heights),
                ..Default::default()
            },
        )
        .unwrap();
        FullHeightmaps::from_converted(bounds, &generated_full_heightmaps(bounds, &source).unwrap())
            .unwrap()
    }

    pub(super) fn fixture(unsupported: bool) -> (GeneratedPostprocessing, Arc<World>, ChunkPos) {
        let pos = ChunkPos { x: 0, z: 0 };
        let mut world = World::new("minecraft:overworld");
        let state = |name: &str| BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::new(),
        };
        let stone = world.intern_state(state("stone"));
        let sand = world.intern_state(state("sand"));
        let red = world.intern_state(state("red_sand"));
        let gravel = world.intern_state(state("gravel"));
        let unknown = world.intern_state(state("oak_log"));
        let mut blocks = Box::new([stone; BLOCK_COUNT]);
        let index = |x: usize| x + 8 * 16 + 8 * 256;
        blocks[index(8)] = sand;
        blocks[index(9)] = if unsupported { unknown } else { red };
        blocks[index(10)] = gravel;
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:spawn".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let world = Arc::new(world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        for x in [8, 8, 9, 10] {
            marks.mark(x, 8, 8);
        }
        let task = PostprocessingTask::new(Arc::new(marks), pos);
        let ticks = ConvertedChunkTicks {
            blocks: ChunkTicks::from_saved(
                pos,
                vec![SavedTick {
                    kind: "minecraft:sand".into(),
                    position: [8, 8, 8],
                    delay: 0,
                    priority: 0,
                }],
            )
            .unwrap(),
            fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
        };
        let region = ConvertedPostprocessingRegion {
            tasks: BTreeMap::from([(pos, task)]),
            ticks: RegionTicks::new(BTreeMap::from([(pos, ticks)]), 100, 2).unwrap(),
        };
        (
            GeneratedPostprocessing::new(
                Arc::clone(&world),
                0,
                16,
                region,
                None,
                None,
                BTreeMap::from([(pos, fixture_maps(0))]),
                None,
            ),
            world,
            pos,
        )
    }

    pub(crate) fn captured_append_fixture() -> (
        super::super::CarvedTerrainWorld,
        GeneratedPostprocessing,
        ChunkPos,
    ) {
        let (mut stage, source, pos) = fixture(false);
        let terrain = super::super::CarvedTerrainWorld::new(super::super::MaterializedTerrain {
            world: (*source).clone(),
            position: pos,
            seed: 42,
            min_y: 0,
            height: 16,
            postprocessing: vec![false; BLOCK_COUNT].into(),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        });
        stage.source = terrain.snapshot();
        stage.world = terrain.snapshot();
        (terrain, stage, pos)
    }

    pub(super) fn append_chunk(position: ChunkPos, seed: i64) -> super::super::MaterializedTerrain {
        let mut world = World::new("minecraft:overworld");
        let id = world.intern_state(BlockState {
            name: "minecraft:diamond_block".into(),
            properties: BTreeMap::new(),
        });
        world.chunks.insert(
            position,
            Arc::new(Chunk {
                position,
                status: Some("minecraft:carvers".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(Box::new([id; BLOCK_COUNT])),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        super::super::MaterializedTerrain {
            world,
            position,
            seed,
            min_y: 0,
            height: 16,
            postprocessing: vec![false; BLOCK_COUNT].into(),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        }
    }

    #[test]
    fn captured_terrain_append_preserves_postprocessing_edits_and_heightmaps() -> Result<()> {
        let (terrain, mut stage, original) = captured_append_fixture();
        while !stage.poll(original, 10)? {}
        let position = BlockPosition { x: 1, y: 8, z: 1 };
        let world = Arc::make_mut(&mut stage.world);
        let before = world.block_id(position.x, position.y, position.z).unwrap();
        let barrel = world.intern_state(BlockState {
            name: "minecraft:barrel".into(),
            properties: BTreeMap::new(),
        });
        world
            .set_block_id(position.x, position.y, position.z, barrel)
            .unwrap();
        stage.edits.push(position);
        stage.edit_states.push((before, barrel));
        let ticks = stage.ticks().activated_snapshot();
        let previous_world = stage.world.clone();
        let revision = terrain.mob_heightmap_revision(original)?;
        let neighbor = ChunkPos { x: 1, z: 0 };
        let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
        assert!(append.insert(&append_chunk(neighbor, 43)).is_err());
        append.insert(&append_chunk(neighbor, 42))?;
        assert!(append.insert(&append_chunk(neighbor, 42)).is_err());
        let (expanded, rebased, proof) = append.finish()?;

        assert!(Arc::ptr_eq(&stage.world, &previous_world));
        assert!(!terrain.snapshot().chunks.contains_key(&neighbor));
        assert!(Arc::ptr_eq(
            &terrain.snapshot().chunks[&original],
            &expanded.snapshot().chunks[&original]
        ));
        assert_eq!(rebased.ticks().activated_snapshot(), ticks);
        assert_eq!(
            rebased.world.state(barrel).unwrap().name,
            "minecraft:barrel"
        );
        assert_eq!(
            rebased.world.block(1, 8, 1).unwrap().name,
            "minecraft:barrel"
        );
        assert_eq!(
            rebased.world.block(16, 0, 0).unwrap().name,
            "minecraft:diamond_block"
        );
        assert_eq!(
            expanded.snapshot().block(1, 8, 1).unwrap().name,
            "minecraft:stone"
        );
        let completed = rebased.finish()?;
        let changes = completed.block_changes_for_chunk(original)?;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].expected.name, "minecraft:stone");
        assert_eq!(changes[0].replacement.name, "minecraft:barrel");

        assert!(revision.is_current(&terrain));
        assert!(!revision.is_current(&expanded));
        let rebound = revision.rebase_after_append(&proof, &terrain, &expanded)?;
        assert!(rebound.is_current(&expanded));
        let mut stale = expanded.clone();
        stale.final_heightmaps.insert(
            original,
            Arc::new(super::super::ore::FinalHeightmaps {
                values: Box::new([[0; 256]; 4]),
                primed: 1,
            }),
        );
        assert!(
            revision
                .rebase_after_append(&proof, &terrain, &stale)
                .is_err()
        );
        assert!(
            revision
                .rebase_after_append(&proof, &expanded, &terrain)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn captured_terrain_append_resumes_an_active_callback_without_replaying_ticks() -> Result<()> {
        let (terrain, mut paused, original) = captured_append_fixture();
        assert_eq!(
            paused.try_poll(original, 1)?,
            PostprocessingAttempt::Progress { complete: false }
        );
        assert_eq!(paused.active, Some(original));
        let mut direct = paused.clone();
        let mut append = terrain.begin_captured_postprocessing_append(&paused)?;
        append.insert(&append_chunk(ChunkPos { x: 1, z: 0 }, 42))?;
        let (_, mut resumed, _) = append.finish()?;
        assert_eq!(resumed.active, Some(original));
        while !direct.poll(original, 1)? {}
        while !resumed.poll(original, 1)? {}
        let direct = direct.finish()?;
        let resumed = resumed.finish()?;
        assert_eq!(
            direct.ticks().activated_snapshot(),
            resumed.ticks().activated_snapshot()
        );
        assert_eq!(
            direct.ticks().registration_order(),
            resumed.ticks().registration_order()
        );
        assert_eq!(direct.edits, resumed.edits);
        assert_eq!(direct.light_checks, resumed.light_checks);
        assert_eq!(direct.chunks, resumed.chunks);
        Ok(())
    }

    #[test]
    fn captured_terrain_append_rejects_observed_or_incompatible_sources() -> Result<()> {
        let (terrain, mut stage, _) = captured_append_fixture();
        let neighbor = ChunkPos { x: 1, z: 0 };
        let source = terrain.snapshot();
        stage.read_chunks.borrow_mut().insert(neighbor);
        let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
        assert!(append.insert(&append_chunk(neighbor, 42)).is_err());
        assert!(append.finish().is_err());
        assert!(Arc::ptr_eq(&source, &terrain.snapshot()));
        assert!(Arc::ptr_eq(&source, &stage.world));
        stage.read_chunks.borrow_mut().clear();
        stage.world = Arc::new(World::new("minecraft:overworld"));
        assert!(
            terrain
                .begin_captured_postprocessing_append(&stage)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn captured_terrain_append_restores_saved_heightmaps_and_marks() -> Result<()> {
        use native_persistence::{
            heightmap::{
                GeneratedHeightmaps, HeightBounds, SavedGenerationHeightmaps,
                encode_generated_heightmaps,
            },
            nbt::{NamedTag, Tag},
        };
        use native_resources::mob_spawn_placement::MobSpawnHeightmap;

        let (terrain, stage, original) = captured_append_fixture();
        let neighbor = ChunkPos { x: 2, z: 0 };
        let saved = append_chunk(neighbor, 42);
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let surface = [9; 256];
        let encoded = encode_generated_heightmaps(
            bounds,
            &GeneratedHeightmaps {
                world_surface: Some(&surface),
                ..Default::default()
            },
        )?;
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("Heightmaps".into(), encoded)]),
        };
        let maps = SavedGenerationHeightmaps::read(&document, bounds)?;
        let wrong = SavedGenerationHeightmaps::read(
            &document,
            HeightBounds {
                min_y: -16,
                max_y: 16,
            },
        )?;
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(32, 8, 1);
        let mut append = terrain.begin_captured_postprocessing_append(&stage)?;
        assert!(
            append
                .insert_saved_chunk(&saved.world, neighbor, &wrong, Some(&marks))
                .is_err()
        );
        append.insert_saved_chunk(&saved.world, neighbor, &maps, Some(&marks))?;
        let (expanded, rebased, _) = append.finish()?;

        assert_eq!(
            expanded.primed_mob_spawn_height(32, 1, MobSpawnHeightmap::WorldSurface)?,
            Some(9)
        );
        assert_eq!(
            expanded.carver_postprocessing(neighbor).unwrap().sections(),
            marks.sections()
        );
        assert_eq!(
            rebased.world.block(32, 0, 0).unwrap().name,
            "minecraft:diamond_block"
        );
        assert!(Arc::ptr_eq(&expanded.world, &rebased.world));
        assert!(Arc::ptr_eq(
            &terrain.world.chunks[&original],
            &expanded.world.chunks[&original]
        ));
        assert!(!terrain.world.chunks.contains_key(&neighbor));
        Ok(())
    }

    #[test]
    fn postprocessed_tick_rebase_is_transactional_and_invalidates_old_preparations() -> Result<()> {
        let (mut stage, source, pos) = fixture(false);
        stage.region.ticks.begin_generated_replay()?;
        while !stage.poll(pos, 10)? {}
        let mut completed = stage.finish()?;
        let original_ticks = completed.ticks().activated_snapshot();
        let original_identity = Arc::clone(&completed.identity);
        let expected = completed
            .ticks()
            .rebase_generated(220, 700)?
            .activated_snapshot();
        let stale = completed.prepare_tick_rebase(300, 800)?;
        let prepared = completed.prepare_tick_rebase(220, 700)?;

        let guard = completed.begin_tick_rebase(prepared).ok().unwrap();
        let prepared = guard.cancel();
        assert_eq!(completed.ticks().activated_snapshot(), original_ticks);
        assert!(Arc::ptr_eq(&completed.identity, &original_identity));
        let guard = completed.begin_tick_rebase(prepared).ok().unwrap();
        let previous = guard.commit();
        assert_eq!(previous.activated_snapshot(), original_ticks);
        assert_eq!(completed.ticks().activated_snapshot(), expected);
        assert!(!Arc::ptr_eq(&completed.identity, &original_identity));
        assert!(Arc::ptr_eq(&completed.source, &source));
        assert!(completed.begin_tick_rebase(stale).is_err());
        assert_eq!(completed.ticks().activated_snapshot(), expected);
        Ok(())
    }

    #[test]
    fn partial_postprocessing_rebases_without_repeating_finished_callbacks() -> Result<()> {
        let (mut stage, _, pos) = fixture(false);
        stage.region.ticks.begin_generated_replay()?;
        assert_eq!(
            stage.try_poll(pos, 1)?,
            PostprocessingAttempt::Progress { complete: false }
        );
        let before = stage.ticks().activated_snapshot();
        let before_world = Arc::clone(&stage.world);
        let before_edits = stage.edits.clone();
        assert!(
            stage
                .rebase_tick_clock(220, 700, |_| bail!("changed live queue"), || Ok(()))
                .is_err()
        );
        assert!(
            stage
                .rebase_tick_clock(220, 700, |_| Ok(()), || bail!("timestamp update failed"))
                .is_err()
        );
        assert_eq!(stage.ticks().activated_snapshot(), before);
        assert!(Arc::ptr_eq(&stage.world, &before_world));
        assert_eq!(stage.edits, before_edits);
        let previous = stage.rebase_tick_clock(220, 700, |_| Ok(()), || Ok(()))?;
        assert_eq!(previous.activated_snapshot(), before);
        while !stage.poll(pos, 1)? {}
        let completed = stage.finish()?;

        let (mut direct, _, _) = fixture(false);
        direct.region.ticks = RegionTicks::new(
            BTreeMap::from([(
                pos,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(
                        pos,
                        vec![SavedTick {
                            kind: "minecraft:sand".into(),
                            position: [8, 8, 8],
                            delay: 0,
                            priority: 0,
                        }],
                    )?,
                    fluids: ChunkTicks::from_saved(pos, vec![])?,
                },
            )]),
            220,
            700,
        )?;
        direct.region.ticks.begin_generated_replay()?;
        while !direct.poll(pos, 1)? {}
        let direct = direct.finish()?;
        assert_eq!(
            completed.ticks().activated_snapshot(),
            direct.ticks().activated_snapshot()
        );
        assert_eq!(completed.edits, direct.edits);
        assert_eq!(completed.light_checks, direct.light_checks);
        Ok(())
    }

    #[test]
    fn postprocessed_block_history_keeps_intermediate_states_and_checks_provenance() {
        let (mut stage, _, chunk) = fixture(false);
        while !stage.poll(chunk, 10).unwrap() {}
        let mut completed = stage.finish().unwrap();
        let position = BlockPosition { x: 1, y: 8, z: 1 };
        let world = Arc::make_mut(&mut completed.world);
        let original = world.block_id(position.x, position.y, position.z).unwrap();
        let barrel = world.intern_state(BlockState {
            name: "minecraft:barrel".into(),
            properties: BTreeMap::new(),
        });
        completed.sealed_world = Arc::clone(&completed.world);
        completed.edits = vec![position, position];
        completed.sealed_edits = completed.edits.clone();
        completed.edit_states = vec![(original, barrel), (barrel, original)];

        let changes = completed.block_changes_for_chunk(chunk).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].expected.name, "minecraft:stone");
        assert_eq!(changes[0].replacement.name, "minecraft:barrel");
        assert_eq!(changes[1].expected.name, "minecraft:barrel");
        assert_eq!(changes[1].replacement.name, "minecraft:stone");
        assert!(
            completed
                .block_changes_for_chunk(ChunkPos { x: 1, z: 0 })
                .is_err()
        );

        completed.edit_states[1] = (original, original);
        assert!(completed.block_changes_for_chunk(chunk).is_err());
        completed.edit_states[1] = (barrel, barrel);
        assert!(completed.block_changes_for_chunk(chunk).is_err());
        completed.edit_states.pop();
        assert!(completed.block_changes_for_chunk(chunk).is_err());
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn postprocessed_poi_snapshot_rejects_intermediate_poi_changes() -> Result<()> {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let (mut stage, _, chunk) = fixture(false);
        while !stage.poll(chunk, 10)? {}
        let mut completed = stage.finish()?;
        completed.ensure_poi_unchanged(chunk, &registry)?;
        let position = BlockPosition { x: 1, y: 8, z: 1 };
        let world = Arc::make_mut(&mut completed.world);
        let original = world.block_id(position.x, position.y, position.z).unwrap();
        let barrel = world.intern_state(BlockState {
            name: "minecraft:barrel".into(),
            properties: registry.default_properties("minecraft:barrel").unwrap(),
        });
        completed.sealed_world = Arc::clone(&completed.world);
        completed.edits = vec![position, position];
        completed.sealed_edits = completed.edits.clone();
        completed.edit_states = vec![(original, barrel), (barrel, original)];
        let error = completed
            .ensure_poi_unchanged(chunk, &registry)
            .unwrap_err();
        assert!(format!("{error:#}").contains("ordered reconciliation"));
        Ok(())
    }

    #[test]
    fn captured_upgrade_ticks_retry_and_preserve_java_order() -> Result<()> {
        use super::super::postprocessing::{ConvertedChunkPostprocessing, UpgradeTicks};
        let (mut stage, _, chunk) = fixture(false);
        let neighbor = ChunkPos { x: 1, z: 0 };
        let world = Arc::make_mut(&mut stage.world);
        let mut next = (**world.chunks.get(&chunk).unwrap()).clone();
        next.position = neighbor;
        world.chunks.insert(neighbor, Arc::new(next));
        let flowing = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "1".into())]),
        });
        world.set_block_id(11, 8, 8, flowing).unwrap();
        stage.source = Arc::clone(&stage.world);
        let saved = |kind: &str, position, delay, priority| SavedTick {
            kind: kind.into(),
            position,
            delay,
            priority,
        };
        let upgrade = UpgradeTicks {
            blocks: vec![
                saved("minecraft:air", [9, 8, 8], 5, -2),
                saved("minecraft:sand", [8, 8, 8], 7, 1),
                saved("minecraft:stone", [16, 8, 8], 3, 2),
            ],
            fluids: vec![
                saved("minecraft:empty", [9, 8, 8], 4, 0),
                saved("minecraft:empty", [11, 8, 8], 6, 1),
                saved("minecraft:water", [8, 8, 8], 8, -1),
                saved("minecraft:water", [8, 8, 8], 9, 2),
            ],
        };
        let empty = Arc::new(PostProcessing::new(0, 16).unwrap());
        stage.region.tasks.insert(
            chunk,
            PostprocessingTask::new(Arc::clone(&empty), chunk).with_upgrade_ticks(upgrade)?,
        );
        let before = stage.region.ticks.chunk(chunk).unwrap().blocks.pack(100);
        assert_eq!(
            stage.try_poll(chunk, 64)?,
            PostprocessingAttempt::NeedsChunk(neighbor)
        );
        assert_eq!(stage.region.ticks.next_sub_tick(), 2);
        assert_eq!(
            stage.region.ticks.chunk(chunk).unwrap().blocks.pack(100),
            before
        );
        stage.register_retry_neighbor(
            neighbor,
            ConvertedChunkPostprocessing {
                task: PostprocessingTask::new(empty, neighbor).with_upgrade_ticks(
                    UpgradeTicks {
                        blocks: vec![saved("minecraft:dirt", [16, 8, 8], 1, 0)],
                        fluids: vec![],
                    },
                )?,
                ticks: ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(neighbor, vec![])?,
                    fluids: ChunkTicks::from_saved(neighbor, vec![])?,
                },
            },
            ConvertedBlockEntities::default(),
            fixture_maps(0),
            None,
        )?;
        assert_eq!(
            stage.try_poll(chunk, 64)?,
            PostprocessingAttempt::Progress { complete: true }
        );
        let done = stage.clone().finish()?;
        assert!(done.deferred_postprocessing_data(neighbor).is_err());
        let blocks = done.ticks().chunk(chunk).unwrap().blocks.pack(100);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1], saved("minecraft:red_sand", [9, 8, 8], 5, -2));
        assert_eq!(
            done.ticks().chunk(neighbor).unwrap().blocks.pack(100),
            vec![saved("minecraft:stone", [16, 8, 8], 3, 2)]
        );
        assert_eq!(
            done.ticks().chunk(chunk).unwrap().fluids.pack(100),
            vec![
                saved("minecraft:empty", [9, 8, 8], 4, 0),
                saved("minecraft:flowing_water", [11, 8, 8], 6, 1),
                saved("minecraft:water", [8, 8, 8], 8, -1),
            ]
        );
        assert_eq!(done.ticks().next_sub_tick(), 9);
        stage.request_converted_chunk(neighbor)?;
        assert_eq!(
            stage.try_poll(neighbor, 64)?,
            PostprocessingAttempt::Progress { complete: true }
        );
        let completed = stage.finish()?;
        assert_eq!(
            completed.ticks().chunk(neighbor).unwrap().blocks.pack(100),
            vec![
                saved("minecraft:stone", [16, 8, 8], 3, 2),
                saved("minecraft:dirt", [16, 8, 8], 1, 0),
            ]
        );
        assert_eq!(completed.ticks().next_sub_tick(), 10);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn captured_upgrade_ticks_match_java() {
        assert_eq!(
            java_results(
                "CapturedUpgradeTickOracle",
                include_str!("../../tests/java/CapturedUpgradeTickOracle.java"),
            ),
            vec![
                "block0 minecraft:sand 8 8 8 0 0",
                "block0 minecraft:red_sand 9 8 8 5 -2",
                "block1 minecraft:stone 16 8 8 3 2",
                "fluid0 minecraft:empty 9 8 8 4 0",
                "fluid0 minecraft:flowing_water 11 8 8 6 1",
                "fluid0 minecraft:water 8 8 8 8 -1",
                "counter 9",
            ]
        );
    }

    fn fence_postprocessing_trace(mode: &str) -> String {
        use native_resources::{
            ore_feature::OreBlockTags,
            packs::{ResourceId, ResourceProvider},
        };
        struct Tags {
            air: bool,
            rail: bool,
        }
        impl ResourceProvider for Tags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                let value = match path {
                    "data/minecraft/tags/block/fences.json" => {
                        if self.air {
                            r#"{"values":["minecraft:oak_fence","minecraft:nether_brick_fence","minecraft:air"]}"#
                        } else if self.rail {
                            r#"{"values":["minecraft:oak_fence","minecraft:nether_brick_fence","minecraft:rail"]}"#
                        } else {
                            r#"{"values":["minecraft:oak_fence","minecraft:nether_brick_fence"]}"#
                        }
                    }
                    "data/minecraft/tags/block/wooden_fences.json" => {
                        if self.air {
                            r#"{"values":["minecraft:oak_fence","minecraft:air"]}"#
                        } else if self.rail {
                            r#"{"values":["minecraft:oak_fence","minecraft:rail"]}"#
                        } else {
                            r#"{"values":["minecraft:oak_fence"]}"#
                        }
                    }
                    "data/minecraft/tags/block/shulker_boxes.json" => r#"{"values":[]}"#,
                    "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                        r#"{"values":["minecraft:stone","minecraft:spruce_planks","minecraft:oak_log","minecraft:oak_fence","minecraft:nether_brick_fence","minecraft:oak_fence_gate"]}"#
                    }
                    _ => return Ok(None),
                };
                Ok(Some(value.as_bytes().to_vec()))
            }
        }
        let registry = [
            "air",
            "stone",
            "oak_fence",
            "nether_brick_fence",
            "oak_fence_gate",
            "spruce_planks",
            "oak_log",
            "rail",
            "powered_rail",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let ids = [
            "minecraft:fences",
            "minecraft:wooden_fences",
            "minecraft:shulker_boxes",
        ]
        .into_iter()
        .map(|name| ResourceId::parse(name).unwrap())
        .collect();
        let (mut stage, _, chunk) = fixture(false);
        stage.set_fence_tags(Some(Arc::new(
            OreBlockTags::load(
                &mut Tags {
                    air: mode == "tag_air",
                    rail: mode == "tag_rail",
                },
                &registry,
                &ids,
            )
            .unwrap(),
        )));
        stage.heightmap_tags = Some(Arc::new(
            native_resources::heightmap_tags::HeightmapTags::load(
                &mut Tags {
                    air: false,
                    rail: false,
                },
                &registry,
            )
            .unwrap(),
        ));
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
        let fence = |name: &str, wet: bool| BlockState {
            name: format!("minecraft:{name}"),
            properties: [
                ("north", "false"),
                ("east", "false"),
                ("south", "false"),
                ("west", "false"),
                ("waterlogged", if wet { "true" } else { "false" }),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        };
        let wet = mode == "wet_enclosed";
        let id = world.intern_state(fence("oak_fence", wet));
        world.set_block_id(8, 8, 8, id).unwrap();
        if !wet {
            let air = world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            });
            let planks = world.intern_state(BlockState {
                name: "minecraft:spruce_planks".into(),
                properties: BTreeMap::new(),
            });
            let log = world.intern_state(BlockState {
                name: "minecraft:oak_log".into(),
                properties: BTreeMap::from([("axis".into(), "y".into())]),
            });
            world.set_block_id(7, 8, 8, air).unwrap();
            world.set_block_id(9, 8, 8, planks).unwrap();
            world.set_block_id(8, 8, 7, log).unwrap();
            world.set_block_id(8, 8, 9, air).unwrap();
            if mode == "same_fence" || mode == "other_fence" {
                let name = if mode == "same_fence" {
                    "oak_fence"
                } else {
                    "nether_brick_fence"
                };
                let id = world.intern_state(fence(name, false));
                world.set_block_id(7, 8, 8, id).unwrap();
            }
            if mode.starts_with("gate_") {
                let gate = world.intern_state(BlockState {
                    name: "minecraft:oak_fence_gate".into(),
                    properties: [
                        (
                            "facing",
                            if mode == "gate_north" {
                                "north"
                            } else {
                                "east"
                            },
                        ),
                        ("in_wall", "false"),
                        ("open", "false"),
                        ("powered", "false"),
                    ]
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
                });
                world.set_block_id(7, 8, 8, gate).unwrap();
            }
            if matches!(
                mode,
                "rail" | "rail_ascending" | "powered_rail" | "tag_rail"
            ) {
                let mut properties = BTreeMap::from([
                    (
                        "shape".into(),
                        if mode == "rail_ascending" {
                            "ascending_east"
                        } else {
                            "north_south"
                        }
                        .into(),
                    ),
                    ("waterlogged".into(), "false".into()),
                ]);
                let name = if mode == "powered_rail" {
                    properties.insert("powered".into(), "true".into());
                    "powered_rail"
                } else {
                    "rail"
                };
                let rail = world.intern_state(BlockState {
                    name: format!("minecraft:{name}"),
                    properties,
                });
                world.set_block_id(7, 8, 8, rail).unwrap();
            }
        }
        stage.source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        stage
            .region
            .tasks
            .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
        stage.region.ticks = RegionTicks::new(
            BTreeMap::from([(
                chunk,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                    fluids: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                },
            )]),
            100,
            0,
        )
        .unwrap();
        while !stage.poll(chunk, 1).unwrap() {}
        let result = stage.finish().unwrap();
        let state = result.world.block(8, 8, 8).unwrap();
        let ticks = result.ticks.chunk(chunk).unwrap();
        let blocks = ticks.blocks.pack(100);
        let fluids = ticks.fluids.pack(100);
        format!(
            "F {mode} {} {} {} {} {} {} {} {} {} {} {}",
            state.properties["north"],
            state.properties["east"],
            state.properties["south"],
            state.properties["west"],
            state.properties["waterlogged"],
            blocks.len(),
            fluids.len(),
            fluids.first().map_or(-1, |tick| tick.delay),
            result.ticks.activated_snapshot().next_sub_tick,
            result.edits.len(),
            result.light_checks.len()
        )
    }

    fn lichen_postprocessing_trace(mode: &str) -> String {
        use native_resources::packs::ResourceProvider;
        struct Tags;
        impl ResourceProvider for Tags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                match path {
                    "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                    | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                        Ok(Some(br#"{"values":["minecraft:stone"]}"#.to_vec()))
                    }
                    _ => Ok(None),
                }
            }
        }
        let registry = ["air", "stone", "stone_slab", "glow_lichen"]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let (mut stage, _, chunk) = fixture(false);
        stage.heightmap_tags = Some(Arc::new(
            native_resources::heightmap_tags::HeightmapTags::load(&mut Tags, &registry).unwrap(),
        ));
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let fill = if mode.starts_with("isolated_") {
            world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            })
        } else {
            stone
        };
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(fill);
        let faces = ["down", "up", "north", "south", "west", "east"];
        let mut lichen = BlockState {
            name: "minecraft:glow_lichen".into(),
            properties: BTreeMap::new(),
        };
        for face in faces {
            let present = mode == "all"
                || mode.starts_with("lose_")
                || (face == "west"
                    && mode != "empty"
                    && mode != "isolated_empty"
                    && !mode.starts_with("slab_"))
                || (face == "up" && mode == "slab_above")
                || (face == "down" && mode == "slab_below")
                || (face == "east" && mode == "lost_one");
            lichen.properties.insert(face.into(), present.to_string());
        }
        lichen
            .properties
            .insert("waterlogged".into(), (mode == "wet").to_string());
        let id = world.intern_state(lichen);
        world.set_block_id(8, 8, 8, id).unwrap();
        if mode.starts_with("slab_") {
            let slab = world.intern_state(BlockState {
                name: "minecraft:stone_slab".into(),
                properties: BTreeMap::from([
                    ("type".into(), "bottom".into()),
                    ("waterlogged".into(), "false".into()),
                ]),
            });
            let y = if mode == "slab_above" { 9 } else { 7 };
            world.set_block_id(8, y, 8, slab).unwrap();
        }
        if mode.starts_with("lost_") {
            let air = world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            });
            world.set_block_id(7, 8, 8, air).unwrap();
        }
        if let Some(face) = mode.strip_prefix("lose_") {
            let air = world.intern_state(BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            });
            let pos = match face {
                "down" => [8, 7, 8],
                "up" => [8, 9, 8],
                "north" => [8, 8, 7],
                "south" => [8, 8, 9],
                "west" => [7, 8, 8],
                "east" => [9, 8, 8],
                _ => panic!("invalid test face"),
            };
            world.set_block_id(pos[0], pos[1], pos[2], air).unwrap();
        }
        stage.source = Arc::clone(&stage.world);
        let original = Arc::clone(&stage.source);
        if mode.starts_with("isolated_") {
            stage.heightmaps.insert(chunk, fixture_maps(9));
        }
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        stage
            .region
            .tasks
            .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
        stage.region.ticks = RegionTicks::new(
            BTreeMap::from([(
                chunk,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                    fluids: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                },
            )]),
            100,
            0,
        )
        .unwrap();
        while !stage.poll(chunk, 1).unwrap() {}
        let result = stage.finish().unwrap();
        if mode.starts_with("isolated_") {
            assert_eq!(original.block(8, 8, 8).unwrap().name, "minecraft:glow_lichen");
            assert_eq!(result.light_section_statuses, vec![(chunk, 0, false)]);
            assert_eq!(result.heightmaps[&chunk].first_available_heights(8, 8), [0; 4]);
        }
        let block = result.world.block(8, 8, 8).unwrap();
        let mask = if block.name == "minecraft:glow_lichen" {
            faces
                .into_iter()
                .map(|face| {
                    if block.properties[face] == "true" {
                        '1'
                    } else {
                        '0'
                    }
                })
                .collect::<String>()
        } else {
            "-".into()
        };
        let ticks = result.ticks.chunk(chunk).unwrap();
        let blocks = ticks.blocks.pack(100);
        let fluids = ticks.fluids.pack(100);
        let trace = format!(
            "L {mode} {} {mask} {} {} {} {} {} {}",
            block.name,
            blocks.len(),
            fluids.len(),
            fluids.first().map_or(-1, |tick| tick.delay),
            result.ticks.activated_snapshot().next_sub_tick,
            result.edits.len(),
            result.light_checks.len()
        );
        if mode.starts_with("isolated_") {
            format!("{trace} section false")
        } else {
            trace
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lichen_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedLichenPostprocessingOracle",
            include_str!("../../tests/java/GeneratedLichenPostprocessingOracle.java"),
        );
        let expected: Vec<_> = [
            "supported",
            "lost_west",
            "lost_one",
            "empty",
            "wet",
            "all",
            "lose_down",
            "lose_up",
            "lose_north",
            "lose_south",
            "lose_west",
            "lose_east",
            "slab_above",
            "slab_below",
        ]
        .into_iter()
        .map(lichen_postprocessing_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lichen_updates_faces_and_schedules_water() {
        for (mode, expected) in [
            ("supported", "minecraft:glow_lichen 000010 0 0 -1 0 0 0"),
            ("lost_west", "minecraft:air - 0 0 -1 0 1 1"),
            ("lost_one", "minecraft:glow_lichen 000001 0 0 -1 0 1 0"),
            ("empty", "minecraft:air - 0 0 -1 0 1 0"),
            ("wet", "minecraft:glow_lichen 000010 0 1 5 6 0 0"),
            ("slab_above", "minecraft:glow_lichen 010000 0 0 -1 0 0 0"),
            ("slab_below", "minecraft:air - 0 0 -1 0 1 1"),
        ] {
            assert_eq!(
                lichen_postprocessing_trace(mode),
                format!("L {mode} {expected}")
            );
        }
    }

    #[test]
    fn lichen_removal_records_section_deallocation() {
        assert_eq!(
            lichen_postprocessing_trace("isolated_west"),
            "L isolated_west minecraft:air - 0 0 -1 0 1 1 section false"
        );
        assert_eq!(
            lichen_postprocessing_trace("isolated_empty"),
            "L isolated_empty minecraft:air - 0 0 -1 0 1 0 section false"
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn isolated_lichen_section_status_matches_java() {
        let actual = java_results_with_args(
            "GeneratedLichenPostprocessingOracle",
            include_str!("../../tests/java/GeneratedLichenPostprocessingOracle.java"),
            &["section"],
        );
        let expected: Vec<_> = ["isolated_west", "isolated_empty"]
            .into_iter()
            .map(lichen_postprocessing_trace)
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn fence_postprocessing_updates_connections_and_water_ticks() {
        for (mode, expected) in [
            ("mixed", "true true false false false 0 0 -1 0 1 0"),
            ("same_fence", "true true false true false 0 0 -1 0 1 0"),
            ("other_fence", "true true false false false 0 0 -1 0 1 0"),
            ("tag_air", "true true true true false 0 0 -1 0 1 0"),
            ("wet_enclosed", "true true true true true 0 1 5 6 1 0"),
            ("gate_north", "true true false true false 0 0 -1 0 1 0"),
            ("gate_east", "true true false false false 0 0 -1 0 1 0"),
            ("rail", "true true false false false 0 0 -1 0 1 0"),
            ("rail_ascending", "true true false false false 0 0 -1 0 1 0"),
            ("powered_rail", "true true false false false 0 0 -1 0 1 0"),
            ("tag_rail", "true true false true false 0 0 -1 0 1 0"),
        ] {
            assert_eq!(
                fence_postprocessing_trace(mode),
                format!("F {mode} {expected}")
            );
        }
    }

    #[test]
    fn transactional_poll_reports_missing_fluid_neighbor_without_partial_ticks() {
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        world.set_block_id(15, 8, 8, water).unwrap();
        stage.source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        marks.mark(15, 8, 8);
        stage
            .region
            .tasks
            .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
        let before_world = Arc::clone(&stage.world);
        let before_ticks = stage.region.ticks.activated_snapshot();
        let before_reads = stage.read_chunks.borrow().clone();
        for _ in 0..2 {
            assert_eq!(
                stage.try_poll(chunk, 10).unwrap(),
                PostprocessingAttempt::NeedsChunk(ChunkPos { x: 1, z: 0 })
            );
            assert!(Arc::ptr_eq(&stage.world, &before_world));
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(*stage.read_chunks.borrow(), before_reads);
            assert!(stage.edits.is_empty() && stage.light_checks.is_empty());
            assert!(!stage.failed && stage.active.is_none());
        }
        assert_eq!(
            stage.try_poll(chunk, 1).unwrap(),
            PostprocessingAttempt::Progress { complete: false }
        );
        assert_ne!(stage.region.ticks.activated_snapshot(), before_ticks);
    }

    #[test]
    fn transactional_poll_does_not_convert_unsupported_blocks_to_missing_chunks() {
        let (mut stage, _, chunk) = fixture(true);
        let before_world = Arc::clone(&stage.world);
        let before_ticks = stage.region.ticks.activated_snapshot();
        let error = stage.try_poll(chunk, 10).unwrap_err();
        assert!(error.downcast_ref::<MissingPostprocessingChunk>().is_none());
        assert!(Arc::ptr_eq(&stage.world, &before_world));
        assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
        assert!(!stage.failed && stage.active.is_none());
    }

    #[test]
    fn deferred_neighbor_retries_target_without_replaying_completed_ticks() {
        use super::super::chunk_ticks::TickRegistry;
        let (tags_fixture, _) = bonus_chest_fixture();
        let height_tags = tags_fixture.heightmap_tags.unwrap();
        let (mut stage, _, first) = fixture(false);
        let target = ChunkPos { x: 1, z: 0 };
        let neighbor = ChunkPos { x: 2, z: 0 };
        let world = Arc::make_mut(&mut stage.world);
        for pos in [target, neighbor] {
            let mut chunk = world.chunks[&first].as_ref().clone();
            chunk.position = pos;
            world.chunks.insert(pos, Arc::new(chunk));
        }
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        world.set_block_id(31, 8, 8, water).unwrap();
        stage.source = Arc::clone(&stage.world);
        let task = |pos, mark| {
            let mut marks = PostProcessing::new(0, 16).unwrap();
            if mark {
                marks.mark(31, 8, 8);
            }
            PostprocessingTask::new(Arc::new(marks), pos)
        };
        let empty = |pos| ConvertedChunkTicks {
            blocks: ChunkTicks::from_saved(pos, vec![]).unwrap(),
            fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
        };
        stage.region.tasks.insert(first, task(first, false));
        while !stage.poll(first, 10).unwrap() {}
        stage
            .region
            .ticks
            .schedule(TickRegistry::Block, "minecraft:sand", [8, 8, 8], 2, 0)
            .unwrap();
        stage
            .register_converted_chunk_inner(
                target,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: task(target, true),
                    ticks: empty(target),
                },
                ConvertedBlockEntities::default(),
                fixture_maps(0),
                None,
                false,
            )
            .unwrap();
        stage.set_bubble_tags(Some(Arc::new(
            native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                BTreeSet::new(),
                BTreeSet::new(),
                BTreeSet::from(["minecraft:water".into()]),
            ),
        )));
        let baseline = stage.finish().unwrap();
        let ticks_before = baseline.ticks().activated_snapshot();
        let mut attempt = GeneratedPostprocessing::from_completed(
            &baseline,
            None,
            None,
            Arc::clone(&height_tags),
        )
        .unwrap();
        let bubble_tags = || {
            Arc::new(native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                BTreeSet::new(),
                BTreeSet::new(),
                BTreeSet::from(["minecraft:water".into()]),
            ))
        };
        attempt.set_bubble_tags(Some(bubble_tags()));
        attempt.request_converted_chunk(target).unwrap();
        assert_eq!(
            attempt.try_poll(target, 100).unwrap(),
            PostprocessingAttempt::NeedsChunk(neighbor)
        );
        assert_eq!(baseline.ticks().activated_snapshot(), ticks_before);
        let mut expanded = GeneratedPostprocessing::from_completed(
            &baseline,
            None,
            None,
            Arc::clone(&height_tags),
        )
        .unwrap();
        expanded
            .register_converted_chunk_inner(
                neighbor,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: task(neighbor, false),
                    ticks: empty(neighbor),
                },
                ConvertedBlockEntities::default(),
                fixture_maps(0),
                None,
                false,
            )
            .unwrap();
        let expanded = expanded.finish().unwrap();
        assert_eq!(
            expanded.deferred_chunks().collect::<BTreeSet<_>>(),
            BTreeSet::from([target, neighbor])
        );
        assert_eq!(
            expanded.ticks().chunk(first).unwrap().blocks.activated(100),
            baseline.ticks().chunk(first).unwrap().blocks.activated(100)
        );
        let mut retry =
            GeneratedPostprocessing::from_completed(&expanded, None, None, height_tags).unwrap();
        retry.set_bubble_tags(Some(bubble_tags()));
        retry.request_converted_chunk(target).unwrap();
        while !retry.poll(target, 100).unwrap() {}
        let result = retry.finish().unwrap();
        assert!(result.chunks.contains(&target));
        assert_eq!(result.deferred_chunks().collect::<Vec<_>>(), vec![neighbor]);
        assert_eq!(
            result.ticks().registration_order(),
            &[first, target, neighbor]
        );
    }

    fn inert_cube_postprocessing_trace() -> Vec<String> {
        let mut names: Vec<String> = [
            "stone",
            "sulfur",
            "cinnabar",
            "magma_block",
            "granite",
            "diorite",
            "andesite",
            "tuff",
            "calcite",
            "dripstone_block",
            "cobblestone",
            "mossy_cobblestone",
            "dirt",
            "coarse_dirt",
            "rooted_dirt",
            "moss_block",
            "clay",
            "pumpkin",
            "bedrock",
            "netherrack",
            "soul_soil",
            "end_stone",
            "blackstone",
            "obsidian",
            "crying_obsidian",
            "coal_ore",
            "iron_ore",
            "copper_ore",
            "gold_ore",
            "lapis_ore",
            "diamond_ore",
            "emerald_ore",
            "deepslate_coal_ore",
            "deepslate_iron_ore",
            "deepslate_copper_ore",
            "deepslate_gold_ore",
            "deepslate_lapis_ore",
            "deepslate_diamond_ore",
            "deepslate_emerald_ore",
            "nether_gold_ore",
            "nether_quartz_ore",
            "ancient_debris",
            "polished_granite",
            "polished_diorite",
            "polished_andesite",
            "cobbled_deepslate",
            "polished_deepslate",
            "deepslate_bricks",
            "cracked_deepslate_bricks",
            "deepslate_tiles",
            "cracked_deepslate_tiles",
            "chiseled_deepslate",
            "polished_tuff",
            "tuff_bricks",
            "chiseled_tuff",
            "chiseled_tuff_bricks",
            "smooth_stone",
            "stone_bricks",
            "mossy_stone_bricks",
            "cracked_stone_bricks",
            "chiseled_stone_bricks",
            "bricks",
            "packed_mud",
            "mud_bricks",
            "sandstone",
            "chiseled_sandstone",
            "cut_sandstone",
            "smooth_sandstone",
            "red_sandstone",
            "chiseled_red_sandstone",
            "cut_red_sandstone",
            "smooth_red_sandstone",
            "prismarine",
            "prismarine_bricks",
            "dark_prismarine",
            "nether_bricks",
            "cracked_nether_bricks",
            "chiseled_nether_bricks",
            "red_nether_bricks",
            "polished_blackstone",
            "polished_blackstone_bricks",
            "cracked_polished_blackstone_bricks",
            "chiseled_polished_blackstone",
            "smooth_basalt",
            "end_stone_bricks",
            "purpur_block",
            "terracotta",
            "packed_ice",
            "blue_ice",
            "coal_block",
            "iron_block",
            "gold_block",
            "diamond_block",
            "emerald_block",
            "lapis_block",
            "quartz_block",
            "chiseled_quartz_block",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for wood in [
            "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry",
            "pale_oak", "bamboo", "crimson", "warped",
        ] {
            names.push(format!("{wood}_planks"));
        }
        for color in [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "light_gray",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
        ] {
            for material in ["wool", "concrete", "terracotta"] {
                names.push(format!("{color}_{material}"));
            }
        }
        let mut trace = Vec::new();
        for name in names {
            for adjacent in ["stone", "air", "water"] {
                let (mut stage, _, chunk) = fixture(false);
                let world = Arc::make_mut(&mut stage.world);
                let id = world.intern_state(BlockState {
                    name: format!("minecraft:{name}"),
                    properties: BTreeMap::new(),
                });
                let neighbor = world.intern_state(BlockState {
                    name: format!("minecraft:{adjacent}"),
                    properties: if adjacent == "water" {
                        BTreeMap::from([("level".into(), "0".into())])
                    } else {
                        BTreeMap::new()
                    },
                });
                world.set_block_id(8, 8, 8, id).unwrap();
                for [x, y, z] in [
                    [7, 8, 8],
                    [9, 8, 8],
                    [8, 7, 8],
                    [8, 9, 8],
                    [8, 8, 7],
                    [8, 8, 9],
                ] {
                    world.set_block_id(x, y, z, neighbor).unwrap();
                }
                stage.source = Arc::clone(&stage.world);
                let mut marks = PostProcessing::new(0, 16).unwrap();
                marks.mark(8, 8, 8);
                stage
                    .region
                    .tasks
                    .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
                stage.region.ticks = RegionTicks::new(
                    BTreeMap::from([(
                        chunk,
                        ConvertedChunkTicks {
                            blocks: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                            fluids: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                        },
                    )]),
                    100,
                    0,
                )
                .unwrap();
                let before_ticks = stage.region.ticks.activated_snapshot();
                let before_world = Arc::clone(&stage.world);
                while !stage.poll(chunk, 1).unwrap() {}
                let result = stage.finish().unwrap();
                assert!(Arc::ptr_eq(&before_world, &result.world));
                assert_eq!(before_ticks, result.ticks.activated_snapshot());
                assert!(result.edits.is_empty());
                assert!(inert_generated_full_cube(&format!("minecraft:{name}")));
                trace.push(format!(
                    "{name} {adjacent} 0 0 0 {}",
                    native_core::random::LegacyRandom::new(42).next_long()
                ));
            }
        }
        trace
    }

    fn inert_pillar_postprocessing_trace() -> Vec<String> {
        let mut names = Vec::new();
        for species in [
            "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry",
            "pale_oak",
        ] {
            for suffix in ["_log", "_wood"] {
                for prefix in ["", "stripped_"] {
                    names.push(format!("{prefix}{species}{suffix}"));
                }
            }
        }
        for species in ["crimson", "warped"] {
            for suffix in ["_stem", "_hyphae"] {
                for prefix in ["", "stripped_"] {
                    names.push(format!("{prefix}{species}{suffix}"));
                }
            }
        }
        names.extend(
            [
                "bamboo_block",
                "stripped_bamboo_block",
                "deepslate",
                "basalt",
                "polished_basalt",
                "bone_block",
                "quartz_pillar",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        let mut trace = Vec::new();
        for name in names {
            for axis in ["x", "y", "z"] {
                for adjacent in ["stone", "air", "water"] {
                    let (mut stage, _, chunk) = fixture(false);
                    let world = Arc::make_mut(&mut stage.world);
                    let pillar = BlockState {
                        name: format!("minecraft:{name}"),
                        properties: BTreeMap::from([("axis".into(), axis.into())]),
                    };
                    assert!(inert_generated_pillar(&pillar));
                    let id = world.intern_state(pillar);
                    let neighbor = world.intern_state(BlockState {
                        name: format!("minecraft:{adjacent}"),
                        properties: if adjacent == "water" {
                            BTreeMap::from([("level".into(), "0".into())])
                        } else {
                            BTreeMap::new()
                        },
                    });
                    world.set_block_id(8, 8, 8, id).unwrap();
                    for [x, y, z] in [
                        [7, 8, 8],
                        [9, 8, 8],
                        [8, 7, 8],
                        [8, 9, 8],
                        [8, 8, 7],
                        [8, 8, 9],
                    ] {
                        world.set_block_id(x, y, z, neighbor).unwrap();
                    }
                    stage.source = Arc::clone(&stage.world);
                    let mut marks = PostProcessing::new(0, 16).unwrap();
                    marks.mark(8, 8, 8);
                    stage
                        .region
                        .tasks
                        .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
                    stage.region.ticks = RegionTicks::new(
                        BTreeMap::from([(
                            chunk,
                            ConvertedChunkTicks {
                                blocks: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                                fluids: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                            },
                        )]),
                        100,
                        0,
                    )
                    .unwrap();
                    let before_ticks = stage.region.ticks.activated_snapshot();
                    let before_world = Arc::clone(&stage.world);
                    while !stage.poll(chunk, 1).unwrap() {}
                    let result = stage.finish().unwrap();
                    assert!(Arc::ptr_eq(&before_world, &result.world));
                    assert_eq!(before_ticks, result.ticks.activated_snapshot());
                    assert!(result.edits.is_empty());
                    trace.push(format!(
                        "P {name} {axis} {adjacent} 0 0 0 {}",
                        native_core::random::LegacyRandom::new(42).next_long()
                    ));
                }
            }
        }
        trace
    }

    #[test]
    fn natural_pillars_preserve_axis_and_reject_invalid_states() {
        assert_eq!(inert_pillar_postprocessing_trace().len(), 459);
        for (name, props) in [
            ("minecraft:oak_log", vec![]),
            ("minecraft:oak_log", vec![("axis", "invalid")]),
            ("minecraft:oak_log", vec![("axis", "x"), ("extra", "true")]),
            ("minecraft:crimson_log", vec![("axis", "x")]),
            ("example:oak_log", vec![("axis", "y")]),
        ] {
            let state = BlockState {
                name: name.into(),
                properties: props
                    .into_iter()
                    .map(|(key, value)| (key.into(), value.into()))
                    .collect(),
            };
            assert!(!inert_generated_pillar(&state), "{state:?}");
            assert!(supported_postprocessing_block(&state).is_err());
        }
    }

    #[test]
    fn inert_natural_cubes_complete_postprocessing_without_side_effects() {
        assert_eq!(inert_cube_postprocessing_trace().len(), 471);
        for unsupported in [
            "minecraft:oak_log",
            "minecraft:oak_slab",
            "minecraft:blue_concrete_powder",
            "minecraft:blue_carpet",
            "minecraft:mud",
            "example:oak_planks",
            "minecraft:ultraviolet_wool",
        ] {
            assert!(!inert_generated_full_cube(unsupported), "{unsupported}");
        }
        let invalid = BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::from([("extra".into(), "true".into())]),
        };
        assert!(supported_postprocessing_block(&invalid).is_err());
        let invalid_pumpkin = BlockState {
            name: "minecraft:pumpkin".into(),
            properties: BTreeMap::from([("extra".into(), "true".into())]),
        };
        assert!(supported_postprocessing_block(&invalid_pumpkin).is_err());
    }

    #[test]
    fn natural_cubes_contain_generated_water_without_changing_ticks() {
        for (material, axis) in [
            ("diamond_ore", None),
            ("nether_quartz_ore", None),
            ("obsidian", None),
            ("moss_block", None),
            ("oak_planks", None),
            ("deepslate_bricks", None),
            ("light_blue_concrete", None),
            ("white_wool", None),
            ("blue_ice", None),
            ("deepslate", Some("y")),
            ("oak_log", Some("x")),
            ("warped_hyphae", Some("z")),
        ] {
            let (mut stage, _, chunk) = fixture(false);
            let world = Arc::make_mut(&mut stage.world);
            let solid = world.intern_state(BlockState {
                name: format!("minecraft:{material}"),
                properties: axis.map_or_else(BTreeMap::new, |axis| {
                    BTreeMap::from([("axis".into(), axis.into())])
                }),
            });
            let water = world.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            });
            for [x, y, z] in [
                [7, 8, 8],
                [9, 8, 8],
                [8, 7, 8],
                [8, 9, 8],
                [8, 8, 7],
                [8, 8, 9],
            ] {
                world.set_block_id(x, y, z, solid).unwrap();
            }
            world.set_block_id(8, 8, 8, water).unwrap();
            stage.source = Arc::clone(&stage.world);
            stage.set_bubble_tags(Some(Arc::new(
                native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                    BTreeSet::new(),
                    BTreeSet::new(),
                    BTreeSet::from(["minecraft:water".into()]),
                ),
            )));
            let mut marks = PostProcessing::new(0, 16).unwrap();
            marks.mark(8, 8, 8);
            stage
                .region
                .tasks
                .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
            let before = stage.region.ticks.activated_snapshot();
            let original = Arc::clone(&stage.world);
            while !stage.poll(chunk, 1).unwrap() {}
            let result = stage.finish().unwrap();
            assert!(Arc::ptr_eq(&original, &result.world), "{material}");
            assert_eq!(before, result.ticks.activated_snapshot(), "{material}");
        }
    }

    #[test]
    fn snowy_surfaces_block_generated_water_and_reject_invalid_states() {
        for name in ["grass_block", "podzol", "mycelium"] {
            for snowy in ["false", "true"] {
                let (mut stage, _, chunk) = fixture(false);
                let world = Arc::make_mut(&mut stage.world);
                let state = BlockState {
                    name: format!("minecraft:{name}"),
                    properties: BTreeMap::from([("snowy".into(), snowy.into())]),
                };
                assert!(snowy_fluid_barrier(&state));
                let surface = world.intern_state(state);
                let water = world.intern_state(BlockState {
                    name: "minecraft:water".into(),
                    properties: BTreeMap::from([("level".into(), "0".into())]),
                });
                for [x, y, z] in [[7, 8, 8], [9, 8, 8], [8, 7, 8], [8, 8, 7], [8, 8, 9]] {
                    world.set_block_id(x, y, z, surface).unwrap();
                }
                world.set_block_id(8, 8, 8, water).unwrap();
                stage.set_bubble_tags(Some(Arc::new(
                    native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                        BTreeSet::new(),
                        BTreeSet::new(),
                        BTreeSet::from(["minecraft:water".into()]),
                    ),
                )));
                let mut marks = PostProcessing::new(0, 16).unwrap();
                marks.mark(8, 8, 8);
                stage
                    .region
                    .tasks
                    .insert(chunk, PostprocessingTask::new(Arc::new(marks), chunk));
                let before = Arc::clone(&stage.world);
                while !stage.poll(chunk, 1).unwrap() {}
                let result = stage.finish().unwrap();
                assert!(Arc::ptr_eq(&before, &result.world));
            }
        }
        for properties in [
            BTreeMap::new(),
            BTreeMap::from([("snowy".into(), "invalid".into())]),
            BTreeMap::from([
                ("snowy".into(), "false".into()),
                ("extra".into(), "true".into()),
            ]),
        ] {
            assert!(!snowy_fluid_barrier(&BlockState {
                name: "minecraft:grass_block".into(),
                properties,
            }));
        }
    }

    fn bonus_chest_fixture() -> (GeneratedPostprocessing, Arc<World>) {
        use native_persistence::heightmap::{
            FullHeightmaps, GeneratedHeightmaps, HeightBounds, encode_generated_heightmaps,
            generated_full_heightmaps,
        };
        use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};
        struct Tags;
        impl ResourceProvider for Tags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path.ends_with("blocks_motion_in_heightmap.json")
                    || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
                {
                    Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:chest","minecraft:grass_block","minecraft:podzol","minecraft:mycelium","minecraft:sand","minecraft:red_sand","minecraft:gravel"]}"#.to_vec(),
                    ))
                } else {
                    Ok(None)
                }
            }
        }
        let registry = [
            "air",
            "cave_air",
            "void_air",
            "stone",
            "chest",
            "torch",
            "grass_block",
            "podzol",
            "mycelium",
            "sand",
            "red_sand",
            "gravel",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let tags = Arc::new(HeightmapTags::load(&mut Tags, &registry).unwrap());
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let mut tasks = BTreeMap::new();
        let mut ticks = BTreeMap::new();
        let mut maps = BTreeMap::new();
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let heights = [8; 256];
        let raw = encode_generated_heightmaps(
            bounds,
            &GeneratedHeightmaps {
                world_surface: Some(&heights),
                ocean_floor: Some(&heights),
                motion_blocking: Some(&heights),
                motion_blocking_no_leaves: Some(&heights),
                ..Default::default()
            },
        )
        .unwrap();
        let full = generated_full_heightmaps(bounds, &raw).unwrap();
        for z in -1..=1 {
            for x in -1..=1 {
                let pos = ChunkPos { x, z };
                let mut blocks = Box::new([air; BLOCK_COUNT]);
                for y in 0..8 {
                    blocks[y * 256..(y + 1) * 256].fill(stone);
                }
                world.chunks.insert(
                    pos,
                    Arc::new(Chunk {
                        position: pos,
                        status: Some("minecraft:spawn".into()),
                        block_light_correct: false,
                        sections: BTreeMap::from([(
                            0,
                            Arc::new(Section {
                                blocks: Some(blocks),
                                biomes: None,
                                block_light: None,
                                sky_light: None,
                            }),
                        )]),
                    }),
                );
                let marks = PostProcessing::new(0, 16).unwrap();
                tasks.insert(pos, PostprocessingTask::new(Arc::new(marks), pos));
                ticks.insert(
                    pos,
                    ConvertedChunkTicks {
                        blocks: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                        fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                    },
                );
                maps.insert(pos, FullHeightmaps::from_converted(bounds, &full).unwrap());
            }
        }
        let world = Arc::new(world);
        let region = ConvertedPostprocessingRegion {
            tasks,
            ticks: RegionTicks::new(ticks, 0, 0).unwrap(),
        };
        (
            GeneratedPostprocessing::new(
                Arc::clone(&world),
                0,
                16,
                region,
                None,
                None,
                maps,
                Some(tags),
            ),
            world,
        )
    }

    #[test]
    fn adding_converted_chunk_retains_bonus_and_prior_tick_history() {
        use super::super::chunk_ticks::{ScheduleOutcome, TickRegistry};
        use native_core::random::LegacyRandom;

        let (fixture, world) = bonus_chest_fixture();
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let empty_ticks = |pos| ConvertedChunkTicks {
            blocks: ChunkTicks::from_saved(pos, vec![]).unwrap(),
            fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
        };
        let task =
            |pos| PostprocessingTask::new(Arc::new(PostProcessing::new(0, 16).unwrap()), pos);
        let first_maps = fixture.heightmaps[&first].clone();
        let second_maps = fixture.heightmaps[&second].clone();
        let mut stage = GeneratedPostprocessing::new(
            Arc::clone(&world),
            0,
            16,
            ConvertedPostprocessingRegion {
                tasks: BTreeMap::from([(first, task(first))]),
                ticks: RegionTicks::new(BTreeMap::from([(first, empty_ticks(first))]), 100, 7)
                    .unwrap(),
            },
            None,
            None,
            BTreeMap::from([(first, first_maps)]),
            fixture.heightmap_tags.clone(),
        );
        stage.set_water_source_conversion(false).unwrap();
        assert!(
            stage
                .register_converted_chunk(
                    second,
                    super::super::postprocessing::ConvertedChunkPostprocessing {
                        task: task(second),
                        ticks: empty_ticks(second)
                    },
                    ConvertedBlockEntities::default(),
                    second_maps.clone(),
                    None,
                )
                .is_err()
        );
        while !stage.poll(first, 20).unwrap() {}
        assert_eq!(
            stage
                .region
                .ticks
                .schedule(TickRegistry::Block, "sand", [2, 8, 2], 1, 0)
                .unwrap(),
            ScheduleOutcome::Added
        );
        let mut random = LegacyRandom::new(1);
        let chest = stage
            .place_initial_bonus_chest(
                &native_resources::bonus_chest::BonusChestFeature,
                &mut random,
                [0, 8, 0],
            )
            .unwrap()
            .unwrap();
        let state = random.state();
        stage
            .register_converted_chunk(
                second,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: task(second),
                    ticks: empty_ticks(second),
                },
                ConvertedBlockEntities::default(),
                second_maps,
                None,
            )
            .unwrap();
        assert_eq!(stage.region.ticks.registration_order(), &[first, second]);
        assert_eq!(stage.region.ticks.next_sub_tick(), 8);
        assert_eq!(
            stage
                .region
                .ticks
                .schedule(TickRegistry::Fluid, "water", [16, 8, 0], 2, 0)
                .unwrap(),
            ScheduleOutcome::Added
        );
        while !stage.poll(second, 20).unwrap() {}
        let result = stage.finish().unwrap();
        assert_eq!(random.state(), state);
        assert_eq!(
            result
                .world
                .block(chest[0], chest[1], chest[2])
                .unwrap()
                .name,
            "minecraft:chest"
        );
        assert_eq!(result.ticks().next_sub_tick(), 9);
        assert_eq!(
            result
                .ticks()
                .chunk(first)
                .unwrap()
                .blocks
                .peek()
                .unwrap()
                .sub_tick,
            7
        );
        assert_eq!(
            result
                .ticks()
                .chunk(second)
                .unwrap()
                .fluids
                .peek()
                .unwrap()
                .sub_tick,
            8
        );
        assert!(
            matches!(result.block_entity_data(first).unwrap(), native_persistence::nbt::Tag::List { values, .. } if values.len() == 1)
        );
        let original_entities = result.block_entity_data(first).unwrap();
        let mut resumed = GeneratedPostprocessing::from_completed(
            &result,
            None,
            None,
            fixture.heightmap_tags.clone().unwrap(),
        )
        .unwrap();
        assert!(resumed.poll(first, 20).is_err());
        assert_eq!(resumed.water_source_conversion, Some(false));
        let random_state = random.state();
        assert!(
            resumed
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .is_err()
        );
        assert_eq!(random.state(), random_state);
        let third = ChunkPos { x: 0, z: -1 };
        resumed
            .register_converted_chunk(
                third,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: task(third),
                    ticks: empty_ticks(third),
                },
                ConvertedBlockEntities::default(),
                fixture.heightmaps[&third].clone(),
                None,
            )
            .unwrap();
        while !resumed.poll(third, 20).unwrap() {}
        let extended = resumed.finish().unwrap();
        assert!(result.read_chunks.is_subset(&extended.read_chunks));
        assert_eq!(extended.read_chunks, extended.sealed_read_chunks);
        assert_eq!(
            extended.ticks().registration_order(),
            &[first, second, third]
        );
        assert_eq!(extended.ticks().next_sub_tick(), 9);
        assert_eq!(
            extended
                .ticks()
                .chunk(first)
                .unwrap()
                .blocks
                .peek()
                .unwrap()
                .sub_tick,
            7
        );
        assert_eq!(
            extended
                .ticks()
                .chunk(second)
                .unwrap()
                .fluids
                .peek()
                .unwrap()
                .sub_tick,
            8
        );
        assert_eq!(
            extended.block_entity_data(first).unwrap(),
            original_entities
        );
        assert_eq!(
            extended
                .world
                .block(chest[0], chest[1], chest[2])
                .unwrap()
                .name,
            "minecraft:chest"
        );
        assert_eq!(result.ticks().registration_order(), &[first, second]);
        assert!(!result.chunks.contains(&third));
    }

    fn bonus_chest_snowy_surface(name: &str, snowy: bool) -> (GeneratedPostprocessing, Arc<World>) {
        let (mut stage, _) = bonus_chest_fixture();
        let world = Arc::make_mut(&mut stage.world);
        let id = world.intern_state(BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::from([("snowy".into(), snowy.to_string())]),
        });
        for z in -16..32 {
            for x in -16..32 {
                world.set_block_id(x, 7, z, id).unwrap();
            }
        }
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.source);
        (stage, source)
    }

    #[test]
    fn bonus_chest_supports_unsnowed_natural_surfaces() {
        use native_core::random::LegacyRandom;
        for name in ["grass_block", "podzol", "mycelium"] {
            let (mut stage, source) = bonus_chest_snowy_surface(name, false);
            let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
            for chunk in chunks {
                while !stage.poll(chunk, 10).unwrap() {}
            }
            let mut random = LegacyRandom::new(42);
            let pos = stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap()
                .unwrap();
            let result = stage.finish().unwrap();
            assert_eq!(
                result.world.block(pos[0], 7, pos[2]),
                source.block(pos[0], 7, pos[2])
            );
            assert_eq!(
                result.world.block(pos[0], 8, pos[2]).unwrap().name,
                "minecraft:chest"
            );
            assert_eq!(result.edits.len(), 5);
        }
    }

    #[test]
    fn snowy_neighbor_identifies_unknown_state_and_required_update() {
        for name in ["grass_block", "podzol", "mycelium"] {
            let mut state = BlockState {
                name: format!("minecraft:{name}"),
                properties: BTreeMap::from([("snowy".into(), "true".into())]),
            };
            assert!(!snowy_bonus_neighbor_inert(&state, -1));
            for dy in [0, 1] {
                assert!(snowy_bonus_neighbor_inert(&state, dy));
            }
            state.properties.insert("snowy".into(), "false".into());
            assert!(snowy_bonus_neighbor_inert(&state, -1));
            state.properties.insert("snowy".into(), "invalid".into());
            assert!(!snowy_bonus_neighbor_inert(&state, 0));
        }
    }

    #[test]
    fn bonus_chest_updates_snowy_support_without_changing_source() {
        use native_core::random::LegacyRandom;
        for name in ["grass_block", "podzol", "mycelium"] {
            let (mut stage, source) = bonus_chest_snowy_surface(name, true);
            let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
            for chunk in chunks {
                while !stage.poll(chunk, 10).unwrap() {}
            }
            let mut random = LegacyRandom::new(42);
            let p = stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap()
                .unwrap();
            let result = stage.finish().unwrap();
            assert_eq!(result.edits.len(), 10);
            for [dx, dz] in [[0, 0], [0, -1], [1, 0], [0, 1], [-1, 0]] {
                let [x, z] = [p[0] + dx, p[2] + dz];
                assert_eq!(
                    source
                        .block(x, 7, z)
                        .unwrap()
                        .properties
                        .get("snowy")
                        .map(String::as_str),
                    Some("true")
                );
                assert_eq!(
                    result
                        .world
                        .block(x, 7, z)
                        .unwrap()
                        .properties
                        .get("snowy")
                        .map(String::as_str),
                    Some("false")
                );
            }
        }
    }

    #[test]
    fn bonus_chest_updates_isolated_generated_world_and_records() {
        use native_core::random::LegacyRandom;
        use native_persistence::nbt::Tag;
        let (mut stage, original) = bonus_chest_fixture();
        let mut random = LegacyRandom::new(42);
        let before = random.state();
        assert!(
            stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0]
                )
                .is_err()
        );
        assert_eq!(random.state(), before);
        let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !stage.poll(chunk, 10).unwrap() {}
        }
        let p = stage
            .place_initial_bonus_chest(
                &native_resources::bonus_chest::BonusChestFeature,
                &mut random,
                [0, 8, 0],
            )
            .unwrap()
            .unwrap();
        assert_eq!(p[1], 8);
        assert_eq!(
            original.block(p[0], p[1], p[2]).unwrap().name,
            "minecraft:air"
        );
        assert!(
            stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0]
                )
                .is_err()
        );
        let processed = stage.finish().unwrap();
        assert!(!processed.read_chunks.is_empty());
        assert_eq!(processed.read_chunks, processed.sealed_read_chunks);
        assert_eq!(
            processed.world.block(p[0], p[1], p[2]).unwrap().name,
            "minecraft:chest"
        );
        for [dx, dz] in [[0, -1], [1, 0], [0, 1], [-1, 0]] {
            assert_eq!(
                processed
                    .world
                    .block(p[0] + dx, p[1], p[2] + dz)
                    .unwrap()
                    .name,
                "minecraft:torch"
            );
        }
        let chunk = ChunkPos { x: 0, z: 0 };
        assert_eq!(
            processed.heightmaps[&chunk].motion_blocking_no_leaves(p[0], p[2]),
            9
        );
        assert_eq!(processed.edits.len(), 5);
        let changes = processed.block_changes_for_chunk(chunk).unwrap();
        assert_eq!(
            changes.len(),
            processed
                .edits
                .iter()
                .filter(|edit| edit.chunk() == chunk)
                .count()
        );
        assert!(changes.iter().any(|change| change.position == p
            && change.expected.name == "minecraft:air"
            && change.replacement.name == "minecraft:chest"));
        assert!(processed.light_checks.len() >= 4);
        let Tag::List { values, .. } = processed.block_entity_data(chunk).unwrap() else {
            panic!("missing entities")
        };
        assert_eq!(values.len(), 1);
        assert_eq!(
            values[0].get("LootTable"),
            Some(&Tag::String("minecraft:chests/spawn_bonus_chest".into()))
        );
        assert!(matches!(values[0].get("LootTableSeed"), Some(Tag::Long(_))));
        assert_eq!(values[0].get("keepPacked"), Some(&Tag::Byte(0)));
    }

    #[test]
    fn bonus_chest_checkpoint_retries_without_consuming_level_random() {
        use native_core::random::{LegacyRandom, XoroshiroRandom};
        use native_resources::packs::ResourceProvider;
        struct EmptyLoot;
        impl ResourceProvider for EmptyLoot {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
        }
        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 1, z: 0 };
        let (mut stage, _) = bonus_chest_fixture();
        let center_task = stage.region.tasks.remove(&center).unwrap();
        let east_task = stage.region.tasks.remove(&east).unwrap();
        let center_ticks = stage.region.ticks.chunk(center).unwrap().clone();
        let east_ticks = stage.region.ticks.chunk(east).unwrap().clone();
        let east_entities = stage.block_entities.remove(&east).unwrap();
        let east_maps = stage.heightmaps.remove(&east).unwrap();
        stage.region.tasks = BTreeMap::from([(center, center_task)]);
        stage.required = BTreeSet::from([center]);
        stage.region.ticks =
            RegionTicks::new(BTreeMap::from([(center, center_ticks)]), 0, 0).unwrap();
        stage.block_entities.retain(|pos, _| *pos == center);
        stage.heightmaps.retain(|pos, _| *pos == center);
        stage
            .set_block_drops(
                super::super::postprocessing_drops::GeneratedBlockDrops::new(
                    Arc::new(
                        native_resources::loot::BlockLootTables::load(&mut EmptyLoot).unwrap(),
                    ),
                    42,
                    native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                    LegacyRandom::new(4),
                    XoroshiroRandom::new(77),
                    true,
                ),
            )
            .unwrap();
        while !stage.poll(center, 10).unwrap() {}
        let before = stage.block_drops.as_ref().unwrap().level_random().state();
        let world = Arc::clone(&stage.world);
        assert!(
            stage
                .try_place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut LegacyRandom::new(4),
                    [0, 8, 0]
                )
                .is_err()
        );
        assert_eq!(
            stage
                .try_place_initial_bonus_chest_with_drops(
                    &native_resources::bonus_chest::BonusChestFeature,
                    [0, 8, 0]
                )
                .unwrap(),
            InitialBonusChestAttempt::NeedsChunk(east)
        );
        assert!(Arc::ptr_eq(&world, &stage.world));
        assert_eq!(
            stage.block_drops.as_ref().unwrap().level_random().state(),
            before
        );
        stage
            .register_converted_chunk(
                east,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: east_task,
                    ticks: east_ticks,
                },
                east_entities,
                east_maps,
                None,
            )
            .unwrap();
        while !stage.poll(east, 10).unwrap() {}
        assert_eq!(
            stage
                .try_place_initial_bonus_chest_with_drops(
                    &native_resources::bonus_chest::BonusChestFeature,
                    [0, 8, 0]
                )
                .unwrap(),
            InitialBonusChestAttempt::Complete(Some([14, 8, 7]))
        );
        let processed = stage.finish().unwrap();
        let (mut baseline, _) = bonus_chest_fixture();
        let chunks: Vec<_> = baseline.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !baseline.poll(chunk, 10).unwrap() {}
        }
        let mut random = LegacyRandom::new(4);
        assert_eq!(
            baseline
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0]
                )
                .unwrap(),
            Some([14, 8, 7])
        );
        assert_eq!(
            processed.block_drops().unwrap().level_random().state(),
            random.state()
        );
        assert_eq!(
            processed.block_entity_data(center).unwrap(),
            baseline
                .finish()
                .unwrap()
                .block_entity_data(center)
                .unwrap()
        );
    }

    #[test]
    fn bonus_chest_missing_neighbor_can_retry_without_partial_effects() {
        use native_core::random::LegacyRandom;
        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 1, z: 0 };
        let (mut stage, source) = bonus_chest_fixture();
        let center_task = stage.region.tasks.remove(&center).unwrap();
        let east_task = stage.region.tasks.remove(&east).unwrap();
        let center_ticks = stage.region.ticks.chunk(center).unwrap().clone();
        let east_ticks = stage.region.ticks.chunk(east).unwrap().clone();
        let east_entities = stage.block_entities.remove(&east).unwrap();
        let east_maps = stage.heightmaps.remove(&east).unwrap();
        stage.region.tasks = BTreeMap::from([(center, center_task)]);
        stage.required = BTreeSet::from([center]);
        stage.region.ticks =
            RegionTicks::new(BTreeMap::from([(center, center_ticks)]), 0, 0).unwrap();
        stage.block_entities.retain(|pos, _| *pos == center);
        stage.heightmaps.retain(|pos, _| *pos == center);
        while !stage.poll(center, 10).unwrap() {}
        let before_world = Arc::clone(&stage.world);
        let before_ticks = stage.region.ticks.activated_snapshot();
        let before_reads = stage.read_chunks.borrow().clone();
        let mut random = LegacyRandom::new(4);
        let before_random = random.state();
        assert_eq!(
            stage
                .try_place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap(),
            InitialBonusChestAttempt::NeedsChunk(east)
        );
        assert!(Arc::ptr_eq(&before_world, &stage.world));
        assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
        assert_eq!(*stage.read_chunks.borrow(), before_reads);
        assert!(stage.edits.is_empty());
        assert!(!stage.bonus_chest_attempted && !stage.failed);
        assert_eq!(random.state(), before_random);
        assert_eq!(source.block(14, 8, 7).unwrap().name, "minecraft:air");

        stage
            .register_converted_chunk(
                east,
                super::super::postprocessing::ConvertedChunkPostprocessing {
                    task: east_task,
                    ticks: east_ticks,
                },
                east_entities,
                east_maps,
                None,
            )
            .unwrap();
        while !stage.poll(east, 10).unwrap() {}
        assert_eq!(
            stage
                .try_place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap(),
            InitialBonusChestAttempt::Complete(Some([14, 8, 7]))
        );
        let resumed = stage.finish().unwrap();
        let (mut baseline, _) = bonus_chest_fixture();
        let chunks: Vec<_> = baseline.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !baseline.poll(chunk, 10).unwrap() {}
        }
        let mut baseline_random = LegacyRandom::new(4);
        assert_eq!(
            baseline
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut baseline_random,
                    [0, 8, 0],
                )
                .unwrap(),
            Some([14, 8, 7])
        );
        let baseline = baseline.finish().unwrap();
        assert_eq!(random.state(), baseline_random.state());
        assert_eq!(resumed.edits, baseline.edits);
        assert_eq!(resumed.edit_states, baseline.edit_states);
        assert_eq!(resumed.light_checks, baseline.light_checks);
        assert_eq!(
            resumed.block_entity_data(center).unwrap(),
            baseline.block_entity_data(center).unwrap()
        );
        let resumed_ticks = resumed.ticks.activated_snapshot();
        let baseline_ticks = baseline.ticks.activated_snapshot();
        assert_eq!(resumed_ticks.next_sub_tick, baseline_ticks.next_sub_tick);
        assert_eq!(
            resumed_ticks.chunks[&center],
            baseline_ticks.chunks[&center]
        );
        assert_eq!(resumed_ticks.chunks[&east], baseline_ticks.chunks[&east]);
        for edit in &resumed.edits {
            assert_eq!(
                resumed.world.block(edit.x, edit.y, edit.z),
                baseline.world.block(edit.x, edit.y, edit.z)
            );
        }
    }

    #[test]
    fn bonus_chest_schedules_adjacent_source_water_and_keeps_flowing_water_inert() {
        use native_core::random::LegacyRandom;
        let run = |water_level: Option<u8>| {
            let (mut stage, _) = bonus_chest_fixture();
            let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
            if let Some(level) = water_level {
                // Seed 42 selects the same position in the unchanged flat fixture.
                let (mut baseline, _) = bonus_chest_fixture();
                for &chunk in &chunks {
                    while !baseline.poll(chunk, 10).unwrap() {}
                }
                let pos = baseline
                    .place_initial_bonus_chest(
                        &native_resources::bonus_chest::BonusChestFeature,
                        &mut LegacyRandom::new(42),
                        [0, 8, 0],
                    )
                    .unwrap()
                    .unwrap();
                let world = Arc::make_mut(&mut stage.world);
                let water = world.intern_state(BlockState {
                    name: "minecraft:water".into(),
                    properties: BTreeMap::from([("level".into(), level.to_string())]),
                });
                world
                    .set_block_id(pos[0], pos[1] + 1, pos[2], water)
                    .unwrap();
                stage.source = Arc::clone(&stage.world);
            }
            for &chunk in &chunks {
                while !stage.poll(chunk, 10).unwrap() {}
            }
            let mut random = LegacyRandom::new(42);
            let chest = stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap()
                .unwrap();
            let result = stage.finish().unwrap();
            (chest, random.state(), result.ticks.activated_snapshot())
        };
        let (pos, original_random, _) = run(None);
        for level in [0, 1, 8, 15] {
            let (chest, random, ticks) = run(Some(level));
            assert_eq!(chest, pos);
            assert_eq!(random, original_random);
            let fluid_ticks: Vec<_> = ticks
                .chunks
                .values()
                .flat_map(|chunk| &chunk.fluids)
                .collect();
            if level == 0 {
                assert_eq!(fluid_ticks.len(), 1);
                assert_eq!(fluid_ticks[0].kind, "minecraft:water");
                assert_eq!(fluid_ticks[0].position, [pos[0], pos[1] + 1, pos[2]]);
                assert_eq!(fluid_ticks[0].trigger, 5);
            } else {
                assert!(fluid_ticks.is_empty());
            }
        }
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn bonus_water_neighbor_callbacks_match_java() {
        use native_core::random::LegacyRandom;
        let rows = java_results(
            "BonusWaterNeighborOracle",
            include_str!("../../tests/java/BonusWaterNeighborOracle.java"),
        );
        assert_eq!(rows.len(), 16 * 6 * 2);
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            assert_eq!(fields.len(), 6, "{row}");
            let level: u8 = fields[0].parse().unwrap();
            let state = BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), level.to_string())]),
            };
            assert_eq!(fields[3], "true", "{row}");
            let expected_tick = if bonus_water_shape_schedules(&state).unwrap() {
                "minecraft:water:5"
            } else {
                "none"
            };
            assert_eq!(fields[4], expected_tick, "{row}");
            assert_eq!(
                fields[5].parse::<i64>().unwrap(),
                LegacyRandom::new(42).next_long(),
                "{row}"
            );
        }
    }

    #[test]
    fn bonus_chest_schedules_falling_neighbors_without_replacing_existing_ticks() {
        use native_core::random::LegacyRandom;
        let (mut baseline, _) = bonus_chest_fixture();
        let chunks: Vec<_> = baseline.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !baseline.poll(chunk, 10).unwrap() {}
        }
        let expected_chest = baseline
            .place_initial_bonus_chest(
                &native_resources::bonus_chest::BonusChestFeature,
                &mut LegacyRandom::new(42),
                [0, 8, 0],
            )
            .unwrap()
            .unwrap();
        for block in ["minecraft:sand", "minecraft:red_sand", "minecraft:gravel"] {
            let (mut stage, _) = bonus_chest_fixture();
            let world = Arc::make_mut(&mut stage.world);
            let falling = world.intern_state(BlockState {
                name: block.into(),
                properties: BTreeMap::new(),
            });
            for z in -16..32 {
                for x in -16..32 {
                    world.set_block_id(x, 7, z, falling).unwrap();
                }
            }
            let water = world.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            });
            world
                .set_block_id(expected_chest[0], 9, expected_chest[2], water)
                .unwrap();
            stage.source = Arc::clone(&stage.world);
            let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
            for chunk in chunks {
                while !stage.poll(chunk, 10).unwrap() {}
            }
            let below_chest = [expected_chest[0], 7, expected_chest[2]];
            assert_eq!(
                stage
                    .region
                    .ticks
                    .schedule(TickRegistry::Block, block, below_chest, 9, 0)
                    .unwrap(),
                ScheduleOutcome::Added
            );
            let mut random = LegacyRandom::new(42);
            let pos = stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap()
                .unwrap();
            assert_eq!(pos, expected_chest);
            let result = stage.finish().unwrap();
            let ticks = result.ticks.activated_snapshot();
            let scheduled: Vec<_> = ticks
                .chunks
                .values()
                .flat_map(|chunk| &chunk.blocks)
                .collect();
            let expected: Vec<_> = [[0, 0], [0, -1], [1, 0], [0, 1], [-1, 0]]
                .into_iter()
                .map(|[dx, dz]| [pos[0] + dx, 7, pos[2] + dz])
                .collect();
            assert_eq!(scheduled.len(), expected.len());
            for (sub_tick, target) in expected.into_iter().enumerate() {
                let tick = scheduled
                    .iter()
                    .find(|tick| tick.position == target)
                    .unwrap();
                assert_eq!(tick.kind, block);
                assert_eq!(tick.trigger, if sub_tick == 0 { 9 } else { 2 });
                assert_eq!(
                    tick.sub_tick,
                    if sub_tick == 0 {
                        0
                    } else {
                        sub_tick as i64 + 2
                    }
                );
            }
            let fluid_ticks: Vec<_> = ticks
                .chunks
                .values()
                .flat_map(|chunk| &chunk.fluids)
                .collect();
            assert_eq!(fluid_ticks.len(), 1);
            assert_eq!(fluid_ticks[0].position, [pos[0], 9, pos[2]]);
            assert_eq!(fluid_ticks[0].kind, "minecraft:water");
            assert_eq!(fluid_ticks[0].trigger, 5);
            assert_eq!(fluid_ticks[0].sub_tick, 2);
            assert_eq!(ticks.next_sub_tick, 7);
        }
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn bonus_falling_neighbor_callbacks_match_java() {
        use native_core::random::LegacyRandom;
        let rows = java_results(
            "BonusFallingNeighborOracle",
            include_str!("../../tests/java/BonusFallingNeighborOracle.java"),
        );
        assert_eq!(rows.len(), 3 * 6 * 2);
        for row in rows {
            let fields: Vec<_> = row.split_whitespace().collect();
            assert_eq!(fields.len(), 6, "{row}");
            let state = BlockState {
                name: fields[0].into(),
                properties: BTreeMap::new(),
            };
            assert!(bonus_falling_shape_schedules(&state), "{row}");
            assert_eq!(fields[3], "true", "{row}");
            assert_eq!(fields[4], format!("{}:2", fields[0]), "{row}");
            assert_eq!(
                fields[5].parse::<i64>().unwrap(),
                LegacyRandom::new(42).next_long(),
                "{row}"
            );
        }
    }

    #[test]
    fn bonus_chest_rejects_unmodeled_neighbor_effects_without_advancing_rng() {
        use native_core::random::LegacyRandom;
        let (mut stage, _) = bonus_chest_fixture();
        let world = Arc::make_mut(&mut stage.world);
        let unsupported = world.intern_state(BlockState {
            name: "minecraft:bedrock".into(),
            properties: BTreeMap::new(),
        });
        for z in -16..32 {
            for x in -16..32 {
                world.set_block_id(x, 7, z, unsupported).unwrap();
            }
        }
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.source);
        let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
        for chunk in chunks {
            while !stage.poll(chunk, 10).unwrap() {}
        }
        let mut random = LegacyRandom::new(42);
        let state = random.state();
        let error = stage
            .try_place_initial_bonus_chest(
                &native_resources::bonus_chest::BonusChestFeature,
                &mut random,
                [0, 8, 0],
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("neighbor shape callback"));
        assert_eq!(random.state(), state);
        assert!(!stage.failed);
        assert!(Arc::ptr_eq(&stage.world, &source));
        let error = stage
            .place_initial_bonus_chest(
                &native_resources::bonus_chest::BonusChestFeature,
                &mut random,
                [0, 8, 0],
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("neighbor shape callback"));
        assert_eq!(random.state(), state);
        assert_eq!(source.block(0, 7, 0).unwrap().name, "minecraft:bedrock");
        assert!(stage.finish().is_err());
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_bonus_chest_matches_java_flat_world() {
        use native_core::random::LegacyRandom;
        use native_persistence::nbt::Tag;
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java=std::env::var_os("MINECRAFT_JAVA_HOME").or_else(||std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(||PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_owned()];
        for lib in manifest["libraries"].as_array().unwrap() {
            if let Some(p) = lib["downloads"]["artifact"]["path"].as_str() {
                let p = game.join("libraries").join(p);
                if p.is_file() {
                    paths.push(p);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let source = temp.path().join("BonusChestOracle.java");
        std::fs::write(
            &source,
            include_str!("../../../resources/tests/java/BonusChestOracle.java"),
        )
        .unwrap();
        let run = |cmd: &mut Command| {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&source));
        let snowy_source = temp.path().join("BonusChestSnowyOracle.java");
        std::fs::write(
            &snowy_source,
            include_str!("../../tests/java/BonusChestSnowyOracle.java"),
        )
        .unwrap();
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&snowy_source));
        let snowy_output = run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg("BonusChestSnowyOracle"));
        let rows: Vec<_> = snowy_output
            .lines()
            .filter(|line| line.starts_with("S "))
            .collect();
        assert_eq!(rows.len(), 72);
        for line in rows {
            let fields: Vec<_> = line.split_whitespace().collect();
            let snowy: bool = fields[2].parse().unwrap();
            let state = BlockState {
                name: fields[1].into(),
                properties: BTreeMap::from([("snowy".into(), snowy.to_string())]),
            };
            let dy = match fields[3] {
                "up" => -1,
                "down" => 1,
                _ => 0,
            };
            assert_eq!(
                snowy_bonus_neighbor_inert(&state, dy),
                fields[5].parse::<bool>().unwrap(),
                "{line}"
            );
            assert_eq!(
                native_world::collision::button_support_face(&state, glam::IVec3::Y),
                Some(fields[6].parse::<bool>().unwrap()),
                "{line}"
            );
            assert_eq!(
                LegacyRandom::new(42).next_long(),
                fields[7].parse::<i64>().unwrap(),
                "{line}"
            );
        }
        for (arg, name, mode, snowy) in [
            ("flat", None, 4, false),
            ("flat_grass", Some("grass_block"), 5, false),
            ("flat_podzol", Some("podzol"), 6, false),
            ("flat_mycelium", Some("mycelium"), 7, false),
            ("flat_snowy_grass", Some("grass_block"), 8, true),
            ("flat_snowy_podzol", Some("podzol"), 9, true),
            ("flat_snowy_mycelium", Some("mycelium"), 10, true),
        ] {
            let output = run(Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("BonusChestOracle")
                .arg(arg));
            if snowy {
                let shape_next = output
                    .lines()
                    .find_map(|line| line.strip_prefix("T "))
                    .unwrap()
                    .parse::<i64>()
                    .unwrap();
                assert_eq!(
                    shape_next,
                    LegacyRandom::new(13).next_long(),
                    "shape callbacks consumed random state"
                );
            }
            let prefix = format!("C 0 42 {mode} true true ");
            let line = output
                .lines()
                .find(|line| line.starts_with(&prefix))
                .unwrap();
            let (_, tail) = line.split_once(" W ").unwrap();
            let (expected_writes, tail) = tail.split_once(" L ").unwrap();
            let (expected_loot, expected_next) = tail.split_once(" R ").unwrap();
            let (mut stage, _) = name.map_or_else(bonus_chest_fixture, |name| {
                bonus_chest_snowy_surface(name, snowy)
            });
            let chunks: Vec<_> = stage.region.tasks.keys().copied().collect();
            for chunk in chunks {
                while !stage.poll(chunk, 10).unwrap() {}
            }
            let mut random = LegacyRandom::new(42);
            let pos = stage
                .place_initial_bonus_chest(
                    &native_resources::bonus_chest::BonusChestFeature,
                    &mut random,
                    [0, 8, 0],
                )
                .unwrap()
                .unwrap();
            let result = stage.finish().unwrap();
            if snowy {
                let expected_snowy: Vec<bool> = output
                    .lines()
                    .find_map(|line| line.strip_prefix("G "))
                    .unwrap()
                    .split_whitespace()
                    .map(|value| value.parse().unwrap())
                    .collect();
                let actual_snowy: Vec<bool> = [[0, 0], [0, -1], [1, 0], [0, 1], [-1, 0]]
                    .into_iter()
                    .map(|[dx, dz]| {
                        result
                            .world
                            .block(pos[0] + dx, pos[1] - 1, pos[2] + dz)
                            .unwrap()
                            .properties["snowy"]
                            .parse()
                            .unwrap()
                    })
                    .collect();
                assert_eq!(
                    actual_snowy, expected_snowy,
                    "snowy support state for {arg}"
                );
            }
            let writes = result
                .edits
                .iter()
                .map(|p| {
                    let state = result.world.block(p.x, p.y, p.z).unwrap();
                    format!(
                        "{},{},{},{}",
                        p.x,
                        p.y,
                        p.z,
                        state.name.strip_prefix("minecraft:").unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join(";");
            assert_eq!(writes, expected_writes);
            let Tag::List { values, .. } =
                result.block_entity_data(ChunkPos { x: 0, z: 0 }).unwrap()
            else {
                panic!("missing block entity")
            };
            let seed = match values[0].get("LootTableSeed") {
                Some(Tag::Long(seed)) => *seed,
                None => 0,
                _ => panic!("invalid loot seed"),
            };
            assert_eq!(
                format!("{},{},{},{seed}", pos[0], pos[1], pos[2]),
                expected_loot
            );
            assert_eq!(random.next_long(), expected_next.parse::<i64>().unwrap());
        }
    }

    #[test]
    fn postprocessing_promotes_pending_potent_sulfur_transactionally() {
        use native_persistence::nbt::{Tag, TagType};
        let (mut stage, _, chunk) = fixture(false);
        let mut pending = PendingPositions::default();
        let mut values = Vec::new();
        for (index, variant) in ["dry", "wet", "dormant", "erupting", "continuous"]
            .into_iter()
            .enumerate()
        {
            let pos = [index as i32 + 2, 8, 2];
            let state = BlockState {
                name: "minecraft:potent_sulfur".into(),
                properties: BTreeMap::from([("potent_sulfur_state".into(), variant.into())]),
            };
            let world = Arc::make_mut(&mut stage.world);
            let id = world.intern_state(state);
            world.set_block_id(pos[0], pos[1], pos[2], id).unwrap();
            pending.insert(pos);
            values.push(Tag::Compound(vec![
                ("id".into(), Tag::String("DUMMY".into())),
                ("x".into(), Tag::Int(pos[0])),
                ("y".into(), Tag::Int(pos[1])),
                ("z".into(), Tag::Int(pos[2])),
            ]));
        }
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.source);
        let converted = ConvertedBlockEntities::from_proto(
            Tag::List {
                element_type: TagType::Compound,
                values,
            },
            None,
            Some(&pending),
        )
        .unwrap();
        stage
            .set_block_entities(BTreeMap::from([(chunk, converted)]))
            .unwrap();
        let mut deferred = stage.clone();
        deferred.required.clear();
        let Tag::List { values: saved, .. } =
            deferred.capture_deferred_block_entities(chunk).unwrap()
        else {
            panic!("missing deferred entities")
        };
        assert_eq!(saved.len(), 5);
        for entity in &saved {
            assert_eq!(
                entity.get("id"),
                Some(&Tag::String("minecraft:potent_sulfur".into()))
            );
            assert_eq!(entity.get("countdown"), Some(&Tag::Int(-1)));
            assert_eq!(entity.get("keepPacked"), Some(&Tag::Byte(0)));
        }
        assert_eq!(stage.block_entities[&chunk].pending.members().len(), 5);
        while !stage.poll(chunk, 1).unwrap() {}
        let result = stage.finish().unwrap();
        assert!(Arc::ptr_eq(&source, &result.world));
        let Tag::List {
            values: promoted, ..
        } = result.block_entity_data(chunk).unwrap()
        else {
            panic!("missing promoted entities")
        };
        assert_eq!(promoted.len(), 5);
        for entity in promoted {
            assert_eq!(
                entity.get("id"),
                Some(&Tag::String("minecraft:potent_sulfur".into()))
            );
            assert_eq!(entity.get("countdown"), Some(&Tag::Int(-1)));
            assert_eq!(entity.get("keepPacked"), Some(&Tag::Byte(0)));
        }
    }

    #[test]
    fn postprocessing_promotes_pending_chest_without_mutating_source() {
        use native_persistence::nbt::{Tag, TagType};
        let (mut stage, _, chunk) = fixture(false);
        let position = [2, 8, 2];
        let chest = BlockState {
            name: "minecraft:chest".into(),
            properties: BTreeMap::from([
                ("facing".into(), "west".into()),
                ("type".into(), "left".into()),
                ("waterlogged".into(), "true".into()),
            ]),
        };
        let world = Arc::make_mut(&mut stage.world);
        let id = world.intern_state(chest.clone());
        assert!(
            world
                .set_block_id(position[0], position[1], position[2], id)
                .unwrap()
        );
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.source);
        let mut pending = PendingPositions::default();
        pending.insert(position);
        let dummy = Tag::Compound(vec![
            ("id".into(), Tag::String("DUMMY".into())),
            ("x".into(), Tag::Int(position[0])),
            ("y".into(), Tag::Int(position[1])),
            ("z".into(), Tag::Int(position[2])),
        ]);
        let input = Tag::List {
            element_type: TagType::Compound,
            values: vec![dummy.clone()],
        };
        assert!(ConvertedBlockEntities::from_proto(input.clone(), None, None).is_err());
        let converted = ConvertedBlockEntities::from_proto(input, None, Some(&pending)).unwrap();
        stage
            .set_block_entities(BTreeMap::from([(chunk, converted)]))
            .unwrap();
        while !stage.poll(chunk, 1).unwrap() {}
        let result = stage.finish().unwrap();
        assert!(Arc::ptr_eq(&source, &result.world));
        assert_eq!(
            source.block(position[0], position[1], position[2]),
            Some(&chest)
        );
        let Tag::List { values, .. } = result.block_entity_data(chunk).unwrap() else {
            panic!("missing entities")
        };
        assert_eq!(values.len(), 1);
        assert_eq!(
            values[0].get("id"),
            Some(&Tag::String("minecraft:chest".into()))
        );
        assert_eq!(values[0].get("keepPacked"), Some(&Tag::Byte(0)));
        assert!(
            matches!(values[0].get("Items"), Some(Tag::List { values, .. }) if values.is_empty())
        );
        assert_eq!(dummy.get("id"), Some(&Tag::String("DUMMY".into())));
    }

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn pending_chests_promote_like_java_level_chunk() {
        use native_persistence::nbt::{self, Tag, TagType};
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let source = temp
            .path()
            .join("GeneratedPendingPostprocessingOracle.java");
        std::fs::write(
            &source,
            include_str!("../../tests/java/GeneratedPendingPostprocessingOracle.java"),
        )
        .unwrap();
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&source));
        let output = run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg("GeneratedPendingPostprocessingOracle")
            .arg(temp.path()));
        let parse = |prefix| {
            output
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
                .split_whitespace()
                .map(|p| {
                    let values: Vec<i32> = p.split(',').map(|n| n.parse().unwrap()).collect();
                    [values[0], values[1], values[2]]
                })
                .collect::<Vec<_>>()
        };
        let expected_pending = parse("P ");
        let expected_order = parse("O ");
        let expected_saved = parse("S ");
        let expected_after_saved = parse("T ");
        assert_eq!(expected_pending.len(), 12);
        assert_eq!(expected_order.len(), 24);
        for budget in [1, 100] {
            let (mut stage, _, chunk) = fixture(false);
            let state = BlockState {
                name: "minecraft:chest".into(),
                properties: BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("type".into(), "single".into()),
                    ("waterlogged".into(), "false".into()),
                ]),
            };
            let world = Arc::make_mut(&mut stage.world);
            let id = world.intern_state(state.clone());
            for i in 0..24 {
                assert!(world.set_block_id(i % 16, 8, i / 16, id).unwrap());
            }
            stage.source = Arc::clone(&stage.world);
            let mut pending = PendingPositions::default();
            let mut live = LivePositions::default();
            let mut values = Vec::new();
            for i in 0..24 {
                pending.insert([i % 16, 8, i / 16]);
            }
            for i in (0..24).step_by(2) {
                let p = [i % 16, 8, i / 16];
                pending.remove(p);
                live.insert(p);
            }
            for i in 0..24 {
                let p = [i % 16, 8, i / 16];
                if i % 2 == 0 {
                    values.push(
                        super::super::GeneratedEmptyChest {
                            position: p,
                            state: state.clone(),
                        }
                        .block_entity(),
                    );
                } else {
                    values.push(Tag::Compound(vec![
                        ("id".into(), Tag::String("DUMMY".into())),
                        ("x".into(), Tag::Int(p[0])),
                        ("y".into(), Tag::Int(p[1])),
                        ("z".into(), Tag::Int(p[2])),
                    ]));
                }
            }
            let converted = ConvertedBlockEntities::from_proto(
                Tag::List {
                    element_type: TagType::Compound,
                    values,
                },
                Some(&live),
                Some(&pending),
            )
            .unwrap();
            assert_eq!(converted.pending.positions().unwrap(), expected_pending);
            stage
                .set_block_entities(BTreeMap::from([(chunk, converted)]))
                .unwrap();
            let mut unsupported = stage.clone();
            unsupported.required.clear();
            let target = expected_saved
                .iter()
                .rev()
                .copied()
                .find(|pos| {
                    unsupported.block_entities[&chunk]
                        .pending
                        .members()
                        .contains(pos)
                })
                .unwrap();
            assert!(
                expected_saved
                    .iter()
                    .take_while(|&&pos| pos != target)
                    .any(|pos| unsupported.block_entities[&chunk]
                        .pending
                        .members()
                        .contains(pos))
            );
            let world = Arc::make_mut(&mut unsupported.world);
            let stone = world.intern_state(BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            });
            world
                .set_block_id(target[0], target[1], target[2], stone)
                .unwrap();
            let original_entities = unsupported.block_entities[&chunk].clone();
            let original_reads = unsupported.read_chunks.borrow().clone();
            assert!(unsupported.capture_deferred_block_entities(chunk).is_err());
            assert_eq!(
                unsupported.block_entities[&chunk].pending.members(),
                original_entities.pending.members()
            );
            assert_eq!(
                unsupported.block_entities[&chunk].live_records,
                original_entities.live_records
            );
            assert_eq!(
                unsupported.block_entities[&chunk].pending_records,
                original_entities.pending_records
            );
            assert_eq!(*unsupported.read_chunks.borrow(), original_reads);
            let mut saved_stage = stage.clone();
            saved_stage.required.clear();
            let Tag::List { values: saved, .. } =
                saved_stage.capture_deferred_block_entities(chunk).unwrap()
            else {
                panic!("missing saved block entities")
            };
            let coordinates = |tag: &Tag| {
                let number = |name| match tag.get(name) {
                    Some(Tag::Int(value)) => *value,
                    _ => panic!("missing position"),
                };
                [number("x"), number("y"), number("z")]
            };
            assert_eq!(
                saved.iter().map(coordinates).collect::<Vec<_>>(),
                expected_saved
            );
            for actual in &saved {
                let p = coordinates(actual);
                let expected = nbt::read(
                    &std::fs::read(temp.path().join(format!("save-{}.nbt", p[0] + p[2] * 16)))
                        .unwrap(),
                )
                .unwrap()
                .value;
                let (Tag::Compound(a), Tag::Compound(b)) = (actual, &expected) else {
                    panic!("invalid NBT")
                };
                let names_a: BTreeSet<_> =
                    a.iter().map(|(name, _)| name.to_string_lossy()).collect();
                let names_b: BTreeSet<_> =
                    b.iter().map(|(name, _)| name.to_string_lossy()).collect();
                assert_eq!(names_a, names_b, "fields at {p:?}");
                for field in names_a {
                    assert_eq!(
                        actual.get(&field),
                        expected.get(&field),
                        "field {field} at {p:?}"
                    );
                }
            }
            assert!(
                saved_stage.block_entities[&chunk]
                    .pending
                    .members()
                    .is_empty()
            );
            saved_stage.required.insert(chunk);
            while !saved_stage.poll(chunk, budget).unwrap() {}
            let saved_result = saved_stage.finish().unwrap();
            let Tag::List {
                values: after_save, ..
            } = saved_result.block_entity_data(chunk).unwrap()
            else {
                panic!("missing block entities")
            };
            assert_eq!(
                after_save.iter().map(coordinates).collect::<Vec<_>>(),
                expected_after_saved
            );
            while !stage.poll(chunk, budget).unwrap() {}
            let result = stage.finish().unwrap();
            let Tag::List { values, .. } = result.block_entity_data(chunk).unwrap() else {
                panic!("missing entity list")
            };
            let coordinates = |tag: &Tag| {
                let number = |name| match tag.get(name) {
                    Some(Tag::Int(value)) => *value,
                    _ => panic!("missing position"),
                };
                [number("x"), number("y"), number("z")]
            };
            assert_eq!(
                values.iter().map(coordinates).collect::<Vec<_>>(),
                expected_order
            );
            for actual in &values {
                let p = coordinates(actual);
                let expected = nbt::read(
                    &std::fs::read(temp.path().join(format!("{}.nbt", p[0] + p[2] * 16))).unwrap(),
                )
                .unwrap()
                .value;
                let (Tag::Compound(a), Tag::Compound(b)) = (actual, &expected) else {
                    panic!("invalid NBT")
                };
                let names_a: BTreeSet<_> =
                    a.iter().map(|(name, _)| name.to_string_lossy()).collect();
                let names_b: BTreeSet<_> =
                    b.iter().map(|(name, _)| name.to_string_lossy()).collect();
                assert_eq!(names_a, names_b, "fields at {p:?}");
                for field in names_a {
                    assert_eq!(
                        actual.get(&field),
                        expected.get(&field),
                        "field {field} at {p:?}"
                    );
                }
            }
        }
    }

    fn result_trace(budget: usize) -> Vec<String> {
        let (mut stage, source, pos) = fixture(false);
        while !stage.poll(pos, budget).unwrap() {}
        let result = stage.finish().unwrap();
        assert!(Arc::ptr_eq(&source, &result.world));
        let mut trace = Vec::new();
        for tick in result.ticks.chunk(pos).unwrap().blocks.pack(100) {
            trace.push(format!(
                "{} {},{},{} {} {}",
                tick.kind,
                tick.position[0],
                tick.position[1],
                tick.position[2],
                tick.delay,
                tick.priority
            ));
        }
        trace.push(format!("counter {}", result.ticks.next_sub_tick()));
        trace
    }

    fn mushroom_case(mushroom: &str, support: &str, tagged: bool, brightness: u8) -> String {
        use native_resources::{
            ore_feature::OreBlockTags,
            packs::{ResourceId, ResourceProvider},
        };
        use native_world::generation_light::VisibleLightColumn;
        struct TagSource {
            support: String,
            tagged: bool,
        }
        impl ResourceProvider for TagSource {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if matches!(
                    path,
                    "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                        | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json"
                ) {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                if path != "data/minecraft/tags/block/overrides_mushroom_light_requirement.json" {
                    return Ok(None);
                }
                Ok(Some(serde_json::to_vec(
                    &serde_json::json!({"values": if self.tagged { vec![self.support.clone()] } else { vec![] }}),
                )?))
            }
        }
        let pos = ChunkPos { x: 0, z: 0 };
        let id = |name: &str| format!("minecraft:{name}");
        let registry = BTreeSet::from([id("air"), id("void_air"), id(mushroom), id(support)]);
        let tags = OreBlockTags::load(
            &mut TagSource {
                support: id(support),
                tagged,
            },
            &registry,
            &BTreeSet::from([
                ResourceId::parse("minecraft:overrides_mushroom_light_requirement").unwrap(),
            ]),
        )
        .unwrap();
        let heightmap_tags = native_resources::heightmap_tags::HeightmapTags::load(
            &mut TagSource {
                support: id(support),
                tagged,
            },
            &registry,
        )
        .unwrap();
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: id("air"),
            properties: BTreeMap::new(),
        });
        let plant = world.intern_state(BlockState {
            name: id(mushroom),
            properties: BTreeMap::new(),
        });
        let properties = match support {
            "grass_block" | "podzol" | "mycelium" => {
                BTreeMap::from([("snowy".into(), "false".into())])
            }
            "water" => BTreeMap::from([("level".into(), "0".into())]),
            "chest" => BTreeMap::from([
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), "false".into()),
            ]),
            _ => BTreeMap::new(),
        };
        let support_id = world.intern_state(BlockState {
            name: id(support),
            properties,
        });
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        blocks[8 + 8 * 16 + 8 * 256] = plant;
        blocks[8 + 8 * 16 + 7 * 256] = support_id;
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:spawn".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let source = Arc::new(world);
        let mut light = VisibleLightSnapshot::new(true, false);
        light.insert_complete_column(
            pos,
            VisibleLightColumn::new(
                BTreeMap::from([(
                    0,
                    Arc::new([brightness | brightness << 4; native_world::loaded::LIGHT_BYTES]),
                )]),
                BTreeMap::new(),
            ),
        );
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        let region = ConvertedPostprocessingRegion {
            tasks: BTreeMap::from([(pos, PostprocessingTask::new(Arc::new(marks), pos))]),
            ticks: RegionTicks::new(
                BTreeMap::from([(
                    pos,
                    ConvertedChunkTicks {
                        blocks: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                        fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                    },
                )]),
                100,
                0,
            )
            .unwrap(),
        };
        let mut stage = GeneratedPostprocessing::new(
            Arc::clone(&source),
            0,
            16,
            region,
            Some(light),
            Some(Arc::new(tags)),
            BTreeMap::from([(pos, fixture_maps(9))]),
            Some(Arc::new(heightmap_tags)),
        );
        while !stage.poll(pos, 1).unwrap() {}
        let result = stage.finish().unwrap();
        assert_eq!(
            result.light_reads,
            if tagged {
                BTreeSet::new()
            } else {
                BTreeSet::from([pos])
            }
        );
        assert_eq!(result.light_reads, result.sealed_light_reads);
        assert_eq!(source.block(8, 8, 8).unwrap().name, id(mushroom));
        let state = &result.world.block(8, 8, 8).unwrap().name;
        let removed = state == "minecraft:air";
        assert_eq!(result.edits.len(), usize::from(removed));
        assert_eq!(
            result.light_checks.len(),
            usize::from(removed && mushroom == "brown_mushroom")
        );
        let maps = result.heightmaps[&pos].to_tag().unwrap();
        let document = native_persistence::nbt::NamedTag {
            name: "".into(),
            value: native_persistence::nbt::Tag::Compound(vec![("Heightmaps".into(), maps)]),
        };
        let heights = native_persistence::heightmap::SpawnHeightmaps::read(
            &document,
            native_persistence::heightmap::HeightBounds {
                min_y: 0,
                max_y: 16,
            },
        )
        .unwrap();
        assert_eq!(
            heights
                .highest(
                    native_persistence::heightmap::SpawnHeightmapKind::WorldSurface,
                    8,
                    8
                )
                .unwrap()
                + 1,
            if removed {
                if support == "air" { 0 } else { 8 }
            } else {
                9
            }
        );
        format!(
            "{} {} {} {} {} {} {}",
            id(mushroom),
            id(support),
            tagged,
            brightness,
            state,
            usize::from(removed),
            if removed { 276 } else { -1 }
        )
    }

    #[test]
    fn mushroom_removal_preserves_source_and_records_light_and_heightmap_work() {
        assert_eq!(
            mushroom_case("brown_mushroom", "stone", false, 12),
            "minecraft:brown_mushroom minecraft:stone false 12 minecraft:brown_mushroom 0 -1"
        );
        assert_eq!(
            mushroom_case("brown_mushroom", "stone", false, 13),
            "minecraft:brown_mushroom minecraft:stone false 13 minecraft:air 1 276"
        );
        assert_eq!(
            mushroom_case("red_mushroom", "stone", true, 15),
            "minecraft:red_mushroom minecraft:stone true 15 minecraft:red_mushroom 0 -1"
        );
        assert_eq!(
            mushroom_case("red_mushroom", "air", false, 0),
            "minecraft:red_mushroom minecraft:air false 0 minecraft:air 1 276"
        );
    }

    fn leaf_case(name: &str, distance: u8, tagged: bool, budget: usize) -> String {
        use native_resources::{
            ore_feature::OreBlockTags,
            packs::{ResourceId, ResourceProvider},
        };
        struct TagSource(bool);
        impl ResourceProvider for TagSource {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/minecraft/tags/block/prevents_nearby_leaf_decay.json" {
                    return Ok(Some(serde_json::to_vec(&serde_json::json!({
                        "values": if self.0 { vec!["minecraft:stone"] } else { vec![] }
                    }))?));
                }
                Ok(None)
            }
        }
        let (mut stage, _, pos) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let leaf = world.intern_state(BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::from([
                ("distance".into(), distance.to_string()),
                ("persistent".into(), "false".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        });
        let section = Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&pos).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        );
        section.blocks.as_mut().unwrap().fill(stone);
        world.set_block_id(8, 8, 8, leaf).unwrap();
        stage.source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        marks.mark(8, 8, 8);
        stage.region.tasks = BTreeMap::from([(pos, PostprocessingTask::new(Arc::new(marks), pos))]);
        stage.required = BTreeSet::from([pos]);
        stage.region.ticks = RegionTicks::new(
            BTreeMap::from([(
                pos,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                    fluids: ChunkTicks::from_saved(pos, vec![]).unwrap(),
                },
            )]),
            100,
            2,
        )
        .unwrap();
        let tag = ResourceId::parse("minecraft:prevents_nearby_leaf_decay").unwrap();
        let registry = BTreeSet::from(["minecraft:stone".to_owned(), format!("minecraft:{name}")]);
        stage.set_leaf_tags(Some(Arc::new(
            OreBlockTags::load(&mut TagSource(tagged), &registry, &BTreeSet::from([tag])).unwrap(),
        )));
        while !stage.poll(pos, budget).unwrap() {}
        let result = stage.finish().unwrap();
        let ticks = result.ticks.chunk(pos).unwrap().blocks.pack(100);
        assert!(result.edits.is_empty());
        assert_eq!(
            result.world.block(8, 8, 8).unwrap().name,
            format!("minecraft:{name}")
        );
        format!(
            "minecraft:{name} {distance} {tagged} {} {} {}",
            ticks.len(),
            ticks.first().map_or(-1, |tick| tick.delay),
            result.ticks.next_sub_tick()
        )
    }

    #[test]
    fn leaf_postprocessing_schedules_once_and_accounts_for_each_attempt() {
        assert_eq!(
            leaf_case("oak_leaves", 1, true, 1),
            "minecraft:oak_leaves 1 true 0 -1 2"
        );
        assert_eq!(
            leaf_case("oak_leaves", 1, false, 1),
            "minecraft:oak_leaves 1 false 1 1 14"
        );
        assert_eq!(
            leaf_case("cherry_leaves", 7, true, 100),
            "minecraft:cherry_leaves 7 true 1 1 14"
        );
    }

    #[test]
    fn leaves_reject_missing_tags_and_invalid_states() {
        let state = |distance: &str, waterlogged: &str| BlockState {
            name: "minecraft:oak_leaves".into(),
            properties: BTreeMap::from([
                ("distance".into(), distance.into()),
                ("persistent".into(), "true".into()),
                ("waterlogged".into(), waterlogged.into()),
            ]),
        };
        assert!(matches!(
            supported_postprocessing_block(&state("1", "true")),
            Ok(DryBlock::Leaves)
        ));
        assert!(supported_postprocessing_block(&state("01", "false")).is_err());
        assert!(supported_postprocessing_block(&state("8", "false")).is_err());
        let (mut stage, _, pos) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let leaf = world.intern_state(state("1", "false"));
        world.set_block_id(8, 8, 8, leaf).unwrap();
        let before = Arc::clone(&stage.world);
        assert!(stage.poll(pos, 1).is_err());
        assert!(stage.finish().is_err());
        assert_eq!(before.block(8, 8, 8).unwrap().name, "minecraft:oak_leaves");
    }

    fn contained_liquid_case(name: &str, level: u8, occupy: bool) -> String {
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let liquid = world.intern_state(BlockState {
            name: format!("minecraft:{name}"),
            properties: BTreeMap::from([("level".into(), level.to_string())]),
        });
        let section = Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        );
        section.blocks.as_mut().unwrap().fill(stone);
        world.set_block_id(8, 8, 8, liquid).unwrap();
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(8, 8, 8);
        stage.region.tasks =
            BTreeMap::from([(chunk, PostprocessingTask::new(Arc::new(marks), chunk))]);
        stage.required = BTreeSet::from([chunk]);
        stage.set_bubble_tags(Some(Arc::new(
            native_resources::fluid_tags::BubbleColumnTags::with_fluids(
                BTreeSet::new(),
                BTreeSet::new(),
                if occupy {
                    BTreeSet::from([format!("minecraft:{name}")])
                } else {
                    BTreeSet::new()
                },
            ),
        )));
        while !stage.poll(chunk, 1).unwrap() {}
        let result = stage.finish().unwrap();
        assert!(Arc::ptr_eq(&source, &result.world));
        assert!(result.edits.is_empty());
        format!(
            "minecraft:{name} {level} {occupy} {}",
            result.world.block(8, 8, 8).unwrap().name
        )
    }

    #[test]
    fn enclosed_liquid_ticks_preserve_world_and_reject_flow_or_bubbles() {
        assert_eq!(
            contained_liquid_case("water", 0, true),
            "minecraft:water 0 true minecraft:water"
        );
        assert_eq!(
            contained_liquid_case("lava", 0, false),
            "minecraft:lava 0 false minecraft:lava"
        );
        let (mut stage, source, pos) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        world.set_block_id(8, 8, 8, water).unwrap();
        world.set_block_id(8, 7, 8, air).unwrap();
        let before = Arc::clone(&stage.world);
        assert!(stage.poll(pos, 1).is_err());
        assert!(stage.finish().is_err());
        assert_eq!(before.block(8, 7, 8).unwrap().name, "minecraft:air");
        assert_eq!(source.block(8, 8, 8).unwrap().name, "minecraft:sand");

        let (mut stage, _, pos) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&pos).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
        world.set_block_id(8, 8, 8, water).unwrap();
        let before = Arc::clone(&stage.world);
        stage.set_bubble_tags(Some(Arc::new(
            native_resources::fluid_tags::BubbleColumnTags::new(
                BTreeSet::from(["minecraft:stone".into()]),
                BTreeSet::new(),
            ),
        )));
        assert!(stage.poll(pos, 1).is_err());
        assert!(stage.finish().is_err());
        assert_eq!(before.block(8, 8, 8).unwrap().name, "minecraft:water");
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn contained_liquid_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedContainedLiquidPostprocessingOracle",
            include_str!("../../tests/java/GeneratedContainedLiquidPostprocessingOracle.java"),
        );
        let mut expected = Vec::new();
        for liquid in ["water", "lava"] {
            for occupy in [false, true] {
                for fast in [false, true] {
                    expected.push(format!(
                        "{} {fast}",
                        contained_liquid_case(liquid, 0, occupy)
                    ));
                }
            }
        }
        assert_eq!(actual, expected);
    }

    fn water_spread_trace(case: &str) -> Vec<String> {
        use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};
        struct Tags;
        impl ResourceProvider for Tags {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path == "data/minecraft/loot_table/blocks/ladder.json" {
                    return Ok(Some(br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:ladder"}]}]}"#.to_vec()));
                }
                if path == "data/minecraft/loot_table/blocks/glow_lichen.json" {
                    return Ok(Some(br#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:glow_lichen"}]}]}"#.to_vec()));
                }
                if path.ends_with("blocks_motion_in_heightmap.json")
                    || path.ends_with("blocks_motion_in_heightmap_no_leaves.json")
                {
                    return Ok(Some(
                        br#"{"values":["minecraft:stone","minecraft:cobblestone","minecraft:obsidian","minecraft:basalt","minecraft:blue_ice","minecraft:soul_soil","minecraft:sulfur","minecraft:cinnabar","minecraft:sand","minecraft:stone_slab","minecraft:oak_slab","minecraft:oak_stairs","minecraft:oak_fence","minecraft:grass_block","minecraft:podzol","minecraft:mycelium"]}"#.to_vec(),
                    ));
                }
                if path == "data/minecraft/tags/block/prevents_nearby_leaf_decay.json" {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                if matches!(
                    path,
                    "data/minecraft/tags/block/fences.json"
                        | "data/minecraft/tags/block/wooden_fences.json"
                ) {
                    return Ok(Some(br#"{"values":["minecraft:oak_fence"]}"#.to_vec()));
                }
                if path == "data/minecraft/tags/block/shulker_boxes.json" {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                if path == "data/minecraft/tags/block/walls.json" {
                    return Ok(Some(
                        br#"{"values":["minecraft:stone_brick_wall"]}"#.to_vec(),
                    ));
                }
                if path == "data/minecraft/tags/block/wall_post_override.json" {
                    return Ok(Some(br#"{"values":[]}"#.to_vec()));
                }
                if path == "data/minecraft/tags/block/speleothems.json" {
                    return Ok(Some(
                        br#"{"values":["minecraft:sulfur_spike","minecraft:pointed_dripstone"]}"#
                            .to_vec(),
                    ));
                }
                Ok(None)
            }
        }
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let sand = world.intern_state(BlockState {
            name: "minecraft:sand".into(),
            properties: BTreeMap::new(),
        });
        let dirt = world.intern_state(BlockState {
            name: "minecraft:dirt".into(),
            properties: BTreeMap::new(),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(if case.starts_with("section_") { air } else { stone });
        let origin_x = if case.starts_with("edge") { 15 } else { 8 };
        let east_chunk = ChunkPos { x: 1, z: 0 };
        if case.starts_with("edge") {
            let mut east = world.chunks[&chunk].as_ref().clone();
            east.position = east_chunk;
            if case.starts_with("edge_section_") {
                Arc::make_mut(east.sections.get_mut(&0).unwrap())
                    .blocks
                    .as_mut()
                    .unwrap()
                    .fill(air);
            }
            world.chunks.insert(east_chunk, Arc::new(east));
        }
        world.set_block_id(origin_x, 8, 8, water).unwrap();
        match case {
            "section_water_drain" | "section_lava_drain" => {
                let fluid = world.intern_state(BlockState {
                    name: if case == "section_water_drain" {
                        "minecraft:water"
                    } else {
                        "minecraft:lava"
                    }
                    .into(),
                    properties: BTreeMap::from([("level".into(), "1".into())]),
                });
                world.set_block_id(origin_x, 8, 8, fluid).unwrap();
            }
            "section_ladder" => {
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "east".into()),
                        ("waterlogged".into(), "false".into()),
                    ]),
                });
                world.set_block_id(origin_x, 8, 8, ladder).unwrap();
            }
            "edge_section_water" => {}
            "edge_section_lava" => {
                let lava = world.intern_state(BlockState {
                    name: "minecraft:lava".into(),
                    properties: BTreeMap::from([("level".into(), "0".into())]),
                });
                world.set_block_id(origin_x, 8, 8, lava).unwrap();
            }
            case if case.starts_with("lava_down_")
                || case.starts_with("lava_sides_")
                || case.starts_with("lava_rise_")
                || case.starts_with("lava_convert_")
                || case.starts_with("lava_water_down_")
                || case.starts_with("lava_touch_")
                || case.starts_with("lava_wet_")
                || case.starts_with("lava_dry_") =>
            {
                let lava = world.intern_state(BlockState {
                    name: "minecraft:lava".into(),
                    properties: BTreeMap::from([(
                        "level".into(),
                        if case.ends_with("_drain") { "4" } else { "0" }.into(),
                    )]),
                });
                world.set_block_id(origin_x, 8, 8, lava).unwrap();
                if case.starts_with("lava_wet_") || case.starts_with("lava_dry_") {
                    world.set_block_id(origin_x + 1, 8, 8, air).unwrap();
                    let wet_case = case.replacen("lava_dry_", "lava_wet_", 1);
                    let fixture_case = wet_case
                        .strip_suffix("_target")
                        .or_else(|| wet_case.strip_suffix("_drain"))
                        .unwrap_or(&wet_case);
                    let (name, properties): (&str, Vec<(&str, &str)>) = match fixture_case {
                        "lava_wet_slab_bottom" => (
                            "stone_slab",
                            vec![("type", "bottom"), ("waterlogged", "true")],
                        ),
                        "lava_wet_slab_top" => {
                            ("stone_slab", vec![("type", "top"), ("waterlogged", "true")])
                        }
                        "lava_wet_stair" => (
                            "oak_stairs",
                            vec![
                                ("facing", "north"),
                                ("half", "bottom"),
                                ("shape", "straight"),
                                ("waterlogged", "true"),
                            ],
                        ),
                        "lava_wet_fence" => (
                            "oak_fence",
                            vec![
                                ("north", "false"),
                                ("east", "false"),
                                ("south", "false"),
                                ("west", "false"),
                                ("waterlogged", "true"),
                            ],
                        ),
                        "lava_wet_ladder" => {
                            ("ladder", vec![("facing", "east"), ("waterlogged", "true")])
                        }
                        "lava_wet_lichen" => (
                            "glow_lichen",
                            vec![
                                ("down", "false"),
                                ("up", "false"),
                                ("north", "false"),
                                ("south", "false"),
                                ("west", "false"),
                                ("east", "true"),
                                ("waterlogged", "true"),
                            ],
                        ),
                        "lava_wet_leaves" => (
                            "oak_leaves",
                            vec![
                                ("distance", "7"),
                                ("persistent", "false"),
                                ("waterlogged", "true"),
                            ],
                        ),
                        _ => panic!("unknown lava waterlogged fixture"),
                    };
                    let block = world.intern_state(BlockState {
                        name: format!("minecraft:{name}"),
                        properties: properties
                            .into_iter()
                            .map(|(key, value)| {
                                let value = match (key, case) {
                                    ("waterlogged", case) if case.starts_with("lava_dry_") => {
                                        "false"
                                    }
                                    ("facing", case) if case.ends_with("ladder_drain") => "west",
                                    _ => value,
                                };
                                (key.into(), value.into())
                            })
                            .collect(),
                    });
                    let z = if case.ends_with("_target") || case.ends_with("_drain") {
                        8
                    } else {
                        7
                    };
                    world.set_block_id(origin_x + 1, 8, z, block).unwrap();
                }
                if case.starts_with("lava_touch_") {
                    world.set_block_id(origin_x + 1, 8, 8, air).unwrap();
                    if case.starts_with("lava_touch_water") {
                        world.set_block_id(origin_x + 1, 8, 7, water).unwrap();
                    } else {
                        let soul = world.intern_state(BlockState {
                            name: "minecraft:soul_soil".into(),
                            properties: BTreeMap::new(),
                        });
                        let ice = world.intern_state(BlockState {
                            name: "minecraft:blue_ice".into(),
                            properties: BTreeMap::new(),
                        });
                        world.set_block_id(origin_x + 1, 7, 8, soul).unwrap();
                        world.set_block_id(origin_x + 1, 8, 7, ice).unwrap();
                    }
                }
                if case.starts_with("lava_water_down_") {
                    let level = if case.ends_with("_flow") { "4" } else { "0" };
                    let water = world.intern_state(BlockState {
                        name: "minecraft:water".into(),
                        properties: BTreeMap::from([("level".into(), level.into())]),
                    });
                    world.set_block_id(origin_x, 7, 8, water).unwrap();
                    if case.ends_with("_adjacent") {
                        world.set_block_id(origin_x + 1, 7, 8, water).unwrap();
                    }
                }
                if case.starts_with("lava_rise_") || case.starts_with("lava_convert_") {
                    let flowing = world.intern_state(BlockState {
                        name: "minecraft:lava".into(),
                        properties: BTreeMap::from([("level".into(), "4".into())]),
                    });
                    world.set_block_id(origin_x, 8, 8, flowing).unwrap();
                    world.set_block_id(origin_x - 1, 8, 8, lava).unwrap();
                    if case.starts_with("lava_convert_") {
                        world.set_block_id(origin_x, 8, 7, lava).unwrap();
                    }
                    if case == "lava_convert_on_water" {
                        world.set_block_id(origin_x + 1, 8, 8, water).unwrap();
                    }
                }
                if case.starts_with("lava_down_") {
                    world.set_block_id(origin_x, 7, 8, air).unwrap();
                    if let Some(name) = case.strip_prefix("lava_down_")
                        && matches!(name, "sand" | "red_sand" | "gravel")
                    {
                        let falling = world.intern_state(BlockState {
                            name: format!("minecraft:{name}"),
                            properties: BTreeMap::new(),
                        });
                        world.set_block_id(origin_x + 1, 7, 8, falling).unwrap();
                    }
                } else if case.starts_with("lava_sides_") {
                    for [x, y, z] in [[8, 8, 7], [8, 8, 9], [7, 8, 8], [9, 8, 8]] {
                        world.set_block_id(x, y, z, air).unwrap();
                    }
                }
            }
            "water_touch_lava_source"
            | "water_touch_lava_flow"
            | "water_touch_lava_cascade"
            | "water_touch_lava_unsupported" => {
                world.set_block_id(origin_x, 7, 8, air).unwrap();
                let lava = world.intern_state(BlockState {
                    name: "minecraft:lava".into(),
                    properties: BTreeMap::from([(
                        "level".into(),
                        if case.ends_with("flow") { "4" } else { "0" }.into(),
                    )]),
                });
                world.set_block_id(origin_x + 1, 7, 8, lava).unwrap();
                if case == "water_touch_lava_cascade" {
                    world.set_block_id(origin_x - 1, 7, 8, lava).unwrap();
                }
                if case == "water_touch_lava_unsupported" {
                    let unsupported = world.intern_state(BlockState {
                        name: "example:unsupported".into(),
                        properties: BTreeMap::new(),
                    });
                    world.set_block_id(origin_x + 2, 7, 8, unsupported).unwrap();
                }
            }
            case if case.starts_with("lava_drain_") => {
                let material = case.strip_prefix("lava_drain_").unwrap();
                let level = if matches!(material, "sand" | "red_sand" | "gravel" | "sand_all")
                    || material.starts_with("liquid_")
                {
                    4
                } else {
                    case.strip_prefix("lava_drain_")
                        .unwrap()
                        .parse::<u8>()
                        .unwrap()
                };
                let lava = world.intern_state(BlockState {
                    name: "minecraft:lava".into(),
                    properties: BTreeMap::from([("level".into(), level.to_string())]),
                });
                world.set_block_id(origin_x, 8, 8, lava).unwrap();
                if matches!(material, "sand" | "red_sand" | "gravel" | "sand_all") {
                    let falling = world.intern_state(BlockState {
                        name: format!(
                            "minecraft:{}",
                            if material == "sand_all" {
                                "sand"
                            } else {
                                material
                            }
                        ),
                        properties: BTreeMap::new(),
                    });
                    if material == "sand_all" {
                        for [x, y, z] in [
                            [7, 8, 8],
                            [9, 8, 8],
                            [8, 8, 7],
                            [8, 8, 9],
                            [8, 7, 8],
                            [8, 9, 8],
                        ] {
                            world.set_block_id(x, y, z, falling).unwrap();
                        }
                    } else {
                        world.set_block_id(origin_x, 9, 8, falling).unwrap();
                    }
                }
                if let Some(liquid_case) = material.strip_prefix("liquid_") {
                    let liquid_case = liquid_case
                        .strip_suffix("_unconfigured")
                        .unwrap_or(liquid_case);
                    let parts: Vec<_> = liquid_case.split('_').collect();
                    let [kind, direction, amount] = parts.as_slice() else {
                        panic!("invalid liquid case")
                    };
                    let position = match *direction {
                        "west" => [7, 8, 8],
                        "east" => [9, 8, 8],
                        "north" => [8, 8, 7],
                        "south" => [8, 8, 9],
                        "below" => [8, 7, 8],
                        "above" => [8, 9, 8],
                        _ => panic!("invalid liquid direction"),
                    };
                    let neighbor = world.intern_state(BlockState {
                        name: format!("minecraft:{kind}"),
                        properties: BTreeMap::from([(
                            "level".into(),
                            if *amount == "flow" { "4" } else { "0" }.into(),
                        )]),
                    });
                    world
                        .set_block_id(position[0], position[1], position[2], neighbor)
                        .unwrap();
                }
            }
            "dry_lichen_on" | "dry_lichen_off" | "dry_lichen_down" | "dry_lichen_support" => {
                let lichen = world.intern_state(BlockState {
                    name: "minecraft:glow_lichen".into(),
                    properties: [
                        "down",
                        "up",
                        "north",
                        "south",
                        "west",
                        "east",
                        "waterlogged",
                    ]
                    .into_iter()
                    .map(|key| (key.into(), (key == "east").to_string()))
                    .collect(),
                });
                if case == "dry_lichen_down" || case == "dry_lichen_support" {
                    world.set_block_id(8, 7, 8, lichen).unwrap();
                    if case == "dry_lichen_down" {
                        world.set_block_id(8, 7, 7, water).unwrap();
                        world.set_block_id(8, 7, 9, water).unwrap();
                    } else {
                        let flowing = world.intern_state(BlockState {
                            name: "minecraft:water".into(),
                            properties: BTreeMap::from([("level".into(), "4".into())]),
                        });
                        world.set_block_id(8, 8, 8, flowing).unwrap();
                        world.set_block_id(7, 8, 8, water).unwrap();
                        world.set_block_id(8, 8, 7, water).unwrap();
                    }
                } else {
                    world.set_block_id(9, 8, 8, lichen).unwrap();
                    world.set_block_id(9, 8, 7, water).unwrap();
                }
            }
            case if case.starts_with("snow_water_") || case.starts_with("snow_fence_") => {
                let is_water = case.starts_with("snow_water_");
                let suffix = case
                    .strip_prefix(if is_water {
                        "snow_water_"
                    } else {
                        "snow_fence_"
                    })
                    .unwrap();
                let mut parts = suffix.rsplitn(3, '_');
                let _tagged = parts.next().unwrap();
                let initial = parts.next().unwrap();
                let name = parts.next().unwrap();
                let snowy = world.intern_state(BlockState {
                    name: format!("minecraft:{name}"),
                    properties: BTreeMap::from([("snowy".into(), initial.into())]),
                });
                if is_water {
                    world.set_block_id(8, 7, 8, air).unwrap();
                    world.set_block_id(8, 6, 8, snowy).unwrap();
                } else {
                    let fence = world.intern_state(BlockState {
                        name: "minecraft:oak_fence".into(),
                        properties: ["north", "east", "south", "west", "waterlogged"]
                            .into_iter()
                            .map(|name| {
                                (
                                    name.into(),
                                    (name == "east" || name == "waterlogged").to_string(),
                                )
                            })
                            .collect(),
                    });
                    world.set_block_id(8, 8, 8, fence).unwrap();
                    world.set_block_id(9, 8, 8, air).unwrap();
                    world.set_block_id(8, 7, 8, snowy).unwrap();
                }
            }
            case if case.starts_with("aquatic_noop_")
                || case.starts_with("aquatic_flow_")
                || case == "kelp_invalid"
                || case == "seagrass_change"
                || case == "seagrass_invalid" =>
            {
                let (kind, direction) = if case == "kelp_invalid" {
                    ("26", "below")
                } else if case == "seagrass_change" {
                    ("short", "below")
                } else if case == "seagrass_invalid" {
                    ("invalid", "below")
                } else {
                    case.strip_prefix("aquatic_noop_")
                        .or_else(|| case.strip_prefix("aquatic_flow_"))
                        .unwrap()
                        .split_once('_')
                        .unwrap()
                };
                let (name, properties) = match kind {
                    "body" => ("kelp_plant", BTreeMap::new()),
                    "short" => ("seagrass", BTreeMap::new()),
                    "lower" | "upper" | "invalid" => (
                        "tall_seagrass",
                        BTreeMap::from([("half".into(), kind.into())]),
                    ),
                    _ => ("kelp", BTreeMap::from([("age".into(), kind.into())])),
                };
                let plant = world.intern_state(BlockState {
                    name: format!("minecraft:{name}"),
                    properties,
                });
                let [x, y, z] = match direction {
                    "below" => [8, 7, 8],
                    "north" => [8, 8, 7],
                    "south" => [8, 8, 9],
                    "west" => [7, 8, 8],
                    "east" => [9, 8, 8],
                    _ => panic!("invalid kelp fixture direction"),
                };
                world.set_block_id(x, y, z, plant).unwrap();
                if case.starts_with("aquatic_flow_") {
                    let flowing = world.intern_state(BlockState {
                        name: "minecraft:water".into(),
                        properties: BTreeMap::from([("level".into(), "1".into())]),
                    });
                    world.set_block_id(8, 8, 8, flowing).unwrap();
                }
                if case == "seagrass_change" {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
            }
            case if case.starts_with("kelp_live_") => {
                let head = case.contains("_head");
                let plant = world.intern_state(BlockState {
                    name: if head {
                        "minecraft:kelp"
                    } else {
                        "minecraft:kelp_plant"
                    }
                    .into(),
                    properties: if head {
                        BTreeMap::from([("age".into(), "17".into())])
                    } else {
                        BTreeMap::new()
                    },
                });
                if case.contains("_side_") {
                    world.set_block_id(8, 7, 8, air).unwrap();
                    world.set_block_id(9, 7, 8, plant).unwrap();
                } else if case.contains("_over_") || case.contains("_under_") {
                    world.set_block_id(9, 8, 8, air).unwrap();
                    world
                        .set_block_id(9, if case.contains("_over_") { 7 } else { 9 }, 8, plant)
                        .unwrap();
                } else {
                    world.set_block_id(8, 8, 8, plant).unwrap();
                    if case.ends_with("_chain") {
                        let body = world.intern_state(BlockState {
                            name: "minecraft:kelp_plant".into(),
                            properties: BTreeMap::new(),
                        });
                        world.set_block_id(8, 9, 8, body).unwrap();
                    }
                }
            }
            case if case.starts_with("tall_live_") => {
                let lower = case.contains("_lower");
                let pos = if case.contains("_side_") || case.contains("_over_") {
                    [9, 7, 8]
                } else if case.contains("_under_") {
                    [9, 9, 8]
                } else {
                    [8, 8, 8]
                };
                let plant = world.intern_state(BlockState {
                    name: "minecraft:tall_seagrass".into(),
                    properties: BTreeMap::from([(
                        "half".into(),
                        if lower { "lower" } else { "upper" }.into(),
                    )]),
                });
                if case.contains("_side_") {
                    world.set_block_id(8, 7, 8, air).unwrap();
                } else if case.contains("_over_") || case.contains("_under_") {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case.ends_with("_down") {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
                world.set_block_id(pos[0], pos[1], pos[2], plant).unwrap();
                if !case.contains("_orphan") {
                    let pair = world.intern_state(BlockState {
                        name: "minecraft:tall_seagrass".into(),
                        properties: BTreeMap::from([(
                            "half".into(),
                            if lower { "upper" } else { "lower" }.into(),
                        )]),
                    });
                    world
                        .set_block_id(pos[0], pos[1] + if lower { 1 } else { -1 }, pos[2], pair)
                        .unwrap();
                }
            }
            case if case.starts_with("seagrass_neighbor_")
                || case.starts_with("marked_seagrass_") =>
            {
                let plant = world.intern_state(BlockState {
                    name: "minecraft:seagrass".into(),
                    properties: BTreeMap::new(),
                });
                if case.starts_with("seagrass_neighbor_") {
                    world.set_block_id(8, 7, 8, air).unwrap();
                    world.set_block_id(9, 7, 8, plant).unwrap();
                    if case.contains("_broken") {
                        world.set_block_id(9, 6, 8, air).unwrap();
                    }
                } else {
                    world.set_block_id(8, 8, 8, plant).unwrap();
                    if case.ends_with("_side") {
                        world.set_block_id(9, 8, 8, air).unwrap();
                    }
                    if case.ends_with("_unsupported") {
                        world.set_block_id(8, 7, 8, air).unwrap();
                    }
                }
            }
            "down" | "down_sand" | "down_wet_slab" => {
                world.set_block_id(8, 7, 8, air).unwrap();
                if case == "down_sand" {
                    world.set_block_id(9, 7, 8, sand).unwrap();
                }
                if case == "down_wet_slab" {
                    let slab = world.intern_state(BlockState {
                        name: "minecraft:stone_slab".into(),
                        properties: BTreeMap::from([
                            ("type".into(), "bottom".into()),
                            ("waterlogged".into(), "true".into()),
                        ]),
                    });
                    world.set_block_id(9, 7, 8, slab).unwrap();
                }
            }
            "sides" => {
                for [x, y, z] in [[8, 8, 7], [8, 8, 9], [7, 8, 8], [9, 8, 8]] {
                    world.set_block_id(x, y, z, air).unwrap();
                }
            }
            "bubble_magma" | "bubble_magma_stack" | "bubble_magma_near" | "bubble_magma_both"
            | "bubble_magma_spike" | "bubble_magma_guard" => {
                let magma = world.intern_state(BlockState {
                    name: "minecraft:magma_block".into(),
                    properties: BTreeMap::new(),
                });
                world.set_block_id(8, 7, 8, magma).unwrap();
                if case == "bubble_magma_stack" {
                    world.set_block_id(8, 9, 8, water).unwrap();
                }
                if case == "bubble_magma_near" {
                    world.set_block_id(9, 8, 8, water).unwrap();
                }
                if case == "bubble_magma_spike" {
                    let spike = world.intern_state(BlockState {
                        name: "minecraft:sulfur_spike".into(),
                        properties: BTreeMap::from([
                            ("thickness".into(), "tip".into()),
                            ("vertical_direction".into(), "up".into()),
                            ("waterlogged".into(), "true".into()),
                        ]),
                    });
                    world.set_block_id(9, 8, 8, spike).unwrap();
                }
                if case == "bubble_magma_guard" {
                    let sulfur = world.intern_state(BlockState {
                        name: "minecraft:potent_sulfur".into(),
                        properties: BTreeMap::from([("potent_sulfur_state".into(), "wet".into())]),
                    });
                    world.set_block_id(9, 8, 8, sulfur).unwrap();
                }
            }
            "wet_tip_neighbor_sulfur"
            | "wet_tip_neighbor_dripstone"
            | "wet_tip_neighbor_sulfur_merge" => {
                let spike = world.intern_state(BlockState {
                    name: if case.contains("_sulfur") {
                        "minecraft:sulfur_spike"
                    } else {
                        "minecraft:pointed_dripstone"
                    }
                    .into(),
                    properties: BTreeMap::from([
                        (
                            "thickness".into(),
                            if case.ends_with("_merge") {
                                "tip_merge"
                            } else {
                                "tip"
                            }
                            .into(),
                        ),
                        ("vertical_direction".into(), "up".into()),
                        ("waterlogged".into(), "true".into()),
                    ]),
                });
                world.set_block_id(8, 8, 7, spike).unwrap();
                world.set_block_id(9, 8, 8, air).unwrap();
            }
            "potent_sulfur_neighbor_guard" => {
                let sulfur = world.intern_state(BlockState {
                    name: "minecraft:potent_sulfur".into(),
                    properties: BTreeMap::from([("potent_sulfur_state".into(), "wet".into())]),
                });
                world.set_block_id(9, 8, 8, air).unwrap();
                world.set_block_id(10, 8, 8, sulfur).unwrap();
            }
            "marked_speleothem_sulfur"
            | "marked_speleothem_dripstone"
            | "marked_speleothem_sulfur_stack"
            | "marked_speleothem_sulfur_down"
            | "marked_speleothem_sulfur_falling" => {
                let down = case.ends_with("_down") || case.ends_with("_falling");
                let spike = world.intern_state(BlockState {
                    name: if case.contains("_sulfur") {
                        "minecraft:sulfur_spike"
                    } else {
                        "minecraft:pointed_dripstone"
                    }
                    .into(),
                    properties: BTreeMap::from([
                        (
                            "thickness".into(),
                            if down { "frustum" } else { "tip" }.into(),
                        ),
                        (
                            "vertical_direction".into(),
                            if down { "down" } else { "up" }.into(),
                        ),
                        ("waterlogged".into(), (!down).to_string()),
                    ]),
                });
                world.set_block_id(8, 8, 8, spike).unwrap();
                if down {
                    world.set_block_id(8, 7, 8, air).unwrap();
                    if case.ends_with("_falling") {
                        world.set_block_id(8, 9, 8, air).unwrap();
                    }
                } else {
                    world
                        .set_block_id(8, 9, 8, if case.ends_with("_stack") { spike } else { air })
                        .unwrap();
                }
            }
            case if case.starts_with("speleothem_water_") => {
                let parts: Vec<_> = case.split('_').collect();
                let [_, _, wet, material, direction, thickness] = parts.as_slice() else {
                    panic!("invalid speleothem water case")
                };
                let block = world.intern_state(BlockState {
                    name: if *material == "sulfur" {
                        "minecraft:sulfur_spike"
                    } else {
                        "minecraft:pointed_dripstone"
                    }
                    .into(),
                    properties: BTreeMap::from([
                        ("vertical_direction".into(), (*direction).into()),
                        (
                            "thickness".into(),
                            if *thickness == "merge" {
                                "tip_merge"
                            } else {
                                *thickness
                            }
                            .into(),
                        ),
                        ("waterlogged".into(), (*wet == "wet").to_string()),
                    ]),
                });
                if *wet == "wet" {
                    world.set_block_id(8, 8, 8, block).unwrap();
                    world.set_block_id(9, 8, 8, air).unwrap();
                } else {
                    world.set_block_id(9, 8, 8, block).unwrap();
                    world.set_block_id(9, 8, 7, water).unwrap();
                }
            }
            case if case.starts_with("speleothem_shape_") => {
                let wet = case.contains("_wet_");
                let block = world.intern_state(BlockState {
                    name: if case.ends_with("_sulfur") {
                        "minecraft:sulfur_spike"
                    } else {
                        "minecraft:pointed_dripstone"
                    }
                    .into(),
                    properties: BTreeMap::from([
                        ("vertical_direction".into(), "down".into()),
                        ("thickness".into(), "base".into()),
                        ("waterlogged".into(), wet.to_string()),
                    ]),
                });
                world.set_block_id(9, 8, 8, air).unwrap();
                world.set_block_id(9, 9, 8, block).unwrap();
            }
            "barrier_sulfur"
            | "barrier_cinnabar"
            | "barrier_potent_sulfur_wet"
            | "barrier_oak_planks"
            | "barrier_deepslate_bricks"
            | "barrier_light_blue_concrete"
            | "barrier_white_wool"
            | "barrier_blue_ice" => {
                let name = case.strip_prefix("barrier_").unwrap();
                let barrier = world.intern_state(BlockState {
                    name: if name == "potent_sulfur_wet" {
                        "minecraft:potent_sulfur".into()
                    } else {
                        format!("minecraft:{name}")
                    },
                    properties: if name == "potent_sulfur_wet" {
                        BTreeMap::from([("potent_sulfur_state".into(), "wet".into())])
                    } else {
                        BTreeMap::new()
                    },
                });
                for [x, y, z] in [[8, 7, 8], [8, 8, 7], [8, 8, 9], [7, 8, 8]] {
                    world.set_block_id(x, y, z, barrier).unwrap();
                }
                world.set_block_id(9, 8, 8, air).unwrap();
            }
            "mixed" => {
                world.set_block_id(8, 7, 8, air).unwrap();
                for [x, y, z] in [[8, 8, 7], [8, 8, 9], [7, 8, 8]] {
                    world.set_block_id(x, y, z, water).unwrap();
                }
                world.set_block_id(9, 8, 8, air).unwrap();
            }
            "edge" | "edge_deferred" => {
                world.set_block_id(16, 8, 8, air).unwrap();
                if case == "edge_deferred" {
                    world.set_block_id(18, 8, 8, sand).unwrap();
                    let chest = world.intern_state(BlockState {
                        name: "minecraft:chest".into(),
                        properties: BTreeMap::from([
                            ("facing".into(), "north".into()),
                            ("type".into(), "single".into()),
                            ("waterlogged".into(), "false".into()),
                        ]),
                    });
                    world.set_block_id(20, 8, 8, chest).unwrap();
                }
            }
            "convert_on" | "convert_off" | "convert_bubble" => {
                world.set_block_id(9, 8, 8, air).unwrap();
                world.set_block_id(9, 8, 7, water).unwrap();
                if case == "convert_bubble" {
                    world.set_block_id(9, 7, 8, dirt).unwrap();
                }
            }
            "slab_bottom" | "slab_top" | "slab_bottom_off" | "slab_oak" => {
                let slab = world.intern_state(BlockState {
                    name: if case == "slab_oak" {
                        "minecraft:oak_slab"
                    } else {
                        "minecraft:stone_slab"
                    }
                    .into(),
                    properties: BTreeMap::from([
                        (
                            "type".into(),
                            if case == "slab_top" { "top" } else { "bottom" }.into(),
                        ),
                        ("waterlogged".into(), "false".into()),
                    ]),
                });
                world.set_block_id(9, 8, 8, slab).unwrap();
                world.set_block_id(9, 8, 7, water).unwrap();
            }
            "fence_on" | "fence_off" | "fence_on_neighbor" => {
                let fence = world.intern_state(BlockState {
                    name: "minecraft:oak_fence".into(),
                    properties: ["north", "east", "south", "west", "waterlogged"]
                        .into_iter()
                        .map(|key| (key.into(), "false".into()))
                        .collect(),
                });
                world.set_block_id(9, 8, 8, fence).unwrap();
                if case == "fence_on_neighbor" {
                    world.set_block_id(10, 8, 8, fence).unwrap();
                }
                world.set_block_id(9, 8, 7, water).unwrap();
            }
            "wall_on" | "wall_off" | "wall_on_neighbor" => {
                let wall = world.intern_state(BlockState {
                    name: "minecraft:stone_brick_wall".into(),
                    properties: ["north", "east", "south", "west"]
                        .into_iter()
                        .map(|key| (key.into(), "none".into()))
                        .chain([
                            ("up".into(), "true".into()),
                            ("waterlogged".into(), "false".into()),
                        ])
                        .collect(),
                });
                world.set_block_id(9, 8, 8, wall).unwrap();
                if case == "wall_on_neighbor" {
                    world.set_block_id(10, 8, 8, wall).unwrap();
                }
                world.set_block_id(9, 8, 7, water).unwrap();
            }
            "ladder_on" | "ladder_off" => {
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "north".into()),
                        ("waterlogged".into(), "false".into()),
                    ]),
                });
                world.set_block_id(9, 8, 8, ladder).unwrap();
                world.set_block_id(9, 8, 7, water).unwrap();
            }
            "ladder_down_source" | "ladder_down_source_off" => {
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "north".into()),
                        ("waterlogged".into(), "false".into()),
                    ]),
                });
                world.set_block_id(8, 7, 8, ladder).unwrap();
                world.set_block_id(7, 7, 8, water).unwrap();
                world.set_block_id(9, 7, 8, water).unwrap();
            }
            case if case.starts_with("down_container_") => {
                let top = case.contains("_top_");
                let state = if case.contains("slab_") {
                    BlockState {
                        name: "minecraft:stone_slab".into(),
                        properties: BTreeMap::from([
                            ("type".into(), if top { "top" } else { "bottom" }.into()),
                            ("waterlogged".into(), "false".into()),
                        ]),
                    }
                } else if case.contains("stair_") {
                    BlockState {
                        name: "minecraft:oak_stairs".into(),
                        properties: BTreeMap::from([
                            ("facing".into(), "north".into()),
                            ("half".into(), if top { "top" } else { "bottom" }.into()),
                            ("shape".into(), "straight".into()),
                            ("waterlogged".into(), "false".into()),
                        ]),
                    }
                } else {
                    BlockState {
                        name: "minecraft:oak_fence".into(),
                        properties: ["north", "east", "south", "west", "waterlogged"]
                            .into_iter()
                            .map(|key| (key.into(), "false".into()))
                            .collect(),
                    }
                };
                let id = world.intern_state(state);
                world.set_block_id(8, 7, 8, id).unwrap();
                world.set_block_id(7, 7, 8, water).unwrap();
                world.set_block_id(9, 7, 8, water).unwrap();
            }
            "ladder_break_unsupported"
            | "ladder_break_failed_loot"
            | "ladder_break_neighbor_failure_on"
            | "ladder_break_dry_on"
            | "ladder_break_dry_off"
            | "ladder_break_wet_on"
            | "ladder_break_wet_off" => {
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "east".into()),
                        ("waterlogged".into(), case.contains("_wet_").to_string()),
                    ]),
                });
                world.set_block_id(9, 8, 8, air).unwrap();
                world.set_block_id(10, 8, 8, ladder).unwrap();
                if case == "ladder_break_neighbor_failure_on" {
                    let lava = world.intern_state(BlockState {
                        name: "minecraft:lava".into(),
                        properties: BTreeMap::from([("level".into(), "0".into())]),
                    });
                    world.set_block_id(11, 8, 8, lava).unwrap();
                }
            }
            "marked_ladder_dry"
            | "marked_ladder_wet"
            | "marked_ladder_side"
            | "marked_ladder_down"
            | "marked_ladder_back"
            | "marked_ladder_dry_back" => {
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "north".into()),
                        (
                            "waterlogged".into(),
                            (!matches!(case, "marked_ladder_dry" | "marked_ladder_dry_back"))
                                .to_string(),
                        ),
                    ]),
                });
                world.set_block_id(8, 8, 8, ladder).unwrap();
                if case == "marked_ladder_side" {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_ladder_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
                if matches!(case, "marked_ladder_back" | "marked_ladder_dry_back") {
                    world.set_block_id(8, 8, 9, air).unwrap();
                }
            }
            case if case.starts_with("marked_ladder_variant_") => {
                let parts: Vec<_> = case["marked_ladder_variant_".len()..].split('_').collect();
                assert_eq!(parts.len(), 3);
                let direction = match parts[0] {
                    "north" => glam::IVec3::NEG_Z,
                    "south" => glam::IVec3::Z,
                    "west" => glam::IVec3::NEG_X,
                    "east" => glam::IVec3::X,
                    _ => unreachable!(),
                };
                let ladder = world.intern_state(BlockState {
                    name: "minecraft:ladder".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), parts[0].into()),
                        ("waterlogged".into(), parts[1].into()),
                    ]),
                });
                world.set_block_id(8, 8, 8, ladder).unwrap();
                let offset = match parts[2] {
                    "sealed" => None,
                    "front" => Some(direction),
                    "back" => Some(-direction),
                    "down" => Some(glam::IVec3::NEG_Y),
                    _ => unreachable!(),
                };
                if let Some(p) = offset.map(|offset| glam::IVec3::new(8, 8, 8) + offset) {
                    world.set_block_id(p.x, p.y, p.z, air).unwrap();
                }
            }
            "stair_bottom" | "stair_top" | "stair_bottom_off" => {
                let stair = world.intern_state(BlockState {
                    name: "minecraft:oak_stairs".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "north".into()),
                        (
                            "half".into(),
                            if case == "stair_top" { "top" } else { "bottom" }.into(),
                        ),
                        ("shape".into(), "straight".into()),
                        ("waterlogged".into(), "false".into()),
                    ]),
                });
                world.set_block_id(9, 8, 8, stair).unwrap();
                world.set_block_id(9, 8, 7, water).unwrap();
            }
            "marked_stair_dry" | "marked_stair_wet" | "marked_stair_side" | "marked_stair_down" => {
                let stair = world.intern_state(BlockState {
                    name: "minecraft:oak_stairs".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), "north".into()),
                        (
                            "half".into(),
                            if case == "marked_stair_down" {
                                "top"
                            } else {
                                "bottom"
                            }
                            .into(),
                        ),
                        ("shape".into(), "straight".into()),
                        (
                            "waterlogged".into(),
                            (case != "marked_stair_dry").to_string(),
                        ),
                    ]),
                });
                world.set_block_id(8, 8, 8, stair).unwrap();
                if case == "marked_stair_side" {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_stair_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
            }
            case if case.starts_with("marked_stair_corner_") => {
                let parts: Vec<_> = case["marked_stair_corner_".len()..].split('_').collect();
                assert_eq!(parts.len(), 5);
                let make_stair = |facing: &str, wet: bool| BlockState {
                    name: "minecraft:oak_stairs".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), facing.into()),
                        ("half".into(), parts[2].into()),
                        ("shape".into(), "straight".into()),
                        ("waterlogged".into(), wet.to_string()),
                    ]),
                };
                let center = world.intern_state(make_stair(parts[0], parts[3] == "true"));
                let neighbor = world.intern_state(make_stair(parts[1], false));
                world.set_block_id(8, 8, 8, center).unwrap();
                let (dx, dz) = match parts[0] {
                    "north" => (0, -1),
                    "south" => (0, 1),
                    "west" => (-1, 0),
                    "east" => (1, 0),
                    _ => panic!("invalid facing"),
                };
                let sign = if parts[4] == "front" { 1 } else { -1 };
                world
                    .set_block_id(8 + sign * dx, 8, 8 + sign * dz, neighbor)
                    .unwrap();
            }
            case if case.starts_with("marked_stair_variant_") => {
                let parts: Vec<_> = case["marked_stair_variant_".len()..].split('_').collect();
                assert_eq!(parts.len(), 3);
                let stair = world.intern_state(BlockState {
                    name: "minecraft:oak_stairs".into(),
                    properties: BTreeMap::from([
                        ("facing".into(), parts[0].into()),
                        ("half".into(), parts[1].into()),
                        ("shape".into(), "straight".into()),
                        ("waterlogged".into(), parts[2].into()),
                    ]),
                });
                world.set_block_id(8, 8, 8, stair).unwrap();
            }
            "marked_slab_dry" | "marked_slab_wet" | "marked_slab_side" | "marked_slab_down" => {
                let slab = world.intern_state(BlockState {
                    name: "minecraft:stone_slab".into(),
                    properties: BTreeMap::from([
                        (
                            "type".into(),
                            if case == "marked_slab_down" {
                                "top"
                            } else {
                                "bottom"
                            }
                            .into(),
                        ),
                        (
                            "waterlogged".into(),
                            if case == "marked_slab_dry" {
                                "false"
                            } else {
                                "true"
                            }
                            .into(),
                        ),
                    ]),
                });
                world.set_block_id(8, 8, 8, slab).unwrap();
                if case == "marked_slab_side" {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_slab_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
            }
            "marked_fence_wet"
            | "marked_fence_side"
            | "marked_fence_down"
            | "marked_fence_disconnect"
            | "marked_fence_disconnect_sand"
            | "marked_fence_disconnect_water"
            | "marked_fence_disconnect_neighbor" => {
                let fence = world.intern_state(BlockState {
                    name: "minecraft:oak_fence".into(),
                    properties: ["north", "east", "south", "west", "waterlogged"]
                        .into_iter()
                        .map(|key| {
                            (
                                key.into(),
                                (key == "waterlogged"
                                    || (key == "east"
                                        && case.starts_with("marked_fence_disconnect")))
                                .to_string(),
                            )
                        })
                        .collect(),
                });
                world.set_block_id(8, 8, 8, fence).unwrap();
                if case == "marked_fence_side" || case.starts_with("marked_fence_disconnect") {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_fence_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
                if case == "marked_fence_disconnect_sand" {
                    world.set_block_id(8, 8, 7, sand).unwrap();
                }
                if case == "marked_fence_disconnect_water" {
                    world.set_block_id(8, 8, 7, water).unwrap();
                }
                if case == "marked_fence_disconnect_neighbor" {
                    let neighbor = world.intern_state(BlockState {
                        name: "minecraft:oak_fence".into(),
                        properties: ["north", "east", "south", "west", "waterlogged"]
                            .into_iter()
                            .map(|key| (key.into(), (key == "waterlogged").to_string()))
                            .collect(),
                    });
                    world.set_block_id(8, 8, 7, neighbor).unwrap();
                }
            }
            case if case.starts_with("marked_wall_") => {
                let wall = world.intern_state(BlockState {
                    name: "minecraft:stone_brick_wall".into(),
                    properties: ["north", "east", "south", "west"]
                        .into_iter()
                        .map(|key| {
                            (
                                key.into(),
                                if key == "east" && case == "marked_wall_disconnect" {
                                    "low"
                                } else {
                                    "none"
                                }
                                .into(),
                            )
                        })
                        .chain([
                            ("up".into(), "true".into()),
                            (
                                "waterlogged".into(),
                                (case != "marked_wall_dry").to_string(),
                            ),
                        ])
                        .collect(),
                });
                world.set_block_id(8, 8, 8, wall).unwrap();
                if matches!(case, "marked_wall_side" | "marked_wall_disconnect") {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_wall_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
                if case == "marked_wall_stack" {
                    let top = world.intern_state(BlockState {
                        name: "minecraft:stone_brick_wall".into(),
                        properties: ["north", "east", "south", "west"]
                            .into_iter()
                            .map(|key| (key.into(), "none".into()))
                            .chain([
                                ("up".into(), "true".into()),
                                ("waterlogged".into(), "false".into()),
                            ])
                            .collect(),
                    });
                    world.set_block_id(8, 9, 8, top).unwrap();
                }
            }
            "marked_lichen_wet"
            | "marked_lichen_side"
            | "marked_lichen_down"
            | "marked_lichen_sides"
            | "marked_lichen_mixed"
            | "marked_lichen_lose_east"
            | "marked_lichen_lose_last"
            | "marked_lichen_destroy_on"
            | "marked_lichen_destroy_off" => {
                let lichen = world.intern_state(BlockState {
                    name: "minecraft:glow_lichen".into(),
                    properties: [
                        "down",
                        "up",
                        "north",
                        "south",
                        "west",
                        "east",
                        "waterlogged",
                    ]
                    .into_iter()
                    .map(|key| {
                        (
                            key.into(),
                            ((key == "west"
                                && !matches!(
                                    case,
                                    "marked_lichen_lose_last"
                                        | "marked_lichen_destroy_on"
                                        | "marked_lichen_destroy_off"
                                ))
                                || key == "waterlogged"
                                || (key == "east"
                                    && matches!(
                                        case,
                                        "marked_lichen_lose_east"
                                            | "marked_lichen_lose_last"
                                            | "marked_lichen_destroy_on"
                                            | "marked_lichen_destroy_off"
                                    )))
                            .to_string(),
                        )
                    })
                    .collect(),
                });
                world.set_block_id(8, 8, 8, lichen).unwrap();
                if matches!(
                    case,
                    "marked_lichen_side"
                        | "marked_lichen_sides"
                        | "marked_lichen_mixed"
                        | "marked_lichen_lose_east"
                        | "marked_lichen_lose_last"
                        | "marked_lichen_destroy_on"
                        | "marked_lichen_destroy_off"
                ) {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if matches!(case, "marked_lichen_down" | "marked_lichen_mixed") {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
                if matches!(case, "marked_lichen_sides" | "marked_lichen_mixed") {
                    world.set_block_id(8, 8, 7, air).unwrap();
                    world.set_block_id(8, 8, 9, air).unwrap();
                }
            }
            case if case.starts_with("marked_leaf_") => {
                let leaf = world.intern_state(BlockState {
                    name: format!(
                        "minecraft:{}",
                        case.strip_prefix("marked_leaf_type_")
                            .unwrap_or("oak_leaves")
                    ),
                    properties: BTreeMap::from([
                        ("distance".into(), "7".into()),
                        ("persistent".into(), "false".into()),
                        (
                            "waterlogged".into(),
                            (case != "marked_leaf_dry").to_string(),
                        ),
                    ]),
                });
                world.set_block_id(8, 8, 8, leaf).unwrap();
                if case == "marked_leaf_side" {
                    world.set_block_id(9, 8, 8, air).unwrap();
                }
                if case == "marked_leaf_down" {
                    world.set_block_id(8, 7, 8, air).unwrap();
                }
            }
            "flow_drain" | "flow_drain_sand" => {
                let flowing = world.intern_state(BlockState {
                    name: "minecraft:water".into(),
                    properties: BTreeMap::from([("level".into(), "1".into())]),
                });
                world.set_block_id(8, 8, 8, flowing).unwrap();
                if case == "flow_drain_sand" {
                    world.set_block_id(9, 8, 8, sand).unwrap();
                }
            }
            "flow_weaken" | "flow_falling" | "flow_down" | "flow_sides" | "origin_source_on"
            | "origin_source_off" => {
                let flowing = world.intern_state(BlockState {
                    name: "minecraft:water".into(),
                    properties: BTreeMap::from([("level".into(), "4".into())]),
                });
                world.set_block_id(8, 8, 8, flowing).unwrap();
                if case == "flow_falling" {
                    world.set_block_id(8, 9, 8, water).unwrap();
                } else {
                    world.set_block_id(7, 8, 8, water).unwrap();
                    if case == "flow_down" {
                        world.set_block_id(8, 7, 8, air).unwrap();
                    }
                    if case == "flow_sides" {
                        for [x, y, z] in [[8, 8, 7], [8, 8, 9], [9, 8, 8]] {
                            world.set_block_id(x, y, z, air).unwrap();
                        }
                    }
                    if case.starts_with("origin_source_") {
                        world.set_block_id(8, 8, 7, water).unwrap();
                    }
                }
            }
            _ => panic!("unknown water fixture"),
        }
        stage.source = Arc::clone(&stage.world);
        let source = Arc::clone(&stage.world);
        let mut marks = PostProcessing::new(0, 16).unwrap();
        marks.mark(origin_x, 8, 8);
        stage.region.tasks =
            BTreeMap::from([(chunk, PostprocessingTask::new(Arc::new(marks), chunk))]);
        let mut chunks = BTreeMap::from([(
            chunk,
            ConvertedChunkTicks {
                blocks: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
                fluids: ChunkTicks::from_saved(chunk, vec![]).unwrap(),
            },
        )]);
        if case.starts_with("edge") {
            let mut empty = PostProcessing::new(0, 16).unwrap();
            if case == "edge_deferred" {
                empty.mark(18, 8, 8);
            }
            stage.region.tasks.insert(
                east_chunk,
                PostprocessingTask::new(Arc::new(empty), east_chunk),
            );
            stage
                .block_entities
                .insert(east_chunk, ConvertedBlockEntities::default());
            if case == "edge_deferred" {
                use native_persistence::nbt::{Tag, TagType};
                let mut pending = PendingPositions::default();
                pending.insert([20, 8, 8]);
                let dummy = Tag::Compound(vec![
                    ("id".into(), Tag::String("DUMMY".into())),
                    ("x".into(), Tag::Int(20)),
                    ("y".into(), Tag::Int(8)),
                    ("z".into(), Tag::Int(8)),
                ]);
                let entities = ConvertedBlockEntities::from_proto(
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![dummy],
                    },
                    None,
                    Some(&pending),
                )
                .unwrap();
                stage.block_entities.insert(east_chunk, entities);
            }
            chunks.insert(
                east_chunk,
                ConvertedChunkTicks {
                    blocks: ChunkTicks::from_saved(east_chunk, vec![]).unwrap(),
                    fluids: ChunkTicks::from_saved(east_chunk, vec![]).unwrap(),
                },
            );
        }
        stage.region.ticks = RegionTicks::new(chunks, 100, 2).unwrap();
        let mut registry: BTreeSet<String> = [
            "air",
            "water",
            "lava",
            "blue_ice",
            "soul_soil",
            "cobblestone",
            "obsidian",
            "basalt",
            "stone",
            "sulfur",
            "cinnabar",
            "potent_sulfur",
            "magma_block",
            "bubble_column",
            "sand",
            "dirt",
            "chest",
            "stone_slab",
            "oak_slab",
            "oak_stairs",
            "oak_leaves",
            "oak_fence",
            "stone_brick_wall",
            "ladder",
            "glow_lichen",
            "seagrass",
            "tall_seagrass",
            "kelp",
            "kelp_plant",
            "sulfur_spike",
            "pointed_dripstone",
            "grass_block",
            "podzol",
            "mycelium",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        if let Some(name) = case.strip_prefix("marked_leaf_type_") {
            registry.insert(format!("minecraft:{name}"));
        }
        stage.heightmap_tags = Some(Arc::new(HeightmapTags::load(&mut Tags, &registry).unwrap()));
        if (case.starts_with("seagrass_")
            || case.starts_with("marked_seagrass_")
            || case.starts_with("tall_live_"))
            && case != "marked_seagrass_missing_tag"
            && !case.ends_with("_missing_support_tags")
        {
            struct SeagrassTags(bool);
            impl ResourceProvider for SeagrassTags {
                fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                    Ok(None)
                }
                fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                    if path == "data/minecraft/tags/block/cannot_support_seagrass.json" {
                        return Ok(Some(if self.0 {
                            br#"{"values":["minecraft:stone"]}"#.to_vec()
                        } else {
                            br#"{"values":[]}"#.to_vec()
                        }));
                    }
                    Ok(None)
                }
            }
            let tag =
                native_resources::packs::ResourceId::parse("minecraft:cannot_support_seagrass")
                    .unwrap();
            stage.set_aquatic_tags(Some(Arc::new(
                native_resources::ore_feature::OreBlockTags::load(
                    &mut SeagrassTags(case.contains("_tagged")),
                    &registry,
                    &BTreeSet::from([tag]),
                )
                .unwrap(),
            )));
        }
        if case.starts_with("kelp_live_") && !case.ends_with("_missing_tag") {
            struct KelpTags(bool);
            impl ResourceProvider for KelpTags {
                fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                    Ok(None)
                }
                fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                    if path == "data/minecraft/tags/block/cannot_support_kelp.json" {
                        return Ok(Some(if self.0 {
                            br#"{"values":["minecraft:stone"]}"#.to_vec()
                        } else {
                            br#"{"values":[]}"#.to_vec()
                        }));
                    }
                    Ok(None)
                }
            }
            let tag = native_resources::packs::ResourceId::parse("minecraft:cannot_support_kelp")
                .unwrap();
            stage.set_aquatic_tags(Some(Arc::new(
                native_resources::ore_feature::OreBlockTags::load(
                    &mut KelpTags(case.ends_with("_tagged")),
                    &registry,
                    &BTreeSet::from([tag]),
                )
                .unwrap(),
            )));
        }
        let leaf_tag =
            native_resources::packs::ResourceId::parse("minecraft:prevents_nearby_leaf_decay")
                .unwrap();
        stage.set_leaf_tags(Some(Arc::new(
            native_resources::ore_feature::OreBlockTags::load(
                &mut Tags,
                &registry,
                &BTreeSet::from([leaf_tag]),
            )
            .unwrap(),
        )));
        let fence_tags = [
            "minecraft:fences",
            "minecraft:wooden_fences",
            "minecraft:shulker_boxes",
        ]
        .into_iter()
        .map(|id| native_resources::packs::ResourceId::parse(id).unwrap())
        .collect();
        stage.set_fence_tags(Some(Arc::new(
            native_resources::ore_feature::OreBlockTags::load(&mut Tags, &registry, &fence_tags)
                .unwrap(),
        )));
        if case != "marked_wall_missing_wall_tags" {
            let wall_tags = [
                "minecraft:walls",
                "minecraft:wall_post_override",
                "minecraft:shulker_boxes",
            ]
            .into_iter()
            .map(|id| native_resources::packs::ResourceId::parse(id).unwrap())
            .collect();
            stage.set_wall_tags(Some(Arc::new(
                native_resources::ore_feature::OreBlockTags::load(&mut Tags, &registry, &wall_tags)
                    .unwrap(),
            )));
        }
        if case.starts_with("marked_speleothem_")
            || case.starts_with("speleothem_water_")
            || case.starts_with("speleothem_shape_")
        {
            let tag = native_resources::packs::ResourceId::parse("minecraft:speleothems").unwrap();
            stage.set_speleothem_tags(Some(Arc::new(
                native_resources::ore_feature::OreBlockTags::load(
                    &mut Tags,
                    &registry,
                    &BTreeSet::from([tag]),
                )
                .unwrap(),
            )));
        }
        let mut initial_maps = fixture_maps(if case.starts_with("section_") { 9 } else { 16 });
        if matches!(case, "section_water_drain" | "section_lava_drain") {
            let mut heights = [[0; 256]; 4];
            for kind in [0, 2, 3] {
                heights[kind][8 + 8 * 16] = 9;
            }
            initial_maps.replace_first_available(&heights).unwrap();
        }
        stage.heightmaps.insert(chunk, initial_maps);
        if case.starts_with("edge") {
            stage.heightmaps.insert(
                east_chunk,
                fixture_maps(if case.starts_with("edge_section_") { 0 } else { 16 }),
            );
        }
        stage.set_bubble_tags(Some(Arc::new(
            native_resources::fluid_tags::BubbleColumnTags::new(
                if case.starts_with("bubble_magma") {
                    BTreeSet::from(["minecraft:magma_block".into()])
                } else if case == "convert_bubble" {
                    BTreeSet::from(["minecraft:dirt".into()])
                } else {
                    BTreeSet::new()
                },
                if case == "bubble_magma_both" {
                    BTreeSet::from(["minecraft:magma_block".into()])
                } else {
                    BTreeSet::new()
                },
            ),
        )));
        stage.set_fluid_tags(
            Some(Arc::new(BTreeSet::from([
                "minecraft:air".into(),
                "minecraft:water".into(),
            ]))),
            Some(Arc::new(BTreeSet::from([
                "minecraft:lava".into(),
                "minecraft:flowing_lava".into(),
            ]))),
        );
        if matches!(
            case,
            "lava_touch_basalt_source_tag" | "lava_touch_basalt_flowing_tag"
        ) {
            let lava_id = if case.ends_with("source_tag") {
                "minecraft:lava"
            } else {
                "minecraft:flowing_lava"
            };
            stage.set_fluid_tags(
                Some(Arc::new(BTreeSet::from([
                    "minecraft:air".into(),
                    "minecraft:water".into(),
                ]))),
                Some(Arc::new(BTreeSet::from([lava_id.into()]))),
            );
        }
        if case.starts_with("lava_down_")
            || case.starts_with("lava_sides_")
            || case.starts_with("lava_rise_")
            || case.starts_with("lava_convert_")
            || case.starts_with("lava_water_down_")
            || case.starts_with("lava_touch_")
            || case.starts_with("lava_wet_")
            || case.starts_with("lava_dry_")
            || case.starts_with("lava_drain_liquid_")
            || case.starts_with("water_touch_lava_")
            || case == "section_lava_drain"
            || case == "edge_section_lava"
        {
            let mut water =
                BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
            if case == "lava_down_tagged" {
                water.insert("minecraft:lava".into());
            }
            if case == "lava_down_empty_tagged" {
                water.insert("minecraft:empty".into());
            }
            stage.set_water_fluid_tags(Some(Arc::new(water)));
            if case != "lava_down_unknown"
                && !case.ends_with("_drain")
                && !case.ends_with("_unconfigured")
            {
                stage
                    .set_lava_rules(GeneratedLavaRules {
                        fast_lava: case.ends_with("_fast"),
                        source_conversion: matches!(
                            case,
                            "lava_convert_on" | "lava_convert_on_water"
                        ),
                    })
                    .unwrap();
            }
        }
        if (case.starts_with("lava_rise_") && case != "lava_rise_no_random")
            || case.starts_with("lava_convert_")
        {
            stage
                .set_block_drops(
                    super::super::postprocessing_drops::GeneratedBlockDrops::new(
                        Arc::new(native_resources::loot::BlockLootTables::load(&mut Tags).unwrap()),
                        42,
                        native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                        native_core::random::LegacyRandom::new(42),
                        native_core::random::XoroshiroRandom::new(77),
                        true,
                    ),
                )
                .unwrap();
        }
        if (case.starts_with("snow_water_") || case.starts_with("snow_fence_"))
            && !case.ends_with("_missing")
        {
            stage.set_snow_tags(Some(snowy_test_tags(case.ends_with("_true"))));
        }
        if case.starts_with("down_container_")
            || case.starts_with("wet_tip_neighbor_")
            || case.starts_with("marked_speleothem_")
            || case.starts_with("speleothem_water_")
            || case.starts_with("speleothem_shape_")
            || matches!(
                case,
                "dry_lichen_on"
                    | "dry_lichen_off"
                    | "dry_lichen_down"
                    | "dry_lichen_support"
                    | "convert_on"
                    | "convert_off"
                    | "convert_bubble"
                    | "origin_source_on"
                    | "origin_source_off"
                    | "slab_bottom"
                    | "slab_top"
                    | "slab_bottom_off"
                    | "slab_oak"
                    | "stair_bottom"
                    | "stair_top"
                    | "stair_bottom_off"
                    | "fence_on"
                    | "fence_off"
                    | "fence_on_neighbor"
                    | "wall_on"
                    | "wall_off"
                    | "wall_on_neighbor"
                    | "ladder_on"
                    | "ladder_off"
                    | "ladder_down_source"
                    | "ladder_down_source_off"
            )
        {
            stage
                .set_water_source_conversion(
                    !case.ends_with("_false")
                        && !matches!(
                            case,
                            "dry_lichen_off"
                                | "convert_off"
                                | "origin_source_off"
                                | "slab_bottom_off"
                                | "stair_bottom_off"
                                | "fence_off"
                                | "wall_off"
                                | "ladder_off"
                                | "ladder_down_source_off"
                        ),
                )
                .unwrap();
        }
        if case.starts_with("tall_live_") && !case.ends_with("_missing_fluid_tags") {
            let mut water = BTreeSet::from(["minecraft:flowing_water".into()]);
            if !case.ends_with("_untagged") {
                water.insert("minecraft:water".into());
            }
            stage.set_water_fluid_tags(Some(Arc::new(water)));
        }
        stage.required = stage.region.tasks.keys().copied().collect();
        if matches!(case, "kelp_invalid" | "seagrass_invalid") {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            let expected = "unsupported block state";
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert_eq!(stage.world.block(8, 7, 8), source.block(8, 7, 8));
            assert_eq!(stage.world.block(9, 8, 8), source.block(9, 8, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if case == "bubble_magma_guard" {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert!(format!("{error:#}").contains("potent sulfur neighbor callbacks"));
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert_eq!(stage.world.block(9, 8, 8), source.block(9, 8, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if case == "potent_sulfur_neighbor_guard" {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert!(format!("{error:#}").contains("potent sulfur neighbor callbacks"));
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(9, 8, 8), source.block(9, 8, 8));
            assert_eq!(stage.world.block(10, 8, 8), source.block(10, 8, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if case == "marked_lichen_lose_last" {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert!(format!("{error:#}").contains("lichen destruction requires block drops"));
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(9, 8, 8).unwrap().name, "minecraft:air");
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            return vec!["rolled back".into()];
        }
        if (case.starts_with("ladder_break_") && case != "ladder_break_unsupported")
            || case.starts_with("marked_lichen_destroy_")
        {
            struct InvalidLoot;
            impl ResourceProvider for InvalidLoot {
                fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                    Ok(None)
                }
                fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                    Ok((path == "data/minecraft/loot_table/blocks/ladder.json").then(|| br#"{"type":"minecraft:block","pools":[{"rolls":1,"condition":{"type":"example:unknown"},"entries":[{"type":"minecraft:item","name":"minecraft:ladder"}]}]}"#.to_vec()))
                }
            }
            let loot = if case == "ladder_break_failed_loot" {
                native_resources::loot::BlockLootTables::load(&mut InvalidLoot).unwrap()
            } else {
                native_resources::loot::BlockLootTables::load(&mut Tags).unwrap()
            };
            stage
                .set_block_drops(
                    super::super::postprocessing_drops::GeneratedBlockDrops::new(
                        Arc::new(loot),
                        42,
                        native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                        native_core::random::LegacyRandom::new(42),
                        native_core::random::XoroshiroRandom::new(77),
                        case.ends_with("_on"),
                    ),
                )
                .unwrap();
        }
        if ((case.starts_with("seagrass_neighbor_") || case.starts_with("tall_live_"))
            && !case.ends_with("_missing_drop"))
            || case == "marked_seagrass_unsupported"
        {
            struct EmptySeagrassLoot;
            impl ResourceProvider for EmptySeagrassLoot {
                fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                    Ok(None)
                }
                fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                    Ok(matches!(
                        path,
                        "data/minecraft/loot_table/blocks/seagrass.json"
                            | "data/minecraft/loot_table/blocks/tall_seagrass.json"
                    )
                    .then(|| br#"{"type":"minecraft:block","pools":[]}"#.to_vec()))
                }
            }
            stage
                .set_block_drops(
                    super::super::postprocessing_drops::GeneratedBlockDrops::new(
                        Arc::new(
                            native_resources::loot::BlockLootTables::load(&mut EmptySeagrassLoot)
                                .unwrap(),
                        ),
                        42,
                        native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                        native_core::random::LegacyRandom::new(42),
                        native_core::random::XoroshiroRandom::new(77),
                        true,
                    ),
                )
                .unwrap();
        }
        if matches!(
            case,
            "tall_live_marked_lower_missing_support_tags"
                | "tall_live_marked_lower_missing_fluid_tags"
                | "tall_live_side_lower_tagged_missing_drop"
        ) {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let before_random = stage
                .block_drops
                .as_ref()
                .map(|drops| drops.level_random().state());
            let error = stage.try_poll(chunk, 1).unwrap_err();
            let message = if case.ends_with("_missing_support_tags") {
                "seagrass support tags unavailable"
            } else if case.ends_with("_missing_fluid_tags") {
                "water fluid tags unavailable"
            } else {
                "tall seagrass destruction requires block drops"
            };
            assert!(format!("{error:#}").contains(message), "{error:#}");
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(
                stage
                    .block_drops
                    .as_ref()
                    .map(|drops| drops.level_random().state()),
                before_random
            );
            for pos in [[8, 8, 8], [8, 7, 8], [9, 7, 8], [9, 8, 8], [8, 9, 8]] {
                assert_eq!(
                    stage.world.block(pos[0], pos[1], pos[2]),
                    source.block(pos[0], pos[1], pos[2])
                );
            }
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if case.starts_with("kelp_live_") && !case.ends_with("_no_random") {
            stage
                .set_block_drops(
                    super::super::postprocessing_drops::GeneratedBlockDrops::new(
                        Arc::new(native_resources::loot::BlockLootTables::load(&mut Tags).unwrap()),
                        42,
                        native_persistence::random_sequences::RandomSequences::read(None).unwrap(),
                        native_core::random::LegacyRandom::new(42),
                        native_core::random::XoroshiroRandom::new(77),
                        true,
                    ),
                )
                .unwrap();
        }
        if matches!(
            case,
            "kelp_live_over_body_no_random" | "kelp_live_under_body_missing_tag"
        ) {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let before_random = stage
                .block_drops
                .as_ref()
                .map(|drops| drops.level_random().state());
            let error = stage.try_poll(chunk, 1).unwrap_err();
            let message = if case.ends_with("_no_random") {
                "kelp conversion requires the shared level random stream"
            } else {
                "kelp support tags unavailable"
            };
            assert!(format!("{error:#}").contains(message), "{error:#}");
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(
                stage
                    .block_drops
                    .as_ref()
                    .map(|drops| drops.level_random().state()),
                before_random
            );
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert_eq!(stage.world.block(9, 8, 8), source.block(9, 8, 8));
            assert_eq!(stage.world.block(9, 7, 8), source.block(9, 7, 8));
            assert_eq!(stage.world.block(9, 9, 8), source.block(9, 9, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if case == "marked_wall_missing_wall_tags" {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert!(format!("{error:#}").contains("wall connection tags unavailable"));
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if matches!(
            case,
            "marked_seagrass_missing_tag" | "seagrass_neighbor_broken_missing_drop"
        ) {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            let message = if case == "marked_seagrass_missing_tag" {
                "seagrass support tags unavailable"
            } else {
                "seagrass destruction requires block drops"
            };
            assert!(format!("{error:#}").contains(message), "{error:#}");
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert_eq!(stage.world.block(8, 7, 8), source.block(8, 7, 8));
            assert_eq!(stage.world.block(9, 7, 8), source.block(9, 7, 8));
            assert!(stage.edits.is_empty());
            return vec!["rolled back".into()];
        }
        if matches!(
            case,
            "ladder_break_failed_loot" | "ladder_break_neighbor_failure_on"
        ) {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let mut before_random = stage.block_drops.as_ref().unwrap().level_random().clone();
            if case == "ladder_break_neighbor_failure_on" {
                let mut probe = stage.clone();
                assert!(probe.poll(chunk, 1).is_err());
                assert!(probe.block_entities.contains_key(&chunk));
                let attempted = probe.block_drops.as_ref().unwrap();
                assert_eq!(attempted.operations(), 1);
                assert_eq!(attempted.records(chunk).len(), 1);
                assert!(attempted.destroy_events().is_empty());
            }
            assert!(stage.try_poll(chunk, 1).is_err());
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(9, 8, 8).unwrap().name, "minecraft:air");
            assert_eq!(
                stage.world.block(10, 8, 8).unwrap().name,
                "minecraft:ladder"
            );
            let drops = stage.block_drops.as_ref().unwrap();
            assert_eq!(drops.operations(), 0);
            assert!(drops.destroy_events().is_empty());
            assert!(drops.records(chunk).is_empty());
            assert_eq!(
                drops.level_random().clone().next_int(),
                before_random.next_int()
            );
            return vec!["rolled back".into()];
        }
        if case == "lava_drain_liquid_lava_below_source_unconfigured" {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert!(stage.edits.is_empty());
            return vec![format!("{error:#}")];
        }
        if matches!(
            case,
            "lava_down_unknown"
                | "lava_down_tagged"
                | "lava_down_empty_tagged"
                | "lava_rise_no_random"
                | "water_touch_lava_unsupported"
        ) {
            let before_ticks = stage.region.ticks.activated_snapshot();
            let error = stage.try_poll(chunk, 1).unwrap_err();
            assert_eq!(stage.region.ticks.activated_snapshot(), before_ticks);
            assert_eq!(stage.world.block(8, 8, 8), source.block(8, 8, 8));
            assert_eq!(stage.world.block(8, 7, 8), source.block(8, 7, 8));
            assert!(stage.edits.is_empty());
            return vec![format!("{error:#}")];
        }
        if case == "ladder_break_unsupported" {
            let error = stage.poll(chunk, 1).unwrap_err();
            assert!(stage.finish().is_err());
            assert_eq!(source.block(9, 8, 8).unwrap().name, "minecraft:air");
            assert_eq!(source.block(10, 8, 8).unwrap().name, "minecraft:ladder");
            return vec![format!("{error:#}")];
        }
        if case.ends_with("_missing") {
            let error = stage.poll(chunk, 1).unwrap_err();
            assert!(stage.finish().is_err());
            assert_eq!(source.block(8, 7, 8).unwrap().name, "minecraft:air");
            assert_eq!(source.block(8, 6, 8).unwrap().properties["snowy"], "true");
            return vec![format!("{error:#}")];
        }
        if case == "edge_deferred" {
            assert!(stage.select_initial_targets(BTreeSet::new()).is_err());
            assert!(
                stage
                    .select_initial_targets(BTreeSet::from([chunk, ChunkPos { x: 9, z: 9 }]))
                    .is_err()
            );
            stage
                .select_initial_targets(BTreeSet::from([chunk]))
                .unwrap();
            assert!(stage.poll(east_chunk, 1).is_err());
            assert!(stage.request_converted_chunk(chunk).is_err());
            assert!(stage.clone().finish().is_err());
        }
        let heightmap_tags = stage.heightmap_tags.clone().unwrap();
        while !stage
            .poll(chunk, 1)
            .unwrap_or_else(|error| panic!("{case}: {error:#}"))
        {}
        if case == "edge" || case.starts_with("edge_section_") {
            while !stage.poll(east_chunk, 1).unwrap() {}
        }
        let result = stage.finish().unwrap();
        if case.starts_with("speleothem_water_") || case.starts_with("speleothem_shape_") {
            let player = crate::PlayerState {
                position: glam::Vec3::new(8.5, 10.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: crate::PlayerPose::Standing,
            };
            let mut session = crate::loaded::LoadedSession::new(
                (*result.world).clone(),
                glam::IVec3::ZERO,
                crate::loaded::BuildBounds {
                    min_y: 0,
                    max_y: 16,
                },
                player,
            )
            .unwrap();
            session
                .install_generated_ticks(&result.ticks.activated_snapshot())
                .unwrap();
            let expected: Vec<_> = result
                .ticks
                .chunk(chunk)
                .unwrap()
                .fluids
                .pack(100)
                .into_iter()
                .map(|tick| (tick.kind, tick.position, tick.delay, tick.priority))
                .collect();
            let actual: Vec<_> = session
                .draft_fluid_ticks(chunk)
                .unwrap()
                .into_iter()
                .map(|tick| (tick.fluid, tick.position, tick.delay, tick.priority))
                .collect();
            assert_eq!(actual, expected, "{case}: generated fluid queue handoff");
        }
        if case == "water_touch_lava_cascade" {
            let resumed = GeneratedPostprocessing::from_completed(
                &result,
                None,
                None,
                Arc::clone(&heightmap_tags),
            )
            .unwrap()
            .finish()
            .unwrap();
            assert_eq!(resumed.lava_fizz_events(), result.lava_fizz_events());
        }
        if case == "lava_down_slow" {
            let expected = Some(GeneratedLavaRules {
                fast_lava: false,
                source_conversion: false,
            });
            assert_eq!(result.lava_rules(), expected);
            let resumed = GeneratedPostprocessing::from_completed(
                &result,
                None,
                None,
                Arc::clone(&heightmap_tags),
            )
            .unwrap();
            assert_eq!(resumed.lava_rules, expected);
        }
        if case.starts_with("marked_lichen_destroy_") {
            let drops = result.block_drops().unwrap();
            assert_eq!(drops.operations(), 1);
            let [event] = drops.destroy_events() else {
                panic!("unexpected destroy events")
            };
            assert_eq!(event.position, [8, 8, 8]);
            assert_eq!(event.state, source.block(8, 8, 8).unwrap().clone());
            assert_eq!(
                event.world().block(8, 8, 8).unwrap().name,
                "minecraft:water"
            );
            assert_eq!(
                drops.records(chunk).len(),
                usize::from(case.ends_with("_on"))
            );
            assert_eq!(event.registered_chunks(), &[chunk]);
            assert_eq!(event.block_entities().get(&chunk), Some(&Vec::new()));
            assert_eq!(event.entities().get(&chunk), Some(&None));
            if case.ends_with("_on") {
                let item = crate::saved_item::read(&drops.records(chunk)[0])
                    .unwrap()
                    .unwrap();
                assert_eq!(item.stack.id(), "minecraft:glow_lichen");
                assert_eq!(item.stack.count(), 1);
                assert_eq!(item.stack.max_count(), Some(64));
            }
        }
        if case.starts_with("ladder_break_") && case != "ladder_break_unsupported" {
            let drops = result.block_drops().unwrap();
            assert_eq!(drops.operations(), 1);
            let [event] = drops.destroy_events() else {
                panic!("unexpected destroy events")
            };
            assert_eq!(event.position, [10, 8, 8]);
            assert_eq!(event.state, source.block(10, 8, 8).unwrap().clone());
            assert_eq!(event.registered_chunks(), &[chunk]);
            assert_eq!(event.block_entities().get(&chunk), Some(&Vec::new()));
            assert_eq!(event.entities().get(&chunk), Some(&None));
            assert_eq!(
                event
                    .generated_items()
                    .get(&chunk)
                    .map_or(0, |items| items.len()),
                usize::from(case.ends_with("_on"))
            );
            assert_eq!(
                event.world().block(10, 8, 8).unwrap().name,
                if case.contains("_wet_") {
                    "minecraft:water"
                } else {
                    "minecraft:air"
                }
            );
            let (mut fresh, _, _) = fixture(false);
            assert!(fresh.set_block_drops(drops.clone()).is_err());
            assert!(fresh.block_drops.is_none());
            assert_eq!(
                drops.records(chunk).len(),
                usize::from(case.ends_with("_on"))
            );
            let resumed = GeneratedPostprocessing::from_completed(
                &result,
                None,
                None,
                Arc::clone(&heightmap_tags),
            )
            .unwrap();
            assert_eq!(resumed.block_drops.as_ref().unwrap().operations(), 1);
            assert_eq!(
                resumed.block_drops.as_ref().unwrap().destroy_events(),
                drops.destroy_events()
            );
            assert!(result.ensure_drops_integrated_for_save().is_err());
            let original = BTreeMap::from([(chunk, Arc::new(Vec::new()))]);
            let merged = result.merge_complete_entity_records(&original).unwrap();
            assert_eq!(merged[&chunk].len(), usize::from(case.ends_with("_on")));
            assert!(original[&chunk].is_empty());
        }
        if case == "edge_deferred" {
            assert_eq!(
                result.deferred_chunks().collect::<Vec<_>>(),
                vec![east_chunk]
            );
            assert!(result.block_entity_data(east_chunk).is_err());
            let pending = result.deferred_postprocessing_data(east_chunk).unwrap();
            let decoded = native_persistence::postprocessing::decode(&pending, 0, 16).unwrap();
            assert_eq!(decoded.sections()[0].len(), 1);
            assert_eq!(
                decoded.unpack(0, decoded.sections()[0][0], east_chunk.x, east_chunk.z),
                Some([18, 8, 8])
            );
            assert!(result.deferred_postprocessing_data(chunk).is_err());
            let prior_ticks = result.ticks.activated_snapshot();
            let mut resumed =
                GeneratedPostprocessing::from_completed(&result, None, None, heightmap_tags)
                    .unwrap();
            assert!(resumed.capture_deferred_block_entities(chunk).is_err());
            let mut unsupported = resumed.clone();
            let world = Arc::make_mut(&mut unsupported.world);
            let stone = world.intern_state(BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            });
            world.set_block_id(20, 8, 8, stone).unwrap();
            let before_reads = unsupported.read_chunks.borrow().clone();
            assert!(
                unsupported
                    .capture_deferred_block_entities(east_chunk)
                    .is_err()
            );
            assert!(
                unsupported.block_entities[&east_chunk]
                    .pending
                    .members()
                    .contains(&[20, 8, 8])
            );
            assert_eq!(*unsupported.read_chunks.borrow(), before_reads);
            let native_persistence::nbt::Tag::List {
                values: captured, ..
            } = resumed.capture_deferred_block_entities(east_chunk).unwrap()
            else {
                panic!("missing captured entities")
            };
            assert_eq!(captured.len(), 1);
            assert_eq!(
                captured[0].get("id"),
                Some(&native_persistence::nbt::Tag::String(
                    "minecraft:chest".into()
                ))
            );
            assert!(result.block_entity_data(east_chunk).is_err());
            assert!(resumed.poll(east_chunk, 1).is_err());
            assert!(
                resumed
                    .request_converted_chunk(ChunkPos { x: 9, z: 9 })
                    .is_err()
            );
            resumed.request_converted_chunk(east_chunk).unwrap();
            while !resumed.poll(east_chunk, 1).unwrap() {}
            let after = resumed.finish().unwrap();
            assert_eq!(after.deferred_chunks().count(), 0);
            assert!(after.deferred_postprocessing_data(east_chunk).is_err());
            assert_eq!(result.ticks.activated_snapshot(), prior_ticks);
            let native_persistence::nbt::Tag::List { values, .. } =
                after.block_entity_data(east_chunk).unwrap()
            else {
                panic!("missing resumed block entities")
            };
            assert_eq!(values.len(), 1);
            assert_eq!(
                values[0].get("id"),
                Some(&native_persistence::nbt::Tag::String(
                    "minecraft:chest".into()
                ))
            );
            assert_eq!(after.world.block(16, 8, 8), result.world.block(16, 8, 8));
            assert!(
                after
                    .ticks
                    .chunk(east_chunk)
                    .unwrap()
                    .blocks
                    .pack(100)
                    .iter()
                    .any(|tick| tick.kind == "minecraft:sand" && tick.position == [18, 8, 8])
            );
        }
        assert_eq!(
            result.water_source_conversion(),
            match case {
                case if case.starts_with("down_container_") => Some(case.ends_with("_true")),
                case if case.starts_with("wet_tip_neighbor_") => Some(true),
                case if case.starts_with("marked_speleothem_") => Some(true),
                case if case.starts_with("speleothem_water_") => Some(true),
                case if case.starts_with("speleothem_shape_") => Some(true),
                "dry_lichen_off"
                | "convert_off"
                | "origin_source_off"
                | "slab_bottom_off"
                | "stair_bottom_off"
                | "fence_off"
                | "wall_off"
                | "ladder_off"
                | "ladder_down_source_off" => Some(false),
                "dry_lichen_on" | "dry_lichen_down" | "dry_lichen_support" | "convert_on"
                | "convert_bubble" | "origin_source_on" | "slab_bottom" | "slab_top"
                | "slab_oak" | "stair_bottom" | "stair_top" | "fence_on" | "fence_on_neighbor"
                | "wall_on" | "wall_on_neighbor" | "ladder_on" | "ladder_down_source" => Some(true),
                _ => None,
            }
        );
        let expected_checks: Vec<_> = result
            .edits
            .iter()
            .zip(&result.edit_states)
            .filter_map(|(p, (old, new))| {
                let old = result.world.state(*old).unwrap();
                let new = result.world.state(*new).unwrap();
                (!native_world::block_light::same_light_behavior(old, new).unwrap()).then_some(*p)
            })
            .collect();
        if case != "fence_on_neighbor" {
            assert_eq!(result.light_checks, expected_checks);
        }
        let mut trace = vec![format!("case {case}")];
        for [x, y, z] in [
            [origin_x, 8, 8],
            [origin_x, 7, 8],
            [origin_x, 8, 7],
            [origin_x, 8, 9],
            [origin_x - 1, 8, 8],
            [origin_x + 1, 8, 8],
        ] {
            let state = result.world.block(x, y, z).unwrap();
            trace.push(format!(
                "state {x},{y},{z} {} {}",
                state.name,
                state
                    .properties
                    .get("level")
                    .or_else(|| state.properties.get("waterlogged"))
                    .map_or("-", String::as_str)
            ));
            if state.name == "minecraft:oak_stairs" {
                trace.push(format!(
                    "stair {x},{y},{z} {} {} {}",
                    state.properties["facing"], state.properties["half"], state.properties["shape"]
                ));
            }
            if state.name == "minecraft:oak_fence" {
                trace.push(format!(
                    "fence {x},{y},{z} {} {} {} {}",
                    state.properties["north"],
                    state.properties["east"],
                    state.properties["south"],
                    state.properties["west"]
                ));
            }
            if native_world::wall::Wall::from_state(state).is_some() {
                trace.push(format!(
                    "wall {x},{y},{z} {} {} {} {} {}",
                    state.properties["north"],
                    state.properties["east"],
                    state.properties["south"],
                    state.properties["west"],
                    state.properties["up"]
                ));
            }
            if state.name == "minecraft:ladder" {
                trace.push(format!("ladder {x},{y},{z} {}", state.properties["facing"]));
            }
            if matches!(
                state.name.as_str(),
                "minecraft:sulfur_spike" | "minecraft:pointed_dripstone"
            ) {
                trace.push(format!(
                    "speleothem {x},{y},{z} {} {}",
                    state.properties["vertical_direction"], state.properties["thickness"]
                ));
            }
            if state.name == "minecraft:glow_lichen" {
                trace.push(format!(
                    "lichen {x},{y},{z} {} {} {} {} {} {}",
                    state.properties["down"],
                    state.properties["up"],
                    state.properties["north"],
                    state.properties["south"],
                    state.properties["west"],
                    state.properties["east"]
                ));
            }
        }
        if case.starts_with("speleothem_shape_") {
            let state = result.world.block(9, 9, 8).unwrap();
            trace.push(format!(
                "shape_above {} {} {} {}",
                state.name,
                state.properties["vertical_direction"],
                state.properties["thickness"],
                state.properties["waterlogged"]
            ));
        }
        if case.starts_with("seagrass_neighbor_") {
            let state = result.world.block(9, 7, 8).unwrap();
            trace.push(format!(
                "plant 9,7,8 {} {}",
                state.name,
                state.properties.get("level").map_or("-", String::as_str)
            ));
        }
        if case.starts_with("kelp_live_") {
            let [x, y, z] = if case.contains("_side_") || case.contains("_over_") {
                [9, 7, 8]
            } else if case.contains("_under_") {
                [9, 9, 8]
            } else {
                [8, 8, 8]
            };
            let state = result.world.block(x, y, z).unwrap();
            trace.push(format!(
                "kelp {x},{y},{z} {} {}",
                state.name,
                state.properties.get("age").map_or("-", String::as_str)
            ));
        }
        if case.starts_with("tall_live_") {
            let [x, y, z] = if case.contains("_side_") || case.contains("_over_") {
                [9, 7, 8]
            } else if case.contains("_under_") {
                [9, 9, 8]
            } else {
                [8, 8, 8]
            };
            let pair_y = y + if case.contains("_lower") { 1 } else { -1 };
            for py in [y, pair_y] {
                let state = result.world.block(x, py, z).unwrap();
                trace.push(format!(
                    "tall {x},{py},{z} {} {}",
                    state.name,
                    state.properties.get("half").map_or("-", String::as_str)
                ));
            }
        }
        if case.starts_with("bubble_") {
            for y in 8..=9 {
                let state = result.world.block(8, y, 8).unwrap();
                trace.push(format!(
                    "column {y} {} {}",
                    state.name,
                    state.properties.get("drag").map_or("-", String::as_str)
                ));
            }
        }
        if case.starts_with("ladder_break_") {
            let state = result.world.block(10, 8, 8).unwrap();
            trace.push(format!(
                "destroyed {} {}",
                state.name,
                state.properties.get("level").map_or("-", String::as_str)
            ));
        }
        if case.starts_with("snow_water_") || case.starts_with("snow_fence_") {
            let y = if case.starts_with("snow_water_") {
                6
            } else {
                7
            };
            let state = result.world.block(8, y, 8).unwrap();
            trace.push(format!(
                "snow 8,{y},8 {} {}",
                state.name, state.properties["snowy"]
            ));
        }
        if case == "fence_on_neighbor" {
            let state = result.world.block(10, 8, 8).unwrap();
            trace.push(format!(
                "neighbor {} {} {} {} {}",
                state.properties["north"],
                state.properties["east"],
                state.properties["south"],
                state.properties["west"],
                state.properties["waterlogged"]
            ));
        }
        if matches!(case, "wall_on_neighbor" | "marked_wall_stack") {
            let state = if case == "wall_on_neighbor" {
                result.world.block(10, 8, 8).unwrap()
            } else {
                result.world.block(8, 9, 8).unwrap()
            };
            trace.push(format!(
                "wall_neighbor {} {} {} {} {} {}",
                state.properties["north"],
                state.properties["east"],
                state.properties["south"],
                state.properties["west"],
                state.properties["up"],
                state.properties["waterlogged"]
            ));
        }
        if case.starts_with("bubble_")
            || case.starts_with("marked_stair_corner_")
            || case == "fence_on_neighbor"
            || case.starts_with("marked_lichen_destroy_")
            || case.starts_with("lava_")
            || case.starts_with("water_touch_lava_")
            || case.starts_with("section_")
            || case.starts_with("edge_section_")
        {
            for check in &result.light_checks {
                trace.push(format!("light {},{},{}", check.x, check.y, check.z));
            }
        }
        for fizz in result.lava_fizz_events() {
            trace.push(format!("fizz {},{},{}", fizz.x, fizz.y, fizz.z));
        }
        if case.starts_with("water_touch_lava_") {
            let state = result.world.block(9, 7, 8).unwrap();
            trace.push(format!("reaction 9,7,8 {}", state.name));
            if case == "water_touch_lava_cascade" {
                let state = result.world.block(7, 7, 8).unwrap();
                trace.push(format!("reaction 7,7,8 {}", state.name));
            }
        }
        if case.starts_with("lava_wet_") || case.starts_with("lava_dry_") {
            let z = if case.ends_with("_target") || case.ends_with("_drain") {
                8
            } else {
                7
            };
            let state = result.world.block(9, 8, z).unwrap();
            trace.push(format!(
                "wet 9,8,{z} {} {}",
                state.name, state.properties["waterlogged"]
            ));
            if state.name == "minecraft:oak_stairs" {
                trace.push(format!("wet_stair {}", state.properties["shape"]));
            }
            if state.name == "minecraft:oak_fence" {
                trace.push(format!(
                    "wet_fence {} {} {} {}",
                    state.properties["north"],
                    state.properties["east"],
                    state.properties["south"],
                    state.properties["west"]
                ));
            }
        }
        assert_eq!(result.edits.len(), result.edit_states.len());
        for (old, new) in &result.edit_states {
            assert_ne!(result.world.state(*old), result.world.state(*new));
        }
        for kind in [TickRegistry::Block, TickRegistry::Fluid] {
            for tick_chunk in if case.starts_with("edge") {
                vec![chunk, east_chunk]
            } else {
                vec![chunk]
            } {
                let ticks = result.ticks.chunk(tick_chunk).unwrap();
                let (label, saved) = match kind {
                    TickRegistry::Block => ("block", ticks.blocks.pack(100)),
                    TickRegistry::Fluid => ("fluid", ticks.fluids.pack(100)),
                };
                for tick in saved {
                    trace.push(format!(
                        "{label} {} {},{},{} {}",
                        tick.kind, tick.position[0], tick.position[1], tick.position[2], tick.delay
                    ));
                }
            }
        }
        trace.push(format!("counter {}", result.ticks.next_sub_tick()));
        if case.starts_with("section_") || case.starts_with("edge_section_") {
            let watched = if case.starts_with("edge_") { east_chunk } else { chunk };
            let expected = (watched, 0, case.starts_with("edge_"));
            assert_eq!(result.light_section_statuses, vec![expected]);
            let changed_x = if case.starts_with("edge_") { 16 } else { origin_x };
            assert_ne!(source.block(changed_x, 8, 8), result.world.block(changed_x, 8, 8));
            let expected_heights = if case.starts_with("edge_") { [9, 0, 9, 9] } else { [0; 4] };
            assert_eq!(
                result.heightmaps[&watched].first_available_heights(changed_x, 8),
                expected_heights,
            );
            for (pos, y, nonempty) in &result.light_section_statuses {
                trace.push(format!("section {},{y},{} {nonempty}", pos.x, pos.z));
            }
        }
        if case.starts_with("lava_rise_")
            || case.starts_with("lava_convert_")
            || case.starts_with("kelp_live_")
        {
            trace.push(format!(
                "random {}",
                result
                    .block_drops()
                    .unwrap()
                    .level_random()
                    .clone()
                    .next_long()
            ));
        }
        trace
    }

    #[test]
    fn deferred_converted_neighbor_preserves_water_and_resumes_its_marks() {
        let trace = water_spread_trace("edge_deferred");
        assert!(
            trace
                .iter()
                .any(|line| line == "state 16,8,8 minecraft:water 1")
        );
        assert!(
            trace
                .iter()
                .any(|line| line == "fluid minecraft:flowing_water 16,8,8 5")
        );
        assert!(
            !trace
                .iter()
                .any(|line| line.starts_with("block minecraft:sand 18,8,8"))
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn deferred_converted_neighbor_matches_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["edge_deferred"],
        );
        assert_eq!(actual, water_spread_trace("edge_deferred"));
    }

    #[test]
    fn water_and_fence_updates_apply_snow_tags() {
        for kind in ["water", "fence"] {
            for name in ["grass_block", "podzol", "mycelium"] {
                for initial in [false, true] {
                    for tagged in [false, true] {
                        let case = format!("snow_{kind}_{name}_{initial}_{tagged}");
                        let trace = water_spread_trace(&case);
                        let y = if kind == "water" { 6 } else { 7 };
                        assert!(
                            trace.contains(&format!("snow 8,{y},8 minecraft:{name} {tagged}")),
                            "{case}: {trace:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn water_and_fence_snowy_updates_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["snow"],
        );
        let mut expected = Vec::new();
        for kind in ["water", "fence"] {
            for name in ["grass_block", "podzol", "mycelium"] {
                for initial in [false, true] {
                    for tagged in [false, true] {
                        expected.extend(water_spread_trace(&format!(
                            "snow_{kind}_{name}_{initial}_{tagged}"
                        )));
                    }
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn downward_water_spread_updates_world_ticks_and_light_checks() {
        let plain = water_spread_trace("down");
        assert!(
            plain
                .iter()
                .any(|line| line == "fluid minecraft:flowing_water 8,7,8 5")
        );
        assert!(
            plain
                .iter()
                .any(|line| line == "fluid minecraft:water 8,8,8 5")
        );
        let sand = water_spread_trace("down_sand");
        assert!(
            sand.iter()
                .any(|line| line == "block minecraft:sand 9,7,8 2")
        );
    }

    #[test]
    fn water_spreads_to_sides_and_after_a_downward_write() {
        let sides = water_spread_trace("sides");
        for p in ["8,8,7", "8,8,9", "7,8,8", "9,8,8"] {
            assert!(
                sides
                    .iter()
                    .any(|line| line == &format!("state {p} minecraft:water 1"))
            );
        }
        let mixed = water_spread_trace("mixed");
        assert!(
            mixed
                .iter()
                .any(|line| line == "state 8,7,8 minecraft:water 8")
        );
        assert!(
            mixed
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:water 1")
        );
        let edge = water_spread_trace("edge");
        assert!(
            edge.iter()
                .any(|line| line == "state 16,8,8 minecraft:water 1")
        );
        assert!(
            edge.iter()
                .any(|line| line == "fluid minecraft:flowing_water 16,8,8 5")
        );
        let source = water_spread_trace("convert_on");
        assert!(
            source
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:water 0")
        );
        assert!(
            source
                .iter()
                .any(|line| line == "fluid minecraft:water 9,8,8 5")
        );
        let flow = water_spread_trace("convert_off");
        assert!(
            flow.iter()
                .any(|line| line == "state 9,8,8 minecraft:water 1")
        );
        assert!(
            flow.iter()
                .any(|line| line == "fluid minecraft:flowing_water 9,8,8 5")
        );
        let bubble = water_spread_trace("convert_bubble");
        assert!(
            bubble
                .iter()
                .any(|line| line == "block minecraft:water 9,8,8 20")
        );
    }

    #[test]
    fn water_spread_rejects_unverified_datapack_replacement_tags() {
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
        world.set_block_id(8, 8, 8, water).unwrap();
        world.set_block_id(8, 7, 8, air).unwrap();
        let original = Arc::clone(&stage.world);
        stage.set_fluid_tags(
            Some(Arc::new(BTreeSet::from(["minecraft:air".into()]))),
            Some(Arc::new(BTreeSet::from(["minecraft:lava".into()]))),
        );
        let error = stage.poll(chunk, 1).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("generated water path is incomplete"));
        assert!(message.contains("minecraft:water"));
        assert!(message.contains("IVec3(8, 8, 8)"));
        assert!(stage.finish().is_err());
        assert_eq!(original.block(8, 7, 8).unwrap().name, "minecraft:air");
    }

    #[test]
    fn water_spread_rejects_missing_snowy_surface_tags() {
        let trace = water_spread_trace("snow_water_grass_block_true_missing");
        assert!(trace[0].contains("snow block tags unavailable"));
    }

    #[test]
    fn water_spread_rejects_unknown_source_conversion_rule() {
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
        world.set_block_id(8, 8, 8, water).unwrap();
        world.set_block_id(9, 8, 8, air).unwrap();
        world.set_block_id(9, 8, 7, water).unwrap();
        let original = Arc::clone(&stage.world);
        let error = stage.poll(chunk, 1).unwrap_err();
        assert!(format!("{error:#}").contains("depends on unavailable settings"));
        assert!(stage.finish().is_err());
        assert_eq!(original.block(9, 8, 8).unwrap().name, "minecraft:air");
    }

    #[test]
    fn source_conversion_rule_is_fixed_before_chunk_processing() {
        let (mut stage, _, pos) = fixture(false);
        stage.set_water_source_conversion(false).unwrap();
        assert!(!stage.poll(pos, 0).unwrap());
        assert!(stage.set_water_source_conversion(true).is_err());
    }

    #[test]
    fn water_fills_slabs_only_when_a_source_forms() {
        let bottom = water_spread_trace("slab_bottom");
        assert!(
            bottom
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:stone_slab true")
        );
        assert!(
            bottom
                .iter()
                .any(|line| line == "fluid minecraft:water 9,8,8 5")
        );
        let disabled = water_spread_trace("slab_bottom_off");
        assert!(
            disabled
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:stone_slab false")
        );
        let oak = water_spread_trace("slab_oak");
        assert!(
            oak.iter()
                .any(|line| line == "state 9,8,8 minecraft:oak_slab true")
        );
        let wet_neighbor = water_spread_trace("down_wet_slab");
        assert!(
            wet_neighbor
                .iter()
                .any(|line| line == "fluid minecraft:water 9,7,8 5")
        );
    }

    #[test]
    fn generated_water_fills_fences_only_when_a_source_forms() {
        let enabled = water_spread_trace("fence_on");
        assert!(
            enabled
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:oak_fence true")
        );
        assert!(
            enabled
                .iter()
                .any(|line| line == "fluid minecraft:water 9,8,8 5")
        );
        let disabled = water_spread_trace("fence_off");
        assert!(
            disabled
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:oak_fence false")
        );
        assert!(
            !disabled
                .iter()
                .any(|line| line == "fluid minecraft:water 9,8,8 5")
        );
        let neighbor = water_spread_trace("fence_on_neighbor");
        assert!(
            neighbor
                .iter()
                .any(|line| line == "neighbor false false false true false")
        );
    }

    #[test]
    fn marked_waterlogged_slabs_tick_and_update_neighbor_shapes() {
        let dry = water_spread_trace("marked_slab_dry");
        assert!(!dry.iter().any(|line| line.starts_with("fluid ")));
        let wet = water_spread_trace("marked_slab_wet");
        assert!(
            wet.iter()
                .any(|line| line == "fluid minecraft:water 8,8,8 5")
        );
        let side = water_spread_trace("marked_slab_side");
        assert!(
            side.iter()
                .any(|line| line == "state 9,8,8 minecraft:water 1")
        );
        let down = water_spread_trace("marked_slab_down");
        assert!(
            down.iter()
                .any(|line| line == "state 8,7,8 minecraft:water 8")
        );
    }

    #[test]
    fn marked_waterlogged_stairs_and_water_spread_preserve_stair_state() {
        for case in [
            "stair_bottom",
            "stair_top",
            "stair_bottom_off",
            "marked_stair_dry",
            "marked_stair_wet",
            "marked_stair_side",
            "marked_stair_down",
        ] {
            let trace = water_spread_trace(case);
            assert!(
                trace
                    .iter()
                    .any(|line| line.contains("minecraft:oak_stairs")),
                "{case}"
            );
            if case == "marked_stair_wet" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "fluid minecraft:water 8,8,8 5")
                );
            }
        }
    }

    #[test]
    fn generated_ladders_tick_water_and_check_support() {
        let enabled = water_spread_trace("ladder_on");
        assert!(
            enabled
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:ladder true")
        );
        assert!(
            enabled
                .iter()
                .any(|line| line == "fluid minecraft:water 9,8,8 5")
        );
        let disabled = water_spread_trace("ladder_off");
        assert!(
            disabled
                .iter()
                .any(|line| line == "state 9,8,8 minecraft:ladder false")
        );
        let below = water_spread_trace("ladder_down_source");
        assert!(
            below
                .iter()
                .any(|line| line == "state 8,7,8 minecraft:ladder true"),
            "{below:?}"
        );
        let below_disabled = water_spread_trace("ladder_down_source_off");
        assert!(
            below_disabled
                .iter()
                .any(|line| line == "state 8,7,8 minecraft:ladder false"),
            "{below_disabled:?}"
        );
        let wet = water_spread_trace("marked_ladder_wet");
        assert!(
            wet.iter()
                .any(|line| line == "fluid minecraft:water 8,8,8 5")
        );
        let side = water_spread_trace("marked_ladder_side");
        assert!(
            side.iter()
                .any(|line| line == "state 9,8,8 minecraft:water 1")
        );
        let down = water_spread_trace("marked_ladder_down");
        assert!(
            down.iter()
                .any(|line| line == "state 8,7,8 minecraft:water 8")
        );
        for case in ["marked_ladder_back", "marked_ladder_dry_back"] {
            let trace = water_spread_trace(case);
            assert!(
                trace
                    .iter()
                    .any(|line| line == "state 8,8,8 minecraft:air -"),
                "{case}: {trace:?}"
            );
        }
    }

    #[test]
    fn generated_water_rejects_unresolved_ladder_destruction_transactionally() {
        let trace = water_spread_trace("ladder_break_unsupported");
        assert!(
            trace[0].contains("ladder destruction requires block drops"),
            "{trace:?}"
        );
    }

    #[test]
    fn generated_ladder_drops_roll_back_failed_loot() {
        assert_eq!(
            water_spread_trace("ladder_break_failed_loot"),
            ["rolled back"]
        );
    }

    #[test]
    fn generated_ladder_destroy_event_rolls_back_after_neighbor_failure() {
        assert_eq!(
            water_spread_trace("ladder_break_neighbor_failure_on"),
            ["rolled back"]
        );
    }

    #[test]
    fn generated_water_destroys_unsupported_ladders_and_preserves_fluid() {
        for wet in [false, true] {
            for enabled in [false, true] {
                let case = format!(
                    "ladder_break_{}_{}",
                    if wet { "wet" } else { "dry" },
                    if enabled { "on" } else { "off" }
                );
                let trace = water_spread_trace(&case);
                let expected = if wet {
                    "destroyed minecraft:water 0"
                } else {
                    "destroyed minecraft:air -"
                };
                assert!(
                    trace.iter().any(|line| line == expected),
                    "{case}: {trace:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_water_ladder_destruction_callbacks_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["ladder_break"],
        );
        let mut expected = Vec::new();
        for case in [
            "ladder_break_dry_on",
            "ladder_break_dry_off",
            "ladder_break_wet_on",
            "ladder_break_wet_off",
        ] {
            expected.extend(water_spread_trace(case));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_water_flows_down_into_containers_only_as_source() {
        for (kind, block) in [("slab_bottom", "stone_slab"), ("fence", "oak_fence")] {
            for enabled in [true, false] {
                let trace = water_spread_trace(&format!("down_container_{kind}_{enabled}"));
                assert!(
                    trace
                        .iter()
                        .any(|line| line == &format!("state 8,7,8 minecraft:{block} {enabled}")),
                    "{kind}, source conversion {enabled}: {trace:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_water_downward_containers_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["down_containers"],
        );
        let mut expected = Vec::new();
        for kind in [
            "slab_bottom",
            "slab_top",
            "stair_bottom",
            "stair_top",
            "fence",
        ] {
            for enabled in [true, false] {
                expected.extend(water_spread_trace(&format!(
                    "down_container_{kind}_{enabled}"
                )));
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_ladder_postprocessing_matches_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["ladder"],
        );
        let mut expected = Vec::new();
        for case in [
            "ladder_on",
            "ladder_off",
            "ladder_down_source",
            "ladder_down_source_off",
            "marked_ladder_dry",
            "marked_ladder_wet",
            "marked_ladder_side",
            "marked_ladder_down",
            "marked_ladder_back",
            "marked_ladder_dry_back",
        ] {
            expected.extend(water_spread_trace(case));
        }
        for facing in ["north", "south", "west", "east"] {
            for wet in [false, true] {
                for mode in ["sealed", "front", "back", "down"] {
                    expected.extend(water_spread_trace(&format!(
                        "marked_ladder_variant_{facing}_{wet}_{mode}"
                    )));
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn marked_waterlogged_fences_spread_water_and_preserve_the_fence() {
        for (case, expected) in [
            ("marked_fence_wet", None),
            ("marked_fence_side", Some("state 9,8,8 minecraft:water 1")),
            ("marked_fence_down", Some("state 8,7,8 minecraft:water 8")),
            (
                "marked_fence_disconnect",
                Some("state 9,8,8 minecraft:water 1"),
            ),
            (
                "marked_fence_disconnect_sand",
                Some("state 9,8,8 minecraft:water 1"),
            ),
            (
                "marked_fence_disconnect_water",
                Some("state 9,8,8 minecraft:water 1"),
            ),
            (
                "marked_fence_disconnect_neighbor",
                Some("state 9,8,8 minecraft:water 1"),
            ),
        ] {
            let trace = water_spread_trace(case);
            assert!(
                trace
                    .iter()
                    .any(|line| line == "state 8,8,8 minecraft:oak_fence true")
            );
            if let Some(expected) = expected {
                assert!(
                    trace.iter().any(|line| line == expected),
                    "{case}: {trace:?}"
                );
            }
            if case.starts_with("marked_fence_disconnect") {
                let north = case != "marked_fence_disconnect_water";
                assert!(
                    trace
                        .iter()
                        .any(|line| line == &format!("fence 8,8,8 {north} false true true")),
                    "{case}: {trace:?}"
                );
            }
            if case == "marked_fence_disconnect_sand" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "block minecraft:sand 8,8,7 2")
                );
            }
            if case == "marked_fence_disconnect_neighbor" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "fence 8,8,7 false false true false")
                );
            }
        }
    }

    #[test]
    fn postprocessed_stair_corners_update_shape_and_queue_light() {
        let outer = water_spread_trace("marked_stair_corner_north_west_bottom_false_front");
        assert!(
            outer
                .iter()
                .any(|line| line == "stair 8,8,8 north bottom outer_left")
        );
        assert!(outer.iter().any(|line| line == "light 8,8,8"));
        let inner = water_spread_trace("marked_stair_corner_north_west_bottom_false_back");
        assert!(
            inner
                .iter()
                .any(|line| line == "stair 8,8,8 north bottom inner_left")
        );
        assert!(inner.iter().any(|line| line == "light 8,8,8"));
    }

    #[test]
    fn marked_waterlogged_leaves_schedule_fluid_and_leaf_ticks_without_spreading() {
        let dry = water_spread_trace("marked_leaf_dry");
        assert!(!dry.iter().any(|line| line.starts_with("fluid ")));
        assert!(
            dry.iter()
                .any(|line| line == "block minecraft:oak_leaves 8,8,8 1")
        );
        assert_eq!(dry.last().unwrap(), "counter 8");
        for case in ["marked_leaf_wet", "marked_leaf_side", "marked_leaf_down"] {
            let trace = water_spread_trace(case);
            assert!(
                trace
                    .iter()
                    .any(|line| line == "fluid minecraft:water 8,8,8 5")
            );
            assert!(
                trace
                    .iter()
                    .any(|line| line == "block minecraft:oak_leaves 8,8,8 1")
            );
            assert_eq!(trace.last().unwrap(), "counter 14");
            if case == "marked_leaf_side" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "state 9,8,8 minecraft:air -")
                );
            }
            if case == "marked_leaf_down" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "state 8,7,8 minecraft:air -")
                );
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn waterlogged_lichen_spread_matches_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lichen"],
        );
        let expected: Vec<_> = [
            "marked_lichen_wet",
            "marked_lichen_side",
            "marked_lichen_down",
            "marked_lichen_sides",
            "marked_lichen_mixed",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn waterlogged_lichen_spreads_and_retains_its_supported_face() {
        let side = water_spread_trace("marked_lichen_side");
        assert!(
            side.iter()
                .any(|line| line == "state 8,8,8 minecraft:glow_lichen true")
        );
        assert!(
            side.iter()
                .any(|line| line == "lichen 8,8,8 false false false false true false")
        );
        assert!(
            side.iter()
                .any(|line| line.starts_with("state 9,8,8 minecraft:water "))
        );
        assert!(
            side.iter()
                .any(|line| line == "fluid minecraft:water 8,8,8 5")
        );
        let down = water_spread_trace("marked_lichen_down");
        assert!(
            down.iter()
                .any(|line| line == "state 8,7,8 minecraft:water 8")
        );
        assert!(
            down.iter()
                .any(|line| line == "fluid minecraft:flowing_water 8,7,8 5")
        );
        let changed = water_spread_trace("marked_lichen_lose_east");
        assert!(
            changed
                .iter()
                .any(|line| line == "lichen 8,8,8 false false false false true false")
        );
        assert_eq!(
            water_spread_trace("marked_lichen_lose_last"),
            ["rolled back"]
        );
        for case in ["marked_lichen_destroy_on", "marked_lichen_destroy_off"] {
            let _ = water_spread_trace(case);
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn water_neighbor_removes_lichen_face_like_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lichen_transition"],
        );
        assert_eq!(actual, water_spread_trace("marked_lichen_lose_east"));
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn water_neighbor_destroys_lichen_like_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lichen_destroy"],
        );
        let expected: Vec<_> = ["marked_lichen_destroy_on", "marked_lichen_destroy_off"]
            .into_iter()
            .flat_map(water_spread_trace)
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn dry_lichen_waterlogging_matches_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["dry_lichen"],
        );
        let expected: Vec<_> = [
            "dry_lichen_on",
            "dry_lichen_off",
            "dry_lichen_down",
            "dry_lichen_support",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn dry_lichen_requires_source_water_and_does_not_support_sources_above() {
        for (case, expected) in [
            ("dry_lichen_on", "state 9,8,8 minecraft:glow_lichen true"),
            ("dry_lichen_off", "state 9,8,8 minecraft:glow_lichen false"),
            ("dry_lichen_down", "state 8,7,8 minecraft:glow_lichen true"),
            ("dry_lichen_support", "state 8,8,8 minecraft:water 1"),
        ] {
            let trace = water_spread_trace(case);
            assert!(
                trace.iter().any(|line| line == expected),
                "{case}: {trace:?}"
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn water_source_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
        );
        let mut expected = Vec::new();
        for case in [
            "down",
            "down_sand",
            "sides",
            "mixed",
            "edge",
            "edge_deferred",
            "convert_off",
            "convert_on",
            "convert_bubble",
            "flow_drain",
            "flow_drain_sand",
            "flow_weaken",
            "flow_falling",
            "flow_down",
            "flow_sides",
            "origin_source_off",
            "origin_source_on",
            "slab_bottom",
            "slab_top",
            "slab_bottom_off",
            "slab_oak",
            "down_wet_slab",
            "marked_slab_dry",
            "marked_slab_wet",
            "marked_slab_side",
            "marked_slab_down",
            "stair_bottom",
            "stair_top",
            "stair_bottom_off",
            "marked_stair_dry",
            "marked_stair_wet",
            "marked_stair_side",
            "marked_stair_down",
            "marked_leaf_dry",
            "marked_leaf_wet",
            "marked_leaf_side",
            "marked_leaf_down",
            "fence_on",
            "fence_off",
            "fence_on_neighbor",
            "marked_fence_wet",
            "marked_fence_side",
            "marked_fence_down",
            "marked_fence_disconnect",
            "marked_fence_disconnect_sand",
            "marked_fence_disconnect_water",
            "marked_fence_disconnect_neighbor",
            "marked_lichen_wet",
            "marked_lichen_side",
            "marked_lichen_down",
            "marked_lichen_sides",
            "marked_lichen_mixed",
        ] {
            expected.extend(water_spread_trace(case));
        }
        for name in [
            "oak_leaves",
            "spruce_leaves",
            "birch_leaves",
            "jungle_leaves",
            "acacia_leaves",
            "dark_oak_leaves",
            "mangrove_leaves",
            "cherry_leaves",
            "pale_oak_leaves",
            "azalea_leaves",
            "flowering_azalea_leaves",
        ] {
            expected.extend(water_spread_trace(&format!("marked_leaf_type_{name}")));
        }
        for facing in ["north", "south", "west", "east"] {
            for half in ["bottom", "top"] {
                for wet in [false, true] {
                    expected.extend(water_spread_trace(&format!(
                        "marked_stair_variant_{facing}_{half}_{wet}"
                    )));
                }
            }
        }
        for facing in ["north", "south", "west", "east"] {
            for neighbor in ["north", "south", "west", "east"] {
                for half in ["bottom", "top"] {
                    for wet in [false, true] {
                        for side in ["front", "back"] {
                            expected.extend(water_spread_trace(&format!(
                                "marked_stair_corner_{facing}_{neighbor}_{half}_{wet}_{side}"
                            )));
                        }
                    }
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn enclosed_water_with_aquatic_plants_matches_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["aquatic_noop"],
        );
        let mut expected = Vec::new();
        let plants = || {
            std::iter::once("body".to_owned())
                .chain((0..=25).map(|age| age.to_string()))
                .chain(["short", "lower", "upper"].into_iter().map(str::to_owned))
        };
        for kind in plants() {
            for side in ["below", "north", "south", "west", "east"] {
                expected.extend(water_spread_trace(&format!("aquatic_noop_{kind}_{side}")));
            }
        }
        for kind in plants() {
            for side in ["north", "south", "west", "east"] {
                expected.extend(water_spread_trace(&format!("aquatic_flow_{kind}_{side}")));
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn aquatic_plant_fluid_changes_and_invalid_states_roll_back() {
        assert_eq!(water_spread_trace("kelp_invalid"), ["rolled back"]);
        assert_eq!(water_spread_trace("seagrass_invalid"), ["rolled back"]);
    }

    #[test]
    fn kelp_missing_random_and_support_tags_roll_back() {
        assert_eq!(
            water_spread_trace("kelp_live_over_body_no_random"),
            ["rolled back"]
        );
        assert_eq!(
            water_spread_trace("kelp_live_under_body_missing_tag"),
            ["rolled back"]
        );
    }

    #[test]
    fn tall_seagrass_missing_tags_and_drops_roll_back() {
        assert_eq!(
            water_spread_trace("tall_live_marked_lower_missing_support_tags"),
            ["rolled back"]
        );
        assert_eq!(
            water_spread_trace("tall_live_marked_lower_missing_fluid_tags"),
            ["rolled back"]
        );
        assert_eq!(
            water_spread_trace("tall_live_side_lower_tagged_missing_drop"),
            ["rolled back"]
        );
    }

    #[test]
    fn missing_wall_tags_roll_back_postprocessing() {
        assert_eq!(
            water_spread_trace("marked_wall_missing_wall_tags"),
            ["rolled back"]
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn walls_match_java_water_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["wall_postprocessing"],
        );
        let expected: Vec<_> = [
            "wall_on",
            "wall_off",
            "wall_on_neighbor",
            "marked_wall_dry",
            "marked_wall_wet",
            "marked_wall_side",
            "marked_wall_down",
            "marked_wall_disconnect",
            "marked_wall_stack",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn tall_seagrass_water_updates_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["tall_seagrass_postprocessing"],
        );
        let expected: Vec<_> = [
            "tall_live_side_lower",
            "tall_live_side_upper",
            "tall_live_side_upper_orphan",
            "tall_live_side_lower_tagged",
            "tall_live_under_lower",
            "tall_live_over_lower_orphan",
            "tall_live_over_upper",
            "tall_live_marked_lower",
            "tall_live_marked_upper",
            "tall_live_marked_lower_orphan",
            "tall_live_marked_upper_orphan",
            "tall_live_marked_lower_tagged",
            "tall_live_marked_upper_tagged",
            "tall_live_marked_lower_untagged",
            "tall_live_marked_lower_down",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn kelp_water_updates_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["kelp_postprocessing"],
        );
        let expected: Vec<_> = [
            "kelp_live_side_body",
            "kelp_live_side_head",
            "kelp_live_over_body",
            "kelp_live_over_head",
            "kelp_live_under_body",
            "kelp_live_under_head",
            "kelp_live_marked_body",
            "kelp_live_marked_body_tagged",
            "kelp_live_marked_head",
            "kelp_live_marked_head_tagged",
            "kelp_live_marked_head_chain",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn seagrass_missing_support_tags_and_drops_roll_back() {
        assert_eq!(
            water_spread_trace("marked_seagrass_missing_tag"),
            ["rolled back"]
        );
        assert_eq!(
            water_spread_trace("seagrass_neighbor_broken_missing_drop"),
            ["rolled back"]
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn seagrass_water_updates_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["seagrass_postprocessing"],
        );
        let expected: Vec<_> = [
            "seagrass_change",
            "seagrass_neighbor_stable",
            "seagrass_neighbor_tagged",
            "seagrass_neighbor_broken",
            "marked_seagrass_stable",
            "marked_seagrass_side",
            "marked_seagrass_tagged",
            "marked_seagrass_unsupported",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn flowing_water_recalculates_origin_and_schedules_callbacks() {
        let drained = water_spread_trace("flow_drain");
        assert!(
            drained
                .iter()
                .any(|line| line == "state 8,8,8 minecraft:air -")
        );
        let sand = water_spread_trace("flow_drain_sand");
        assert!(
            sand.iter()
                .any(|line| line == "block minecraft:sand 9,8,8 2")
        );
        let weaker = water_spread_trace("flow_weaken");
        assert!(
            weaker
                .iter()
                .any(|line| line == "state 8,8,8 minecraft:water 1")
        );
        let falling = water_spread_trace("flow_falling");
        assert!(
            falling
                .iter()
                .any(|line| line == "state 8,8,8 minecraft:water 8")
        );
        let down = water_spread_trace("flow_down");
        assert!(
            down.iter()
                .any(|line| line == "state 8,7,8 minecraft:water 8")
        );
        let sides = water_spread_trace("flow_sides");
        for pos in ["8,8,7", "8,8,9", "9,8,8"] {
            assert!(
                sides
                    .iter()
                    .any(|line| line == &format!("state {pos} minecraft:water 2"))
            );
        }
        let source = water_spread_trace("origin_source_on");
        assert!(
            source
                .iter()
                .any(|line| line == "state 8,8,8 minecraft:water 0")
        );
        let flowing = water_spread_trace("origin_source_off");
        assert!(
            flowing
                .iter()
                .any(|line| line == "state 8,8,8 minecraft:water 1")
        );
    }

    #[test]
    fn flowing_water_rejects_unavailable_rules() {
        let (mut stage, _, chunk) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let stone = world.block_id(0, 0, 0).unwrap();
        let source = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        let flowing = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "4".into())]),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&chunk).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(stone);
        world.set_block_id(8, 8, 8, flowing).unwrap();
        world.set_block_id(7, 8, 8, source).unwrap();
        world.set_block_id(8, 8, 7, source).unwrap();
        let original = Arc::clone(&stage.world);
        let error = stage.poll(chunk, 1).unwrap_err();
        assert!(format!("{error:#}").contains("depends on unavailable settings"));
        assert!(stage.finish().is_err());
        assert_eq!(original.block(8, 8, 8).unwrap().properties["level"], "4");

    }

    #[test]
    fn fluid_and_ladder_postprocessing_records_section_transitions() {
        for case in [
            "section_water_drain",
            "section_lava_drain",
            "section_ladder",
            "edge_section_water",
            "edge_section_lava",
        ] {
            let trace = water_spread_trace(case);
            let status = if case.starts_with("edge_") {
                "section 1,0,0 true"
            } else {
                "section 0,0,0 false"
            };
            assert!(trace.iter().any(|line| line == status), "{case}: {trace:?}");
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn fluid_and_ladder_section_transitions_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["section"],
        );
        let expected: Vec<_> = [
            "section_water_drain",
            "section_lava_drain",
            "section_ladder",
            "edge_section_water",
            "edge_section_lava",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn water_edits_refresh_direct_sky_sources_without_touching_the_input() {
        use native_world::{block_light::LightBounds, sky_light::generated_chunk_sky_sources};
        let (mut stage, _, pos) = fixture(false);
        let world = Arc::make_mut(&mut stage.world);
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let water = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "8".into())]),
        });
        Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&pos).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        )
        .blocks
        .as_mut()
        .unwrap()
        .fill(air);
        let before = Arc::clone(&stage.world);
        let bounds = LightBounds::new(0, 16).unwrap();
        let original_heights =
            Arc::from(generated_chunk_sky_sources(&before, bounds, pos).unwrap());
        let original = BTreeMap::from([(pos, original_heights)]);
        Arc::make_mut(&mut stage.world)
            .set_block_id(8, 7, 8, water)
            .unwrap();
        let checks = [BlockPosition { x: 8, y: 7, z: 8 }];
        let updated = super::super::terrain_batch::updated_postprocessing_sky_sources(
            &before,
            &stage.world,
            &checks,
            bounds,
            &original,
        )
        .unwrap()
        .unwrap();
        let expected = generated_chunk_sky_sources(&stage.world, bounds, pos).unwrap();
        assert_eq!(updated[&pos].as_ref(), expected.as_ref());
        assert_ne!(updated[&pos][8 + 8 * 16], original[&pos][8 + 8 * 16]);
        assert!(
            super::super::terrain_batch::updated_postprocessing_sky_sources(
                &before,
                &stage.world,
                &checks,
                bounds,
                &BTreeMap::new(),
            )
            .is_err()
        );
        assert_eq!(before.block(8, 7, 8).unwrap().name, "minecraft:air");
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_leaf_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedLeafPostprocessingOracle",
            include_str!("../../tests/java/GeneratedLeafPostprocessingOracle.java"),
        );
        let mut expected = Vec::new();
        for name in [
            "oak_leaves",
            "spruce_leaves",
            "birch_leaves",
            "jungle_leaves",
            "acacia_leaves",
            "dark_oak_leaves",
            "mangrove_leaves",
            "cherry_leaves",
            "pale_oak_leaves",
            "azalea_leaves",
            "flowering_azalea_leaves",
        ] {
            for distance in [1, 4, 7] {
                for tagged in [false, true] {
                    expected.push(leaf_case(name, distance, tagged, 1));
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn drained_mushroom_light_preserves_prior_revision_and_requires_both_channels() {
        use native_world::{
            block_light::LightBounds, generation_light::VisibleLightColumn, loaded::LIGHT_BYTES,
        };
        let pos = ChunkPos { x: 0, z: 0 };
        let p = [8, 8, 8];
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:spawn".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
                        blocks: Some(Box::new([air; BLOCK_COUNT])),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        let mut layer = [0; LIGHT_BYTES];
        let index = 8 + 8 * 16 + 8 * 256;
        layer[index / 2] = 1;
        let column =
            VisibleLightColumn::new(BTreeMap::from([(0, Arc::new(layer))]), BTreeMap::new());
        let mut before = VisibleLightSnapshot::new(true, false);
        before.insert_complete_column(pos, column.clone());
        let bounds = LightBounds::new(0, 16).unwrap();
        let active = BTreeSet::from([pos]);
        let after =
            drain_postprocessing_light(&world, bounds, &before, &active, &BTreeMap::new(), &[p, p])
                .unwrap();
        assert_eq!(before.block_light(p), Some(1));
        assert_eq!(after.block_light(p), Some(0));
        assert_eq!(after.block_section_allocated(pos, 0), Some(true));

        let mut both = VisibleLightSnapshot::new(true, true);
        both.insert_complete_column(
            pos,
            VisibleLightColumn::new(
                BTreeMap::from([(0, Arc::new(layer))]),
                BTreeMap::from([(0, Arc::new(layer))]),
            ),
        );
        let after_both = drain_postprocessing_light(
            &world,
            bounds,
            &both,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &[p],
        )
        .unwrap();
        assert_eq!(after_both.block_light(p), Some(0));
        assert_eq!(after_both.sky_light(p), Some(0));
        assert_eq!(both.block_light(p), Some(1));
        assert_eq!(both.sky_light(p), Some(1));

        let mut missing_sky = VisibleLightSnapshot::new(true, true);
        missing_sky.insert_complete_column(pos, column);
        assert!(
            drain_postprocessing_light(
                &world,
                bounds,
                &missing_sky,
                &active,
                &BTreeMap::new(),
                &[p],
            )
            .is_err()
        );
        assert_eq!(missing_sky.block_light(p), Some(1));
    }

    #[test]
    fn generated_falling_blocks_schedule_real_ticks_and_fail_atomically() {
        let expected = vec![
            "minecraft:sand 8,8,8 0 0",
            "minecraft:red_sand 9,8,8 2 0",
            "minecraft:gravel 10,8,8 2 0",
            "counter 26",
        ];
        assert_eq!(result_trace(1), expected);
        assert_eq!(result_trace(100), expected);
        let (mut stage, source, pos) = fixture(true);
        assert!(stage.poll(pos, 3).is_err());
        assert!(stage.poll(pos, 1).is_err());
        assert!(stage.finish().is_err());
        assert_eq!(source.block(9, 8, 8).unwrap().name, "minecraft:oak_log");
        assert!(source.saved_block_ticks.is_empty());
        let (stage, _, _) = fixture(false);
        assert!(stage.finish().is_err());
    }

    pub(crate) fn java_results(class_name: &str, java_source: &str) -> Vec<String> {
        java_results_with_args(class_name, java_source, &[])
    }

    pub(crate) fn java_results_with_args(
        class_name: &str,
        java_source: &str,
        args: &[&str],
    ) -> Vec<String> {
        use std::{path::PathBuf, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        assert_eq!(manifest["id"], "26.3");
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let source = temp.path().join(format!("{class_name}.java"));
        std::fs::write(&source, java_source).unwrap();
        let compile = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg(source)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(classpath)
            .arg(class_name)
            .args(args)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let output = String::from_utf8(run.stdout).unwrap();
        let lines: Vec<_> = output.lines().collect();
        let start = lines
            .iter()
            .position(|line| *line == "BEGIN_RESULT")
            .unwrap();
        let end = lines.iter().position(|line| *line == "END_RESULT").unwrap();
        lines[start + 1..end]
            .iter()
            .map(|line| (*line).to_owned())
            .collect()
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn wet_speleothem_fluid_faces_match_java() {
        let actual = java_results(
            "SpeleothemFluidShapeOracle",
            include_str!("../../tests/java/SpeleothemFluidShapeOracle.java"),
        );
        let count: usize = actual[0].strip_prefix("checked ").unwrap().parse().unwrap();
        assert!(count >= 4_000);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn wet_speleothem_neighbors_match_java_water_ticks() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["wet_tip_neighbor"],
        );
        let expected: Vec<_> = [
            "wet_tip_neighbor_sulfur",
            "wet_tip_neighbor_dripstone",
            "wet_tip_neighbor_sulfur_merge",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_speleothem_water_ticks_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["speleothem_water"],
        );
        let mut expected = Vec::new();
        for wet in ["wet", "dry"] {
            for material in ["sulfur", "dripstone"] {
                for direction in ["up", "down"] {
                    for thickness in ["base", "middle", "frustum", "tip", "merge"] {
                        expected.extend(water_spread_trace(&format!(
                            "speleothem_water_{wet}_{material}_{direction}_{thickness}"
                        )));
                    }
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_speleothem_water_and_tick_handoff_are_preserved() {
        for wet in ["wet", "dry"] {
            for material in ["sulfur", "dripstone"] {
                for direction in ["up", "down"] {
                    for thickness in ["base", "middle", "frustum", "tip", "merge"] {
                        let case =
                            format!("speleothem_water_{wet}_{material}_{direction}_{thickness}");
                        let trace = water_spread_trace(&case);
                        let x = if wet == "wet" { 8 } else { 9 };
                        let block = if material == "sulfur" {
                            "minecraft:sulfur_spike"
                        } else {
                            "minecraft:pointed_dripstone"
                        };
                        assert!(
                            trace
                                .iter()
                                .any(|line| line == &format!("state {x},8,8 {block} true")),
                            "{case}: {trace:?}"
                        );
                        assert!(
                            trace
                                .iter()
                                .any(|line| line == &format!("fluid minecraft:water {x},8,8 5")),
                            "{case}: {trace:?}"
                        );
                    }
                }
            }
        }
        for wet in ["wet", "dry"] {
            for material in ["sulfur", "dripstone"] {
                let case = format!("speleothem_shape_{wet}_{material}");
                let trace = water_spread_trace(&case);
                let block = if material == "sulfur" {
                    "minecraft:sulfur_spike"
                } else {
                    "minecraft:pointed_dripstone"
                };
                assert!(
                    trace
                        .iter()
                        .any(|line| line
                            == &format!("shape_above {block} down tip {}", wet == "wet")),
                    "{case}: {trace:?}"
                );
                let water_level = if wet == "wet" { 8 } else { 1 };
                assert!(
                    trace
                        .iter()
                        .any(|line| line == &format!("state 9,8,8 minecraft:water {water_level}")),
                    "{case}: {trace:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_water_speleothem_shape_updates_match_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["speleothem_shape"],
        );
        let mut expected = Vec::new();
        for wet in ["wet", "dry"] {
            for material in ["sulfur", "dripstone"] {
                expected.extend(water_spread_trace(&format!(
                    "speleothem_shape_{wet}_{material}"
                )));
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn marked_speleothem_tips_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["marked_speleothem"],
        );
        let expected: Vec<_> = [
            "marked_speleothem_sulfur",
            "marked_speleothem_dripstone",
            "marked_speleothem_sulfur_stack",
            "marked_speleothem_sulfur_down",
            "marked_speleothem_sulfur_falling",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_fence_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedFencePostprocessingOracle",
            include_str!("../../tests/java/GeneratedFencePostprocessingOracle.java"),
        );
        let expected: Vec<_> = [
            "mixed",
            "same_fence",
            "other_fence",
            "tag_air",
            "wet_enclosed",
            "gate_north",
            "gate_east",
            "rail",
            "rail_ascending",
            "powered_rail",
            "tag_rail",
        ]
        .into_iter()
        .map(fence_postprocessing_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn inert_natural_cubes_match_java_postprocessing() {
        let actual = java_results(
            "GeneratedInertPostprocessingOracle",
            include_str!("../../tests/java/GeneratedInertPostprocessingOracle.java"),
        );
        let mut expected = inert_cube_postprocessing_trace();
        expected.extend(inert_pillar_postprocessing_trace());
        for name in ["grass_block", "podzol", "mycelium"] {
            for snowy in ["false", "true"] {
                let state = BlockState {
                    name: format!("minecraft:{name}"),
                    properties: BTreeMap::from([("snowy".into(), snowy.into())]),
                };
                expected.push(format!(
                    "Q {name} {snowy} {} true false",
                    snowy_fluid_barrier(&state)
                ));
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn sulfur_barriers_match_java_water_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["sulfur"],
        );
        let mut expected = water_spread_trace("barrier_sulfur");
        expected.extend(water_spread_trace("barrier_cinnabar"));
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_bubble_column_matches_java() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["bubble_column"],
        );
        let expected: Vec<_> = [
            "bubble_magma",
            "bubble_magma_stack",
            "bubble_magma_near",
            "bubble_magma_both",
            "bubble_magma_spike",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn potent_sulfur_barrier_matches_java_water_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["potent_sulfur_barrier"],
        );
        assert_eq!(actual, water_spread_trace("barrier_potent_sulfur_wet"));
    }

    #[test]
    fn potent_sulfur_neighbor_callbacks_roll_back() {
        assert_eq!(
            water_spread_trace("potent_sulfur_neighbor_guard"),
            ["rolled back"]
        );
    }

    #[test]
    fn generated_bubble_column_rolls_back_unsupported_neighbor() {
        assert_eq!(water_spread_trace("bubble_magma_guard"), ["rolled back"]);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn building_barriers_match_java_water_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["building_barriers"],
        );
        let expected = [
            "oak_planks",
            "deepslate_bricks",
            "light_blue_concrete",
            "white_wool",
            "blue_ice",
        ]
        .into_iter()
        .flat_map(|name| water_spread_trace(&format!("barrier_{name}")))
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn exhausted_generated_lava_disappears_without_scheduling_ticks() {
        for level in 1..=15 {
            let trace = water_spread_trace(&format!("lava_drain_{level}"));
            assert_eq!(trace[1], "state 8,8,8 minecraft:air -");
            assert_eq!(trace.last().unwrap(), "counter 2");
            assert!(
                !trace
                    .iter()
                    .any(|line| line.starts_with("fluid ") || line.starts_with("block "))
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn exhausted_generated_lava_matches_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_drain"],
        );
        let expected = (1..=15)
            .flat_map(|level| water_spread_trace(&format!("lava_drain_{level}")))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_spreads_down_and_sideways_with_dimension_delays() {
        for case in [
            "lava_down_slow",
            "lava_down_fast",
            "lava_sides_slow",
            "lava_sides_fast",
            "lava_rise_slow",
            "lava_rise_fast",
            "lava_convert_off",
            "lava_convert_on",
        ] {
            let trace = water_spread_trace(case);
            if case == "lava_convert_on" {
                assert_eq!(trace[1], "state 8,8,8 minecraft:lava 0");
            } else {
                assert!(
                    trace
                        .iter()
                        .any(|line| line.starts_with("fluid minecraft:flowing_lava ")),
                    "{case}: {trace:?}"
                );
            }
        }
        assert!(water_spread_trace("lava_down_unknown")[0].contains("settings unavailable"));
        assert!(water_spread_trace("lava_down_tagged")[0].contains("water fluid tag"));
        assert!(water_spread_trace("lava_down_empty_tagged")[0].contains("water fluid tag"));
        assert!(
            water_spread_trace("lava_rise_no_random")[0].contains("shared level random stream")
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_spread_matches_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_spread"],
        );
        let expected = [
            "lava_down_slow",
            "lava_down_fast",
            "lava_sides_slow",
            "lava_sides_fast",
            "lava_rise_slow",
            "lava_rise_fast",
            "lava_convert_off",
            "lava_convert_on",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_schedules_falling_neighbors() {
        for block in ["sand", "red_sand", "gravel"] {
            for (case, position) in [
                (format!("lava_down_{block}"), "9,7,8"),
                (format!("lava_drain_{block}"), "8,9,8"),
            ] {
                let trace = water_spread_trace(&case);
                assert!(
                    trace
                        .iter()
                        .any(|line| line == &format!("block minecraft:{block} {position} 2")),
                    "{case}: {trace:?}"
                );
            }
        }
        let trace = water_spread_trace("lava_drain_sand_all");
        assert_eq!(
            trace
                .iter()
                .filter(|line| line.starts_with("block minecraft:sand "))
                .count(),
            6
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_falling_neighbors_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_falling"],
        );
        let mut expected = ["sand", "red_sand", "gravel"]
            .into_iter()
            .flat_map(|block| [format!("lava_down_{block}"), format!("lava_drain_{block}")])
            .flat_map(|case| water_spread_trace(&case))
            .collect::<Vec<_>>();
        expected.extend(water_spread_trace("lava_drain_sand_all"));
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_turns_water_below_to_stone_and_records_fizz() {
        for case in [
            "lava_water_down_slow",
            "lava_water_down_fast",
            "lava_water_down_flow",
            "lava_water_down_adjacent",
        ] {
            let trace = water_spread_trace(case);
            assert_eq!(trace[2], "state 8,7,8 minecraft:stone -", "{case}");
            assert!(trace.iter().any(|line| line == "fizz 8,7,8"), "{case}");
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_water_reaction_matches_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_water_down"],
        );
        let expected = [
            "lava_water_down_slow",
            "lava_water_down_fast",
            "lava_water_down_flow",
            "lava_water_down_adjacent",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_and_water_react_to_neighbors() {
        for (case, expected, position) in [
            ("lava_touch_water", "minecraft:cobblestone", "9,8,8"),
            ("lava_touch_basalt", "minecraft:basalt", "9,8,8"),
            ("lava_touch_basalt_source_tag", "minecraft:basalt", "9,8,8"),
            ("water_touch_lava_source", "minecraft:obsidian", "9,7,8"),
            ("water_touch_lava_flow", "minecraft:cobblestone", "9,7,8"),
            ("water_touch_lava_cascade", "minecraft:obsidian", "9,7,8"),
            ("lava_convert_on_water", "minecraft:obsidian", "8,8,8"),
        ] {
            let trace = water_spread_trace(case);
            assert!(
                trace.iter().any(|line| line.contains(expected)),
                "{case}: {trace:?}"
            );
            assert!(
                trace.iter().any(|line| line == &format!("fizz {position}")),
                "{case}"
            );
        }
        let cascade = water_spread_trace("water_touch_lava_cascade");
        assert_eq!(
            cascade
                .iter()
                .filter(|line| line.starts_with("fizz "))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["fizz 7,7,8", "fizz 9,7,8"]
        );
        assert!(
            water_spread_trace("water_touch_lava_unsupported")[0].contains("unsupported neighbor")
        );
        let untagged_source = water_spread_trace("lava_touch_basalt_flowing_tag");
        assert_eq!(untagged_source[6], "state 9,8,8 minecraft:lava 2");
        assert!(!untagged_source.iter().any(|line| line.starts_with("fizz ")));
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_neighbor_reactions_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_neighbors"],
        );
        let expected = [
            "lava_touch_water",
            "lava_touch_basalt",
            "lava_touch_basalt_source_tag",
            "lava_touch_basalt_flowing_tag",
            "water_touch_lava_source",
            "water_touch_lava_flow",
            "water_touch_lava_cascade",
            "lava_convert_on_water",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_reacts_to_waterlogged_neighbors() {
        for case in [
            "lava_wet_slab_bottom",
            "lava_wet_slab_top",
            "lava_wet_stair",
            "lava_wet_fence",
            "lava_wet_ladder",
            "lava_wet_lichen",
            "lava_wet_leaves",
        ] {
            let trace = water_spread_trace(case);
            assert_eq!(trace[6], "state 9,8,8 minecraft:cobblestone -", "{case}");
            assert!(trace.iter().any(|line| line == "fizz 9,8,8"), "{case}");
            assert!(
                trace
                    .iter()
                    .any(|line| line.starts_with("fluid minecraft:water 9,8,7 ")),
                "{case}"
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_waterlogged_neighbors_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_waterlogged"],
        );
        let expected = [
            "lava_wet_slab_bottom",
            "lava_wet_slab_top",
            "lava_wet_stair",
            "lava_wet_fence",
            "lava_wet_ladder",
            "lava_wet_lichen",
            "lava_wet_leaves",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn generated_lava_spreads_next_to_dry_blocks() {
        for case in [
            "lava_dry_slab_bottom",
            "lava_dry_slab_top",
            "lava_dry_stair",
            "lava_dry_fence",
            "lava_dry_ladder",
            "lava_dry_lichen",
            "lava_dry_leaves",
        ] {
            let trace = water_spread_trace(case);
            assert_eq!(trace[6], "state 9,8,8 minecraft:lava 2", "{case}");
            assert!(
                trace
                    .iter()
                    .any(|line| line.starts_with("wet 9,8,7 ") && line.ends_with(" false")),
                "{case}"
            );
            assert!(
                !trace.iter().any(|line| line.starts_with("fizz ")),
                "{case}"
            );
            if case == "lava_dry_leaves" {
                assert!(
                    trace
                        .iter()
                        .any(|line| line == "block minecraft:oak_leaves 9,8,7 1")
                );
            }
        }
        for (case, block) in [
            ("lava_dry_slab_bottom_target", "minecraft:stone_slab"),
            ("lava_dry_slab_top_target", "minecraft:stone_slab"),
            ("lava_dry_stair_target", "minecraft:oak_stairs"),
            ("lava_dry_fence_target", "minecraft:oak_fence"),
            ("lava_dry_ladder_target", "minecraft:ladder"),
            ("lava_dry_lichen_target", "minecraft:glow_lichen"),
            ("lava_dry_leaves_target", "minecraft:oak_leaves"),
        ] {
            let trace = water_spread_trace(case);
            assert_eq!(trace[6], format!("state 9,8,8 {block} false"), "{case}");
            assert!(
                !trace.iter().any(|line| line.starts_with("fizz ")),
                "{case}"
            );
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_lava_dry_neighbors_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_dry_neighbors"],
        );
        let expected = [
            "lava_dry_slab_bottom",
            "lava_dry_slab_top",
            "lava_dry_stair",
            "lava_dry_fence",
            "lava_dry_ladder",
            "lava_dry_lichen",
            "lava_dry_leaves",
            "lava_dry_slab_bottom_target",
            "lava_dry_slab_top_target",
            "lava_dry_stair_target",
            "lava_dry_fence_target",
            "lava_dry_ladder_target",
            "lava_dry_lichen_target",
            "lava_dry_leaves_target",
        ]
        .into_iter()
        .flat_map(water_spread_trace)
        .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn exhausted_generated_lava_updates_shaped_neighbors() {
        for wet in ["dry", "wet"] {
            for block in [
                "slab_bottom",
                "slab_top",
                "stair",
                "fence",
                "ladder",
                "lichen",
                "leaves",
            ] {
                let case = format!("lava_{wet}_{block}_drain");
                let trace = water_spread_trace(&case);
                assert_eq!(trace[1], "state 8,8,8 minecraft:air -", "{case}");
                if wet == "wet" {
                    assert!(
                        trace
                            .iter()
                            .any(|line| line == "fluid minecraft:water 9,8,8 5"),
                        "{case}: {trace:?}"
                    );
                }
                if block == "leaves" {
                    assert!(
                        trace
                            .iter()
                            .any(|line| line == "block minecraft:oak_leaves 9,8,8 1"),
                        "{case}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn exhausted_generated_lava_shaped_neighbors_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_drain_shapes"],
        );
        let expected = ["dry", "wet"]
            .into_iter()
            .flat_map(|wet| {
                [
                    "slab_bottom",
                    "slab_top",
                    "stair",
                    "fence",
                    "ladder",
                    "lichen",
                    "leaves",
                ]
                .map(move |block| format!("lava_{wet}_{block}_drain"))
            })
            .flat_map(|case| water_spread_trace(&case))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn exhausted_generated_lava_updates_neighboring_liquids() {
        for direction in ["west", "east", "north", "south", "below", "above"] {
            for amount in ["source", "flow"] {
                for suffix in ["", "_unconfigured"] {
                    let case = format!("lava_drain_liquid_water_{direction}_{amount}{suffix}");
                    let trace = water_spread_trace(&case);
                    assert_eq!(trace[1], "state 8,8,8 minecraft:air -", "{case}");
                    assert!(
                        trace
                            .iter()
                            .any(|line| line.starts_with("fluid minecraft:")),
                        "{case}: {trace:?}"
                    );
                }
            }
        }
        assert!(
            water_spread_trace("lava_drain_liquid_lava_below_source_unconfigured")[0]
                .contains("generated lava settings unavailable")
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn exhausted_generated_lava_liquid_neighbors_match_java_postprocessing() {
        let actual = java_results_with_args(
            "GeneratedWaterSpreadPostprocessingOracle",
            include_str!("../../tests/java/GeneratedWaterSpreadPostprocessingOracle.java"),
            &["lava_drain_liquids"],
        );
        let mut expected = Vec::new();
        for direction in ["west", "east", "north", "south", "below", "above"] {
            for amount in ["source", "flow"] {
                for suffix in ["", "_unconfigured"] {
                    expected.extend(water_spread_trace(&format!(
                        "lava_drain_liquid_water_{direction}_{amount}{suffix}"
                    )));
                }
            }
        }
        for amount in ["source", "flow"] {
            expected.extend(water_spread_trace(&format!(
                "lava_drain_liquid_lava_below_{amount}"
            )));
        }
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_falling_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedFallingPostprocessingOracle",
            include_str!("../../tests/java/GeneratedFallingPostprocessingOracle.java"),
        );
        assert_eq!(actual, result_trace(1));
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn generated_mushroom_postprocessing_matches_java() {
        let actual = java_results(
            "GeneratedMushroomPostprocessingOracle",
            include_str!("../../tests/java/GeneratedMushroomPostprocessingOracle.java"),
        );
        let mut expected = Vec::new();
        for mushroom in ["brown_mushroom", "red_mushroom"] {
            for support in [
                "stone",
                "dirt",
                "grass_block",
                "podzol",
                "mycelium",
                "crimson_nylium",
                "warped_nylium",
                "water",
                "air",
                "chest",
                "spawner",
                "deepslate",
            ] {
                for tagged in [false, true] {
                    for brightness in [0, 12, 13, 15] {
                        expected.push(mushroom_case(mushroom, support, tagged, brightness));
                    }
                }
            }
        }
        assert_eq!(actual, expected);
    }
}
