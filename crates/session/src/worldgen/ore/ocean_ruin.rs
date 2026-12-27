//! Access the current decoration region for ocean-ruin floor adjustment.
use super::*;
use native_core::beardifier::BoundingBox;
use native_persistence::nbt::Tag;
#[cfg(test)]
use native_resources::drowned_spawn::initialize_structure_drowned;
use native_resources::ocean_ruin::{DataMarkerKind, FloorWorld, MarkerWorld, handle_data_marker};
use native_resources::tree_leaf_update::ShapeEdgeWorld;
use native_resources::{
    drowned_spawn::{
        MainHandRoll, NautilusJockeyWorld, StructureDrownedWorld,
        initialize_structure_drowned_with_holiday,
    },
    worldgen_region_random::RegionRandom,
};

#[cfg(test)]
mod brushable_tests;

fn fluid_in_water_tag(state: &BlockState, water_fluids: &BTreeSet<String>) -> Result<bool> {
    let fluid =
        match native_world::fluid::FluidState::from_block(state).map_err(anyhow::Error::msg)? {
            None => "minecraft:empty",
            Some(value) => match (value.kind, value.source) {
                (native_world::fluid::FluidKind::Water, true) => "minecraft:water",
                (native_world::fluid::FluidKind::Water, false) => "minecraft:flowing_water",
                (native_world::fluid::FluidKind::Lava, true) => "minecraft:lava",
                (native_world::fluid::FluidKind::Lava, false) => "minecraft:flowing_lava",
            },
        };
    Ok(water_fluids.contains(fluid))
}

struct RuinFloorWorld<'r, 'a, 't> {
    region: &'r mut DecorationRegion<'a>,
    ice_tags: &'t OreBlockTags,
    water_fluids: &'t BTreeSet<String>,
}

/// Complete caller-provided context for placing ruins in a mixed feature pass.
/// The callbacks and their captured state must clone independently.
#[derive(Clone)]
pub struct OceanRuinPlacementContext<'a, C, W> {
    pub ice_tags: &'a OreBlockTags,
    pub water_fluids: &'a BTreeSet<String>,
    pub bubble_fluids: &'a BTreeSet<String>,
    pub registry: &'a native_resources::block_registry::GeneratedBlockRegistry,
    pub sea_level: i32,
    pub region_random: RegionRandom,
    pub construct: C,
    pub context: W,
}

impl<C, W> super::MixedOceanRuinPlacement for OceanRuinPlacementContext<'_, C, W>
where
    C: Clone + FnMut() -> Result<Option<super::super::FreshCreatureRandom>>,
    W: super::super::ocean_ruin::DrownedMarkerContext,
{
    fn worldgen_region_random(&mut self) -> Option<&mut RegionRandom> {
        Some(&mut self.region_random)
    }
    fn needs_ruin_revisions(&self) -> bool {
        self.context.needs_ruin_revisions()
    }
    fn place(
        &mut self,
        region: &mut DecorationRegion<'_>,
        start: &mut super::super::ocean_ruin::PreparedStart,
        clip: BoundingBox,
        random: &mut DecorationRandom,
    ) -> Result<()> {
        region.place_ocean_ruin_start_with_initialized_drowned(
            start,
            self.ice_tags,
            self.water_fluids,
            self.bubble_fluids,
            self.registry,
            self.sea_level,
            clip,
            random,
            &mut self.region_random,
            &mut self.construct,
            &mut self.context,
        )?;
        Ok(())
    }

    fn place_with_context(
        &mut self,
        region: &mut DecorationRegion<'_>,
        key: &super::super::structure_batch::TerrainStartKey,
        start: &mut super::super::ocean_ruin::PreparedStart,
        clip: BoundingBox,
        random: &mut DecorationRandom,
        revisions: &[super::super::structure_batch::StructurePieceRevision],
    ) -> Result<()> {
        let mut staged = self.clone();
        staged.context.begin_ruin_start(key, revisions)?;
        staged.place(region, start, clip, random)?;
        *self = staged;
        Ok(())
    }
}

impl DecorationRegion<'_> {
    /// Place the pieces of one ocean-ruin start in their generation order.
    /// Java checks each piece's current bounds against the chunk clip before
    /// postprocessing it. All caller-owned state is staged until every piece
    /// succeeds; the region itself remains unpublished until `finish`.
    #[allow(clippy::too_many_arguments)]
    pub fn place_ocean_ruin_start_with_initialized_drowned<C, W>(
        &mut self,
        start: &mut super::super::ocean_ruin::PreparedStart,
        ice_tags: &OreBlockTags,
        water_fluids: &BTreeSet<String>,
        bubble_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        sea_level: i32,
        clip: BoundingBox,
        decoration_random: &mut DecorationRandom,
        region_random: &mut RegionRandom,
        construct: &mut C,
        context: &mut W,
    ) -> Result<usize>
    where
        C: Clone + FnMut() -> Result<Option<super::super::FreshCreatureRandom>>,
        W: super::super::ocean_ruin::DrownedMarkerContext,
    {
        ensure!(!self.failed, "generation attempt previously failed");
        ensure!(
            (0..3).all(|axis| clip.min[axis] <= clip.max[axis]),
            "invalid ruin clipping box"
        );
        ensure!(!start.pieces.is_empty(), "ocean ruin start has no pieces");
        ensure!(
            start
                .pieces
                .iter()
                .all(|piece| (0..3).all(|axis| piece.bounds.min[axis] <= piece.bounds.max[axis])),
            "invalid ruin piece bounds"
        );
        let mut staged = start.clone();
        let mut next_decoration = decoration_random.clone();
        let mut next_random = region_random.clone();
        let mut next_construct = construct.clone();
        let mut next_context = context.clone();
        let mut processed = 0;
        for index in 0..staged.pieces.len() {
            let piece = &staged.pieces[index];
            if !(0..3).all(|axis| {
                piece.bounds.max[axis] >= clip.min[axis] && piece.bounds.min[axis] <= clip.max[axis]
            }) {
                continue;
            }
            let piece_bounds: Vec<_> = staged.pieces.iter().map(|piece| piece.bounds).collect();
            next_context.begin_ruin_piece(index, &piece_bounds)?;
            let piece = &mut staged.pieces[index];
            self.place_ocean_ruin_piece_with_initialized_drowned(
                piece,
                ice_tags,
                water_fluids,
                bubble_fluids,
                registry,
                sea_level,
                clip,
                &mut next_decoration,
                &mut next_random,
                &mut next_construct,
                &mut next_context,
            )?;
            processed += 1;
        }
        *start = staged;
        *decoration_random = next_decoration;
        *region_random = next_random;
        *construct = next_construct;
        *context = next_context;
        Ok(processed)
    }

    /// Run a complete ocean-ruin template piece against this unpublished
    /// region. The spawn callback must create the exact structure drowned;
    /// cloning it must isolate all callback state. The caller must stage the
    /// piece, RNG and callback again until the region itself is committed.
    #[allow(clippy::too_many_arguments)]
    pub fn place_ocean_ruin_piece<F>(
        &mut self,
        piece: &mut super::super::ocean_ruin::PreparedPiece,
        ice_tags: &OreBlockTags,
        water_fluids: &BTreeSet<String>,
        bubble_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        sea_level: i32,
        clip: BoundingBox,
        random: &mut DecorationRandom,
        spawn: &mut F,
    ) -> Result<bool>
    where
        F: Clone + FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
    {
        let mut next_spawn = spawn.clone();
        let aligned = std::cell::Cell::new(None);
        let result = self.place_ocean_ruin_piece_inner(
            piece,
            ice_tags,
            water_fluids,
            bubble_fluids,
            registry,
            sea_level,
            clip,
            random,
            &mut next_spawn,
            None,
            &aligned,
        )?;
        *spawn = next_spawn;
        Ok(result)
    }

    /// Place the piece and initialize each structure drowned with its own
    /// constructor RNG and the shared region RNG. All mutable inputs must be
    /// staged by the caller until the enclosing region is published.
    #[allow(clippy::too_many_arguments)]
    pub fn place_ocean_ruin_piece_with_initialized_drowned<C, W>(
        &mut self,
        piece: &mut super::super::ocean_ruin::PreparedPiece,
        ice_tags: &OreBlockTags,
        water_fluids: &BTreeSet<String>,
        bubble_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        sea_level: i32,
        clip: BoundingBox,
        decoration_random: &mut DecorationRandom,
        region_random: &mut RegionRandom,
        construct: &mut C,
        context: &mut W,
    ) -> Result<bool>
    where
        C: Clone + FnMut() -> Result<Option<super::super::FreshCreatureRandom>>,
        W: super::super::ocean_ruin::DrownedMarkerContext,
    {
        let next_random = RefCell::new(region_random.clone());
        let mut next_construct = construct.clone();
        let mut next_context = context.clone();
        let aligned = std::cell::Cell::new(None);
        let mut spawn = |position, world: &World| {
            next_context.set_aligned_ruin_piece(
                aligned.get().context("aligned ruin piece is unavailable")?,
            )?;
            let mut region_random = next_random
                .try_borrow_mut()
                .context("ruin region random is already in use")?;
            draft_initialized_drowned(
                position,
                world,
                &mut region_random,
                &mut next_construct,
                &mut next_context,
            )
        };
        let result = self.place_ocean_ruin_piece_inner(
            piece,
            ice_tags,
            water_fluids,
            bubble_fluids,
            registry,
            sea_level,
            clip,
            decoration_random,
            &mut spawn,
            Some(&next_random),
            &aligned,
        )?;
        drop(spawn);
        *region_random = next_random.into_inner();
        *construct = next_construct;
        *context = next_context;
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_ocean_ruin_piece_inner<F>(
        &mut self,
        piece: &mut super::super::ocean_ruin::PreparedPiece,
        ice_tags: &OreBlockTags,
        water_fluids: &BTreeSet<String>,
        bubble_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        sea_level: i32,
        clip: BoundingBox,
        random: &mut DecorationRandom,
        spawn: &mut F,
        shape_random: Option<&RefCell<RegionRandom>>,
        aligned: &std::cell::Cell<Option<BoundingBox>>,
    ) -> Result<bool>
    where
        F: FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
    {
        ensure!(!self.failed, "generation attempt previously failed");
        let world_seed = self.target.seed;
        let result = piece.post_process(
            &mut RuinPieceRegion {
                marker: RuinMarkerRegion {
                    region: self,
                    registry,
                    water_fluids,
                    sea_level,
                    spawn,
                },
                ice_tags,
                bubble_fluids,
                shape_random,
                aligned,
                temporary_jigsaws: BTreeSet::new(),
            },
            registry,
            world_seed,
            clip,
            random,
        );
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    /// Apply one processed archaeology replacement and materialize its block
    /// entity in Java's template-placement order. The caller must still run
    /// the template fluid and shape passes and the later marker pass.
    pub fn place_ocean_ruin_archaeology_block(
        &mut self,
        position: [i32; 3],
        replacement: &super::super::ocean_ruin::ArchaeologyReplacement,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        ensure!(!self.failed, "generation attempt previously failed");
        self.failed = true;
        self.place_ocean_ruin_archaeology_inner(position, replacement, registry)?;
        self.failed = false;
        Ok(())
    }

    fn matches_generated_brushable(&self, position: [i32; 3], state: &BlockState) -> bool {
        matches!(
            self.monster_entities.get(&position),
            Some(Some(super::super::GeneratedMonsterRoomEntity::Brushable(entity)))
                if entity.position == position && entity.state == *state
        )
    }

    fn remove_generated_brushable(&mut self, position: [i32; 3]) {
        Arc::make_mut(&mut self.monster_entities).remove(&position);
        if let Some(order) = self.entity_order.get_mut(&chunk(position)) {
            Arc::make_mut(order).remove(position);
        }
        if let Some(pending) = self.pending_order.get_mut(&chunk(position)) {
            Arc::make_mut(pending).remove(position);
        }
    }

    fn place_ocean_ruin_archaeology_inner(
        &mut self,
        position: [i32; 3],
        replacement: &super::super::ocean_ruin::ArchaeologyReplacement,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
    ) -> Result<()> {
        ensure!(
            self.writable.contains(&chunk(position)) && !self.is_outside(position[1]),
            "archaeology block outside writable region"
        );
        let brushable = super::super::GeneratedBrushable::from_replacement(position, replacement)?;
        ensure!(
            registry.is_canonical_state(&brushable.state.name, &brushable.state.properties)
                && registry.has_block_entity(&brushable.state.name) == Some(true),
            "invalid archaeology block registry state"
        );
        let old = self.read(position)?;
        let old_brushable = self.matches_generated_brushable(position, &old);
        ensure!(
            registry.is_canonical_state(&old.name, &old.properties)
                && ((registry.has_block_entity(&old.name) == Some(false)
                    && !self.monster_entities.contains_key(&position))
                    || (registry.has_block_entity(&old.name) == Some(true) && old_brushable))
                && !self.bee_nests.contains_key(&position),
            "unsupported archaeology replacement source at {position:?}: {old:?}"
        );
        if old_brushable {
            self.remove_generated_brushable(position);
        }
        // StructureTemplate writes a barrier first whenever processed NBT is
        // present, then writes the final state and resolves its block entity.
        self.set_proto_block(
            position,
            &BlockState {
                name: "minecraft:barrier".into(),
                properties: BTreeMap::new(),
            },
        )?;
        self.set_proto_block(position, &brushable.state)?;
        // WorldGenRegion installs a DUMMY protochunk entry before the
        // template resolves and loads the materialized block entity.
        let pending = Arc::make_mut(self.pending_order.entry(chunk(position)).or_default());
        pending.insert(position);
        pending.remove(position);
        Arc::make_mut(&mut self.monster_entities).insert(
            position,
            Some(super::super::GeneratedMonsterRoomEntity::Brushable(
                brushable,
            )),
        );
        Arc::make_mut(self.entity_order.entry(chunk(position)).or_default()).insert(position);
        Ok(())
    }

    /// Adjust a piece against this unpublished region using active data-pack
    /// ice and water tags. A failed read does not alter the piece origin.
    pub fn align_ocean_ruin(
        &mut self,
        piece: &mut super::super::ocean_ruin::PreparedPiece,
        ice_tags: &OreBlockTags,
        water_fluids: &BTreeSet<String>,
    ) -> Result<()> {
        ensure!(!self.failed, "generation attempt previously failed");
        let mut world = RuinFloorWorld {
            region: self,
            ice_tags,
            water_fluids,
        };
        piece.align_to_floor(&mut world)
    }

    /// Run one clipped marker on an unpublished region. The spawn callback
    /// must create, initialize and serialize a persistent STRUCTURE drowned
    /// against the current difficulty, or return None for a null entity.
    /// Cloning the callback must isolate its state. Callback state and the
    /// decoration random are committed only on success.
    pub fn handle_ocean_ruin_marker<F>(
        &mut self,
        marker: &super::super::ocean_ruin::RuinDataMarker,
        large: bool,
        sea_level: i32,
        water_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        random: &mut DecorationRandom,
        spawn: &mut F,
    ) -> Result<()>
    where
        F: Clone + FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
    {
        let mut next_spawn = spawn.clone();
        self.handle_ocean_ruin_marker_inner(
            marker,
            large,
            sea_level,
            water_fluids,
            registry,
            random,
            &mut next_spawn,
        )?;
        *spawn = next_spawn;
        Ok(())
    }

    /// Initialize and save a structure drowned using separate region and
    /// entity random sources. The constructor returns None when Java's entity
    /// factory returns null. A newly created chicken must be supplied by the
    /// context; unsupported mounted cases fail closed.
    /// All callback state must be cloned independently and staged again by
    /// the caller until the enclosing decoration region is committed.
    pub fn handle_ocean_ruin_marker_with_initialized_drowned<C, W>(
        &mut self,
        marker: &super::super::ocean_ruin::RuinDataMarker,
        large: bool,
        sea_level: i32,
        water_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        decoration_random: &mut DecorationRandom,
        region_random: &mut RegionRandom,
        construct: &mut C,
        context: &mut W,
    ) -> Result<()>
    where
        C: Clone + FnMut() -> Result<Option<super::super::FreshCreatureRandom>>,
        W: super::super::ocean_ruin::DrownedMarkerContext,
    {
        let mut next_random = region_random.clone();
        let mut next_construct = construct.clone();
        let mut next_context = context.clone();
        let mut spawn = |position, world: &World| {
            draft_initialized_drowned(
                position,
                world,
                &mut next_random,
                &mut next_construct,
                &mut next_context,
            )
        };
        self.handle_ocean_ruin_marker_inner(
            marker,
            large,
            sea_level,
            water_fluids,
            registry,
            decoration_random,
            &mut spawn,
        )?;
        *region_random = next_random;
        *construct = next_construct;
        *context = next_context;
        Ok(())
    }

    fn handle_ocean_ruin_marker_inner<F>(
        &mut self,
        marker: &super::super::ocean_ruin::RuinDataMarker,
        large: bool,
        sea_level: i32,
        water_fluids: &BTreeSet<String>,
        registry: &native_resources::block_registry::GeneratedBlockRegistry,
        random: &mut DecorationRandom,
        spawn: &mut F,
    ) -> Result<()>
    where
        F: FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
    {
        ensure!(!self.failed, "generation attempt previously failed");
        let kind = if marker.metadata.matches("chest") {
            DataMarkerKind::Chest
        } else if marker.metadata.matches("drowned") {
            DataMarkerKind::Drowned
        } else {
            DataMarkerKind::Other
        };
        let mut next_random = random.clone();
        self.failed = true;
        handle_data_marker(
            &mut RuinMarkerRegion {
                region: self,
                registry,
                water_fluids,
                sea_level,
                spawn,
            },
            &mut next_random,
            kind,
            marker.position,
            large,
        )?;
        *random = next_random;
        self.failed = false;
        Ok(())
    }
}

pub(in crate::worldgen) fn draft_initialized_drowned<C, W>(
    position: [i32; 3],
    world: &World,
    random: &mut RegionRandom,
    construct: &mut C,
    context: &mut W,
) -> Result<Option<super::super::GeneratedEntityRecord>>
where
    C: FnMut() -> Result<Option<super::super::FreshCreatureRandom>>,
    W: super::super::ocean_ruin::DrownedMarkerContext,
{
    let Some(mut creature) = construct()? else {
        return Ok(None);
    };
    ensure!(
        creature.construction.chicken_egg_time.is_none(),
        "invalid drowned construction"
    );
    let special = context.special_multiplier(position, world)?;
    let mut adapter = DrownedMarkerAdapter {
        position,
        world,
        context,
        enchanted_hand: None,
    };
    let initialized = initialize_structure_drowned_with_holiday(
        &mut adapter,
        random,
        &mut creature.random,
        special,
        |adapter| adapter.context.halloween(),
    )?;
    if initialized.chicken_jockey == native_resources::drowned_spawn::ChickenJockey::Created {
        let chicken = adapter
            .context
            .take_created_chicken()?
            .context("created jockey chicken data is unavailable")?;
        let rider = super::super::generated_drowned::draft_drowned_at_chicken_spawn(
            creature.construction.uuid,
            position,
            initialized.mob,
            initialized.can_pick_up_loot,
        )?;
        return Ok(Some(super::super::GeneratedEntityRecord::Saved(
            attach_created_chicken_rider(chicken, rider, position)?,
        )));
    }
    let main_hand = match (initialized.main_hand, adapter.enchanted_hand) {
        (MainHandRoll::Unchanged, None) => None,
        (MainHandRoll::Trident, None) => Some(default_hand("minecraft:trident")),
        (MainHandRoll::FishingRod, None) => Some(default_hand("minecraft:fishing_rod")),
        (_, Some(tag)) => Some(tag),
    };
    let mut rider_initialization = initialized;
    rider_initialization.post.spawned_nautilus = false;
    let tag = super::super::draft_fresh_structure_drowned(
        creature.construction.uuid,
        position,
        &rider_initialization,
        main_hand,
    )?;
    if initialized.post.spawned_nautilus {
        let nautilus = adapter
            .context
            .take_created_nautilus()?
            .context("created jockey nautilus data is unavailable")?;
        return Ok(Some(super::super::GeneratedEntityRecord::Saved(
            attach_created_nautilus_rider(nautilus, tag, position)?,
        )));
    }
    Ok(Some(super::super::GeneratedEntityRecord::Saved(tag)))
}

fn attach_created_nautilus_rider(mut nautilus: Tag, rider: Tag, position: [i32; 3]) -> Result<Tag> {
    use native_persistence::nbt::TagType;
    let Tag::Compound(ref fields) = nautilus else {
        bail!("jockey nautilus is not a compound")
    };
    for name in ["id", "UUID", "Pos", "Passengers", "PersistenceRequired"] {
        ensure!(
            fields.iter().filter(|(key, _)| key.matches(name)).count() <= 1,
            "duplicate jockey nautilus field {name}"
        );
    }
    ensure!(
        matches!(nautilus.get("id"), Some(Tag::String(id)) if id.matches("minecraft:zombie_nautilus")),
        "invalid jockey nautilus type"
    );
    ensure!(
        nautilus.get("PersistenceRequired") == Some(&Tag::Byte(1)),
        "jockey nautilus is not persistent"
    );
    ensure!(
        nautilus.get("Passengers").is_none(),
        "jockey nautilus already has passengers"
    );
    ensure!(
        matches!(nautilus.get("UUID"), Some(Tag::IntArray(uuid)) if uuid.len() == 4 && rider.get("UUID") != Some(&Tag::IntArray(uuid.clone()))),
        "invalid or duplicate jockey UUID"
    );
    let expected = [
        f64::from(position[0]) + 0.5,
        f64::from(position[1]),
        f64::from(position[2]) + 0.5,
    ];
    ensure!(
        matches!(nautilus.get("Pos"), Some(Tag::List { element_type: TagType::Double, values }) if values == &expected.map(Tag::Double)),
        "jockey nautilus position differs from drowned"
    );
    let Tag::Compound(ref mut fields) = nautilus else {
        unreachable!()
    };
    fields.push((
        "Passengers".into(),
        Tag::List {
            element_type: TagType::Compound,
            values: vec![rider],
        },
    ));
    Ok(nautilus)
}

pub(in crate::worldgen) fn attach_created_chicken_rider(
    mut chicken: Tag,
    rider: Tag,
    position: [i32; 3],
) -> Result<Tag> {
    use native_persistence::nbt::TagType;
    let Tag::Compound(ref fields) = chicken else {
        bail!("jockey chicken is not a compound")
    };
    for name in ["id", "UUID", "Pos", "IsChickenJockey", "Passengers"] {
        ensure!(
            fields.iter().filter(|(key, _)| key.matches(name)).count() <= 1,
            "duplicate jockey chicken field {name}"
        );
    }
    ensure!(
        matches!(chicken.get("id"), Some(Tag::String(id)) if id.matches("minecraft:chicken")),
        "invalid jockey chicken type"
    );
    ensure!(
        chicken.get("IsChickenJockey") == Some(&Tag::Byte(1)),
        "chicken is not marked as a jockey"
    );
    ensure!(
        chicken.get("Passengers").is_none(),
        "jockey chicken already has passengers"
    );
    ensure!(
        matches!(chicken.get("UUID"), Some(Tag::IntArray(uuid)) if uuid.len() == 4 && rider.get("UUID") != Some(&Tag::IntArray(uuid.clone()))),
        "invalid or duplicate jockey UUID"
    );
    let expected = [
        f64::from(position[0]) + 0.5,
        f64::from(position[1]),
        f64::from(position[2]) + 0.5,
    ];
    ensure!(
        matches!(chicken.get("Pos"), Some(Tag::List { element_type: TagType::Double, values }) if values == &expected.map(Tag::Double)),
        "jockey chicken position differs from drowned"
    );
    let Tag::Compound(ref mut fields) = chicken else {
        unreachable!()
    };
    fields.push((
        "Passengers".into(),
        Tag::List {
            element_type: TagType::Compound,
            values: vec![rider],
        },
    ));
    Ok(chicken)
}

fn default_hand(id: &str) -> Tag {
    Tag::Compound(vec![
        ("id".into(), Tag::String(id.into())),
        ("count".into(), Tag::Int(1)),
    ])
}

struct DrownedMarkerAdapter<'a, W> {
    position: [i32; 3],
    world: &'a World,
    context: &'a mut W,
    enchanted_hand: Option<Tag>,
}

