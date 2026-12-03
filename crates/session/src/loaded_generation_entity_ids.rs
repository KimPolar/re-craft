//! Identity inventory for the entities currently represented by a session.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    entity_identity::EntityIdentityIndex,
    world::{
        CapturedGenerationEntityIdentities, DimensionId, GenerationContextSnapshot,
        SavedEntityChunk,
    },
};
use native_world::loaded::ChunkPos;

use super::{GenerationEntityGuard, GenerationEntityGuardDraft, LoadedSession, SavedEntityData};

fn captured_sidecar_sources(
    disk: &CapturedGenerationEntityIdentities,
) -> Result<BTreeMap<ChunkPos, Option<Arc<native_persistence::nbt::NamedTag>>>> {
    let sources = disk
        .sources()
        .context("entity source details are missing")?;
    Ok(sources
        .iter()
        .map(|(&pos, source)| {
            (
                ChunkPos { x: pos.x, z: pos.z },
                source.sidecar_document().cloned(),
            )
        })
        .collect())
}

fn guard_matches_captured_sidecars(
    guard: &GenerationEntityGuard,
    disk: &CapturedGenerationEntityIdentities,
) -> Result<()> {
    let sources = disk
        .sources()
        .context("entity source details are missing")?;
    ensure!(
        guard.sources.len() == sources.len(),
        "entity guard source coverage differs"
    );
    for (&position, source) in sources {
        let key = ChunkPos {
            x: position.x,
            z: position.z,
        };
        let guarded = guard
            .sources
            .get(&key)
            .context("entity guard source is missing")?;
        ensure!(
            match (guarded.as_ref(), source.sidecar_document()) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            },
            "entity guard source differs at {key:?}"
        );
    }
    Ok(())
}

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

/// A comparison of captured disk records with the represented live entities.
/// This does not cover other dimensions, uncaptured disk chunks, unrepresented
/// entity types, generation order, or permission to save.
pub struct ComparedGenerationEntityIdentities<'a> {
    context: &'a GenerationContextSnapshot,
    disk: &'a CapturedGenerationEntityIdentities,
    sidecars: GenerationEntityGuard,
    live: TrackedGenerationEntityIdentities,
    ids: BTreeSet<[i32; 4]>,
}

impl ComparedGenerationEntityIdentities<'_> {
    pub fn ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.ids
    }
}

/// An owned comparison that can travel with background generation work.
/// It covers only the captured disk sources and represented live entities;
/// it does not establish generation order, complete coverage, or save safety.
pub struct OwnedComparedGenerationEntityIdentities {
    disk: Arc<CapturedGenerationEntityIdentities>,
    sidecars: GenerationEntityGuard,
    live: TrackedGenerationEntityIdentities,
    ids: BTreeSet<[i32; 4]>,
}

impl OwnedComparedGenerationEntityIdentities {
    pub fn ids(&self) -> &BTreeSet<[i32; 4]> {
        &self.ids
    }

    pub fn disk(&self) -> &CapturedGenerationEntityIdentities {
        &self.disk
    }
}

