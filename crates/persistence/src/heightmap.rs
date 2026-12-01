//! Rebuild known 26.3 heightmaps in memory with caller-supplied block semantics.
//!
//! The caller must resolve air, fluid and both motion tags from the same block
//! registry and active data packs as the world. This is not a world-save path.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::{
    nbt::{NamedTag, Tag},
    palette::{self, BlockPalette, BlockState},
};

/// Bounds of a dimension in blocks; `max_y` is exclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeightBounds {
    pub min_y: i32,
    pub max_y: i32,
}

impl HeightBounds {
    fn height(self) -> Result<u32> {
        ensure!(
            self.min_y.rem_euclid(16) == 0
                && self.max_y.rem_euclid(16) == 0
                && self.min_y >= i32::from(i8::MIN) * 16
                && self.max_y <= (i32::from(i8::MAX) + 1) * 16
                && self.min_y < self.max_y,
            "unsupported dimension height bounds"
        );
        Ok((self.max_y - self.min_y) as u32)
    }
}

/// The predicates used by Java 26.3, after resolving the active data packs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockHeightFlags {
    pub is_air: bool,
    pub blocks_motion: bool,
    pub blocks_motion_no_leaves: bool,
    pub has_fluid: bool,
}

/// The three saved heightmaps consulted by the shared-spawn search. Values are
/// kept as saved, including stale values: Java copies a correctly sized map
/// without checking it against the blocks. A missing map must be primed from
/// the chunk before it can be used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpawnHeightmaps {
    min_y: i32,
    max_y: i32,
    maps: [Option<Box<[u32; 256]>>; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpawnHeightmapKind {
    MotionBlocking,
    WorldSurface,
    OceanFloor,
}

impl SpawnHeightmapKind {
    fn index(self) -> usize {
        match self {
            Self::MotionBlocking => 0,
            Self::WorldSurface => 1,
            Self::OceanFloor => 2,
        }
    }
}

impl SpawnHeightmaps {
    /// A set of not-yet-primed maps for an in-memory generated chunk.
    pub fn unprimed(bounds: HeightBounds) -> Result<Self> {
        bounds.height()?;
        Ok(Self {
            min_y: bounds.min_y,
            max_y: bounds.max_y,
            maps: [None, None, None],
        })
    }

    /// Import already-primed first-available Y values without recomputing them
    /// from blocks. This preserves Java's potentially stale generation maps.
    pub fn from_first_available(
        bounds: HeightBounds,
        motion_blocking: &[i32; 256],
        world_surface: &[i32; 256],
        ocean_floor: &[i32; 256],
    ) -> Result<Self> {
        Self::from_optional_first_available(
            bounds,
            Some(motion_blocking),
            Some(world_surface),
            Some(ocean_floor),
        )
    }

    /// Preserve individually primed maps without fabricating missing maps.
    pub fn from_optional_first_available(
        bounds: HeightBounds,
        motion_blocking: Option<&[i32; 256]>,
        world_surface: Option<&[i32; 256]>,
        ocean_floor: Option<&[i32; 256]>,
    ) -> Result<Self> {
        bounds.height()?;
        let mut maps = [None, None, None];
        for (target, source) in maps
            .iter_mut()
            .zip([motion_blocking, world_surface, ocean_floor])
        {
            let Some(source) = source else { continue };
            let mut values = Box::new([0u32; 256]);
            for (output, &height) in values.iter_mut().zip(source.iter()) {
                ensure!(
                    (bounds.min_y..=bounds.max_y).contains(&height),
                    "generated heightmap value is out of bounds"
                );
                *output = (height - bounds.min_y) as u32;
            }
            *target = Some(values);
        }
        Ok(Self {
            min_y: bounds.min_y,
            max_y: bounds.max_y,
            maps,
        })
    }

    /// Read the on-disk maps, without changing the source document. Java
    /// rebuilds absent maps and arrays whose length is wrong; callers must do
    /// the same instead of interpreting them as zero-height columns.
    pub fn read(document: &NamedTag, bounds: HeightBounds) -> Result<Self> {
        let height = bounds.height()?;
        let parent = unique(&document.value, "Heightmaps")?;
        let parent = parent.filter(|value| matches!(value, Tag::Compound(_)));
        let mut maps = [None, None, None];
        let bits = 32 - height.leading_zeros();
        let per_word = 64 / bits as usize;
        let length = 256usize.div_ceil(per_word);
        let mask = (1u64 << bits) - 1;
        for (index, name) in ["MOTION_BLOCKING", "WORLD_SURFACE", "OCEAN_FLOOR"]
            .into_iter()
            .enumerate()
        {
            let Some(parent) = parent else { continue };
            let Some(Tag::LongArray(raw)) = unique(parent, name)? else {
                continue;
            };
            if raw.len() != length {
                continue;
            }
            let mut values = Box::new([0u32; 256]);
            for (column, value) in values.iter_mut().enumerate() {
                *value = (((raw[column / per_word] as u64)
                    >> ((column % per_word) * bits as usize))
                    & mask) as u32;
            }
            maps[index] = Some(values);
        }
        Ok(Self {
            min_y: bounds.min_y,
            max_y: bounds.max_y,
            maps,
        })
    }

    pub fn bounds(&self) -> HeightBounds {
        HeightBounds {
            min_y: self.min_y,
            max_y: self.max_y,
        }
    }

    pub fn is_complete(&self) -> bool {
        self.maps.iter().all(Option::is_some)
    }

    /// Java's highest matching Y. Coordinates are the low four bits, so the
    /// same method handles negative world coordinates and chunk-local values.
    pub fn highest(&self, kind: SpawnHeightmapKind, x: i32, z: i32) -> Option<i32> {
        let column = x.rem_euclid(16) as usize + z.rem_euclid(16) as usize * 16;
        self.maps[kind.index()]
            .as_ref()
            .map(|values| self.min_y + values[column] as i32 - 1)
    }

    /// Prime only missing maps with the same top-down predicates as Java.
    /// The callback receives chunk-local X/Z and must describe the original
    /// blocks before edits. On an incomplete query no partial maps are stored.
    pub fn prime_missing(
        &mut self,
        block: impl FnMut(i32, i32, i32) -> Result<BlockHeightFlags>,
    ) -> Result<()> {
        self.prime_missing_through(self.max_y - 1, block)
    }

    /// `top` may omit only cells already known to be air. This allows the
    /// chunk loader to skip empty upper sections when Java primes a map.
    pub fn prime_missing_through(
        &mut self,
        top: i32,
        mut block: impl FnMut(i32, i32, i32) -> Result<BlockHeightFlags>,
    ) -> Result<()> {
        if self.is_complete() {
            return Ok(());
        }
        ensure!(
            top >= self.min_y - 1 && top < self.max_y,
            "heightmap priming top is out of range"
        );
        let mut primed: [Option<Box<[u32; 256]>>; 3] =
            std::array::from_fn(|index| self.maps[index].is_none().then(|| Box::new([0; 256])));
        for z in 0..16i32 {
            for x in 0..16i32 {
                let column = (x + z * 16) as usize;
                let mut pending = primed.iter().filter(|map| map.is_some()).count();
                for y in (self.min_y..=top).rev() {
                    let flags = block(x, y, z)?;
                    // Java's priming pass skips air even if a data pack has
                    // placed it in a motion tag.
                    if flags.is_air {
                        continue;
                    }
                    let matches = spawn_predicates(flags);
                    for index in 0..3 {
                        if matches[index]
                            && let Some(map) = &mut primed[index]
                            && map[column] == 0
                        {
                            map[column] = (y + 1 - self.min_y) as u32;
                            pending -= 1;
                        }
                    }
                    if pending == 0 {
                        break;
                    }
                }
            }
        }
        for (target, new) in self.maps.iter_mut().zip(primed) {
            if new.is_some() {
                *target = new;
            }
        }
        Ok(())
    }

    /// Update one column after a block change. Existing saved values are not
    /// rebuilt: Java updates even a stale heightmap incrementally. All three
    /// maps must already be present, and a failed block query changes nothing.
    pub fn update_after_change(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        new_block: BlockHeightFlags,
        mut block: impl FnMut(i32, i32, i32) -> Result<BlockHeightFlags>,
    ) -> Result<()> {
        ensure!(
            y >= self.min_y && y < self.max_y,
            "heightmap edit lies outside the dimension"
        );
        let x = x.rem_euclid(16);
        let z = z.rem_euclid(16);
        let column = (x + z * 16) as usize;
        let mut updated = [0; 3];
        let new_matches = spawn_predicates(new_block);
        for index in 0..3 {
            let values = self.maps[index]
                .as_ref()
                .context("spawn heightmap must be primed before an edit")?;
            let mut value = values[column];
            let first_available = self.min_y + value as i32;
            if y > first_available - 2 {
                if new_matches[index] && y >= first_available {
                    value = (y + 1 - self.min_y) as u32;
                } else if !new_matches[index] && y == first_available - 1 {
                    value = 0;
                    for below in (self.min_y..y).rev() {
                        if spawn_predicates(block(x, below, z)?)[index] {
                            value = (below + 1 - self.min_y) as u32;
                            break;
                        }
                    }
                }
            }
            updated[index] = value;
        }
        for (map, value) in self.maps.iter_mut().zip(updated) {
            map.as_mut().expect("all maps were checked")[column] = value;
        }
        Ok(())
    }
}

fn spawn_predicates(flags: BlockHeightFlags) -> [bool; 3] {
    [
        flags.blocks_motion || flags.has_fluid,
        !flags.is_air,
        flags.blocks_motion,
    ]
}

impl BlockHeightFlags {
    fn mask(self) -> Result<u8> {
        // Java's priming pass skips AIR before applying motion-tag predicates.
        // Air in a motion tag makes priming and incremental updates differ.
        ensure!(
            !self.is_air || !(self.blocks_motion || self.blocks_motion_no_leaves || self.has_fluid),
            "air with motion or fluid flags cannot be rebuilt safely"
        );
        Ok(u8::from(!self.is_air)
            | (u8::from(self.blocks_motion) << 1)
            | (u8::from(self.blocks_motion || self.has_fluid) << 2)
            | (u8::from(self.blocks_motion_no_leaves || self.has_fluid) << 3))
    }
}

const KINDS: [(&str, usize); 6] = [
    ("WORLD_SURFACE", 0),
    ("OCEAN_FLOOR", 1),
    ("MOTION_BLOCKING", 2),
    ("MOTION_BLOCKING_NO_LEAVES", 3),
    ("WORLD_SURFACE_WG", 0),
    ("OCEAN_FLOOR_WG", 1),
];

type StateKey = (Vec<u16>, Vec<(Vec<u16>, Vec<u16>)>);
type Columns = [[u32; 256]; 4];

fn state_key(state: &BlockState) -> StateKey {
    let mut properties: Vec<_> = state
        .properties
        .iter()
        .map(|(name, value)| (name.0.clone(), value.0.clone()))
        .collect();
    properties.sort();
    (state.name.0.clone(), properties)
}

struct Section {
    y: i32,
    blocks: BlockPalette,
    masks: Vec<u8>,
}

fn calculate(
    document: &NamedTag,
    bounds: HeightBounds,
    classify: &mut impl FnMut(&BlockState) -> Result<BlockHeightFlags>,
    cache: &mut BTreeMap<StateKey, u8>,
) -> Result<Columns> {
    let mut sections = Vec::new();
    for section in palette::decode_sections(&document.value)? {
        let y = i32::from(section.y) * 16;
        let Some(blocks) = section.blocks else {
            continue;
        };
        ensure!(
            y >= bounds.min_y && y < bounds.max_y,
            "block section {y} is outside dimension bounds"
        );
        // Check even unused and fully buried palette entries before creating a
        // draft; a later scan may stop once all four heights have been found.
        let masks = blocks
            .states
            .iter()
            .map(|state| {
                let key = state_key(state);
                if let Some(mask) = cache.get(&key) {
                    Ok(*mask)
                } else {
                    let mask = classify(state)?.mask()?;
                    cache.insert(key, mask);
                    Ok(mask)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        sections.push(Section { y, blocks, masks });
    }
    sections.sort_by_key(|section| section.y);
    let mut result = [[0u32; 256]; 4];
    for z in 0..16usize {
        for x in 0..16usize {
            let column = x + z * 16;
            let mut remaining = 0b1111u8;
            for section in sections.iter().rev() {
                for local_y in (0..16usize).rev() {
                    let index = x + z * 16 + local_y * 256;
                    let palette_index = section.blocks.indices[index] as usize;
                    let mask = section.masks[palette_index];
                    let found = remaining & mask;
                    if found != 0 {
                        let offset = (section.y + local_y as i32 + 1 - bounds.min_y) as u32;
                        for (kind, values) in result.iter_mut().enumerate() {
                            if found & (1 << kind) != 0 {
                                values[column] = offset;
                            }
                        }
                        remaining &= !found;
                        if remaining == 0 {
                            break;
                        }
                    }
                }
                if remaining == 0 {
                    break;
                }
            }
        }
    }
    Ok(result)
}

fn unique<'a>(parent: &'a Tag, name: &str) -> Result<Option<&'a Tag>> {
    let Tag::Compound(entries) = parent else {
        bail!("{name} parent is not a compound");
    };
    let mut matching = entries.iter().filter(|(key, _)| key.matches(name));
    let result = matching.next().map(|(_, value)| value);
    ensure!(matching.next().is_none(), "duplicate {name} fields");
    Ok(result)
}

fn raw_values(raw: &[i64], height: u32) -> Result<[u32; 256]> {
    let bits = 32 - height.leading_zeros();
    let per_word = 64 / bits as usize;
    ensure!(
        raw.len() == 256usize.div_ceil(per_word),
        "heightmap has an invalid long-array length"
    );
    let mask = (1u64 << bits) - 1;
    let mut values = [0u32; 256];
    for (i, value) in values.iter_mut().enumerate() {
        *value = (((raw[i / per_word] as u64) >> ((i % per_word) * bits as usize)) & mask) as u32;
        ensure!(
            *value <= height,
            "heightmap value is outside dimension bounds"
        );
    }
    Ok(values)
}

fn encode(values: &[u32; 256], height: u32, original: Option<&[i64]>) -> Result<Vec<i64>> {
    let bits = 32 - height.leading_zeros();
    let per_word = 64 / bits as usize;
    let length = 256usize.div_ceil(per_word);
    let mut words = match original {
        Some(raw) => {
            raw_values(raw, height)?;
            raw.to_vec()
        }
        None => vec![0; length],
    };
    let mask = (1u64 << bits) - 1;
    for (i, value) in values.iter().enumerate() {
        ensure!(*value <= height, "computed height exceeds dimension bounds");
        let shift = (i % per_word) * bits as usize;
        let word = words[i / per_word] as u64;
        words[i / per_word] = ((word & !(mask << shift)) | (u64::from(*value) << shift)) as i64;
    }
    Ok(words)
}

/// Generation's existing first-available Y values, including values made
/// stale by direct section writes. A missing map has not yet been primed.
#[derive(Default)]
pub struct GeneratedHeightmaps<'a> {
    pub world_surface: Option<&'a [i32; 256]>,
    pub ocean_floor: Option<&'a [i32; 256]>,
    pub motion_blocking: Option<&'a [i32; 256]>,
    pub motion_blocking_no_leaves: Option<&'a [i32; 256]>,
    pub world_surface_wg: Option<&'a [i32; 256]>,
    pub ocean_floor_wg: Option<&'a [i32; 256]>,
}

/// The six heightmap kinds stored by 26.3 during chunk generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum SavedGenerationHeightmapKind {
    WorldSurface,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
    WorldSurfaceWorldgen,
    OceanFloorWorldgen,
}

