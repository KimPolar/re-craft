//! Incremental structure-start and reference generation for fresh chunks.
//!
//! This batch produces intermediate structure data only. It does not place
//! blocks, persist chunks, or make a world safe to open.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use native_core::beardifier::{Beardifier, PieceProjection, StructurePiece, TerrainAdjustment};
use native_persistence::heightmap::BlockHeightFlags;
use native_resources::{
    carver::{schedule::CarverCache, tags::CarverBlockTags},
    density::DensityEvaluator,
    packs::{ResourceId, ResourceProvider},
    structure_biomes::StructureBiomes,
    structure_decoration::{StructureDecorationEntry, StructureDecorationSchedule},
    structure_placement::{StructureSetCache, StructureSetStart},
    structure_start::SimpleStructureStart,
    surface_pass::SurfaceStageChunk,
};
use native_world::loaded::ChunkPos;
use serde_json::Value;

use super::{
    BiomeNeighborhood, CarverBlockState, PreparedStructureStart, TerrainGenerator,
    schedule::{GenerationSchedule, GenerationStage},
    structure_references::{
        OrderedStructureReferences, StructureReferences, StructureStartBounds,
        collect_ordered_structure_references, collect_references_with_identity_hashes,
    },
};

/// Supported simple starts by structure key for a single source chunk.
pub type SimpleStarts = BTreeMap<ResourceId, SimpleStructureStart>;
/// Multi-piece ocean-ruin starts belonging to one source chunk.
pub type OceanRuinStarts = BTreeMap<ResourceId, super::ocean_ruin::PreparedStart>;
/// Multi-piece mineshaft starts belonging to one source chunk.
pub type MineshaftStarts = BTreeMap<ResourceId, super::mineshaft::PreparedStart>;
/// Multi-piece jigsaw starts belonging to one source chunk.
pub type JigsawStarts = BTreeMap<ResourceId, super::jigsaw::PreparedStart>;
/// Ruined-portal starts retained with their original template and piece.
pub type RuinedPortalStarts = BTreeMap<ResourceId, super::ruined_portal::PreparedStart>;
/// Shipwreck starts retained until their templates can be decorated and saved.
pub type ShipwreckStarts = BTreeMap<ResourceId, super::shipwreck::PreparedStart>;

/// Identity of a referenced structure start, including its source chunk.
pub type TerrainStartKey = (ResourceId, ChunkPos);

/// A structure start's current single-piece bounds during a decoration pass.
pub type StructurePieceRevision = (TerrainStartKey, native_core::beardifier::BoundingBox);

/// A registry-indexed structure with its referenced starts in Java's set
/// order. All starts share the random stream seeded by `entry`.
pub struct PlannedStructureDecoration<'a> {
    pub entry: &'a StructureDecorationEntry,
    pub starts: Vec<&'a SimpleStructureStart>,
}

