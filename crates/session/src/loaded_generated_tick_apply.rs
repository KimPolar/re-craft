//! Reconcile generated tick containers with the live typed execution queues.
//!
//! Terrain, entities, lighting, holder order and disk data must be reconciled
//! separately by the caller before the generated world is exposed or saved.

use std::{collections::VecDeque, sync::OnceLock, time::Duration};

use super::super::{GeneratedInitialChunkInputs, SavedEntityData, SavedPoiData};
use super::*;

#[derive(Clone, Copy)]
struct BlockEntry {
    order: Order,
    tick: CollectedBlockTick,
    deferred: bool,
}

#[derive(Clone, Copy)]
struct FluidEntry {
    order: Order,
    tick: FluidTickKey,
}

struct GeneratedTickInstall {
    old_blocks: Vec<BlockEntry>,
    old_fluids: Vec<FluidEntry>,
    new_blocks: Vec<BlockEntry>,
    new_fluids: Vec<FluidEntry>,
    old_block_ids: Vec<CollectedBlockTick>,
    old_fluid_ids: Vec<FluidTickKey>,
    new_block_ids: Vec<CollectedBlockTick>,
    new_fluid_ids: Vec<FluidTickKey>,
    pending: Vec<(ChunkPos, Option<PendingSavedTickActivation>)>,
    block_sequence: u64,
    fluid_sequence: u64,
}

fn chunk(position: [i32; 3]) -> ChunkPos {
    ChunkPos {
        x: position[0].div_euclid(16),
        z: position[2].div_euclid(16),
    }
}

fn identity(kind: &str, position: [i32; 3]) -> ScheduledTick {
    ScheduledTick {
        kind: kind.to_owned(),
        position,
        trigger: 0,
        priority: 0,
        sub_tick: 0,
    }
}

fn block_tag(tick: CollectedBlockTick) -> u8 {
    match tick {
        CollectedBlockTick::Inert(_) => 0,
        CollectedBlockTick::Sand(_) => 1,
        CollectedBlockTick::Button(_) => 2,
        CollectedBlockTick::Soil(..) => 3,
        CollectedBlockTick::Lamp(_) => 4,
        CollectedBlockTick::Ice(_) => 5,
        CollectedBlockTick::Bubble(_) => 6,
        CollectedBlockTick::Sensor(_) => 7,
        CollectedBlockTick::Leaf(_) => 8,
        CollectedBlockTick::Speleothem(_) => 9,
    }
}

fn same_sidecar_source(
    captured: Option<&Arc<native_persistence::nbt::NamedTag>>,
    materialized: Option<&native_persistence::nbt::NamedTag>,
) -> Result<bool> {
    match (captured, materialized) {
        (None, None) => Ok(true),
        (Some(captured), Some(materialized)) => Ok(native_persistence::nbt::write(captured)?
            == native_persistence::nbt::write(materialized)?),
        _ => Ok(false),
    }
}

