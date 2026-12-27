//! Apply a captured visible light revision to an unchanged world snapshot.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{
    block_light::LightBounds,
    loaded::{Chunk, ChunkPos, LIGHT_BYTES, Section, World},
};

use super::{LightChannel, VisibleLightSnapshot};

/// A prepared light revision and its exact resident-chunk inputs. The
/// caller must establish that the engine snapshot includes the full observed
/// light history and is still current when the patch is applied. This checks
/// covered chunk identities and dimension, but not later engine updates,
/// saved-source metadata, or the world epoch. It updates queryable arrays, not
/// saved NBT or a chunk's `isLightCorrect` flag; it does not by itself
/// authorize a world save.
pub struct WorldLightPatch {
    dimension: String,
    expected: BTreeMap<ChunkPos, Option<Arc<Chunk>>>,
    replacements: BTreeMap<ChunkPos, Arc<Chunk>>,
}

/// How a queryable world should represent an engine's disabled channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisabledLightChannels {
    /// Keep the world's existing arrays, including unknown or saved data.
    Preserve,
    /// Materialize the zero returned by Java's disabled layer listener.
    Zero,
}

enum SectionValues<'a> {
    Bytes(&'a [u8; LIGHT_BYTES]),
    Repeated(&'a [u8]),
    Filled(u8),
}

impl SectionValues<'_> {
    fn matches(&self, data: &[u8; LIGHT_BYTES]) -> bool {
        match self {
            Self::Bytes(bytes) => bytes.as_slice() == data.as_slice(),
            Self::Repeated(slice) => data
                .chunks_exact(LIGHT_BYTES / 16)
                .all(|part| part == *slice),
            Self::Filled(byte) => data.iter().all(|value| value == byte),
        }
    }

    fn is_zero(&self) -> bool {
        match self {
            Self::Bytes(bytes) => bytes.iter().all(|&byte| byte == 0),
            Self::Repeated(slice) => slice.iter().all(|&byte| byte == 0),
            Self::Filled(byte) => *byte == 0,
        }
    }

    fn materialize(&self) -> Box<[u8; LIGHT_BYTES]> {
        match self {
            Self::Bytes(bytes) => Box::new(**bytes),
            Self::Filled(byte) => Box::new([*byte; LIGHT_BYTES]),
            Self::Repeated(slice) => {
                let mut result = Box::new([0; LIGHT_BYTES]);
                for part in result.chunks_exact_mut(LIGHT_BYTES / 16) {
                    part.copy_from_slice(slice);
                }
                result
            }
        }
    }
}

fn section_values(
    snapshot: &VisibleLightSnapshot,
    position: ChunkPos,
    y: i32,
    channel: LightChannel,
) -> Option<SectionValues<'_>> {
    let column = snapshot.column(position)?;
    match channel {
        LightChannel::Block if snapshot.has_block_channel() => Some(
            column
                .block_layers()
                .get(&y)
                .map_or(SectionValues::Filled(0), |bytes| {
                    SectionValues::Bytes(bytes)
                }),
        ),
        LightChannel::Sky if snapshot.has_sky_channel() => {
            if let Some(bytes) = column.sky_layers().get(&y) {
                Some(SectionValues::Bytes(bytes))
            } else if let Some((_, above)) = column.sky_layers().range(y..).next() {
                Some(SectionValues::Repeated(&above[..LIGHT_BYTES / 16]))
            } else {
                Some(SectionValues::Filled(0xff))
            }
        }
        _ => None,
    }
}

