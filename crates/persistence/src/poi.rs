//! In-memory POI changes. A draft is not a complete or writable world save.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use native_world::{loaded::BlockState, poi};

use crate::{
    nbt::{JavaString, NamedTag, Tag, TagType},
    world::{ChunkPos, SavedPoiChunk, SavedPoiRecord, TARGET_DATA_VERSION, decode_poi_chunk},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PoiBlockChange {
    pub position: [i32; 3],
    pub expected: BlockState,
    pub replacement: BlockState,
}

/// PoiRecord.Packed omits its default `free_tickets` value of zero.
fn new_poi_record(position: [i32; 3], kind: poi::PoiType) -> Tag {
    let mut fields = vec![
        ("pos".into(), Tag::IntArray(position.to_vec())),
        ("type".into(), Tag::String(kind.id.into())),
    ];
    if kind.max_tickets != 0 {
        fields.push(("free_tickets".into(), Tag::Int(i32::from(kind.max_tickets))));
    }
    Tag::Compound(fields)
}

fn section_key(pos: [i32; 3]) -> u16 {
    ((pos[0] & 15) << 8 | (pos[2] & 15) << 4 | (pos[1] & 15)) as u16
}

/// POI packing streams the values of a default fastutil short-key map.
struct JavaPoiOrder {
    slots: Vec<Option<u16>>,
    zero: bool,
    size: usize,
}

impl JavaPoiOrder {
    fn new() -> Self {
        Self {
            slots: vec![None; 32],
            zero: false,
            size: 0,
        }
    }

    fn home(key: u16, mask: usize) -> usize {
        let hash = u32::from(key).wrapping_mul(0x9e37_79b9);
        ((hash ^ (hash >> 16)) as usize) & mask
    }

    fn place(slots: &mut [Option<u16>], key: u16) {
        let mask = slots.len() - 1;
        let mut slot = Self::home(key, mask);
        while slots[slot].is_some() {
            slot = (slot + 1) & mask;
        }
        slots[slot] = Some(key);
    }

    fn rehash(&mut self, capacity: usize) {
        let mut slots = vec![None; capacity];
        for key in self.slots.iter().rev().flatten().copied() {
            Self::place(&mut slots, key);
        }
        self.slots = slots;
    }

    fn insert(&mut self, key: u16) {
        if key == 0 {
            assert!(!self.zero);
            self.zero = true;
        } else {
            Self::place(&mut self.slots, key);
        }
        self.size += 1;
        if self.size > self.slots.len() * 3 / 4 {
            self.rehash(self.slots.len() * 2);
        }
    }

    fn remove(&mut self, key: u16) -> bool {
        if key == 0 {
            if !self.zero {
                return false;
            }
            self.zero = false;
        } else {
            let mask = self.slots.len() - 1;
            let mut slot = Self::home(key, mask);
            while self.slots[slot] != Some(key) {
                if self.slots[slot].is_none() {
                    return false;
                }
                slot = (slot + 1) & mask;
            }
            let mut empty = slot;
            loop {
                slot = (slot + 1) & mask;
                let Some(current) = self.slots[slot] else {
                    self.slots[empty] = None;
                    break;
                };
                let home = Self::home(current, mask);
                if if empty <= slot {
                    empty >= home || home > slot
                } else {
                    empty >= home && home > slot
                } {
                    self.slots[empty] = Some(current);
                    empty = slot;
                }
            }
        }
        self.size -= 1;
        if self.slots.len() > 32 && self.size < (self.slots.len() * 3 / 4) / 4 {
            self.rehash(self.slots.len() / 2);
        }
        true
    }

    fn keys(&self) -> impl Iterator<Item = u16> + '_ {
        self.zero
            .then_some(0)
            .into_iter()
            .chain(self.slots.iter().flatten().copied())
    }
}

/// `PoiSection` refresh clears the loaded map without shrinking it and then
/// visits blocks in SectionPos.blocksInside() order: X, then Y, then Z.
fn java_section_record_order<T>(
    mut entries: Vec<([i32; 3], T)>,
    previous_count: usize,
) -> Vec<([i32; 3], T)> {
    entries.sort_by_key(|(pos, _)| (pos[2], pos[1], pos[0]));
    let mut order = JavaPoiOrder::new();
    while previous_count > order.slots.len() * 3 / 4 {
        order.rehash(order.slots.len() * 2);
    }
    let mut values = BTreeMap::new();
    for (pos, value) in entries {
        let key = section_key(pos);
        order.insert(key);
        assert!(
            values.insert(key, (pos, value)).is_none(),
            "duplicate POI position"
        );
    }
    order
        .keys()
        .map(|key| values.remove(&key).expect("unique POI slot"))
        .collect()
}

/// A section reconciliation result. It cannot be written as a world save.
pub struct PoiRefreshDraft {
    pub source: Option<NamedTag>,
    pub document: Option<NamedTag>,
    pub discarded_positions: BTreeSet<[i32; 3]>,
    pub changed: bool,
}

/// A POI chunk reconstructed from its captured source and ordered edits.
/// The source remains optional because Java may not have written a POI entry.
pub struct ReconciledPoiDraft {
    source: Option<NamedTag>,
    document: NamedTag,
    position: ChunkPos,
    discarded_positions: BTreeSet<[i32; 3]>,
}

impl ReconciledPoiDraft {
    pub fn source(&self) -> Option<&NamedTag> {
        self.source.as_ref()
    }
    pub fn document(&self) -> &NamedTag {
        &self.document
    }
    pub fn discarded_positions(&self) -> &BTreeSet<[i32; 3]> {
        &self.discarded_positions
    }

    /// Adds only this POI part of a save; other effects still require validation.
    pub fn add_to_save_plan(
        &self,
        plan: &mut crate::save::WorldSavePlan,
        dimension: crate::world::DimensionId,
        source: Option<&NamedTag>,
        timestamp: u32,
    ) -> Result<()> {
        let expected = self.source.as_ref().map(crate::nbt::write).transpose()?;
        let actual = source.map(crate::nbt::write).transpose()?;
        ensure!(
            expected == actual,
            "POI source differs from the draft source"
        );
        plan.add_poi_chunk(
            dimension,
            self.position,
            source,
            &self.document,
            timestamp,
            |_, _| Ok(()),
        )
    }
}

