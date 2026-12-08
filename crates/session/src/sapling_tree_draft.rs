//! Stage a live sapling's tree against a read-only session before publication.
//!
//! The draft records writes and scheduled leaf ticks in Java order. Unknown
//! neighbor effects abort the draft without changing the session world.

use super::{
    BLOCK_COUNT, BlockSetCheck, BlockState, BlockStateId, Cell, IVec3, LeafKind, LoadedSession,
    Section, cell, leaf_state_distance, subtract,
};
use anyhow::{Context, Result, bail, ensure};
use native_core::random::LegacyRandom;
use native_resources::{
    block_registry::GeneratedBlockRegistry,
    disk_feature::DiskWorld,
    ore_feature::{OreBlockTags, OreWorld},
    packs::ResourceId,
    sapling_grower::TreeSelection,
    tree_beehive::BeehiveWorld,
    tree_fancy_trunk::LogAxis,
    tree_feature::{TreeFeature, TreeWorld, TreeWrite},
    tree_ground_decorator::GroundDecorationWorld,
    tree_leaf_update::{LeafUpdateWorld, ShapeEdgeWorld, finish_generated_tree},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

type Pos = [i32; 3];

#[derive(Clone, Debug)]
pub(super) enum Operation {
    Write {
        position: Pos,
        before: BlockState,
        after: BlockState,
        flags: i32,
    },
    LeafTick {
        position: Pos,
        kind: LeafKind,
    },
}

pub(super) struct PreparedTree {
    pub(super) operations: Vec<Operation>,
}

struct Draft<'a> {
    session: &'a LoadedSession,
    registry: &'a GeneratedBlockRegistry,
    tags: &'a OreBlockTags,
    overlay: BTreeMap<Pos, BlockState>,
    operations: Vec<Operation>,
    logs: Vec<Pos>,
    leaves: Vec<Pos>,
}

fn offset(pos: Pos, delta: Pos) -> Result<Pos> {
    Ok([
        pos[0].checked_add(delta[0]).context("tree X overflow")?,
        pos[1].checked_add(delta[1]).context("tree Y overflow")?,
        pos[2].checked_add(delta[2]).context("tree Z overflow")?,
    ])
}

fn is_air(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    ) && state.properties.is_empty()
}

fn is_log(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:oak_log" | "minecraft:birch_log" | "minecraft:dark_oak_log"
    ) && state.properties.len() == 1
        && matches!(
            state.properties.get("axis").map(String::as_str),
            Some("x" | "y" | "z")
        )
}

fn is_snowy_soil(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:grass_block" | "minecraft:podzol" | "minecraft:mycelium"
    ) && state.properties.len() == 1
        && matches!(
            state.properties.get("snowy").map(String::as_str),
            Some("true" | "false")
        )
}

fn is_dry_leaf(state: &BlockState) -> bool {
    matches!(
        state.name.as_str(),
        "minecraft:oak_leaves" | "minecraft:birch_leaves" | "minecraft:dark_oak_leaves"
    ) && leaf_state_distance(state).is_some()
        && state.properties.get("waterlogged").map(String::as_str) == Some("false")
}

fn inert_state(state: &BlockState) -> bool {
    is_air(state)
        || (matches!(
            state.name.as_str(),
            "minecraft:stone" | "minecraft:dirt" | "minecraft:rooted_dirt"
        ) && state.properties.is_empty())
        || is_snowy_soil(state)
        || is_log(state)
        || is_dry_leaf(state)
        || (crate::sapling_random_tick::is_sapling(&state.name)
            && state.properties.len() == 1
            && matches!(
                state.properties.get("stage").map(String::as_str),
                Some("0" | "1")
            ))
}