impl LoadedSession {
    /// Install generated terrain, ticks and validated entity/POI documents in
    /// an unbound initial inspection session. Nothing here authorizes a world
    /// save or normal gameplay: entity activation, deferred postprocessing,
    /// listeners, light history, holder callbacks and disk dependencies still
    /// require reconciliation. A session with these uncommitted sidecars cannot
    /// be bound to a saved world or produce a complete save draft.
    ///
    /// This must run with exclusive session ownership on a worker. A failure
    /// leaves the terrain, tick queues and sidecars unchanged. The caller must
    /// establish that the materialized batch and tick replay came from the
    /// same complete generation pass.
    pub fn apply_generated_initial_chunks_with_sidecars(
        &mut self,
        inputs: GeneratedInitialChunkInputs<'_>,
        replay: &ReplayedGeneratedTicks,
        transfer: &PreparedGeneratedTickTransfer,
    ) -> Result<()> {
        ensure!(
            self.tick == 0
                && self.accumulated == Duration::ZERO
                && self.saved_world_session.is_none()
                && !self.uncommitted_generated_sidecars
                && !self.generated_drops_installed,
            "generated sidecars require a fresh unbound inspection session"
        );
        self.verify_generation_entities(inputs.entities)?;
        self.verify_generation_poi(inputs.poi)?;
        let positions: BTreeSet<_> = inputs.positions.iter().copied().collect();
        ensure!(
            !positions.is_empty()
                && positions.len() == inputs.positions.len()
                && positions.len() == inputs.generated.chunks.len(),
            "generated sidecar coverage differs"
        );
        let mut sidecars = Vec::with_capacity(positions.len());
        for &position in &positions {
            let key = native_persistence::world::ChunkPos {
                x: position.x,
                z: position.z,
            };
            let generated = inputs
                .generated
                .chunks
                .get(&key)
                .context("generated sidecar chunk is missing")?;
            ensure!(
                generated.terrain.position == key && generated.terrain.is_full(),
                "generated sidecar terrain differs"
            );
            let captured_entities = inputs
                .entities
                .sources
                .get(&position)
                .context("generated entity source was not captured")?;
            let captured_poi = inputs
                .poi
                .sources
                .get(&position)
                .context("generated POI source was not captured")?;
            ensure!(
                same_sidecar_source(
                    captured_entities.as_ref(),
                    generated
                        .source_entities
                        .as_ref()
                        .map(|chunk| chunk.document.as_ref()),
                )?,
                "generated entity source differs"
            );
            ensure!(
                same_sidecar_source(
                    captured_poi.as_ref(),
                    generated
                        .source_poi
                        .as_ref()
                        .map(|chunk| chunk.document.as_ref()),
                )?,
                "generated POI source differs"
            );
            ensure!(
                (generated.source_entities.is_none() || generated.entities.is_some())
                    && (generated.source_poi.is_none() || generated.poi.is_some()),
                "generated sidecar would discard a captured source"
            );
            ensure!(
                !self.item_chunks_seen.contains(&position)
                    && !self.orb_chunks_seen.contains(&position)
                    && !self.falling_chunks_seen.contains(&position)
                    && !self.dropped_items.has_in_chunk(position)
                    && !self.experience_orbs.has_in_chunk(position)
                    && !self.falling_sand.iter().any(|entity| {
                        let at = entity.motion.position.floor().as_ivec3();
                        at.x.div_euclid(16) == position.x && at.z.div_euclid(16) == position.z
                    }),
                "generated entity chunk was already activated or occupied"
            );
            let entities = match &generated.entities {
                Some(chunk) => {
                    ensure!(chunk.position == key, "generated entity position differs");
                    let decoded = native_persistence::world::SavedEntityChunk::from_document(
                        (*chunk.document).clone(),
                        key,
                    )?;
                    SavedEntityData::Present(Arc::new(decoded))
                }
                None => SavedEntityData::Empty,
            };
            let poi = match &generated.poi {
                Some(chunk) => {
                    ensure!(chunk.position == key, "generated POI position differs");
                    let decoded = native_persistence::world::SavedPoiChunk::from_document(
                        (*chunk.document).clone(),
                        key,
                    )?;
                    SavedPoiData::Present(Arc::new(decoded))
                }
                None => SavedPoiData::Missing,
            };
            sidecars.push((position, entities, poi));
        }
        self.apply_generated_tick_transfer_with_terrain(
            &inputs.generated.world,
            inputs.positions,
            inputs.terrain,
            inputs.heightmaps,
            replay,
            transfer,
        )?;
        for (position, entities, poi) in sidecars {
            self.install_saved_entity_chunk(position, entities);
            self.entity_collision_cache
                .insert(position, OnceLock::new());
            self.poi_chunks.insert(position, poi);
        }
        self.uncommitted_generated_sidecars = true;
        Ok(())
    }

    /// Install one replay into actual typed queues at the captured tick
    /// boundary. The caller must separately reconcile generated terrain,
    /// entities, lighting and holder callbacks as one world transaction.
    /// Every affected chunk must already be resident. Any inconsistency is
    /// rejected before changing the session, and the prepared transfer stays
    /// available for a checked retry. This scans the typed queues; keep
    /// exclusive session ownership on a worker until it completes.
    pub fn apply_generated_tick_transfer(
        &mut self,
        replay: &ReplayedGeneratedTicks,
        transfer: &PreparedGeneratedTickTransfer,
    ) -> Result<()> {
        let stamp = transfer
            .capture
            .data_packs()
            .map(|packs| packs.stamp().clone());
        ensure!(
            self.saved_world_session.is_none() || stamp.is_some(),
            "world data-pack snapshot is required to apply generated ticks"
        );
        let _lease = stamp
            .as_ref()
            .map(|stamp| stamp.lock_current())
            .transpose()?;
        transfer.verify_live_sources(replay, self)?;
        let plan = self.plan_generated_tick_install(transfer, &self.world)?;
        self.install_generated_tick_plan(plan, transfer);
        Ok(())
    }

