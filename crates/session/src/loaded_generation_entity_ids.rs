//! Identity inventory for the entities currently represented by a session.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{entity_identity::EntityIdentityIndex, world::SavedEntityChunk};
use native_world::loaded::ChunkPos;

use super::{LoadedSession, SavedEntityData};

/// UUIDs represented by the observed player, entity sidecars, and tracked
/// item, orb and falling-block drafts. This is not a complete world inventory
/// and does not prove source equivalence, scheduling, or permission to save.
pub struct TrackedGenerationEntityIdentities {
    session: Arc<()>,
    player: [i32; 4],
    chunks: BTreeMap<ChunkPos, BTreeSet<[i32; 4]>>,
    ids: BTreeSet<[i32; 4]>,
}

impl TrackedGenerationEntityIdentities {
    pub fn ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.ids
    }

    pub fn player_uuid(&self) -> [i32; 4] {
        self.player
    }

    /// Identities grouped by the entity-region document that owns them.
    pub fn chunks(&self) -> &BTreeMap<ChunkPos, BTreeSet<[i32; 4]>> {
        &self.chunks
    }
}

impl LoadedSession {
    /// Capture represented entity identities at this session instant. Pending
    /// chunk inputs, unavailable sidecars and uncoordinated tracked changes
    /// are rejected instead of being treated as empty.
    pub fn capture_tracked_generation_entity_identities(
        &self,
    ) -> Result<TrackedGenerationEntityIdentities> {
        ensure!(self.incoming.is_empty(), "entity chunk inputs are pending");
        let player = self.player_uuid.context("player UUID is unavailable")?;
        for pos in self.world.chunks.keys().chain(self.parked_chunks.keys()) {
            ensure!(
                self.entity_chunks.contains_key(pos),
                "resident entity chunk is unavailable at {pos:?}"
            );
        }
        let drafts = self.draft_tracked_entity_chunks()?;
        ensure!(
            drafts
                .keys()
                .all(|pos| self.entity_chunks.contains_key(pos)),
            "tracked entity draft has no source chunk"
        );
        let mut index = EntityIdentityIndex::default();
        let mut chunks = BTreeMap::new();
        for (&pos, data) in &self.entity_chunks {
            let expected = native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
            let draft = drafts.get(&pos);
            let source = match data {
                SavedEntityData::Empty => None,
                SavedEntityData::Unavailable => {
                    anyhow::bail!("entity chunk is unavailable at {pos:?}")
                }
                SavedEntityData::Present(chunk) => {
                    ensure!(chunk.position == expected, "entity chunk position differs");
                    if draft.is_some() {
                        SavedEntityChunk::validate_document(&chunk.document, expected)?;
                    }
                    Some(chunk.document.as_ref())
                }
            };
            let document = draft.map(|draft| draft.document()).or(source);
            let ids = if let Some(document) = document {
                SavedEntityChunk::validate_document(document, expected)?;
                index.add_disjoint_document_ids(document, "Entities")?
            } else {
                BTreeSet::new()
            };
            chunks.insert(pos, ids);
        }
        index.reserve(player)?;
        Ok(TrackedGenerationEntityIdentities {
            session: Arc::clone(&self.generation_identity),
            player,
            chunks,
            ids: index.ids().collect(),
        })
    }