impl Draft<'_> {
    fn read(&self, position: Pos) -> Result<BlockState> {
        if let Some(state) = self.overlay.get(&position) {
            return Ok(state.clone());
        }
        let absolute = IVec3::from_array(position);
        let relative = subtract(absolute, self.session.origin).context("tree position overflow")?;
        let Cell::State(id) = cell(
            &self.session.world,
            self.session.origin,
            self.session.bounds,
            relative,
            self.session.states[0],
        ) else {
            bail!("tree search chunk is unavailable");
        };
        let state = self
            .session
            .world
            .state(id)
            .context("invalid tree source state")?
            .clone();
        ensure!(
            self.registry
                .is_canonical_state(&state.name, &state.properties),
            "unsupported tree source state {}",
            state.name
        );
        Ok(state)
    }

    fn write(&mut self, position: Pos, after: &BlockState, flags: i32) -> Result<bool> {
        ensure!(
            matches!(flags, 19 | 260 | 818),
            "unsupported tree write flags {flags}"
        );
        ensure!(
            self.registry
                .is_canonical_state(&after.name, &after.properties)
                && inert_state(after),
            "unsupported tree replacement {}",
            after.name
        );
        let before = self.read(position)?;
        ensure!(
            inert_state(&before),
            "unsupported tree source effects for {}",
            before.name
        );
        if before == *after {
            return Ok(false);
        }
        let mut leaf_ticks = Vec::new();
        if flags == 19 {
            for direction in [
                [0, -1, 0],
                [0, 1, 0],
                [0, 0, -1],
                [0, 0, 1],
                [-1, 0, 0],
                [1, 0, 0],
            ] {
                let neighbor = self.read(offset(position, direction)?)?;
                ensure!(
                    inert_state(&neighbor),
                    "unsupported tree neighbor effects for {}",
                    neighbor.name
                );
            }
        } else if flags == 260 {
            ensure!(
                is_air(&before) && crate::sapling_random_tick::is_sapling(&after.name),
                "unsupported sapling restoration"
            );
            let snowy = self.tags.contains(snow_tag(), &after.name)?;
            // UPDATE_CLIENTS is absent, but Java still runs neighboring shape
            // callbacks in this order. Stage verified leaf ticks and accept
            // other callbacks only when their effects are known to be inert.
            for direction in [
                [-1, 0, 0],
                [1, 0, 0],
                [0, 0, -1],
                [0, 0, 1],
                [0, -1, 0],
                [0, 1, 0],
            ] {
                let neighbor_pos = offset(position, direction)?;
                let neighbor = self.read(neighbor_pos)?;
                if is_dry_leaf(&neighbor) {
                    if let Some(kind) = self.leaf_shape_tick(&neighbor, after)? {
                        leaf_ticks.push(Operation::LeafTick {
                            position: neighbor_pos,
                            kind,
                        });
                    }
                    continue;
                }
                // A previously restored adjacent sapling receives a shape
                // update on every later restoration. Its callback is inert
                // only while its own support has the active vegetation tag.
                if direction[1] == 0
                    && neighbor.name == after.name
                    && matches!(
                        after.name.as_str(),
                        "minecraft:oak_sapling"
                            | "minecraft:birch_sapling"
                            | "minecraft:dark_oak_sapling"
                    )
                    && inert_state(&neighbor)
                {
                    let support = self.read(offset(neighbor_pos, [0, -1, 0])?)?;
                    ensure!(
                        self.tags
                            .contains(vegetation_support_tag(), &support.name)?,
                        "restored sapling support is not verified"
                    );
                    continue;
                }
                ensure!(
                    crate::sapling_random_tick::shape_neighbor_unchanged(
                        &neighbor,
                        direction == [0, -1, 0],
                        Some(snowy),
                    ),
                    "unsupported sapling restoration neighbor {}",
                    neighbor.name
                );
            }
        }
        self.overlay.insert(position, after.clone());
        self.operations.push(Operation::Write {
            position,
            before,
            after: after.clone(),
            flags,
        });
        self.operations.extend(leaf_ticks);
        Ok(true)
    }

    fn leaf_shape_tick(
        &self,
        state: &BlockState,
        neighbor: &BlockState,
    ) -> Result<Option<LeafKind>> {
        ensure!(is_dry_leaf(state), "waterlogged tree edge is not supported");
        let own = leaf_state_distance(state).context("invalid tree leaf distance")?;
        let nearby = if self.tags.contains(decay_tag(), &neighbor.name)? {
            0
        } else {
            leaf_state_distance(neighbor).unwrap_or(7)
        };
        if nearby + 1 != 1 || own != 1 {
            Ok(Some(
                LeafKind::from_id(&state.name).context("unknown tree leaf")?,
            ))
        } else {
            Ok(None)
        }
    }
}