/// Reconcile affected sections against their original terrain, then replay
/// block transitions. The caller must establish terrain provenance and validate
/// the registry; this incomplete draft does not authorize gameplay saving.
pub fn reconcile_and_draft_block_changes(
    source: Option<&SavedPoiChunk>,
    position: ChunkPos,
    original_world: &native_world::loaded::World,
    changes: &[PoiBlockChange],
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
    mut validate_type: impl FnMut(&JavaString) -> Result<()>,
) -> Result<ReconciledPoiDraft> {
    let captured = source.map(|chunk| (*chunk.document).clone());
    let mut current = source
        .map(|chunk| decode_poi_chunk((*chunk.document).clone(), position))
        .transpose()?;
    if let Some(chunk) = source {
        ensure!(
            chunk.position == position,
            "POI source belongs to another chunk"
        );
    }
    let mut sections = BTreeSet::new();
    let mut visited = BTreeMap::<[i32; 3], &BlockState>::new();
    for change in changes {
        let [x, y, z] = change.position;
        ensure!(
            x.div_euclid(16) == position.x && z.div_euclid(16) == position.z,
            "POI change is outside its chunk"
        );
        validate_state(&change.expected)?;
        validate_state(&change.replacement)?;
        if let Some(previous) = visited.insert(change.position, &change.replacement) {
            ensure!(
                previous == &change.expected,
                "POI block transition history is discontinuous"
            );
        }
        if poi::change(&change.expected, &change.replacement).is_some() {
            sections.insert(i8::try_from(y.div_euclid(16)).context("POI section is out of range")?);
        }
    }
    ensure!(
        !sections.is_empty(),
        "no POI transition requires reconciliation"
    );
    let mut discarded_positions = BTreeSet::new();
    for y in &sections {
        let refresh = refresh_section(
            current.as_ref(),
            position,
            *y,
            original_world,
            &mut validate_state,
            &mut validate_type,
        )?;
        discarded_positions.extend(refresh.discarded_positions);
        current = refresh
            .document
            .map(|document| decode_poi_chunk(document, position))
            .transpose()?;
    }
    let draft = draft_ordered_poi_notifications(
        current.as_ref(),
        position,
        changes,
        validate_state,
        validate_type,
    )?;
    Ok(ReconciledPoiDraft {
        source: captured,
        document: draft.document.context("POI storage remains absent")?,
        position,
        discarded_positions,
    })
}

/// Reconcile a missing or invalid POI section with a complete loaded block section.
/// A valid existing section is left untouched, as in Java 26.3. For invalid
/// sections, Java retains any previous record at the same position, even if its
/// POI type differs from the current block. The returned draft is not writable.
/// Callers must validate the dimension and provide registry checks for states
/// and persisted POI types; missing block data is never assumed to be air.
pub fn refresh_section(
    source: Option<&SavedPoiChunk>,
    position: ChunkPos,
    section_y: i8,
    world: &native_world::loaded::World,
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
    mut validate_type: impl FnMut(&JavaString) -> Result<()>,
) -> Result<PoiRefreshDraft> {
    let original = source.map(|source| (*source.document).clone());
    let decoded = match source {
        Some(source) => {
            ensure!(
                source.position == position,
                "POI source belongs to another chunk"
            );
            Some(decode_poi_chunk(original.clone().unwrap(), position)?)
        }
        None => None,
    };
    let previous = decoded
        .as_ref()
        .and_then(|chunk| chunk.sections.get(&i32::from(section_y)));
    if let Some(section) = previous {
        for record in &section.records {
            validate_type(&record.type_id)?;
        }
    }
    if previous.is_some_and(|section| section.valid) {
        return Ok(PoiRefreshDraft {
            source: original.clone(),
            document: original,
            discarded_positions: BTreeSet::new(),
            changed: false,
        });
    }
    let chunk = world
        .chunks
        .get(&native_world::loaded::ChunkPos {
            x: position.x,
            z: position.z,
        })
        .context("POI refresh terrain chunk is missing")?;
    let blocks = chunk
        .sections
        .get(&section_y)
        .and_then(|section| section.blocks.as_ref())
        .context("POI refresh block section is incomplete")?;
    let base_x = position.x.checked_mul(16).context("POI chunk X overflow")?;
    let base_z = position.z.checked_mul(16).context("POI chunk Z overflow")?;
    let base_y = i32::from(section_y) * 16;
    let mut cached = BTreeMap::new();
    let mut discovered = Vec::new();
    for (index, id) in blocks.iter().copied().enumerate() {
        let kind = if let Some(kind) = cached.get(&id) {
            *kind
        } else {
            let state = world
                .state(id)
                .context("POI refresh block state is unavailable")?;
            validate_state(state)?;
            let kind = poi::for_state(state);
            cached.insert(id, kind);
            kind
        };
        if let Some(kind) = kind {
            let x = base_x
                .checked_add((index % 16) as i32)
                .context("POI block X overflow")?;
            let z = base_z
                .checked_add(((index / 16) % 16) as i32)
                .context("POI block Z overflow")?;
            let y = base_y + (index / 256) as i32;
            discovered.push(([x, y, z], kind));
        }
    }
    if previous.is_none() && discovered.is_empty() {
        return Ok(PoiRefreshDraft {
            source: original.clone(),
            document: original,
            discarded_positions: BTreeSet::new(),
            changed: false,
        });
    }
    let mut document = original.clone().unwrap_or_else(|| NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("Sections".into(), Tag::Compound(vec![])),
        ]),
    });
    let Tag::Compound(root) = &mut document.value else {
        unreachable!()
    };
    let Tag::Compound(sections) = &mut root
        .iter_mut()
        .find(|(name, _)| name.matches("Sections"))
        .unwrap()
        .1
    else {
        unreachable!()
    };
    let name = section_y.to_string();
    let section = match sections.iter().position(|(key, _)| key.matches(&name)) {
        Some(index) => &mut sections[index].1,
        None => {
            sections.push((name.as_str().into(), Tag::Compound(vec![])));
            &mut sections.last_mut().unwrap().1
        }
    };
    let Tag::Compound(fields) = section else {
        unreachable!()
    };
    let mut old = BTreeMap::new();
    if let Some(previous) = previous {
        let Tag::List { values, .. } = &fields
            .iter()
            .find(|(key, _)| key.matches("Records"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        for (record, raw) in previous.records.iter().zip(values) {
            old.insert(record.position, raw.clone());
        }
    }
    let discovered = java_section_record_order(
        discovered,
        previous.map_or(0, |section| section.records.len()),
    );
    let mut records = Vec::with_capacity(discovered.len());
    for (position, kind) in discovered {
        records.push(
            old.remove(&position)
                .unwrap_or_else(|| new_poi_record(position, kind)),
        );
    }
    let discarded_positions = old.into_keys().collect();
    let replacement = Tag::List {
        element_type: if records.is_empty() {
            TagType::End
        } else {
            TagType::Compound
        },
        values: records,
    };
    if let Some((_, value)) = fields.iter_mut().find(|(key, _)| key.matches("Records")) {
        *value = replacement;
    } else {
        fields.push(("Records".into(), replacement));
    }
    if let Some((_, value)) = fields.iter_mut().find(|(key, _)| key.matches("Valid")) {
        *value = Tag::Byte(1);
    } else {
        fields.push(("Valid".into(), Tag::Byte(1)));
    }
    decode_poi_chunk(document.clone(), position)?;
    Ok(PoiRefreshDraft {
        source: original,
        document: Some(document),
        discarded_positions,
        changed: true,
    })
}

/// Preview the build-height consistency checks for an existing POI chunk.
/// Records discarded by invalid-section refresh are reported to the caller;
/// this result does not establish ticket safety or authorize a world save.
pub fn refresh_existing_chunk(
    source: &SavedPoiChunk,
    position: ChunkPos,
    world: &native_world::loaded::World,
    min_y: i32,
    height: i32,
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
    mut validate_type: impl FnMut(&JavaString) -> Result<()>,
) -> Result<PoiRefreshDraft> {
    ensure!(
        source.position == position,
        "POI source belongs to another chunk"
    );
    ensure!(
        min_y.rem_euclid(16) == 0 && height > 0 && height % 16 == 0,
        "invalid POI refresh bounds"
    );
    let end = min_y
        .checked_add(height)
        .context("POI refresh height overflow")?
        .div_euclid(16);
    let first = min_y.div_euclid(16);
    ensure!(
        first >= i32::from(i8::MIN) && end - 1 <= i32::from(i8::MAX),
        "POI refresh section out of range"
    );
    let original = (*source.document).clone();
    let mut current = decode_poi_chunk(original.clone(), position)?;
    for section in current.sections.values() {
        for record in &section.records {
            validate_type(&record.type_id)?;
        }
    }
    let mut discarded_positions = BTreeSet::new();
    let mut changed = false;
    for section_y in first..end {
        let draft = refresh_section(
            Some(&current),
            position,
            i8::try_from(section_y)?,
            world,
            &mut validate_state,
            &mut validate_type,
        )?;
        discarded_positions.extend(draft.discarded_positions);
        if draft.changed {
            current = decode_poi_chunk(
                draft.document.context("refreshed POI data is missing")?,
                position,
            )?;
            changed = true;
        }
    }
    Ok(PoiRefreshDraft {
        source: Some(original),
        document: Some((*current.document).clone()),
        discarded_positions,
        changed,
    })
}

/// Model Java's missing-section consistency check for every build-height
/// section of one chunk. The caller must know there is no prior POI storage
/// or ticket activity; this block-derived snapshot is not a save authorization.
pub fn refresh_missing_chunk(
    position: ChunkPos,
    world: &native_world::loaded::World,
    min_y: i32,
    height: i32,
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
) -> Result<Option<NamedTag>> {
    ensure!(
        min_y.rem_euclid(16) == 0 && height > 0 && height % 16 == 0,
        "invalid POI refresh bounds"
    );
    let max_y = min_y
        .checked_add(height)
        .context("POI refresh height overflow")?;
    let first = min_y.div_euclid(16);
    let end = max_y.div_euclid(16);
    ensure!(
        first >= i32::from(i8::MIN) && end - 1 <= i32::from(i8::MAX),
        "POI refresh section out of range"
    );
    let mut sections = Vec::new();
    for section_y in first..end {
        let refreshed = refresh_section(
            None,
            position,
            i8::try_from(section_y)?,
            world,
            &mut validate_state,
            |_| Ok(()),
        )?;
        ensure!(
            refreshed.discarded_positions.is_empty(),
            "missing POI refresh discarded records"
        );
        if refreshed.changed {
            let document = refreshed
                .document
                .context("refreshed POI data is missing")?;
            let Tag::Compound(root) = document.value else {
                bail!("refreshed POI root is invalid");
            };
            let (_, Tag::Compound(mut refreshed_sections)) = root
                .into_iter()
                .find(|(name, _)| name.matches("Sections"))
                .context("refreshed POI sections are missing")?
            else {
                bail!("refreshed POI sections are invalid");
            };
            ensure!(
                refreshed_sections.len() == 1,
                "refreshed POI section count differs"
            );
            let entry = refreshed_sections.pop().expect("one section was checked");
            ensure!(
                entry.0.matches(&section_y.to_string()),
                "refreshed POI section differs"
            );
            sections.push(entry);
        }
    }
    if sections.is_empty() {
        return Ok(None);
    }
    let document = NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("Sections".into(), Tag::Compound(sections)),
        ]),
    };
    decode_poi_chunk(document.clone(), position)?;
    Ok(Some(document))
}

