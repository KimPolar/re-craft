//! Validate a holder's saved source without requiring a simulation tick.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{save::WorldReadStamp, world::DimensionId};
use native_world::{
    block_light::LightBounds,
    generation_light::{
        DisabledLightChannels, QueuedLightEvent, QueuedSectionLightTracker, VisibleLightSnapshot,
        WorldLightPatch,
    },
    loaded::{Chunk, ChunkPos, World, WorldRegistriesSnapshot},
};

use super::LoadedSession;

/// Shared block data captured when the holder starts INITIALIZE_LIGHT. The
/// session must revalidate it at each actual light-queue phase.
#[derive(Clone)]
pub(crate) struct SavedHolderLightInput {
    session: Arc<()>,
    position: ChunkPos,
    source: [u8; 32],
    chunk: Arc<Chunk>,
    world: World,
    registered: Arc<BTreeSet<String>>,
    bounds: LightBounds,
    has_sky: bool,
    initial_lighted: bool,
}

/// A chunk replacement produced by the session's holder-light operation.
/// Only the session can construct this, after validating the original chunk.
pub(crate) struct SavedHolderLightChange {
    position: ChunkPos,
    before: Arc<Chunk>,
    after: Arc<Chunk>,
}

/// An unchanged serialized light result tied to its exact session chunk and
/// saved-world revision. Only the saved light worker may request this after
/// comparing the complete copied draft with its source document.
pub(crate) struct UnchangedSavedHolderLight {
    stamp: WorldReadStamp,
    dimension: DimensionId,
    input: Arc<SavedHolderLightInput>,
}

/// Detached preparation. The session must still match every covered chunk
/// before the prepared arrays are installed.
pub(crate) struct SavedHolderLightPublication {
    session: Arc<()>,
    expected: BTreeMap<ChunkPos, Option<(bool, Arc<Chunk>)>>,
    sources: BTreeMap<ChunkPos, Option<[u8; 32]>>,
    registries: WorldRegistriesSnapshot,
    registered: Option<Arc<BTreeSet<String>>>,
    changes: Vec<SavedHolderLightChange>,
    mark_unverified: BTreeSet<ChunkPos>,
    bounds: LightBounds,
    has_sky: bool,
}

impl SavedHolderLightPublication {
    pub(crate) fn changes(&self) -> &[SavedHolderLightChange] {
        &self.changes
    }
}

impl SavedHolderLightChange {
    pub(crate) fn position(&self) -> ChunkPos {
        self.position
    }
}

impl SavedHolderLightInput {
    pub(crate) fn position(&self) -> ChunkPos {
        self.position
    }

    pub(crate) fn is_lighted(&self) -> bool {
        self.initial_lighted
    }

    pub(crate) fn current_lighted(&self) -> bool {
        self.chunk.block_light_correct
    }

    /// Keep an initialization input attached when the session itself changes
    /// only the chunk's light state. The original initialization decision is
    /// retained even if LIGHT begins before its pre-update was delivered.
    pub(crate) fn rebase(&self, change: &SavedHolderLightChange) -> Result<Self> {
        ensure!(
            self.position == change.position && Arc::ptr_eq(&self.chunk, &change.before),
            "saved light input is not the changed chunk"
        );
        let mut result = self.clone();
        result.chunk = Arc::clone(&change.after);
        result
            .world
            .chunks
            .insert(self.position, Arc::clone(&change.after));
        Ok(result)
    }