impl<W: super::super::ocean_ruin::DrownedMarkerContext> NautilusJockeyWorld
    for DrownedMarkerAdapter<'_, W>
{
    fn more_frequent_drowned_biome(&mut self) -> Result<bool> {
        self.context
            .more_frequent_drowned_biome(self.position, self.world)
    }
    fn spawn_zombie_nautilus(
        &mut self,
        random: &mut RegionRandom,
        persistent: bool,
    ) -> Result<bool> {
        self.context
            .spawn_zombie_nautilus(self.position, self.world, random, persistent)
    }
}
impl<W: super::super::ocean_ruin::DrownedMarkerContext> StructureDrownedWorld
    for DrownedMarkerAdapter<'_, W>
{
    fn try_existing_chicken(&mut self) -> Result<bool> {
        self.context.try_existing_chicken(self.position, self.world)
    }
    fn spawn_chicken_jockey(&mut self, random: &mut RegionRandom) -> Result<bool> {
        self.context
            .spawn_chicken_jockey(self.position, self.world, random)
    }
    fn enchant_weapon(
        &mut self,
        random: &mut RegionRandom,
        weapon: MainHandRoll,
        special: f32,
    ) -> Result<()> {
        self.enchanted_hand = Some(self.context.enchant_weapon(
            self.position,
            self.world,
            random,
            weapon,
            special,
        )?);
        Ok(())
    }
}

struct RuinMarkerRegion<'r, 'a, 't, F> {
    region: &'r mut DecorationRegion<'a>,
    registry: &'t native_resources::block_registry::GeneratedBlockRegistry,
    water_fluids: &'t BTreeSet<String>,
    sea_level: i32,
    spawn: &'r mut F,
}

impl<F> RuinMarkerRegion<'_, '_, '_, F> {
    fn replace_non_entity(&mut self, position: [i32; 3], state: &BlockState) -> Result<()> {
        ensure!(
            self.region.writable.contains(&chunk(position)) && !self.region.is_outside(position[1]),
            "ruin marker outside writable region"
        );
        let old = self.region.read(position)?;
        ensure!(
            self.registry.has_block_entity(&old.name) == Some(false),
            "unsupported ruin marker replacement source: {}",
            old.name
        );
        ensure!(
            !self.region.monster_entities.contains_key(&position),
            "unexpected block entity at ruin marker"
        );
        self.region.set_proto_block(position, state)
    }
}

impl<F> MarkerWorld for RuinMarkerRegion<'_, '_, '_, F>
where
    F: FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
{
    fn fluid_in_water_tag(&mut self, position: [i32; 3]) -> Result<bool> {
        fluid_in_water_tag(&OreWorld::block(self.region, position)?, self.water_fluids)
    }
    fn set_default_chest(&mut self, position: [i32; 3], waterlogged: bool) -> Result<()> {
        let state = BlockState {
            name: "minecraft:chest".into(),
            properties: BTreeMap::from([
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), waterlogged.to_string()),
            ]),
        };
        let old = OreWorld::block(self.region, position)?;
        if old.name == "minecraft:chest" {
            if self
                .region
                .target
                .converted_feature_chunks
                .contains(&chunk(position))
                && self.region.feature_block_entities.is_some()
            {
                Arc::make_mut(&mut self.region.monster_entities).remove(&position);
                self.region.set_proto_block(position, &state)?;
                return Ok(());
            }
            ensure!(
                old == state && self.region.monster_entities.contains_key(&position),
                "unsupported existing chest at ruin marker"
            );
            return Ok(());
        }
        self.replace_non_entity(position, &state)?;
        Arc::make_mut(&mut self.region.monster_entities).insert(
            position,
            Some(super::super::GeneratedMonsterRoomEntity::PendingChest { position, state }),
        );
        Arc::make_mut(
            self.region
                .pending_order
                .entry(chunk(position))
                .or_default(),
        )
        .insert(position);
        Ok(())
    }
    fn chest_entity_exists(&mut self, position: [i32; 3]) -> Result<bool> {
        self.region.resolve_generated_chest_inner(position)
    }
    fn set_chest_loot(&mut self, position: [i32; 3], table: &str, seed: i64) -> Result<()> {
        let chest = match self.region.monster_entities.get(&position) {
            Some(Some(super::super::GeneratedMonsterRoomEntity::EmptyChest(chest))) => {
                chest.with_loot(table, seed)?
            }
            Some(Some(super::super::GeneratedMonsterRoomEntity::Chest(chest))) => {
                chest.with_loot_table(table, seed)?
            }
            _ => bail!("ruin chest entity unavailable"),
        };
        self.region
            .update_converted_chest(position, chest.block_entity())?;
        Arc::make_mut(&mut self.region.monster_entities).insert(
            position,
            Some(super::super::GeneratedMonsterRoomEntity::Chest(chest)),
        );
        Ok(())
    }
    fn create_and_spawn_drowned(&mut self, position: [i32; 3]) -> Result<bool> {
        ensure!(
            self.region.writable.contains(&chunk(position)) && !self.region.is_outside(position[1]),
            "ruin drowned outside writable region"
        );
        let Some(record) = (self.spawn)(position, &self.region.world)? else {
            return Ok(false);
        };
        self.region.record_generated_entity(position, record)?;
        Ok(true)
    }
    fn sea_level(&mut self) -> Result<i32> {
        Ok(self.sea_level)
    }
    fn clear_drowned_marker(&mut self, position: [i32; 3], water: bool) -> Result<()> {
        let state = if water {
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
        self.replace_non_entity(position, &state)
    }
}

impl FloorWorld for RuinFloorWorld<'_, '_, '_> {
    fn min_y(&self) -> i32 {
        self.region.target.min_y
    }

    fn ocean_floor_height(&mut self, x: i32, z: i32) -> Result<i32> {
        OreVeinWorld::ocean_floor_height(self.region, x, z)
    }

    fn floor_scan_passable(&mut self, position: [i32; 3]) -> Result<bool> {
        let state = OreWorld::block(self.region, position)?;
        if is_air(&state) || fluid_in_water_tag(&state, self.water_fluids)? {
            return Ok(true);
        }
        static ICE_TAG: OnceLock<ResourceId> = OnceLock::new();
        self.ice_tags.contains(
            ICE_TAG.get_or_init(|| ResourceId::parse("minecraft:ice").unwrap()),
            &state.name,
        )
    }
}

struct RuinPieceRegion<'r, 'a, 't, F> {
    marker: RuinMarkerRegion<'r, 'a, 't, F>,
    ice_tags: &'t OreBlockTags,
    bubble_fluids: &'t BTreeSet<String>,
    shape_random: Option<&'r RefCell<RegionRandom>>,
    aligned: &'r std::cell::Cell<Option<BoundingBox>>,
    temporary_jigsaws: BTreeSet<[i32; 3]>,
}

impl<F> FloorWorld for RuinPieceRegion<'_, '_, '_, F> {
    fn min_y(&self) -> i32 {
        self.marker.region.target.min_y
    }
    fn ocean_floor_height(&mut self, x: i32, z: i32) -> Result<i32> {
        OreVeinWorld::ocean_floor_height(self.marker.region, x, z)
    }
    fn floor_scan_passable(&mut self, position: [i32; 3]) -> Result<bool> {
        RuinFloorWorld {
            region: self.marker.region,
            ice_tags: self.ice_tags,
            water_fluids: self.marker.water_fluids,
        }
        .floor_scan_passable(position)
    }
}

impl<F> MarkerWorld for RuinPieceRegion<'_, '_, '_, F>
where
    F: FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
{
    fn fluid_in_water_tag(&mut self, position: [i32; 3]) -> Result<bool> {
        self.marker.fluid_in_water_tag(position)
    }
    fn set_default_chest(&mut self, position: [i32; 3], waterlogged: bool) -> Result<()> {
        self.marker.set_default_chest(position, waterlogged)
    }
    fn chest_entity_exists(&mut self, position: [i32; 3]) -> Result<bool> {
        self.marker.chest_entity_exists(position)
    }
    fn set_chest_loot(&mut self, position: [i32; 3], table: &str, seed: i64) -> Result<()> {
        self.marker.set_chest_loot(position, table, seed)
    }
    fn create_and_spawn_drowned(&mut self, position: [i32; 3]) -> Result<bool> {
        self.marker.create_and_spawn_drowned(position)
    }
    fn sea_level(&mut self) -> Result<i32> {
        self.marker.sea_level()
    }
    fn clear_drowned_marker(&mut self, position: [i32; 3], water: bool) -> Result<()> {
        self.marker.clear_drowned_marker(position, water)
    }
}

