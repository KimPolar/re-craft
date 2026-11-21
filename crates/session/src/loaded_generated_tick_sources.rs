//! Compare generated tick transfers against the session's typed source queues.
//!
//! The check is intentionally read-only: terrain, entity, holder and disk
//! effects still have to be committed together with the tick changes.

use super::*;

type UsedBlockOrders = BTreeSet<(u8, bool, Order)>;

fn chunk_of(position: [i32; 3]) -> ChunkPos {
    ChunkPos {
        x: position[0].div_euclid(16),
        z: position[2].div_euclid(16),
    }
}

fn identity_tick(kind: &str, position: [i32; 3]) -> ScheduledTick {
    ScheduledTick {
        kind: kind.to_owned(),
        position,
        trigger: 0,
        priority: 0,
        sub_tick: 0,
    }
}

impl LoadedSession {
    /// Prove that pending saved ticks still contain only the captured source.
    /// This covers typed queues, uniqueness sets and both LevelTicks indexes.
    pub(in crate::loaded) fn verify_unchanged_generation_pending_ticks(
        &self,
        targets: &BTreeSet<ChunkPos>,
    ) -> Result<()> {
        ensure!(
            self.generated_block_order.is_some() && self.generated_fluid_order.is_some(),
            "pending generation tick indexes are unavailable"
        );
        let queued = self.queued_tick_counts(targets);
        let mut blocks = BTreeSet::new();
        let mut fluids = BTreeSet::new();
        for &position in targets {
            let pending = self
                .pending_saved_tick_activation
                .get(&position)
                .context("generation saved ticks are not pending")?;
            ensure!(
                pending.source.is_none(),
                "generation has previously modified pending saved ticks"
            );
            ensure!(
                queued.get(&position).copied().unwrap_or_default()
                    == (pending.blocks.len(), pending.fluids.len()),
                "pending generation typed tick count differs"
            );
            self.validate_unstarted_saved_ticks(position)?;
            for tick in &pending.blocks {
                let key = generated_block_key(&identity_tick(&tick.block, tick.position))
                    .context("unsupported pending generation block tick")?;
                ensure!(
                    self.has_scheduled_block(key),
                    "pending generation block identity is missing"
                );
                blocks.insert(key.identity());
            }
            for tick in &pending.fluids {
                let key = generated_fluid_key(&identity_tick(&tick.fluid, tick.position))
                    .context("unsupported pending generation fluid tick")?;
                ensure!(
                    self.fluid_pending.contains(&key),
                    "pending generation fluid identity is missing"
                );
                fluids.insert(key);
            }
        }
        self.verify_generated_pending_identities(targets, &blocks, &fluids)
    }