    /// Recheck the represented UUID set on the simulation thread. Separate
    /// guards must still validate entity source records and unobserved types.
    pub fn verify_tracked_generation_entity_identities(
        &self,
        captured: &TrackedGenerationEntityIdentities,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.generation_identity, &captured.session),
            "entity identities belong to another session"
        );
        let current = self.capture_tracked_generation_entity_identities()?;
        ensure!(
            current.player == captured.player && current.chunks == captured.chunks,
            "tracked entity identities changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_persistence::nbt::{Tag, TagType};

    fn entity(uuid: [i32; 4], passengers: Vec<Tag>) -> Tag {
        Tag::Compound(vec![
            ("id".into(), Tag::String("minecraft:pig".into())),
            ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            (
                "Passengers".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: passengers,
                },
            ),
        ])
    }

    #[test]
    fn identities_cover_sidecars_passengers_and_player_and_are_rechecked() -> Result<()> {
        let mut session = super::super::tests::session();
        let other = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        let player = [1, 2, 3, 4];
        let parent = [5, 6, 7, 8];
        let passenger = [9, 10, 11, 12];
        let extra = [13, 14, 15, 16];
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        session.set_player_uuid(Some(player));
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        session.set_initial_entity_chunk(
            home,
            SavedEntityData::from_generated(
                home,
                &[entity(parent, vec![entity(passenger, vec![])])],
            )?,
        )?;
        let capture = session.capture_tracked_generation_entity_identities()?;
        assert_eq!(capture.ids(), &BTreeSet::from([player, parent, passenger]));
        assert_eq!(capture.player_uuid(), player);
        assert_eq!(capture.chunks()[&home], BTreeSet::from([parent, passenger]));
        let home_data = session.entity_chunks[&home].clone();
        session.verify_tracked_generation_entity_identities(&capture)?;
        assert!(
            other
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );

        let distant = ChunkPos {
            x: home.x + 1,
            z: home.z,
        };
        let mut parked = (**session.world.chunks.get(&home).unwrap()).clone();
        parked.position = distant;
        session.parked_chunks.insert(distant, Arc::new(parked));
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        session.entity_chunks.insert(
            distant,
            SavedEntityData::from_generated(distant, &[entity(passenger, vec![])])?,
        );
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        session.entity_chunks.insert(
            distant,
            SavedEntityData::from_generated(distant, &[entity(extra, vec![])])?,
        );
        let expanded = session.capture_tracked_generation_entity_identities()?;
        assert_eq!(
            expanded.ids(),
            &BTreeSet::from([player, parent, passenger, extra])
        );
        assert!(
            session
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );
        session.entity_chunks.insert(home, SavedEntityData::Empty);
        session.entity_chunks.insert(
            distant,
            SavedEntityData::from_generated(
                distant,
                &[entity(parent, vec![entity(passenger, vec![])])],
            )?,
        );
        let moved = session.capture_tracked_generation_entity_identities()?;
        assert_eq!(moved.ids(), capture.ids());
        assert!(
            session
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );
        session.entity_chunks.insert(home, home_data);
        session.entity_chunks.remove(&distant);
        session.parked_chunks.remove(&distant);
        session.verify_tracked_generation_entity_identities(&capture)?;

        session.queue_entity_chunk(home, SavedEntityData::Empty);
        assert!(
            session
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );
        session.incoming.clear();
        session.set_player_uuid(Some(extra));
        assert!(
            session
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );
        session.set_player_uuid(Some(player));
        session.verify_tracked_generation_entity_identities(&capture)?;
        Ok(())
    }

    #[test]
    fn identities_reject_malformed_or_unavailable_entity_data() -> Result<()> {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        session.set_player_uuid(Some([1, 2, 3, 4]));
        session.set_initial_entity_chunk(home, SavedEntityData::Empty)?;
        let capture = session.capture_tracked_generation_entity_identities()?;
        session
            .entity_chunks
            .insert(home, SavedEntityData::Unavailable);
        assert!(
            session
                .verify_tracked_generation_entity_identities(&capture)
                .is_err()
        );

        let missing_uuid = Tag::Compound(vec![("id".into(), Tag::String("minecraft:pig".into()))]);
        session.entity_chunks.insert(
            home,
            SavedEntityData::from_generated(home, &[missing_uuid])?,
        );
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        let mut duplicate_root = native_persistence::generated_chunk::assemble_entity_chunk(
            home,
            &[entity([5, 6, 7, 8], vec![])],
        )?;
        let Tag::Compound(fields) = &mut duplicate_root.value else {
            unreachable!()
        };
        fields.push(("DataVersion".into(), Tag::Int(5023)));
        session.entity_chunks.insert(
            home,
            SavedEntityData::Present(Arc::new(SavedEntityChunk {
                position: native_persistence::world::ChunkPos {
                    x: home.x,
                    z: home.z,
                },
                document: Arc::new(duplicate_root),
            })),
        );
        assert!(
            session
                .capture_tracked_generation_entity_identities()
                .is_err()
        );
        session.entity_chunks.insert(home, SavedEntityData::Empty);
        session.verify_tracked_generation_entity_identities(&capture)?;
        Ok(())
    }

    #[test]
    fn identities_include_new_tracked_items_and_invalidate_the_previous_set() -> Result<()> {
        let mut session = super::super::tests::session();
        let home = session.player_chunk().unwrap();
        let player = [1, 2, 3, 4];
        session.set_player_uuid(Some(player));
        session.set_initial_entity_chunk(home, SavedEntityData::Empty)?;
        let before = session.capture_tracked_generation_entity_identities()?;
        session
            .dropped_items
            .set_generated_entity_seeder(native_core::random::XoroshiroRandom::new(1));
        let stack = crate::inventory::ItemStack::new(
            "minecraft:stone".into(),
            1,
            64,
            Tag::Compound(vec![]),
        )
        .unwrap();
        let position = session.origin.as_dvec3() + glam::DVec3::new(8.5, 2.0, 8.5);
        session.dropped_items.spawn_from_entity(position, stack);
        let after = session.capture_tracked_generation_entity_identities()?;
        assert!(after.ids().contains(&player));
        assert_eq!(after.ids().len(), 2);
        assert!(
            session
                .verify_tracked_generation_entity_identities(&before)
                .is_err()
        );
        session.verify_tracked_generation_entity_identities(&after)?;
        Ok(())
    }
}
