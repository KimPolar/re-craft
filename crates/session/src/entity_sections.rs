//! Entity-section visibility and lifecycle ordering for a single dimension.
//!
//! The owner must deliver actual holder visibility changes and loaded or
//! created entities in executor order. This module does not load, save, tick,
//! or simulate entities; it maintains the lookup those operations observe.

use std::collections::{BTreeMap, HashMap};

use native_world::loaded::{BlockPosition, ChunkPos};

use crate::{
    chunk_visibility::EntityVisibility,
    entity_lookup::{EntityLookup, EntityUuid},
};

const XZ_MASK: u64 = (1 << 22) - 1;
const Y_MASK: u64 = (1 << 20) - 1;
const LAST_POSITIVE_COLUMN: u64 = (i64::MAX as u64) & !Y_MASK;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SectionKey {
    column: u64,
    y: u32,
}

impl SectionKey {
    fn from_block(position: BlockPosition) -> Self {
        Self {
            column: column(position.x >> 4, position.z >> 4),
            y: ((position.y >> 4) as u32) & Y_MASK as u32,
        }
    }

    fn chunk(self) -> (i32, i32) {
        let packed = self.column as i64;
        (
            (packed >> 42) as i32,
            (packed.wrapping_shl(22) >> 42) as i32,
        )
    }
}

fn column(x: i32, z: i32) -> u64 {
    (((x as u64) & XZ_MASK) << 42) | (((z as u64) & XZ_MASK) << 20)
}

fn accessible(status: EntityVisibility) -> bool {
    status != EntityVisibility::Hidden
}

fn ticking(status: EntityVisibility) -> bool {
    status == EntityVisibility::Ticking
}

fn effective(always_ticking: bool, status: EntityVisibility) -> EntityVisibility {
    if always_ticking {
        EntityVisibility::Ticking
    } else {
        status
    }
}

/// Whether Java calls `onCreated` when this entity enters the manager.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityOrigin {
    Created,
    Loaded,
}