    pub(super) fn verify_generated_tick_sources(
        &self,
        transfer: &PreparedGeneratedTickTransfer,
    ) -> Result<()> {
        let targets: BTreeSet<_> = transfer
            .changes
            .iter()
            .map(|change| change.position)
            .collect();
        ensure!(
            targets.len() == transfer.changes.len(),
            "duplicate changed tick container"
        );
        if targets.is_empty() {
            return Ok(());
        }
        let queued = self.queued_tick_counts(&targets);
        let block_order = self
            .generated_block_order
            .as_ref()
            .context("live block index missing")?;
        let fluid_order = self
            .generated_fluid_order
            .as_ref()
            .context("live fluid index missing")?;
        let mut expected_block_pending = BTreeSet::new();
        let mut expected_fluid_pending = BTreeSet::new();
        let mut used_blocks = UsedBlockOrders::new();
        let mut used_fluids = BTreeSet::new();

        for change in &transfer.changes {
            let pos = change.position;
            ensure!(
                !block_order.parked.contains_key(&pos) && !fluid_order.parked.contains_key(&pos),
                "changed tick container is parked at {pos:?}"
            );
            let Some(before) = &change.before else {
                ensure!(
                    change.before_typed.is_none()
                        && !self.pending_saved_tick_activation.contains_key(&pos)
                        && queued.get(&pos).copied().unwrap_or_default() == (0, 0),
                    "new generated container conflicts with live typed ticks at {pos:?}"
                );
                continue;
            };
            let typed = change
                .before_typed
                .as_ref()
                .context("source tick types missing")?;
            let pending = match (before.blocks.pending_saved(), before.fluids.pending_saved()) {
                (Some(blocks), Some(fluids)) => {
                    let pending = self
                        .pending_saved_tick_activation
                        .get(&pos)
                        .context("source saved ticks are not pending")?;
                    ensure!(
                        pending.registered_at <= self.scheduled_tick(),
                        "saved tick clock moved backwards"
                    );
                    let normalized_blocks = ChunkTicks::from_saved(pos, saved_blocks(pending))?;
                    let normalized_fluids = ChunkTicks::from_saved(pos, saved_fluids(pending))?;
                    ensure!(
                        normalized_blocks.pending_saved() == Some(blocks)
                            && normalized_fluids.pending_saved() == Some(fluids)
                            && self
                                .world
                                .saved_block_ticks
                                .get(&pos)
                                .map_or(&[][..], Vec::as_slice)
                                == pending.source_blocks()
                            && self
                                .world
                                .saved_fluid_ticks
                                .get(&pos)
                                .map_or(&[][..], Vec::as_slice)
                                == pending.source_fluids(),
                        "source saved ticks changed at {pos:?}"
                    );
                    Some(pending.registered_at)
                }
                (None, None) => {
                    ensure!(
                        !self.pending_saved_tick_activation.contains_key(&pos),
                        "activated ticks are still marked pending at {pos:?}"
                    );
                    None
                }
                _ => anyhow::bail!("block and fluid activation differ at {pos:?}"),
            };

            match (
                before.blocks.pending_saved(),
                &typed.blocks.pending,
                pending,
            ) {
                (Some(saved), Some(keys), Some(registered_at)) => {
                    ensure!(
                        saved.len() == keys.len(),
                        "pending block type count differs"
                    );
                    for (index, (tick, &key)) in saved.iter().zip(keys).enumerate() {
                        self.find_generated_source_block(
                            key,
                            registered_at + i128::from(tick.delay),
                            tick.priority,
                            index as i64 - saved.len() as i64,
                            &mut used_blocks,
                        )?;
                    }
                }
                (None, None, None) => {}
                _ => anyhow::bail!("pending block types do not match the source"),
            }
            match (
                before.fluids.pending_saved(),
                &typed.fluids.pending,
                pending,
            ) {
                (Some(saved), Some(keys), Some(registered_at)) => {
                    ensure!(
                        saved.len() == keys.len(),
                        "pending fluid type count differs"
                    );
                    for (index, (tick, &key)) in saved.iter().zip(keys).enumerate() {
                        self.find_generated_source_fluid(
                            key,
                            registered_at + i128::from(tick.delay),
                            tick.priority,
                            index as i64 - saved.len() as i64,
                            &mut used_fluids,
                        )?;
                    }
                }
                (None, None, None) => {}
                _ => anyhow::bail!("pending fluid types do not match the source"),
            }

            ensure!(
                before.blocks.queued_ticks().len() == typed.blocks.queued.len(),
                "queued block type count differs"
            );
            for (tick, &key) in before
                .blocks
                .queued_ticks()
                .iter()
                .zip(&typed.blocks.queued)
            {
                self.find_generated_source_block(
                    key,
                    i128::from(tick.trigger) - i128::from(transfer.capture.base_time),
                    tick.priority,
                    tick.sub_tick,
                    &mut used_blocks,
                )?;
            }
            ensure!(
                before.fluids.queued_ticks().len() == typed.fluids.queued.len(),
                "queued fluid type count differs"
            );
            for (tick, &key) in before
                .fluids
                .queued_ticks()
                .iter()
                .zip(&typed.fluids.queued)
            {
                self.find_generated_source_fluid(
                    key,
                    i128::from(tick.trigger) - i128::from(transfer.capture.base_time),
                    tick.priority,
                    tick.sub_tick,
                    &mut used_fluids,
                )?;
            }

            let expected_counts = (
                before.blocks.pending_saved().map_or(0, <[SavedTick]>::len)
                    + before.blocks.queued_ticks().len(),
                before.fluids.pending_saved().map_or(0, <[SavedTick]>::len)
                    + before.fluids.queued_ticks().len(),
            );
            ensure!(
                queued.get(&pos).copied().unwrap_or_default() == expected_counts,
                "source typed tick count differs at {pos:?}"
            );
            for (position, kind) in before.blocks.identities() {
                let key = generated_block_key(&identity_tick(kind, *position))
                    .with_context(|| format!("unsupported source block tick {kind}"))?;
                ensure!(
                    self.has_scheduled_block(key),
                    "indexed block tick identity missing from typed queue"
                );
                expected_block_pending.insert(key.identity());
            }
            for (position, kind) in before.fluids.identities() {
                let key = generated_fluid_key(&identity_tick(kind, *position))
                    .with_context(|| format!("unsupported source fluid tick {kind}"))?;
                ensure!(
                    self.fluid_pending.contains(&key),
                    "indexed fluid tick identity missing from typed queue"
                );
                expected_fluid_pending.insert(key);
            }
        }

        self.verify_generated_pending_identities(
            &targets,
            &expected_block_pending,
            &expected_fluid_pending,
        )?;
        Ok(())
    }