impl OreWorld for Draft<'_> {
    type State = BlockState;
    fn block(&mut self, pos: Pos) -> Result<BlockState> {
        self.read(pos)
    }
    fn block_is(&mut self, state: &BlockState, id: &ResourceId) -> Result<bool> {
        Ok(state.name == format!("{}:{}", id.namespace, id.path))
    }
    fn in_tag(&mut self, state: &BlockState, tag: &ResourceId) -> Result<bool> {
        self.tags.contains(tag, &state.name)
    }
    fn is_air(&mut self, state: &BlockState) -> Result<bool> {
        Ok(is_air(state))
    }
    fn set_block(&mut self, _: Pos, _: &BlockState, _: i32) -> Result<bool> {
        bail!("unexpected tree predicate write")
    }
}

impl DiskWorld for Draft<'_> {
    fn is_solid(&mut self, state: &BlockState) -> Result<bool> {
        if is_air(state) {
            return Ok(false);
        }
        if is_snowy_soil(state)
            || is_log(state)
            || (matches!(
                state.name.as_str(),
                "minecraft:stone" | "minecraft:dirt" | "minecraft:rooted_dirt"
            ) && state.properties.is_empty())
        {
            return Ok(true);
        }
        bail!("unsupported tree solid predicate for {}", state.name)
    }
    fn fluid_is(&mut self, state: &BlockState, _: &ResourceId) -> Result<bool> {
        ensure!(inert_state(state), "unsupported tree fluid predicate");
        Ok(false)
    }
    fn set_disk_block(&mut self, _: Pos, _: &BlockState) -> Result<bool> {
        bail!("unexpected tree disk write")
    }
    fn mark_postprocessing(&mut self, _: Pos) -> Result<()> {
        bail!("unexpected tree postprocessing mark")
    }
}

impl TreeWorld for Draft<'_> {
    fn tree_min_y(&self) -> i32 {
        self.session.bounds.min_y
    }
    fn tree_max_y(&self) -> i32 {
        self.session.bounds.max_y - 1
    }
    fn persistent_foliage(&mut self, pos: Pos) -> Result<bool> {
        let state = self.read(pos)?;
        match state.properties.get("persistent").map(String::as_str) {
            None => Ok(false),
            Some(value) if is_dry_leaf(&state) => Ok(value == "true"),
            _ => bail!("unsupported persistent tree state"),
        }
    }
    fn foliage_state(&mut self, pos: Pos, mut state: BlockState) -> Result<BlockState> {
        ensure!(
            is_dry_leaf(&state),
            "unsupported generated foliage {}",
            state.name
        );
        let previous = self.read(pos)?;
        ensure!(
            inert_state(&previous),
            "unsupported foliage replacement {}",
            previous.name
        );
        state
            .properties
            .insert("waterlogged".into(), "false".into());
        Ok(state)
    }
    fn trunk_axis(&mut self, mut state: BlockState, axis: LogAxis) -> Result<BlockState> {
        if let Some(value) = state.properties.get_mut("axis") {
            *value = match axis {
                LogAxis::X => "x",
                LogAxis::Y => "y",
                LogAxis::Z => "z",
            }
            .into();
        }
        Ok(state)
    }
    fn write_tree(&mut self, pos: Pos, state: &BlockState, kind: TreeWrite) -> Result<()> {
        match kind {
            TreeWrite::Trunk => self.logs.push(pos),
            TreeWrite::Foliage => self.leaves.push(pos),
        }
        self.write(pos, state, 19)?;
        Ok(())
    }
}

impl BeehiveWorld for Draft<'_> {
    fn is_air(&mut self, pos: Pos) -> Result<bool> {
        Ok(is_air(&self.read(pos)?))
    }
    fn place_bee_nest(&mut self, _: Pos) -> Result<bool> {
        bail!("live generated bee nests are not yet supported")
    }
    fn store_bees(&mut self, _: Pos, _: &[i32]) -> Result<()> {
        bail!("live generated bees are not yet supported")
    }
}

impl GroundDecorationWorld for Draft<'_> {
    fn ground_solid_render(&mut self, _: &BlockState) -> Result<bool> {
        bail!("tree ground decoration is not yet supported")
    }
    fn ground_heightmap_y(&mut self, _: i32, _: i32) -> Result<i32> {
        bail!("tree ground decoration is not yet supported")
    }
    fn place_ground_decoration(&mut self, _: Pos, _: &BlockState) -> Result<()> {
        bail!("tree ground decoration is not yet supported")
    }
}

fn decay_tag() -> &'static ResourceId {
    static TAG: OnceLock<ResourceId> = OnceLock::new();
    TAG.get_or_init(|| ResourceId::parse("minecraft:prevents_nearby_leaf_decay").unwrap())
}