    pub(crate) fn initialization_events(&self) -> Result<Vec<QueuedLightEvent>> {
        QueuedSectionLightTracker::initialization_events(
            &self.world,
            self.position,
            self.bounds,
            |state| {
                if !self.registered.contains(&state.name) {
                    return None;
                }
                let air = matches!(
                    state.name.as_str(),
                    "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                );
                (!air || state.properties.is_empty()).then_some(air)
            },
        )
        .context("saved light sections are incomplete or unsupported")
    }

    pub(crate) fn sky_sources(&self) -> Result<Option<Arc<[i32; 256]>>> {
        if !self.has_sky {
            return Ok(None);
        }
        Ok(Some(Arc::from(
            native_world::sky_light::generated_chunk_sky_sources(
                &self.world,
                self.bounds,
                self.position,
            )
            .context("saved light sky sources are incomplete or unsupported")?,
        )))
    }
}

impl LoadedSession {
    /// Capture only one shared chunk and its registries; do not pin a whole
    /// world snapshot while the light task waits in the dispatcher.
    pub(crate) fn capture_saved_holder_light_input(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
        source: [u8; 32],
    ) -> Result<SavedHolderLightInput> {
        ensure!(
            self.saved_full_chunk_attached(stamp, dimension, position, source)?
                && !self.incoming.iter().any(|entry| entry.pos == position),
            "saved light initialization needs the attached FULL chunk"
        );
        let chunk = self
            .world
            .chunks
            .get(&position)
            .or_else(|| self.parked_chunks.get(&position))
            .context("saved light chunk is missing")?;
        let registered = self
            .vanilla_block_ids
            .as_ref()
            .context("saved light block registry is not installed")?;
        let (bounds, has_sky) = self.saved_holder_light_configuration()?;
        let mut world = World::new(self.world.dimension.clone());
        ensure!(
            world.adopt_registries_snapshot(&self.world.registries_snapshot()),
            "saved light registries cannot be captured"
        );
        world.chunks.insert(position, Arc::clone(chunk));
        Ok(SavedHolderLightInput {
            session: Arc::clone(&self.generation_identity),
            position,
            source,
            chunk: Arc::clone(chunk),
            world,
            registered: Arc::clone(registered),
            bounds,
            has_sky,
            initial_lighted: chunk.block_light_correct,
        })
    }

    /// The old shared chunk must still be live at the actual queue phase;
    /// reloading or editing it cannot reuse a stale initialization result.
    pub(crate) fn verify_saved_holder_light_input(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        input: &SavedHolderLightInput,
    ) -> Result<()> {
        self.validate_saved_holder_world(stamp, dimension)?;
        let current = self
            .world
            .chunks
            .get(&input.position)
            .or_else(|| self.parked_chunks.get(&input.position));
        ensure!(
            Arc::ptr_eq(&self.generation_identity, &input.session)
                && current.is_some_and(|chunk| Arc::ptr_eq(chunk, &input.chunk))
                && self.world.state_registry_extends(&input.world)
                && self.world.saved_chunk_source(input.position) == Some(input.source)
                && self
                    .vanilla_block_ids
                    .as_ref()
                    .is_some_and(|ids| Arc::ptr_eq(ids, &input.registered))
                && self.saved_holder_light_configuration()? == (input.bounds, input.has_sky)
                && !self
                    .incoming
                    .iter()
                    .any(|entry| entry.pos == input.position),
            "saved light initialization input changed at {:?}",
            input.position
        );
        Ok(())
    }

    pub(crate) fn saved_holder_light_configuration(&self) -> Result<(LightBounds, bool)> {
        let bounds = LightBounds::new(self.bounds.min_y, self.bounds.max_y)
            .context("saved holder light bounds are unsupported")?;
        let has_sky = self
            .sky_lighting
            .capability()
            .context("saved holder skylight capability is unknown")?;
        Ok((bounds, has_sky))
    }

    pub(crate) fn validate_holder_light_for_save(&self) -> Result<()> {
        ensure!(
            self.unverified_holder_light.iter().all(|&position| {
                self.verified_unchanged_holder_light
                    .get(&position)
                    .is_some_and(|proof| self.unchanged_holder_light_is_current(position, proof))
            }),
            "holder light changes have not been verified for saving"
        );
        Ok(())
    }

    pub(crate) fn validate_holder_chunk_light_for_save(&self, position: ChunkPos) -> Result<()> {
        ensure!(
            !self.unverified_holder_light.contains(&position)
                || self
                    .verified_unchanged_holder_light
                    .get(&position)
                    .is_some_and(|proof| self.unchanged_holder_light_is_current(position, proof)),
            "holder light at {position:?} has not been verified for saving"
        );
        Ok(())
    }

    pub(crate) fn unchanged_holder_light_positions(&self) -> &BTreeSet<ChunkPos> {
        &self.unverified_holder_light
    }