impl LoadedSession {
    /// Compare the observed disk and live UUIDs. Only the same, unchanged
    /// sidecar may appear in both inventories; all other identities must be
    /// disjoint. A read lease is still required while attaching a result.
    pub fn capture_compared_generation_entity_identities<'a>(
        &self,
        context: &'a GenerationContextSnapshot,
        disk: &'a CapturedGenerationEntityIdentities,
    ) -> Result<ComparedGenerationEntityIdentities<'a>> {
        self.validate_compared_generation_context(context, disk)?;
        let sidecars = self.capture_generation_entities(&captured_sidecar_sources(disk)?)?;
        let (live, ids) = self.compare_captured_generation_entity_ids(context, disk)?;
        Ok(ComparedGenerationEntityIdentities {
            context,
            disk,
            sidecars,
            live,
            ids,
        })
    }

    fn validate_compared_generation_context(
        &self,
        context: &GenerationContextSnapshot,
        disk: &CapturedGenerationEntityIdentities,
    ) -> Result<()> {
        let world_session = self
            .saved_world_session
            .as_ref()
            .context("loaded session has no bound world lock")?;
        ensure!(
            context.stamp().belongs_to_session(world_session)
                && DimensionId::parse(&self.world.dimension)?
                    == *context.inputs().sources().dimension()
                && disk.is_current_for(context),
            "entity inputs belong to another world, dimension, or revision"
        );
        Ok(())
    }

    fn compare_captured_generation_entity_ids(
        &self,
        context: &GenerationContextSnapshot,
        disk: &CapturedGenerationEntityIdentities,
    ) -> Result<(TrackedGenerationEntityIdentities, BTreeSet<[i32; 4]>)> {
        self.validate_compared_generation_context(context, disk)?;
        let disk_sources = disk
            .sources()
            .context("entity source details are missing")?;
        let live = self.capture_tracked_generation_entity_identities()?;
        let mut ids = disk.ids().clone();
        for (&pos, live_ids) in live.chunks() {
            let disk_pos = native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
            if let Some(source) = disk_sources.get(&disk_pos) {
                ensure!(
                    live_ids == source.sidecar_ids(),
                    "live entity identities differ from the captured sidecar at {pos:?}"
                );
            } else {
                for id in live_ids {
                    ensure!(
                        ids.insert(*id),
                        "live entity UUID conflicts with disk input"
                    );
                }
            }
        }
        ensure!(
            ids.insert(live.player_uuid()),
            "player UUID conflicts with disk input"
        );
        ensure!(
            disk.is_current_for(context),
            "entity input revision changed"
        );
        Ok((live, ids))
    }

    /// Retain the same comparison without borrowing the generator or copying
    /// its disk snapshot. Revalidate it on the simulation thread before use.
    pub fn capture_owned_compared_generation_entity_identities(
        &self,
        context: &GenerationContextSnapshot,
        disk: Arc<CapturedGenerationEntityIdentities>,
    ) -> Result<OwnedComparedGenerationEntityIdentities> {
        let ComparedGenerationEntityIdentities {
            sidecars,
            live,
            ids,
            ..
        } = self.capture_compared_generation_entity_identities(context, &disk)?;
        Ok(OwnedComparedGenerationEntityIdentities {
            disk,
            sidecars,
            live,
            ids,
        })
    }

    /// Capture live sidecar references for a specific disk identity snapshot.
    /// Validate the returned draft on a worker before binding it to a session.
    pub fn capture_compared_generation_entity_draft(
        &self,
        context: &GenerationContextSnapshot,
        disk: &CapturedGenerationEntityIdentities,
    ) -> Result<GenerationEntityGuardDraft> {
        self.validate_compared_generation_context(context, disk)?;
        let draft = self.capture_generation_entity_draft(&captured_sidecar_sources(disk)?)?;
        self.validate_compared_generation_context(context, disk)?;
        Ok(draft)
    }

    /// Bind a worker-validated guard only if its exact captured sources and
    /// live session still match. Uncaptured entities and save safety remain
    /// separate requirements; a read lease is required when attaching work.
    pub fn capture_owned_compared_generation_entity_identities_with_guard(
        &self,
        context: &GenerationContextSnapshot,
        disk: Arc<CapturedGenerationEntityIdentities>,
        sidecars: GenerationEntityGuard,
    ) -> Result<OwnedComparedGenerationEntityIdentities> {
        self.validate_compared_generation_context(context, &disk)?;
        guard_matches_captured_sidecars(&sidecars, &disk)?;
        self.verify_generation_entities(&sidecars)?;
        let (live, ids) = self.compare_captured_generation_entity_ids(context, &disk)?;
        Ok(OwnedComparedGenerationEntityIdentities {
            disk,
            sidecars,
            live,
            ids,
        })
    }

    /// Recheck on the simulation thread. Hold exclusive access to this session
    /// and a current disk read lease through any operation using the result.
    pub fn verify_compared_generation_entity_identities(
        &self,
        compared: &ComparedGenerationEntityIdentities<'_>,
    ) -> Result<()> {
        self.verify_compared_generation_entity_parts(
            compared.context,
            compared.disk,
            &compared.sidecars,
            &compared.live,
        )
    }

    /// Recheck an owned comparison against the original generation context.
    /// Hold a current read lease and exclusive session access when attaching.
    pub fn verify_owned_compared_generation_entity_identities(
        &self,
        context: &GenerationContextSnapshot,
        compared: &OwnedComparedGenerationEntityIdentities,
    ) -> Result<()> {
        self.verify_compared_generation_entity_parts(
            context,
            &compared.disk,
            &compared.sidecars,
            &compared.live,
        )
    }

    fn verify_compared_generation_entity_parts(
        &self,
        context: &GenerationContextSnapshot,
        disk: &CapturedGenerationEntityIdentities,
        sidecars: &GenerationEntityGuard,
        live: &TrackedGenerationEntityIdentities,
    ) -> Result<()> {
        let world_session = self
            .saved_world_session
            .as_ref()
            .context("loaded session has no bound world lock")?;
        ensure!(
            context.stamp().belongs_to_session(world_session)
                && DimensionId::parse(&self.world.dimension)?
                    == *context.inputs().sources().dimension()
                && disk.is_current_for(context),
            "entity inputs belong to another world, dimension, or revision"
        );
        self.verify_generation_entities(sidecars)?;
        self.verify_tracked_generation_entity_identities(live)?;
        ensure!(
            disk.is_current_for(context),
            "entity input revision changed"
        );
        Ok(())
    }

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

    #[cfg(windows)]
    #[test]
    fn disk_and_live_identity_comparison_requires_same_unchanged_sources() -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::{
            nbt::{self, NamedTag},
            world::{ChunkPos as DiskPos, TARGET_DATA_VERSION, WorldReader},
        };
        use std::io::Write;

        fn write_region(
            root: &std::path::Path,
            kind: &str,
            pos: ChunkPos,
            document: &NamedTag,
        ) -> Result<()> {
            let encoded = nbt::write(document)?;
            ensure!(encoded.len() + 5 <= 4096, "test entity record is too large");
            let mut region = vec![0u8; 3 * 4096];
            let index = (pos.x.rem_euclid(32) + pos.z.rem_euclid(32) * 32) as usize;
            region[index * 4..index * 4 + 4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
            region[8192..8196].copy_from_slice(&((encoded.len() + 1) as u32).to_be_bytes());
            region[8196] = 3;
            region[8197..8197 + encoded.len()].copy_from_slice(&encoded);
            let directory = root.join("dimensions/minecraft/overworld").join(kind);
            std::fs::create_dir_all(&directory)?;
            std::fs::write(
                directory.join(format!(
                    "r.{}.{}.mca",
                    pos.x.div_euclid(32),
                    pos.z.div_euclid(32)
                )),
                region,
            )?;
            Ok(())
        }

        let parent_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/session-save-test-temp");
        std::fs::create_dir_all(&parent_dir)?;
        let directory = tempfile::Builder::new()
            .prefix("entity-source-comparison-")
            .tempdir_in(&parent_dir)?;
        let foreign_directory = tempfile::Builder::new()
            .prefix("entity-source-foreign-")
            .tempdir_in(&parent_dir)?;
        let mut session = super::super::tests::session();
        let home = session.player_chunk().context("player chunk missing")?;
        let proto = ChunkPos {
            x: home.x + 4,
            z: home.z,
        };
        let outside = ChunkPos {
            x: home.x + 8,
            z: home.z,
        };
        let player = [1, 2, 3, 4];
        let parent = [5, 6, 7, 8];
        let passenger = [9, 10, 11, 12];
        let proto_id = [13, 14, 15, 16];
        let extra = [17, 18, 19, 20];

        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION))]),
            )]),
        };
        let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
        compressed.write_all(&nbt::write(&level)?)?;
        let compressed_level = compressed.finish()?;
        std::fs::write(directory.path().join("level.dat"), &compressed_level)?;
        std::fs::write(
            foreign_directory.path().join("level.dat"),
            &compressed_level,
        )?;
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        let settings_dir = directory.path().join("data/minecraft");
        std::fs::create_dir_all(&settings_dir)?;
        std::fs::write(
            settings_dir.join("world_gen_settings.dat"),
            nbt::write(&settings)?,
        )?;
        let mut original = entity(parent, vec![entity(passenger, vec![])]);
        let Tag::Compound(fields) = &mut original else {
            unreachable!()
        };
        fields.push(("marker".into(), Tag::Float(f32::from_bits(0x7fc0_1234))));
        let sidecar =
            native_persistence::generated_chunk::assemble_entity_chunk(home, &[original.clone()])?;
        write_region(directory.path(), "entities", home, &sidecar)?;
        let proto_document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                ("xPos".into(), Tag::Int(proto.x)),
                ("zPos".into(), Tag::Int(proto.z)),
                ("Status".into(), Tag::String("minecraft:biomes".into())),
                (
                    "entities".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![entity(proto_id, vec![])],
                    },
                ),
            ]),
        };
        write_region(directory.path(), "region", proto, &proto_document)?;
        let mut reader =
            WorldReader::open_for_session(directory.path(), DimensionId::parse("overworld")?)?;
        let foreign_reader = WorldReader::open_for_session(
            foreign_directory.path(),
            DimensionId::parse("overworld")?,
        )?;
        let lock = reader.session_guard().context("world lock missing")?;
        let positions = [
            DiskPos {
                x: home.x,
                z: home.z,
            },
            DiskPos {
                x: proto.x,
                z: proto.z,
            },
        ];
        let context = reader.capture_generation_context(positions)?;
        use crate::worldgen::schedule::GenerationStage;
        assert!(GenerationStage::Biomes.can_load_captured_without_generation(proto, &context)?);
        assert!(!GenerationStage::Terrain.can_load_captured_without_generation(proto, &context)?);
        assert!(!GenerationStage::Biomes.can_load_captured_without_generation(home, &context)?);
        assert!(
            GenerationStage::Biomes
                .can_load_captured_without_generation(outside, &context)
                .is_err()
        );
        assert!(GenerationStage::Empty.can_load_captured_without_generation(outside, &context)?);
        let disk = context.capture_entity_identity_sources_checked(|| Ok(()))?;
        let fast = context.capture_entity_identities_checked(|| Ok(()))?;
        let foreign_context = reader.capture_generation_context(positions)?;
        session.set_player_uuid(Some(player));
        session.set_initial_entity_chunk(
            home,
            SavedEntityData::from_generated(home, &[original.clone()])?,
        )?;
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        session.saved_world_session = foreign_reader.session_guard();
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        session.saved_world_session = Some(lock.clone());
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &fast)
                .is_err()
        );
        assert!(
            session
                .capture_compared_generation_entity_identities(&foreign_context, &disk)
                .is_err()
        );
        let compared = session.capture_compared_generation_entity_identities(&context, &disk)?;
        assert_eq!(
            compared.ids(),
            &BTreeSet::from([player, parent, passenger, proto_id])
        );
        session.verify_compared_generation_entity_identities(&compared)?;
        let shared_disk = Arc::new(context.capture_entity_identity_sources_checked(|| Ok(()))?);
        let owned = session.capture_owned_compared_generation_entity_identities(
            &context,
            Arc::clone(&shared_disk),
        )?;
        assert!(std::ptr::eq(owned.disk(), shared_disk.as_ref()));
        assert_eq!(owned.ids(), compared.ids());
        let owned = std::thread::spawn(move || owned)
            .join()
            .map_err(|_| anyhow::anyhow!("entity identity worker panicked"))?;
        session.verify_owned_compared_generation_entity_identities(&context, &owned)?;
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&foreign_context, &owned)
                .is_err()
        );
        let fast_owned = Arc::new(context.capture_entity_identities_checked(|| Ok(()))?);
        assert!(
            session
                .capture_owned_compared_generation_entity_identities(&context, fast_owned)
                .is_err()
        );
        assert!(
            session
                .capture_compared_generation_entity_draft(&foreign_context, &shared_disk)
                .is_err()
        );
        let draft = session.capture_compared_generation_entity_draft(&context, &shared_disk)?;
        let sidecars = std::thread::spawn(move || draft.validate())
            .join()
            .map_err(|_| anyhow::anyhow!("entity guard worker panicked"))??;
        let from_worker = session.capture_owned_compared_generation_entity_identities_with_guard(
            &context,
            Arc::clone(&shared_disk),
            sidecars,
        )?;
        assert_eq!(from_worker.ids(), compared.ids());
        session.verify_owned_compared_generation_entity_identities(&context, &from_worker)?;

        let mut partial_sources = captured_sidecar_sources(&shared_disk)?;
        partial_sources.remove(&proto);
        let partial_guard = session.capture_generation_entities(&partial_sources)?;
        assert!(
            session
                .capture_owned_compared_generation_entity_identities_with_guard(
                    &context,
                    Arc::clone(&shared_disk),
                    partial_guard,
                )
                .is_err()
        );
        let mut other_sources = captured_sidecar_sources(&shared_disk)?;
        let Some(Some(other_source)) = other_sources.get_mut(&home) else {
            anyhow::bail!("test sidecar source is missing")
        };
        *other_source = Arc::new(other_source.as_ref().clone());
        let other_guard = session.capture_generation_entities(&other_sources)?;
        assert!(
            session
                .capture_owned_compared_generation_entity_identities_with_guard(
                    &context,
                    Arc::clone(&shared_disk),
                    other_guard,
                )
                .is_err()
        );
        let stale_guard = session
            .capture_compared_generation_entity_draft(&context, &shared_disk)?
            .validate()?;
        session.queue_entity_chunk(home, SavedEntityData::Empty);
        assert!(
            session
                .capture_owned_compared_generation_entity_identities_with_guard(
                    &context,
                    Arc::clone(&shared_disk),
                    stale_guard,
                )
                .is_err()
        );
        session.incoming.clear();

        let original_data = session.entity_chunks[&home].clone();
        let mut altered = original.clone();
        let Tag::Compound(fields) = &mut altered else {
            unreachable!()
        };
        fields.last_mut().unwrap().1 = Tag::Float(f32::from_bits(0x7fc0_4321));
        session
            .entity_chunks
            .insert(home, SavedEntityData::from_generated(home, &[altered])?);
        assert!(
            session
                .verify_compared_generation_entity_identities(&compared)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &owned)
                .is_err()
        );
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        session.entity_chunks.insert(home, original_data);
        session.verify_compared_generation_entity_identities(&compared)?;
        session.verify_owned_compared_generation_entity_identities(&context, &owned)?;

        session.set_player_uuid(Some(proto_id));
        assert!(
            session
                .verify_compared_generation_entity_identities(&compared)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &owned)
                .is_err()
        );
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        session.set_player_uuid(Some(player));
        session.entity_chunks.insert(
            outside,
            SavedEntityData::from_generated(outside, &[entity(proto_id, vec![])])?,
        );
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        session.entity_chunks.insert(
            outside,
            SavedEntityData::from_generated(outside, &[entity(extra, vec![])])?,
        );
        assert!(
            session
                .verify_compared_generation_entity_identities(&compared)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &owned)
                .is_err()
        );
        let expanded = session.capture_compared_generation_entity_identities(&context, &disk)?;
        assert_eq!(
            expanded.ids(),
            &BTreeSet::from([player, parent, passenger, proto_id, extra])
        );
        session.verify_compared_generation_entity_identities(&expanded)?;
        let expanded_owned = session.capture_owned_compared_generation_entity_identities(
            &context,
            Arc::clone(&shared_disk),
        )?;
        assert_eq!(expanded_owned.ids(), expanded.ids());
        session.verify_owned_compared_generation_entity_identities(&context, &expanded_owned)?;

        let mut extended_context = reader.capture_generation_context(positions)?;
        let extended_disk =
            Arc::new(extended_context.capture_entity_identity_sources_checked(|| Ok(()))?);
        let extension_guard = session
            .capture_compared_generation_entity_draft(&extended_context, &extended_disk)?
            .validate()?;
        let before_extension = session
            .capture_owned_compared_generation_entity_identities_with_guard(
                &extended_context,
                extended_disk,
                extension_guard,
            )?;
        session.verify_owned_compared_generation_entity_identities(
            &extended_context,
            &before_extension,
        )?;
        let added_position = DiskPos {
            x: home.x + 12,
            z: home.z,
        };
        let stamp = extended_context.stamp().clone();
        let extension = reader.capture_generation_context_extension_checked(
            &extended_context,
            &stamp,
            [added_position],
            || Ok(()),
        )?;
        assert_eq!(
            extension.attach(&mut extended_context)?,
            vec![added_position]
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(
                    &extended_context,
                    &before_extension,
                )
                .is_err()
        );
        drop(before_extension);
        drop(extended_context);
        drop(stamp);

        session.queue_entity_chunk(home, SavedEntityData::Empty);
        assert!(
            session
                .verify_compared_generation_entity_identities(&expanded)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &expanded_owned)
                .is_err()
        );
        session.incoming.clear();
        let mut other = super::super::tests::session();
        other.saved_world_session = Some(lock.clone());
        assert!(
            other
                .verify_compared_generation_entity_identities(&expanded)
                .is_err()
        );
        assert!(
            other
                .verify_owned_compared_generation_entity_identities(&context, &expanded_owned)
                .is_err()
        );
        Arc::make_mut(&mut session.world).dimension = "minecraft:the_nether".into();
        assert!(
            session
                .verify_compared_generation_entity_identities(&expanded)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &expanded_owned)
                .is_err()
        );
        Arc::make_mut(&mut session.world).dimension = "minecraft:overworld".into();
        session.verify_compared_generation_entity_identities(&expanded)?;
        session.verify_owned_compared_generation_entity_identities(&context, &expanded_owned)?;
        drop(lock.acquire_write()?);
        assert!(
            GenerationStage::Empty
                .can_load_captured_without_generation(proto, &context)
                .is_err()
        );
        assert!(
            GenerationStage::Biomes
                .can_load_captured_without_generation(proto, &context)
                .is_err()
        );
        assert!(
            session
                .verify_compared_generation_entity_identities(&expanded)
                .is_err()
        );
        assert!(
            session
                .verify_owned_compared_generation_entity_identities(&context, &expanded_owned)
                .is_err()
        );
        assert!(
            session
                .capture_compared_generation_entity_identities(&context, &disk)
                .is_err()
        );
        drop(expanded);
        drop(expanded_owned);
        drop(compared);
        drop(from_worker);
        drop(owned);
        drop(shared_disk);
        drop(foreign_context);
        drop(fast);
        drop(disk);
        drop(context);
        drop(other);
        drop(session);
        drop(reader);
        drop(foreign_reader);
        drop(lock);
        drop(foreign_directory);
        drop(directory);
        Ok(())
    }
}