fn snow_tag() -> &'static ResourceId {
    static TAG: OnceLock<ResourceId> = OnceLock::new();
    TAG.get_or_init(|| ResourceId::parse("minecraft:snow").unwrap())
}

fn vegetation_support_tag() -> &'static ResourceId {
    static TAG: OnceLock<ResourceId> = OnceLock::new();
    TAG.get_or_init(|| ResourceId::parse("minecraft:supports_vegetation").unwrap())
}

impl LeafUpdateWorld for Draft<'_> {
    fn optional_leaf_distance(&mut self, pos: Pos) -> Result<Option<u8>> {
        let state = self.read(pos)?;
        if self.tags.contains(decay_tag(), &state.name)? {
            return Ok(Some(0));
        }
        if let Some(distance) = leaf_state_distance(&state) {
            ensure!(
                is_dry_leaf(&state),
                "waterlogged tree foliage is not supported"
            );
            return Ok(Some(distance));
        }
        ensure!(
            !state.properties.contains_key("distance"),
            "unsupported tree distance property"
        );
        Ok(None)
    }
    fn set_leaf_distance(&mut self, pos: Pos, distance: u8) -> Result<()> {
        let mut state = self.read(pos)?;
        ensure!(
            is_dry_leaf(&state) && (1..=7).contains(&distance),
            "invalid tree leaf distance"
        );
        state
            .properties
            .insert("distance".into(), distance.to_string());
        self.write(pos, &state, 19)?;
        Ok(())
    }
}

impl ShapeEdgeWorld for Draft<'_> {
    type State = BlockState;
    fn block(&mut self, pos: Pos) -> Result<BlockState> {
        self.read(pos)
    }
    fn update_shape(
        &mut self,
        pos: Pos,
        state: &BlockState,
        direction: Pos,
        _: Pos,
        neighbor: &BlockState,
    ) -> Result<BlockState> {
        ensure!(
            inert_state(state) && inert_state(neighbor),
            "unsupported tree edge state"
        );
        if leaf_state_distance(state).is_some() {
            if let Some(kind) = self.leaf_shape_tick(state, neighbor)? {
                self.operations.push(Operation::LeafTick {
                    position: pos,
                    kind,
                });
            }
        } else if is_snowy_soil(state) && direction == [0, 1, 0] {
            let snowy = self.tags.contains(snow_tag(), &neighbor.name)?;
            ensure!(
                state.properties["snowy"] == snowy.to_string(),
                "tree edge soil shape would change"
            );
        } else if crate::sapling_random_tick::is_sapling(&state.name) {
            bail!("tree edge sapling shape is not yet supported");
        }
        Ok(state.clone())
    }
    fn set_block(&mut self, _: Pos, _: &BlockState, _: i32) -> Result<()> {
        bail!("tree edge block changes are not yet supported")
    }
}

/// Run tree generation entirely on an overlay. The caller publishes the
/// recorded operations only after every supported effect has been verified.
pub(super) fn prepare(
    session: &LoadedSession,
    registry: &GeneratedBlockRegistry,
    tags: &OreBlockTags,
    feature: &TreeFeature<BlockState>,
    selection: TreeSelection,
    source: &BlockState,
    absolute: IVec3,
    random: &mut LegacyRandom,
) -> Result<PreparedTree> {
    ensure!(
        !session.notifying_blocks && session.block_notifications.is_empty(),
        "tree cannot interrupt block callbacks"
    );
    let mut draft = Draft {
        session,
        registry,
        tags,
        overlay: BTreeMap::new(),
        operations: Vec::new(),
        logs: Vec::new(),
        leaves: Vec::new(),
    };
    let origin = offset(
        absolute.to_array(),
        [selection.offset[0], 0, selection.offset[1]],
    )?;
    let positions: &[(i32, i32)] = if selection.large {
        &[(0, 0), (1, 0), (0, 1), (1, 1)]
    } else {
        &[(0, 0)]
    };
    let air = BlockState {
        name: "minecraft:air".into(),
        properties: BTreeMap::new(),
    };
    let mut removed = Vec::with_capacity(positions.len());
    for &(x, z) in positions {
        let pos = offset(origin, [x, 0, z])?;
        let current = draft.read(pos)?;
        ensure!(
            current.name == source.name && inert_state(&current),
            "tree sapling changed before growth"
        );
        draft.write(pos, &air, 818)?;
        removed.push((pos, current));
    }
    let placed = feature.place_components(&mut draft, random, origin)?;
    let logs = std::mem::take(&mut draft.logs);
    let leaves = std::mem::take(&mut draft.leaves);
    if !placed {
        ensure!(
            logs.is_empty() && leaves.is_empty() && draft.operations.len() == removed.len(),
            "partially placed tree restoration is not yet supported"
        );
        for (position, original) in &removed {
            draft.write(*position, original, 260)?;
        }
        return Ok(PreparedTree {
            operations: draft.operations,
        });
    }
    ensure!(
        !logs.is_empty() || !leaves.is_empty(),
        "partially placed tree restoration is not yet supported"
    );
    feature.place_decorators(&mut draft, random, &logs, &leaves)?;
    ensure!(
        finish_generated_tree(&mut draft, placed, &logs, &leaves, &[], &[])?,
        "tree finalization failed"
    );
    Ok(PreparedTree {
        operations: draft.operations,
    })
}