impl<F> ShapeEdgeWorld for RuinPieceRegion<'_, '_, '_, F> {
    type State = BlockState;
    fn block(&mut self, pos: [i32; 3]) -> Result<BlockState> {
        OreWorld::block(self.marker.region, pos)
    }
    fn update_shape(
        &mut self,
        pos: [i32; 3],
        state: &BlockState,
        direction: [i32; 3],
        neighbor_pos: [i32; 3],
        neighbor: &BlockState,
    ) -> Result<BlockState> {
        use native_world::{
            fluid::{FluidKind, FluidState},
            stairs::{Neighbor, Stair},
        };
        let region = &mut *self.marker.region;
        if native_world::collision::jigsaw_state(state) {
            ensure!(
                self.temporary_jigsaws.contains(&pos)
                    && self
                        .marker
                        .registry
                        .is_canonical_state(&state.name, &state.properties),
                "untracked ruin jigsaw shape"
            );
            return Ok(state.clone());
        }
        if matches!(
            state.name.as_str(),
            "minecraft:kelp" | "minecraft:kelp_plant"
        ) {
            let mut random = self
                .shape_random
                .map(|random| {
                    random
                        .try_borrow_mut()
                        .context("ruin region random is already in use")
                })
                .transpose()?;
            return region.update_generated_kelp_shape(
                pos,
                state,
                direction,
                neighbor,
                random.as_deref_mut(),
            );
        }
        if state.name.starts_with("minecraft:") && state.name.ends_with("_stairs") {
            ensure!(
                self.marker
                    .registry
                    .is_canonical_state(&state.name, &state.properties),
                "unsupported ruin stair state"
            );
            if state.properties["waterlogged"] == "true" {
                region.schedule_shape_fluid_tick(pos, "minecraft:water")?;
            }
            if direction[1] != 0 {
                return Ok(state.clone());
            }
            let stair = Stair::from_state(state).context("invalid ruin stair")?;
            let base = glam::IVec3::from_array(pos);
            let shape = native_world::stairs::shape(stair, |offset| {
                let Some(x) = base.x.checked_add(offset.x) else {
                    return Neighbor::Unknown;
                };
                let Some(z) = base.z.checked_add(offset.z) else {
                    return Neighbor::Unknown;
                };
                let Ok(other) = region.read([x, base.y, z]) else {
                    return Neighbor::Unknown;
                };
                if other.name.starts_with("minecraft:") && other.name.ends_with("_stairs") {
                    if !self
                        .marker
                        .registry
                        .is_canonical_state(&other.name, &other.properties)
                    {
                        return Neighbor::Unknown;
                    }
                    Stair::from_state(&other).map_or(Neighbor::Unknown, Neighbor::Stair)
                } else {
                    Neighbor::Other
                }
            })
            .context("ruin stair needs unavailable neighbors")?;
            let mut result = state.clone();
            result.properties.insert("shape".into(), shape.into());
            return Ok(result);
        }
        if matches!(
            state.name.as_str(),
            "minecraft:suspicious_sand" | "minecraft:suspicious_gravel"
        ) {
            ensure!(
                self.marker
                    .registry
                    .is_canonical_state(&state.name, &state.properties),
                "invalid brushable shape state"
            );
            SimpleBlockWorld::schedule_simple_tick(region, pos)?;
            return Ok(state.clone());
        }
        if matches!(state.name.as_str(), "minecraft:water" | "minecraft:lava") {
            ensure!(
                self.marker
                    .registry
                    .is_canonical_state(&state.name, &state.properties),
                "invalid ruin fluid state"
            );
            let fluid = FluidState::from_block(state)
                .map_err(anyhow::Error::msg)?
                .context("missing fluid")?;
            let other = FluidState::from_block(neighbor).map_err(anyhow::Error::msg)?;
            let id = match (fluid.kind, fluid.source) {
                (FluidKind::Water, true) => "minecraft:water",
                (FluidKind::Water, false) => "minecraft:flowing_water",
                (FluidKind::Lava, true) => "minecraft:lava",
                (FluidKind::Lava, false) => "minecraft:flowing_lava",
            };
            if fluid.source || other.is_some_and(|value| value.source) {
                region.schedule_shape_fluid_tick(pos, id)?;
            }
            if direction == [0, -1, 0]
                && fluid.source
                && fluid.amount == 8
                && self.bubble_fluids.contains(id)
            {
                let down = ResourceId::parse("minecraft:enables_bubble_column_drag_down")?;
                let up = ResourceId::parse("minecraft:enables_bubble_column_push_up")?;
                if region.tags.contains(&down, &neighbor.name)?
                    || region.tags.contains(&up, &neighbor.name)?
                {
                    SimpleBlockWorld::schedule_simple_tick(region, pos)?;
                }
            }
            return Ok(state.clone());
        }
        if matches!(
            state.name.as_str(),
            "minecraft:sand" | "minecraft:red_sand" | "minecraft:gravel"
        ) && state.properties.is_empty()
        {
            SimpleBlockWorld::schedule_simple_tick(region, pos)?;
            return Ok(state.clone());
        }
        if self
            .marker
            .registry
            .is_canonical_state(&state.name, &state.properties)
            && super::super::ocean_ruin::ocean_template_static_full(state).ok() == Some(true)
        {
            return Ok(state.clone());
        }
        ShapeEdgeWorld::update_shape(region, pos, state, direction, neighbor_pos, neighbor)
    }
    fn set_block(&mut self, pos: [i32; 3], state: &BlockState, flags: i32) -> Result<()> {
        ensure!(
            matches!(flags, 2 | 18),
            "unsupported ruin shape write flags"
        );
        if !self.marker.region.writable.contains(&chunk(pos))
            || self.marker.region.is_outside(pos[1])
        {
            return Ok(());
        }
        ensure!(
            self.marker
                .registry
                .is_canonical_state(&state.name, &state.properties),
            "unsupported ruin shape write state"
        );
        self.marker.region.set_proto_block(pos, state)
    }
}