    fn unchanged_holder_light_is_current(
        &self,
        position: ChunkPos,
        proof: &UnchangedSavedHolderLight,
    ) -> bool {
        proof.input.position == position
            && proof.input.current_lighted()
            && !self.advancing_tick
            && self.pending_light.is_empty()
            && self.sky_lighting.settled()
            && self.incoming.is_empty()
            && self.block_edits.is_empty()
            && self.world.block_edits().next().is_none()
            && self
                .original_light_chunks
                .keys()
                .all(|position| self.unverified_holder_light.contains(position))
            && (self.world.chunks.contains_key(&position)
                != self.parked_chunks.contains_key(&position))
            && self
                .verify_saved_holder_light_input(&proof.stamp, &proof.dimension, &proof.input)
                .is_ok()
    }

    pub(crate) fn capture_unchanged_holder_light(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        input: Arc<SavedHolderLightInput>,
    ) -> Result<UnchangedSavedHolderLight> {
        ensure!(
            self.unverified_holder_light.contains(&input.position),
            "saved holder light is not awaiting verification"
        );
        let proof = UnchangedSavedHolderLight {
            stamp: stamp.clone(),
            dimension: dimension.clone(),
            input,
        };
        ensure!(
            self.unchanged_holder_light_is_current(proof.input.position, &proof),
            "saved holder light changed since capture"
        );
        Ok(proof)
    }

    pub(super) fn retain_unchanged_holder_light_in_draft(
        &self,
        position: ChunkPos,
        original: &native_persistence::nbt::NamedTag,
    ) -> Result<bool> {
        if !self.unverified_holder_light.contains(&position) {
            return Ok(false);
        }
        self.validate_holder_chunk_light_for_save(position)?;
        let proof = self
            .verified_unchanged_holder_light
            .get(&position)
            .context("unchanged saved holder light proof is missing")?;
        ensure!(
            native_persistence::nbt::fingerprint(original)? == proof.input.source,
            "unchanged saved light source differs from the draft"
        );
        Ok(true)
    }

    /// Prepare Java's `isLightCorrect` state change without mutating the
    /// session. The owner must rebase its retained inputs before commit.
    pub(crate) fn prepare_saved_holder_light_correct(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        input: &SavedHolderLightInput,
        correct: bool,
    ) -> Result<SavedHolderLightPublication> {
        self.verify_saved_holder_light_input(stamp, dimension, input)?;
        ensure!(!self.advancing_tick, "holder light changed during a tick");
        let position = input.position;
        let resident = self.world.chunks.contains_key(&position);
        ensure!(
            resident != self.parked_chunks.contains_key(&position),
            "saved light chunk has an ambiguous location"
        );
        let before = Arc::clone(&input.chunk);
        let mut changes = Vec::new();
        if input.current_lighted() != correct {
            let mut replacement = (*before).clone();
            replacement.block_light_correct = correct;
            changes.push(SavedHolderLightChange {
                position,
                before: Arc::clone(&before),
                after: Arc::new(replacement),
            });
        }
        let (bounds, has_sky) = self.saved_holder_light_configuration()?;
        Ok(SavedHolderLightPublication {
            session: Arc::clone(&self.generation_identity),
            expected: BTreeMap::from([(position, Some((resident, before)))]),
            sources: BTreeMap::from([(position, Some(input.source))]),
            registries: self.world.registries_snapshot(),
            registered: self.vanilla_block_ids.clone(),
            changes,
            mark_unverified: BTreeSet::from([position]),
            bounds,
            has_sky,
        })
    }