/// Stored first-available heights. Missing or incorrectly sized arrays stay
/// absent, while correctly sized values are retained even when stale.
pub struct SavedGenerationHeightmaps {
    min_y: i32,
    max_y: i32,
    maps: [Option<Box<[u32; 256]>>; 6],
}

impl SavedGenerationHeightmaps {
    pub fn read(document: &NamedTag, bounds: HeightBounds) -> Result<Self> {
        let height = bounds.height()?;
        let parent = unique(&document.value, "Heightmaps")?;
        let parent = parent.filter(|value| matches!(value, Tag::Compound(_)));
        let mut maps = std::array::from_fn(|_| None);
        let bits = 32 - height.leading_zeros();
        let per_word = 64 / bits as usize;
        let expected = 256usize.div_ceil(per_word);
        let mask = (1u64 << bits) - 1;
        for (index, (name, _)) in KINDS.iter().enumerate() {
            let Some(parent) = parent else { continue };
            let Some(Tag::LongArray(words)) = unique(parent, name)? else {
                continue;
            };
            if words.len() != expected {
                continue;
            }
            let mut values = Box::new([0u32; 256]);
            for (column, value) in values.iter_mut().enumerate() {
                *value = (((words[column / per_word] as u64)
                    >> ((column % per_word) * bits as usize))
                    & mask) as u32;
            }
            maps[index] = Some(values);
        }
        Ok(Self {
            min_y: bounds.min_y,
            max_y: bounds.max_y,
            maps,
        })
    }