/// Validate the entire ordered edit against a private world before applying
/// any terrain changes or scheduled ticks to the live session.
pub(super) fn publish(session: &mut LoadedSession, tree: PreparedTree) -> Result<()> {
    enum Resolved {
        Write {
            relative: IVec3,
            id: BlockStateId,
            before: BlockState,
        },
        LeafTick {
            relative: IVec3,
            kind: LeafKind,
        },
    }
    enum Checked {
        Write {
            relative: IVec3,
            id: BlockStateId,
            check: BlockSetCheck,
        },
        LeafTick {
            relative: IVec3,
            kind: LeafKind,
        },
    }

    let mut resolved = Vec::with_capacity(tree.operations.len());
    for operation in tree.operations {
        match operation {
            Operation::Write {
                position,
                before,
                after,
                flags,
            } => {
                ensure!(
                    matches!(flags, 19 | 260 | 818),
                    "unsupported tree write flags"
                );
                let relative = subtract(IVec3::from_array(position), session.origin)
                    .context("tree write position overflow")?;
                let id = session.intern_block(after);
                resolved.push(Resolved::Write {
                    relative,
                    id,
                    before,
                });
            }
            Operation::LeafTick { position, kind } => {
                let relative = subtract(IVec3::from_array(position), session.origin)
                    .context("tree tick position overflow")?;
                resolved.push(Resolved::LeafTick { relative, kind });
            }
        }
    }

    let original = Arc::clone(&session.world);
    let checked = (|| -> Result<Vec<Checked>> {
        let mut checked = Vec::with_capacity(resolved.len());
        for operation in resolved {
            match operation {
                Resolved::Write {
                    relative,
                    id,
                    before,
                } => {
                    let check = session
                        .check_block_set(relative, id, false, false)
                        .context("tree write cannot be safely applied")?;
                    ensure!(
                        session.world.state(check.old) == Some(&before),
                        "tree source changed before publication"
                    );
                    // Apply only block IDs to the private copy. This gives the
                    // next check exactly the same neighbors it will see during
                    // publication, without recording a live edit or any ticks.
                    let world = Arc::make_mut(&mut session.world);
                    let chunk = Arc::make_mut(
                        world
                            .chunks
                            .get_mut(&check.chunk_pos)
                            .expect("checked chunk"),
                    );
                    let section = chunk.sections.entry(check.section_y).or_insert_with(|| {
                        Arc::new(Section {
                            blocks: None,
                            biomes: None,
                            block_light: None,
                            sky_light: None,
                        })
                    });
                    let blocks = Arc::make_mut(section)
                        .blocks
                        .get_or_insert_with(|| Box::new([session.states[0]; BLOCK_COUNT]));
                    blocks[check.index] = id;
                    checked.push(Checked::Write {
                        relative,
                        id,
                        check,
                    });
                }
                Resolved::LeafTick { relative, kind } => {
                    checked.push(Checked::LeafTick { relative, kind })
                }
            }
        }
        Ok(checked)
    })();
    session.world = original;

    for operation in checked? {
        match operation {
            Checked::Write {
                relative,
                id,
                check,
            } => {
                session.apply_block_set_inner(relative, id, false, check, false, false, true);
            }
            Checked::LeafTick { relative, kind } => session.schedule_leaf(relative, kind),
        }
    }
    // One pass per overlapping group avoids relighting the same tree after
    // every block while still recording each edit and its heightmap change.
    session.retry_pending_light();
    Ok(())
}