/// This document is an incomplete draft; it is not a write authorization.
pub struct PoiDraft {
    source: NamedTag,
    document: NamedTag,
    position: ChunkPos,
    changed_positions: BTreeSet<[i32; 3]>,
}

impl PoiDraft {
    pub fn source(&self) -> &NamedTag {
        &self.source
    }
    pub fn document(&self) -> &NamedTag {
        &self.document
    }
    pub fn position(&self) -> ChunkPos {
        self.position
    }
    pub fn changed_positions(&self) -> &BTreeSet<[i32; 3]> {
        &self.changed_positions
    }

    /// Add this partial draft only if the supplied source is the captured one.
    /// Other world side effects must still be checked by the caller.
    pub fn add_to_save_plan(
        &self,
        plan: &mut crate::save::WorldSavePlan,
        dimension: crate::world::DimensionId,
        source: &NamedTag,
        timestamp: u32,
    ) -> Result<()> {
        ensure!(
            crate::nbt::write(source)? == crate::nbt::write(&self.source)?,
            "POI source differs from the draft source"
        );
        plan.add_poi_chunk(
            dimension,
            self.position,
            Some(source),
            &self.document,
            timestamp,
            |_, _| Ok(()),
        )
    }
}

/// Stage known block transitions against an existing valid POI section.
///
/// `validate_state` must reject unregistered or noncanonical block states.
/// This does not validate terrain against `expected`, simulate villager ticket
/// changes, rebuild missing or invalid sections, or permit an on-disk write.
pub fn draft_block_changes(
    source: &SavedPoiChunk,
    changes: &[PoiBlockChange],
    validate_state: impl FnMut(&BlockState) -> Result<()>,
) -> Result<PoiDraft> {
    draft_changes(source, changes, false, false, true, validate_state)
}

/// Apply transitions in their original order, retaining intermediate POI
/// removal and creation even when the final block equals its starting state.
pub fn draft_ordered_block_changes(
    source: &SavedPoiChunk,
    changes: &[PoiBlockChange],
    validate_state: impl FnMut(&BlockState) -> Result<()>,
) -> Result<PoiDraft> {
    draft_changes(source, changes, true, false, true, validate_state)
}

/// A POI snapshot after a caller-supplied sequence of server notifications.
/// It does not prove the sequence, ticket activity, or authorization to save.
pub struct PoiNotificationDraft {
    source: Option<NamedTag>,
    document: Option<NamedTag>,
    changed_positions: BTreeSet<[i32; 3]>,
}

impl PoiNotificationDraft {
    pub fn source(&self) -> Option<&NamedTag> {
        self.source.as_ref()
    }

    pub fn document(&self) -> Option<&NamedTag> {
        self.document.as_ref()
    }

    pub fn changed_positions(&self) -> &BTreeSet<[i32; 3]> {
        &self.changed_positions
    }
}