    /// Bounds used to decode the stored packed values.
    pub fn bounds(&self) -> HeightBounds {
        HeightBounds {
            min_y: self.min_y,
            max_y: self.max_y,
        }
    }

    /// Return the stored first-available Y, or None if the map needs priming.
    pub fn first_available(
        &self,
        kind: SavedGenerationHeightmapKind,
        x: i32,
        z: i32,
    ) -> Option<i32> {
        let column = (x.rem_euclid(16) + z.rem_euclid(16) * 16) as usize;
        self.maps[kind as usize]
            .as_ref()
            .map(|values| self.min_y + values[column] as i32)
    }
}

/// Encode only the heightmaps that exist, as SerializableChunkData.copyOf
/// does for a protochunk. This is a component of a future chunk save.
pub fn encode_generated_heightmaps(
    bounds: HeightBounds,
    maps: &GeneratedHeightmaps<'_>,
) -> Result<Tag> {
    let height = bounds.height()?;
    let entries = [
        ("WORLD_SURFACE", maps.world_surface),
        ("OCEAN_FLOOR", maps.ocean_floor),
        ("MOTION_BLOCKING", maps.motion_blocking),
        ("MOTION_BLOCKING_NO_LEAVES", maps.motion_blocking_no_leaves),
        ("WORLD_SURFACE_WG", maps.world_surface_wg),
        ("OCEAN_FLOOR_WG", maps.ocean_floor_wg),
    ];
    let mut output = Vec::new();
    for (name, values) in entries {
        let Some(values) = values else { continue };
        let mut relative = [0u32; 256];
        for (dst, &value) in relative.iter_mut().zip(values) {
            ensure!(
                (bounds.min_y..=bounds.max_y).contains(&value),
                "{name} height is outside dimension bounds"
            );
            *dst = (value - bounds.min_y) as u32;
        }
        output.push((
            name.into(),
            Tag::LongArray(encode(&relative, height, None)?),
        ));
    }
    Ok(Tag::Compound(output))
}