impl WorldLightPatch {
    /// Prepare a revision without mutating the world. Work is limited to
    /// covered resident columns, and only changed sections are copied. When
    /// supplied, `previous` must be the world, engine revision, height bounds
    /// and channel policy last published together; identical columns can be
    /// skipped when those settings remain the same.
    /// Missing block arrays count as zero only when the chunk already marks
    /// its block lighting complete. Missing sky arrays remain unknown.
    pub fn prepare(
        world: &World,
        previous: Option<(
            &World,
            &VisibleLightSnapshot,
            LightBounds,
            DisabledLightChannels,
        )>,
        snapshot: &VisibleLightSnapshot,
        bounds: LightBounds,
        disabled: DisabledLightChannels,
    ) -> Option<Self> {
        let mut expected = BTreeMap::new();
        if let Some((old_world, old_light, _, _)) = previous {
            if old_world.dimension != world.dimension {
                return None;
            }
            for position in old_light.covered_chunks() {
                if snapshot.column(position).is_none() {
                    if world.chunks.contains_key(&position) {
                        return None;
                    }
                    expected.insert(position, None);
                }
            }
        }
        let range = bounds.light_range();
        let first = range.start.div_euclid(16);
        let end = range.end.div_euclid(16);
        i8::try_from(first).ok()?;
        i8::try_from(end.checked_sub(1)?).ok()?;
        let mut replacements = BTreeMap::new();
        for position in snapshot.covered_chunks() {
            let current = world.chunks.get(&position).cloned();
            expected.insert(position, current.clone());
            let Some(chunk) = current else { continue };
            if chunk.position != position {
                return None;
            }
            if previous.is_some_and(|(old_world, old_light, old_bounds, old_disabled)| {
                old_bounds == bounds
                    && old_disabled == disabled
                    && old_world
                        .chunks
                        .get(&position)
                        .is_some_and(|old| Arc::ptr_eq(old, &chunk))
                    && old_light.same_complete_column(snapshot, position) == Some(true)
            }) {
                continue;
            }
            let mut replacement: Option<Chunk> = None;
            for sy in first..end {
                let y = i8::try_from(sy).ok()?;
                let section = chunk.sections.get(&y);
                let block = if snapshot.has_block_channel() {
                    section_values(snapshot, position, sy, LightChannel::Block)
                } else {
                    (disabled == DisabledLightChannels::Zero).then_some(SectionValues::Filled(0))
                };
                let sky = if snapshot.has_sky_channel() {
                    section_values(snapshot, position, sy, LightChannel::Sky)
                } else {
                    (disabled == DisabledLightChannels::Zero).then_some(SectionValues::Filled(0))
                };
                if (snapshot.has_block_channel() && block.is_none())
                    || (snapshot.has_sky_channel() && sky.is_none())
                {
                    return None;
                }
                let block_changed = block.as_ref().is_some_and(|value| {
                    section
                        .and_then(|section| section.block_light.as_deref())
                        .map_or_else(
                            || !(section.is_some() && chunk.block_light_correct && value.is_zero()),
                            |old| !value.matches(old),
                        )
                });
                let sky_changed = sky.as_ref().is_some_and(|value| {
                    section
                        .and_then(|section| section.sky_light.as_deref())
                        .is_none_or(|old| !value.matches(old))
                });
                if !block_changed && !sky_changed {
                    continue;
                }
                let changed = replacement.get_or_insert_with(|| (*chunk).clone());
                let section = changed.sections.entry(y).or_insert_with(|| {
                    Arc::new(Section {
                        blocks: None,
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    })
                });
                let section = Arc::make_mut(section);
                if block_changed {
                    section.block_light = Some(block.as_ref()?.materialize());
                }
                if sky_changed {
                    section.sky_light = Some(sky.as_ref()?.materialize());
                }
            }
            if let Some(chunk) = replacement {
                replacements.insert(position, Arc::new(chunk));
            }
        }
        Some(Self {
            dimension: world.dimension.clone(),
            expected,
            replacements,
        })
    }