    /// Prepare the published visible arrays without mutating the session.
    /// Pending live block or sky changes require a separately observed light
    /// history and are therefore not accepted by this saved-reader path.
    pub(crate) fn prepare_saved_holder_light_publication(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        light: &VisibleLightSnapshot,
        previous: Option<(&World, &VisibleLightSnapshot, LightBounds)>,
        mark_correct: Option<(ChunkPos, bool)>,
    ) -> Result<(SavedHolderLightPublication, World)> {
        self.validate_saved_holder_world(stamp, dimension)?;
        ensure!(!self.advancing_tick, "holder light changed during a tick");
        ensure!(
            self.pending_light.is_empty() && self.sky_lighting.settled(),
            "live lighting history is not available to the saved light reader"
        );
        let (bounds, has_sky) = self.saved_holder_light_configuration()?;
        ensure!(
            light.has_block_channel() && light.has_sky_channel() == has_sky,
            "holder light channels do not match the session"
        );
        let positions: BTreeSet<_> = light.covered_chunks().collect();
        let mut expected = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let incoming: BTreeSet<_> = self.incoming.iter().map(|entry| entry.pos).collect();
        let world_edits: BTreeSet<_> = self
            .world
            .block_edits()
            .map(|edit| edit.position.chunk())
            .collect();
        let mut world = World::new(self.world.dimension.clone());
        ensure!(
            world.adopt_registries_snapshot(&self.world.registries_snapshot()),
            "holder light registries cannot be captured"
        );
        for &position in &positions {
            ensure!(
                !incoming.contains(&position),
                "holder light chunk has a pending stream result"
            );
            ensure!(
                !self.block_edits.contains_key(&position) && !world_edits.contains(&position),
                "holder light chunk has unobserved block changes"
            );
            let resident = self.world.chunks.get(&position);
            let parked = self.parked_chunks.get(&position);
            ensure!(
                resident.is_none() || parked.is_none(),
                "holder light chunk has an ambiguous location"
            );
            let captured = if let Some(chunk) = resident {
                world.chunks.insert(position, Arc::clone(chunk));
                Some((true, Arc::clone(chunk)))
            } else if let Some(chunk) = parked {
                world.chunks.insert(position, Arc::clone(chunk));
                Some((false, Arc::clone(chunk)))
            } else {
                None
            };
            if let Some((_, chunk)) = &captured {
                ensure!(chunk.position == position, "holder light position differs");
                ensure!(
                    self.world.saved_chunk_source(position).is_some()
                        && (!self.original_light_chunks.contains_key(&position)
                            || self.unverified_holder_light.contains(&position)),
                    "holder light chunk has an unobserved light change"
                );
            }
            sources.insert(position, self.world.saved_chunk_source(position));
            expected.insert(position, captured);
        }
        let previous = previous.map(|(world, light, old_bounds)| {
            (world, light, old_bounds, DisabledLightChannels::Zero)
        });
        let patch =
            WorldLightPatch::prepare(&world, previous, light, bounds, DisabledLightChannels::Zero)
                .context("holder light arrays cannot be prepared")?;
        let mut changed = patch
            .apply(&mut world)
            .context("holder light preparation changed unexpectedly")?;
        let mut mark_unverified = BTreeSet::new();
        if let Some((position, correct)) = mark_correct {
            let chunk = world
                .chunks
                .get_mut(&position)
                .context("holder light target is missing")?;
            if chunk.block_light_correct != correct {
                Arc::make_mut(chunk).block_light_correct = correct;
                changed.insert(position);
            }
            mark_unverified.insert(position);
        }
        let mut changes = Vec::with_capacity(changed.len());
        for position in changed {
            let before = &expected
                .get(&position)
                .and_then(Option::as_ref)
                .context("holder light source is missing")?
                .1;
            changes.push(SavedHolderLightChange {
                position,
                before: Arc::clone(before),
                after: Arc::clone(
                    world
                        .chunks
                        .get(&position)
                        .context("holder light result missing")?,
                ),
            });
        }
        Ok((
            SavedHolderLightPublication {
                session: Arc::clone(&self.generation_identity),
                expected,
                sources,
                registries: self.world.registries_snapshot(),
                registered: self.vanilla_block_ids.clone(),
                changes,
                mark_unverified,
                bounds,
                has_sky,
            },
            world,
        ))
    }