    /// Install generated terrain, provided heightmaps and replayed ticks in a
    /// private session. This does not reconcile entity or POI sidecars,
    /// block-entity listeners, light-engine history, holder callbacks or disk
    /// state; the caller must finish those effects before publishing or saving
    /// the session. Run with exclusive session ownership on a worker.
    ///
    /// A failed import, stale queue, or conflicting source leaves both the
    /// terrain and every tick queue unchanged. Targets must be covered by the
    /// original live terrain guard and the generated tick replay. The caller
    /// must also verify that `source` and `heightmaps` were produced by that
    /// same completed generation pass; this method cannot establish that link.
    pub fn apply_generated_tick_transfer_with_terrain(
        &mut self,
        source: &native_world::loaded::World,
        positions: &[ChunkPos],
        terrain: &GenerationTerrainGuard,
        heightmaps: &BTreeMap<ChunkPos, native_persistence::heightmap::SpawnHeightmaps>,
        replay: &ReplayedGeneratedTicks,
        transfer: &PreparedGeneratedTickTransfer,
    ) -> Result<()> {
        let stamp = transfer
            .capture
            .data_packs()
            .map(|packs| packs.stamp().clone());
        ensure!(
            self.saved_world_session.is_none() || stamp.is_some(),
            "world data-pack snapshot is required to apply generated terrain"
        );
        let _lease = stamp
            .as_ref()
            .map(|stamp| stamp.lock_current())
            .transpose()?;
        transfer.verify_live_sources(replay, self)?;
        self.verify_generation_terrain(terrain)?;
        ensure!(!positions.is_empty(), "no generated terrain targets");
        let mut seen = BTreeSet::new();
        let mut next = self.world.as_ref().clone();
        let old_count = next.state_count();
        ensure!(
            self.shapes.len() == old_count
                && self.stair_octants.len() == old_count
                && self.outlines.len() == old_count
                && self.fluids.len() == old_count
                && (self.heightmap_tags.is_none() || self.heightmap_flags.len() == old_count),
            "live block registry caches differ"
        );
        for &position in positions {
            ensure!(seen.insert(position), "duplicate generated terrain target");
            ensure!(
                terrain.chunks.contains_key(&position),
                "generated terrain target was not captured"
            );
            ensure!(
                !self.parked_chunks.contains_key(&position)
                    && !self
                        .incoming
                        .iter()
                        .any(|incoming| incoming.pos == position),
                "generated terrain target is parked or pending"
            );
            let change = transfer
                .changes
                .iter()
                .find(|change| change.position == position)
                .context("generated terrain has no corresponding tick transfer")?;
            let in_chunk = |at: &[i32; 3]| {
                at[0].div_euclid(16) == position.x && at[2].div_euclid(16) == position.z
            };
            ensure!(
                !self.sculk_listeners.keys().any(in_chunk)
                    && !self.removed_sculk_listeners.keys().any(in_chunk)
                    && !self.active_sculk_listeners.iter().any(in_chunk),
                "generated terrain has existing listener state"
            );
            if let Some(maps) = heightmaps.get(&position) {
                self.validate_spawn_heightmaps(maps)?;
            } else {
                ensure!(
                    !self.spawn_heightmaps.contains_key(&position),
                    "generated terrain requires replacement heightmaps"
                );
            }
            if let Some(current) = self.world.chunks.get(&position) {
                ensure!(
                    current.status.as_deref() != Some("minecraft:full"),
                    "generated terrain is already FULL"
                );
                let fingerprint = self
                    .world
                    .saved_chunk_source(position)
                    .context("resident protochunk has no saved source")?;
                ensure!(
                    source.saved_chunk_source(position) == Some(fingerprint),
                    "resident protochunk source differs"
                );
                next.chunks.remove(&position);
            } else {
                ensure!(
                    change.before.is_none(),
                    "missing terrain already has a live tick container"
                );
            }
            let current_blocks = self.world.saved_block_ticks.get(&position);
            ensure!(
                current_blocks.is_none()
                    || current_blocks == source.saved_block_ticks.get(&position),
                "generated block tick source differs"
            );
            ensure!(
                self.world.saved_fluid_ticks.get(&position).is_none()
                    || self.world.saved_fluid_ticks.get(&position)
                        == source.saved_fluid_ticks.get(&position),
                "generated fluid tick source differs"
            );
            let current_entities = self.world.saved_block_entities.get(&position);
            ensure!(
                current_entities.is_none()
                    || current_entities == source.saved_block_entities.get(&position),
                "generated block entity source differs"
            );
            ensure!(
                !self.world.live_block_entities.contains_key(&position),
                "generated terrain has live block entity changes"
            );
            let chunk = source
                .chunks
                .get(&position)
                .context("generated terrain is missing")?;
            ensure!(
                chunk.status.as_deref() == Some("minecraft:full"),
                "generated terrain is not FULL"
            );
            ensure!(
                next.import_chunk(source, position)
                    .map_err(|error| anyhow::anyhow!(
                        "cannot import generated terrain at {position:?}: {error}"
                    ))?,
                "generated terrain is already loaded"
            );
        }
        ensure!(
            heightmaps.keys().all(|position| seen.contains(position)),
            "unexpected generated heightmaps"
        );
        let plan = self.plan_generated_tick_install(transfer, &next)?;
        let mut states = Vec::new();
        for (_, state) in next.states().skip(old_count) {
            let shape = super::super::loaded_block_shape(state);
            let unsupported = shape.is_none()
                && native_world::collision::positioned_speleothem_shape(state, glam::IVec3::ZERO)
                    .is_none();
            let stairs = super::super::stair_octants(state, shape.as_deref());
            let outline = super::super::block_outline(state);
            let fluid = super::super::FluidState::from_block(state).ok().flatten();
            let heightmap = self
                .heightmap_tags
                .as_ref()
                .map(|tags| crate::spawn_heightmaps::classify(state, tags).ok());
            states.push((shape, stairs, outline, fluid, heightmap, unsupported));
        }
        let observed_install = self.terrain_journal.as_ref().map(|_| {
            positions
                .iter()
                .map(|&position| crate::observed_terrain::InstalledTerrainChunk {
                    position,
                    before: self.world.chunks.get(&position).cloned(),
                    after: Arc::clone(
                        next.chunks
                            .get(&position)
                            .expect("generated chunk was imported"),
                    ),
                })
                .collect()
        });
        self.world = Arc::new(next);
        if let (Some(journal), Some(chunks)) = (&mut self.terrain_journal, observed_install) {
            journal.record(
                self.tick,
                crate::observed_terrain::TerrainChange::Installed { chunks },
            );
        }
        for (shape, stairs, outline, fluid, heightmap, unsupported) in states {
            self.shapes.push(shape);
            self.stair_octants.push(stairs);
            self.outlines.push(outline);
            self.fluids.push(fluid);
            if let Some(heightmap) = heightmap {
                self.heightmap_flags.push(heightmap);
            }
            self.unsupported_states += usize::from(unsupported);
        }
        self.install_generated_tick_plan(plan, transfer);
        for position in positions {
            self.registered_sculk_chunks.remove(position);
        }
        for (&position, maps) in heightmaps {
            Arc::make_mut(&mut self.spawn_heightmaps).insert(position, Arc::new(maps.clone()));
        }
        self.sky_lighting.streaming_changed();
        self.revision += 1;
        self.respawn_revision += 1;
        Ok(())
    }