/// One referenced start, retaining all of its pieces and source metadata.
#[derive(Clone, Copy)]
pub enum PlannedStructureStart<'a> {
    Simple(&'a SimpleStructureStart),
    OceanRuin(&'a super::ocean_ruin::PreparedStart),
    Mineshaft(&'a super::mineshaft::PreparedStart),
    Jigsaw(&'a super::jigsaw::PreparedStart),
    RuinedPortal(&'a super::ruined_portal::PreparedStart),
    Shipwreck(&'a super::shipwreck::PreparedStart),
}

impl PlannedStructureStart<'_> {
    pub fn chunk(&self) -> [i32; 2] {
        match self {
            Self::Simple(start) => start.chunk,
            Self::OceanRuin(start) => start.chunk,
            Self::Mineshaft(start) => start.chunk,
            Self::Jigsaw(start) => start.chunk,
            Self::RuinedPortal(start) => start.chunk,
            Self::Shipwreck(start) => start.chunk,
        }
    }

    fn terrain_pieces(&self) -> Result<Vec<StructurePiece>> {
        let piece = |bounds, adjustment| StructurePiece {
            bounds,
            adjustment,
            ground_delta: 0,
            projection: PieceProjection::NonPool,
            junctions: Vec::new(),
        };
        Ok(match self {
            Self::Simple(start) => vec![start.terrain_piece()],
            Self::OceanRuin(start) => start
                .pieces
                .iter()
                .map(|value| piece(value.bounds, start.terrain_adjustment))
                .collect(),
            Self::Mineshaft(start) => start
                .pieces
                .iter()
                .map(|value| piece(value.piece.bounds, start.terrain_adjustment))
                .collect(),
            Self::Jigsaw(start) => start.terrain_pieces()?,
            Self::RuinedPortal(start) => {
                vec![piece(start.piece.bounds, start.terrain_adjustment)]
            }
            Self::Shipwreck(start) => vec![piece(start.bounds, start.terrain_adjustment)],
        })
    }
}

impl PreparedStructureStart {
    /// Borrow this retained start in the mixed decoration plan.
    pub fn planned(&self) -> PlannedStructureStart<'_> {
        match self {
            Self::Simple(start) => PlannedStructureStart::Simple(start),
            Self::OceanRuin(start) => PlannedStructureStart::OceanRuin(start),
            Self::Mineshaft(start) => PlannedStructureStart::Mineshaft(start),
            Self::Jigsaw(start) => PlannedStructureStart::Jigsaw(start),
            Self::RuinedPortal(start) => PlannedStructureStart::RuinedPortal(start),
            Self::Shipwreck(start) => PlannedStructureStart::Shipwreck(start),
        }
    }
}

/// A complete, immutable start stage for one newly generated source chunk.
/// This preserves the generated pieces but does not authorize a world save.
#[derive(Clone)]
pub struct CapturedStructureStarts {
    position: ChunkPos,
    starts: BTreeMap<ResourceId, PreparedStructureStart>,
    bounds: Vec<StructureStartBounds>,
}

impl CapturedStructureStarts {
    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn starts(&self) -> &BTreeMap<ResourceId, PreparedStructureStart> {
        &self.starts
    }

    /// Retain the original generation order for reference collection.
    pub fn reference_bounds(&self) -> &[StructureStartBounds] {
        &self.bounds
    }

    pub fn terrain_pieces(&self, id: &ResourceId) -> Result<Vec<StructurePiece>> {
        self.starts
            .get(id)
            .context("generated structure start is missing")?
            .planned()
            .terrain_pieces()
    }

    /// Encode retained starts and supplied ordered references for a private
    /// chunk draft. The caller must verify reference sources and save safety.
    pub fn structure_data(
        &self,
        references: &OrderedStructureReferences,
    ) -> Result<native_persistence::nbt::Tag> {
        super::structure_data::pack_captured_structure_data(self.position, &self.starts, references)
    }

    /// Retain successful decoration changes without changing the reference
    /// bounds captured before decoration. Every update is validated before a
    /// new revision is returned; the original remains untouched on failure.
    pub fn with_decoration_updates(
        &self,
        updates: &BTreeMap<ResourceId, PreparedStructureStart>,
    ) -> Result<Self> {
        for (id, updated) in updates {
            let original = self
                .starts
                .get(id)
                .context("generated structure start is missing")?;
            ensure!(
                updated.planned().chunk() == [self.position.x, self.position.z],
                "generated structure source differs"
            );
            super::ore::validate_captured_decoration_update(original, updated)?;
        }
        let mut result = self.clone();
        for (id, updated) in updates {
            result.starts.insert(id.clone(), updated.clone());
        }
        Ok(result)
    }
}

/// Starts for one registry entry in Java's reference-set order.
pub struct PlannedMixedStructureDecoration<'a> {
    pub entry: &'a StructureDecorationEntry,
    pub starts: Vec<PlannedStructureStart<'a>>,
}

/// Structure and terrain coverage required by a set of later chunk stages.
/// This uses the same dependency expansion as the generation scheduler.
pub struct StructurePreparationPlan {
    starts: BTreeSet<ChunkPos>,
    references: BTreeSet<ChunkPos>,
    terrain: BTreeSet<ChunkPos>,
}

impl StructurePreparationPlan {
    pub fn new(requests: impl IntoIterator<Item = (ChunkPos, GenerationStage)>) -> Result<Self> {
        let mut schedule = GenerationSchedule::new();
        schedule.request_many(requests)?;
        ensure!(schedule.requested_chunks() > 0, "no generation requests");
        let mut plan = Self {
            starts: BTreeSet::new(),
            references: BTreeSet::new(),
            terrain: BTreeSet::new(),
        };
        for (pos, stage) in schedule.requirements() {
            if stage >= GenerationStage::StructureStarts {
                plan.starts.insert(pos);
            }
            if stage >= GenerationStage::StructureReferences {
                plan.references.insert(pos);
            }
            if stage >= GenerationStage::Terrain {
                plan.terrain.insert(pos);
            }
        }
        Ok(plan)
    }

    pub fn starts(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.starts.iter().copied()
    }
    pub fn references(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.references.iter().copied()
    }
    pub fn terrain(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.terrain.iter().copied()
    }

    /// Request all prerequisites together; coordinate failures leave the
    /// structure batch's existing schedule unchanged.
    pub fn request_structures(&self, batch: &mut StructureGenerationBatch) -> Result<()> {
        ensure!(
            !batch.failed,
            "structure batch failed and must be discarded"
        );
        let requests = self
            .starts()
            .map(|pos| (pos, GenerationStage::StructureStarts))
            .chain(
                self.references()
                    .map(|pos| (pos, GenerationStage::StructureReferences)),
            );
        batch.schedule.request_many(requests)
    }

    /// Transfer completed structure work when all terrain orders are known to
    /// be independent of Java's identity-dependent iteration order.
    pub fn into_terrain_batch(
        &self,
        batch: StructureGenerationBatch,
        tags: CarverBlockTags,
        dimension: &str,
    ) -> Result<super::FreshTerrainBatch> {
        ensure!(
            batch.is_complete(),
            "structure batch has unfinished or failed work"
        );
        ensure!(
            self.starts().all(|pos| batch.has_starts(pos)),
            "structure starts required by plan are missing"
        );
        ensure!(
            self.references().all(|pos| batch.references(pos).is_some()),
            "structure references required by plan are missing"
        );
        super::FreshTerrainBatch::new_with_unambiguous_structures(
            batch,
            self.terrain(),
            tags,
            dimension,
        )
    }

    /// Keep structure generation state for later requests. The terrain
    /// generator must be the paired generator compiled from the same stack.
    pub fn into_expandable_terrain_batch(
        &self,
        structures: StructureGenerationBatch,
        terrain_generator: TerrainGenerator,
        tags: CarverBlockTags,
        dimension: &str,
    ) -> Result<super::FreshTerrainBatch> {
        ensure!(
            Arc::ptr_eq(
                &structures.generator.pair_identity,
                &terrain_generator.pair_identity
            ),
            "structure and terrain generators are not paired"
        );
        let stages = structures.prepare_additional_stages(self, None)?;
        super::FreshTerrainBatch::new_with_retained_structures(
            terrain_generator,
            structures,
            stages,
            tags,
            dimension,
        )
    }
}

/// Rigid pieces are summed from zero before junctions. Two initial terms
/// commute, but junctions from different kinds cannot generally commute
/// after a nonzero rigid sum because floating-point addition is not associative.
pub(super) fn terrain_contributions_commute(
    counts: impl IntoIterator<Item = (usize, usize)>,
) -> bool {
    let mut rigid_total = 0usize;
    let mut junction_total = 0usize;
    let mut rigid_kinds = 0usize;
    let mut junction_kinds = 0usize;
    for (rigids, junctions) in counts {
        rigid_total = rigid_total.saturating_add(rigids);
        junction_total = junction_total.saturating_add(junctions);
        rigid_kinds += usize::from(rigids > 0);
        junction_kinds += usize::from(junctions > 0);
    }
    (rigid_kinds <= 1 || rigid_total <= 2)
        && (junction_kinds <= 1 || (rigid_total == 0 && junction_total <= 2))
}

/// Different structure kinds can be reordered when none of their possible
/// nonzero contributions overlap. Unknown or overflowing bounds are rejected.
pub(super) fn terrain_supports_disjoint(
    supports: &BTreeMap<ResourceId, Option<Vec<native_core::beardifier::BoundingBox>>>,
) -> bool {
    let mut previous: Vec<&[native_core::beardifier::BoundingBox]> = Vec::new();
    for regions in supports.values() {
        let Some(regions) = regions.as_deref() else {
            return false;
        };
        if previous.iter().any(|other| {
            regions
                .iter()
                .any(|region| other.iter().any(|value| region.intersects(value)))
        }) {
            return false;
        }
        previous.push(regions);
    }
    true
}

/// Validated structure stages retained for an intermediate terrain batch.
#[derive(Default)]
pub(super) struct PreparedStructureStages {
    pub(super) starts: BTreeMap<ChunkPos, SimpleStarts>,
    pub(super) ocean_starts: BTreeMap<ChunkPos, OceanRuinStarts>,
    pub(super) mineshafts: BTreeMap<ChunkPos, MineshaftStarts>,
    pub(super) jigsaw_starts: BTreeMap<ChunkPos, JigsawStarts>,
    pub(super) ruined_portal_starts: BTreeMap<ChunkPos, RuinedPortalStarts>,
    pub(super) shipwreck_starts: BTreeMap<ChunkPos, ShipwreckStarts>,
    pub(super) huts: BTreeMap<TerrainStartKey, super::SavedSwampHutPiece>,
    pub(super) references: BTreeMap<ChunkPos, OrderedStructureReferences>,
    pub(super) terrain: BTreeMap<ChunkPos, Arc<Beardifier>>,
}

impl PreparedStructureStages {
    pub(super) fn ensure_no_shipwreck_references(&self, pos: ChunkPos) -> Result<()> {
        ensure!(
            !self.shipwreck_starts.contains_key(&pos),
            "shipwreck structure saving is not yet supported"
        );
        let references = self
            .references
            .get(&pos)
            .context("structure references are unavailable")?;
        for (id, sources) in references.membership() {
            for &packed in sources {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                ensure!(
                    !self
                        .shipwreck_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "shipwreck structure decoration is not yet supported"
                );
            }
        }
        Ok(())
    }
    fn ensure_jigsaw_decoration_supported(&self, pos: ChunkPos) -> Result<()> {
        self.ensure_no_shipwreck_references(pos)?;
        let references = self
            .references
            .get(&pos)
            .context("structure references are unavailable")?;
        for (id, sources) in references.membership() {
            for &packed in sources {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                ensure!(
                    !self
                        .jigsaw_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "jigsaw structure decoration is not yet supported"
                );
                ensure!(
                    !self
                        .ruined_portal_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "ruined portal structure decoration is not yet supported"
                );
            }
        }
        Ok(())
    }

    pub(super) fn has_mineshaft_reference(&self, pos: ChunkPos) -> Result<bool> {
        let references = self
            .references
            .get(&pos)
            .context("structure references are unavailable")?;
        Ok(references.membership().iter().any(|(id, sources)| {
            sources.iter().any(|&packed| {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                self.mineshafts
                    .get(&source)
                    .is_some_and(|starts| starts.contains_key(id))
            })
        }))
    }

    fn insert_ocean_starts(&mut self, pos: ChunkPos, starts: OceanRuinStarts) -> Result<()> {
        ensure!(
            self.starts.contains_key(&pos),
            "structure start chunk is missing"
        );
        ensure!(
            !self.ocean_starts.contains_key(&pos),
            "ocean ruin starts already prepared"
        );
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "ocean ruin belongs to another chunk"
            );
            ensure!(
                !self.starts[&pos].contains_key(id)
                    && !self
                        .mineshafts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id))
                    && !self
                        .jigsaw_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id))
                    && !self
                        .ruined_portal_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id))
                    && !self
                        .shipwreck_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id)),
                "duplicate structure start"
            );
            ensure!(!start.pieces.is_empty(), "ocean ruin start has no pieces");
            for piece in &start.pieces {
                super::ocean_ruin::SavedOceanRuinPiece::capture(piece)?;
            }
        }
        if !starts.is_empty() {
            self.ocean_starts.insert(pos, starts);
        }
        Ok(())
    }

    fn insert_mineshaft_starts(&mut self, pos: ChunkPos, starts: MineshaftStarts) -> Result<()> {
        ensure!(
            self.starts.contains_key(&pos),
            "structure start chunk is missing"
        );
        ensure!(
            !self.mineshafts.contains_key(&pos),
            "mineshaft starts already prepared"
        );
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "mineshaft belongs to another chunk"
            );
            ensure!(
                !self.starts[&pos].contains_key(id)
                    && !self
                        .ocean_starts
                        .get(&pos)
                        .is_some_and(|ocean| ocean.contains_key(id))
                    && !self
                        .jigsaw_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id))
                    && !self
                        .ruined_portal_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id))
                    && !self
                        .shipwreck_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id)),
                "duplicate structure start"
            );
            start.to_tag(id)?;
        }
        if !starts.is_empty() {
            self.mineshafts.insert(pos, starts);
        }
        Ok(())
    }

    fn insert_jigsaw_starts(&mut self, pos: ChunkPos, starts: JigsawStarts) -> Result<()> {
        ensure!(
            self.starts.contains_key(&pos),
            "structure start chunk is missing"
        );
        ensure!(
            !self.jigsaw_starts.contains_key(&pos),
            "jigsaw starts already prepared"
        );
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "jigsaw belongs to another chunk"
            );
            ensure!(
                !self.starts[&pos].contains_key(id)
                    && !self
                        .ocean_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .mineshafts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .ruined_portal_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .shipwreck_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id)),
                "duplicate structure start"
            );
            start.reference_bounds(id.clone())?;
            start.terrain_pieces()?;
        }
        if !starts.is_empty() {
            self.jigsaw_starts.insert(pos, starts);
        }
        Ok(())
    }

    fn insert_ruined_portal_starts(
        &mut self,
        pos: ChunkPos,
        starts: RuinedPortalStarts,
    ) -> Result<()> {
        ensure!(
            self.starts.contains_key(&pos),
            "structure start chunk is missing"
        );
        ensure!(
            !self.ruined_portal_starts.contains_key(&pos),
            "ruined portal starts already prepared"
        );
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "ruined portal belongs to another chunk"
            );
            ensure!(
                !self.starts[&pos].contains_key(id)
                    && !self
                        .ocean_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .mineshafts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .jigsaw_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .shipwreck_starts
                        .get(&pos)
                        .is_some_and(|starts| starts.contains_key(id)),
                "duplicate structure start"
            );
            ensure!(
                start.template.data_version == Some(5023)
                    && start.template.size == start.piece.template_size()
                    && start.point.position == start.piece.position
                    && start.point.bounds == start.piece.bounds
                    && start.point.pivot
                        == [start.template.size[0] / 2, 0, start.template.size[2] / 2],
                "ruined portal template or generation point differs"
            );
            start.piece.to_tag()?;
            start.reference_bounds(id.clone())?;
        }
        if !starts.is_empty() {
            self.ruined_portal_starts.insert(pos, starts);
        }
        Ok(())
    }

    fn insert_shipwreck_starts(&mut self, pos: ChunkPos, starts: ShipwreckStarts) -> Result<()> {
        ensure!(
            self.starts.contains_key(&pos),
            "structure start chunk is missing"
        );
        ensure!(
            !self.shipwreck_starts.contains_key(&pos),
            "shipwreck starts already prepared"
        );
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "shipwreck belongs to another chunk"
            );
            ensure!(
                !self.starts[&pos].contains_key(id)
                    && !self
                        .ocean_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .mineshafts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .jigsaw_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id))
                    && !self
                        .ruined_portal_starts
                        .get(&pos)
                        .is_some_and(|s| s.contains_key(id)),
                "duplicate structure start"
            );
            ensure!(
                start.template.data_version == Some(5023),
                "shipwreck template needs data-version conversion"
            );
            start.saved_piece_tag()?;
            start.reference_bounds(id.clone())?;
        }
        if !starts.is_empty() {
            self.shipwreck_starts.insert(pos, starts);
        }
        Ok(())
    }

    /// Construct all state for a newly added start chunk before publishing it.
    fn insert_starts(&mut self, pos: ChunkPos, starts: SimpleStarts) -> Result<()> {
        ensure!(
            !self.starts.contains_key(&pos),
            "structure start chunk is already prepared"
        );
        let mut huts = BTreeMap::new();
        for (id, start) in &starts {
            ensure!(
                start.chunk == [pos.x, pos.z],
                "structure start belongs to another chunk"
            );
            if start.kind == native_resources::structure_start::SimpleStructureKind::SwampHut {
                let key = (id.clone(), pos);
                ensure!(
                    !self.huts.contains_key(&key),
                    "swamp hut state is already prepared"
                );
                huts.insert(
                    key,
                    super::SavedSwampHutPiece::capture(start, Default::default())?,
                );
            }
        }
        self.huts.extend(huts);
        self.starts.insert(pos, starts);
        Ok(())
    }

    /// Validate the complete decoration result before publishing any start
    /// or hut-state update. `hut_updates` can be the complete staged map.
    pub(super) fn commit_decorated_starts(
        &mut self,
        keys: Vec<Vec<TerrainStartKey>>,
        updated: Vec<Vec<SimpleStructureStart>>,
        hut_updates: Option<&BTreeMap<TerrainStartKey, super::SavedSwampHutPiece>>,
    ) -> Result<()> {
        ensure!(
            keys.len() == updated.len(),
            "structure decoration result shape differs from plan"
        );
        let mut replacements = Vec::new();
        let mut hut_replacements = Vec::new();
        let mut seen = BTreeSet::new();
        for (keys, starts) in keys.into_iter().zip(updated) {
            ensure!(
                keys.len() == starts.len(),
                "structure decoration start count differs from plan"
            );
            for (key, start) in keys.into_iter().zip(starts) {
                ensure!(
                    seen.insert(key.clone()),
                    "duplicate decorated structure start"
                );
                let original = self
                    .starts
                    .get(&key.1)
                    .and_then(|starts| starts.get(&key.0))
                    .context("decorated structure start is missing")?;
                ensure!(
                    original.kind == start.kind && start.chunk == [key.1.x, key.1.z],
                    "decorated structure identity changed"
                );
                if start.kind == native_resources::structure_start::SimpleStructureKind::SwampHut {
                    let source = hut_updates.unwrap_or(&self.huts);
                    let saved = *source.get(&key).context("decorated hut state is missing")?;
                    ensure!(
                        super::SavedSwampHutPiece::capture(&start, saved.state)? == saved,
                        "decorated hut state differs from its piece"
                    );
                    hut_replacements.push((key.clone(), saved));
                }
                replacements.push((key, start));
            }
        }
        for (key, start) in replacements {
            *self
                .starts
                .get_mut(&key.1)
                .and_then(|starts| starts.get_mut(&key.0))
                .expect("start was validated") = start;
        }
        self.huts.extend(hut_replacements);
        Ok(())
    }
    /// Check membership only; entity-source coverage does not depend on the
    /// structure decoration iteration order.
    pub(super) fn only_accounted_structure_references(
        &self,
        pos: ChunkPos,
        registered: &BTreeSet<&ResourceId>,
        huts_recorded: bool,
        recorded_templates: Option<&BTreeSet<TerrainStartKey>>,
        recorded_mineshafts: Option<&BTreeSet<TerrainStartKey>>,
    ) -> bool {
        self.references.get(&pos).is_some_and(|references| {
            references.membership().iter().all(|(id, positions)| {
                registered.contains(id) && positions.iter().all(|packed| {
                    let bits = *packed as u64;
                    let source = ChunkPos { x: bits as u32 as i32, z: (bits >> 32) as u32 as i32 };
                    let simple = self.starts.get(&source).and_then(|starts| starts.get(id));
                    let jigsaw = self.jigsaw_starts.get(&source).and_then(|starts| starts.get(id));
                    let mineshaft = self.mineshafts.get(&source).and_then(|starts| starts.get(id));
                    if let Some(start) = self.shipwreck_starts.get(&source).and_then(|starts| starts.get(id)) {
                        return self.starts.contains_key(&source)
                            && simple.is_none() && jigsaw.is_none() && mineshaft.is_none()
                            && self.ocean_starts.get(&source).and_then(|starts| starts.get(id)).is_none()
                            && self.ruined_portal_starts.get(&source).and_then(|starts| starts.get(id)).is_none()
                            && start.chunk == [source.x, source.z]
                            && start.saved_piece_tag().is_ok()
                            && recorded_templates.is_some_and(|keys| keys.contains(&(id.clone(), source)));
                    }
                    if let Some(start) = self.ruined_portal_starts.get(&source).and_then(|starts| starts.get(id)) {
                        return self.starts.contains_key(&source)
                            && simple.is_none() && jigsaw.is_none() && mineshaft.is_none()
                            && self.ocean_starts.get(&source).and_then(|starts| starts.get(id)).is_none()
                            && start.chunk == [source.x, source.z]
                            && recorded_templates.is_some_and(|keys| keys.contains(&(id.clone(), source)));
                    }
                    if let Some(start) = self.ocean_starts.get(&source).and_then(|starts| starts.get(id)) {
                        return self.starts.contains_key(&source)
                            && simple.is_none() && jigsaw.is_none() && mineshaft.is_none()
                            && start.chunk == [source.x, source.z]
                            && !start.pieces.is_empty() && start.saved_piece_tags().is_ok()
                            && recorded_templates.is_some_and(|keys| keys.contains(&(id.clone(), source)));
                    }
                    if let Some(start) = mineshaft {
                        return simple.is_none()
                            && jigsaw.is_none()
                            && self.ocean_starts.get(&source).and_then(|starts| starts.get(id)).is_none()
                            && start.chunk == [source.x, source.z]
                            && recorded_mineshafts.is_some_and(|keys| keys.contains(&(id.clone(), source)));
                    }
                    if let Some(start) = jigsaw {
                        return simple.is_none()
                            && self.ocean_starts.get(&source).and_then(|starts| starts.get(id)).is_none()
                            && mineshaft.is_none()
                            && start.chunk == [source.x, source.z]
                            && recorded_templates.is_some_and(|keys| keys.contains(&(id.clone(), source)));
                    }
                    simple.is_some_and(|start| {
                        if start.chunk != [source.x, source.z] { return false; }
                        match start.kind {
                            native_resources::structure_start::SimpleStructureKind::BuriedTreasure => true,
                            native_resources::structure_start::SimpleStructureKind::SwampHut if huts_recorded => {
                                self.huts.get(&(id.clone(), source)).is_some_and(|saved| {
                                    super::SavedSwampHutPiece::capture(start, saved.state).ok().as_ref() == Some(saved)
                                })
                            }
                            _ => false,
                        }
                    })
                })
            })
        })
    }

    pub(super) fn decoration_plan<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedStructureDecoration<'a>>> {
        self.ensure_jigsaw_decoration_supported(pos)?;
        decoration_plan(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            &self.references,
            pos,
            schedule,
        )
    }

    pub(super) fn mixed_decoration_plan<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
        self.ensure_jigsaw_decoration_supported(pos)?;
        mixed_decoration_plan(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            &self.references,
            pos,
            schedule,
        )
    }

    /// Explicit jigsaw-aware plan. A caller must provide a jigsaw placement
    /// context; ordinary mixed plans still reject unfinished jigsaws.
    pub(super) fn mixed_decoration_plan_with_jigsaw<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
        self.ensure_no_shipwreck_references(pos)?;
        let references = self
            .references
            .get(&pos)
            .context("structure references are unavailable")?;
        for (id, sources) in references.membership() {
            for &packed in sources {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                ensure!(
                    !self
                        .ruined_portal_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "ruined portal structure decoration is not yet supported"
                );
            }
        }
        mixed_plan_with_jigsaw(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            Some(&self.jigsaw_starts),
            &self.references,
            pos,
            schedule,
        )
    }

    /// Include template structures for an executor with prepared contexts.
    pub(super) fn mixed_decoration_plan_with_portals<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
        mixed_plan_with_portals(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            Some(&self.jigsaw_starts),
            Some(&self.ruined_portal_starts),
            Some(&self.shipwreck_starts),
            &self.references,
            pos,
            schedule,
        )
    }

    /// Prove that every mixed-plan key points to exactly one retained start.
    /// The mixed executor preserves this shape and validates ruin mutations.
    pub(super) fn mixed_commit_keys(
        &self,
        plan: &[PlannedMixedStructureDecoration<'_>],
        allow_huts: bool,
    ) -> Result<Vec<Vec<TerrainStartKey>>> {
        let mut seen = BTreeSet::new();
        plan.iter().map(|entry| entry.starts.iter().map(|start| {
            let [x, z] = start.chunk();
            let key = (entry.entry.id.clone(), ChunkPos { x, z });
            ensure!(seen.insert(key.clone()), "duplicate decorated structure start");
            match start {
                PlannedStructureStart::Simple(start) => {
                    let current = self.starts.get(&key.1).and_then(|s| s.get(&key.0)).context("simple start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale simple start");
                    match start.kind {
                        native_resources::structure_start::SimpleStructureKind::BuriedTreasure => {},
                        native_resources::structure_start::SimpleStructureKind::SwampHut if allow_huts => {
                            let saved = self.huts.get(&key).context("swamp hut state missing")?;
                            ensure!(super::SavedSwampHutPiece::capture(start, saved.state)? == *saved,
                                "swamp hut state differs from its start");
                        }
                        _ => bail!("mixed structure requires an unsupported decoration context"),
                    }
                }
                PlannedStructureStart::OceanRuin(start) => {
                    let current = self.ocean_starts.get(&key.1).and_then(|s| s.get(&key.0)).context("ocean ruin start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale ocean start");
                }
                PlannedStructureStart::Mineshaft(start) => {
                    let current = self.mineshafts.get(&key.1).and_then(|s| s.get(&key.0)).context("mineshaft start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale mineshaft start");
                }
                PlannedStructureStart::Jigsaw(start) => {
                    let current = self.jigsaw_starts.get(&key.1).and_then(|s| s.get(&key.0)).context("jigsaw start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale jigsaw start");
                }
                PlannedStructureStart::RuinedPortal(start) => {
                    let current = self.ruined_portal_starts.get(&key.1).and_then(|s| s.get(&key.0)).context("ruined portal start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale ruined portal start");
                }
                PlannedStructureStart::Shipwreck(start) => {
                    let current = self.shipwreck_starts.get(&key.1).and_then(|s| s.get(&key.0)).context("shipwreck start missing")?;
                    ensure!(std::ptr::eq(*start, current), "mixed plan has stale shipwreck start");
                }
            }
            Ok(key)
        }).collect()).collect()
    }

    /// Apply only an executor result whose keys were proved by
    /// `mixed_commit_keys`; the executor constructs and preserves its shape.
    pub(super) fn commit_mixed_starts(
        &mut self,
        keys: Vec<Vec<TerrainStartKey>>,
        updated: Vec<Vec<super::PreparedStructureStart>>,
        huts: BTreeMap<TerrainStartKey, super::SavedSwampHutPiece>,
    ) {
        assert_eq!(
            keys.len(),
            updated.len(),
            "validated structure result shape changed"
        );
        for (keys, starts) in keys.into_iter().zip(updated) {
            assert_eq!(
                keys.len(),
                starts.len(),
                "validated structure start count changed"
            );
            for (key, start) in keys.into_iter().zip(starts) {
                match start {
                    super::PreparedStructureStart::Simple(start) => {
                        *self
                            .starts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated simple start") = start
                    }
                    super::PreparedStructureStart::OceanRuin(start) => {
                        *self
                            .ocean_starts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated ocean start") = start
                    }
                    super::PreparedStructureStart::Mineshaft(start) => {
                        *self
                            .mineshafts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated mineshaft start") = start
                    }
                    super::PreparedStructureStart::Jigsaw(start) => {
                        *self
                            .jigsaw_starts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated jigsaw start") = start
                    }
                    super::PreparedStructureStart::RuinedPortal(start) => {
                        *self
                            .ruined_portal_starts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated ruined portal start") = start;
                    }
                    super::PreparedStructureStart::Shipwreck(start) => {
                        *self
                            .shipwreck_starts
                            .get_mut(&key.1)
                            .and_then(|s| s.get_mut(&key.0))
                            .expect("validated shipwreck start") = start;
                    }
                }
            }
        }
        self.huts.extend(huts);
    }
}