/// Heightmaps immediately after Java constructs a LevelChunk from a
/// ProtoChunk. Final maps absent from the source start at the minimum height;
/// world-generation maps are not copied. This does not run postprocessing or
/// authorize saving the chunk.
pub fn generated_full_heightmaps(bounds: HeightBounds, source: &Tag) -> Result<Tag> {
    use std::collections::BTreeSet;
    let height = bounds.height()?;
    let Tag::Compound(entries) = source else {
        bail!("generated heightmaps must be a compound")
    };
    let names = [
        "WORLD_SURFACE",
        "OCEAN_FLOOR",
        "MOTION_BLOCKING",
        "MOTION_BLOCKING_NO_LEAVES",
        "WORLD_SURFACE_WG",
        "OCEAN_FLOOR_WG",
    ];
    let mut seen = BTreeSet::new();
    for (name, value) in entries {
        let index = names
            .iter()
            .position(|candidate| name.matches(candidate))
            .context("unknown generated heightmap")?;
        ensure!(seen.insert(index), "duplicate generated heightmap");
        let Tag::LongArray(values) = value else {
            bail!("generated heightmap is not a long array")
        };
        raw_values(values, height)?;
    }
    let empty = encode(&[0; 256], height, None)?;
    let mut result = Vec::with_capacity(4);
    for name in &names[..4] {
        let map = entries
            .iter()
            .find(|(key, _)| key.matches(name))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| Tag::LongArray(empty.clone()));
        result.push(((*name).into(), map));
    }
    Ok(Tag::Compound(result))
}

/// The four maps copied into a newly converted LevelChunk. Raw padding bits
/// are retained, and existing (possibly stale) heights are never re-primed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FullHeightmaps {
    bounds: HeightBounds,
    values: [Box<[u32; 256]>; 4],
    raw: [Vec<i64>; 4],
}

const FULL_NAMES: [&str; 4] = [
    "WORLD_SURFACE",
    "OCEAN_FLOOR",
    "MOTION_BLOCKING",
    "MOTION_BLOCKING_NO_LEAVES",
];

fn full_predicates(flags: BlockHeightFlags) -> [bool; 4] {
    [
        !flags.is_air,
        flags.blocks_motion,
        flags.blocks_motion || flags.has_fluid,
        flags.blocks_motion_no_leaves || flags.has_fluid,
    ]
}

impl FullHeightmaps {
    /// Build bounds shared by all four copied FULL maps.
    pub fn bounds(&self) -> HeightBounds {
        self.bounds
    }

    /// First available Y for each FULL map, in the order WORLD_SURFACE,
    /// OCEAN_FLOOR, MOTION_BLOCKING, and MOTION_BLOCKING_NO_LEAVES.
    pub fn first_available_heights(&self, x: i32, z: i32) -> [i32; 4] {
        let column = (x.rem_euclid(16) + z.rem_euclid(16) * 16) as usize;
        std::array::from_fn(|kind| self.bounds.min_y + self.values[kind][column] as i32)
    }

    /// Replace the four current maps without changing saved padding bits.
    /// Invalid heights leave every map unchanged.
    pub fn replace_first_available(&mut self, heights: &[[i32; 256]; 4]) -> Result<()> {
        ensure!(
            heights
                .iter()
                .flatten()
                .all(|value| (self.bounds.min_y..=self.bounds.max_y).contains(value)),
            "FULL heightmap value is outside its bounds"
        );
        for (target, source) in self.values.iter_mut().zip(heights) {
            for (target, &height) in target.iter_mut().zip(source) {
                *target = (height - self.bounds.min_y) as u32;
            }
        }
        Ok(())
    }

    /// First available Y for the final map used by the initial bonus chest.
    pub fn motion_blocking_no_leaves(&self, x: i32, z: i32) -> i32 {
        let column = (x.rem_euclid(16) + z.rem_euclid(16) * 16) as usize;
        self.bounds.min_y + self.values[3][column] as i32
    }

    /// Read the exact four maps output by `generated_full_heightmaps`.
    pub fn from_converted(bounds: HeightBounds, source: &Tag) -> Result<Self> {
        let height = bounds.height()?;
        let Tag::Compound(entries) = source else {
            bail!("FULL heightmaps must be a compound")
        };
        ensure!(
            entries.len() == FULL_NAMES.len(),
            "FULL heightmaps must contain four maps"
        );
        let mut values = std::array::from_fn(|_| Box::new([0; 256]));
        let mut raw: [Vec<i64>; 4] = std::array::from_fn(|_| Vec::new());
        for (index, name) in FULL_NAMES.iter().enumerate() {
            let Some(Tag::LongArray(words)) = unique(source, name)? else {
                bail!("FULL heightmap {name} is missing or invalid")
            };
            values[index] = Box::new(raw_values(words, height)?);
            raw[index] = words.clone();
        }
        Ok(Self {
            bounds,
            values,
            raw,
        })
    }

    /// Copy the three FULL maps consulted by spawn searches without priming
    /// them again. The converted maps may deliberately contain stale heights.
    pub fn spawn_heightmaps(&self) -> SpawnHeightmaps {
        SpawnHeightmaps {
            min_y: self.bounds.min_y,
            max_y: self.bounds.max_y,
            maps: [
                Some(self.values[2].clone()),
                Some(self.values[0].clone()),
                Some(self.values[1].clone()),
            ],
        }
    }

    /// Apply Java's incremental update after the block has changed. Reads
    /// below the edit are shared by maps, and an error leaves all maps intact.
    /// The callback must read one unchanged world without observable effects.
    pub fn update_after_change(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        new_block: BlockHeightFlags,
        mut block: impl FnMut(i32, i32, i32) -> Result<BlockHeightFlags>,
    ) -> Result<()> {
        ensure!(
            (self.bounds.min_y..self.bounds.max_y).contains(&y),
            "heightmap edit lies outside the dimension"
        );
        let x = x.rem_euclid(16);
        let z = z.rem_euclid(16);
        let column = (x + z * 16) as usize;
        let matches = full_predicates(new_block);
        let mut updated: [u32; 4] = std::array::from_fn(|kind| self.values[kind][column]);
        let mut pending = 0u8;
        for kind in 0..4 {
            let first = self.bounds.min_y + updated[kind] as i32;
            if y <= first - 2 {
                continue;
            }
            if matches[kind] && y >= first {
                updated[kind] = (y + 1 - self.bounds.min_y) as u32;
            } else if !matches[kind] && y == first - 1 {
                updated[kind] = 0;
                pending |= 1 << kind;
            }
        }
        if pending != 0 {
            for below in (self.bounds.min_y..y).rev() {
                let matches = full_predicates(block(x, below, z)?);
                for kind in 0..4 {
                    if pending & (1 << kind) != 0 && matches[kind] {
                        updated[kind] = (below + 1 - self.bounds.min_y) as u32;
                        pending &= !(1 << kind);
                    }
                }
                if pending == 0 {
                    break;
                }
            }
        }
        for (map, value) in self.values.iter_mut().zip(updated) {
            map[column] = value;
        }
        Ok(())
    }