    fn generated_tick_entries(
        &self,
        targets: &BTreeSet<ChunkPos>,
    ) -> (Vec<BlockEntry>, Vec<FluidEntry>) {
        let mut blocks = Vec::new();
        macro_rules! collect {
            ($active:expr, $deferred:expr, $wrap:expr) => {
                for (deferred, queue) in [(false, &$active), (true, &$deferred)] {
                    for (&order, &value) in queue {
                        let tick: CollectedBlockTick = $wrap(value);
                        if targets.contains(&chunk(tick.identity().1)) {
                            blocks.push(BlockEntry {
                                order,
                                tick,
                                deferred,
                            });
                        }
                    }
                }
            };
        }
        collect!(
            self.inert_block_ticks,
            self.inert_block_deferred,
            CollectedBlockTick::Inert
        );
        collect!(
            self.sand_ticks,
            self.sand_deferred,
            CollectedBlockTick::Sand
        );
        collect!(
            self.button_ticks,
            self.button_deferred,
            CollectedBlockTick::Button
        );
        collect!(self.soil_ticks, self.soil_deferred, |(pos, kind)| {
            CollectedBlockTick::Soil(pos, kind)
        });
        collect!(
            self.lamp_ticks,
            self.lamp_deferred,
            CollectedBlockTick::Lamp
        );
        collect!(self.ice_ticks, self.ice_deferred, CollectedBlockTick::Ice);
        collect!(
            self.bubble_ticks,
            self.bubble_deferred,
            CollectedBlockTick::Bubble
        );
        collect!(
            self.sensor_ticks,
            self.sensor_deferred,
            CollectedBlockTick::Sensor
        );
        collect!(
            self.leaf_ticks,
            self.leaf_deferred,
            CollectedBlockTick::Leaf
        );
        collect!(
            self.speleothem_ticks,
            self.speleothem_deferred,
            CollectedBlockTick::Speleothem
        );
        let fluids = self
            .fluid_ticks
            .iter()
            .filter_map(|(&order, value)| {
                targets
                    .contains(&chunk([value.key.x, value.key.y, value.key.z]))
                    .then_some(FluidEntry {
                        order,
                        tick: value.key,
                    })
            })
            .collect();
        (blocks, fluids)
    }