fn decoration_plan<'a>(
    starts_by_chunk: &'a BTreeMap<ChunkPos, SimpleStarts>,
    ocean_by_chunk: &'a BTreeMap<ChunkPos, OceanRuinStarts>,
    mineshafts_by_chunk: &'a BTreeMap<ChunkPos, MineshaftStarts>,
    references_by_chunk: &'a BTreeMap<ChunkPos, OrderedStructureReferences>,
    pos: ChunkPos,
    schedule: &'a StructureDecorationSchedule,
) -> Result<Vec<PlannedStructureDecoration<'a>>> {
    mixed_decoration_plan(
        starts_by_chunk,
        ocean_by_chunk,
        mineshafts_by_chunk,
        references_by_chunk,
        pos,
        schedule,
    )?
    .into_iter()
    .map(|entry| {
        let starts = entry
            .starts
            .into_iter()
            .map(|start| match start {
                PlannedStructureStart::Simple(start) => Ok(start),
                PlannedStructureStart::OceanRuin(_) => {
                    bail!("ocean ruin decoration context is missing")
                }
                PlannedStructureStart::Mineshaft(_) => {
                    bail!("mineshaft decoration context is missing")
                }
                PlannedStructureStart::Jigsaw(_) => bail!("jigsaw decoration context is missing"),
                PlannedStructureStart::RuinedPortal(_) => {
                    bail!("ruined portal decoration context is missing")
                }
                PlannedStructureStart::Shipwreck(_) => {
                    bail!("shipwreck decoration context is missing")
                }
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(PlannedStructureDecoration {
            entry: entry.entry,
            starts,
        })
    })
    .collect()
}

fn mixed_decoration_plan<'a>(
    starts_by_chunk: &'a BTreeMap<ChunkPos, SimpleStarts>,
    ocean_by_chunk: &'a BTreeMap<ChunkPos, OceanRuinStarts>,
    mineshafts_by_chunk: &'a BTreeMap<ChunkPos, MineshaftStarts>,
    references_by_chunk: &'a BTreeMap<ChunkPos, OrderedStructureReferences>,
    pos: ChunkPos,
    schedule: &'a StructureDecorationSchedule,
) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
    mixed_plan_with_jigsaw(
        starts_by_chunk,
        ocean_by_chunk,
        mineshafts_by_chunk,
        None,
        references_by_chunk,
        pos,
        schedule,
    )
}