pub struct NewEntity<T> {
    pub id: i32,
    pub uuid: EntityUuid,
    pub block_position: BlockPosition,
    pub always_ticking: bool,
    pub origin: EntityOrigin,
    /// A handle or live state owned by the caller.
    pub value: T,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityEventKind {
    Created,
    Destroyed,
    TrackingStart,
    TrackingEnd,
    TickingStart,
    TickingEnd,
    SectionChange,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntityEvent {
    pub id: i32,
    pub uuid: EntityUuid,
    pub kind: EntityEventKind,
}

struct Entity<T> {
    id: i32,
    uuid: EntityUuid,
    section: SectionKey,
    always_ticking: bool,
    value: T,
}

struct Section {
    status: EntityVisibility,
    entities: Vec<EntityUuid>,
}

/// Tracks Java's known entities, their section membership, and the ordered
/// lookup of visible entities. Events are emitted synchronously and in order.
pub struct EntitySections<T> {
    entities: HashMap<EntityUuid, Entity<T>>,
    sections: HashMap<u64, BTreeMap<u32, Section>>,
    chunk_visibility: HashMap<(i32, i32), EntityVisibility>,
    visible: EntityLookup<EntityUuid>,
}

impl<T> Default for EntitySections<T> {
    fn default() -> Self {
        Self {
            entities: HashMap::new(),
            sections: HashMap::new(),
            chunk_visibility: HashMap::new(),
            visible: EntityLookup::default(),
        }
    }
}

impl<T> EntitySections<T> {
    pub fn visible(&self) -> &EntityLookup<EntityUuid> {
        &self.visible
    }

    pub fn entity(&self, uuid: EntityUuid) -> Option<&T> {
        self.entities.get(&uuid).map(|entity| &entity.value)
    }

    pub fn entity_mut(&mut self, uuid: EntityUuid) -> Option<&mut T> {
        self.entities.get_mut(&uuid).map(|entity| &mut entity.value)
    }

    pub fn is_known(&self, uuid: EntityUuid) -> bool {
        self.entities.contains_key(&uuid)
    }

    pub fn chunk_visibility(&self, position: ChunkPos) -> EntityVisibility {
        self.chunk_visibility
            .get(&(position.x, position.z))
            .copied()
            .unwrap_or(EntityVisibility::Hidden)
    }

    /// Add one entity from an actual load or creation event. A duplicate UUID
    /// is rejected before a section or callback is changed.
    pub fn add(&mut self, new: NewEntity<T>, mut emit: impl FnMut(EntityEvent)) -> bool {
        if self.entities.contains_key(&new.uuid) {
            return false;
        }
        let key = SectionKey::from_block(new.block_position);
        let initial = self
            .chunk_visibility
            .get(&key.chunk())
            .copied()
            .unwrap_or(EntityVisibility::Hidden);
        let section = self
            .sections
            .entry(key.column)
            .or_default()
            .entry(key.y)
            .or_insert_with(|| Section {
                status: initial,
                entities: Vec::new(),
            });
        section.entities.push(new.uuid);
        let status = effective(new.always_ticking, section.status);
        let entity = Entity {
            id: new.id,
            uuid: new.uuid,
            section: key,
            always_ticking: new.always_ticking,
            value: new.value,
        };
        if new.origin == EntityOrigin::Created {
            notify(&entity, EntityEventKind::Created, &mut emit);
        }
        if accessible(status) {
            start_tracking(&mut self.visible, &entity, &mut emit);
        }
        if ticking(status) {
            notify(&entity, EntityEventKind::TickingStart, &mut emit);
        }
        self.entities.insert(entity.uuid, entity);
        true
    }

    /// Update one real chunk-status notification. The caller remains
    /// responsible for queuing its entity-region load or unload.
    /// Java's packed-section range overflows for one column; reject that
    /// notification instead of publishing an unverified state.
    pub fn set_chunk_visibility(
        &mut self,
        position: ChunkPos,
        status: EntityVisibility,
        mut emit: impl FnMut(EntityEvent),
    ) -> Result<(), SectionRangeOverflow> {
        let key = column(position.x, position.z);
        if key == LAST_POSITIVE_COLUMN {
            return Err(SectionRangeOverflow);
        }
        if status == EntityVisibility::Hidden {
            self.chunk_visibility.remove(&(position.x, position.z));
        } else {
            self.chunk_visibility
                .insert((position.x, position.z), status);
        }
        let Some(sections) = self.sections.get_mut(&key) else {
            return Ok(());
        };
        // Packed Y is unsigned within this column: nonnegative section Ys
        // precede negative Ys. EntitySection retains insertion order within Y.
        for section in sections.values_mut() {
            let before = std::mem::replace(&mut section.status, status);
            if ticking(before) && !ticking(status) {
                for uuid in &section.entities {
                    let entity = &self.entities[uuid];
                    if !entity.always_ticking {
                        notify(entity, EntityEventKind::TickingEnd, &mut emit);
                    }
                }
            }
            if accessible(before) != accessible(status) {
                for uuid in &section.entities {
                    let entity = &self.entities[uuid];
                    if !entity.always_ticking {
                        if accessible(status) {
                            start_tracking(&mut self.visible, entity, &mut emit);
                        } else {
                            stop_tracking(&mut self.visible, entity, &mut emit);
                        }
                    }
                }
            }
            if !ticking(before) && ticking(status) {
                for uuid in &section.entities {
                    let entity = &self.entities[uuid];
                    if !entity.always_ticking {
                        notify(entity, EntityEventKind::TickingStart, &mut emit);
                    }
                }
            }
        }
        Ok(())
    }

    /// Move after the entity's block position has changed. A move within the
    /// same packed section does not produce section or visibility events.
    pub fn move_entity(
        &mut self,
        uuid: EntityUuid,
        position: BlockPosition,
        mut emit: impl FnMut(EntityEvent),
    ) -> Result<(), UnknownEntity> {
        let old = self.entities.get(&uuid).ok_or(UnknownEntity)?.section;
        let next = SectionKey::from_block(position);
        if old == next {
            return Ok(());
        }
        let before = self.remove_from_section(old, uuid);
        let initial = self
            .chunk_visibility
            .get(&next.chunk())
            .copied()
            .unwrap_or(EntityVisibility::Hidden);
        let section = self
            .sections
            .entry(next.column)
            .or_default()
            .entry(next.y)
            .or_insert_with(|| Section {
                status: initial,
                entities: Vec::new(),
            });
        section.entities.push(uuid);
        let after = section.status;
        let entity = self.entities.get_mut(&uuid).expect("entity was checked");
        entity.section = next;
        let before = effective(entity.always_ticking, before);
        let after = effective(entity.always_ticking, after);
        if before != after {
            if accessible(before) && !accessible(after) {
                stop_tracking(&mut self.visible, entity, &mut emit);
            } else if !accessible(before) && accessible(after) {
                start_tracking(&mut self.visible, entity, &mut emit);
            }
            if ticking(before) && !ticking(after) {
                notify(entity, EntityEventKind::TickingEnd, &mut emit);
            } else if !ticking(before) && ticking(after) {
                notify(entity, EntityEventKind::TickingStart, &mut emit);
            }
        }
        if accessible(after) {
            notify(entity, EntityEventKind::SectionChange, &mut emit);
        }
        Ok(())
    }

    /// Remove an entity after its actual removal event. `destroyed` matches
    /// Java's removal-reason flag; unloading is not destruction.
    pub fn remove(
        &mut self,
        uuid: EntityUuid,
        destroyed: bool,
        mut emit: impl FnMut(EntityEvent),
    ) -> Result<T, UnknownEntity> {
        let entity = self.entities.remove(&uuid).ok_or(UnknownEntity)?;
        let status = effective(
            entity.always_ticking,
            self.remove_from_section(entity.section, uuid),
        );
        if ticking(status) {
            notify(&entity, EntityEventKind::TickingEnd, &mut emit);
        }
        if accessible(status) {
            stop_tracking(&mut self.visible, &entity, &mut emit);
        }
        if destroyed {
            notify(&entity, EntityEventKind::Destroyed, &mut emit);
        }
        Ok(entity.value)
    }

    /// Record a changed `isAlwaysTicking` result. Like Java, changing the
    /// property itself does not synthesize a visibility transition.
    pub fn set_always_ticking(
        &mut self,
        uuid: EntityUuid,
        value: bool,
    ) -> Result<(), UnknownEntity> {
        self.entities
            .get_mut(&uuid)
            .ok_or(UnknownEntity)?
            .always_ticking = value;
        Ok(())
    }

    fn remove_from_section(&mut self, key: SectionKey, uuid: EntityUuid) -> EntityVisibility {
        let column = self.sections.get_mut(&key.column).expect("entity column");
        let section = column.get_mut(&key.y).expect("entity section");
        let index = section
            .entities
            .iter()
            .position(|entry| *entry == uuid)
            .expect("section entity");
        section.entities.remove(index);
        let status = section.status;
        if section.entities.is_empty() {
            column.remove(&key.y);
        }
        if column.is_empty() {
            self.sections.remove(&key.column);
        }
        status
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownEntity;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SectionRangeOverflow;

impl std::fmt::Display for UnknownEntity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("entity is not present in the section manager")
    }
}

impl std::error::Error for UnknownEntity {}

impl std::fmt::Display for SectionRangeOverflow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Java's packed entity-section range overflows")
    }
}

impl std::error::Error for SectionRangeOverflow {}

fn notify<T>(entity: &Entity<T>, kind: EntityEventKind, emit: &mut impl FnMut(EntityEvent)) {
    emit(EntityEvent {
        id: entity.id,
        uuid: entity.uuid,
        kind,
    });
}

fn start_tracking<T>(
    visible: &mut EntityLookup<EntityUuid>,
    entity: &Entity<T>,
    emit: &mut impl FnMut(EntityEvent),
) {
    visible.add(entity.id, entity.uuid, entity.uuid);
    notify(entity, EntityEventKind::TrackingStart, emit);
}

fn stop_tracking<T>(
    visible: &mut EntityLookup<EntityUuid>,
    entity: &Entity<T>,
    emit: &mut impl FnMut(EntityEvent),
) {
    notify(entity, EntityEventKind::TrackingEnd, emit);
    visible.remove(entity.id, entity.uuid);
}

#[cfg(test)]
#[path = "entity_sections_tests.rs"]
mod tests;