    fn generated_block_slot_occupied(&self, entry: BlockEntry) -> bool {
        macro_rules! has {
            ($active:expr, $deferred:expr) => {
                if entry.deferred {
                    $deferred.contains_key(&entry.order)
                } else {
                    $active.contains_key(&entry.order)
                }
            };
        }
        match entry.tick {
            CollectedBlockTick::Inert(_) => has!(self.inert_block_ticks, self.inert_block_deferred),
            CollectedBlockTick::Sand(_) => has!(self.sand_ticks, self.sand_deferred),
            CollectedBlockTick::Button(_) => has!(self.button_ticks, self.button_deferred),
            CollectedBlockTick::Soil(..) => has!(self.soil_ticks, self.soil_deferred),
            CollectedBlockTick::Lamp(_) => has!(self.lamp_ticks, self.lamp_deferred),
            CollectedBlockTick::Ice(_) => has!(self.ice_ticks, self.ice_deferred),
            CollectedBlockTick::Bubble(_) => has!(self.bubble_ticks, self.bubble_deferred),
            CollectedBlockTick::Sensor(_) => has!(self.sensor_ticks, self.sensor_deferred),
            CollectedBlockTick::Leaf(_) => has!(self.leaf_ticks, self.leaf_deferred),
            CollectedBlockTick::Speleothem(_) => {
                has!(self.speleothem_ticks, self.speleothem_deferred)
            }
        }
    }

