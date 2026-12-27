//! Runtime entity IDs shared by the represented entities of a local session.
//!
//! Java 26.3 increments a server-wide atomic counter at construction, rejects
//! zero, and retries IDs in that level's tracked-entity map. The session does
//! not yet model every constructor or the complete tracking map, so this
//! counter alone does not establish vanilla-equivalent identity ordering.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI32, Ordering},
};

#[derive(Clone, Default)]
pub(crate) struct EntityIds(Arc<Counter>);

#[derive(Default)]
struct Counter {
    last: AtomicI32,
    wrapped: AtomicBool,
}

impl EntityIds {
    /// Allocate without a complete tracked-entity map. Before counter wrap,
    /// IDs allocated by this counter cannot collide with one another.
    pub(crate) fn allocate(&self) -> i32 {
        self.allocate_avoiding(|_| false)
    }

    /// Match ServerLevel.getNextEntityId when supplied that level's actual
    /// ChunkMap tracking predicate, not a UUID or saved-entity inventory.
    fn allocate_avoiding(&self, mut tracked: impl FnMut(i32) -> bool) -> i32 {
        loop {
            let id = self.0.last.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
            if id == 0 {
                self.0.wrapped.store(true, Ordering::SeqCst);
            } else if !tracked(id) {
                return id;
            }
        }
    }

    pub(crate) fn wrapped(&self) -> bool {
        self.0.wrapped.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn with_last(last: i32) -> Self {
        Self(Arc::new(Counter {
            last: AtomicI32::new(last),
            wrapped: AtomicBool::new(false),
        }))
    }

    #[cfg(test)]
    pub(crate) fn last(&self) -> i32 {
        self.0.last.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
#[path = "entity_ids_tests.rs"]
mod tests;
