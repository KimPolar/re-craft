//! Ordered lookup for entities observed by Java's `EntityLookup`.
//!
//! The owner must supply the actual tracking-start and tracking-stop events.
//! Loading an entity record alone does not establish that it is visible.

use std::{collections::HashMap, sync::Arc};

/// UUID in the same four-int representation used by entity NBT.
pub type EntityUuid = [i32; 4];

/// The identity and caller-owned handle recorded at a tracking event.
pub struct TrackedEntity<T> {
    id: i32,
    uuid: EntityUuid,
    value: T,
}

impl<T> TrackedEntity<T> {
    pub fn id(&self) -> i32 {
        self.id
    }

    pub fn uuid(&self) -> EntityUuid {
        self.uuid
    }

    pub fn value(&self) -> &T {
        &self.value
    }
}

struct Node<T> {
    entity: Arc<TrackedEntity<T>>,
    previous: Option<usize>,
    next: Option<usize>,
}

/// Java's ID map iterates in tracking-start order. Its UUID map is separate;
/// an ID collision replaces the ID entry without removing the older UUID.
/// Both maps retain handles, not copies of the entity's mutable state.
pub struct EntityLookup<T> {
    by_id: HashMap<i32, usize>,
    by_uuid: HashMap<EntityUuid, Arc<TrackedEntity<T>>>,
    nodes: Vec<Option<Node<T>>>,
    free: Vec<usize>,
    first: Option<usize>,
    last: Option<usize>,
}

impl<T> Default for EntityLookup<T> {
    fn default() -> Self {
        Self {
            by_id: HashMap::new(),
            by_uuid: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            first: None,
            last: None,
        }
    }
}

impl<T> EntityLookup<T> {
    /// Add a tracking event; return false if Java would reject its UUID.
    /// The caller's handle must continue to resolve the live entity state.
    pub fn add(&mut self, id: i32, uuid: EntityUuid, value: T) -> bool {
        if self.by_uuid.contains_key(&uuid) {
            return false;
        }
        let entity = Arc::new(TrackedEntity { id, uuid, value });
        self.by_uuid.insert(uuid, Arc::clone(&entity));
        if let Some(&index) = self.by_id.get(&id) {
            self.nodes[index].as_mut().expect("indexed node").entity = entity;
            return true;
        }

        let node = Node {
            entity,
            previous: self.last,
            next: None,
        };
        let index = if let Some(index) = self.free.pop() {
            self.nodes[index] = Some(node);
            index
        } else {
            self.nodes.push(Some(node));
            self.nodes.len() - 1
        };
        if let Some(last) = self.last {
            self.nodes[last].as_mut().expect("last node").next = Some(index);
        } else {
            self.first = Some(index);
        }
        self.last = Some(index);
        self.by_id.insert(id, index);
        true
    }

    /// Remove the given UUID and ID independently, as Java does. Ordinarily
    /// both belong to the entity whose tracking has stopped.
    pub fn remove(&mut self, id: i32, uuid: EntityUuid) {
        self.by_uuid.remove(&uuid);
        let Some(index) = self.by_id.remove(&id) else {
            return;
        };
        let node = self.nodes[index].take().expect("indexed node");
        if let Some(previous) = node.previous {
            self.nodes[previous].as_mut().expect("previous node").next = node.next;
        } else {
            self.first = node.next;
        }
        if let Some(next) = node.next {
            self.nodes[next].as_mut().expect("next node").previous = node.previous;
        } else {
            self.last = node.previous;
        }
        self.free.push(index);
    }

    pub fn by_id(&self, id: i32) -> Option<&TrackedEntity<T>> {
        let &index = self.by_id.get(&id)?;
        Some(&self.nodes[index].as_ref().expect("indexed node").entity)
    }

    pub fn by_uuid(&self, uuid: EntityUuid) -> Option<&TrackedEntity<T>> {
        self.by_uuid.get(&uuid).map(Arc::as_ref)
    }

    /// Java's count is the UUID-map size, including any stale ID-collision
    /// entries. It can differ from the length of the ID-ordered iterator.
    pub fn len(&self) -> usize {
        self.by_uuid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_uuid.is_empty()
    }

    /// Iterate the current ID entries in tracking-start order.
    pub fn iter(&self) -> impl Iterator<Item = &TrackedEntity<T>> {
        let mut next = self.first;
        std::iter::from_fn(move || {
            let node = self.nodes[next?].as_ref().expect("linked node");
            next = node.next;
            Some(node.entity.as_ref())
        })
    }
}

#[cfg(test)]
#[path = "entity_lookup_tests.rs"]
mod tests;