    fn plan_generated_tick_install(
        &self,
        transfer: &PreparedGeneratedTickTransfer,
        world: &native_world::loaded::World,
    ) -> Result<GeneratedTickInstall> {
        let targets: BTreeSet<_> = transfer.changes.iter().map(|c| c.position).collect();
        if targets.is_empty() {
            return Ok(GeneratedTickInstall {
                old_blocks: Vec::new(),
                old_fluids: Vec::new(),
                new_blocks: Vec::new(),
                new_fluids: Vec::new(),
                old_block_ids: Vec::new(),
                old_fluid_ids: Vec::new(),
                new_block_ids: Vec::new(),
                new_fluid_ids: Vec::new(),
                pending: Vec::new(),
                block_sequence: self.block_tick_sequence,
                fluid_sequence: self.fluid_sequence,
            });
        }
        for position in &targets {
            let terrain = world
                .chunks
                .get(position)
                .or_else(|| self.parked_chunks.get(position))
                .with_context(|| {
                    format!("generated tick terrain is not resident at {position:?}")
                })?;
            ensure!(
                terrain.status.as_deref() == Some("minecraft:full"),
                "generated tick terrain is not FULL"
            );
        }
        let (old_blocks, old_fluids) = self.generated_tick_entries(&targets);
        let mut available_blocks: BTreeMap<_, VecDeque<_>> = BTreeMap::new();
        for &entry in &old_blocks {
            let (id, position) = entry.tick.identity();
            available_blocks
                .entry((entry.order.0, entry.order.1, entry.order.2, id, position))
                .or_default()
                .push_back(entry);
        }
        let mut available_fluids: BTreeMap<_, VecDeque<_>> = BTreeMap::new();
        for &entry in &old_fluids {
            available_fluids
                .entry((entry.order.0, entry.order.1, entry.order.2, entry.tick))
                .or_default()
                .push_back(entry);
        }
        let registered: BTreeSet<_> = transfer
            .history
            .steps
            .iter()
            .filter_map(|step| match step {
                ReplayedGeneratedTickStep::InitialRegistration { position, .. }
                | ReplayedGeneratedTickStep::Registration { position, .. } => Some(*position),
                _ => None,
            })
            .collect();
        let mut registrations = BTreeMap::new();
        for step in &transfer.history.steps {
            let (position, ticks) = match step {
                ReplayedGeneratedTickStep::InitialRegistration { position, .. } => (
                    *position,
                    transfer
                        .history
                        .initial
                        .get(position)
                        .context("initial generated ticks are missing")?,
                ),
                ReplayedGeneratedTickStep::Registration {
                    position, ticks, ..
                } => (*position, ticks.as_ref()),
                _ => continue,
            };
            registrations.entry(position).or_insert(ticks);
        }
        let mut plan = GeneratedTickInstall {
            old_blocks,
            old_fluids,
            new_blocks: Vec::new(),
            new_fluids: Vec::new(),
            old_block_ids: Vec::new(),
            old_fluid_ids: Vec::new(),
            new_block_ids: Vec::new(),
            new_fluid_ids: Vec::new(),
            pending: Vec::new(),
            block_sequence: self.block_tick_sequence,
            fluid_sequence: self.fluid_sequence,
        };
        let mut used_blocks = BTreeSet::new();
        let mut used_fluids = BTreeSet::new();
        for change in &transfer.changes {
            if let Some(before) = &change.before {
                for (position, kind) in before.blocks.identities() {
                    plan.old_block_ids.push(
                        generated_block_key(&identity(kind, *position))
                            .context("unsupported old block tick identity")?,
                    );
                }
                for (position, kind) in before.fluids.identities() {
                    plan.old_fluid_ids.push(
                        generated_fluid_key(&identity(kind, *position))
                            .context("unsupported old fluid tick identity")?,
                    );
                }
            } else {
                // A newly registered container may already have a saved disk
                // source in the resident world. It must be a prefix of the
                // actual first registration, even if it was later unpacked.
                let registered_ticks = registrations
                    .get(&change.position)
                    .context("new generated container has no registration")?;
                let blocks = world
                    .saved_block_ticks
                    .get(&change.position)
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .map(|tick| SavedTick {
                        kind: tick.block.clone(),
                        position: tick.position,
                        delay: tick.delay,
                        priority: tick.priority,
                    })
                    .collect();
                let fluids = world
                    .saved_fluid_ticks
                    .get(&change.position)
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .map(|tick| SavedTick {
                        kind: tick.fluid.clone(),
                        position: tick.position,
                        delay: tick.delay,
                        priority: tick.priority,
                    })
                    .collect();
                let source_blocks = ChunkTicks::from_saved(change.position, blocks)?;
                let source_fluids = ChunkTicks::from_saved(change.position, fluids)?;
                let source_blocks = source_blocks
                    .pending_saved()
                    .context("missing source block ticks")?;
                let source_fluids = source_fluids
                    .pending_saved()
                    .context("missing source fluid ticks")?;
                ensure!(
                    registered_ticks
                        .blocks
                        .pending_saved()
                        .is_some_and(|saved| saved.starts_with(source_blocks))
                        && registered_ticks
                            .fluids
                            .pending_saved()
                            .is_some_and(|saved| saved.starts_with(source_fluids)),
                    "generated registration does not preserve the resident saved ticks"
                );
            }
            for (position, kind) in change.after.blocks.identities() {
                plan.new_block_ids.push(
                    generated_block_key(&identity(kind, *position))
                        .context("unsupported new block tick identity")?,
                );
            }
            for (position, kind) in change.after.fluids.identities() {
                plan.new_fluid_ids.push(
                    generated_fluid_key(&identity(kind, *position))
                        .context("unsupported new fluid tick identity")?,
                );
            }
            let old_pending = self.pending_saved_tick_activation.get(&change.position);
            let registered_at = if registered.contains(&change.position) {
                self.scheduled_tick()
            } else {
                old_pending.map_or(self.scheduled_tick(), |pending| pending.registered_at)
            };
            let pending = match (
                change.after.blocks.pending_saved(),
                change.after.fluids.pending_saved(),
            ) {
                (Some(blocks), Some(fluids)) => {
                    let source_blocks = old_pending.map_or_else(
                        || {
                            world
                                .saved_block_ticks
                                .get(&change.position)
                                .cloned()
                                .unwrap_or_default()
                        },
                        |old| old.source_blocks().to_vec(),
                    );
                    let source_fluids = old_pending.map_or_else(
                        || {
                            world
                                .saved_fluid_ticks
                                .get(&change.position)
                                .cloned()
                                .unwrap_or_default()
                        },
                        |old| old.source_fluids().to_vec(),
                    );
                    let blocks: Vec<_> = blocks
                        .iter()
                        .map(|tick| SavedBlockTick {
                            block: tick.kind.clone(),
                            position: tick.position,
                            delay: tick.delay,
                            priority: tick.priority,
                        })
                        .collect();
                    let fluids: Vec<_> = fluids
                        .iter()
                        .map(|tick| SavedFluidTick {
                            fluid: tick.kind.clone(),
                            position: tick.position,
                            delay: tick.delay,
                            priority: tick.priority,
                        })
                        .collect();
                    let source = (source_blocks != blocks || source_fluids != fluids)
                        .then_some((source_blocks, source_fluids));
                    Some(PendingSavedTickActivation {
                        registered_at,
                        blocks,
                        fluids,
                        source,
                    })
                }
                (None, None) => None,
                _ => anyhow::bail!("generated block and fluid activation differ"),
            };
            let block_saved = change.after.blocks.pending_saved().unwrap_or_default();
            let fluid_saved = change.after.fluids.pending_saved().unwrap_or_default();
            let block_keys = change
                .after_typed
                .blocks
                .pending
                .as_deref()
                .unwrap_or_default();
            let fluid_keys = change
                .after_typed
                .fluids
                .pending
                .as_deref()
                .unwrap_or_default();
            ensure!(
                block_saved.len() == block_keys.len() && fluid_saved.len() == fluid_keys.len(),
                "generated pending types differ"
            );
            let registration_time =
                i64::try_from(i128::from(transfer.capture.base_time) + registered_at)
                    .context("generated tick registration time overflow")?;
            let mut block_times =
                Vec::with_capacity(block_saved.len() + change.after.blocks.queued_ticks().len());
            for (index, (tick, &key)) in block_saved.iter().zip(block_keys).enumerate() {
                registration_time
                    .checked_add(i64::from(tick.delay))
                    .context("pending block tick time overflow")?;
                block_times.push((
                    registered_at + i128::from(tick.delay),
                    tick.priority,
                    index as i64 - block_saved.len() as i64,
                    key,
                ));
            }
            ensure!(
                change.after.blocks.queued_ticks().len() == change.after_typed.blocks.queued.len(),
                "generated queued block types differ"
            );
            for (tick, &key) in change
                .after
                .blocks
                .queued_ticks()
                .iter()
                .zip(&change.after_typed.blocks.queued)
            {
                block_times.push((
                    i128::from(tick.trigger) - i128::from(transfer.capture.base_time),
                    tick.priority,
                    tick.sub_tick,
                    key,
                ));
            }
            for (due, priority, subtick, tick) in block_times {
                let (id, position) = tick.identity();
                let previous = available_blocks
                    .get_mut(&(due, priority, subtick, id, position))
                    .and_then(VecDeque::pop_front);
                let entry = if let Some(entry) = previous {
                    entry
                } else {
                    let first = plan.block_sequence;
                    loop {
                        let order = (due, priority, subtick, plan.block_sequence);
                        plan.block_sequence = plan.block_sequence.wrapping_add(1);
                        let candidate = BlockEntry {
                            order,
                            tick,
                            deferred: false,
                        };
                        let slot = (block_tag(tick), false, order);
                        if !used_blocks.contains(&slot)
                            && !self.generated_block_slot_occupied(candidate)
                        {
                            break candidate;
                        }
                        ensure!(
                            plan.block_sequence != first,
                            "no free generated block tick order"
                        );
                    }
                };
                let slot = (block_tag(tick), entry.deferred, entry.order);
                ensure!(
                    used_blocks.insert(slot),
                    "duplicate generated block tick order"
                );
                plan.new_blocks.push(entry);
            }
            let mut fluid_times =
                Vec::with_capacity(fluid_saved.len() + change.after.fluids.queued_ticks().len());
            for (index, (tick, &key)) in fluid_saved.iter().zip(fluid_keys).enumerate() {
                registration_time
                    .checked_add(i64::from(tick.delay))
                    .context("pending fluid tick time overflow")?;
                fluid_times.push((
                    registered_at + i128::from(tick.delay),
                    tick.priority,
                    index as i64 - fluid_saved.len() as i64,
                    key,
                ));
            }
            ensure!(
                change.after.fluids.queued_ticks().len() == change.after_typed.fluids.queued.len(),
                "generated queued fluid types differ"
            );
            for (tick, &key) in change
                .after
                .fluids
                .queued_ticks()
                .iter()
                .zip(&change.after_typed.fluids.queued)
            {
                fluid_times.push((
                    i128::from(tick.trigger) - i128::from(transfer.capture.base_time),
                    tick.priority,
                    tick.sub_tick,
                    key,
                ));
            }
            for (due, priority, subtick, tick) in fluid_times {
                let previous = available_fluids
                    .get_mut(&(due, priority, subtick, tick))
                    .and_then(VecDeque::pop_front);
                let entry = if let Some(entry) = previous {
                    entry
                } else {
                    let first = plan.fluid_sequence;
                    loop {
                        let order = (due, priority, subtick, plan.fluid_sequence);
                        plan.fluid_sequence = plan.fluid_sequence.wrapping_add(1);
                        if !used_fluids.contains(&order) && !self.fluid_ticks.contains_key(&order) {
                            break FluidEntry { order, tick };
                        }
                        ensure!(
                            plan.fluid_sequence != first,
                            "no free generated fluid tick order"
                        );
                    }
                };
                ensure!(
                    used_fluids.insert(entry.order),
                    "duplicate generated fluid tick order"
                );
                plan.new_fluids.push(entry);
            }
            plan.pending.push((change.position, pending));
        }
        ensure!(
            available_blocks
                .values()
                .flatten()
                .all(|entry| !entry.deferred),
            "generated transfer would discard a deferred block tick"
        );
        Ok(plan)
    }