    fn find_generated_source_block(
        &self,
        key: CollectedBlockTick,
        due: i128,
        priority: i32,
        sub_tick: i64,
        used: &mut UsedBlockOrders,
    ) -> Result<()> {
        let start = (due, priority, sub_tick, 0);
        let end = (due, priority, sub_tick, u64::MAX);
        macro_rules! find {
            ($active:expr, $deferred:expr, $wrap:expr, $tag:expr) => {{
                for (&order, &value) in $active.range(start..=end) {
                    let candidate: CollectedBlockTick = $wrap(value);
                    if candidate == key && used.insert(($tag, false, order)) {
                        return Ok(());
                    }
                }
                for (&order, &value) in $deferred.range(start..=end) {
                    let candidate: CollectedBlockTick = $wrap(value);
                    if candidate == key && used.insert(($tag, true, order)) {
                        return Ok(());
                    }
                }
            }};
        }
        match key {
            CollectedBlockTick::Inert(_) => find!(
                self.inert_block_ticks,
                self.inert_block_deferred,
                CollectedBlockTick::Inert,
                0
            ),
            CollectedBlockTick::Sand(_) => find!(
                self.sand_ticks,
                self.sand_deferred,
                CollectedBlockTick::Sand,
                1
            ),
            CollectedBlockTick::Button(_) => find!(
                self.button_ticks,
                self.button_deferred,
                CollectedBlockTick::Button,
                2
            ),
            CollectedBlockTick::Soil(..) => find!(
                self.soil_ticks,
                self.soil_deferred,
                |(pos, kind)| CollectedBlockTick::Soil(pos, kind),
                3
            ),
            CollectedBlockTick::Lamp(_) => find!(
                self.lamp_ticks,
                self.lamp_deferred,
                CollectedBlockTick::Lamp,
                4
            ),
            CollectedBlockTick::Ice(_) => find!(
                self.ice_ticks,
                self.ice_deferred,
                CollectedBlockTick::Ice,
                5
            ),
            CollectedBlockTick::Bubble(_) => find!(
                self.bubble_ticks,
                self.bubble_deferred,
                CollectedBlockTick::Bubble,
                6
            ),
            CollectedBlockTick::Sensor(_) => find!(
                self.sensor_ticks,
                self.sensor_deferred,
                CollectedBlockTick::Sensor,
                7
            ),
            CollectedBlockTick::Leaf(_) => find!(
                self.leaf_ticks,
                self.leaf_deferred,
                CollectedBlockTick::Leaf,
                8
            ),
            CollectedBlockTick::Speleothem(_) => find!(
                self.speleothem_ticks,
                self.speleothem_deferred,
                CollectedBlockTick::Speleothem,
                9
            ),
        }
        anyhow::bail!(
            "source block tick differs from typed queue: {:?}",
            key.identity()
        )
    }

    fn find_generated_source_fluid(
        &self,
        key: FluidTickKey,
        due: i128,
        priority: i32,
        sub_tick: i64,
        used: &mut BTreeSet<Order>,
    ) -> Result<()> {
        let start = (due, priority, sub_tick, 0);
        let end = (due, priority, sub_tick, u64::MAX);
        for (&order, scheduled) in self.fluid_ticks.range(start..=end) {
            if scheduled.key == key && used.insert(order) {
                return Ok(());
            }
        }
        anyhow::bail!(
            "source fluid tick differs from typed queue at {}, {}, {}",
            key.x,
            key.y,
            key.z
        )
    }

    fn verify_generated_pending_identities(
        &self,
        targets: &BTreeSet<ChunkPos>,
        blocks: &BTreeSet<(&'static str, [i32; 3])>,
        fluids: &BTreeSet<FluidTickKey>,
    ) -> Result<()> {
        macro_rules! check {
            ($set:expr, $wrap:expr) => {
                for &value in &$set {
                    let key: CollectedBlockTick = $wrap(value);
                    let identity = key.identity();
                    ensure!(
                        !targets.contains(&chunk_of(identity.1)) || blocks.contains(&identity),
                        "unindexed typed block tick identity at {:?}",
                        identity.1
                    );
                }
            };
        }
        check!(self.inert_block_pending, CollectedBlockTick::Inert);
        check!(self.sand_pending, CollectedBlockTick::Sand);
        check!(self.button_pending, CollectedBlockTick::Button);
        check!(self.soil_pending, |(x, y, z, kind)| {
            CollectedBlockTick::Soil(glam::IVec3::new(x, y, z), kind)
        });
        check!(self.lamp_pending, CollectedBlockTick::Lamp);
        check!(self.ice_pending, CollectedBlockTick::Ice);
        check!(self.bubble_pending, CollectedBlockTick::Bubble);
        check!(self.sensor_pending, CollectedBlockTick::Sensor);
        check!(self.leaf_pending, CollectedBlockTick::Leaf);
        check!(self.speleothem_pending, CollectedBlockTick::Speleothem);
        for &key in &self.fluid_pending {
            ensure!(
                !targets.contains(&chunk_of([key.x, key.y, key.z])) || fluids.contains(&key),
                "unindexed typed fluid tick identity at {}, {}, {}",
                key.x,
                key.y,
                key.z
            );
        }
        Ok(())
    }
}
