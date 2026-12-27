//! Activate the supported saved entity types in their recorded chunk order.

use super::*;
use native_persistence::nbt::Tag;

pub(super) enum PreparedSavedEntity {
    Item(crate::items::PreparedSavedItem),
    Orb(crate::orbs::PreparedSavedOrb),
    Falling(FallingSand),
}

impl LoadedSession {
    pub(super) fn collect_saved_items<T>(
        &self,
        pos: ChunkPos,
        mut map: impl FnMut(usize, crate::saved_item::SavedItemState) -> T,
    ) -> anyhow::Result<Option<Vec<T>>> {
        let chunk = match self.entity_chunks.get(&pos) {
            Some(SavedEntityData::Empty) => return Ok(Some(Vec::new())),
            Some(SavedEntityData::Present(chunk)) => chunk,
            Some(SavedEntityData::Unavailable) | None => return Ok(None),
        };
        let mut seen = BTreeSet::new();
        let mut items = Vec::new();
        for (index, entity) in chunk.entities().iter().enumerate() {
            if let Some(item) = crate::saved_item::read(entity)? {
                if let Some(uuid) = item.uuid {
                    anyhow::ensure!(
                        seen.insert(uuid),
                        "duplicate saved item UUID in entity chunk"
                    );
                }
                items.push(map(index, item));
            }
        }
        Ok(Some(items))
    }

    fn needs_saved_entity_activation(&self, pos: ChunkPos) -> bool {
        (!self.item_chunks_seen.contains(&pos)
            || !self.orb_chunks_seen.contains(&pos)
            || !self.falling_chunks_seen.contains(&pos))
            && matches!(
                self.entity_chunks.get(&pos),
                Some(SavedEntityData::Empty | SavedEntityData::Present(_))
            )
    }

    pub(super) fn note_entity_chunk_ready(&mut self, pos: ChunkPos) {
        if self.needs_saved_entity_activation(pos) && self.pending_entity_activation_set.insert(pos)
        {
            self.pending_entity_activation.push_back(pos);
        }
    }

    /// Construct represented kinds in input-chunk and entity-list order.
    /// Registration occurs at the end of the active server tick. The actual
    /// asynchronous deserializer and holder events are still separate;
    /// unrepresented kinds and passengers do not consume IDs here.
    pub(super) fn activate_saved_entities(&mut self) {
        let mut queued = std::mem::take(&mut self.pending_entity_activation);
        self.pending_entity_activation_set.clear();
        while let Some(pos) = queued.pop_front() {
            if self.world.chunks.contains_key(&pos) {
                if self.needs_saved_entity_activation(pos) {
                    self.activate_saved_entity_chunk(pos);
                }
            } else if self.parked_chunks.contains_key(&pos) {
                self.note_entity_chunk_ready(pos);
            }
        }
        // Some internal callers install prepared data directly; keep those
        // safe even if they have not supplied a recorded load order yet.
        let pending: Vec<_> = self
            .world
            .chunks
            .keys()
            .copied()
            .filter(|pos| self.needs_saved_entity_activation(*pos))
            .collect();
        for pos in pending {
            self.activate_saved_entity_chunk(pos);
        }
        if !self.advancing_tick {
            self.publish_pending_saved_entities();
        }
    }

    pub(super) fn publish_pending_saved_entities(&mut self) {
        let mut orbs_changed = false;
        while let Some(entity) = self.prepared_saved_entities.pop_front() {
            match entity {
                PreparedSavedEntity::Item(item) => self.dropped_items.publish_saved(item),
                PreparedSavedEntity::Orb(orb) => {
                    self.experience_orbs.publish_saved(orb);
                    orbs_changed = true;
                }
                PreparedSavedEntity::Falling(falling) => self.falling_sand.push(falling),
            }
        }
        if orbs_changed {
            self.experience_orbs.finish_publishing_saved();
        }
    }