    fn install_generated_tick_plan(
        &mut self,
        plan: GeneratedTickInstall,
        transfer: &PreparedGeneratedTickTransfer,
    ) {
        for entry in plan.old_blocks {
            self.remove_generated_block_entry(entry);
        }
        for entry in plan.old_fluids {
            self.fluid_ticks.remove(&entry.order);
        }
        for tick in plan.old_block_ids {
            self.set_generated_block_identity(tick, false);
        }
        for tick in plan.old_fluid_ids {
            self.fluid_pending.remove(&tick);
        }
        for entry in plan.new_blocks {
            self.insert_generated_block_entry(entry);
        }
        for entry in plan.new_fluids {
            self.fluid_ticks
                .insert(entry.order, ScheduledFluid { key: entry.tick });
        }
        for tick in plan.new_block_ids {
            self.set_generated_block_identity(tick, true);
        }
        for tick in plan.new_fluid_ids {
            self.fluid_pending.insert(tick);
        }
        for (position, pending) in plan.pending {
            if let Some(pending) = pending {
                self.pending_saved_tick_activation.insert(position, pending);
            } else {
                self.pending_saved_tick_activation.remove(&position);
            }
            self.fluid_chunks_seen.insert(position);
            self.tick_dirty_chunks.insert(position);
        }
        self.block_tick_sequence = plan.block_sequence;
        self.fluid_sequence = plan.fluid_sequence;
        self.next_sub_tick = transfer.next_sub_tick;
        self.generated_block_order
            .as_mut()
            .expect("verified generated block index")
            .queue = Arc::clone(&transfer.blocks);
        self.generated_fluid_order
            .as_mut()
            .expect("verified generated fluid index")
            .queue = Arc::clone(&transfer.fluids);
    }