    /// Share only the block columns a source update can reach. This saved
    /// path does not infer live block edits or unfinished internal lighting.
    pub(crate) fn capture_saved_holder_light_world(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        positions: &BTreeSet<ChunkPos>,
    ) -> Result<World> {
        self.validate_saved_holder_world(stamp, dimension)?;
        ensure!(
            !self.advancing_tick && self.pending_light.is_empty() && self.sky_lighting.settled(),
            "saved light source world has unobserved lighting"
        );
        let mut world = World::new(self.world.dimension.clone());
        ensure!(
            world.adopt_registries_snapshot(&self.world.registries_snapshot()),
            "saved light source registries cannot be captured"
        );
        let incoming: BTreeSet<_> = self.incoming.iter().map(|entry| entry.pos).collect();
        let world_edits: BTreeSet<_> = self
            .world
            .block_edits()
            .map(|edit| edit.position.chunk())
            .collect();
        for &position in positions {
            ensure!(
                !incoming.contains(&position)
                    && !self.block_edits.contains_key(&position)
                    && !world_edits.contains(&position),
                "saved light source has unobserved terrain at {position:?}"
            );
            let resident = self.world.chunks.get(&position);
            let parked = self.parked_chunks.get(&position);
            ensure!(
                resident.is_none() || parked.is_none(),
                "ambiguous source chunk"
            );
            if let Some(chunk) = resident.or(parked) {
                ensure!(
                    chunk.position == position
                        && self.world.saved_chunk_source(position).is_some()
                        && (!self.original_light_chunks.contains_key(&position)
                            || self.unverified_holder_light.contains(&position)),
                    "saved light source chunk is not identified"
                );
                world.chunks.insert(position, Arc::clone(chunk));
            }
        }
        Ok(world)
    }

    /// Commit a prepared publication only if its complete covered world still
    /// matches. The caller rebases all retained inputs before publishing them.
    pub(crate) fn apply_saved_holder_light_publication(
        &mut self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        publication: SavedHolderLightPublication,
    ) -> Result<()> {
        self.validate_saved_holder_world(stamp, dimension)?;
        let registered_matches = match (&self.vanilla_block_ids, &publication.registered) {
            (Some(current), Some(old)) => Arc::ptr_eq(current, old),
            (None, None) => true,
            _ => false,
        };
        ensure!(
            Arc::ptr_eq(&self.generation_identity, &publication.session)
                && registered_matches
                && self
                    .world
                    .registries_snapshot()
                    .extends(&publication.registries)
                && self.saved_holder_light_configuration()?
                    == (publication.bounds, publication.has_sky)
                && !self.advancing_tick
                && self.pending_light.is_empty()
                && self.sky_lighting.settled(),
            "holder light publication no longer matches the session"
        );
        let incoming: BTreeSet<_> = self.incoming.iter().map(|entry| entry.pos).collect();
        let world_edits: BTreeSet<_> = self
            .world
            .block_edits()
            .map(|edit| edit.position.chunk())
            .collect();
        for (&position, expected) in &publication.expected {
            let resident = self.world.chunks.get(&position);
            let parked = self.parked_chunks.get(&position);
            ensure!(
                !incoming.contains(&position)
                    && !self.block_edits.contains_key(&position)
                    && !world_edits.contains(&position)
                    && self.world.saved_chunk_source(position) == publication.sources[&position]
                    && match (expected, resident, parked) {
                        (None, None, None) => true,
                        (Some((true, old)), Some(current), None)
                        | (Some((false, old)), None, Some(current)) => Arc::ptr_eq(old, current),
                        _ => false,
                    },
                "holder light chunk changed at {position:?}"
            );
        }
        let revision = if publication.changes.is_empty() {
            None
        } else {
            Some(
                self.revision
                    .checked_add(1)
                    .context("world revision exhausted")?,
            )
        };
        for position in &publication.mark_unverified {
            self.verified_unchanged_holder_light.remove(position);
        }
        for change in &publication.changes {
            self.verified_unchanged_holder_light
                .remove(&change.position);
        }
        self.unverified_holder_light
            .extend(publication.mark_unverified);
        let Some(revision) = revision else {
            return Ok(());
        };
        let mut observed = Vec::with_capacity(publication.changes.len());
        for change in publication.changes {
            let position = change.position;
            if publication.expected[&position]
                .as_ref()
                .expect("source was checked")
                .0
            {
                Arc::make_mut(&mut self.world)
                    .chunks
                    .insert(position, Arc::clone(&change.after));
            } else {
                self.parked_chunks
                    .insert(position, Arc::clone(&change.after));
            }
            self.original_light_chunks
                .entry(position)
                .or_insert_with(|| Arc::clone(&change.before));
            self.unverified_holder_light.insert(position);
            self.dirty_chunks.insert(position);
            observed.push(crate::observed_terrain::InstalledTerrainChunk {
                position,
                before: Some(change.before),
                after: change.after,
            });
        }
        if let Some(journal) = &mut self.terrain_journal {
            journal.record(
                self.tick,
                crate::observed_terrain::TerrainChange::Installed { chunks: observed },
            );
        }
        self.revision = revision;
        let snapshot = Arc::make_mut(&mut self.snapshot);
        snapshot.world = crate::SessionWorld::Loaded(Arc::clone(&self.world));
        snapshot.world_revision = revision;
        Ok(())
    }