    pub(super) fn reject_pending_saved_entities(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.prepared_saved_entities.is_empty(),
            "saved entities are awaiting registration at the end of the tick"
        );
        Ok(())
    }

    fn activate_saved_entity_chunk(&mut self, pos: ChunkPos) {
        let mut items = if self.item_chunks_seen.insert(pos) {
            match self.collect_saved_items(pos, |index, item| (index, item)) {
                Ok(Some(items)) => {
                    if let Some(uuid) = items
                        .iter()
                        .filter_map(|(_, item)| item.uuid)
                        .find(|uuid| self.saved_item_uuids.contains_key(uuid))
                    {
                        self.stream_errors.push(format!(
                            "duplicate saved item UUID {uuid:?} in chunk {}, {}",
                            pos.x, pos.z
                        ));
                        None
                    } else {
                        Some(VecDeque::from(items))
                    }
                }
                Ok(None) => None,
                Err(error) => {
                    self.stream_errors.push(format!(
                        "saved items in chunk {}, {}: {error:#}",
                        pos.x, pos.z
                    ));
                    None
                }
            }
        } else {
            None
        };
        let orbs = self.orb_chunks_seen.insert(pos);
        let falling = self.falling_chunks_seen.insert(pos);
        let Some(SavedEntityData::Present(chunk)) = self.entity_chunks.get(&pos) else {
            return;
        };
        let chunk = Arc::clone(chunk);
        for (index, entity) in chunk.entities().iter().enumerate() {
            if let Some(items) = &mut items
                && items.front().is_some_and(|(next, _)| *next == index)
            {
                let (_, item) = items.pop_front().expect("front was checked");
                if let Some(uuid) = item.uuid {
                    self.saved_item_uuids.insert(uuid, pos);
                }
                let item = self.dropped_items.prepare_saved(item);
                self.prepared_saved_entities
                    .push_back(PreparedSavedEntity::Item(item));
            }
            if orbs {
                self.activate_saved_orb(pos, entity);
            }
            if falling {
                self.activate_saved_falling_block(pos, entity);
            }
        }
        debug_assert!(items.is_none_or(|items| items.is_empty()));
    }

    fn activate_saved_orb(&mut self, pos: ChunkPos, entity: &Tag) {
        let saved = match crate::saved_orb::read(entity) {
            Ok(Some(saved)) => saved,
            Ok(None) => return,
            Err(error) => {
                self.stream_errors.push(format!(
                    "saved experience orb in chunk {}, {}: {error:#}",
                    pos.x, pos.z
                ));
                return;
            }
        };
        if entity.get("Passengers").is_some() {
            self.stream_errors.push(format!(
                "saved experience orb has unsupported passengers in chunk {}, {}",
                pos.x, pos.z
            ));
            return;
        }
        if let Some(uuid) = saved.uuid {
            if self.saved_orb_uuids.contains_key(&uuid) {
                self.stream_errors.push(format!(
                    "duplicate saved experience-orb UUID {uuid:?} in chunk {}, {}",
                    pos.x, pos.z
                ));
                return;
            }
            self.saved_orb_uuids.insert(uuid, pos);
        }
        let orb = self.experience_orbs.prepare_saved(saved);
        self.prepared_saved_entities
            .push_back(PreparedSavedEntity::Orb(orb));
    }

    fn activate_saved_falling_block(&mut self, pos: ChunkPos, entity: &Tag) {
        let saved = match crate::saved_falling_block::read(entity) {
            Ok(Some(saved)) => saved,
            Ok(None) => return,
            Err(error) => {
                self.stream_errors.push(format!(
                    "saved falling block in chunk {}, {}: {error:#}",
                    pos.x, pos.z
                ));
                return;
            }
        };
        if matches!(
            saved.block.name.as_str(),
            "minecraft:pointed_dripstone" | "minecraft:sulfur_spike"
        ) {
            self.unresolved_stalactite_lifecycle = true;
        }
        if FallingKind::from_id(&saved.block.name).is_some_and(FallingKind::is_brushable) {
            self.unresolved_brushable_lifecycle = true;
            self.stream_errors.push(format!(
                "unsupported saved brushable falling block in chunk {}, {}",
                pos.x, pos.z
            ));
            return;
        }
        if entity.get("TileEntityData").is_some() || entity.get("Passengers").is_some() {
            self.stream_errors.push(format!(
                "unsupported saved falling block in chunk {}, {}",
                pos.x, pos.z
            ));
            return;
        }
        let (kind, stalactite) = if let Some(kind) = FallingKind::from_id(&saved.block.name) {
            if !saved.block.properties.is_empty() || saved.hurt_entities.unwrap_or(false) {
                self.stream_errors.push(format!(
                    "unsupported saved falling block in chunk {}, {}",
                    pos.x, pos.z
                ));
                return;
            }
            (kind, None)
        } else {
            let kind = match saved.block.name.as_str() {
                "minecraft:pointed_dripstone" => FallingKind::PointedDripstone,
                "minecraft:sulfur_spike" => FallingKind::SulfurSpike,
                _ => {
                    self.stream_errors.push(format!(
                        "unsupported falling block {} in chunk {}, {}",
                        saved.block.name, pos.x, pos.z
                    ));
                    return;
                }
            };
            // A missing flag depends on the active anvil tag.
            let Some(hurts) = saved.hurt_entities else {
                self.stream_errors.push(format!(
                    "saved falling speleothem has unresolved damage in chunk {}, {}",
                    pos.x, pos.z
                ));
                return;
            };
            let Some(body) = crate::falling_block::FallingStalactite::from_saved(
                &saved.block,
                hurts,
                saved.fall_damage,
                saved.position.floor().as_ivec3(),
            ) else {
                self.stream_errors.push(format!(
                    "unsupported saved falling speleothem in chunk {}, {}",
                    pos.x, pos.z
                ));
                return;
            };
            (kind, Some(body))
        };
        if let Some(uuid) = saved.uuid {
            if self.saved_falling_uuids.contains_key(&uuid) {
                self.stream_errors.push(format!(
                    "duplicate saved falling-block UUID {uuid:?} in chunk {}, {}",
                    pos.x, pos.z
                ));
                return;
            }
            self.saved_falling_uuids.insert(uuid, pos);
        }
        self.entity_ids.allocate();
        self.prepared_saved_entities
            .push_back(PreparedSavedEntity::Falling(FallingSand {
                motion: crate::falling_block::AirborneMotion {
                    position: saved.position,
                    velocity: saved.velocity,
                    age: saved.time,
                    no_gravity: saved.no_gravity,
                },
                previous: saved.position,
                fall_distance: saved.fall_distance,
                fall_distance_verified: true,
                impact_distance_verified: true,
                stalactite,
                kind,
                drop_item: saved.drop_item,
                cancel_drop: saved.cancel_drop,
                on_ground: saved.on_ground,
                source: Some(saved.source),
                created: None,
            }));
    }
}