    fn remove_generated_block_entry(&mut self, entry: BlockEntry) {
        macro_rules! remove {
            ($active:expr, $deferred:expr) => {
                if entry.deferred {
                    $deferred.remove(&entry.order);
                } else {
                    $active.remove(&entry.order);
                }
            };
        }
        match entry.tick {
            CollectedBlockTick::Inert(_) => {
                remove!(self.inert_block_ticks, self.inert_block_deferred)
            }
            CollectedBlockTick::Sand(_) => remove!(self.sand_ticks, self.sand_deferred),
            CollectedBlockTick::Button(_) => remove!(self.button_ticks, self.button_deferred),
            CollectedBlockTick::Soil(..) => remove!(self.soil_ticks, self.soil_deferred),
            CollectedBlockTick::Lamp(_) => remove!(self.lamp_ticks, self.lamp_deferred),
            CollectedBlockTick::Ice(_) => remove!(self.ice_ticks, self.ice_deferred),
            CollectedBlockTick::Bubble(_) => remove!(self.bubble_ticks, self.bubble_deferred),
            CollectedBlockTick::Sensor(_) => remove!(self.sensor_ticks, self.sensor_deferred),
            CollectedBlockTick::Leaf(_) => remove!(self.leaf_ticks, self.leaf_deferred),
            CollectedBlockTick::Speleothem(_) => {
                remove!(self.speleothem_ticks, self.speleothem_deferred)
            }
        }
    }

    fn insert_generated_block_entry(&mut self, entry: BlockEntry) {
        macro_rules! insert {
            ($active:expr, $deferred:expr, $value:expr) => {
                if entry.deferred {
                    $deferred.insert(entry.order, $value);
                } else {
                    $active.insert(entry.order, $value);
                }
            };
        }
        match entry.tick {
            CollectedBlockTick::Inert(key) => {
                insert!(self.inert_block_ticks, self.inert_block_deferred, key)
            }
            CollectedBlockTick::Sand(key) => insert!(self.sand_ticks, self.sand_deferred, key),
            CollectedBlockTick::Button(key) => {
                insert!(self.button_ticks, self.button_deferred, key)
            }
            CollectedBlockTick::Soil(pos, kind) => {
                insert!(self.soil_ticks, self.soil_deferred, (pos, kind))
            }
            CollectedBlockTick::Lamp(key) => insert!(self.lamp_ticks, self.lamp_deferred, key),
            CollectedBlockTick::Ice(key) => insert!(self.ice_ticks, self.ice_deferred, key),
            CollectedBlockTick::Bubble(key) => {
                insert!(self.bubble_ticks, self.bubble_deferred, key)
            }
            CollectedBlockTick::Sensor(key) => {
                insert!(self.sensor_ticks, self.sensor_deferred, key)
            }
            CollectedBlockTick::Leaf(key) => insert!(self.leaf_ticks, self.leaf_deferred, key),
            CollectedBlockTick::Speleothem(key) => {
                insert!(self.speleothem_ticks, self.speleothem_deferred, key)
            }
        }
    }

    fn set_generated_block_identity(&mut self, tick: CollectedBlockTick, present: bool) {
        macro_rules! set {
            ($set:expr, $key:expr) => {
                if present {
                    $set.insert($key);
                } else {
                    $set.remove(&$key);
                }
            };
        }
        match tick {
            CollectedBlockTick::Inert(key) => set!(self.inert_block_pending, key),
            CollectedBlockTick::Sand(key) => set!(self.sand_pending, key),
            CollectedBlockTick::Button(key) => set!(self.button_pending, key),
            CollectedBlockTick::Soil(pos, kind) => {
                set!(self.soil_pending, (pos.x, pos.y, pos.z, kind))
            }
            CollectedBlockTick::Lamp(key) => set!(self.lamp_pending, key),
            CollectedBlockTick::Ice(key) => set!(self.ice_pending, key),
            CollectedBlockTick::Bubble(key) => set!(self.bubble_pending, key),
            CollectedBlockTick::Sensor(key) => set!(self.sensor_pending, key),
            CollectedBlockTick::Leaf(key) => set!(self.leaf_pending, key),
            CollectedBlockTick::Speleothem(key) => set!(self.speleothem_pending, key),
        }
    }
}
