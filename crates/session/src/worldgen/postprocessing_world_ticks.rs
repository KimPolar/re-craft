//! Validate protochunk tick changes made by a detached feature pass.

use super::*;
use native_world::loaded::{SavedBlockTick, SavedFluidTick};

trait ProtoTick: Eq {
    fn position(&self) -> [i32; 3];
    fn kind(&self) -> &str;
    fn delay(&self) -> i32;
    fn priority(&self) -> i32;
}

impl ProtoTick for SavedBlockTick {
    fn position(&self) -> [i32; 3] {
        self.position
    }
    fn kind(&self) -> &str {
        &self.block
    }
    fn delay(&self) -> i32 {
        self.delay
    }
    fn priority(&self) -> i32 {
        self.priority
    }
}

impl ProtoTick for SavedFluidTick {
    fn position(&self) -> [i32; 3] {
        self.position
    }
    fn kind(&self) -> &str {
        &self.fluid
    }
    fn delay(&self) -> i32 {
        self.delay
    }
    fn priority(&self) -> i32 {
        self.priority
    }
}

fn validate_tick_map<T: ProtoTick>(
    terrain: &World,
    before: &World,
    original: &BTreeMap<ChunkPos, Vec<T>>,
    previous: &BTreeMap<ChunkPos, Vec<T>>,
    candidate: &BTreeMap<ChunkPos, Vec<T>>,
    converted: &BTreeSet<ChunkPos>,
    light_only: &BTreeSet<ChunkPos>,
) -> Result<BTreeSet<ChunkPos>> {
    ensure!(
        previous.keys().all(|pos| candidate.contains_key(pos)),
        "feature removed a protochunk tick list"
    );
    let mut changed = BTreeSet::new();
    for (&pos, ticks) in candidate {
        let old = previous.get(&pos);
        if old == Some(ticks) {
            continue;
        }
        ensure!(
            !converted.contains(&pos) && !light_only.contains(&pos),
            "feature tick targets a converted or saved-light chunk"
        );
        let source = terrain
            .chunks
            .get(&pos)
            .context("tick source chunk is missing")?;
        let checkpoint = before
            .chunks
            .get(&pos)
            .context("tick checkpoint chunk is missing")?;
        let status = source
            .status
            .as_deref()
            .and_then(super::super::schedule::GenerationStage::from_id);
        ensure!(
            source.position == pos
                && checkpoint.position == pos
                && source.status == checkpoint.status
                && (Arc::ptr_eq(source, checkpoint)
                    || (source.block_light_correct == checkpoint.block_light_correct
                        && source.sections.keys().eq(checkpoint.sections.keys())
                        && source.sections.iter().all(|(y, section)| {
                            let other = &checkpoint.sections[y];
                            Arc::ptr_eq(section, other)
                                || (section.biomes == other.biomes
                                    && section.block_light == other.block_light
                                    && section.sky_light == other.sky_light)
                        })))
                && status.is_some_and(|status| status
                    >= super::super::schedule::GenerationStage::Terrain
                    && status < super::super::schedule::GenerationStage::Full)
                && original.get(&pos) == old
                && terrain.missing_chunks.contains(&pos) == before.missing_chunks.contains(&pos)
                && terrain.saved_block_ticks.get(&pos) == before.saved_block_ticks.get(&pos)
                && terrain.saved_fluid_ticks.get(&pos) == before.saved_fluid_ticks.get(&pos)
                && terrain.saved_block_entities.get(&pos) == before.saved_block_entities.get(&pos)
                && terrain.live_block_entities.get(&pos) == before.live_block_entities.get(&pos)
                && terrain.saved_chunk_source(pos) == before.saved_chunk_source(pos)
                && terrain.saved_chunk_activation(pos) == before.saved_chunk_activation(pos),
            "feature tick source is stale or not a known protochunk"
        );
        let old_ticks = old.map(Vec::as_slice).unwrap_or(&[]);
        ensure!(
            ticks.len() > old_ticks.len() && ticks.starts_with(old_ticks),
            "feature tick list is not an ordered extension"
        );
        let mut identities = old_ticks
            .iter()
            .map(|tick| (tick.position(), tick.kind()))
            .collect::<BTreeSet<_>>();
        for tick in &ticks[old_ticks.len()..] {
            let [x, _, z] = tick.position();
            ensure!(
                x.div_euclid(16) == pos.x
                    && z.div_euclid(16) == pos.z
                    && tick.delay() == 0
                    && tick.priority() == 0
                    && native_resources::packs::ResourceId::parse(tick.kind()).is_ok()
                    && identities.insert((tick.position(), tick.kind())),
                "invalid or duplicate generated protochunk tick"
            );
        }
        changed.insert(pos);
    }
    Ok(changed)
}

pub(super) fn validate_proto_ticks(
    terrain: &World,
    before: &World,
    after: &World,
    converted: &BTreeSet<ChunkPos>,
    light_only: &BTreeSet<ChunkPos>,
) -> Result<(BTreeSet<ChunkPos>, BTreeSet<ChunkPos>)> {
    let blocks = validate_tick_map(
        terrain,
        before,
        &terrain.saved_block_ticks,
        &before.saved_block_ticks,
        &after.saved_block_ticks,
        converted,
        light_only,
    )?;
    let fluids = validate_tick_map(
        terrain,
        before,
        &terrain.saved_fluid_ticks,
        &before.saved_fluid_ticks,
        &after.saved_fluid_ticks,
        converted,
        light_only,
    )?;
    Ok((blocks, fluids))
}