    /// Bind before any terrain can have reached a different light engine.
    pub(crate) fn fresh_saved_holder_light_configuration(&self) -> Result<(LightBounds, bool)> {
        ensure!(
            self.tick == 0
                && self.world.chunks.is_empty()
                && self.parked_chunks.is_empty()
                && self.incoming.is_empty()
                && self.block_edits.is_empty()
                && self.pending_light.is_empty()
                && self.sky_lighting.settled(),
            "saved light reader requires a fresh unloaded session"
        );
        self.saved_holder_light_configuration()
    }

    /// The owner still supplies the observed unload ordering. These checks
    /// reject a live or queued chunk and lighting changes this reader cannot
    /// account for before it allows the same saved data to be read again.
    pub(crate) fn saved_holder_light_unloaded(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
    ) -> Result<bool> {
        self.validate_saved_holder_world(stamp, dimension)?;
        Ok(!self.has_resident_or_parked_chunk(position)
            && !self.incoming.iter().any(|entry| entry.pos == position)
            && !self.block_edits.contains_key(&position)
            && self.world.block_edits_in_chunk(position).next().is_none()
            && self.pending_light.is_empty()
            && self.sky_lighting.settled())
    }

    /// A disk-backed holder can own its decoded source before the session
    /// attaches it. Existing and still-pending current-epoch chunks must not
    /// contradict that source. `false` means a candidate lacks enough proof;
    /// stale queued reads will be discarded by the normal streaming path.
    /// The caller must retain the matching world read lease while using this.
    pub(crate) fn saved_holder_source_compatible(
        &self,
        stamp: &WorldReadStamp,
        dimension: &DimensionId,
        position: ChunkPos,
        expected: [u8; 32],
    ) -> Result<bool> {
        self.validate_saved_holder_world(stamp, dimension)?;

        let matches_source = |world: &World| -> Result<bool> {
            ensure!(
                world.dimension == self.world.dimension,
                "saved holder source dimension differs"
            );
            let Some(chunk) = world.chunks.get(&position) else {
                return Ok(false);
            };
            if chunk.position != position || chunk.status.as_deref() != Some("minecraft:full") {
                return Ok(false);
            }
            let Some(actual) = world.saved_chunk_source(position) else {
                return Ok(false);
            };
            ensure!(
                actual == expected,
                "saved FULL chunk source differs at {position:?}"
            );
            Ok(true)
        };

        if let Some(chunk) = self
            .world
            .chunks
            .get(&position)
            .or_else(|| self.parked_chunks.get(&position))
        {
            if chunk.position != position || chunk.status.as_deref() != Some("minecraft:full") {
                return Ok(false);
            }
            let Some(actual) = self.world.saved_chunk_source(position) else {
                return Ok(false);
            };
            ensure!(
                actual == expected,
                "saved FULL chunk source differs at {position:?}"
            );
        }

        for incoming in self.incoming.iter().filter(|entry| entry.pos == position) {
            let Some(world) = &incoming.world else {
                continue;
            };
            match &incoming.stamp {
                Some(observed) if observed.same_revision(stamp) => {}
                Some(_) => continue,
                None => return Ok(false),
            }
            if !matches_source(world)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