    pub fn to_tag(&self) -> Result<Tag> {
        let height = self.bounds.height()?;
        let mut entries = Vec::with_capacity(4);
        for (index, name) in FULL_NAMES.iter().enumerate() {
            entries.push((
                (*name).into(),
                Tag::LongArray(encode(&self.values[index], height, Some(&self.raw[index]))?),
            ));
        }
        Ok(Tag::Compound(entries))
    }
}

/// Rebuild a draft while verifying any original known heightmaps against its
/// original blocks. Unknown NBT and unused bits are retained byte-for-byte.
pub(crate) fn rebuild(
    original: &NamedTag,
    draft: &NamedTag,
    bounds: HeightBounds,
    trusted_existing: bool,
    mut classify: impl FnMut(&BlockState) -> Result<BlockHeightFlags>,
) -> Result<NamedTag> {
    let height = bounds.height()?;
    let source = unique(&original.value, "Heightmaps")?;
    let current = unique(&draft.value, "Heightmaps")?;
    let encoded = |tag: &Tag| {
        crate::nbt::write(&NamedTag {
            name: "".into(),
            value: tag.clone(),
        })
    };
    ensure!(
        trusted_existing
            || match (source, current) {
                (None, None) => true,
                (Some(a), Some(b)) => encoded(a)? == encoded(b)?,
                _ => false,
            },
        "heightmaps changed outside the draft"
    );
    let mut maps = match source {
        None => Tag::Compound(Vec::new()),
        Some(Tag::Compound(entries)) => Tag::Compound(entries.clone()),
        Some(_) => bail!("Heightmaps is not a compound"),
    };
    let air = BlockState {
        name: "minecraft:air".into(),
        properties: Vec::new(),
    };
    let air_flags = classify(&air)?;
    ensure!(air_flags.is_air, "default air was not classified as air");
    air_flags.mask()?;
    let mut cache = BTreeMap::from([(state_key(&air), 0)]);
    let baseline = calculate(original, bounds, &mut classify, &mut cache)?;
    let updated = calculate(draft, bounds, &mut classify, &mut cache)?;
    for (index, (name, predicate)) in KINDS.into_iter().enumerate() {
        let existing = unique(&maps, name)?;
        // The world-generation maps are retained only when already present.
        if index >= 4 && existing.is_none() {
            continue;
        }
        let raw = match existing {
            Some(Tag::LongArray(raw)) => {
                ensure!(
                    raw_values(raw, height)? == baseline[predicate],
                    "original {name} does not match source blocks"
                );
                Some(raw.clone())
            }
            None => None,
            _ => bail!("{name} is not a long array"),
        };
        let new = Tag::LongArray(encode(&updated[predicate], height, raw.as_deref())?);
        let Tag::Compound(entries) = &mut maps else {
            unreachable!()
        };
        if let Some((_, value)) = entries.iter_mut().find(|(key, _)| key.matches(name)) {
            *value = new;
        } else {
            entries.push((name.into(), new));
        }
    }
    let mut result = draft.clone();
    let Tag::Compound(entries) = &mut result.value else {
        bail!("chunk root is not a compound")
    };
    if let Some((_, value)) = entries
        .iter_mut()
        .find(|(key, _)| key.matches("Heightmaps"))
    {
        *value = maps;
    } else {
        entries.push(("Heightmaps".into(), maps));
    }
    crate::nbt::write(&result).context("cannot encode rebuilt heightmaps")?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        edit::{BlockChange, draft_chunk_blocks},
        nbt::TagType,
        world::ChunkPos,
    };

    #[test]
    fn generated_first_available_maps_preserve_values_and_validate_bounds() {
        let bounds = HeightBounds {
            min_y: -64,
            max_y: 320,
        };
        let mut motion = [-64; 256];
        let mut surface = [-64; 256];
        let mut ocean = [-64; 256];
        motion[255] = 64;
        surface[255] = 65;
        ocean[255] = 42;
        let maps =
            SpawnHeightmaps::from_first_available(bounds, &motion, &surface, &ocean).unwrap();
        assert!(maps.is_complete());
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, -1, -1),
            Some(63)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::WorldSurface, -1, -1),
            Some(64)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::OceanFloor, -1, -1),
            Some(41)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::OceanFloor, 0, 0),
            Some(-65)
        );
        surface[0] = 321;
        assert!(SpawnHeightmaps::from_first_available(bounds, &motion, &surface, &ocean).is_err());
        surface[0] = -65;
        assert!(SpawnHeightmaps::from_first_available(bounds, &motion, &surface, &ocean).is_err());
    }

    fn block(name: &str) -> BlockState {
        BlockState {
            name: name.into(),
            properties: Vec::new(),
        }
    }

    fn classify(state: &BlockState) -> Result<BlockHeightFlags> {
        let name = state.name.to_string_lossy();
        Ok(match name.as_str() {
            "minecraft:air" | "minecraft:cave_air" => BlockHeightFlags {
                is_air: true,
                blocks_motion: false,
                blocks_motion_no_leaves: false,
                has_fluid: false,
            },
            "minecraft:stone" => BlockHeightFlags {
                is_air: false,
                blocks_motion: true,
                blocks_motion_no_leaves: true,
                has_fluid: false,
            },
            "minecraft:oak_leaves" => BlockHeightFlags {
                is_air: false,
                blocks_motion: true,
                blocks_motion_no_leaves: false,
                has_fluid: false,
            },
            "minecraft:water" => BlockHeightFlags {
                is_air: false,
                blocks_motion: false,
                blocks_motion_no_leaves: false,
                has_fluid: true,
            },
            "minecraft:short_grass" => BlockHeightFlags {
                is_air: false,
                blocks_motion: false,
                blocks_motion_no_leaves: false,
                has_fluid: false,
            },
            _ => bail!("unknown block {name}"),
        })
    }

    fn section(y: i8, names: &[&str], entries: &[(usize, usize, usize, u32)]) -> Tag {
        let mut indices = vec![0; 4096];
        for &(x, y, z, value) in entries {
            indices[x + z * 16 + y * 256] = value;
        }
        let mut storage = vec![(
            "palette".into(),
            Tag::List {
                element_type: TagType::String,
                values: names
                    .iter()
                    .map(|name| Tag::String((*name).into()))
                    .collect(),
            },
        )];
        if let Some(data) = palette::encode_indices(names.len(), &indices, 4).unwrap() {
            storage.push(("data".into(), Tag::LongArray(data)));
        }
        Tag::Compound(vec![
            ("Y".into(), Tag::Byte(y)),
            ("block_states".into(), Tag::Compound(storage)),
        ])
    }

    fn source() -> NamedTag {
        NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("xPos".into(), Tag::Int(0)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                ("future".into(), Tag::String("retain".into())),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![
                            section(-1, &["minecraft:air", "minecraft:stone"], &[(0, 0, 0, 1)]),
                            section(
                                0,
                                &["minecraft:air", "minecraft:water", "minecraft:oak_leaves"],
                                &[(0, 0, 0, 1), (0, 15, 0, 2)],
                            ),
                            section(
                                1,
                                &["minecraft:air", "minecraft:short_grass"],
                                &[(0, 15, 0, 1)],
                            ),
                        ],
                    },
                ),
            ]),
        }
    }

    fn bounds() -> HeightBounds {
        HeightBounds {
            min_y: -16,
            max_y: 32,
        }
    }
    fn maps(document: &NamedTag, name: &str) -> [u32; 256] {
        let Tag::LongArray(raw) = document.value.get("Heightmaps").unwrap().get(name).unwrap()
        else {
            panic!("missing heightmap");
        };
        raw_values(raw, 48).unwrap()
    }
    fn changes() -> Vec<BlockChange> {
        vec![
            BlockChange {
                x: 0,
                y: 31,
                z: 0,
                expected: block("minecraft:short_grass"),
                replacement: block("minecraft:air"),
            },
            BlockChange {
                x: 0,
                y: 15,
                z: 0,
                expected: block("minecraft:oak_leaves"),
                replacement: block("minecraft:air"),
            },
            BlockChange {
                x: 1,
                y: -8,
                z: 2,
                expected: block("minecraft:air"),
                replacement: block("minecraft:stone"),
            },
        ]
    }
    fn map_entries(document: &mut NamedTag) -> &mut Vec<(crate::nbt::JavaString, Tag)> {
        let Tag::Compound(root) = &mut document.value else {
            unreachable!()
        };
        let Tag::Compound(entries) = &mut root
            .iter_mut()
            .find(|(key, _)| key.matches("Heightmaps"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        entries
    }

    #[test]
    fn heightmaps_follow_distinct_predicates_and_negative_world_bounds() {
        let source = source();
        let pos = ChunkPos { x: 0, z: 0 };
        let mut initial = draft_chunk_blocks(&source, pos, &[]).unwrap();
        initial.rebuild_heightmaps(bounds(), classify).unwrap();
        assert_eq!(maps(initial.document(), "WORLD_SURFACE")[0], 48);
        assert_eq!(maps(initial.document(), "OCEAN_FLOOR")[0], 32);
        assert_eq!(maps(initial.document(), "MOTION_BLOCKING")[0], 32);
        assert_eq!(maps(initial.document(), "MOTION_BLOCKING_NO_LEAVES")[0], 17);
        let mut original = initial.document().clone();
        let entries = map_entries(&mut original);
        let world = entries
            .iter()
            .find(|(name, _)| name.matches("WORLD_SURFACE"))
            .unwrap()
            .1
            .clone();
        entries.push(("WORLD_SURFACE_WG".into(), world));
        entries.push(("custom_map".into(), Tag::String("unknown".into())));
        let Tag::LongArray(raw) = &mut entries
            .iter_mut()
            .find(|(name, _)| name.matches("WORLD_SURFACE"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        raw[0] |= i64::MIN;
        let before = crate::nbt::write(&original).unwrap();
        let mut draft = draft_chunk_blocks(&original, pos, &changes()).unwrap();
        draft.rebuild_heightmaps(bounds(), classify).unwrap();
        assert!(draft.matches_source(&original).unwrap());
        let result = draft.document();
        assert_eq!(maps(result, "WORLD_SURFACE")[0], 17);
        assert_eq!(maps(result, "OCEAN_FLOOR")[0], 1);
        assert_eq!(maps(result, "MOTION_BLOCKING")[0], 17);
        assert_eq!(maps(result, "MOTION_BLOCKING_NO_LEAVES")[0], 17);
        assert_eq!(maps(result, "WORLD_SURFACE_WG")[0], 17);
        for name in [
            "WORLD_SURFACE",
            "OCEAN_FLOOR",
            "MOTION_BLOCKING",
            "MOTION_BLOCKING_NO_LEAVES",
        ] {
            assert_eq!(maps(result, name)[1 + 2 * 16], 9);
        }
        let Tag::LongArray(raw) = result
            .value
            .get("Heightmaps")
            .unwrap()
            .get("WORLD_SURFACE")
            .unwrap()
        else {
            unreachable!()
        };
        assert_ne!(raw[0] & i64::MIN, 0);
        assert_eq!(
            result.value.get("Heightmaps").unwrap().get("custom_map"),
            Some(&Tag::String("unknown".into()))
        );
        assert_eq!(crate::nbt::write(&original).unwrap(), before);
        let first = crate::nbt::write(result).unwrap();
        draft.rebuild_heightmaps(bounds(), classify).unwrap();
        assert_eq!(crate::nbt::write(draft.document()).unwrap(), first);
    }

    #[test]
    fn stale_or_unsupported_heightmaps_leave_the_draft_unchanged() {
        let pos = ChunkPos { x: 0, z: 0 };
        let mut initial = draft_chunk_blocks(&source(), pos, &[]).unwrap();
        initial.rebuild_heightmaps(bounds(), classify).unwrap();
        let mut stale = initial.document().clone();
        let entries = map_entries(&mut stale);
        let Tag::LongArray(raw) = &mut entries
            .iter_mut()
            .find(|(name, _)| name.matches("WORLD_SURFACE"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        raw[0] ^= 1;
        let mut draft = draft_chunk_blocks(&stale, pos, &changes()).unwrap();
        let before = crate::nbt::write(draft.document()).unwrap();
        assert!(draft.rebuild_heightmaps(bounds(), classify).is_err());
        assert_eq!(crate::nbt::write(draft.document()).unwrap(), before);
        let mut draft = draft_chunk_blocks(&source(), pos, &changes()).unwrap();
        let before = crate::nbt::write(draft.document()).unwrap();
        assert!(
            draft
                .rebuild_heightmaps(bounds(), |state| {
                    if state.name.matches("minecraft:water") {
                        bail!("unsupported fluid state");
                    }
                    classify(state)
                })
                .is_err()
        );
        assert_eq!(crate::nbt::write(draft.document()).unwrap(), before);
        assert!(
            draft
                .rebuild_heightmaps(
                    HeightBounds {
                        min_y: -15,
                        max_y: 32
                    },
                    classify
                )
                .is_err()
        );
        assert!(
            draft
                .rebuild_heightmaps(bounds(), |state| {
                    let mut flags = classify(state)?;
                    if state.name.matches("minecraft:air") {
                        flags.blocks_motion = true;
                    }
                    Ok(flags)
                })
                .is_err()
        );
        assert_eq!(crate::nbt::write(draft.document()).unwrap(), before);
    }

    #[test]
    fn converted_spawn_heightmaps_preserve_each_full_map_and_later_updates() {
        let bounds = HeightBounds {
            min_y: -64,
            max_y: 320,
        };
        let values: [[u32; 256]; 4] = std::array::from_fn(|kind| {
            std::array::from_fn(|column| ((column * (kind + 1) + kind * 37) % 385) as u32)
        });
        let tag = Tag::Compound(
            FULL_NAMES
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    (
                        (*name).into(),
                        Tag::LongArray(encode(&values[i], 384, None).unwrap()),
                    )
                })
                .collect(),
        );
        let mut full = FullHeightmaps::from_converted(bounds, &tag).unwrap();
        assert_eq!(full.first_available_heights(0, 0), [-64, -27, 10, 47]);
        assert_eq!(
            full.first_available_heights(-1, -1),
            std::array::from_fn(|kind| -64 + values[kind][255] as i32)
        );
        let encoded_view = |full: &FullHeightmaps| {
            SpawnHeightmaps::read(
                &NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![("Heightmaps".into(), full.to_tag().unwrap())]),
                },
                bounds,
            )
            .unwrap()
        };
        let snapshot = full.spawn_heightmaps();
        assert_eq!(snapshot, encoded_view(&full));
        assert!(snapshot.is_complete());
        assert_eq!(
            snapshot.highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(-65)
        );
        assert_eq!(
            snapshot.highest(SpawnHeightmapKind::OceanFloor, 0, 0),
            Some(-28)
        );
        assert_eq!(
            snapshot.highest(SpawnHeightmapKind::MotionBlocking, 0, 0),
            Some(9)
        );
        let stone = classify(&block("minecraft:stone")).unwrap();
        full.update_after_change(0, 319, 0, stone, |_, _, _| unreachable!())
            .unwrap();
        assert_eq!(full.first_available_heights(0, 0), [320; 4]);
        assert_eq!(full.spawn_heightmaps(), encoded_view(&full));
        assert_eq!(
            full.spawn_heightmaps()
                .highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(319)
        );
        assert_eq!(
            snapshot.highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(-65)
        );
    }

    #[test]
    fn replacing_full_heightmaps_preserves_padding_and_rejects_invalid_values_atomically() {
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let mut raw = encode(&[8; 256], 16, None).unwrap();
        raw[0] |= i64::MIN;
        let tag = Tag::Compound(
            FULL_NAMES
                .iter()
                .map(|name| ((*name).into(), Tag::LongArray(raw.clone())))
                .collect(),
        );
        let mut maps = FullHeightmaps::from_converted(bounds, &tag).unwrap();
        let mut replacements = [[8; 256]; 4];
        replacements[0][0] = 9;
        replacements[3][255] = 17;
        let before = maps.clone();
        assert!(maps.replace_first_available(&replacements).is_err());
        assert_eq!(maps, before);
        replacements[3][255] = 16;
        maps.replace_first_available(&replacements).unwrap();
        assert_eq!(maps.first_available_heights(0, 0), [9, 8, 8, 8]);
        assert_eq!(maps.first_available_heights(15, 15), [8, 8, 8, 16]);
        let encoded = maps.to_tag().unwrap();
        for name in FULL_NAMES {
            let Some(Tag::LongArray(words)) = encoded.get(name) else {
                panic!("missing map")
            };
            assert_ne!(words[0] & i64::MIN, 0);
        }
    }

    #[test]
    fn saved_spawn_heightmaps_preserve_stale_values_and_distinguish_missing_maps() {
        let bounds = HeightBounds {
            min_y: -64,
            max_y: 320,
        };
        let mut values = [0u32; 256];
        values[1] = 384;
        values[255] = 42;
        let mut raw = encode(&values, 384, None).unwrap();
        // Correctly sized raw arrays are accepted by Java even when the value
        // no longer corresponds to the blocks or lies above the build height.
        raw[0] = (raw[0] & !511) | 500;
        let document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Heightmaps".into(),
                Tag::Compound(vec![
                    ("MOTION_BLOCKING".into(), Tag::LongArray(raw)),
                    ("WORLD_SURFACE".into(), Tag::LongArray(vec![0])),
                    ("OCEAN_FLOOR".into(), Tag::String("invalid".into())),
                ]),
            )]),
        };
        let before = crate::nbt::write(&document).unwrap();
        let maps = SpawnHeightmaps::read(&document, bounds).unwrap();
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, 0, 0),
            Some(435)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, 1, 0),
            Some(319)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, -1, -1),
            Some(-23)
        );
        assert_eq!(maps.highest(SpawnHeightmapKind::WorldSurface, 0, 0), None);
        assert_eq!(maps.highest(SpawnHeightmapKind::OceanFloor, 0, 0), None);
        assert_eq!(crate::nbt::write(&document).unwrap(), before);
        assert!(
            SpawnHeightmaps::read(
                &document,
                HeightBounds {
                    min_y: -63,
                    max_y: 320
                }
            )
            .is_err()
        );
    }

    #[test]
    fn saved_generation_maps_preserve_distinct_stale_and_missing_values() {
        use SavedGenerationHeightmapKind::*;
        let bounds = HeightBounds {
            min_y: -64,
            max_y: 320,
        };
        let names = [
            "WORLD_SURFACE",
            "OCEAN_FLOOR",
            "MOTION_BLOCKING",
            "MOTION_BLOCKING_NO_LEAVES",
            "WORLD_SURFACE_WG",
            "OCEAN_FLOOR_WG",
        ];
        let kinds = [
            WorldSurface,
            OceanFloor,
            MotionBlocking,
            MotionBlockingNoLeaves,
            WorldSurfaceWorldgen,
            OceanFloorWorldgen,
        ];
        let mut entries = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            let mut values = [0u32; 256];
            for (column, value) in values.iter_mut().enumerate() {
                *value = ((column * (index + 1) + 31 * index) % 385) as u32;
            }
            let mut raw = encode(&values, 384, None).unwrap();
            if index == 4 {
                raw[0] = (raw[0] & !511) | 500;
            }
            entries.push((name.into(), Tag::LongArray(raw)));
        }
        let doc = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![("Heightmaps".into(), Tag::Compound(entries))]),
        };
        let original = crate::nbt::write(&doc).unwrap();
        let maps = SavedGenerationHeightmaps::read(&doc, bounds).unwrap();
        for (index, kind) in kinds.into_iter().enumerate() {
            for column in 0..256 {
                let relative = if index == 4 && column == 0 {
                    500
                } else {
                    (column * (index + 1) + 31 * index) % 385
                };
                assert_eq!(
                    maps.first_available(kind, (column % 16) as i32, (column / 16) as i32),
                    Some(-64 + relative as i32)
                );
            }
        }
        assert_eq!(maps.first_available(WorldSurfaceWorldgen, 0, 0), Some(436));
        assert_eq!(
            maps.first_available(OceanFloorWorldgen, -1, -1),
            maps.first_available(OceanFloorWorldgen, 15, 15)
        );
        assert_eq!(crate::nbt::write(&doc).unwrap(), original);
        let mut damaged = doc.clone();
        let Tag::Compound(root) = &mut damaged.value else {
            unreachable!()
        };
        let Tag::Compound(entries) = &mut root[0].1 else {
            unreachable!()
        };
        entries[0].1 = Tag::LongArray(vec![0]);
        entries[5].1 = Tag::String("bad".into());
        let maps = SavedGenerationHeightmaps::read(&damaged, bounds).unwrap();
        assert_eq!(maps.first_available(WorldSurface, 0, 0), None);
        assert_eq!(maps.first_available(OceanFloorWorldgen, 0, 0), None);
        let Tag::Compound(root) = &mut damaged.value else {
            unreachable!()
        };
        let Tag::Compound(entries) = &mut root[0].1 else {
            unreachable!()
        };
        entries.push(("WORLD_SURFACE_WG".into(), Tag::LongArray(vec![])));
        assert!(SavedGenerationHeightmaps::read(&damaged, bounds).is_err());
    }

    #[test]
    fn spawn_heightmap_priming_and_edits_are_atomic_on_incomplete_block_data() {
        let bounds = HeightBounds {
            min_y: 0,
            max_y: 16,
        };
        let empty = NamedTag {
            name: "".into(),
            value: Tag::Compound(Vec::new()),
        };
        let mut maps = SpawnHeightmaps::read(&empty, bounds).unwrap();
        let air = classify(&block("minecraft:air")).unwrap();
        let stone = classify(&block("minecraft:stone")).unwrap();
        let water = classify(&block("minecraft:water")).unwrap();
        assert!(
            maps.prime_missing(|x, _, _| {
                if x == 1 {
                    bail!("missing block")
                }
                Ok(stone)
            })
            .is_err()
        );
        assert_eq!(maps.highest(SpawnHeightmapKind::WorldSurface, 0, 0), None);
        assert!(
            maps.update_after_change(0, 1, 0, water, |_, _, _| Ok(air))
                .is_err()
        );
        maps.prime_missing(|_, y, _| {
            Ok(match y {
                0 => stone,
                2 => water,
                _ => air,
            })
        })
        .unwrap();
        for (kind, expected) in [
            (SpawnHeightmapKind::MotionBlocking, 2),
            (SpawnHeightmapKind::WorldSurface, 2),
            (SpawnHeightmapKind::OceanFloor, 0),
        ] {
            assert_eq!(maps.highest(kind, 0, 0), Some(expected));
        }
        assert!(
            maps.update_after_change(0, 2, 0, air, |_, _, _| bail!("unavailable"))
                .is_err()
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, 0, 0),
            Some(2)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(2)
        );
        maps.update_after_change(0, 2, 0, air, |_, y, _| Ok(if y == 0 { stone } else { air }))
            .unwrap();
        assert_eq!(
            maps.highest(SpawnHeightmapKind::MotionBlocking, 0, 0),
            Some(0)
        );
        assert_eq!(
            maps.highest(SpawnHeightmapKind::WorldSurface, 0, 0),
            Some(0)
        );
        maps.update_after_change(0, 3, 0, stone, |_, _, _| Ok(air))
            .unwrap();
        assert_eq!(maps.highest(SpawnHeightmapKind::OceanFloor, 0, 0), Some(3));
    }

    #[test]
    fn priming_can_skip_known_empty_upper_sections_without_changing_results() {
        let bounds = HeightBounds {
            min_y: -64,
            max_y: 320,
        };
        let empty = NamedTag {
            name: "".into(),
            value: Tag::Compound(Vec::new()),
        };
        let mut full = SpawnHeightmaps::read(&empty, bounds).unwrap();
        let mut skipped = SpawnHeightmaps::read(&empty, bounds).unwrap();
        let air = classify(&block("minecraft:air")).unwrap();
        let stone = classify(&block("minecraft:stone")).unwrap();
        let mut full_queries = 0usize;
        full.prime_missing(|_, y, _| {
            full_queries += 1;
            Ok(if y == -64 { stone } else { air })
        })
        .unwrap();
        let mut skipped_queries = 0usize;
        skipped
            .prime_missing_through(-49, |_, y, _| {
                skipped_queries += 1;
                Ok(if y == -64 { stone } else { air })
            })
            .unwrap();
        assert_eq!((full_queries, skipped_queries), (384 * 256, 16 * 256));
        for kind in [
            SpawnHeightmapKind::MotionBlocking,
            SpawnHeightmapKind::WorldSurface,
            SpawnHeightmapKind::OceanFloor,
        ] {
            for z in 0..16 {
                for x in 0..16 {
                    assert_eq!(full.highest(kind, x, z), skipped.highest(kind, x, z));
                }
            }
        }
    }

    #[test]
    fn unsupported_unused_palette_state_cannot_hide_below_a_complete_heightmap() {
        let mut original = source();
        let Tag::Compound(root) = &mut original.value else {
            unreachable!()
        };
        let Tag::List { values, .. } = &mut root
            .iter_mut()
            .find(|(name, _)| name.matches("sections"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        *values = vec![section(0, &["minecraft:stone", "example:unknown"], &[])];
        let mut draft = draft_chunk_blocks(&original, ChunkPos { x: 0, z: 0 }, &[]).unwrap();
        let before = crate::nbt::write(draft.document()).unwrap();
        assert!(
            draft
                .rebuild_heightmaps(
                    HeightBounds {
                        min_y: 0,
                        max_y: 16,
                    },
                    classify,
                )
                .is_err()
        );
        assert_eq!(crate::nbt::write(draft.document()).unwrap(), before);
    }
}