/// Replay ordered POI notifications against their captured storage state.
/// Notifications need not form a complete block history: same-POI state
/// changes and direct section writes may have occurred between them. The
/// caller must independently establish execution order, active registry,
/// dimension bounds, live tickets, and all other save dependencies. Invalid
/// affected POI sections must first be reconciled with their original blocks.
pub fn draft_ordered_poi_notifications(
    source: Option<&SavedPoiChunk>,
    position: ChunkPos,
    changes: &[PoiBlockChange],
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
    mut validate_type: impl FnMut(&JavaString) -> Result<()>,
) -> Result<PoiNotificationDraft> {
    let original = source.map(|source| (*source.document).clone());
    let decoded = match source {
        Some(source) => {
            ensure!(
                source.position == position,
                "POI source belongs to another chunk"
            );
            let decoded = decode_poi_chunk((*source.document).clone(), position)?;
            for section in decoded.sections.values() {
                for record in &section.records {
                    validate_type(&record.type_id)?;
                }
            }
            Some(decoded)
        }
        None => None,
    };
    let mut additions = BTreeSet::new();
    for change in changes {
        let [x, y, z] = change.position;
        ensure!(
            x.div_euclid(16) == position.x && z.div_euclid(16) == position.z,
            "POI change is outside its chunk"
        );
        validate_state(&change.expected)?;
        validate_state(&change.replacement)?;
        if let Some((_, after)) = poi::change(&change.expected, &change.replacement) {
            let section = i8::try_from(y.div_euclid(16)).context("POI section is out of range")?;
            if after.is_some() {
                additions.insert(i32::from(section));
            }
        }
    }
    let existing: BTreeSet<_> = decoded
        .as_ref()
        .into_iter()
        .flat_map(|chunk| chunk.sections.keys().copied())
        .collect();
    let selected: Vec<_> = changes
        .iter()
        .filter(|change| {
            poi::change(&change.expected, &change.replacement).is_some()
                && (existing.contains(&change.position[1].div_euclid(16))
                    || additions.contains(&change.position[1].div_euclid(16)))
        })
        .cloned()
        .collect();
    if selected.is_empty() {
        return Ok(PoiNotificationDraft {
            source: original.clone(),
            document: original,
            changed_positions: BTreeSet::new(),
        });
    }
    let mut document = original.clone().unwrap_or_else(|| NamedTag {
        name: "".into(),
        value: Tag::Compound(vec![
            ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
            ("Sections".into(), Tag::Compound(vec![])),
        ]),
    });
    let Tag::Compound(root) = &mut document.value else {
        unreachable!()
    };
    let Tag::Compound(sections) = &mut root
        .iter_mut()
        .find(|(key, _)| key.matches("Sections"))
        .context("POI sections are missing")?
        .1
    else {
        bail!("POI sections are invalid")
    };
    for section in additions.difference(&existing) {
        sections.push((
            section.to_string().as_str().into(),
            Tag::Compound(vec![
                ("Valid".into(), Tag::Byte(1)),
                (
                    "Records".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ),
            ]),
        ));
    }
    let prepared = decode_poi_chunk(document, position)?;
    let draft = draft_changes(&prepared, &selected, true, true, false, validate_state)?;
    Ok(PoiNotificationDraft {
        source: original,
        document: Some(draft.document),
        changed_positions: draft.changed_positions,
    })
}