impl<F> super::super::ocean_ruin::OceanRuinPlacementWorld for RuinPieceRegion<'_, '_, '_, F>
where
    F: FnMut([i32; 3], &World) -> Result<Option<super::super::GeneratedEntityRecord>>,
{
    fn piece_aligned(&mut self, bounds: BoundingBox) -> Result<()> {
        self.aligned.set(Some(bounds));
        Ok(())
    }
    fn fluid_at(&mut self, position: [i32; 3]) -> Result<Option<native_world::fluid::FluidState>> {
        let state = OreWorld::block(self.marker.region, position)?;
        self.fluid_of_state(&state)
    }
    fn fluid_of_state(
        &mut self,
        state: &BlockState,
    ) -> Result<Option<native_world::fluid::FluidState>> {
        native_world::fluid::FluidState::from_block(state).map_err(anyhow::Error::msg)
    }
    fn place_template_block(
        &mut self,
        position: [i32; 3],
        state: &BlockState,
        nbt: Option<&Tag>,
        _: &mut DecorationRandom,
    ) -> Result<bool> {
        let region = &mut self.marker.region;
        if !region.writable.contains(&chunk(position)) {
            return Ok(false);
        }
        ensure!(
            region.world.chunks.contains_key(&chunk(position)),
            "ruin block chunk missing"
        );
        let jigsaw = native_world::collision::jigsaw_state(state);
        if region.is_outside(position[1]) {
            ensure!(!jigsaw, "temporary ruin jigsaw is outside the build height");
            return Ok(true);
        }
        if jigsaw {
            ensure!(
                matches!(nbt, Some(Tag::Compound(_)))
                    && self
                        .marker
                        .registry
                        .is_canonical_state(&state.name, &state.properties)
                    && self.marker.registry.has_block_entity(&state.name) == Some(true),
                "unsupported ruin jigsaw block entity"
            );
            ensure!(
                !self.temporary_jigsaws.contains(&position),
                "duplicate temporary ruin jigsaw"
            );
            ensure!(
                !region
                    .light_guard
                    .as_ref()
                    .is_some_and(|guard| guard.registered.contains(&chunk(position))),
                "temporary ruin jigsaw in a registered light chunk is unsupported"
            );
            ensure!(
                !region
                    .target
                    .converted_feature_chunks
                    .contains(&chunk(position)),
                "temporary ruin jigsaw in a converted feature chunk is unsupported"
            );
            let old = region.read(position)?;
            let brushable = region.matches_generated_brushable(position, &old);
            ensure!(
                self.marker
                    .registry
                    .is_canonical_state(&old.name, &old.properties)
                    && ((self.marker.registry.has_block_entity(&old.name) == Some(false)
                        && (disk_safe_solid(&old.name).is_some()
                            || (old.name == "minecraft:seagrass" && old.properties.is_empty())
                            || super::super::ocean_ruin::ocean_template_static_full(&old)
                                .is_ok())
                        && !region.monster_entities.contains_key(&position))
                        || (self.marker.registry.has_block_entity(&old.name) == Some(true)
                            && brushable))
                    && !region.bee_nests.contains_key(&position),
                "unsupported temporary ruin jigsaw source at {position:?}: {old:?}"
            );
            if brushable {
                region.remove_generated_brushable(position);
            }
            region.set_proto_block(
                position,
                &BlockState {
                    name: "minecraft:barrier".into(),
                    properties: BTreeMap::from([("waterlogged".into(), "false".into())]),
                },
            )?;
            region.set_proto_block(position, state)?;
            // The protochunk first records a DUMMY block entity and then
            // materializes it when StructureTemplate loads the marker NBT.
            let pending = Arc::make_mut(region.pending_order.entry(chunk(position)).or_default());
            pending.insert(position);
            pending.remove(position);
            Arc::make_mut(region.entity_order.entry(chunk(position)).or_default()).insert(position);
            self.temporary_jigsaws.insert(position);
            return Ok(true);
        }
        if let Some(nbt) = nbt {
            let replacement = super::super::ocean_ruin::ArchaeologyReplacement {
                state: state.clone(),
                nbt: nbt.clone(),
            };
            region.place_ocean_ruin_archaeology_inner(
                position,
                &replacement,
                self.marker.registry,
            )?;
            return Ok(true);
        }
        ensure!(
            self.marker
                .registry
                .is_canonical_state(&state.name, &state.properties)
                && self.marker.registry.has_block_entity(&state.name) == Some(false)
                && super::super::ocean_ruin::ocean_template_static_full(state).is_ok(),
            "unsupported ruin template block"
        );
        let old = region.read(position)?;
        let brushable = region.matches_generated_brushable(position, &old);
        ensure!(
            self.marker
                .registry
                .is_canonical_state(&old.name, &old.properties)
                && ((self.marker.registry.has_block_entity(&old.name) == Some(false)
                    && (disk_safe_solid(&old.name).is_some()
                        || (old.name == "minecraft:seagrass" && old.properties.is_empty())
                        || super::super::ocean_ruin::ocean_template_static_full(&old).is_ok())
                    && !region.monster_entities.contains_key(&position))
                    || (self.marker.registry.has_block_entity(&old.name) == Some(true)
                        && brushable))
                && !region.bee_nests.contains_key(&position),
            "unsupported ruin template replacement source at {position:?}: {old:?}"
        );
        if brushable {
            region.remove_generated_brushable(position);
        }
        region.set_proto_block(position, state)?;
        Ok(true)
    }
    fn is_liquid_container(&mut self, state: &BlockState) -> Result<bool> {
        Ok(state.name.starts_with("minecraft:")
            && state.name.ends_with("_stairs")
            && self
                .marker
                .registry
                .is_canonical_state(&state.name, &state.properties))
    }
    fn place_liquid(
        &mut self,
        position: [i32; 3],
        state: &BlockState,
        fluid: Option<native_world::fluid::FluidState>,
    ) -> Result<()> {
        if state.properties.get("waterlogged").map(String::as_str) == Some("false")
            && fluid.is_some_and(|value| {
                value.kind == native_world::fluid::FluidKind::Water && value.source
            })
        {
            let mut wet = state.clone();
            wet.properties.insert("waterlogged".into(), "true".into());
            if self.marker.region.writable.contains(&chunk(position))
                && !self.marker.region.is_outside(position[1])
            {
                self.marker.region.set_proto_block(position, &wet)?;
            }
            self.marker
                .region
                .schedule_shape_fluid_tick(position, "minecraft:water")?;
        }
        Ok(())
    }
    fn update_neighbors_at(&mut self, _: [i32; 3], _: &BlockState) -> Result<()> {
        Ok(())
    }
    fn mark_block_entity_changed(&mut self, pos: [i32; 3]) -> Result<()> {
        if self.temporary_jigsaws.contains(&pos) {
            ensure!(
                native_world::collision::jigsaw_state(&self.marker.region.read(pos)?),
                "temporary ruin jigsaw changed"
            );
        }
        Ok(())
    }
    fn place_template_entities(
        &mut self,
        _: &[Tag],
        _: [i32; 3],
        _: native_resources::ocean_ruin::Rotation,
        _: BoundingBox,
    ) -> Result<()> {
        bail!("ocean ruin template entities are unsupported")
    }

    fn finalize_jigsaw_marker(&mut self, position: [i32; 3], state: &BlockState) -> Result<()> {
        let region = &mut self.marker.region;
        if !region.writable.contains(&chunk(position)) {
            return Ok(());
        }
        ensure!(
            region.world.chunks.contains_key(&chunk(position)) && !region.is_outside(position[1]),
            "ruin jigsaw final state is outside the supported region"
        );
        ensure!(
            self.marker
                .registry
                .is_canonical_state(&state.name, &state.properties)
                && self.marker.registry.has_block_entity(&state.name) == Some(false)
                && super::super::ocean_ruin::ocean_template_static_full(state).is_ok(),
            "unsupported ruin jigsaw final state: {state:?}"
        );
        if self.temporary_jigsaws.contains(&position) {
            ensure!(
                native_world::collision::jigsaw_state(&region.read(position)?),
                "temporary ruin jigsaw was replaced"
            );
            region.magma_block_write = state.name == "minecraft:magma_block";
            let result = region.set_proto_block(position, state);
            region.magma_block_write = false;
            result?;
            if let Some(order) = region.entity_order.get_mut(&chunk(position)) {
                Arc::make_mut(order).remove(position);
            }
            if let Some(pending) = region.pending_order.get_mut(&chunk(position)) {
                Arc::make_mut(pending).remove(position);
            }
            self.temporary_jigsaws.remove(&position);
        } else {
            // Decay can omit the jigsaw placement; Java still finalizes the
            // original marker against the current world state.
            let mut unused = DecorationRandom::new(0);
            self.marker.region.magma_block_write = state.name == "minecraft:magma_block";
            let result = self.place_template_block(position, state, None, &mut unused);
            self.marker.region.magma_block_write = false;
            result?;
        }
        if state.name == "minecraft:magma_block" {
            DiskWorld::mark_postprocessing(
                self.marker.region,
                [position[0], position[1].wrapping_add(1), position[2]],
            )?;
        }
        Ok(())
    }

    fn finish_jigsaw_markers(&mut self) -> Result<()> {
        ensure!(
            self.temporary_jigsaws.is_empty(),
            "temporary ruin jigsaw survived marker finalization"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn converted_ruin_marker_replaces_existing_chest_like_java() -> Result<()> {
        use crate::worldgen::{
            GeneratedLootChest,
            entity_order::LivePositions,
            postprocessing_world::{ConvertedBlockEntities, tests as post_tests},
        };
        use native_persistence::nbt::{Tag, TagType};
        use native_resources::structure_start::HorizontalDirection;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let block_ids = resources.vanilla_block_ids()?;
        let motion = HeightmapTags::load(&mut resources, &block_ids)?;
        let (_, tags, _, _) = super::super::tests::fixture();
        let (mut terrain, mut stage, chunk) = post_tests::captured_append_fixture();
        let pos = [2, 8, 1];
        let state = BlockState {
            name: "minecraft:chest".into(),
            properties: BTreeMap::from([
                ("facing".into(), "north".into()),
                ("type".into(), "single".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        };
        let world = Arc::make_mut(&mut terrain.world);
        let id = world.intern_state(state);
        world.set_block_id(pos[0], pos[1], pos[2], id)?;
        stage.source = terrain.snapshot();
        stage.world = terrain.snapshot();
        let chest = GeneratedLootChest::new(
            pos,
            HorizontalDirection::North,
            "minecraft:chests/buried_treasure",
            103,
        )?;
        let mut live = LivePositions::default();
        live.insert(pos);
        let entities = ConvertedBlockEntities::from_proto(
            Tag::List {
                element_type: TagType::Compound,
                values: vec![chest.block_entity()],
            },
            Some(&live),
            None,
        )?;
        stage.set_block_entities(BTreeMap::from([(chunk, entities)]))?;
        let mut input = terrain.captured_postprocessing_feature_input(&stage)?;
        let mut region = input.decoration_region(&tags, &motion, BTreeSet::from([chunk]))?;
        let marker = super::super::super::ocean_ruin::RuinDataMarker {
            source_index: 0,
            position: pos,
            metadata: "chest".into(),
        };
        let water = BTreeSet::from([
            "minecraft:water".to_owned(),
            "minecraft:flowing_water".to_owned(),
        ]);
        let mut random = DecorationRandom::new(31415);
        let mut expected = random.clone();
        let seed = expected.next_long();
        let mut no_spawn =
            |_: [i32; 3],
             _: &World|
             -> Result<Option<super::super::super::GeneratedEntityRecord>> { Ok(None) };
        region.handle_ocean_ruin_marker(
            &marker,
            true,
            63,
            &water,
            &registry,
            &mut random,
            &mut no_spawn,
        )?;
        region.finish()?;
        let data = input
            .live_chest(pos)?
            .context("converted ruin chest is missing")?;
        let table = matches!(data.get("LootTable"), Some(Tag::String(value)) if value.matches("minecraft:chests/underwater_ruin_big"));
        assert_eq!(data.get("LootTableSeed"), Some(&Tag::Long(seed)));
        assert_eq!(random.next_long(), expected.next_long());
        let java = post_tests::java_results(
            "ConvertedFeatureChestOracle",
            include_str!("../../../tests/java/ConvertedFeatureChestOracle.java"),
        );
        assert_eq!(
            java.iter()
                .find(|row| row.starts_with("ruin_loot "))
                .unwrap(),
            &format!("ruin_loot {table} {seed}")
        );
        Ok(())
    }
    use native_core::beardifier::BoundingBox;
    use native_persistence::{
        nbt::{NamedTag, Tag},
        structure_template::StructureTemplate,
    };
    use native_resources::{
        ocean_ruin::{Piece, Rotation, Temperature},
        packs::ResourceProvider,
    };

    #[derive(Clone, Default, Debug, PartialEq)]
    struct DrownedContext {
        calls: usize,
        enchants: usize,
        invalid_difficulty: bool,
        special_calls: usize,
        fail_on_special: Option<usize>,
        create_chicken: bool,
        created_chicken: Option<Tag>,
        create_nautilus: bool,
        created_nautilus: Option<Tag>,
        aligned_pieces: Vec<BoundingBox>,
    }
    impl super::super::super::ocean_ruin::DrownedMarkerContext for DrownedContext {
        fn set_aligned_ruin_piece(&mut self, bounds: BoundingBox) -> Result<()> {
            self.aligned_pieces.push(bounds);
            Ok(())
        }
        fn special_multiplier(&mut self, _: [i32; 3], _: &World) -> Result<f32> {
            self.calls += 1;
            self.special_calls += 1;
            ensure!(
                self.fail_on_special != Some(self.special_calls),
                "injected difficulty failure"
            );
            Ok(if self.invalid_difficulty {
                f32::NAN
            } else {
                1.0
            })
        }
        fn halloween(&mut self) -> Result<bool> {
            Ok(false)
        }
        fn try_existing_chicken(&mut self, _: [i32; 3], _: &World) -> Result<bool> {
            self.calls += 1;
            Ok(false)
        }
        fn spawn_chicken_jockey(
            &mut self,
            position: [i32; 3],
            _: &World,
            _: &mut RegionRandom,
        ) -> Result<bool> {
            self.calls += 1;
            if self.create_chicken {
                self.created_chicken = Some(Tag::Compound(vec![
                    ("id".into(), Tag::String("minecraft:chicken".into())),
                    ("UUID".into(), Tag::IntArray(vec![10, 11, 12, 13])),
                    ("IsChickenJockey".into(), Tag::Byte(1)),
                    (
                        "Pos".into(),
                        Tag::List {
                            element_type: native_persistence::nbt::TagType::Double,
                            values: vec![
                                Tag::Double(f64::from(position[0]) + 0.5),
                                Tag::Double(f64::from(position[1])),
                                Tag::Double(f64::from(position[2]) + 0.5),
                            ],
                        },
                    ),
                ]));
            }
            Ok(self.create_chicken)
        }
        fn take_created_chicken(&mut self) -> Result<Option<Tag>> {
            Ok(self.created_chicken.take())
        }
        fn take_created_nautilus(&mut self) -> Result<Option<Tag>> {
            Ok(self.created_nautilus.take())
        }
        fn enchant_weapon(
            &mut self,
            _: [i32; 3],
            _: &World,
            random: &mut RegionRandom,
            weapon: MainHandRoll,
            _: f32,
        ) -> Result<Tag> {
            self.calls += 1;
            self.enchants += 1;
            let id = match weapon {
                MainHandRoll::Trident => "minecraft:trident",
                MainHandRoll::FishingRod => "minecraft:fishing_rod",
                MainHandRoll::Unchanged => bail!("unexpected empty weapon"),
            };
            let Tag::Compound(mut fields) = default_hand(id) else {
                unreachable!()
            };
            fields.push(("test_enchantment".into(), Tag::Long(random.next_long())));
            Ok(Tag::Compound(fields))
        }
        fn more_frequent_drowned_biome(&mut self, _: [i32; 3], _: &World) -> Result<bool> {
            self.calls += 1;
            Ok(false)
        }
        fn spawn_zombie_nautilus(
            &mut self,
            position: [i32; 3],
            _: &World,
            _: &mut RegionRandom,
            persistent: bool,
        ) -> Result<bool> {
            ensure!(persistent, "structure nautilus must be persistent");
            self.calls += 1;
            if self.create_nautilus {
                self.created_nautilus = Some(Tag::Compound(vec![
                    ("id".into(), Tag::String("minecraft:zombie_nautilus".into())),
                    ("UUID".into(), Tag::IntArray(vec![10, 11, 12, 13])),
                    ("PersistenceRequired".into(), Tag::Byte(1)),
                    (
                        "Pos".into(),
                        Tag::List {
                            element_type: native_persistence::nbt::TagType::Double,
                            values: vec![
                                Tag::Double(f64::from(position[0]) + 0.5),
                                Tag::Double(f64::from(position[1])),
                                Tag::Double(f64::from(position[2]) + 0.5),
                            ],
                        },
                    ),
                ]));
            }
            Ok(self.create_nautilus)
        }
    }
    impl super::super::super::ocean_ruin::DrownedSpawnEffects for DrownedContext {
        fn try_existing_chicken(&mut self, pos: [i32; 3], world: &World) -> Result<bool> {
            super::super::super::ocean_ruin::DrownedMarkerContext::try_existing_chicken(
                self, pos, world,
            )
        }
        fn spawn_chicken_jockey(
            &mut self,
            pos: [i32; 3],
            world: &World,
            random: &mut RegionRandom,
            _: &super::super::super::BiomeNeighborhood,
        ) -> Result<bool> {
            super::super::super::ocean_ruin::DrownedMarkerContext::spawn_chicken_jockey(
                self, pos, world, random,
            )
        }
        fn enchant_weapon(
            &mut self,
            pos: [i32; 3],
            world: &World,
            random: &mut RegionRandom,
            weapon: MainHandRoll,
            special: f32,
        ) -> Result<Tag> {
            super::super::super::ocean_ruin::DrownedMarkerContext::enchant_weapon(
                self, pos, world, random, weapon, special,
            )
        }
        fn spawn_zombie_nautilus(
            &mut self,
            pos: [i32; 3],
            world: &World,
            random: &mut RegionRandom,
            persistent: bool,
        ) -> Result<bool> {
            super::super::super::ocean_ruin::DrownedMarkerContext::spawn_zombie_nautilus(
                self, pos, world, random, persistent,
            )
        }
    }

    #[test]
    fn created_nautilus_stores_final_drowned_as_passenger() -> Result<()> {
        use super::super::super::{FreshCreatureRandom, GeneratedEntityRecord};
        use native_core::random::LegacyRandom;
        use native_persistence::nbt::TagType;
        let id = ResourceId::parse("minecraft:drowned")?;
        let position = [3, 10, -2];
        let (terrain, _, _, _) = super::super::tests::fixture();
        let world = terrain.snapshot();
        for seed in 0..50_000 {
            let mut random = RegionRandom::Legacy(LegacyRandom::new(seed));
            let mut construct = || Ok(Some(FreshCreatureRandom::from_seed(&id, 42)?));
            let mut context = DrownedContext {
                create_nautilus: true,
                ..Default::default()
            };
            let Some(GeneratedEntityRecord::Saved(saved)) = draft_initialized_drowned(
                position,
                &world,
                &mut random,
                &mut construct,
                &mut context,
            )?
            else {
                bail!("missing entity")
            };
            if !matches!(saved.get("id"), Some(Tag::String(id)) if id.matches("minecraft:zombie_nautilus"))
            {
                continue;
            }
            assert!(context.created_nautilus.is_none());
            let Some(Tag::List {
                element_type: TagType::Compound,
                values,
            }) = saved.get("Passengers")
            else {
                bail!("missing passenger")
            };
            ensure!(values.len() == 1, "unexpected passenger count");
            assert!(
                matches!(values[0].get("id"), Some(Tag::String(id)) if id.matches("minecraft:drowned"))
            );
            assert!(
                matches!(values[0].get("equipment").and_then(|v| v.get("mainhand")).and_then(|v| v.get("id")), Some(Tag::String(id)) if id.matches("minecraft:trident"))
            );
            return Ok(());
        }
        bail!("no deterministic nautilus jockey seed")
    }

    #[test]
    fn created_chicken_stores_drowned_at_spawn_time() -> Result<()> {
        use super::super::super::{FreshCreatureRandom, GeneratedEntityRecord};
        use native_core::random::LegacyRandom;
        use native_persistence::nbt::TagType;

        let drowned = ResourceId::parse("minecraft:drowned")?;
        let position = [3, 10, -2];
        let (terrain, _, _, _) = super::super::tests::fixture();
        let world = terrain.snapshot();
        for seed in 0..100_000 {
            let mut probe = RegionRandom::Legacy(LegacyRandom::new(seed));
            let mob =
                native_resources::worldgen_region_random::finalize_mob_base(&mut probe, false);
            let pickup = probe.next_float() < 0.55;
            if probe.next_float() >= 0.05
                || f64::from(probe.next_float()) < 0.05
                || f64::from(probe.next_float()) >= 0.05
            {
                continue;
            }
            let mut random = RegionRandom::Legacy(LegacyRandom::new(seed));
            let mut construct = || Ok(Some(FreshCreatureRandom::from_seed(&drowned, 42)?));
            let uuid = FreshCreatureRandom::from_seed(&drowned, 42)?
                .construction
                .uuid;
            let mut context = DrownedContext {
                create_chicken: true,
                ..Default::default()
            };
            let Some(GeneratedEntityRecord::Saved(chicken)) = draft_initialized_drowned(
                position,
                &world,
                &mut random,
                &mut construct,
                &mut context,
            )?
            else {
                bail!("missing chicken")
            };
            assert!(context.created_chicken.is_none());
            let expected = super::super::super::generated_drowned::draft_drowned_at_chicken_spawn(
                uuid, position, mob, pickup,
            )?;
            assert_eq!(
                chicken.get("Passengers"),
                Some(&Tag::List {
                    element_type: TagType::Compound,
                    values: vec![expected]
                })
            );
            assert!(
                matches!(chicken.get("id"), Some(Tag::String(id)) if id.matches("minecraft:chicken"))
            );
            return Ok(());
        }
        bail!("no deterministic chicken jockey seed")
    }

    struct IceTag(bool);
    impl ResourceProvider for IceTag {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            if path != "data/minecraft/tags/block/ice.json" {
                return Ok(None);
            }
            Ok(Some(if self.0 {
                br#"{"values":["minecraft:stone"]}"#.to_vec()
            } else {
                br#"{"values":[]}"#.to_vec()
            }))
        }
    }

    struct MotionTags;
    impl ResourceProvider for MotionTags {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(match path {
                "data/minecraft/tags/block/blocks_motion_in_heightmap.json"
                | "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                    Some(br#"{"values":["minecraft:stone","minecraft:chest"]}"#.to_vec())
                }
                _ => None,
            })
        }
    }

    #[test]
    fn region_uses_active_ice_tag_and_keeps_piece_on_failure() {
        let registry = BTreeSet::from(["minecraft:air".to_string(), "minecraft:stone".to_string()]);
        let id = ResourceId::parse("minecraft:ice").unwrap();
        let tags = |include| {
            OreBlockTags::load(
                &mut IceTag(include),
                &registry,
                &BTreeSet::from([id.clone()]),
            )
            .unwrap()
        };
        let empty_ice = tags(false);
        let custom_ice = tags(true);
        let missing = OreBlockTags::load(&mut IceTag(false), &registry, &BTreeSet::new()).unwrap();
        let (mut terrain, region_tags, motion, _) = super::super::tests::fixture();
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain
            .decoration_region(&region_tags, &motion, writable)
            .unwrap();
        let mut piece = super::super::super::ocean_ruin::PreparedPiece {
            temperature: native_resources::ocean_ruin::Temperature::Warm,
            selection: Piece {
                template: "minecraft:test".into(),
                position: [8, 90, 8],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            template: Arc::new(StructureTemplate {
                document: NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![]),
                },
                data_version: Some(5023),
                size: [1, 1, 1],
                palettes: vec![],
                blocks: vec![],
                entities: vec![],
            }),
            bounds: BoundingBox::new([8, 90, 8], [8, 90, 8]).unwrap(),
        };
        let water = BTreeSet::from([
            "minecraft:water".to_string(),
            "minecraft:flowing_water".to_string(),
        ]);
        assert!(
            region
                .align_ocean_ruin(&mut piece, &missing, &water)
                .is_err()
        );
        assert_eq!(piece.selection.position, [8, 90, 8]);
        region
            .align_ocean_ruin(&mut piece, &empty_ice, &water)
            .unwrap();
        assert_eq!(piece.selection.position, [8, 8, 8]);
        region
            .align_ocean_ruin(&mut piece, &custom_ice, &water)
            .unwrap();
        assert_eq!(piece.selection.position, [8, 2, 8]);
        assert_eq!(piece.bounds.min, [8, 2, 8]);
        assert_eq!(piece.bounds.max, [8, 2, 8]);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn region_stages_waterlogged_ruin_chest_and_drowned_marker() -> Result<()> {
        use super::super::super::GeneratedEntityRecord;
        use super::super::super::ocean_ruin::RuinDataMarker;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let (mut terrain, region_tags, _, _) = super::super::tests::fixture();
        let block_ids = [
            "minecraft:stone",
            "minecraft:air",
            "minecraft:water",
            "minecraft:chest",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let motion = HeightmapTags::load(&mut MotionTags, &block_ids)?;
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&region_tags, &motion, writable)?;
        let water = BTreeSet::from([
            "minecraft:water".to_owned(),
            "minecraft:flowing_water".to_owned(),
        ]);
        let chest_pos = [8, 8, 8];
        region.set_proto_block(
            chest_pos,
            &BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            },
        )?;
        let mut random = DecorationRandom::new(31415);
        let mut expected = random.clone();
        let expected_seed = expected.next_long();
        let marker = RuinDataMarker {
            source_index: 0,
            position: chest_pos,
            metadata: "chest".into(),
        };
        let mut no_spawn =
            |_: [i32; 3], _: &World| -> Result<Option<GeneratedEntityRecord>> { Ok(None) };
        region.handle_ocean_ruin_marker(
            &marker,
            true,
            63,
            &water,
            &registry,
            &mut random,
            &mut no_spawn,
        )?;
        assert_eq!(random.next_long(), expected.next_long());
        let chest_state = OreWorld::block(&mut region, chest_pos)?;
        assert_eq!(chest_state.name, "minecraft:chest");
        assert_eq!(
            chest_state
                .properties
                .get("waterlogged")
                .map(String::as_str),
            Some("true")
        );
        let Some(Some(super::super::super::GeneratedMonsterRoomEntity::Chest(chest))) =
            region.monster_entities.get(&chest_pos)
        else {
            anyhow::bail!("missing ruin chest")
        };
        assert_eq!(chest.loot_seed, expected_seed);
        assert!(
            matches!(chest.block_entity().get("LootTable"), Some(Tag::String(id)) if id.matches("minecraft:chests/underwater_ruin_big"))
        );

        let drowned_pos = [9, 8, 8];
        let drowned = RuinDataMarker {
            source_index: 1,
            position: drowned_pos,
            metadata: "drowned".into(),
        };
        region.handle_ocean_ruin_marker(
            &drowned,
            false,
            63,
            &water,
            &registry,
            &mut random,
            &mut no_spawn,
        )?;
        assert_eq!(
            OreWorld::block(&mut region, drowned_pos)?.name,
            "minecraft:air"
        );
        let mut spawn = |_: [i32; 3], _: &World| -> Result<Option<GeneratedEntityRecord>> {
            Ok(Some(GeneratedEntityRecord::Saved(Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:drowned".into()),
            )]))))
        };
        region.handle_ocean_ruin_marker(
            &drowned,
            false,
            63,
            &water,
            &registry,
            &mut random,
            &mut spawn,
        )?;
        let state = OreWorld::block(&mut region, drowned_pos)?;
        assert_eq!(state.name, "minecraft:water");
        assert_eq!(state.properties.get("level").map(String::as_str), Some("0"));
        assert_eq!(
            region
                .generated_entities
                .get(&chunk(drowned_pos))
                .unwrap()
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn initialized_drowned_marker_composes_rng_equipment_and_rolls_back() -> Result<()> {
        use super::super::super::{
            FreshCreatureRandom,
            ocean_ruin::{DrownedMarkerContext, RuinDataMarker},
        };
        use native_core::random::LegacyRandom;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let (mut terrain, region_tags, _, _) = super::super::tests::fixture();
        let ids = [
            "minecraft:stone",
            "minecraft:air",
            "minecraft:water",
            "minecraft:chest",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let motion = HeightmapTags::load(&mut MotionTags, &ids)?;
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&region_tags, &motion, writable)?;
        let water = BTreeSet::from([
            "minecraft:water".to_owned(),
            "minecraft:flowing_water".to_owned(),
        ]);
        let position = [8, 8, 8];
        let marker = RuinDataMarker {
            source_index: 0,
            position,
            metadata: "drowned".into(),
        };
        let drowned = ResourceId::parse("minecraft:drowned")?;
        let mut decoration = DecorationRandom::new(8123);
        let mut expected_decoration = decoration.clone();
        let mut context = DrownedContext::default();
        for i in 0..512_i64 {
            let entity_seed = i * 98317 + 3329;
            let mut construct = || Ok(Some(FreshCreatureRandom::from_seed(&drowned, entity_seed)?));
            let mut random = RegionRandom::Legacy(LegacyRandom::new(i * 671231 - 12345));
            let mut expected_random = random.clone();
            let mut expected_context = context.clone();
            let mut creature = construct()?.unwrap();
            let special = expected_context.special_multiplier(position, &region.world)?;
            let halloween = expected_context.halloween()?;
            let mut adapter = DrownedMarkerAdapter {
                position,
                world: &region.world,
                context: &mut expected_context,
                enchanted_hand: None,
            };
            let initialized = initialize_structure_drowned(
                &mut adapter,
                &mut expected_random,
                &mut creature.random,
                special,
                halloween,
            )?;
            let hand = match (initialized.main_hand, adapter.enchanted_hand) {
                (MainHandRoll::Unchanged, None) => None,
                (MainHandRoll::Trident, None) => Some(default_hand("minecraft:trident")),
                (MainHandRoll::FishingRod, None) => Some(default_hand("minecraft:fishing_rod")),
                (_, Some(tag)) => Some(tag),
            };
            let expected = super::super::super::draft_fresh_structure_drowned(
                creature.construction.uuid,
                position,
                &initialized,
                hand,
            )?;
            region.handle_ocean_ruin_marker_with_initialized_drowned(
                &marker,
                false,
                63,
                &water,
                &registry,
                &mut decoration,
                &mut random,
                &mut construct,
                &mut context,
            )?;
            assert_eq!(context, expected_context);
            assert_eq!(random.next_long(), expected_random.next_long());
            let records = region.generated_entities.get(&chunk(position)).unwrap();
            assert_eq!(records.last(), Some(&expected));
            assert_eq!(records.len(), (i + 1) as usize);
        }
        assert!(
            context.enchants > 0,
            "sample must exercise enchantment provider"
        );
        assert_eq!(decoration.next_long(), expected_decoration.next_long());
        assert_eq!(
            OreWorld::block(&mut region, position)?.name,
            "minecraft:water"
        );

        let before_count = region
            .generated_entities
            .get(&chunk(position))
            .unwrap()
            .len();
        let mut null_factory = || -> Result<Option<FreshCreatureRandom>> { Ok(None) };
        let mut region_random = RegionRandom::Legacy(LegacyRandom::new(91));
        let mut untouched_random = region_random.clone();
        let before_context = context.clone();
        region.handle_ocean_ruin_marker_with_initialized_drowned(
            &marker,
            false,
            63,
            &water,
            &registry,
            &mut decoration,
            &mut region_random,
            &mut null_factory,
            &mut context,
        )?;
        assert_eq!(context, before_context);
        assert_eq!(region_random.next_long(), untouched_random.next_long());
        assert_eq!(
            region
                .generated_entities
                .get(&chunk(position))
                .unwrap()
                .len(),
            before_count
        );

        let mut context = DrownedContext {
            invalid_difficulty: true,
            ..Default::default()
        };
        let before_context = context.clone();
        let mut random = RegionRandom::Legacy(LegacyRandom::new(42));
        let mut before_random = random.clone();
        let mut before_decoration = decoration.clone();
        let mut construct = || Ok(Some(FreshCreatureRandom::from_seed(&drowned, 123)?));
        assert!(
            region
                .handle_ocean_ruin_marker_with_initialized_drowned(
                    &marker,
                    false,
                    63,
                    &water,
                    &registry,
                    &mut decoration,
                    &mut random,
                    &mut construct,
                    &mut context
                )
                .is_err()
        );
        assert_eq!(context, before_context);
        assert_eq!(random.next_long(), before_random.next_long());
        assert_eq!(decoration.next_long(), before_decoration.next_long());
        assert_eq!(
            region
                .generated_entities
                .get(&chunk(position))
                .unwrap()
                .len(),
            before_count
        );
        assert!(region.failed);
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn archaeology_block_records_deferred_loot_and_rolls_back() -> Result<()> {
        use super::super::super::ocean_ruin::ArchaeologyReplacement;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        let ids = [
            "minecraft:stone",
            "minecraft:air",
            "minecraft:chest",
            "minecraft:barrier",
            "minecraft:suspicious_sand",
            "minecraft:suspicious_gravel",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let motion = HeightmapTags::load(&mut MotionTags, &ids)?;
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let replacement = |name: &str, seed| ArchaeologyReplacement {
            state: BlockState {
                name: name.into(),
                properties: BTreeMap::from([("dusted".into(), "0".into())]),
            },
            nbt: Tag::Compound(vec![
                (
                    "LootTable".into(),
                    Tag::String("minecraft:archaeology/ocean_ruin_warm".into()),
                ),
                ("LootTableSeed".into(), Tag::Long(seed)),
            ]),
        };
        let sand = replacement("minecraft:suspicious_sand", 73);
        let gravel = replacement("minecraft:suspicious_gravel", 0);
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        region.place_ocean_ruin_archaeology_block([8, 8, 8], &sand, &registry)?;
        region.place_ocean_ruin_archaeology_block([9, 8, 8], &gravel, &registry)?;
        region.finish()?;
        let Tag::List { values, .. } =
            terrain.generated_block_entity_data(ChunkPos { x: 0, z: 0 }, &registry)?
        else {
            bail!("missing entities")
        };
        assert_eq!(values.len(), 2);
        assert!(values.iter().any(|tag| tag.get("x") == Some(&Tag::Int(8))
            && tag.get("LootTableSeed") == Some(&Tag::Long(73))));
        assert!(values.iter().any(|tag| tag.get("x") == Some(&Tag::Int(9)) && tag.get("LootTableSeed").is_none()));
        let before = terrain.snapshot();
        let writable = before.chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        assert!(
            region
                .place_ocean_ruin_archaeology_block(
                    [10, 8, 8],
                    &replacement("minecraft:stone", 0),
                    &registry
                )
                .is_err()
        );
        assert!(region.finish().is_err());
        assert_eq!(terrain.snapshot().block(10, 8, 8), before.block(10, 8, 8));
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn region_places_ocean_ruin_piece_and_discards_failed_attempt() -> Result<()> {
        check_ocean_ruin_region(false)?;
        check_ocean_ruin_region(true)
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn region_finalizes_ruin_jigsaws_and_rolls_back_unsupported_states() -> Result<()> {
        use super::super::super::{GeneratedEntityRecord, ocean_ruin::PreparedPiece};
        use native_persistence::structure_template::TemplateBlock;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let ice = OreBlockTags::load(
            &mut IceTag(false),
            &ids,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let motion = HeightmapTags::load(&mut resources, &ids)?;
        let template = Arc::new(StructureTemplate {
            document: NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![]),
            },
            data_version: Some(5023),
            size: [2, 1, 1],
            palettes: vec![vec![Tag::Compound(vec![(
                "id".into(),
                Tag::String("minecraft:jigsaw".into()),
            )])]],
            blocks: ["minecraft:stone_bricks", "minecraft:magma_block"]
                .into_iter()
                .enumerate()
                .map(|(x, final_state)| TemplateBlock {
                    position: [x as i32, 0, 0],
                    state: 0,
                    nbt: Some(Tag::Compound(vec![(
                        "final_state".into(),
                        Tag::String(final_state.into()),
                    )])),
                })
                .collect(),
            entities: vec![],
        });
        let water = BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
        let bubbles = BTreeSet::new();
        let clip = BoundingBox::new([0, 0, 0], [15, 15, 15]).unwrap();
        for integrity in [0.0, 1.0] {
            let (mut terrain, tags, _, _) = super::super::tests::fixture();
            let mut piece = PreparedPiece {
                temperature: Temperature::Warm,
                selection: Piece {
                    template: "minecraft:test".into(),
                    position: [1, 15, 1],
                    rotation: Rotation::None,
                    integrity,
                    large: false,
                },
                template: Arc::clone(&template),
                bounds: BoundingBox::new([1, 15, 1], [2, 15, 1]).unwrap(),
            };
            let writable = terrain.snapshot().chunks.keys().copied().collect();
            let mut region = terrain.decoration_region(&tags, &motion, writable)?;
            let mut random = DecorationRandom::new(42);
            let mut expected_random = random.clone();
            let mut no_spawn =
                |_: [i32; 3], _: &World| -> Result<Option<GeneratedEntityRecord>> { Ok(None) };
            assert!(region.place_ocean_ruin_piece(
                &mut piece,
                &ice,
                &water,
                &bubbles,
                &registry,
                63,
                clip,
                &mut random,
                &mut no_spawn
            )?);
            assert_eq!(random.next_long(), expected_random.next_long());
            assert_eq!(region.read([1, 8, 1])?.name, "minecraft:stone_bricks");
            assert_eq!(region.read([2, 8, 1])?.name, "minecraft:magma_block");
            let chunk = ChunkPos { x: 0, z: 0 };
            let marks = &region.feature_marks[&chunk];
            assert!(
                marks
                    .sections()
                    .iter()
                    .enumerate()
                    .any(|(section, positions)| positions
                        .iter()
                        .any(|&packed| marks.unpack(section, packed, 0, 0) == Some([2, 9, 1])))
            );
            if let Some(live) = region.entity_order.get(&chunk) {
                let saved = live.saving_order_with_pending(
                    region.pending_order.get(&chunk).map(AsRef::as_ref),
                )?;
                assert!(!saved.contains(&[1, 8, 1]) && !saved.contains(&[2, 8, 1]));
            }
            region.finish()?;

            let before = terrain.snapshot();
            let writable = before.chunks.keys().copied().collect();
            let mut region = terrain.decoration_region(&tags, &motion, writable)?;
            let mut invalid = piece.clone();
            Arc::make_mut(&mut invalid.template).blocks[1].nbt = Some(Tag::Compound(vec![(
                "final_state".into(),
                Tag::String("minecraft:chest".into()),
            )]));
            let before_piece = invalid.selection.clone();
            let mut before_random = random.clone();
            assert!(
                region
                    .place_ocean_ruin_piece(
                        &mut invalid,
                        &ice,
                        &water,
                        &bubbles,
                        &registry,
                        63,
                        clip,
                        &mut random,
                        &mut no_spawn
                    )
                    .is_err()
            );
            assert_eq!(invalid.selection, before_piece);
            assert_eq!(random.next_long(), before_random.next_long());
            assert!(region.finish().is_err());
            assert_eq!(terrain.snapshot().block(1, 8, 1), before.block(1, 8, 1));
            assert_eq!(terrain.snapshot().block(2, 8, 1), before.block(2, 8, 1));
        }
        Ok(())
    }

    fn check_ocean_ruin_region(seagrass: bool) -> Result<()> {
        use super::super::super::{GeneratedEntityRecord, ocean_ruin::PreparedPiece};
        use native_persistence::structure_template::TemplateBlock;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let ice_id = ResourceId::parse("minecraft:ice")?;
        let ice = OreBlockTags::load(&mut IceTag(false), &ids, &BTreeSet::from([ice_id]))?;
        let motion = HeightmapTags::load(&mut resources, &ids)?;
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        if seagrass {
            let writable = terrain.snapshot().chunks.keys().copied().collect();
            let mut setup = terrain.decoration_region(&tags, &motion, writable)?;
            let state = BlockState {
                name: "minecraft:seagrass".into(),
                properties: BTreeMap::new(),
            };
            setup.set_proto_block([1, 8, 1], &state)?;
            setup.set_proto_block([2, 8, 1], &state)?;
            setup.finish()?;
        }
        let mut palette: Vec<_> = [
            "stone_bricks",
            "stone_brick_stairs",
            "sand",
            "structure_block",
        ]
        .into_iter()
        .map(|id| {
            Tag::Compound(vec![(
                "id".into(),
                Tag::String(format!("minecraft:{id}").as_str().into()),
            )])
        })
        .collect();
        palette.push(Tag::Compound(vec![
            (
                "id".into(),
                Tag::String("minecraft:stone_brick_stairs".into()),
            ),
            (
                "properties".into(),
                Tag::Compound(vec![("facing".into(), Tag::String("east".into()))]),
            ),
        ]));
        let marker_nbt = Tag::Compound(vec![
            ("mode".into(), Tag::String("DATA".into())),
            ("metadata".into(), Tag::String("chest".into())),
        ]);
        let blocks = vec![
            TemplateBlock {
                position: [0, 0, 0],
                state: 0,
                nbt: None,
            },
            TemplateBlock {
                position: [1, 0, 0],
                state: 1,
                nbt: None,
            },
            TemplateBlock {
                position: [1, 0, 1],
                state: 4,
                nbt: None,
            },
            TemplateBlock {
                position: [2, 0, 0],
                state: 2,
                nbt: None,
            },
            TemplateBlock {
                position: [3, 0, 0],
                state: 3,
                nbt: Some(marker_nbt),
            },
        ];
        let piece = PreparedPiece {
            temperature: native_resources::ocean_ruin::Temperature::Warm,
            selection: Piece {
                template: "minecraft:test".into(),
                position: [1, 15, 1],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            template: Arc::new(StructureTemplate {
                document: NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![]),
                },
                data_version: Some(5023),
                size: [4, 1, 2],
                palettes: vec![palette],
                blocks,
                entities: vec![],
            }),
            bounds: BoundingBox::new([1, 15, 1], [4, 15, 2]).unwrap(),
        };
        let water = BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
        let bubbles = BTreeSet::new();
        let clip = BoundingBox::new([0, 0, 0], [15, 15, 15]).unwrap();
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut piece = piece;
        let mut random = DecorationRandom::new(42);
        let mut expected = random.clone();
        let expected_loot_seed = expected.next_long();
        let mut no_spawn =
            |_: [i32; 3], _: &World| -> Result<Option<GeneratedEntityRecord>> { Ok(None) };
        assert!(region.place_ocean_ruin_piece(
            &mut piece,
            &ice,
            &water,
            &bubbles,
            &registry,
            63,
            clip,
            &mut random,
            &mut no_spawn
        )?);
        assert_eq!(piece.selection.position, [1, 8, 1]);
        assert_eq!(random.next_long(), expected.next_long());
        assert_eq!(region.read([1, 8, 1])?.name, "minecraft:stone_bricks");
        assert_eq!(region.read([3, 8, 1])?.name, "minecraft:suspicious_sand");
        assert_eq!(region.read([4, 8, 1])?.name, "minecraft:chest");
        let Some(Some(super::super::super::GeneratedMonsterRoomEntity::Chest(chest))) =
            region.monster_entities.get(&[4, 8, 1])
        else {
            bail!("missing chest")
        };
        assert_eq!(chest.loot_seed, expected_loot_seed);
        assert!(
            region
                .world
                .saved_block_ticks
                .get(&ChunkPos { x: 0, z: 0 })
                .is_some_and(|ticks| ticks
                    .iter()
                    .any(|t| t.position == [3, 8, 1] && t.block == "minecraft:suspicious_sand"))
        );
        let actual = java_ruin_region_output(&game, seagrass)?;
        let mut expected_lines = Vec::new();
        for p in [[1, 8, 1], [2, 8, 1], [2, 8, 2], [3, 8, 1]] {
            let state = region.read(p)?;
            let props = state
                .properties
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(", ");
            expected_lines.push(format!(
                "B\t{}\t{}\t{}\t{}\t{{{props}}}",
                p[0], p[1], p[2], state.name
            ));
        }
        if let Some(ticks) = region.world.saved_block_ticks.get(&ChunkPos { x: 0, z: 0 }) {
            for tick in ticks {
                expected_lines.push(format!(
                    "T\t{}\t{}\t{}\t{}",
                    tick.block, tick.position[0], tick.position[1], tick.position[2]
                ));
            }
        }
        if let Some(ticks) = region.world.saved_fluid_ticks.get(&ChunkPos { x: 0, z: 0 }) {
            for tick in ticks {
                expected_lines.push(format!(
                    "F\t{}\t{}\t{}\t{}",
                    tick.fluid, tick.position[0], tick.position[1], tick.position[2]
                ));
            }
        }
        assert_eq!(actual, expected_lines);
        region.finish()?;
        let Tag::List { values, .. } =
            terrain.generated_block_entity_data(ChunkPos { x: 0, z: 0 }, &registry)?
        else {
            bail!("missing block entities")
        };
        assert_eq!(values.len(), 2);
        let before = terrain.snapshot();
        let writable = before.chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut invalid_piece = piece.clone();
        // The third block is a stair, so archaeology NBT cannot be applied.
        // Earlier placements may succeed before this deliberately late error.
        Arc::make_mut(&mut invalid_piece.template).blocks[2].nbt = Some(Tag::Compound(vec![]));
        let before_piece = invalid_piece.selection.clone();
        let mut before_random = random.clone();
        assert!(
            region
                .place_ocean_ruin_piece(
                    &mut invalid_piece,
                    &ice,
                    &water,
                    &bubbles,
                    &registry,
                    63,
                    clip,
                    &mut random,
                    &mut no_spawn
                )
                .is_err()
        );
        assert_eq!(invalid_piece.selection, before_piece);
        assert_eq!(random.next_long(), before_random.next_long());
        assert!(region.finish().is_err());
        assert_eq!(terrain.snapshot().block(3, 8, 1), before.block(3, 8, 1));
        assert_eq!(terrain.snapshot().block(1, 9, 1), before.block(1, 9, 1));

        let before_entities = Arc::clone(&terrain.generated_entities);
        let writable = before.chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut entity_piece = piece.clone();
        Arc::make_mut(&mut entity_piece.template)
            .entities
            .push(Tag::Compound(vec![]));
        let before_piece = entity_piece.selection.clone();
        let mut before_random = random.clone();
        let error = region
            .place_ocean_ruin_piece(
                &mut entity_piece,
                &ice,
                &water,
                &bubbles,
                &registry,
                63,
                clip,
                &mut random,
                &mut no_spawn,
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("ocean ruin template entities are unsupported"));
        assert_eq!(entity_piece.selection, before_piece);
        assert_eq!(random.next_long(), before_random.next_long());
        assert!(region.finish().is_err());
        assert_eq!(terrain.snapshot().block(3, 8, 1), before.block(3, 8, 1));
        assert_eq!(terrain.generated_entities, before_entities);
        assert_eq!(
            terrain.snapshot().saved_block_ticks,
            before.saved_block_ticks
        );
        assert_eq!(
            terrain.snapshot().saved_fluid_ticks,
            before.saved_fluid_ticks
        );

        let (mut wet_terrain, wet_tags, _, _) = super::super::tests::fixture();
        let world = Arc::make_mut(&mut wet_terrain.world);
        let water_id = world.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "0".into())]),
        });
        for position in [[2, 8, 1], [2, 8, 2]] {
            world.set_block_id(position[0], position[1], position[2], water_id)?;
        }
        let writable = wet_terrain.snapshot().chunks.keys().copied().collect();
        let mut wet_region = wet_terrain.decoration_region(&wet_tags, &motion, writable)?;
        assert!(wet_region.place_ocean_ruin_piece(
            &mut piece,
            &ice,
            &water,
            &bubbles,
            &registry,
            63,
            clip,
            &mut random,
            &mut no_spawn
        )?);
        for position in [[2, 8, 1], [2, 8, 2]] {
            assert_eq!(
                wet_region
                    .read(position)?
                    .properties
                    .get("waterlogged")
                    .map(String::as_str),
                Some("true")
            );
            assert!(
                wet_region
                    .world
                    .saved_fluid_ticks
                    .get(&ChunkPos { x: 0, z: 0 })
                    .is_some_and(|ticks| ticks
                        .iter()
                        .any(|tick| tick.position == position && tick.fluid == "minecraft:water"))
            );
        }
        wet_region.finish()?;
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn mixed_temperature_start_places_each_piece_with_its_own_processor() -> Result<()> {
        use super::super::super::ocean_ruin::{PreparedPiece, PreparedStart};
        use native_core::beardifier::TerrainAdjustment;
        use native_core::random::LegacyRandom;
        use native_persistence::structure_template::TemplateBlock;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let ice = OreBlockTags::load(
            &mut IceTag(false),
            &ids,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let motion = HeightmapTags::load(&mut resources, &ids)?;
        let template = Arc::new(StructureTemplate {
            document: NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![]),
            },
            data_version: Some(5023),
            size: [2, 1, 1],
            palettes: vec![
                ["sand", "gravel"]
                    .into_iter()
                    .map(|id| {
                        Tag::Compound(vec![(
                            "id".into(),
                            Tag::String(format!("minecraft:{id}").as_str().into()),
                        )])
                    })
                    .collect(),
            ],
            blocks: vec![
                TemplateBlock {
                    position: [0, 0, 0],
                    state: 0,
                    nbt: None,
                },
                TemplateBlock {
                    position: [1, 0, 0],
                    state: 1,
                    nbt: None,
                },
            ],
            entities: vec![],
        });
        let piece = |x, temperature| PreparedPiece {
            selection: Piece {
                template: "minecraft:test".into(),
                position: [x, 15, 1],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            temperature,
            template: Arc::clone(&template),
            bounds: BoundingBox::new([x, 15, 1], [x + 1, 15, 1]).unwrap(),
        };
        let mut start = PreparedStart {
            chunk: [0, 0],
            generation_point: [8, 8, 8],
            terrain_adjustment: TerrainAdjustment::None,
            pieces: vec![piece(1, Temperature::Warm), piece(5, Temperature::Cold)],
        };
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let water = BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
        let mut decoration = DecorationRandom::new(42);
        let mut random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut construct = || anyhow::bail!("unexpected drowned marker");
        let mut context = DrownedContext::default();
        assert_eq!(
            region.place_ocean_ruin_start_with_initialized_drowned(
                &mut start,
                &ice,
                &water,
                &BTreeSet::new(),
                &registry,
                63,
                BoundingBox::new([0, 0, 0], [15, 15, 15]).unwrap(),
                &mut decoration,
                &mut random,
                &mut construct,
                &mut context,
            )?,
            2
        );
        for (position, block) in [
            ([1, 8, 1], "minecraft:suspicious_sand"),
            ([2, 8, 1], "minecraft:gravel"),
            ([5, 8, 1], "minecraft:sand"),
            ([6, 8, 1], "minecraft:suspicious_gravel"),
        ] {
            assert_eq!(region.read(position)?.name, block);
        }
        region.finish()?;
        let Tag::List { values, .. } =
            terrain.generated_block_entity_data(ChunkPos { x: 0, z: 0 }, &registry)?
        else {
            anyhow::bail!("missing archaeology block entities")
        };
        assert!(values.iter().any(|tag| tag.get("x") == Some(&Tag::Int(1)) && matches!(tag.get("LootTable"), Some(Tag::String(id)) if id.matches("minecraft:archaeology/ocean_ruin_warm"))));
        assert!(values.iter().any(|tag| tag.get("x") == Some(&Tag::Int(6)) && matches!(tag.get("LootTable"), Some(Tag::String(id)) if id.matches("minecraft:archaeology/ocean_ruin_cold"))));
        Ok(())
    }

    fn java_ruin_region_output(game: &std::path::Path, seagrass: bool) -> Result<Vec<String>> {
        use std::{path::PathBuf, process::Command};
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir()?;
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        ensure!(manifest["id"] == "26.3", "wrong version");
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for lib in manifest["libraries"]
            .as_array()
            .context("missing libraries")?
        {
            if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths)?;
        let source = temp.path().join("OceanRuinRegionOracle.java");
        std::fs::write(
            &source,
            include_str!("../../../tests/java/OceanRuinRegionOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(cp)
            .arg("OceanRuinRegionOracle")
            .arg(if seagrass { "seagrass" } else { "dry" })
            .output()?;
        ensure!(
            output.status.success(),
            "Java placement failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .filter(|line| {
                line.starts_with("B\t") || line.starts_with("T\t") || line.starts_with("F\t")
            })
            .map(str::to_owned)
            .collect())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn region_places_selected_vanilla_ruin_templates() -> Result<()> {
        use super::super::super::{GeneratedEntityRecord, ocean_ruin::prepare_pieces};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut data = native_resources::packs::ResourceStack::open(&game)?;
        let registry = data.vanilla_generated_block_registry()?;
        let ids = data.vanilla_block_ids()?;
        let ice = OreBlockTags::load(
            &mut data,
            &ids,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let motion = HeightmapTags::load(&mut data, &ids)?;
        let water = native_resources::fluid_tags::load_water(&mut data)?;
        let bubbles = native_resources::fluid_tags::load_bubble_column_occupiable(&mut data)?;
        let clip = BoundingBox::new([-16, 0, -16], [31, 15, 31]).unwrap();
        let mut total = 0;
        for temperature in [Temperature::Warm, Temperature::Cold] {
            let definition = serde_json::json!({"type":"minecraft:ocean_ruin", "biome_temp": if temperature == Temperature::Warm {"warm"} else {"cold"}, "large_probability":0.0, "cluster_probability":0.0});
            for seed in 0..4 {
                let mut piece = prepare_pieces(&mut data, &definition, seed, [0, 0])?.remove(0);
                piece.selection.position = [4, 90, 4];
                let (mut terrain, tags, _, _) = super::super::tests::fixture();
                let writable = terrain.snapshot().chunks.keys().copied().collect();
                let mut region = terrain.decoration_region(&tags, &motion, writable)?;
                let mut random = DecorationRandom::new(seed);
                let mut no_spawn =
                    |_: [i32; 3], _: &World| -> Result<Option<GeneratedEntityRecord>> { Ok(None) };
                region.place_ocean_ruin_piece(
                    &mut piece,
                    &ice,
                    &water,
                    &bubbles,
                    &registry,
                    63,
                    clip,
                    &mut random,
                    &mut no_spawn,
                )?;
                total += region
                    .world
                    .chunks
                    .values()
                    .filter(|chunk| {
                        !Arc::ptr_eq(
                            chunk,
                            region.target.world.chunks.get(&chunk.position).unwrap(),
                        )
                    })
                    .count();
                region.finish()?;
            }
        }
        assert!(total > 0, "expected vanilla template blocks to be placed");
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn ruin_kelp_conversion_shares_region_random_with_drowned_and_rolls_back() -> Result<()> {
        use super::super::super::{
            FreshCreatureRandom, GeneratedEntityRecord, ocean_ruin::PreparedPiece,
        };
        use native_core::random::{LegacyRandom, XoroshiroRandom};
        use native_persistence::structure_template::TemplateBlock;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let ice = OreBlockTags::load(
            &mut IceTag(false),
            &ids,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let tags = OreBlockTags::load(
            &mut resources,
            &ids,
            &BTreeSet::from([super::super::kelp_forbidden_tag().clone()]),
        )?;
        let motion = HeightmapTags::load(&mut resources, &ids)?;
        let water = BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
        let bubbles = BTreeSet::new();
        let clip = BoundingBox::new([0, 0, 0], [15, 15, 15]).unwrap();
        let marker = Tag::Compound(vec![
            ("mode".into(), Tag::String("DATA".into())),
            ("metadata".into(), Tag::String("drowned".into())),
        ]);
        let make_piece = || PreparedPiece {
            temperature: native_resources::ocean_ruin::Temperature::Warm,
            selection: Piece {
                template: "minecraft:test".into(),
                position: [1, 15, 1],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            template: Arc::new(StructureTemplate {
                document: NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![]),
                },
                data_version: Some(5023),
                size: [2, 2, 1],
                palettes: vec![vec![
                    Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:stone_bricks".into()),
                    )]),
                    Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:structure_block".into()),
                    )]),
                ]],
                blocks: vec![
                    TemplateBlock {
                        position: [0, 1, 0],
                        state: 0,
                        nbt: None,
                    },
                    TemplateBlock {
                        position: [1, 0, 0],
                        state: 1,
                        nbt: Some(marker.clone()),
                    },
                ],
                entities: vec![],
            }),
            bounds: BoundingBox::new([1, 15, 1], [2, 16, 1]).unwrap(),
        };
        let make_constructor = || {
            let drowned = ResourceId::parse("minecraft:drowned").unwrap();
            move || Ok(Some(FreshCreatureRandom::from_seed(&drowned, 1001)?))
        };
        for algorithm in 0..2 {
            for fail in [false, true] {
                let (mut terrain, _, _, _) = super::super::tests::fixture();
                let writable = terrain.snapshot().chunks.keys().copied().collect();
                let mut setup = terrain.decoration_region(&tags, &motion, writable)?;
                setup.set_proto_block(
                    [1, 8, 1],
                    &BlockState {
                        name: "minecraft:kelp_plant".into(),
                        properties: BTreeMap::new(),
                    },
                )?;
                setup.finish()?;
                let before = terrain.snapshot();
                let writable = before.chunks.keys().copied().collect();
                let mut region = terrain.decoration_region(&tags, &motion, writable)?;
                let mut piece = make_piece();
                let original_piece = piece.selection.clone();
                let mut decoration = DecorationRandom::new(42);
                let mut original_decoration = decoration.clone();
                let mut random = if algorithm == 0 {
                    RegionRandom::Legacy(LegacyRandom::new(12345))
                } else {
                    RegionRandom::Xoroshiro(XoroshiroRandom::new(12345))
                };
                let mut expected = random.clone();
                let age = expected.next_int_bound(25).unwrap();
                let mut constructor = make_constructor();
                let mut expected_constructor = make_constructor();
                let mut context = DrownedContext {
                    fail_on_special: fail.then_some(1),
                    ..Default::default()
                };
                let original_context = context.clone();
                let mut expected_context = DrownedContext::default();
                let expected_entity = draft_initialized_drowned(
                    [2, 8, 1],
                    &region.world,
                    &mut expected,
                    &mut expected_constructor,
                    &mut expected_context,
                )?;
                let outcome = region.place_ocean_ruin_piece_with_initialized_drowned(
                    &mut piece,
                    &ice,
                    &water,
                    &bubbles,
                    &registry,
                    63,
                    clip,
                    &mut decoration,
                    &mut random,
                    &mut constructor,
                    &mut context,
                );
                if fail {
                    assert!(outcome.is_err());
                    assert_eq!(piece.selection, original_piece);
                    assert_eq!(context, original_context);
                    assert_eq!(decoration.next_long(), original_decoration.next_long());
                    let mut untouched = if algorithm == 0 {
                        RegionRandom::Legacy(LegacyRandom::new(12345))
                    } else {
                        RegionRandom::Xoroshiro(XoroshiroRandom::new(12345))
                    };
                    assert_eq!(random.next_long(), untouched.next_long());
                    assert!(region.finish().is_err());
                    assert_eq!(terrain.snapshot().block(1, 8, 1), before.block(1, 8, 1));
                } else {
                    assert!(outcome?);
                    let actual = region.read([1, 8, 1])?;
                    assert_eq!(actual.name, "minecraft:kelp");
                    assert_eq!(actual.properties.get("age"), Some(&age.to_string()));
                    assert_eq!(random.next_long(), expected.next_long());
                    let Some(GeneratedEntityRecord::Saved(expected_entity)) = expected_entity
                    else {
                        bail!("missing drowned")
                    };
                    assert_eq!(
                        region.generated_entities[&ChunkPos { x: 0, z: 0 }].as_ref(),
                        &vec![expected_entity]
                    );
                    region.finish()?;
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn whole_piece_initializes_multiple_drowned_and_rolls_back_late_failure() -> Result<()> {
        use super::super::super::{
            FreshCreatureRandom, GeneratedEntityRecord, ocean_ruin::PreparedPiece,
        };
        use native_core::random::LegacyRandom;
        use native_persistence::structure_template::TemplateBlock;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let ids = resources.vanilla_block_ids()?;
        let ice = OreBlockTags::load(
            &mut IceTag(false),
            &ids,
            &BTreeSet::from([ResourceId::parse("minecraft:ice")?]),
        )?;
        let motion = HeightmapTags::load(&mut resources, &ids)?;
        let water = BTreeSet::from(["minecraft:water".into(), "minecraft:flowing_water".into()]);
        let bubbles = BTreeSet::new();
        let marker = |metadata: &str| {
            Some(Tag::Compound(vec![
                ("mode".into(), Tag::String("DATA".into())),
                ("metadata".into(), Tag::String(metadata.into())),
            ]))
        };
        let make_piece = || PreparedPiece {
            temperature: native_resources::ocean_ruin::Temperature::Warm,
            selection: Piece {
                template: "minecraft:test".into(),
                position: [1, 15, 1],
                rotation: Rotation::None,
                integrity: 1.0,
                large: false,
            },
            template: Arc::new(StructureTemplate {
                document: NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![]),
                },
                data_version: Some(5023),
                size: [4, 1, 1],
                palettes: vec![vec![
                    Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:stone_bricks".into()),
                    )]),
                    Tag::Compound(vec![(
                        "id".into(),
                        Tag::String("minecraft:structure_block".into()),
                    )]),
                ]],
                blocks: vec![
                    TemplateBlock {
                        position: [0, 0, 0],
                        state: 0,
                        nbt: None,
                    },
                    TemplateBlock {
                        position: [1, 0, 0],
                        state: 1,
                        nbt: marker("chest"),
                    },
                    TemplateBlock {
                        position: [2, 0, 0],
                        state: 1,
                        nbt: marker("drowned"),
                    },
                    TemplateBlock {
                        position: [3, 0, 0],
                        state: 1,
                        nbt: marker("drowned"),
                    },
                ],
                entities: vec![],
            }),
            bounds: BoundingBox::new([1, 15, 1], [4, 15, 1]).unwrap(),
        };
        let drowned = ResourceId::parse("minecraft:drowned")?;
        let make_constructor = || {
            let id = drowned.clone();
            let mut count = 0_i64;
            move || {
                count += 1;
                Ok(Some(FreshCreatureRandom::from_seed(&id, 1000 + count)?))
            }
        };
        let clip = BoundingBox::new([0, 0, 0], [15, 15, 15]).unwrap();
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut piece = make_piece();
        let mut decoration = DecorationRandom::new(42);
        let mut expected_decoration = decoration.clone();
        let expected_loot_seed = expected_decoration.next_long();
        let mut region_random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut expected_random = region_random.clone();
        let mut construct = make_constructor();
        let mut expected_constructor = make_constructor();
        let mut context = DrownedContext::default();
        let mut expected_context = context.clone();
        let mut expected_entities = Vec::new();
        for position in [[3, 8, 1], [4, 8, 1]] {
            let Some(GeneratedEntityRecord::Saved(tag)) = draft_initialized_drowned(
                position,
                &region.world,
                &mut expected_random,
                &mut expected_constructor,
                &mut expected_context,
            )?
            else {
                bail!("missing expected drowned")
            };
            expected_entities.push(tag);
        }
        assert!(region.place_ocean_ruin_piece_with_initialized_drowned(
            &mut piece,
            &ice,
            &water,
            &bubbles,
            &registry,
            63,
            clip,
            &mut decoration,
            &mut region_random,
            &mut construct,
            &mut context
        )?);
        assert_eq!(piece.selection.position, [1, 8, 1]);
        expected_context.aligned_pieces = vec![piece.bounds; 2];
        assert_eq!(context, expected_context);
        assert_eq!(region_random.next_long(), expected_random.next_long());
        assert_eq!(decoration.next_long(), expected_decoration.next_long());
        assert_eq!(
            region
                .generated_entities
                .get(&ChunkPos { x: 0, z: 0 })
                .unwrap()
                .as_ref(),
            &expected_entities
        );
        for position in [[3, 8, 1], [4, 8, 1]] {
            assert_eq!(region.read(position)?.name, "minecraft:water");
        }
        let Some(Some(super::super::super::GeneratedMonsterRoomEntity::Chest(chest))) =
            region.monster_entities.get(&[2, 8, 1])
        else {
            bail!("missing chest")
        };
        assert_eq!(chest.loot_seed, expected_loot_seed);
        region.finish()?;
        assert_eq!(
            terrain.recorded_generated_entities(ChunkPos { x: 0, z: 0 })?,
            expected_entities
        );

        let (mut failed_terrain, tags, _, _) = super::super::tests::fixture();
        let before = failed_terrain.snapshot();
        let writable = before.chunks.keys().copied().collect();
        let mut region = failed_terrain.decoration_region(&tags, &motion, writable)?;
        let mut failed_piece = make_piece();
        let original_piece = failed_piece.selection.clone();
        let mut decoration = DecorationRandom::new(42);
        let mut original_decoration = decoration.clone();
        let mut region_random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut original_random = region_random.clone();
        let mut construct = make_constructor();
        let mut original_constructor = construct.clone();
        let mut context = DrownedContext {
            fail_on_special: Some(2),
            ..Default::default()
        };
        let original_context = context.clone();
        assert!(
            region
                .place_ocean_ruin_piece_with_initialized_drowned(
                    &mut failed_piece,
                    &ice,
                    &water,
                    &bubbles,
                    &registry,
                    63,
                    clip,
                    &mut decoration,
                    &mut region_random,
                    &mut construct,
                    &mut context
                )
                .is_err()
        );
        assert_eq!(context, original_context);
        assert_eq!(failed_piece.selection, original_piece);
        assert_eq!(decoration.next_long(), original_decoration.next_long());
        assert_eq!(region_random.next_long(), original_random.next_long());
        assert_eq!(
            construct()?.unwrap().construction,
            original_constructor()?.unwrap().construction
        );
        assert!(region.finish().is_err());
        assert_eq!(
            failed_terrain.snapshot().block(2, 8, 1),
            before.block(2, 8, 1)
        );
        assert!(
            failed_terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })?
                .is_empty()
        );

        let biome_tags = native_resources::drowned_spawn::DrownedBiomeTags::load(&mut resources)?;
        let mut biomes = super::super::super::BiomeNeighborhood::new(0, 0, 16)?;
        let ocean = ResourceId::parse("minecraft:ocean")?;
        for z in -1..=1 {
            for x in -1..=1 {
                biomes.insert(Arc::new(super::super::super::QuartBiomeChunk::from_values(
                    [x, z],
                    0,
                    0,
                    16,
                    vec![ocean.clone(); 64],
                )?))?;
            }
        }
        let (mut actual_terrain, tags, _, _) = super::super::tests::fixture();
        let writable = actual_terrain.snapshot().chunks.keys().copied().collect();
        let mut actual_region = actual_terrain.decoration_region(&tags, &motion, writable)?;
        let mut context = super::super::super::ocean_ruin::DrownedGenerationContext {
            biomes: &biomes,
            biome_tags: &biome_tags,
            difficulty_at: |_: [i32; 3], _: &World, _: &super::super::super::BiomeNeighborhood| {
                Ok(
                    super::super::super::ocean_ruin::GenerationDifficultyInputs {
                        difficulty: native_persistence::world::Difficulty::Normal,
                        overworld_clock_time: 0,
                        moon_brightness: 1.0,
                    },
                )
            },
            halloween_at: || Ok(false),
            effects: DrownedContext::default(),
        };
        let mut piece = make_piece();
        let mut decoration = DecorationRandom::new(42);
        let mut random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut construct = make_constructor();
        assert!(
            actual_region.place_ocean_ruin_piece_with_initialized_drowned(
                &mut piece,
                &ice,
                &water,
                &bubbles,
                &registry,
                63,
                clip,
                &mut decoration,
                &mut random,
                &mut construct,
                &mut context
            )?
        );
        actual_region.finish()?;
        assert_eq!(
            actual_terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })?
                .len(),
            2
        );

        // A start can contain several pieces, and each chunk processes only
        // the pieces whose current bounds intersect its clipping box.
        let make_start = || {
            let pieces = [1, 7, 20]
                .into_iter()
                .map(|x| {
                    let mut piece = make_piece();
                    piece.selection.position[0] = x;
                    piece.bounds = BoundingBox::new([x, 15, 1], [x + 3, 15, 1]).unwrap();
                    piece
                })
                .collect();
            super::super::super::ocean_ruin::PreparedStart {
                chunk: [0, 0],
                generation_point: [8, 8, 8],
                terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
                pieces,
            }
        };
        let (mut start_terrain, tags, _, _) = super::super::tests::fixture();
        let writable = start_terrain.snapshot().chunks.keys().copied().collect();
        let mut region = start_terrain.decoration_region(&tags, &motion, writable)?;
        let mut start = make_start();
        let mut decoration = DecorationRandom::new(42);
        let mut expected_decoration = decoration.clone();
        expected_decoration.next_long();
        expected_decoration.next_long();
        let mut random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut construct = make_constructor();
        let mut context = DrownedContext::default();
        assert_eq!(
            region.place_ocean_ruin_start_with_initialized_drowned(
                &mut start,
                &ice,
                &water,
                &bubbles,
                &registry,
                63,
                clip,
                &mut decoration,
                &mut random,
                &mut construct,
                &mut context,
            )?,
            2
        );
        assert_eq!(context.special_calls, 4);
        assert_eq!(
            context.aligned_pieces,
            vec![
                start.pieces[0].bounds,
                start.pieces[0].bounds,
                start.pieces[1].bounds,
                start.pieces[1].bounds
            ]
        );
        assert_eq!(
            start
                .pieces
                .iter()
                .map(|piece| piece.selection.position[1])
                .collect::<Vec<_>>(),
            vec![8, 8, 15]
        );
        assert_eq!(decoration.next_long(), expected_decoration.next_long());
        assert_eq!(region.generated_entities[&ChunkPos { x: 0, z: 0 }].len(), 4);
        region.finish()?;
        assert_eq!(
            start_terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })?
                .len(),
            4
        );

        let (mut failed_terrain, tags, _, _) = super::super::tests::fixture();
        let before = failed_terrain.snapshot();
        let writable = before.chunks.keys().copied().collect();
        let mut region = failed_terrain.decoration_region(&tags, &motion, writable)?;
        let mut start = make_start();
        let initial = start
            .pieces
            .iter()
            .map(|piece| piece.selection.clone())
            .collect::<Vec<_>>();
        let mut decoration = DecorationRandom::new(42);
        let mut original_decoration = decoration.clone();
        let mut random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut original_random = random.clone();
        let mut construct = make_constructor();
        let mut original_constructor = construct.clone();
        let mut context = DrownedContext {
            fail_on_special: Some(4),
            ..Default::default()
        };
        let original_context = context.clone();
        assert!(
            region
                .place_ocean_ruin_start_with_initialized_drowned(
                    &mut start,
                    &ice,
                    &water,
                    &bubbles,
                    &registry,
                    63,
                    clip,
                    &mut decoration,
                    &mut random,
                    &mut construct,
                    &mut context,
                )
                .is_err()
        );
        assert_eq!(
            start
                .pieces
                .iter()
                .map(|piece| piece.selection.clone())
                .collect::<Vec<_>>(),
            initial
        );
        assert_eq!(context, original_context);
        assert_eq!(decoration.next_long(), original_decoration.next_long());
        assert_eq!(random.next_long(), original_random.next_long());
        assert_eq!(
            construct()?.unwrap().construction,
            original_constructor()?.unwrap().construction
        );
        assert!(region.finish().is_err());
        assert_eq!(
            failed_terrain.snapshot().block(1, 8, 1),
            before.block(1, 8, 1)
        );
        assert!(
            failed_terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })?
                .is_empty()
        );

        // Run the same real ruin adapter inside the mixed feature pass.
        struct ActiveData<'a> {
            synthetic: super::super::tests::ScheduledData,
            vanilla: &'a mut native_resources::packs::ResourceStack,
        }
        impl ResourceProvider for ActiveData<'_> {
            fn read_asset(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                self.vanilla.read_asset(path)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                if path.starts_with("data/minecraft/tags/") {
                    return self.vanilla.read_data(path);
                }
                match self.synthetic.read_data(path)? {
                    Some(bytes) => Ok(Some(bytes)),
                    None => self.vanilla.read_data(path),
                }
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                self.vanilla.list_data(folder)
            }
        }
        let (synthetic, feature_schedule, neighborhood) =
            super::super::tests::scheduled_fixture(None);
        let plan = super::super::tests::fixture_plan(&feature_schedule, &neighborhood);
        let mut data = ActiveData {
            synthetic,
            vanilla: &mut resources,
        };
        let prepared = super::super::PreparedDecoration::load(
            &mut data,
            &plan,
            &ids,
            &mut super::super::tests::resolve_test,
        )?;
        let entry = native_resources::structure_decoration::StructureDecorationEntry {
            id: ResourceId::parse("minecraft:ocean_ruin_warm")?,
            step: 0,
            index: 0,
        };
        let start = make_start();
        let structures = [
            super::super::super::structure_batch::PlannedMixedStructureDecoration {
                entry: &entry,
                starts: vec![
                    super::super::super::structure_batch::PlannedStructureStart::OceanRuin(&start),
                ],
            },
        ];
        let (mut terrain, _, _, _) = super::super::tests::fixture();
        let mut adapter = OceanRuinPlacementContext {
            ice_tags: &ice,
            water_fluids: &water,
            bubble_fluids: &bubbles,
            registry: &registry,
            sea_level: 63,
            region_random: RegionRandom::Legacy(LegacyRandom::new(12345)),
            construct: make_constructor(),
            context: DrownedContext::default(),
        };
        let (_, updated) =
            prepared.execute_with_mixed_structure_plan(&mut terrain, &structures, &mut adapter)?;
        assert_eq!(adapter.context.special_calls, 4);
        assert!(
            matches!(&updated[0][0], super::super::super::PreparedStructureStart::OceanRuin(start)
            if start.pieces.iter().map(|piece| piece.selection.position[1]).collect::<Vec<_>>() == vec![8, 8, 15])
        );
        assert_eq!(
            terrain
                .recorded_generated_entities(ChunkPos { x: 0, z: 0 })?
                .len(),
            4
        );
        let center = ChunkPos { x: 0, z: 0 };
        let east = ChunkPos { x: 2, z: 0 };
        for staged in [false, true] {
            let (mut terrain, _, _, _) = super::super::tests::fixture();
            let world = Arc::make_mut(&mut terrain.world);
            let template = world.chunks[&center].as_ref().clone();
            for z in -2..=2 {
                for x in -2..=4 {
                    let pos = ChunkPos { x, z };
                    world.chunks.entry(pos).or_insert_with(|| {
                        let mut chunk = template.clone();
                        chunk.position = pos;
                        Arc::new(chunk)
                    });
                }
            }
            terrain.completed_decoration.insert(east);
            let mut tracker =
                super::super::super::FreshGenerationLightTracker::new(&terrain, true)?;
            tracker.initialize_chunk(&terrain, east, &registry)?;
            let mut adapter = OceanRuinPlacementContext {
                ice_tags: &ice,
                water_fluids: &water,
                bubble_fluids: &bubbles,
                registry: &registry,
                sea_level: 63,
                region_random: RegionRandom::Legacy(LegacyRandom::new(12345)),
                construct: make_constructor(),
                context: DrownedContext::default(),
            };
            let (_, updated) = if staged {
                let mut engine = super::super::super::StagedGenerationLightEngine::new(tracker);
                engine.activate(&terrain, east, [center], &registry)?;
                let result = prepared.execute_mixed_with_staged_light(
                    &mut terrain,
                    &structures,
                    &mut adapter,
                    &mut engine,
                    &registry,
                )?;
                engine.snapshot(&terrain, [center, east], &registry)?;
                result
            } else {
                let result = prepared.execute_mixed_with_tracked_light(
                    &mut terrain,
                    &structures,
                    &mut adapter,
                    &mut tracker,
                    &registry,
                )?;
                tracker.snapshot(&terrain, [center, east], &registry)?;
                result
            };
            assert_eq!(adapter.context.special_calls, 4);
            assert!(
                matches!(&updated[0][0], super::super::super::PreparedStructureStart::OceanRuin(start)
                if start.pieces.iter().map(|piece| piece.selection.position[1]).collect::<Vec<_>>() == vec![8, 8, 15])
            );
            assert_eq!(terrain.recorded_generated_entities(center)?.len(), 4);
        }

        // Huts and ruins in the same FEATURES pass use one region RNG, while
        // each structure entry retains its own decoration RNG.
        use native_resources::{
            cat_variants::CatSpawnVariants,
            structure_piece::swamp_hut::{HutMob, SwampHutState},
            structure_start::{HorizontalDirection, SimpleStructureKind, SimpleStructureStart},
        };
        struct Cats;
        impl ResourceProvider for Cats {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok((path == "data/minecraft/cat_variant/black.json").then(||
                    br#"{"spawn_conditions":[{"condition":{"type":"minecraft:structure","structures":"minecraft:ocean_ruin_warm"},"priority":0}]}"#.to_vec()))
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                Ok(vec![ResourceId::parse(match folder {
                    "cat_variant" => "minecraft:black",
                    "cat_sound_variant" => "minecraft:classic",
                    "worldgen/structure" => "minecraft:ocean_ruin_warm",
                    _ => bail!("unexpected registry"),
                })?])
            }
        }
        let variants = CatSpawnVariants::load_active(&mut Cats)?;
        let hut_entry = native_resources::structure_decoration::StructureDecorationEntry {
            id: ResourceId::parse("minecraft:swamp_hut")?,
            step: 0,
            index: 1,
        };
        let hut = SimpleStructureStart {
            kind: SimpleStructureKind::SwampHut,
            chunk: [0, 0],
            generation_point: [3, 8, 3],
            orientation: Some(HorizontalDirection::South),
            bounds: BoundingBox::new([3, 8, 3], [9, 14, 11]).unwrap(),
            terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
        };
        let key = (hut_entry.id.clone(), center);
        let state = SwampHutState {
            ground: native_resources::structure_piece::ScatteredGroundHeight::from_saved(8),
            ..Default::default()
        };
        let initial = BTreeMap::from([(
            key.clone(),
            super::super::super::SavedSwampHutPiece::capture(&hut, state)?,
        )]);
        let make_hut_constructor = || {
            |mob| {
                let (id, seed) = match mob {
                    HutMob::Witch => ("minecraft:witch", 1),
                    HutMob::Cat => ("minecraft:cat", 2),
                };
                FreshCreatureRandom::from_seed(&ResourceId::parse(id)?, seed)
            }
        };
        let condition =
            |_: &super::super::super::structure_batch::TerrainStartKey,
             _: [i32; 3],
             _: &World,
             _: &serde_json::Value,
             _: BoundingBox,
             revisions: &[super::super::super::structure_batch::StructurePieceRevision]|
             -> Result<bool> {
                let bounds: Vec<_> = revisions
                    .iter()
                    .filter(|(key, _)| key.0 == entry.id)
                    .map(|(_, bounds)| bounds.min[1])
                    .collect();
                ensure!(
                    bounds == [8, 8, 15] || bounds == [15, 15, 15],
                    "ocean piece revisions do not reflect current placement"
                );
                Ok(true)
            };
        let make_adapter = || super::super::MixedHutOceanPlacementContext {
            ocean: OceanRuinPlacementContext {
                ice_tags: &ice,
                water_fluids: &water,
                bubble_fluids: &bubbles,
                registry: &registry,
                sea_level: 63,
                region_random: RegionRandom::Legacy(LegacyRandom::new(12345)),
                construct: make_constructor(),
                context: DrownedContext::default(),
            },
            huts: initial.clone(),
            variants: &variants,
            construct_hut: make_hut_constructor(),
            condition,
        };
        let mixed = [
            super::super::super::structure_batch::PlannedMixedStructureDecoration {
                entry: &entry,
                starts: vec![
                    super::super::super::structure_batch::PlannedStructureStart::OceanRuin(&start),
                ],
            },
            super::super::super::structure_batch::PlannedMixedStructureDecoration {
                entry: &hut_entry,
                starts: vec![
                    super::super::super::structure_batch::PlannedStructureStart::Simple(&hut),
                ],
            },
        ];
        let (mut mixed_terrain, _, _, _) = super::super::tests::fixture();
        let mut combined = make_adapter();
        prepared.execute_with_mixed_structure_plan(&mut mixed_terrain, &mixed, &mut combined)?;
        assert!(combined.huts[&key].state.spawned_witch && combined.huts[&key].state.spawned_cat);
        assert_eq!(combined.ocean.context.special_calls, 4);
        assert_eq!(mixed_terrain.recorded_generated_entities(center)?.len(), 6);

        let (mut expected_terrain, tags, _, _) = super::super::tests::fixture();
        let writable = expected_terrain.snapshot().chunks.keys().copied().collect();
        let mut region = expected_terrain.decoration_region(&tags, &motion, writable)?;
        let mut expected_start = make_start();
        let mut expected_hut = hut.clone();
        let mut expected_saved = initial[&key].clone();
        let mut expected = make_adapter();
        let mut decoration = entry.random(plan.decoration_seed());
        region.place_ocean_ruin_start_with_initialized_drowned(
            &mut expected_start,
            &ice,
            &water,
            &bubbles,
            &registry,
            63,
            clip,
            &mut decoration,
            &mut expected.ocean.region_random,
            &mut expected.ocean.construct,
            &mut expected.ocean.context,
        )?;
        let mut revisions: Vec<_> = expected_start
            .pieces
            .iter()
            .map(|piece| ((entry.id.clone(), center), piece.bounds))
            .collect();
        revisions.push((key.clone(), expected_hut.bounds));
        region.resume_swamp_hut_with_initialized_mobs(
            &mut expected_hut,
            &key.0,
            &mut expected_saved,
            clip,
            &revisions,
            &mut expected.ocean.region_random,
            &variants,
            &mut expected.construct_hut,
            &mut expected.condition,
        )?;
        region.finish()?;
        assert_eq!(
            combined.ocean.region_random.next_long(),
            expected.ocean.region_random.next_long()
        );
        assert_eq!(combined.huts[&key], expected_saved);
        assert_eq!(
            mixed_terrain.recorded_generated_entities(center)?,
            expected_terrain.recorded_generated_entities(center)?
        );

        let earlier_hut = native_resources::structure_decoration::StructureDecorationEntry {
            index: 0,
            ..hut_entry.clone()
        };
        let later_ruin = native_resources::structure_decoration::StructureDecorationEntry {
            index: 1,
            ..entry.clone()
        };
        let mixed_failure = [
            super::super::super::structure_batch::PlannedMixedStructureDecoration {
                entry: &earlier_hut,
                starts: vec![
                    super::super::super::structure_batch::PlannedStructureStart::Simple(&hut),
                ],
            },
            super::super::super::structure_batch::PlannedMixedStructureDecoration {
                entry: &later_ruin,
                starts: vec![
                    super::super::super::structure_batch::PlannedStructureStart::OceanRuin(&start),
                ],
            },
        ];
        let (mut failed, _, _, _) = super::super::tests::fixture();
        let before = failed.snapshot();
        let mut combined = make_adapter();
        combined.ocean.context.fail_on_special = Some(2);
        let mut original_random = combined.ocean.region_random.clone();
        let error = match prepared.execute_with_mixed_structure_plan(
            &mut failed,
            &mixed_failure,
            &mut combined,
        ) {
            Ok(_) => bail!("expected an injected drowned initialization failure"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("injected difficulty failure"));
        assert!(Arc::ptr_eq(&before, &failed.snapshot()));
        assert_eq!(combined.huts, initial);
        assert_eq!(combined.ocean.context.special_calls, 0);
        assert_eq!(
            combined.ocean.region_random.next_long(),
            original_random.next_long()
        );
        assert!(failed.recorded_generated_entities(center)?.is_empty());

        // Exercise the same combined callbacks through the FEATURES scheduler
        // and the retained start/state commit boundary.
        use super::super::super::{
            schedule::{
                GenerationSchedule, GenerationStage, MixedFeatureCallbacks,
                StructureFeatureLighting,
            },
            structure_batch::{
                PlannedMixedStructureDecoration, PlannedStructureStart, PreparedStructureStages,
            },
        };
        let mut stages = PreparedStructureStages::default();
        stages.starts.insert(
            center,
            BTreeMap::from([(hut_entry.id.clone(), hut.clone())]),
        );
        stages
            .ocean_starts
            .insert(center, BTreeMap::from([(entry.id.clone(), start.clone())]));
        stages.huts = initial.clone();
        let references =
            super::super::super::structure_references::collect_ordered_structure_references(
                center,
                |source| {
                    if source == center {
                        Ok(vec![start.reference_bounds(entry.id.clone())?])
                    } else {
                        Ok(vec![])
                    }
                },
            )?;
        stages.references.insert(center, references);
        let conditions = variants.prepare_world_conditions(&mut Cats)?;
        let selector = serde_json::json!({"type":"minecraft:structure","structures":"minecraft:ocean_ruin_warm"});
        let selector_at =
            |pos, revisions: &[super::super::super::structure_batch::StructurePieceRevision]| {
                super::super::super::schedule::native_cat_condition(
                    &conditions,
                    &|_, _| Ok(0),
                    &stages,
                    &neighborhood,
                    &key,
                    pos,
                    &selector,
                    hut.bounds,
                    revisions,
                )
            };
        assert!(selector_at([8, 8, 1], &revisions)?);
        assert!(!selector_at([8, 15, 1], &revisions)?);
        assert!(selector_at([8, 15, 1], &[])?);
        let scheduled_plan = [
            PlannedMixedStructureDecoration {
                entry: &entry,
                starts: vec![PlannedStructureStart::OceanRuin(
                    &stages.ocean_starts[&center][&entry.id],
                )],
            },
            PlannedMixedStructureDecoration {
                entry: &hut_entry,
                starts: vec![PlannedStructureStart::Simple(
                    &stages.starts[&center][&hut_entry.id],
                )],
            },
        ];
        assert!(stages.mixed_commit_keys(&scheduled_plan, false).is_err());
        let keys = stages.mixed_commit_keys(&scheduled_plan, true)?;
        let mut states = initial.clone();
        let mut schedule = GenerationSchedule::new();
        schedule.request(center, GenerationStage::Features)?;
        loop {
            let (pos, stage) = schedule
                .next_ready()
                .context("missing generation prerequisite")?;
            if pos == center && stage == GenerationStage::Features {
                break;
            }
            schedule.complete(pos, stage)?;
        }
        let covered = (-1..=1).flat_map(|z| (-1..=1).map(move |x| ChunkPos { x, z }));
        let light =
            native_world::generation_light::VisibleLightSnapshot::fresh_after_section_updates(
                true,
                true,
                [],
                covered,
            )
            .context("initial light unavailable")?;
        let (mut scheduled_terrain, _, _, _) = super::super::tests::fixture();
        let mut combined = make_adapter();
        // The scheduler must replace the caller's previous RNG and hut map.
        combined.ocean.region_random = RegionRandom::Legacy(LegacyRandom::new(999));
        combined.huts.clear();
        let random = RegionRandom::Legacy(LegacyRandom::new(12345));
        let mut runner = MixedFeatureCallbacks {
            context: &mut combined,
        };
        let updated = schedule.run_features_with_ocean(
            &mut scheduled_terrain,
            &prepared,
            &scheduled_plan,
            None,
            &mut states,
            &random,
            StructureFeatureLighting::Visible(&light),
            &mut runner,
            &stages,
            &neighborhood,
        )?;
        assert_eq!(schedule.completed(center), Some(GenerationStage::Features));
        assert_eq!(states[&key], expected_saved);
        assert_eq!(
            scheduled_terrain.recorded_generated_entities(center)?,
            mixed_terrain.recorded_generated_entities(center)?
        );
        drop(scheduled_plan);
        stages.commit_mixed_starts(keys, updated, states);
        assert_eq!(stages.huts[&key], expected_saved);
        assert_eq!(
            stages.ocean_starts[&center][&entry.id].pieces[0].bounds.min[1],
            8
        );
        assert_eq!(
            stages.starts[&center][&hut_entry.id].bounds,
            expected_hut.bounds
        );

        let mut schedule = GenerationSchedule::new();
        schedule.request(center, GenerationStage::Features)?;
        loop {
            let (pos, stage) = schedule
                .next_ready()
                .context("missing generation prerequisite")?;
            if pos == center && stage == GenerationStage::Features {
                break;
            }
            schedule.complete(pos, stage)?;
        }
        let (mut failed, _, _, _) = super::super::tests::fixture();
        let before = failed.snapshot();
        let mut states = initial.clone();
        let mut combined = make_adapter();
        combined.ocean.context.fail_on_special = Some(2);
        let mut runner = MixedFeatureCallbacks {
            context: &mut combined,
        };
        let error = match schedule.run_features_with_ocean(
            &mut failed,
            &prepared,
            &mixed_failure,
            None,
            &mut states,
            &random,
            StructureFeatureLighting::Visible(&light),
            &mut runner,
            &stages,
            &neighborhood,
        ) {
            Ok(_) => bail!("expected scheduled drowned initialization failure"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("injected difficulty failure"));
        assert!(schedule.ready(center, GenerationStage::Features));
        assert!(Arc::ptr_eq(&before, &failed.snapshot()));
        assert_eq!(states, initial);
        assert_eq!(combined.huts, initial);
        assert_eq!(combined.ocean.context.special_calls, 0);

        // A referenced mineshaft shares the same FEATURES transaction with
        // huts and ruins; a later failure must discard every earlier change.
        use native_resources::mineshaft::{
            MineshaftGraphPiece, MineshaftGraphPieceKind, MineshaftVariant,
        };
        let mine_entry = native_resources::structure_decoration::StructureDecorationEntry {
            id: ResourceId::parse("minecraft:mineshaft")?,
            step: 0,
            index: 0,
        };
        let late_ruin = native_resources::structure_decoration::StructureDecorationEntry {
            index: 2,
            ..entry.clone()
        };
        let room = MineshaftGraphPiece {
            bounds: BoundingBox::new([2, 1, 2], [10, 6, 10]).unwrap(),
            direction: None,
            depth: 0,
            kind: MineshaftGraphPieceKind::Room { entrances: vec![] },
        };
        let mine = super::super::super::mineshaft::PreparedStart {
            chunk: [0, 0],
            generation_point: [8, 1, 0],
            terrain_adjustment: native_core::beardifier::TerrainAdjustment::None,
            variant: MineshaftVariant::Normal,
            pieces: vec![super::super::super::SavedMineshaftPiece::capture(
                &room,
                MineshaftVariant::Normal,
                false,
            )?],
        };
        let all_three = [
            PlannedMixedStructureDecoration {
                entry: &mine_entry,
                starts: vec![PlannedStructureStart::Mineshaft(&mine)],
            },
            PlannedMixedStructureDecoration {
                entry: &hut_entry,
                starts: vec![PlannedStructureStart::Simple(&hut)],
            },
            PlannedMixedStructureDecoration {
                entry: &late_ruin,
                starts: vec![PlannedStructureStart::OceanRuin(&start)],
            },
        ];
        let prepared_mine = super::super::PreparedDecoration::load_with_mineshaft(
            &mut data,
            &plan,
            &ids,
            &mut super::super::tests::resolve_test,
            true,
        )?;
        for fail in [false, true] {
            let mut schedule = GenerationSchedule::new();
            schedule.request(center, GenerationStage::Features)?;
            loop {
                let (pos, stage) = schedule
                    .next_ready()
                    .context("missing generation prerequisite")?;
                if pos == center && stage == GenerationStage::Features {
                    break;
                }
                schedule.complete(pos, stage)?;
            }
            let (mut terrain, _, _, _) = super::super::tests::fixture();
            let before = terrain.snapshot();
            let mut states = initial.clone();
            let mut combined = make_adapter();
            if fail {
                combined.ocean.context.fail_on_special = Some(2);
            }
            let mut uuid = |_: [f64; 3]| Ok(Some([1, 2, 3, 4]));
            let mut runner = super::super::super::schedule::MixedMineshaftFeatureCallbacks {
                context: &mut combined,
                uuid_factory: &mut uuid,
            };
            let result = schedule.run_features_with_ocean(
                &mut terrain,
                &prepared_mine,
                &all_three,
                None,
                &mut states,
                &random,
                StructureFeatureLighting::Visible(&light),
                &mut runner,
                &stages,
                &neighborhood,
            );
            if fail {
                assert!(result.is_err());
                assert!(schedule.ready(center, GenerationStage::Features));
                assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
                assert_eq!(states, initial);
                assert_eq!(combined.ocean.context.special_calls, 0);
            } else {
                let updated = result?;
                assert!(matches!(
                    &updated[0][0],
                    super::super::super::PreparedStructureStart::Mineshaft(_)
                ));
                assert!(states[&key].state.spawned_witch && states[&key].state.spawned_cat);
                assert_eq!(combined.ocean.context.special_calls, 4);
                assert_eq!(
                    terrain.snapshot().block(3, 2, 3).unwrap().name,
                    "minecraft:cave_air"
                );
            }
        }

        // Chunks without a referenced mineshaft do not load its biome tags,
        // but the same mixed runner must still support huts and ruins.
        let (mut terrain, _, _, _) = super::super::tests::fixture();
        let mut states = initial.clone();
        let mut combined = make_adapter();
        let mut uuid = |_: [f64; 3]| Ok(Some([1, 2, 3, 4]));
        let mut runner = super::super::super::schedule::MixedMineshaftFeatureCallbacks {
            context: &mut combined,
            uuid_factory: &mut uuid,
        };
        super::super::super::schedule::OceanFeatureRunner::execute(
            &mut runner,
            &mut terrain,
            &prepared,
            &mixed,
            None,
            &mut states,
            &random,
            StructureFeatureLighting::Visible(&light),
            &stages,
            &neighborhood,
        )?;
        assert_eq!(states[&key], expected_saved);
        assert_eq!(combined.ocean.context.special_calls, 4);

        // The runner supplies the actual FEATURES biome neighborhood to
        // drowned initialization and publishes callbacks only on success.
        let make_difficulty = |fail: bool| {
            let mut calls = 0;
            move |_: [i32; 3], _: &World, _: &super::super::super::BiomeNeighborhood| {
                calls += 1;
                ensure!(!fail || calls < 2, "injected difficulty lookup failure");
                Ok(
                    super::super::super::ocean_ruin::GenerationDifficultyInputs {
                        difficulty: native_persistence::world::Difficulty::Normal,
                        overworld_clock_time: 0,
                        moon_brightness: 1.0,
                    },
                )
            }
        };
        for fail in [false, true] {
            let mut inputs = super::super::super::ocean_ruin::DrownedPlacementInputs {
                ice_tags: &ice,
                water_fluids: &water,
                bubble_fluids: &bubbles,
                registry: &registry,
                biome_tags: &biome_tags,
                sea_level: 63,
                construct: make_constructor(),
                effects: DrownedContext::default(),
                difficulty_at: make_difficulty(fail),
                halloween_at: || Ok(false),
                last_region_random: None,
            };
            let mut schedule = GenerationSchedule::new();
            schedule.request(center, GenerationStage::Features)?;
            loop {
                let (pos, stage) = schedule
                    .next_ready()
                    .context("missing generation prerequisite")?;
                if pos == center && stage == GenerationStage::Features {
                    break;
                }
                schedule.complete(pos, stage)?;
            }
            let (mut terrain, _, _, _) = super::super::tests::fixture();
            let before = terrain.snapshot();
            let mut states = BTreeMap::new();
            let mut runner = super::super::super::schedule::NativeDrownedFeatureRunner {
                inputs: &mut inputs,
                variants: &variants,
                conditions: &conditions,
                moon_phase_at: &|_, _| Ok(0),
                uuid_factory: None::<&mut fn([f64; 3]) -> Result<Option<[i32; 4]>>>,
            };
            let result = schedule.run_features_with_ocean(
                &mut terrain,
                &prepared,
                &structures,
                None,
                &mut states,
                &random,
                StructureFeatureLighting::Visible(&light),
                &mut runner,
                &stages,
                &neighborhood,
            );
            if fail {
                let error = match result {
                    Ok(_) => bail!("expected difficulty lookup failure"),
                    Err(error) => error,
                };
                assert!(format!("{error:#}").contains("injected difficulty lookup failure"));
                assert!(schedule.ready(center, GenerationStage::Features));
                assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
                assert!(inputs.last_region_random.is_none());
                assert_eq!(inputs.effects, DrownedContext::default());
            } else {
                result?;
                assert_eq!(schedule.completed(center), Some(GenerationStage::Features));
                assert_eq!(terrain.recorded_generated_entities(center)?.len(), 4);
                assert!(inputs.last_region_random.is_some());
            }
        }

        // The native drowned environment must also pass mineshafts through
        // the same transaction as huts and ruins.
        for fail in [false, true] {
            let mut inputs = super::super::super::ocean_ruin::DrownedPlacementInputs {
                ice_tags: &ice,
                water_fluids: &water,
                bubble_fluids: &bubbles,
                registry: &registry,
                biome_tags: &biome_tags,
                sea_level: 63,
                construct: make_constructor(),
                effects: DrownedContext::default(),
                difficulty_at: make_difficulty(fail),
                halloween_at: || Ok(false),
                last_region_random: None,
            };
            let mut schedule = GenerationSchedule::new();
            schedule.request(center, GenerationStage::Features)?;
            loop {
                let (pos, stage) = schedule
                    .next_ready()
                    .context("missing generation prerequisite")?;
                if pos == center && stage == GenerationStage::Features {
                    break;
                }
                schedule.complete(pos, stage)?;
            }
            let (mut terrain, _, _, _) = super::super::tests::fixture();
            let before = terrain.snapshot();
            let mut states = initial.clone();
            let mut uuid = |_: [f64; 3]| Ok(Some([1, 2, 3, 4]));
            let mut runner = super::super::super::schedule::NativeDrownedFeatureRunner {
                inputs: &mut inputs,
                variants: &variants,
                conditions: &conditions,
                moon_phase_at: &|_, _| Ok(0),
                uuid_factory: Some(&mut uuid),
            };
            let result = schedule.run_features_with_ocean(
                &mut terrain,
                &prepared_mine,
                &all_three,
                None,
                &mut states,
                &random,
                StructureFeatureLighting::Visible(&light),
                &mut runner,
                &stages,
                &neighborhood,
            );
            if fail {
                let error = match result {
                    Ok(_) => bail!("expected difficulty lookup failure"),
                    Err(error) => error,
                };
                assert!(format!("{error:#}").contains("injected difficulty lookup failure"));
                assert!(schedule.ready(center, GenerationStage::Features));
                assert!(Arc::ptr_eq(&before, &terrain.snapshot()));
                assert_eq!(states, initial);
                assert!(inputs.last_region_random.is_none());
                assert_eq!(inputs.effects, DrownedContext::default());
            } else {
                let updated = result?;
                assert!(matches!(
                    &updated[0][0],
                    super::super::super::PreparedStructureStart::Mineshaft(_)
                ));
                assert!(states[&key].state.spawned_witch && states[&key].state.spawned_cat);
                assert_eq!(
                    terrain.snapshot().block(3, 2, 3).unwrap().name,
                    "minecraft:cave_air"
                );
                assert!(inputs.last_region_random.is_some());
            }
        }

        // Exercise the data-pack-backed equipment adapter inside the actual
        // drowned marker path, including both weapon types.
        let items = resources.vanilla_item_registry()?;
        let known_items = items
            .iter()
            .map(|(id, _)| ResourceId::parse(id))
            .collect::<Result<BTreeSet<_>>>()?;
        // Java 26.3 item prototypes report enchantability 1 for both weapons.
        let effects = super::super::super::ocean_ruin::DrownedEquipmentEffects::load(
            &mut resources,
            &known_items,
            Some(1),
            Some(1),
            DrownedContext::default(),
        )?;
        let make_context = || super::super::super::ocean_ruin::DrownedGenerationContext {
            biomes: &biomes,
            biome_tags: &biome_tags,
            difficulty_at: |_: [i32; 3], _: &World, _: &super::super::super::BiomeNeighborhood| {
                Ok(
                    super::super::super::ocean_ruin::GenerationDifficultyInputs {
                        difficulty: native_persistence::world::Difficulty::Hard,
                        overworld_clock_time: 2_000_000,
                        moon_brightness: 1.0,
                    },
                )
            },
            halloween_at: || Ok(false),
            effects: effects.clone(),
        };
        let (terrain, _, _, _) = super::super::tests::fixture();
        let snapshot = terrain.snapshot();
        let mut seen = BTreeSet::new();
        let mut first = None;
        for seed in 0..4096 {
            let mut random = RegionRandom::Legacy(LegacyRandom::new(seed));
            let mut construct = make_constructor();
            let mut context = make_context();
            let Some(GeneratedEntityRecord::Saved(tag)) = draft_initialized_drowned(
                [3, 8, 1],
                &snapshot,
                &mut random,
                &mut construct,
                &mut context,
            )?
            else {
                bail!("drowned was not created")
            };
            if let Some(hand) = tag
                .get("equipment")
                .and_then(|equipment| equipment.get("mainhand"))
            {
                if hand
                    .get("components")
                    .and_then(|components| components.get("minecraft:enchantments"))
                    .is_some()
                {
                    let Some(Tag::String(id)) = hand.get("id") else {
                        bail!("missing weapon ID")
                    };
                    seen.insert(id.to_string_lossy());
                    first.get_or_insert((seed, tag));
                }
            }
            if seen.len() == 2 {
                break;
            }
        }
        assert_eq!(
            seen,
            BTreeSet::from([
                "minecraft:trident".to_owned(),
                "minecraft:fishing_rod".to_owned()
            ])
        );
        let (seed, expected_first) = first.context("no enchanted structure drowned")?;
        let (mut terrain, tags, _, _) = super::super::tests::fixture();
        let writable = terrain.snapshot().chunks.keys().copied().collect();
        let mut region = terrain.decoration_region(&tags, &motion, writable)?;
        let mut piece = make_piece();
        let mut random = RegionRandom::Legacy(LegacyRandom::new(seed));
        let mut decoration = DecorationRandom::new(42);
        let mut construct = make_constructor();
        let mut context = make_context();
        region.place_ocean_ruin_piece_with_initialized_drowned(
            &mut piece,
            &ice,
            &water,
            &bubbles,
            &registry,
            63,
            clip,
            &mut decoration,
            &mut random,
            &mut construct,
            &mut context,
        )?;
        region.finish()?;
        assert_eq!(
            terrain.recorded_generated_entities(center)?[0],
            expected_first
        );
        assert_eq!(
            context.effects.passengers.enchants, 0,
            "weapon handling must not use delegated effects"
        );
        Ok(())
    }
}