    /// Commit only if no covered chunk was edited, added, or removed since
    /// preparation. A rejection leaves every world chunk unchanged.
    pub fn apply(self, world: &mut World) -> Option<BTreeSet<ChunkPos>> {
        if world.dimension != self.dimension
            || self.expected.iter().any(|(position, expected)| {
                match (expected, world.chunks.get(position)) {
                    (None, None) => false,
                    (Some(old), Some(current)) => !Arc::ptr_eq(old, current),
                    _ => true,
                }
            })
        {
            return None;
        }
        let mut changed = BTreeSet::new();
        for (position, chunk) in self.replacements {
            world.chunks.insert(position, chunk);
            changed.insert(position);
        }
        Some(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        generation_light::{VisibleLightColumn, VisibleLightSnapshot},
        loaded::{BLOCK_COUNT, BlockState, Section},
    };

    fn fixture(correct: bool) -> (World, ChunkPos, ChunkPos, LightBounds) {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let center = ChunkPos { x: 0, z: 0 };
        let other = ChunkPos { x: 5, z: 5 };
        for position in [center, other] {
            world.chunks.insert(
                position,
                Arc::new(Chunk {
                    position,
                    status: Some("minecraft:full".into()),
                    block_light_correct: correct,
                    sections: BTreeMap::from([(
                        0,
                        Arc::new(Section {
                            blocks: Some(Box::new([air; BLOCK_COUNT])),
                            biomes: None,
                            block_light: None,
                            sky_light: None,
                        }),
                    )]),
                }),
            );
        }
        (world, center, other, LightBounds::new(0, 16).unwrap())
    }

    fn snapshot(center: ChunkPos, missing: ChunkPos) -> VisibleLightSnapshot {
        let mut result = VisibleLightSnapshot::new(true, true);
        let mut sky = [0x11; LIGHT_BYTES];
        sky[..LIGHT_BYTES / 16].fill(0xa5);
        result.insert_complete_column(
            center,
            VisibleLightColumn::new(
                BTreeMap::from([(0, Arc::new([0x43; LIGHT_BYTES]))]),
                BTreeMap::from([(1, Arc::new(sky))]),
            ),
        );
        result.insert_complete_column(missing, VisibleLightColumn::default());
        result
    }

    #[test]
    fn publishes_visible_light_without_changing_older_snapshots() {
        let (mut world, center, other, bounds) = fixture(false);
        let light = snapshot(center, ChunkPos { x: 1, z: 0 });
        let old = world.clone();
        let original = Arc::clone(&world.chunks[&center]);
        let unchanged = Arc::clone(&world.chunks[&other]);
        let patch = WorldLightPatch::prepare(
            &world,
            None,
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        assert_eq!(patch.apply(&mut world), Some(BTreeSet::from([center])));
        assert!(!Arc::ptr_eq(&original, &world.chunks[&center]));
        assert!(Arc::ptr_eq(&unchanged, &world.chunks[&other]));
        assert!(!world.chunks[&center].block_light_correct);
        assert_eq!(old.light(0, 0, 0, false), None);
        for y in [-16, -1, 0, 15, 16, 17, 31] {
            for (x, z) in [(0, 0), (8, 9), (15, 15)] {
                assert_eq!(world.light(x, y, z, false), light.block_light([x, y, z]));
                assert_eq!(world.light(x, y, z, true), light.sky_light([x, y, z]));
            }
        }
        let unchanged_center = Arc::clone(&world.chunks[&center]);
        let previous_world = world.clone();
        let again = WorldLightPatch::prepare(
            &world,
            Some((
                &previous_world,
                &light,
                bounds,
                DisabledLightChannels::Preserve,
            )),
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        assert_eq!(again.apply(&mut world), Some(BTreeSet::new()));
        assert!(Arc::ptr_eq(&unchanged_center, &world.chunks[&center]));
    }

    #[test]
    fn rejects_covered_edits_arrivals_and_unloads_without_partial_changes() {
        for change in 0..3 {
            let (mut world, center, _, bounds) = fixture(true);
            let missing = ChunkPos { x: 1, z: 0 };
            let light = snapshot(center, missing);
            let patch = WorldLightPatch::prepare(
                &world,
                None,
                &light,
                bounds,
                DisabledLightChannels::Preserve,
            )
            .unwrap();
            match change {
                0 => {
                    Arc::make_mut(world.chunks.get_mut(&center).unwrap()).status =
                        Some("minecraft:terrain".into());
                }
                1 => {
                    let mut arrived = (*world.chunks[&center]).clone();
                    arrived.position = missing;
                    world.chunks.insert(missing, Arc::new(arrived));
                }
                _ => {
                    world.chunks.remove(&center);
                }
            }
            let before = world.chunks.clone();
            assert_eq!(patch.apply(&mut world), None);
            assert_eq!(world.chunks.len(), before.len());
            for (position, chunk) in before {
                assert!(Arc::ptr_eq(&chunk, &world.chunks[&position]));
            }
        }
    }

    #[test]
    fn keeps_uncovered_chunks_and_disabled_channels_intact() {
        let (mut world, center, other, bounds) = fixture(true);
        let section = Arc::make_mut(
            Arc::make_mut(world.chunks.get_mut(&center).unwrap())
                .sections
                .get_mut(&0)
                .unwrap(),
        );
        section.sky_light = Some(Box::new([0x66; LIGHT_BYTES]));
        let mut light = VisibleLightSnapshot::new(true, false);
        light.insert_complete_column(
            center,
            VisibleLightColumn::new(
                BTreeMap::from([(0, Arc::new([0x22; LIGHT_BYTES]))]),
                BTreeMap::new(),
            ),
        );
        let patch = WorldLightPatch::prepare(
            &world,
            None,
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        Arc::make_mut(world.chunks.get_mut(&other).unwrap()).status =
            Some("minecraft:terrain".into());
        let other_after_edit = Arc::clone(&world.chunks[&other]);
        assert_eq!(patch.apply(&mut world), Some(BTreeSet::from([center])));
        assert!(Arc::ptr_eq(&other_after_edit, &world.chunks[&other]));
        assert_eq!(world.light(0, 0, 0, false), Some(2));
        assert_eq!(world.light(0, -1, 0, false), Some(0));
        assert_eq!(world.light(0, 0, 0, true), Some(6));
        assert!(world.chunks[&center].block_light_correct);

        let previous_world = world.clone();
        let zero = WorldLightPatch::prepare(
            &world,
            Some((
                &previous_world,
                &light,
                bounds,
                DisabledLightChannels::Preserve,
            )),
            &light,
            bounds,
            DisabledLightChannels::Zero,
        )
        .unwrap();
        assert_eq!(zero.apply(&mut world), Some(BTreeSet::from([center])));
        assert_eq!(world.light(0, 0, 0, true), Some(0));
        assert_eq!(previous_world.light(0, 0, 0, true), Some(6));
    }

    #[test]
    fn a_changed_chunk_is_rechecked_even_when_engine_layers_are_unchanged() {
        let (mut world, center, _, bounds) = fixture(true);
        let light = snapshot(center, ChunkPos { x: 1, z: 0 });
        WorldLightPatch::prepare(
            &world,
            None,
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap()
        .apply(&mut world)
        .unwrap();
        let previous_world = world.clone();
        let chunk = Arc::make_mut(world.chunks.get_mut(&center).unwrap());
        let section = Arc::make_mut(chunk.sections.get_mut(&0).unwrap());
        section.block_light.as_mut().unwrap()[0] = 0;
        assert_eq!(world.light(0, 0, 0, false), Some(0));
        let patch = WorldLightPatch::prepare(
            &world,
            Some((
                &previous_world,
                &light,
                bounds,
                DisabledLightChannels::Preserve,
            )),
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        assert_eq!(patch.apply(&mut world), Some(BTreeSet::from([center])));
        assert_eq!(world.light(0, 0, 0, false), Some(3));
        assert_eq!(previous_world.light(0, 0, 0, false), Some(3));
    }

    #[test]
    fn arrival_in_a_formerly_covered_column_invalidates_the_patch() {
        let (mut world, center, _, bounds) = fixture(true);
        let missing = ChunkPos { x: 1, z: 0 };
        let old_light = snapshot(center, missing);
        WorldLightPatch::prepare(
            &world,
            None,
            &old_light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap()
        .apply(&mut world)
        .unwrap();
        let previous_world = world.clone();
        let mut next = VisibleLightSnapshot::new(true, true);
        next.insert_complete_column(center, old_light.complete_column(center).unwrap());
        let patch = WorldLightPatch::prepare(
            &world,
            Some((
                &previous_world,
                &old_light,
                bounds,
                DisabledLightChannels::Preserve,
            )),
            &next,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        let mut arrived = (*world.chunks[&center]).clone();
        arrived.position = missing;
        world.chunks.insert(missing, Arc::new(arrived));
        let before = Arc::clone(&world.chunks[&center]);
        assert_eq!(patch.apply(&mut world), None);
        assert!(Arc::ptr_eq(&before, &world.chunks[&center]));
    }

    #[test]
    fn changed_height_bounds_do_not_reuse_an_incomplete_projection() {
        let (mut world, center, _, old_bounds) = fixture(true);
        let light = snapshot(center, ChunkPos { x: 1, z: 0 });
        WorldLightPatch::prepare(
            &world,
            None,
            &light,
            old_bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap()
        .apply(&mut world)
        .unwrap();
        assert_eq!(world.light(0, 32, 0, false), None);
        let previous_world = world.clone();
        let bounds = LightBounds::new(0, 32).unwrap();
        let patch = WorldLightPatch::prepare(
            &world,
            Some((
                &previous_world,
                &light,
                old_bounds,
                DisabledLightChannels::Preserve,
            )),
            &light,
            bounds,
            DisabledLightChannels::Preserve,
        )
        .unwrap();
        assert_eq!(patch.apply(&mut world), Some(BTreeSet::from([center])));
        assert_eq!(world.light(0, 32, 0, false), Some(0));
        assert_eq!(world.light(0, 32, 0, true), Some(15));
        assert_eq!(previous_world.light(0, 32, 0, false), None);
    }
}