fn mixed_plan_with_jigsaw<'a>(
    starts_by_chunk: &'a BTreeMap<ChunkPos, SimpleStarts>,
    ocean_by_chunk: &'a BTreeMap<ChunkPos, OceanRuinStarts>,
    mineshafts_by_chunk: &'a BTreeMap<ChunkPos, MineshaftStarts>,
    jigsaws_by_chunk: Option<&'a BTreeMap<ChunkPos, JigsawStarts>>,
    references_by_chunk: &'a BTreeMap<ChunkPos, OrderedStructureReferences>,
    pos: ChunkPos,
    schedule: &'a StructureDecorationSchedule,
) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
    mixed_plan_with_portals(
        starts_by_chunk,
        ocean_by_chunk,
        mineshafts_by_chunk,
        jigsaws_by_chunk,
        None,
        None,
        references_by_chunk,
        pos,
        schedule,
    )
}

#[allow(clippy::too_many_arguments)]
fn mixed_plan_with_portals<'a>(
    starts_by_chunk: &'a BTreeMap<ChunkPos, SimpleStarts>,
    ocean_by_chunk: &'a BTreeMap<ChunkPos, OceanRuinStarts>,
    mineshafts_by_chunk: &'a BTreeMap<ChunkPos, MineshaftStarts>,
    jigsaws_by_chunk: Option<&'a BTreeMap<ChunkPos, JigsawStarts>>,
    portals_by_chunk: Option<&'a BTreeMap<ChunkPos, RuinedPortalStarts>>,
    shipwrecks_by_chunk: Option<&'a BTreeMap<ChunkPos, ShipwreckStarts>>,
    references_by_chunk: &'a BTreeMap<ChunkPos, OrderedStructureReferences>,
    pos: ChunkPos,
    schedule: &'a StructureDecorationSchedule,
) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
    let references = references_by_chunk
        .get(&pos)
        .context("structure references are unavailable")?;
    let registered: BTreeSet<_> = schedule
        .steps()
        .iter()
        .flatten()
        .map(|entry| &entry.id)
        .collect();
    ensure!(
        references
            .membership()
            .keys()
            .all(|id| registered.contains(id)),
        "structure reference is absent from decoration registry"
    );
    let mut result = Vec::new();
    for entry in schedule.steps().iter().flatten() {
        let Some(order) = references.order(&entry.id) else {
            continue;
        };
        let mut starts = Vec::with_capacity(order.len());
        for &packed in order {
            let bits = packed as u64;
            let source = ChunkPos {
                x: bits as u32 as i32,
                z: (bits >> 32) as u32 as i32,
            };
            let simple = starts_by_chunk
                .get(&source)
                .context("referenced structure start chunk is missing")?
                .get(&entry.id);
            let ocean = ocean_by_chunk
                .get(&source)
                .and_then(|starts| starts.get(&entry.id));
            let mineshaft = mineshafts_by_chunk
                .get(&source)
                .and_then(|starts| starts.get(&entry.id));
            let jigsaw = jigsaws_by_chunk
                .and_then(|chunks| chunks.get(&source))
                .and_then(|starts| starts.get(&entry.id));
            let portal = portals_by_chunk
                .and_then(|chunks| chunks.get(&source))
                .and_then(|starts| starts.get(&entry.id));
            let shipwreck = shipwrecks_by_chunk
                .and_then(|chunks| chunks.get(&source))
                .and_then(|starts| starts.get(&entry.id));
            let start = match (simple, ocean, mineshaft, jigsaw, portal, shipwreck) {
                (Some(start), None, None, None, None, None) => PlannedStructureStart::Simple(start),
                (None, Some(start), None, None, None, None) => {
                    ensure!(!start.pieces.is_empty(), "ocean ruin start has no pieces");
                    PlannedStructureStart::OceanRuin(start)
                }
                (None, None, Some(start), None, None, None) => {
                    ensure!(!start.pieces.is_empty(), "mineshaft start has no pieces");
                    PlannedStructureStart::Mineshaft(start)
                }
                (None, None, None, Some(start), None, None) => {
                    ensure!(!start.pieces.is_empty(), "jigsaw start has no pieces");
                    PlannedStructureStart::Jigsaw(start)
                }
                (None, None, None, None, Some(start), None) => {
                    PlannedStructureStart::RuinedPortal(start)
                }
                (None, None, None, None, None, Some(start)) => {
                    PlannedStructureStart::Shipwreck(start)
                }
                (None, None, None, None, None, None) => {
                    bail!("referenced structure start is missing")
                }
                _ => bail!("duplicate referenced structure start"),
            };
            ensure!(
                start.chunk() == [source.x, source.z],
                "structure start source differs"
            );
            starts.push(start);
        }
        result.push(PlannedMixedStructureDecoration { entry, starts });
    }
    Ok(result)
}

/// The caller must supply the complete active structure-set list in registry
/// order, matching the generator, biome rules and resource stack. Unsupported
/// structure attempts fail the batch; they are never recorded as absent.
pub struct StructureGenerationBatch {
    generator: TerrainGenerator,
    biome_rules: StructureBiomes,
    sets: Vec<ResourceId>,
    evaluator: DensityEvaluator,
    cache: StructureSetCache,
    schedule: GenerationSchedule,
    starts: BTreeMap<ChunkPos, SimpleStarts>,
    ocean_starts: BTreeMap<ChunkPos, OceanRuinStarts>,
    mineshafts: BTreeMap<ChunkPos, MineshaftStarts>,
    jigsaw_starts: BTreeMap<ChunkPos, JigsawStarts>,
    ruined_portal_starts: BTreeMap<ChunkPos, RuinedPortalStarts>,
    shipwreck_starts: BTreeMap<ChunkPos, ShipwreckStarts>,
    bounds: BTreeMap<ChunkPos, Vec<StructureStartBounds>>,
    references: BTreeMap<ChunkPos, OrderedStructureReferences>,
    failed: bool,
}

impl StructureGenerationBatch {
    /// Assemble only missing inputs. No existing terrain contexts are changed.
    pub(super) fn prepare_additional_stages(
        &self,
        plan: &StructurePreparationPlan,
        existing: Option<&PreparedStructureStages>,
    ) -> Result<PreparedStructureStages> {
        ensure!(
            self.is_complete(),
            "structure batch has unfinished or failed work"
        );
        let mut added = PreparedStructureStages::default();
        for pos in plan.starts() {
            let starts = self
                .starts
                .get(&pos)
                .context("structure starts required by plan are missing")?;
            if existing.is_none_or(|old| !old.starts.contains_key(&pos)) {
                added.insert_starts(pos, starts.clone())?;
                if let Some(ocean) = self.ocean_starts.get(&pos) {
                    added.insert_ocean_starts(pos, ocean.clone())?;
                }
                if let Some(mineshafts) = self.mineshafts.get(&pos) {
                    added.insert_mineshaft_starts(pos, mineshafts.clone())?;
                }
                if let Some(jigsaw) = self.jigsaw_starts.get(&pos) {
                    added.insert_jigsaw_starts(pos, jigsaw.clone())?;
                }
                if let Some(portals) = self.ruined_portal_starts.get(&pos) {
                    added.insert_ruined_portal_starts(pos, portals.clone())?;
                }
                if let Some(shipwrecks) = self.shipwreck_starts.get(&pos) {
                    added.insert_shipwreck_starts(pos, shipwrecks.clone())?;
                }
            }
        }
        for pos in plan.references() {
            let references = self
                .references
                .get(&pos)
                .context("structure references required by plan are missing")?;
            if existing.is_none_or(|old| !old.references.contains_key(&pos)) {
                added.references.insert(pos, references.clone());
            }
        }
        for pos in plan.terrain() {
            if existing.is_none_or(|old| !old.terrain.contains_key(&pos)) {
                let order = self
                    .unambiguous_terrain_start_order(pos)?
                    .with_context(|| format!("structure terrain order is ambiguous for {pos:?}"))?;
                added
                    .terrain
                    .insert(pos, self.beardifier_for_chunk(pos, &order)?);
            }
        }
        Ok(added)
    }

    /// Prepare a normal resource-loaded registry in Java's registration
    /// order, filtering out sets with no possible generator biome.
    pub fn from_registry(
        generator: TerrainGenerator,
        provider: &mut impl ResourceProvider,
    ) -> Result<Self> {
        ensure!(
            generator.structure_context,
            "generator lacks structure context"
        );
        let mut cache = StructureSetCache::default();
        let (sets, biome_rules) =
            cache.possible_registry_sets(provider, generator.possible_biomes())?;
        let mut batch = Self::new(generator, biome_rules, sets)?;
        batch.cache = cache;
        Ok(batch)
    }

    /// Validate an observed Java normal-generator order against the complete
    /// registry and possible biomes before attempting any structure starts.
    /// Unsupported starts still fail when a candidate is generated.
    pub fn from_registry_order(
        generator: TerrainGenerator,
        provider: &mut impl ResourceProvider,
        sets: Vec<ResourceId>,
    ) -> Result<Self> {
        ensure!(
            generator.structure_context,
            "generator lacks structure context"
        );
        let mut cache = StructureSetCache::default();
        let (eligible, biome_rules) =
            cache.possible_registry_membership(provider, generator.possible_biomes())?;
        ensure!(
            sets.len() == eligible.len()
                && sets.iter().cloned().collect::<BTreeSet<_>>() == eligible,
            "structure set order does not cover the eligible registry exactly"
        );
        let mut batch = Self::new(generator, biome_rules, sets)?;
        batch.cache = cache;
        Ok(batch)
    }

    /// Registry-ordered sets selected for this generator's biome source.
    pub fn structure_sets(&self) -> &[ResourceId] {
        &self.sets
    }

