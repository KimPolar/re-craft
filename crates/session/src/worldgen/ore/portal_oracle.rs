//! Development-only capture of one actual portal decoration boundary.
//!
//! The capture is scoped to the generation thread and never changes the
//! generation result. It is compiled out of release builds.
use super::*;
use std::{cell::RefCell, sync::mpsc::Sender};

type Heights = BTreeMap<ChunkPos, Arc<[i32; 256]>>;

/// Input and output snapshots for a single portal piece in a FEATURES pass.
pub struct PortalObservation {
    pub before: Arc<World>,
    pub after: Arc<World>,
    pub surface_heights: Heights,
    pub ocean_heights: Heights,
    pub before_block_entities:
        Arc<BTreeMap<[i32; 3], Option<super::super::GeneratedMonsterRoomEntity>>>,
    pub after_block_entities:
        Arc<BTreeMap<[i32; 3], Option<super::super::GeneratedMonsterRoomEntity>>>,
    pub writable: BTreeSet<ChunkPos>,
    pub start: super::super::ruined_portal::PreparedStart,
    pub clip: native_core::beardifier::BoundingBox,
    pub min_y: i32,
    pub height: i32,
    pub random_seed: i64,
    pub random_after: i64,
}

struct Capture {
    source: ChunkPos,
    sender: Sender<std::result::Result<PortalObservation, String>>,
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

/// Capture the first placement of `source` that contains its portal center.
/// Call on the generation thread; the registration dies with that thread.
pub fn capture_on_current_thread(
    source: ChunkPos,
    sender: Sender<std::result::Result<PortalObservation, String>>,
) -> Result<()> {
    CAPTURE.with(|capture| {
        let mut capture = capture.borrow_mut();
        ensure!(capture.is_none(), "a portal capture is already active");
        *capture = Some(Capture { source, sender });
        Ok(())
    })
}

pub(super) struct Pending {
    sender: Sender<std::result::Result<PortalObservation, String>>,
    before: Arc<World>,
    surface_heights: Heights,
    ocean_heights: Heights,
    before_block_entities:
        Arc<BTreeMap<[i32; 3], Option<super::super::GeneratedMonsterRoomEntity>>>,
    writable: BTreeSet<ChunkPos>,
    start: super::super::ruined_portal::PreparedStart,
    clip: native_core::beardifier::BoundingBox,
    min_y: i32,
    height: i32,
    random_seed: i64,
}

pub(super) fn begin(
    region: &DecorationRegion<'_>,
    start: &super::super::ruined_portal::PreparedStart,
    clip: native_core::beardifier::BoundingBox,
    random: &DecorationRandom,
    random_seed: i64,
) -> Option<Pending> {
    let bounds = start.piece.bounds;
    let center = std::array::from_fn::<_, 3, _>(|axis| {
        let min = i64::from(bounds.min[axis]);
        min + (i64::from(bounds.max[axis]) - min + 1) / 2
    });
    let capture = CAPTURE.with(|capture| {
        let mut capture = capture.borrow_mut();
        let selected = capture.as_ref()?;
        if selected.source.x != start.chunk[0]
            || selected.source.z != start.chunk[1]
            || !(0..3).all(|axis| {
                (i64::from(clip.min[axis])..=i64::from(clip.max[axis])).contains(&center[axis])
            })
        {
            return None;
        }
        capture.take()
    })?;
    let mut expected = DecorationRandom::new(random_seed);
    let mut actual = random.clone();
    if (0..8).any(|_| actual.next_long() != expected.next_long()) {
        let _ = capture.sender.send(Err(
            "portal random already consumed by another start in this feature pass".into(),
        ));
        return None;
    }
    if region
        .target
        .converted_feature_chunks
        .iter()
        .any(|position| region.writable.contains(position))
    {
        let _ = capture.sender.send(Err(
            "portal capture requires protochunk tick containers".into()
        ));
        return None;
    }
    Some(Pending {
        sender: capture.sender,
        before: Arc::new(region.world.clone()),
        surface_heights: region.surface_heights.clone(),
        ocean_heights: region.heights.clone(),
        before_block_entities: Arc::clone(&region.monster_entities),
        writable: region.writable.clone(),
        start: start.clone(),
        clip,
        min_y: region.target.min_y,
        height: region.target.height,
        random_seed,
    })
}

pub(super) fn finish(
    pending: Option<Pending>,
    region: &DecorationRegion<'_>,
    random: &DecorationRandom,
) {
    let Some(pending) = pending else { return };
    let observation = PortalObservation {
        before: pending.before,
        after: Arc::new(region.world.clone()),
        surface_heights: pending.surface_heights,
        ocean_heights: pending.ocean_heights,
        before_block_entities: pending.before_block_entities,
        after_block_entities: Arc::clone(&region.monster_entities),
        writable: pending.writable,
        start: pending.start,
        clip: pending.clip,
        min_y: pending.min_y,
        height: pending.height,
        random_seed: pending.random_seed,
        random_after: random.clone().next_long(),
    };
    let _ = pending.sender.send(Ok(observation));
}