fn draft_changes(
    source: &SavedPoiChunk,
    changes: &[PoiBlockChange],
    ordered: bool,
    java_stale_poi: bool,
    require_continuity: bool,
    mut validate_state: impl FnMut(&BlockState) -> Result<()>,
) -> Result<PoiDraft> {
    let original = (*source.document).clone();
    let mut decoded = decode_poi_chunk(original.clone(), source.position)?;
    let mut document = original.clone();
    let mut visited = BTreeMap::<[i32; 3], &BlockState>::new();
    let mut changed_positions = BTreeSet::new();
    let mut orders = BTreeMap::<i32, JavaPoiOrder>::new();
    for change in changes {
        let [x, y, z] = change.position;
        ensure!(
            x.div_euclid(16) == source.position.x && z.div_euclid(16) == source.position.z,
            "POI change is outside its chunk"
        );
        if let Some(previous) = visited.insert(change.position, &change.replacement) {
            ensure!(ordered, "duplicate POI block change");
            if require_continuity {
                ensure!(
                    previous == &change.expected,
                    "POI block transition history is discontinuous"
                );
            }
        }
        validate_state(&change.expected)?;
        validate_state(&change.replacement)?;
        let Some((before, after)) = poi::change(&change.expected, &change.replacement) else {
            continue;
        };
        let section_y = y.div_euclid(16);
        let section = decoded
            .sections
            .get_mut(&section_y)
            .context("POI section is missing and must be rebuilt")?;
        ensure!(section.valid, "POI section is invalid and must be rebuilt");
        let index = section
            .records
            .iter()
            .position(|record| record.position == change.position);
        if java_stale_poi {
            // Java removes by position regardless of the old record's type.
            // Adding the same type to an occupied position leaves it untouched.
            if before.is_none()
                && let (Some(index), Some(kind)) = (index, after)
                && section.records[index].type_id.matches(kind.id)
            {
                continue;
            }
            // PoiManager.remove on a position with no record is a no-op. It
            // does not dirty or repack an otherwise unchanged section.
            if before.is_some() && after.is_none() && index.is_none() {
                continue;
            }
        } else {
            match (before, index) {
                (None, None) => {}
                (Some(kind), Some(index)) if section.records[index].type_id.matches(kind.id) => {}
                _ => bail!("existing POI does not match the expected block state"),
            }
        }
        let order = orders.entry(section_y).or_insert_with(|| {
            let mut order = JavaPoiOrder::new();
            for record in &section.records {
                order.insert(section_key(record.position));
            }
            order
        });
        let Tag::Compound(root) = &mut document.value else {
            unreachable!()
        };
        let Tag::Compound(sections) = &mut root
            .iter_mut()
            .find(|(key, _)| key.matches("Sections"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        let section_name = section_y.to_string();
        let Tag::Compound(raw_section) = &mut sections
            .iter_mut()
            .find(|(key, _)| key.matches(&section_name))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        let Tag::List {
            element_type,
            values,
        } = &mut raw_section
            .iter_mut()
            .find(|(key, _)| key.matches("Records"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        if java_stale_poi
            && before.is_none()
            && let (Some(index), Some(kind)) = (index, after)
        {
            // PoiSection.add uses map.put when a different type already exists.
            // Replacing the value keeps the key's hash slot and map size.
            values[index] = new_poi_record(change.position, kind);
            section.records[index] = SavedPoiRecord {
                position: change.position,
                type_id: kind.id.into(),
                free_tickets: i32::from(kind.max_tickets),
            };
            changed_positions.insert(change.position);
            continue;
        }
        if let Some(index) = index {
            ensure!(
                order.remove(section_key(change.position)),
                "POI ordering is inconsistent"
            );
            values.remove(index);
            section.records.remove(index);
        }
        if let Some(kind) = after {
            order.insert(section_key(change.position));
            *element_type = TagType::Compound;
            values.push(new_poi_record(change.position, kind));
            section.records.push(SavedPoiRecord {
                position: change.position,
                type_id: kind.id.into(),
                free_tickets: i32::from(kind.max_tickets),
            });
        }
        changed_positions.insert(change.position);
    }
    for (section_y, order) in orders {
        let records = &decoded.sections[&section_y].records;
        let Tag::Compound(root) = &mut document.value else {
            unreachable!()
        };
        let Tag::Compound(sections) = &mut root
            .iter_mut()
            .find(|(key, _)| key.matches("Sections"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        let Tag::Compound(section) = &mut sections
            .iter_mut()
            .find(|(key, _)| key.matches(&section_y.to_string()))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        let Tag::List {
            element_type,
            values,
        } = &mut section
            .iter_mut()
            .find(|(key, _)| key.matches("Records"))
            .unwrap()
            .1
        else {
            unreachable!()
        };
        ensure!(values.len() == records.len(), "POI record count differs");
        let mut keyed = BTreeMap::new();
        for (record, value) in records.iter().zip(values.drain(..)) {
            ensure!(
                keyed.insert(section_key(record.position), value).is_none(),
                "duplicate POI position"
            );
        }
        for key in order.keys() {
            values.push(keyed.remove(&key).context("POI ordering lost a record")?);
        }
        ensure!(keyed.is_empty(), "POI ordering omitted a record");
        if values.is_empty() {
            *element_type = TagType::End;
        }
    }
    // Revalidate the assembled document before exposing it to callers.
    decode_poi_chunk(document.clone(), source.position)?;
    Ok(PoiDraft {
        source: original,
        document,
        position: source.position,
        changed_positions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{nbt::TagType, world::TARGET_DATA_VERSION};
    use native_world::loaded::{self, BLOCK_COUNT};
    use std::sync::Arc;

    fn state(id: &str, properties: &[(&str, &str)]) -> BlockState {
        BlockState {
            name: format!("minecraft:{id}"),
            properties: properties
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
        }
    }
    fn source(valid: bool) -> SavedPoiChunk {
        let record = |x, kind: &str, tickets| {
            Tag::Compound(vec![
                ("pos".into(), Tag::IntArray(vec![x, 4, 0])),
                ("type".into(), Tag::String(kind.into())),
                ("free_tickets".into(), Tag::Int(tickets)),
                ("future".into(), Tag::String("retained".into())),
            ])
        };
        decode_poi_chunk(
            NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(TARGET_DATA_VERSION)),
                    ("unrecognized".into(), Tag::Int(77)),
                    (
                        "Sections".into(),
                        Tag::Compound(vec![(
                            "0".into(),
                            Tag::Compound(vec![
                                ("Valid".into(), Tag::Byte(i8::from(valid))),
                                ("future_section".into(), Tag::Int(88)),
                                (
                                    "Records".into(),
                                    Tag::List {
                                        element_type: TagType::Compound,
                                        values: vec![
                                            record(0, "minecraft:home", 0),
                                            record(1, "minecraft:farmer", 1),
                                        ],
                                    },
                                ),
                            ]),
                        )]),
                    ),
                ]),
            },
            ChunkPos { x: 0, z: 0 },
        )
        .unwrap()
    }
    fn edit(x: i32, old: BlockState, new: BlockState) -> PoiBlockChange {
        PoiBlockChange {
            position: [x, 4, 0],
            expected: old,
            replacement: new,
        }
    }
    #[test]
    fn changes_preserve_other_records_and_fail_atomically() {
        let source = source(true);
        let before = (*source.document).clone();
        let head = state("red_bed", &[("part", "head")]);
        let air = state("air", &[]);
        let farmer = state("composter", &[]);
        let bell = state("bell", &[]);
        let changes = [
            edit(0, head.clone(), air.clone()),
            edit(2, air.clone(), bell.clone()),
        ];
        let draft = draft_block_changes(&source, &changes, |_| Ok(())).unwrap();
        assert_eq!(*source.document, before);
        assert_eq!(draft.source(), &before);
        assert_eq!(draft.position(), source.position);
        assert_eq!(draft.changed_positions().len(), 2);
        let result = decode_poi_chunk(draft.document().clone(), source.position).unwrap();
        let records = &result.sections[&0].records;
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].position, [1, 4, 0]);
        assert_eq!(records[0].free_tickets, 1);
        assert_eq!(records[1].position, [2, 4, 0]);
        assert_eq!(records[1].free_tickets, 32);
        assert!(records[1].type_id.matches("minecraft:meeting"));
        let raw = draft
            .document()
            .value
            .get("Sections")
            .unwrap()
            .get("0")
            .unwrap();
        assert_eq!(raw.get("future_section"), Some(&Tag::Int(88)));
        let Some(Tag::List { values, .. }) = raw.get("Records") else {
            panic!()
        };
        assert_eq!(
            values[0].get("future"),
            Some(&Tag::String("retained".into()))
        );
        assert!(draft_block_changes(&source, &[edit(0, farmer, air.clone())], |_| Ok(())).is_err());
        assert!(
            draft_block_changes(
                &source,
                &[
                    edit(0, head.clone(), air.clone()),
                    edit(0, head.clone(), bell.clone())
                ],
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            draft_block_changes(
                &source,
                &[edit(3, air.clone(), bell.clone())],
                |_| anyhow::bail!("unknown state")
            )
            .is_err()
        );
        assert!(
            draft_block_changes(&source, &[edit(3, air.clone(), bell.clone())], |_| Ok(())).is_ok()
        );
        assert!(
            draft_block_changes(&self::source(false), &[edit(3, air, bell)], |_| Ok(())).is_err()
        );
        assert_eq!(*source.document, before);
    }

    #[test]
    fn unchanged_type_keeps_poi_tickets_and_original_bytes() {
        let source = source(true);
        let old = state("red_bed", &[("part", "head"), ("occupied", "false")]);
        let new = state("red_bed", &[("part", "head"), ("occupied", "true")]);
        let draft = draft_block_changes(&source, &[edit(0, old, new)], |_| Ok(())).unwrap();
        assert!(draft.changed_positions().is_empty());
        assert_eq!(draft.document(), &*source.document);
        assert_eq!(source.sections[&0].records[0].free_tickets, 0);
    }

    #[test]
    fn ordered_removal_and_recreation_resets_occupied_poi() {
        let source = source(true);
        let head = state("red_bed", &[("part", "head")]);
        let air = state("air", &[]);
        let edits = [
            edit(0, head.clone(), air.clone()),
            edit(0, air.clone(), head.clone()),
        ];
        assert!(draft_block_changes(&source, &edits, |_| Ok(())).is_err());
        let draft = draft_ordered_block_changes(&source, &edits, |_| Ok(())).unwrap();
        let section = decode_poi_chunk(draft.document().clone(), source.position)
            .unwrap()
            .sections
            .remove(&0)
            .unwrap();
        let bed = section
            .records
            .iter()
            .find(|record| record.position == [0, 4, 0])
            .unwrap();
        assert!(bed.type_id.matches("minecraft:home"));
        assert_eq!(bed.free_tickets, 1);
        assert!(draft.changed_positions().contains(&[0, 4, 0]));
        let bad = [
            edit(0, head.clone(), air),
            edit(0, state("stone", &[]), head),
        ];
        assert!(draft_ordered_block_changes(&source, &bad, |_| Ok(())).is_err());
    }

    #[test]
    fn stale_poi_replacement_keeps_map_slot_and_missing_removal_is_inert() {
        let source = source(true);
        let before = (*source.document).clone();
        let air = state("air", &[]);
        let bell = state("bell", &[]);
        let head = state("red_bed", &[("part", "head")]);
        let world = terrain(&[]);
        let absent = reconcile_and_draft_block_changes(
            Some(&source),
            source.position,
            &world,
            &[edit(2, head, air.clone())],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(absent.document(), &before);

        let changed = reconcile_and_draft_block_changes(
            Some(&source),
            source.position,
            &world,
            &[edit(0, air, bell)],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        let section = decode_poi_chunk(changed.document().clone(), source.position)
            .unwrap()
            .sections
            .remove(&0)
            .unwrap();
        let mut order = JavaPoiOrder::new();
        for record in &source.sections[&0].records {
            order.insert(section_key(record.position));
        }
        assert_eq!(
            section
                .records
                .iter()
                .map(|record| section_key(record.position))
                .collect::<Vec<_>>(),
            order.keys().collect::<Vec<_>>()
        );
        let replaced = section
            .records
            .iter()
            .find(|record| record.position == [0, 4, 0])
            .unwrap();
        assert!(replaced.type_id.matches("minecraft:meeting"));
        assert_eq!(replaced.free_tickets, 32);
        assert_eq!(*source.document, before);
    }

    #[test]
    fn poi_notifications_handle_absent_sections_and_incomplete_block_history() {
        let position = ChunkPos { x: 0, z: 0 };
        let air = state("air", &[]);
        let head = state("red_bed", &[("part", "head"), ("facing", "north")]);
        let turned = state("red_bed", &[("part", "head"), ("facing", "south")]);
        let removal = edit(0, head.clone(), air.clone());
        let absent = draft_ordered_poi_notifications(
            None,
            position,
            std::slice::from_ref(&removal),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(absent.source().is_none());
        assert!(absent.document().is_none());
        assert!(absent.changed_positions().is_empty());

        let changes = [
            edit(0, air.clone(), head.clone()),
            edit(0, turned, air.clone()),
        ];
        let draft =
            draft_ordered_poi_notifications(None, position, &changes, |_| Ok(()), |_| Ok(()))
                .unwrap();
        let section = decode_poi_chunk(draft.document().unwrap().clone(), position).unwrap();
        assert!(section.sections[&0].valid);
        assert!(section.sections[&0].records.is_empty());
        assert_eq!(draft.changed_positions(), &BTreeSet::from([[0, 4, 0]]));

        let saved = source(true);
        let occupied = edit(0, air.clone(), head.clone());
        let result = draft_ordered_poi_notifications(
            Some(&saved),
            position,
            &[occupied],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(result.source(), Some(saved.document.as_ref()));
        assert_eq!(result.document(), Some(saved.document.as_ref()));
        assert!(result.changed_positions().is_empty());
        assert!(
            draft_ordered_poi_notifications(
                Some(&saved),
                ChunkPos { x: 1, z: 0 },
                &changes,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            draft_ordered_poi_notifications(
                Some(&saved),
                position,
                &changes,
                |_| Ok(()),
                |_| anyhow::bail!("unknown type")
            )
            .is_err()
        );
        assert!(
            draft_ordered_poi_notifications(
                Some(&source(false)),
                position,
                &changes,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
    }

    #[test]
    fn reconciled_removal_does_not_create_a_missing_poi_section() {
        let saved = source(true);
        let mut world = terrain(&[]);
        let pos = loaded::ChunkPos { x: 0, z: 0 };
        let chunk = Arc::make_mut(world.chunks.get_mut(&pos).unwrap());
        chunk.sections.insert(1, Arc::clone(&chunk.sections[&0]));
        let change = PoiBlockChange {
            position: [1, 20, 0],
            expected: state("red_bed", &[("part", "head")]),
            replacement: state("air", &[]),
        };
        let draft = reconcile_and_draft_block_changes(
            Some(&saved),
            saved.position,
            &world,
            std::slice::from_ref(&change),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(draft.document(), saved.document.as_ref());
        assert!(
            reconcile_and_draft_block_changes(
                None,
                saved.position,
                &world,
                &[change],
                |_| Ok(()),
                |_| Ok(()),
            )
            .is_err()
        );
    }

    fn terrain(pois: &[(usize, &str)]) -> loaded::World {
        let mut world = loaded::World::new("minecraft:overworld");
        let air = world.intern_state(state("air", &[]));
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        for (x, name) in pois {
            let id = world.intern_state(state(name, &[]));
            blocks[x + 4 * 256] = id;
        }
        let position = loaded::ChunkPos { x: 0, z: 0 };
        world.chunks.insert(
            position,
            Arc::new(loaded::Chunk {
                position,
                status: Some("minecraft:full".into()),
                block_light_correct: false,
                sections: BTreeMap::from([(
                    0,
                    Arc::new(loaded::Section {
                        blocks: Some(blocks),
                        biomes: None,
                        block_light: None,
                        sky_light: None,
                    }),
                )]),
            }),
        );
        world
    }

    #[test]
    fn fresh_poi_packing_uses_java_hash_iteration_order() {
        let entries: Vec<_> = (0..4)
            .map(|i| {
                let key = i * 109;
                let position = [key >> 8, key & 15, (key >> 4) & 15];
                (position, i)
            })
            .collect();
        let positions: Vec<_> = java_section_record_order(entries, 0)
            .into_iter()
            .map(|(pos, _)| pos)
            .collect();
        assert_eq!(positions, [[0, 0, 0], [1, 7, 4], [0, 10, 13], [0, 13, 6]]);
    }

    #[test]
    fn poi_order_preserves_zero_and_reinserts_removed_keys() {
        let mut order = JavaPoiOrder::new();
        for key in [0, 109, 218, 327] {
            order.insert(key);
        }
        assert_eq!(order.keys().collect::<Vec<_>>(), [0, 327, 218, 109]);
        assert!(order.remove(109));
        assert!(order.remove(0));
        assert!(!order.remove(109));
        assert_eq!(order.keys().collect::<Vec<_>>(), [327, 218]);
        order.insert(109);
        order.insert(0);
        assert_eq!(order.keys().collect::<Vec<_>>(), [0, 327, 218, 109]);
    }

    #[test]
    fn refresh_matches_java_position_retention_and_validity_rules() {
        let original = source(false);
        let original_document = (*original.document).clone();
        let world = terrain(&[(0, "bell"), (2, "bell")]);
        let mut validations = 0;
        let draft = refresh_section(
            Some(&original),
            original.position,
            0,
            &world,
            |_| {
                validations += 1;
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(validations, 2, "each distinct state is validated once");
        assert!(draft.changed);
        assert_eq!(draft.discarded_positions, BTreeSet::from([[1, 4, 0]]));
        assert_eq!(draft.source.as_ref(), Some(&*original.document));
        let decoded = decode_poi_chunk(draft.document.unwrap(), original.position).unwrap();
        let section = &decoded.sections[&0];
        assert!(section.valid);
        assert_eq!(section.records.len(), 2);
        let retained = section
            .records
            .iter()
            .find(|record| record.position == [0, 4, 0])
            .unwrap();
        let added = section
            .records
            .iter()
            .find(|record| record.position == [2, 4, 0])
            .unwrap();
        assert!(
            retained.type_id.matches("minecraft:home"),
            "Java retains the old type at this position"
        );
        assert_eq!(retained.free_tickets, 0);
        assert!(added.type_id.matches("minecraft:meeting"));
        assert_eq!(added.free_tickets, 32);
        let valid = source(true);
        let draft = refresh_section(
            Some(&valid),
            valid.position,
            0,
            &loaded::World::default(),
            |_| unreachable!(),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!draft.changed);
        assert_eq!(draft.document.as_ref(), Some(&*valid.document));
        assert!(
            refresh_section(
                Some(&valid),
                valid.position,
                0,
                &loaded::World::default(),
                |_| unreachable!(),
                |_| anyhow::bail!("unknown type")
            )
            .is_err()
        );
        assert!(
            refresh_section(
                Some(&original),
                original.position,
                0,
                &world,
                |_| Ok(()),
                |_| anyhow::bail!("unrecognized POI type")
            )
            .is_err()
        );
        assert!(
            refresh_section(
                Some(&original),
                original.position,
                0,
                &world,
                |_| anyhow::bail!("unknown block"),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            refresh_section(
                Some(&original),
                original.position,
                1,
                &world,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
        assert_eq!(*original.document, original_document);
    }

    #[test]
    fn missing_section_is_only_created_when_blocks_contain_a_poi() {
        let pos = ChunkPos { x: 0, z: 0 };
        let empty =
            refresh_section(None, pos, 0, &terrain(&[]), |_| Ok(()), |_| unreachable!()).unwrap();
        assert!(!empty.changed);
        assert!(empty.document.is_none());
        let created = refresh_section(
            None,
            pos,
            0,
            &terrain(&[(2, "bell")]),
            |_| Ok(()),
            |_| unreachable!(),
        )
        .unwrap();
        assert!(created.changed);
        let section = decode_poi_chunk(created.document.unwrap(), pos)
            .unwrap()
            .sections
            .remove(&0)
            .unwrap();
        assert!(section.valid);
        assert_eq!(section.records[0].position, [2, 4, 0]);
        assert_eq!(section.records[0].free_tickets, 32);
    }

    #[test]
    fn new_poi_records_omit_default_ticket_count_but_preserve_existing_data() {
        fn record(document: &NamedTag, position: [i32; 3]) -> &Tag {
            let Some(Tag::List { values, .. }) = document
                .value
                .get("Sections")
                .and_then(|sections| sections.get("0"))
                .and_then(|section| section.get("Records"))
            else {
                panic!("POI records are missing")
            };
            values
                .iter()
                .find(|value| value.get("pos") == Some(&Tag::IntArray(position.to_vec())))
                .expect("POI record is missing")
        }

        let position = ChunkPos { x: 0, z: 0 };
        let refreshed = refresh_section(
            None,
            position,
            0,
            &terrain(&[(2, "lodestone"), (3, "bell")]),
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap()
        .document
        .unwrap();
        assert_eq!(record(&refreshed, [2, 4, 0]).get("free_tickets"), None);
        assert_eq!(
            record(&refreshed, [3, 4, 0]).get("free_tickets"),
            Some(&Tag::Int(32))
        );

        let change = edit(2, state("air", &[]), state("lodestone", &[]));
        let added =
            draft_ordered_poi_notifications(None, position, &[change], |_| Ok(()), |_| Ok(()))
                .unwrap()
                .document
                .unwrap();
        assert_eq!(record(&added, [2, 4, 0]).get("free_tickets"), None);
        assert_eq!(
            decode_poi_chunk(added, position).unwrap().sections[&0].records[0].free_tickets,
            0
        );

        let saved = source(true);
        let replaced = draft_ordered_poi_notifications(
            Some(&saved),
            position,
            &[edit(0, state("air", &[]), state("lodestone", &[]))],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap()
        .document
        .unwrap();
        assert_eq!(record(&replaced, [0, 4, 0]).get("free_tickets"), None);
        assert_eq!(
            record(&replaced, [1, 4, 0]).get("future"),
            Some(&Tag::String("retained".into()))
        );
    }

    #[test]
    fn existing_chunk_refresh_preserves_metadata_and_reports_discarded_records() {
        let original = source(false);
        let before = (*original.document).clone();
        let mut world = terrain(&[(0, "bell"), (2, "bell")]);
        let air = world.intern_state(state("air", &[]));
        let bell = world.intern_state(state("bell", &[]));
        let mut upper_blocks = Box::new([air; BLOCK_COUNT]);
        upper_blocks[0] = bell;
        let chunk = Arc::make_mut(
            world
                .chunks
                .get_mut(&loaded::ChunkPos { x: 0, z: 0 })
                .unwrap(),
        );
        let mut upper = chunk.sections[&0].as_ref().clone();
        upper.blocks = Some(upper_blocks);
        chunk.sections.insert(1, Arc::new(upper));
        let draft = refresh_existing_chunk(
            &original,
            original.position,
            &world,
            0,
            32,
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(draft.changed);
        assert_eq!(draft.source.as_ref(), Some(&before));
        assert_eq!(draft.discarded_positions, BTreeSet::from([[1, 4, 0]]));
        let document = draft.document.unwrap();
        assert_eq!(document.value.get("unrecognized"), Some(&Tag::Int(77)));
        assert_eq!(
            document
                .value
                .get("Sections")
                .and_then(|s| s.get("0"))
                .and_then(|s| s.get("future_section")),
            Some(&Tag::Int(88))
        );
        let decoded = decode_poi_chunk(document, original.position).unwrap();
        assert_eq!(decoded.sections[&0].records.len(), 2);
        assert_eq!(decoded.sections[&1].records[0].position, [0, 16, 0]);
        let retained = decoded.sections[&0]
            .records
            .iter()
            .find(|record| record.position == [0, 4, 0])
            .unwrap();
        assert!(retained.type_id.matches("minecraft:home"));
        assert_eq!(retained.free_tickets, 0);
        assert_eq!(*original.document, before);

        let valid = source(true);
        let unchanged = refresh_existing_chunk(
            &valid,
            valid.position,
            &world,
            0,
            16,
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!unchanged.changed);
        assert_eq!(unchanged.document.as_ref(), Some(&*valid.document));
        assert!(
            refresh_existing_chunk(
                &original,
                original.position,
                &world,
                0,
                48,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            refresh_existing_chunk(
                &original,
                original.position,
                &world,
                0,
                32,
                |_| Ok(()),
                |_| anyhow::bail!("unknown type")
            )
            .is_err()
        );
        assert!(
            refresh_existing_chunk(
                &original,
                ChunkPos { x: 1, z: 0 },
                &world,
                0,
                32,
                |_| Ok(()),
                |_| Ok(())
            )
            .is_err()
        );
    }

    #[test]
    fn missing_chunk_refresh_checks_every_section_and_keeps_empty_sections_absent() {
        let pos = ChunkPos { x: 0, z: 0 };
        let mut world = terrain(&[(2, "bell")]);
        let air = world.intern_state(state("air", &[]));
        let head = world.intern_state(state("red_bed", &[("part", "head")]));
        let foot = world.intern_state(state("red_bed", &[("part", "foot")]));
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        blocks[0] = head;
        blocks[1] = foot;
        let chunk = Arc::make_mut(
            world
                .chunks
                .get_mut(&loaded::ChunkPos { x: 0, z: 0 })
                .unwrap(),
        );
        let empty = chunk.sections[&0].as_ref().clone();
        let mut lower = empty.clone();
        lower.blocks = Some(blocks);
        let mut upper = empty;
        upper.blocks = Some(Box::new([air; BLOCK_COUNT]));
        chunk.sections.insert(-1, Arc::new(lower));
        chunk.sections.insert(1, Arc::new(upper));
        let draft = refresh_missing_chunk(pos, &world, -16, 48, |_| Ok(()))
            .unwrap()
            .unwrap();
        let mut previous: Option<SavedPoiChunk> = None;
        let mut reference_validation = Vec::new();
        for section_y in -1..2 {
            let refreshed = refresh_section(
                previous.as_ref(),
                pos,
                section_y,
                &world,
                |state| {
                    reference_validation.push(state.clone());
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            if refreshed.changed {
                previous =
                    Some(SavedPoiChunk::from_document(refreshed.document.unwrap(), pos).unwrap());
            }
        }
        let mut actual_validation = Vec::new();
        let actual = refresh_missing_chunk(pos, &world, -16, 48, |state| {
            actual_validation.push(state.clone());
            Ok(())
        })
        .unwrap()
        .unwrap();
        assert_eq!(actual, *previous.unwrap().document);
        assert_eq!(actual_validation, reference_validation);
        let decoded = decode_poi_chunk(draft, pos).unwrap();
        assert_eq!(decoded.sections.len(), 2);
        assert_eq!(decoded.sections[&-1].records.len(), 1);
        assert_eq!(decoded.sections[&-1].records[0].position, [0, -16, 0]);
        assert!(
            decoded.sections[&-1].records[0]
                .type_id
                .matches("minecraft:home")
        );
        assert_eq!(decoded.sections[&0].records[0].free_tickets, 32);
        assert!(refresh_missing_chunk(pos, &world, -16, 64, |_| Ok(())).is_err());
        assert!(
            refresh_missing_chunk(pos, &world, -16, 48, |_| anyhow::bail!("unknown state"))
                .is_err()
        );
        assert!(
            refresh_missing_chunk(pos, &terrain(&[]), 0, 16, |_| Ok(()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    #[ignore = "manual POI refresh timing"]
    fn measure_missing_chunk_refresh_with_many_poi_sections() {
        use std::{hint::black_box, time::Instant};
        let pos = ChunkPos { x: 0, z: 0 };
        let mut world = terrain(&[(2, "bell")]);
        let chunk = Arc::make_mut(
            world
                .chunks
                .get_mut(&loaded::ChunkPos { x: 0, z: 0 })
                .unwrap(),
        );
        let section = Arc::clone(&chunk.sections[&0]);
        for y in 1..24 {
            chunk.sections.insert(y, Arc::clone(&section));
        }
        for sections in [3, 24] {
            let run = || refresh_missing_chunk(pos, &world, 0, sections * 16, |_| Ok(())).unwrap();
            assert_eq!(
                decode_poi_chunk(run().unwrap(), pos)
                    .unwrap()
                    .sections
                    .len(),
                sections as usize
            );
            let start = Instant::now();
            for _ in 0..20 {
                black_box(run());
            }
            eprintln!(
                "POI refresh: {sections} sections, 20 iterations, {:?}",
                start.elapsed()
            );
        }
    }

    #[test]
    fn reconcile_missing_and_invalid_sources_before_ordered_changes() {
        let pos = ChunkPos { x: 0, z: 0 };
        let air = state("air", &[]);
        let bell = state("bell", &[]);
        let empty_world = terrain(&[]);
        let created = reconcile_and_draft_block_changes(
            None,
            pos,
            &empty_world,
            &[edit(3, air.clone(), bell.clone())],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert!(created.source().is_none());
        let result = decode_poi_chunk(created.document().clone(), pos).unwrap();
        assert_eq!(result.sections[&0].records[0].position, [3, 4, 0]);
        assert_eq!(result.sections[&0].records[0].free_tickets, 32);
        let mut plan = crate::save::WorldSavePlan::new();
        assert!(
            created
                .add_to_save_plan(
                    &mut plan,
                    crate::world::DimensionId::parse("overworld").unwrap(),
                    Some(created.document()),
                    1
                )
                .is_err()
        );
        created
            .add_to_save_plan(
                &mut plan,
                crate::world::DimensionId::parse("overworld").unwrap(),
                None,
                1,
            )
            .unwrap();

        let old = source(false);
        let world = terrain(&[(1, "composter")]);
        let updated = reconcile_and_draft_block_changes(
            Some(&old),
            pos,
            &world,
            &[edit(2, air, bell)],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(updated.discarded_positions(), &BTreeSet::from([[0, 4, 0]]));
        let result = decode_poi_chunk(updated.document().clone(), pos).unwrap();
        assert!(result.sections[&0].valid);
        assert_eq!(result.sections[&0].records.len(), 2);
        assert_eq!(result.sections[&0].records[0].position, [1, 4, 0]);
        assert_eq!(result.sections[&0].records[1].position, [2, 4, 0]);
        let mut plan = crate::save::WorldSavePlan::new();
        assert!(
            updated
                .add_to_save_plan(
                    &mut plan,
                    crate::world::DimensionId::parse("overworld").unwrap(),
                    Some(&old.document),
                    1
                )
                .is_err(),
            "unknown fields of a discarded POI must stop a write"
        );
        let stale = source(false);
        let world = terrain(&[(0, "bell"), (1, "composter")]);
        let removed = reconcile_and_draft_block_changes(
            Some(&stale),
            pos,
            &world,
            &[edit(0, state("bell", &[]), state("air", &[]))],
            |_| Ok(()),
            |_| Ok(()),
        )
        .unwrap();
        let result = decode_poi_chunk(removed.document().clone(), pos).unwrap();
        assert!(
            !result.sections[&0]
                .records
                .iter()
                .any(|record| record.position == [0, 4, 0])
        );
        let mut plan = crate::save::WorldSavePlan::new();
        assert!(
            removed
                .add_to_save_plan(
                    &mut plan,
                    crate::world::DimensionId::parse("overworld").unwrap(),
                    Some(&stale.document),
                    1
                )
                .is_err(),
            "unknown retained record data must not be silently discarded"
        );
    }
}