    /// Compute the generator's initial origin before preparing its structures.
    /// The provider must be the same unchanged data-pack stack as this batch.
    pub fn spawn_origin(&self, provider: &mut impl ResourceProvider) -> Result<ChunkPos> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        let [x, z] = self.generator.spawn_origin(provider)?;
        Ok(ChunkPos { x, z })
    }

    /// Freeze completed structure stages and transfer their generator to the
    /// terrain batch. Orders must be Java's actual start iteration order.
    pub(super) fn into_terrain_stages(
        self,
        orders: BTreeMap<ChunkPos, Vec<TerrainStartKey>>,
    ) -> Result<(TerrainGenerator, PreparedStructureStages)> {
        ensure!(
            self.is_complete(),
            "structure batch has unfinished or failed work"
        );
        ensure!(
            self.generator.structure_context,
            "generator lacks structure context"
        );
        let mut terrain = BTreeMap::new();
        for (pos, order) in orders {
            terrain.insert(pos, self.beardifier_for_chunk(pos, &order)?);
        }
        let mut stages = PreparedStructureStages {
            references: self.references,
            terrain,
            ..Default::default()
        };
        let mut ocean_starts = self.ocean_starts;
        let mut mineshafts = self.mineshafts;
        let mut jigsaw_starts = self.jigsaw_starts;
        let mut ruined_portal_starts = self.ruined_portal_starts;
        let mut shipwreck_starts = self.shipwreck_starts;
        for (pos, starts) in self.starts {
            stages.insert_starts(pos, starts)?;
            if let Some(ocean) = ocean_starts.remove(&pos) {
                stages.insert_ocean_starts(pos, ocean)?;
            }
            if let Some(mines) = mineshafts.remove(&pos) {
                stages.insert_mineshaft_starts(pos, mines)?;
            }
            if let Some(jigsaw) = jigsaw_starts.remove(&pos) {
                stages.insert_jigsaw_starts(pos, jigsaw)?;
            }
            if let Some(portals) = ruined_portal_starts.remove(&pos) {
                stages.insert_ruined_portal_starts(pos, portals)?;
            }
            if let Some(shipwrecks) = shipwreck_starts.remove(&pos) {
                stages.insert_shipwreck_starts(pos, shipwrecks)?;
            }
        }
        ensure!(
            ocean_starts.is_empty(),
            "ocean ruin source chunk is missing"
        );
        ensure!(mineshafts.is_empty(), "mineshaft source chunk is missing");
        ensure!(jigsaw_starts.is_empty(), "jigsaw source chunk is missing");
        ensure!(
            ruined_portal_starts.is_empty(),
            "ruined portal source chunk is missing"
        );
        ensure!(
            shipwreck_starts.is_empty(),
            "shipwreck source chunk is missing"
        );
        Ok((self.generator, stages))
    }

    pub(super) fn generator(&self) -> &TerrainGenerator {
        &self.generator
    }

    pub(super) fn invalidate(&mut self) {
        self.failed = true;
    }

    pub fn new(
        generator: TerrainGenerator,
        biome_rules: StructureBiomes,
        sets: Vec<ResourceId>,
    ) -> Result<Self> {
        let distinct: BTreeSet<_> = sets.iter().collect();
        ensure!(distinct.len() == sets.len(), "duplicate structure set");
        Ok(Self {
            generator,
            biome_rules,
            sets,
            evaluator: DensityEvaluator::default(),
            cache: StructureSetCache::default(),
            schedule: GenerationSchedule::new(),
            starts: BTreeMap::new(),
            ocean_starts: BTreeMap::new(),
            mineshafts: BTreeMap::new(),
            jigsaw_starts: BTreeMap::new(),
            ruined_portal_starts: BTreeMap::new(),
            shipwreck_starts: BTreeMap::new(),
            bounds: BTreeMap::new(),
            references: BTreeMap::new(),
            failed: false,
        })
    }

    pub fn request_references(&mut self, pos: ChunkPos) -> Result<()> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        self.schedule
            .request(pos, GenerationStage::StructureReferences)
    }

    /// Request starts without requiring neighboring reference stages.
    pub fn request_starts(&mut self, pos: ChunkPos) -> Result<()> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        self.schedule.request(pos, GenerationStage::StructureStarts)
    }

    pub fn is_complete(&self) -> bool {
        !self.failed && self.schedule.is_complete()
    }

    /// Return starts only when this chunk has no multi-piece starts, so a
    /// simple-only caller cannot accidentally publish an incomplete chunk.
    pub fn starts(&self, pos: ChunkPos) -> Option<&SimpleStarts> {
        (!self.failed
            && !self.ocean_starts.contains_key(&pos)
            && !self.mineshafts.contains_key(&pos)
            && !self.jigsaw_starts.contains_key(&pos)
            && !self.ruined_portal_starts.contains_key(&pos)
            && !self.shipwreck_starts.contains_key(&pos))
        .then(|| self.starts.get(&pos))
        .flatten()
    }

    /// Whether the start stage is complete, including multi-piece starts.
    pub fn has_starts(&self, pos: ChunkPos) -> bool {
        !self.failed && self.starts.contains_key(&pos)
    }

    /// Capture every supported start from a completed chunk, including mixed
    /// simple and multi-piece starts. An unfinished or failed batch cannot be
    /// mistaken for an empty start stage.
    pub fn capture_starts(&self, pos: ChunkPos) -> Result<CapturedStructureStarts> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        let simple = self
            .starts
            .get(&pos)
            .context("structure starts are missing")?;
        let bounds = self
            .bounds
            .get(&pos)
            .context("structure start bounds are missing")?;
        let mut starts = BTreeMap::new();
        let mut insert = |id: &ResourceId, value: PreparedStructureStart| -> Result<()> {
            ensure!(
                value.planned().chunk() == [pos.x, pos.z],
                "structure start source differs"
            );
            ensure!(
                starts.insert(id.clone(), value).is_none(),
                "duplicate structure start"
            );
            Ok(())
        };
        for (id, start) in simple {
            insert(id, PreparedStructureStart::Simple(start.clone()))?;
        }
        if let Some(values) = self.ocean_starts.get(&pos) {
            for (id, start) in values {
                insert(id, PreparedStructureStart::OceanRuin(start.clone()))?;
            }
        }
        if let Some(values) = self.mineshafts.get(&pos) {
            for (id, start) in values {
                insert(id, PreparedStructureStart::Mineshaft(start.clone()))?;
            }
        }
        if let Some(values) = self.jigsaw_starts.get(&pos) {
            for (id, start) in values {
                insert(id, PreparedStructureStart::Jigsaw(start.clone()))?;
            }
        }
        if let Some(values) = self.ruined_portal_starts.get(&pos) {
            for (id, start) in values {
                insert(id, PreparedStructureStart::RuinedPortal(start.clone()))?;
            }
        }
        if let Some(values) = self.shipwreck_starts.get(&pos) {
            for (id, start) in values {
                insert(id, PreparedStructureStart::Shipwreck(start.clone()))?;
            }
        }
        let bound_keys: BTreeSet<_> = bounds.iter().map(|entry| &entry.structure).collect();
        ensure!(
            bounds.len() == bound_keys.len()
                && bound_keys == starts.keys().collect::<BTreeSet<_>>(),
            "structure start bounds differ from generated starts"
        );
        Ok(CapturedStructureStarts {
            position: pos,
            starts,
            bounds: bounds.clone(),
        })
    }

    /// Return all ocean ruins generated for a completed start chunk.
    pub fn ocean_ruin_starts(&self, pos: ChunkPos) -> Option<&OceanRuinStarts> {
        (!self.failed && self.starts.contains_key(&pos))
            .then(|| self.ocean_starts.get(&pos))
            .flatten()
    }

    /// Return mineshafts retained for a completed start chunk.
    pub fn mineshaft_starts(&self, pos: ChunkPos) -> Option<&MineshaftStarts> {
        (!self.failed && self.starts.contains_key(&pos))
            .then(|| self.mineshafts.get(&pos))
            .flatten()
    }

    /// Return jigsaw starts retained for a completed start chunk.
    pub fn jigsaw_starts(&self, pos: ChunkPos) -> Option<&JigsawStarts> {
        (!self.failed && self.starts.contains_key(&pos))
            .then(|| self.jigsaw_starts.get(&pos))
            .flatten()
    }

    /// Return ruined portals retained for a completed start chunk.
    pub fn ruined_portal_starts(&self, pos: ChunkPos) -> Option<&RuinedPortalStarts> {
        (!self.failed && self.starts.contains_key(&pos))
            .then(|| self.ruined_portal_starts.get(&pos))
            .flatten()
    }

    /// Return shipwrecks retained for a completed start chunk.
    pub fn shipwreck_starts(&self, pos: ChunkPos) -> Option<&ShipwreckStarts> {
        (!self.failed && self.starts.contains_key(&pos))
            .then(|| self.shipwreck_starts.get(&pos))
            .flatten()
    }

    fn ensure_jigsaw_decoration_supported(&self, pos: ChunkPos) -> Result<()> {
        let references = self
            .references
            .get(&pos)
            .context("structure references are unavailable")?;
        for (id, sources) in references.membership() {
            for &packed in sources {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                ensure!(
                    !self
                        .jigsaw_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "jigsaw structure decoration is not yet supported"
                );
                ensure!(
                    !self
                        .ruined_portal_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "ruined portal structure decoration is not yet supported"
                );
                ensure!(
                    !self
                        .shipwreck_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "shipwreck structure decoration is not yet supported"
                );
            }
        }
        Ok(())
    }

    pub fn references(&self, pos: ChunkPos) -> Option<&StructureReferences> {
        (!self.failed)
            .then(|| {
                self.references
                    .get(&pos)
                    .map(OrderedStructureReferences::membership)
            })
            .flatten()
    }

    /// References for one structure in the order Java's long set iterates.
    /// The caller must still determine the order between structure keys.
    pub fn reference_order(&self, pos: ChunkPos, structure: &ResourceId) -> Option<&[i64]> {
        (!self.failed)
            .then(|| {
                self.references
                    .get(&pos)
                    .and_then(|refs| refs.order(structure))
            })
            .flatten()
    }

    /// Prepare the structures that actually have starts in this chunk. The
    /// schedule must cover the complete registry, including absent starts,
    /// so each selected entry retains Java's per-step seed index.
    pub fn decoration_plan<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedStructureDecoration<'a>>> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        self.ensure_jigsaw_decoration_supported(pos)?;
        decoration_plan(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            &self.references,
            pos,
            schedule,
        )
    }

    /// Prepare simple and ocean-ruin starts without losing reference order.
    pub fn mixed_decoration_plan<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        self.ensure_jigsaw_decoration_supported(pos)?;
        mixed_decoration_plan(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            &self.references,
            pos,
            schedule,
        )
    }

    /// Explicit jigsaw-aware plan for an executor with a prepared context.
    pub fn mixed_decoration_plan_with_jigsaw<'a>(
        &'a self,
        pos: ChunkPos,
        schedule: &'a StructureDecorationSchedule,
    ) -> Result<Vec<PlannedMixedStructureDecoration<'a>>> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        for (id, sources) in self
            .references
            .get(&pos)
            .context("structure references are unavailable")?
            .membership()
        {
            for &packed in sources {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                ensure!(
                    !self
                        .ruined_portal_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "ruined portal structure decoration is not yet supported"
                );
                ensure!(
                    !self
                        .shipwreck_starts
                        .get(&source)
                        .is_some_and(|starts| starts.contains_key(id)),
                    "shipwreck structure decoration is not yet supported"
                );
            }
        }
        mixed_plan_with_jigsaw(
            &self.starts,
            &self.ocean_starts,
            &self.mineshafts,
            Some(&self.jigsaw_starts),
            &self.references,
            pos,
            schedule,
        )
    }

    /// All referenced starts with terrain adaptation. The sorted result is a
    /// membership set, not Java's hash-map and hash-set iteration order.
    pub fn terrain_start_keys(&self, pos: ChunkPos) -> Result<BTreeSet<TerrainStartKey>> {
        let refs = self
            .references(pos)
            .context("structure references are unavailable")?;
        let mut keys = BTreeSet::new();
        for (structure, chunks) in refs {
            for &packed in chunks {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                let adjustment =
                    if let Some(start) = self.starts.get(&source).and_then(|s| s.get(structure)) {
                        start.terrain_adjustment
                    } else if let Some(start) = self
                        .ocean_starts
                        .get(&source)
                        .and_then(|s| s.get(structure))
                    {
                        start.terrain_adjustment
                    } else if let Some(start) = self
                        .jigsaw_starts
                        .get(&source)
                        .and_then(|s| s.get(structure))
                    {
                        start.terrain_adjustment
                    } else if let Some(start) = self
                        .ruined_portal_starts
                        .get(&source)
                        .and_then(|s| s.get(structure))
                    {
                        start.terrain_adjustment
                    } else if let Some(start) = self
                        .shipwreck_starts
                        .get(&source)
                        .and_then(|s| s.get(structure))
                    {
                        start.terrain_adjustment
                    } else {
                        self.mineshafts
                            .get(&source)
                            .and_then(|s| s.get(structure))
                            .context("referenced structure start is missing")?
                            .terrain_adjustment
                    };
                if adjustment != TerrainAdjustment::None {
                    keys.insert((structure.clone(), source));
                }
            }
        }
        Ok(keys)
    }

    /// Traverse each structure's references in Java's set order. The caller
    /// must supply Java's order for the structure keys that have terrain
    /// adaptations; supplying an incomplete or duplicate order fails.
    pub fn terrain_start_order(
        &self,
        pos: ChunkPos,
        structure_order: &[ResourceId],
    ) -> Result<Vec<TerrainStartKey>> {
        let expected = self.terrain_start_keys(pos)?;
        let mut seen = BTreeSet::new();
        let mut result = Vec::with_capacity(expected.len());
        for structure in structure_order {
            ensure!(
                seen.insert(structure),
                "duplicate structure in terrain order"
            );
            let references = self
                .reference_order(pos, structure)
                .context("structure in terrain order has no references")?;
            for &packed in references {
                let bits = packed as u64;
                let source = ChunkPos {
                    x: bits as u32 as i32,
                    z: (bits >> 32) as u32 as i32,
                };
                let key = (structure.clone(), source);
                if expected.contains(&key) {
                    result.push(key);
                }
            }
        }
        ensure!(
            result.len() == expected.len()
                && result.iter().cloned().collect::<BTreeSet<_>>() == expected,
            "structure terrain order does not cover references exactly"
        );
        Ok(result)
    }

    /// Infer an order only when chunk-clipped contributions cannot change the
    /// floating-point sum. Preserve each kind's original reference order.
    pub fn unambiguous_terrain_start_order(
        &self,
        pos: ChunkPos,
    ) -> Result<Option<Vec<TerrainStartKey>>> {
        let starts = self.terrain_start_keys(pos)?;
        let kinds: Vec<_> = starts
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if kinds.len() > 1 {
            let mut counts = BTreeMap::<ResourceId, (usize, usize)>::new();
            let mut supports =
                BTreeMap::<ResourceId, Option<Vec<native_core::beardifier::BoundingBox>>>::new();
            for (id, source) in &starts {
                let pieces = self.terrain_pieces_for_start(id, *source)?;
                let clipped =
                    Beardifier::for_chunk([pos.x, pos.z], &pieces).map_err(anyhow::Error::msg)?;
                let (rigids, junctions) = clipped.contribution_counts();
                let entry = counts.entry(id.clone()).or_default();
                entry.0 = entry
                    .0
                    .checked_add(rigids)
                    .context("too many rigid pieces")?;
                entry.1 = entry
                    .1
                    .checked_add(junctions)
                    .context("too many junctions")?;
                let entry = supports
                    .entry(id.clone())
                    .or_insert_with(|| Some(Vec::new()));
                match (entry.as_mut(), clipped.contribution_supports()) {
                    (Some(existing), Some(regions)) => existing.extend(regions),
                    _ => *entry = None,
                }
            }
            if !terrain_contributions_commute(counts.values().copied())
                && !terrain_supports_disjoint(&supports)
            {
                return Ok(None);
            }
        }
        Ok(Some(self.terrain_start_order(pos, &kinds)?))
    }

    /// Prepare terrain orders for all requested chunks without guessing any
    /// identity-dependent ordering. Duplicate or unresolved chunks fail.
    pub fn unambiguous_terrain_orders(
        &self,
        positions: impl IntoIterator<Item = ChunkPos>,
    ) -> Result<BTreeMap<ChunkPos, Vec<TerrainStartKey>>> {
        let mut result = BTreeMap::new();
        for pos in positions {
            let order = self
                .unambiguous_terrain_start_order(pos)?
                .with_context(|| format!("structure terrain order is ambiguous for {pos:?}"))?;
            ensure!(
                result.insert(pos, order).is_none(),
                "duplicate terrain chunk"
            );
        }
        Ok(result)
    }

    /// Recover the full Java order when the structure identity hashes from the
    /// corresponding Java process are available. Hashes are not seed-derived.
    pub fn terrain_start_order_with_identity_hashes(
        &self,
        pos: ChunkPos,
        hashes: &BTreeMap<ResourceId, i32>,
    ) -> Result<Vec<TerrainStartKey>> {
        let original = self
            .references(pos)
            .context("structure references are unavailable")?;
        let ordered = collect_references_with_identity_hashes(
            pos,
            |source| {
                self.bounds
                    .get(&source)
                    .cloned()
                    .context("structure starts are missing")
            },
            hashes,
        )?;
        ensure!(
            ordered.membership() == original,
            "structure references changed"
        );
        self.terrain_start_order(
            pos,
            ordered
                .structure_order()
                .context("structure key order is missing")?,
        )
    }

    /// The caller must supply Java's start iteration order, including every
    /// key returned by `terrain_start_keys` exactly once. This matters when
    /// floating-point contributions from several structures are combined.
    pub fn beardifier_for_chunk(
        &self,
        pos: ChunkPos,
        order: &[TerrainStartKey],
    ) -> Result<Arc<Beardifier>> {
        let expected = self.terrain_start_keys(pos)?;
        let supplied: BTreeSet<_> = order.iter().cloned().collect();
        ensure!(
            order.len() == supplied.len() && supplied == expected,
            "structure terrain order does not cover references exactly"
        );
        let mut pieces = Vec::with_capacity(order.len());
        for (structure, source) in order {
            pieces.extend(self.terrain_pieces_for_start(structure, *source)?);
        }
        Ok(Arc::new(
            Beardifier::for_chunk([pos.x, pos.z], &pieces).map_err(anyhow::Error::msg)?,
        ))
    }

    fn terrain_pieces_for_start(
        &self,
        structure: &ResourceId,
        source: ChunkPos,
    ) -> Result<Vec<StructurePiece>> {
        let start = if let Some(start) = self
            .starts
            .get(&source)
            .and_then(|starts| starts.get(structure))
        {
            PlannedStructureStart::Simple(start)
        } else if let Some(start) = self
            .ocean_starts
            .get(&source)
            .and_then(|starts| starts.get(structure))
        {
            PlannedStructureStart::OceanRuin(start)
        } else if let Some(start) = self
            .jigsaw_starts
            .get(&source)
            .and_then(|starts| starts.get(structure))
        {
            PlannedStructureStart::Jigsaw(start)
        } else if let Some(start) = self
            .ruined_portal_starts
            .get(&source)
            .and_then(|starts| starts.get(structure))
        {
            PlannedStructureStart::RuinedPortal(start)
        } else if let Some(start) = self
            .shipwreck_starts
            .get(&source)
            .and_then(|starts| starts.get(structure))
        {
            PlannedStructureStart::Shipwreck(start)
        } else {
            let start = self
                .mineshafts
                .get(&source)
                .and_then(|starts| starts.get(structure))
                .context("referenced structure start is missing")?;
            PlannedStructureStart::Mineshaft(start)
        };
        start.terrain_pieces()
    }

    /// Generate intermediate terrain using the referenced simple pieces. The
    /// biome neighborhood, carver tags, cache and provider must belong to the
    /// same seed, dimension and immutable data-pack stack as this batch.
    /// Structure blocks, decoration, lighting and persistence remain separate.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_carved_surface<P: ResourceProvider>(
        &mut self,
        provider: &mut P,
        pos: ChunkPos,
        neighborhood: &BiomeNeighborhood,
        tags: &CarverBlockTags,
        cache: &mut CarverCache,
        order: &[TerrainStartKey],
        classify: impl FnMut(&Value) -> Result<CarverBlockState>,
    ) -> Result<SurfaceStageChunk> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        let beardifier = self.beardifier_for_chunk(pos, order)?;
        let result = self
            .generator
            .generate_carved_surface_with_structure_context(
                provider,
                &mut self.evaluator,
                cache,
                [pos.x, pos.z],
                neighborhood,
                tags,
                beardifier,
                classify,
            );
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Generate one ready start or reference stage. A failure poisons this
    /// batch because the generator's biome-search history may have advanced.
    pub fn step<P: ResourceProvider>(
        &mut self,
        provider: &mut P,
        classify: &mut impl FnMut(&Value) -> Result<BlockHeightFlags>,
    ) -> Result<Option<(ChunkPos, GenerationStage)>> {
        ensure!(!self.failed, "structure batch failed and must be discarded");
        let Some((pos, stage)) = self.schedule.next_ready() else {
            if self.schedule.is_complete() {
                return Ok(None);
            }
            self.failed = true;
            bail!("structure plan has unfinished steps but no ready work");
        };
        let result = match stage {
            GenerationStage::StructureStarts => (|| {
                ensure!(
                    !self.starts.contains_key(&pos),
                    "structure starts already exist"
                );
                let mut starts = SimpleStarts::new();
                let mut ocean_starts = OceanRuinStarts::new();
                let mut mineshafts = MineshaftStarts::new();
                let mut jigsaw_starts = JigsawStarts::new();
                let mut ruined_portal_starts = RuinedPortalStarts::new();
                let mut shipwreck_starts = ShipwreckStarts::new();
                let mut bounds = Vec::new();
                for set in &self.sets {
                    let outcome = self
                        .generator
                        .try_generate_batch_structure_set(
                            provider,
                            &mut self.evaluator,
                            &mut self.cache,
                            &self.biome_rules,
                            set,
                            [pos.x, pos.z],
                            |id| {
                                Ok(starts.contains_key(id)
                                    || ocean_starts.contains_key(id)
                                    || mineshafts.contains_key(id)
                                    || jigsaw_starts.contains_key(id)
                                    || ruined_portal_starts.contains_key(id)
                                    || shipwreck_starts.contains_key(id))
                            },
                            &mut *classify,
                        )
                        .with_context(|| {
                            format!(
                                "structure set {}:{} at chunk {}, {}",
                                set.namespace, set.path, pos.x, pos.z
                            )
                        })?;
                    if let StructureSetStart::Generated { structure, start } = outcome {
                        match start {
                            super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::Simple(start),
                            ) => {
                                bounds.push(StructureStartBounds::from_simple(
                                    structure.clone(),
                                    &start,
                                )?);
                                ensure!(
                                    starts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                            super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::OceanRuin(start),
                            ) => {
                                bounds.push(start.reference_bounds(structure.clone())?);
                                ensure!(
                                    ocean_starts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                            super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::Mineshaft(start),
                            ) => {
                                bounds.push(start.reference_bounds(structure.clone())?);
                                ensure!(
                                    mineshafts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                            super::BatchPreparedStructureStart::Jigsaw(start)
                            | super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::Jigsaw(start),
                            ) => {
                                bounds.push(start.reference_bounds(structure.clone())?);
                                ensure!(
                                    jigsaw_starts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                            super::BatchPreparedStructureStart::RuinedPortal(start)
                            | super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::RuinedPortal(start),
                            ) => {
                                bounds.push(start.reference_bounds(structure.clone())?);
                                ensure!(
                                    ruined_portal_starts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                            super::BatchPreparedStructureStart::Shipwreck(start)
                            | super::BatchPreparedStructureStart::Supported(
                                PreparedStructureStart::Shipwreck(start),
                            ) => {
                                bounds.push(start.reference_bounds(structure.clone())?);
                                ensure!(
                                    shipwreck_starts.insert(structure, start).is_none(),
                                    "duplicate structure start"
                                );
                            }
                        }
                    }
                }
                self.schedule.complete(pos, stage)?;
                self.starts.insert(pos, starts);
                if !ocean_starts.is_empty() {
                    self.ocean_starts.insert(pos, ocean_starts);
                }
                if !mineshafts.is_empty() {
                    self.mineshafts.insert(pos, mineshafts);
                }
                if !jigsaw_starts.is_empty() {
                    self.jigsaw_starts.insert(pos, jigsaw_starts);
                }
                if !ruined_portal_starts.is_empty() {
                    self.ruined_portal_starts.insert(pos, ruined_portal_starts);
                }
                if !shipwreck_starts.is_empty() {
                    self.shipwreck_starts.insert(pos, shipwreck_starts);
                }
                self.bounds.insert(pos, bounds);
                Ok(())
            })(),
            GenerationStage::StructureReferences => (|| {
                ensure!(
                    !self.references.contains_key(&pos),
                    "structure references already exist"
                );
                let refs = collect_ordered_structure_references(pos, |source| {
                    self.bounds
                        .get(&source)
                        .cloned()
                        .with_context(|| format!("structure starts missing for {source:?}"))
                })?;
                self.schedule.complete(pos, stage)?;
                self.references.insert(pos, refs);
                Ok(())
            })(),
            _ => Err(anyhow::anyhow!("unsupported structure stage {stage:?}")),
        };
        if let Err(error) = result {
            self.failed = true;
            return Err(error);
        }
        Ok(Some((pos, stage)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "diagnostic: requires installed Minecraft 26.3"]
    fn measure_seed_one_structure_candidate_sets() -> Result<()> {
        use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceStack};
        use std::{path::PathBuf, time::Instant};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut provider = ResourceStack::open(&game)?;
        let preset: Value = serde_json::from_slice(
            &provider
                .read_builtin_data("data/minecraft/worldgen/world_preset/normal.json")?
                .context("normal preset missing")?,
        )?;
        let generator = TerrainGenerator::with_structure_context(
            &mut provider,
            &preset["dimensions"]["minecraft:overworld"]["generator"],
            1,
            -64,
            384,
        )?;
        let mut batch = StructureGenerationBatch::from_registry(generator, &mut provider)?;
        let blocks = provider.vanilla_block_ids()?;
        let tags = HeightmapTags::load(&mut provider, &blocks)?;
        for set in &batch.sets {
            let started = Instant::now();
            eprintln!("starting {}:{}", set.namespace, set.path);
            let result = batch.generator.try_generate_batch_structure_set(
                &mut provider,
                &mut batch.evaluator,
                &mut batch.cache,
                &batch.biome_rules,
                set,
                [18, 14],
                |_| Ok(false),
                |value| {
                    let name = value
                        .as_str()
                        .or_else(|| value.get("id").and_then(Value::as_str))
                        .context("block id missing")?;
                    let motion = tags.for_block(name)?;
                    Ok(BlockHeightFlags {
                        is_air: matches!(
                            name,
                            "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                        ),
                        blocks_motion: motion.blocks_motion,
                        blocks_motion_no_leaves: motion.blocks_motion_no_leaves,
                        has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                    })
                },
            );
            eprintln!(
                "finished {}:{} in {:?}",
                set.namespace,
                set.path,
                started.elapsed()
            );
            let result = result?;
            if set.namespace == "minecraft" && set.path == "trial_chambers" {
                ensure!(
                    matches!(result, StructureSetStart::Generated { .. }),
                    "trial chamber fixture did not generate a start"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "diagnostic: requires installed Minecraft 26.3"]
    fn inspect_trial_terrain_contributions() -> Result<()> {
        use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceStack};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut provider = ResourceStack::open(&game)?;
        let preset: Value = serde_json::from_slice(
            &provider
                .read_builtin_data("data/minecraft/worldgen/world_preset/normal.json")?
                .context("normal preset missing")?,
        )?;
        let generator = TerrainGenerator::with_structure_context(
            &mut provider,
            &preset["dimensions"]["minecraft:overworld"]["generator"],
            1,
            -64,
            384,
        )?;
        let mut batch = StructureGenerationBatch::from_registry(generator, &mut provider)?;
        let block_ids = provider.vanilla_block_ids()?;
        let tags = HeightmapTags::load(&mut provider, &block_ids)?;
        let target = ChunkPos { x: 17, z: 12 };
        batch.request_references(target)?;
        while !batch.is_complete() {
            batch.step(&mut provider, &mut |value| {
                let name = value
                    .as_str()
                    .or_else(|| value.get("id").and_then(Value::as_str))
                    .context("block id missing")?;
                let motion = tags.for_block(name)?;
                Ok(BlockHeightFlags {
                    is_air: matches!(
                        name,
                        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                    ),
                    blocks_motion: motion.blocks_motion,
                    blocks_motion_no_leaves: motion.blocks_motion_no_leaves,
                    has_fluid: matches!(name, "minecraft:water" | "minecraft:lava"),
                })
            })?;
        }
        for (id, source) in batch.terrain_start_keys(target)? {
            let pieces = batch.terrain_pieces_for_start(&id, source)?;
            let clipped =
                Beardifier::for_chunk([target.x, target.z], &pieces).map_err(anyhow::Error::msg)?;
            eprintln!(
                "{}:{} at {source:?}: {:?} of {}",
                id.namespace,
                id.path,
                clipped.contribution_counts(),
                pieces.len()
            );
        }
        let order = batch
            .unambiguous_terrain_start_order(target)?
            .context("trial terrain order remained ambiguous")?;
        ensure!(
            order.len() == 2 && order[0].0 != order[1].0,
            "unexpected trial fixture"
        );
        let forward = batch.beardifier_for_chunk(target, &order)?;
        let mut reversed = order.clone();
        reversed.reverse();
        let reverse = batch.beardifier_for_chunk(target, &reversed)?;
        for z in target.z * 16..target.z * 16 + 16 {
            for x in target.x * 16..target.x * 16 + 16 {
                for y in -64..320 {
                    ensure!(
                        forward.sample(x, y, z).to_bits() == reverse.sample(x, y, z).to_bits(),
                        "structure order changed density at {x},{y},{z}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn mixed_plan_rejects_missing_or_inconsistent_starts() -> Result<()> {
        use native_core::beardifier::BoundingBox;
        use native_persistence::{
            nbt::{NamedTag, Tag},
            structure_template::StructureTemplate,
        };
        use native_resources::{
            ocean_ruin::{Piece, Rotation, Temperature},
            structure_start::SimpleStructureKind,
        };
        struct Data;
        impl ResourceProvider for Data {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/example/worldgen/structure/ruin.json")
                    .then(|| br#"{"step":"surface_structures"}"#.to_vec()))
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                ensure!(folder == "worldgen/structure", "unexpected registry");
                Ok(vec![ResourceId::parse("example:ruin")?])
            }
        }
        let id = ResourceId::parse("example:ruin")?;
        let pos = ChunkPos { x: 0, z: 0 };
        let bounds = BoundingBox::new([1, 70, 1], [1, 70, 1]).unwrap();
        let refs = collect_ordered_structure_references(pos, |source| {
            Ok(if source == pos {
                vec![StructureStartBounds {
                    structure: id.clone(),
                    bounds,
                }]
            } else {
                vec![]
            })
        })?;
        let references = BTreeMap::from([(pos, refs)]);
        let schedule = StructureDecorationSchedule::load(&mut Data)?;
        let template = Arc::new(StructureTemplate {
            document: NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![]),
            },
            data_version: Some(5023),
            size: [1, 1, 1],
            palettes: vec![],
            blocks: vec![],
            entities: vec![],
        });
        let piece = super::super::ocean_ruin::PreparedPiece {
            temperature: Temperature::Warm,
            selection: Piece {
                template: "minecraft:underwater_ruin/warm_1".into(),
                position: [1, 70, 1],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            template,
            bounds,
        };
        let start = super::super::ocean_ruin::PreparedStart {
            chunk: [0, 0],
            generation_point: [8, 70, 8],
            terrain_adjustment: TerrainAdjustment::None,
            pieces: vec![piece],
        };
        let mut ocean = BTreeMap::from([(pos, OceanRuinStarts::from([(id.clone(), start)]))]);
        let mut simple = BTreeMap::new();
        assert!(
            mixed_decoration_plan(
                &simple,
                &ocean,
                &BTreeMap::new(),
                &references,
                pos,
                &schedule
            )
            .is_err()
        );
        simple.insert(pos, SimpleStarts::new());
        assert_eq!(
            mixed_decoration_plan(
                &simple,
                &ocean,
                &BTreeMap::new(),
                &references,
                pos,
                &schedule
            )?[0]
                .starts
                .len(),
            1
        );
        let backup = ocean[&pos][&id].clone();
        ocean
            .get_mut(&pos)
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .pieces
            .clear();
        assert!(
            mixed_decoration_plan(
                &simple,
                &ocean,
                &BTreeMap::new(),
                &references,
                pos,
                &schedule
            )
            .is_err()
        );
        ocean.get_mut(&pos).unwrap().insert(id.clone(), backup);
        simple.get_mut(&pos).unwrap().insert(
            id,
            SimpleStructureStart {
                kind: SimpleStructureKind::BuriedTreasure,
                chunk: [0, 0],
                generation_point: [0, 0, 0],
                orientation: None,
                bounds,
                terrain_adjustment: TerrainAdjustment::None,
            },
        );
        assert!(
            mixed_decoration_plan(
                &simple,
                &ocean,
                &BTreeMap::new(),
                &references,
                pos,
                &schedule
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn prepared_hut_states_survive_expansion_and_invalid_insertions() {
        use native_core::beardifier::BoundingBox;
        use native_resources::{
            structure_piece::ScatteredGroundHeight,
            structure_start::{HorizontalDirection, SimpleStructureKind},
        };
        let make_hut = |pos: ChunkPos| SimpleStructureStart {
            kind: SimpleStructureKind::SwampHut,
            chunk: [pos.x, pos.z],
            generation_point: [0, 64, 0],
            orientation: Some(HorizontalDirection::South),
            bounds: BoundingBox::new(
                [pos.x * 16, 64, pos.z * 16],
                [pos.x * 16 + 6, 70, pos.z * 16 + 8],
            )
            .unwrap(),
            terrain_adjustment: TerrainAdjustment::None,
        };
        let first = ChunkPos { x: 0, z: 0 };
        let second = ChunkPos { x: 1, z: 0 };
        let id = ResourceId::parse("minecraft:swamp_hut").unwrap();
        let mut stages = PreparedStructureStages::default();
        stages
            .insert_starts(first, BTreeMap::from([(id.clone(), make_hut(first))]))
            .unwrap();
        let first_key = (id.clone(), first);
        let saved = stages.huts.get_mut(&first_key).unwrap();
        saved.state.ground = ScatteredGroundHeight::from_saved(64);
        saved.state.spawned_witch = true;
        let original = *saved;
        stages
            .insert_starts(second, BTreeMap::from([(id.clone(), make_hut(second))]))
            .unwrap();
        assert_eq!(stages.huts[&first_key], original);
        assert_eq!(stages.huts[&(id.clone(), second)].state, Default::default());
        assert!(stages.insert_starts(first, BTreeMap::new()).is_err());
        let third = ChunkPos { x: 2, z: 0 };
        let mut bad = make_hut(third);
        bad.bounds.max[0] += 1;
        assert!(
            stages
                .insert_starts(third, BTreeMap::from([(id.clone(), bad)]))
                .is_err()
        );
        assert!(!stages.starts.contains_key(&third));
        assert!(!stages.huts.contains_key(&(id, third)));
        assert_eq!(stages.huts[&first_key], original);
    }

    #[test]
    fn decorated_hut_starts_and_states_commit_together() {
        use native_core::beardifier::BoundingBox;
        use native_resources::{
            structure_piece::ScatteredGroundHeight,
            structure_start::{HorizontalDirection, SimpleStructureKind},
        };
        let pos = ChunkPos { x: 0, z: 0 };
        let id = ResourceId::parse("minecraft:swamp_hut").unwrap();
        let key = (id.clone(), pos);
        let start = SimpleStructureStart {
            kind: SimpleStructureKind::SwampHut,
            chunk: [0, 0],
            generation_point: [0, 64, 0],
            orientation: Some(HorizontalDirection::South),
            bounds: BoundingBox::new([3, 64, 3], [9, 70, 11]).unwrap(),
            terrain_adjustment: TerrainAdjustment::None,
        };
        let mut stages = PreparedStructureStages::default();
        stages
            .insert_starts(pos, BTreeMap::from([(id.clone(), start.clone())]))
            .unwrap();
        let mut moved = start.clone();
        moved.bounds = BoundingBox::new([3, 70, 3], [9, 76, 11]).unwrap();
        let mut state = stages.huts[&key].state;
        state.ground = ScatteredGroundHeight::from_saved(70);
        state.spawned_witch = true;
        let saved = super::super::SavedSwampHutPiece::capture(&moved, state).unwrap();
        let updates = BTreeMap::from([(key.clone(), saved)]);
        let missing = (ResourceId::parse("minecraft:missing").unwrap(), pos);
        assert!(
            stages
                .commit_decorated_starts(
                    vec![vec![key.clone(), missing]],
                    vec![vec![moved.clone(), start.clone()]],
                    Some(&updates)
                )
                .is_err()
        );
        assert_eq!(stages.starts[&pos][&id].bounds, start.bounds);
        assert_eq!(stages.huts[&key].state, Default::default());
        assert!(
            stages
                .commit_decorated_starts(vec![vec![key.clone()]], vec![vec![moved.clone()]], None)
                .is_err()
        );
        stages
            .commit_decorated_starts(
                vec![vec![key.clone()]],
                vec![vec![moved.clone()]],
                Some(&updates),
            )
            .unwrap();
        assert_eq!(stages.starts[&pos][&id].bounds, moved.bounds);
        assert_eq!(stages.huts[&key], saved);
    }

    #[test]
    fn captured_decoration_updates_keep_reference_bounds_and_reject_wrong_sources() -> Result<()> {
        use native_core::beardifier::BoundingBox;
        use native_resources::structure_start::SimpleStructureKind;

        let pos = ChunkPos { x: 2, z: -1 };
        let id = ResourceId::parse("minecraft:buried_treasure")?;
        let start = SimpleStructureStart {
            kind: SimpleStructureKind::BuriedTreasure,
            chunk: [pos.x, pos.z],
            generation_point: [41, 90, -7],
            orientation: None,
            bounds: BoundingBox::new([41, 90, -7], [41, 90, -7]).unwrap(),
            terrain_adjustment: TerrainAdjustment::None,
        };
        let bounds = StructureStartBounds::from_simple(id.clone(), &start)?;
        let captured = CapturedStructureStarts {
            position: pos,
            starts: BTreeMap::from([(id.clone(), PreparedStructureStart::Simple(start.clone()))]),
            bounds: vec![bounds],
        };
        let mut moved = start.clone();
        moved.bounds = BoundingBox::new([41, 62, -7], [41, 62, -7]).unwrap();
        let updated = captured.with_decoration_updates(&BTreeMap::from([(
            id.clone(),
            PreparedStructureStart::Simple(moved.clone()),
        )]))?;
        let PreparedStructureStart::Simple(before) = &captured.starts()[&id] else {
            unreachable!()
        };
        let PreparedStructureStart::Simple(after) = &updated.starts()[&id] else {
            unreachable!()
        };
        assert_eq!(before.bounds, start.bounds);
        assert_eq!(after.bounds, moved.bounds);
        assert_eq!(
            updated.reference_bounds()[0].bounds,
            captured.reference_bounds()[0].bounds
        );
        let references = collect_ordered_structure_references(pos, |source| {
            Ok(if source == pos {
                captured.reference_bounds().to_vec()
            } else {
                Vec::new()
            })
        })?;
        let data = updated.structure_data(&references)?;
        let piece = data
            .get("starts")
            .and_then(|starts| starts.get("minecraft:buried_treasure"))
            .and_then(|start| start.get("Children"))
            .context("captured treasure piece is missing")?;
        let native_persistence::nbt::Tag::List { values, .. } = piece else {
            bail!("captured treasure children are not a list")
        };
        assert_eq!(
            values[0].get("BB"),
            Some(&native_persistence::nbt::Tag::IntArray(vec![
                41, 62, -7, 41, 62, -7
            ]))
        );
        assert_eq!(data.get("References"), Some(&references.to_tag()));

        let mut wrong = moved;
        wrong.chunk[0] += 1;
        assert!(
            captured
                .with_decoration_updates(&BTreeMap::from([(
                    id.clone(),
                    PreparedStructureStart::Simple(wrong),
                )]))
                .is_err()
        );
        assert!(
            captured
                .with_decoration_updates(&BTreeMap::from([(
                    ResourceId::parse("minecraft:unknown")?,
                    PreparedStructureStart::Simple(start.clone()),
                )]))
                .is_err()
        );
        let mut wrong = start.clone();
        wrong.kind = SimpleStructureKind::DesertPyramid;
        assert!(
            captured
                .with_decoration_updates(&BTreeMap::from([(
                    id.clone(),
                    PreparedStructureStart::Simple(wrong.clone()),
                )]))
                .is_err()
        );
        let unsupported = CapturedStructureStarts {
            position: pos,
            starts: BTreeMap::from([(id.clone(), PreparedStructureStart::Simple(wrong))]),
            bounds: captured.bounds.clone(),
        };
        assert!(unsupported.structure_data(&references).is_err());
        let PreparedStructureStart::Simple(unchanged) = &captured.starts()[&id] else {
            unreachable!()
        };
        assert_eq!(unchanged.bounds, start.bounds);
        Ok(())
    }

    #[test]
    fn preparation_plan_covers_spawn_light_neighborhood_and_rejects_overflow() {
        let targets = (-1..=1).flat_map(|z| {
            (-1..=1).map(move |x| (ChunkPos { x, z }, GenerationStage::InitializeLight))
        });
        let plan = StructurePreparationPlan::new(targets).unwrap();
        assert_eq!(plan.starts().count(), 23 * 23);
        assert_eq!(plan.references().count(), 7 * 7);
        assert_eq!(plan.terrain().count(), 5 * 5);
        assert!(plan.starts().any(|pos| pos == ChunkPos { x: -11, z: 11 }));
        assert!(
            !plan
                .references()
                .any(|pos| pos.x.abs() > 3 || pos.z.abs() > 3)
        );
        assert!(StructurePreparationPlan::new([]).is_err());
        assert!(
            StructurePreparationPlan::new([(
                ChunkPos { x: i32::MAX, z: 0 },
                GenerationStage::Features
            )])
            .is_err()
        );
    }

    #[test]
    fn inferred_structure_order_requires_unambiguous_float_sum() {
        assert!(terrain_contributions_commute([]));
        assert!(terrain_contributions_commute([(3, 4), (0, 0)]));
        assert!(terrain_contributions_commute([(1, 0), (1, 0)]));
        assert!(terrain_contributions_commute([(0, 1), (0, 1)]));
        assert!(terrain_contributions_commute([(1, 2), (1, 0)]));
        assert!(!terrain_contributions_commute([(2, 0), (1, 0)]));
        assert!(!terrain_contributions_commute([(0, 2), (0, 1)]));
        assert!(!terrain_contributions_commute([(1, 1), (0, 1)]));
    }

    #[test]
    fn chunk_clipping_excludes_remote_structure_contributions() -> Result<()> {
        use native_core::beardifier::{BoundingBox, Junction};
        let piece = |min, max, projection, junctions| StructurePiece {
            bounds: BoundingBox::new(min, max).unwrap(),
            adjustment: TerrainAdjustment::BeardThin,
            ground_delta: 0,
            projection,
            junctions,
        };
        let local = piece(
            [0, 0, 0],
            [4, 8, 4],
            PieceProjection::Rigid,
            vec![Junction {
                position: [0, 0, 0],
            }],
        );
        let far = piece(
            [100, 0, 100],
            [105, 8, 105],
            PieceProjection::Rigid,
            vec![Junction {
                position: [101, 0, 101],
            }],
        );
        let local_beard =
            Beardifier::for_chunk([0, 0], &[local.clone()]).map_err(anyhow::Error::msg)?;
        let far_beard =
            Beardifier::for_chunk([0, 0], &[far.clone()]).map_err(anyhow::Error::msg)?;
        assert_eq!(local_beard.contribution_counts(), (1, 1));
        assert_eq!(far_beard.contribution_counts(), (0, 0));
        assert!(terrain_contributions_commute([
            local_beard.contribution_counts(),
            far_beard.contribution_counts()
        ]));
        let first = Beardifier::for_chunk([0, 0], &[local.clone(), far.clone()])
            .map_err(anyhow::Error::msg)?;
        let second = Beardifier::for_chunk([0, 0], &[far, local]).map_err(anyhow::Error::msg)?;
        for x in -12..=27 {
            for z in -12..=27 {
                assert_eq!(
                    first.sample(x, 0, z).to_bits(),
                    second.sample(x, 0, z).to_bits()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn disjoint_support_proof_rejects_overlap_and_unknown_bounds() -> Result<()> {
        use native_core::beardifier::BoundingBox;
        let a = ResourceId::parse("test:a")?;
        let b = ResourceId::parse("test:b")?;
        let near = BoundingBox::new([0, 0, 0], [10, 10, 10]).unwrap();
        let far = BoundingBox::new([11, 0, 0], [20, 10, 10]).unwrap();
        let mut supports =
            BTreeMap::from([(a.clone(), Some(vec![near])), (b.clone(), Some(vec![far]))]);
        assert!(terrain_supports_disjoint(&supports));
        supports.insert(
            b.clone(),
            Some(vec![BoundingBox::new([10, 0, 0], [20, 10, 10]).unwrap()]),
        );
        assert!(!terrain_supports_disjoint(&supports));
        supports.insert(b, None);
        assert!(!terrain_supports_disjoint(&supports));
        Ok(())
    }
}
