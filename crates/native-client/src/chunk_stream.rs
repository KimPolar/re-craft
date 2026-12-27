//! Read saved chunks on a worker; publish completed chunks at session tick boundaries.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use native_persistence::{
    heightmap::{HeightBounds, SpawnHeightmaps},
    save::WorldReadStamp,
    world::{ChunkArea, ChunkPos as SavedChunkPos, WorldReader},
};
use native_resources::heightmap_tags::HeightmapTags;
use native_session::{
    GameSession,
    loaded::{LoadedSession, SavedEntityData, SavedPoiData},
};
use native_world::loaded::{ChunkPos, World};

#[path = "chunk_stream_feature_worker.rs"]
pub(crate) mod feature_worker;

#[cfg(test)]
#[path = "chunk_stream_split_tests.rs"]
mod split_tests;

type Defaults = BTreeMap<String, BTreeMap<String, String>>;
type Window = (ChunkPos, u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ActiveWindows {
    primary: Window,
    respawn: Option<Window>,
}

impl ActiveWindows {
    fn contains(self, pos: ChunkPos) -> bool {
        within(pos, self.primary) || self.respawn.is_some_and(|window| within(pos, window))
    }
}

struct Response {
    pos: ChunkPos,
    result: Result<Option<ChunkPayload>, ReadFailure>,
    stale: bool,
    entities_only: bool,
    priority_required: bool,
    stamp: Option<WorldReadStamp>,
}

enum ReadFailure {
    Busy,
    Incomplete,
    Failed(String),
}

#[derive(Debug)]
struct IncompleteSavedTerrain;

impl std::fmt::Display for IncompleteSavedTerrain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("saved chunk has not reached FULL status")
    }
}

impl std::error::Error for IncompleteSavedTerrain {}

#[cfg(test)]
impl From<&str> for ReadFailure {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

#[derive(Clone)]
struct Request {
    pos: ChunkPos,
    entities_only: bool,
    priority_required: bool,
    stamp: Option<WorldReadStamp>,
}

struct ChunkPayload {
    world: Option<World>,
    entities: SavedEntityData,
    poi: SavedPoiData,
    heightmaps: Option<SpawnHeightmaps>,
}

struct EntityReadRequest {
    request: Request,
    /// An initial terrain/POI read waits for entities from the same stamp.
    /// A retry has no terrain and can also refresh unavailable POI data.
    terrain: Option<ChunkPayload>,
}

struct EntityReader {
    requests: SyncSender<EntityReadRequest>,
    responses: Receiver<Response>,
    deferred: Option<EntityReadRequest>,
}

pub struct ChunkStreamer {
    requests: Option<SyncSender<Request>>,
    responses: Receiver<Response>,
    entity_reader: Option<EntityReader>,
    window: Arc<Mutex<Option<ActiveWindows>>>,
    stop: Arc<AtomicBool>,
    center: Option<ChunkPos>,
    respawn: Option<Window>,
    radius: u32,
    targets: Vec<ChunkPos>,
    settled_prefix: usize,
    #[cfg(test)]
    skipped_target_checks: u64,
    pending: BTreeSet<ChunkPos>,
    awaiting_attachment: BTreeSet<ChunkPos>,
    /// Other queued terrain superseded an absent disk read; wait for its
    /// tick-boundary validation before deciding whether another read is needed.
    awaiting_competing_attachment: BTreeSet<ChunkPos>,
    missing: BTreeSet<ChunkPos>,
    incomplete: BTreeSet<ChunkPos>,
    failed: BTreeMap<ChunkPos, (Instant, u32)>,
    entity_retry: BTreeMap<ChunkPos, (Instant, u32)>,
    shape_required: BTreeSet<ChunkPos>,
    light_required: BTreeSet<ChunkPos>,
    simulation_required: Arc<BTreeSet<ChunkPos>>,
    holder_required: Arc<BTreeSet<ChunkPos>>,
    simulation_targets: Vec<ChunkPos>,
    simulation_settled_prefix: usize,
    _world_guard: Option<native_persistence::save::WorldSessionGuard>,
    observed_epoch: Option<u64>,
    generation_owner: Arc<()>,
    dimension: Option<native_persistence::world::DimensionId>,
}

/// Disk reads found no terrain for these chunks at `stamp`. A generator must
/// still capture and validate all terrain, entity, POI and live dependencies;
/// this is a scheduling hint, not permission to write or attach a chunk.
#[derive(Clone)]
pub(crate) struct MissingGenerationTargets {
    targets: Vec<ChunkPos>,
    stamp: WorldReadStamp,
    owner: Arc<()>,
    selection: MissingGenerationSelection,
}

#[derive(Clone, Copy)]
enum MissingGenerationSelection {
    Prioritized,
    Holder(ChunkPos),
}

/// A captured disk snapshot only. Live-state and generation completeness must
/// still be checked before the result can affect gameplay or be saved.
pub(crate) struct CapturedMissingGeneration {
    schedule: native_session::worldgen::schedule::GenerationSchedule,
    context: native_persistence::world::GenerationContextSnapshot,
    observed: MissingGenerationTargets,
}

impl CapturedMissingGeneration {
    /// Recheck scheduling inputs; this does not validate unsaved neighbor state.
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.observed.is_current(streamer, session)
    }

    pub fn targets(&self) -> &[ChunkPos] {
        self.observed.targets()
    }
}

pub(crate) struct MissingGenerationCaptureWorker {
    targets: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<CapturedMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationCaptureWorker {
    pub fn start(
        targets: MissingGenerationTargets,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        reader: WorldReader,
    ) -> Result<Self> {
        anyhow::ensure!(!targets.targets.is_empty(), "no missing generation targets");
        anyhow::ensure!(
            targets.is_current(streamer, session),
            "missing chunk observations are stale"
        );
        let guard = reader
            .session_guard()
            .context("generation capture requires a locked world")?;
        anyhow::ensure!(
            targets.stamp.belongs_to_session(&guard),
            "generation reader belongs to another world"
        );
        anyhow::ensure!(
            streamer.dimension.as_ref() == Some(reader.dimension()),
            "generation reader belongs to another dimension"
        );
        Self::spawn(targets, move || Ok(reader))
    }

    /// Open level.dat and the region reader on the capture worker rather than
    /// during a player-facing event-loop callback.
    pub fn start_opening(
        targets: MissingGenerationTargets,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        world_dir: std::path::PathBuf,
        dimension: native_persistence::world::DimensionId,
        guard: native_persistence::save::WorldSessionGuard,
    ) -> Result<Self> {
        anyhow::ensure!(!targets.targets.is_empty(), "no missing generation targets");
        anyhow::ensure!(
            targets.is_current(streamer, session),
            "missing chunk observations are stale"
        );
        anyhow::ensure!(
            targets.stamp.belongs_to_session(&guard),
            "generation reader belongs to another world"
        );
        anyhow::ensure!(
            streamer.dimension.as_ref() == Some(&dimension),
            "generation reader belongs to another dimension"
        );
        Self::spawn(targets, move || {
            WorldReader::open_with_session(&world_dir, dimension, guard)
        })
    }

    fn spawn(
        targets: MissingGenerationTargets,
        open_reader: impl FnOnce() -> Result<WorldReader> + Send + 'static,
    ) -> Result<Self> {
        use native_session::worldgen::schedule::{GenerationSchedule, GenerationStage};
        let positions = targets.targets.clone();
        let stamp = targets.stamp.clone();
        let observed = targets.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        thread::Builder::new()
            .name("missing-generation-capture".into())
            .spawn(move || {
                let work = (|| -> Result<CapturedMissingGeneration> {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation capture cancelled"
                    );
                    anyhow::ensure!(stamp.is_current(), "missing chunk observations are stale");
                    let mut reader = open_reader()?;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                        "generation capture was cancelled or became stale while opening"
                    );
                    let mut schedule = GenerationSchedule::new();
                    schedule.request_many(
                        positions
                            .iter()
                            .copied()
                            .map(|pos| (pos, GenerationStage::Full)),
                    )?;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation capture cancelled"
                    );
                    let context = reader.capture_generation_context(
                        schedule
                            .requirements()
                            .map(|(pos, _)| SavedChunkPos { x: pos.x, z: pos.z }),
                    )?;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation capture cancelled"
                    );
                    anyhow::ensure!(stamp.is_current(), "missing chunk observations are stale");
                    for pos in positions {
                        let source = context
                            .inputs()
                            .sources()
                            .chunks()
                            .get(&SavedChunkPos { x: pos.x, z: pos.z })
                            .context("generation target was not captured")?;
                        anyhow::ensure!(
                            source.terrain.is_none()
                                && source.entities.is_none()
                                && source.poi.is_none(),
                            "missing generation target {}, {} has existing saved data",
                            pos.x,
                            pos.z
                        );
                    }
                    Ok(CapturedMissingGeneration {
                        schedule,
                        context,
                        observed,
                    })
                })();
                let _ = sender.send(work);
            })
            .context("cannot start missing generation capture")?;
        Ok(Self {
            targets,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<CapturedMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("missing generation capture stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.targets.is_current(streamer, session) {
            if let Ok(captured) = result {
                crate::generation_staging::discard_async(captured);
            }
            anyhow::bail!("missing generation capture was cancelled or became stale");
        }
        Ok(Some(result?))
    }
}

impl Drop for MissingGenerationCaptureWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Generator and restored saved terrain are still read-only. Live inputs,
/// lighting, generation completeness and save dependencies remain unchecked.
pub(crate) struct PreparedMissingGeneration {
    schedule: native_session::worldgen::schedule::GenerationSchedule,
    generator: crate::fresh_generation::existing::PreparedExistingGenerator,
    terrain: crate::fresh_generation::existing::RestoredSavedTerrain,
    observed: MissingGenerationTargets,
}

impl PreparedMissingGeneration {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.observed.is_current(streamer, session)
    }

    pub fn targets(&self) -> &[ChunkPos] {
        self.observed.targets()
    }

    /// The returned observation must be rechecked alongside the independent
    /// live-state and disk guards before generated data is applied or saved.
    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<(
        native_session::worldgen::schedule::GenerationSchedule,
        crate::fresh_generation::existing::PreparedExistingGenerator,
        crate::fresh_generation::existing::RestoredSavedTerrain,
        MissingGenerationTargets,
    )> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("prepared missing generation is stale");
        }
        Ok((self.schedule, self.generator, self.terrain, self.observed))
    }
}

pub(crate) struct MissingGenerationPrepareStartError {
    pub captured: CapturedMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationPrepareWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PreparedMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationPrepareWorker {
    /// Keep the input available for retry if a worker cannot be started.
    pub fn start(
        captured: CapturedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        minecraft_dir: std::path::PathBuf,
    ) -> std::result::Result<Self, MissingGenerationPrepareStartError> {
        if !captured.is_current(streamer, session) {
            return Err(MissingGenerationPrepareStartError {
                captured,
                error: anyhow::anyhow!("missing generation capture is stale"),
            });
        }
        let observed = captured.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            captured,
            move |captured| {
                let work = (|| -> Result<PreparedMissingGeneration> {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation preparation cancelled"
                    );
                    anyhow::ensure!(
                        captured.observed.stamp.is_current(),
                        "missing generation capture is stale"
                    );
                    let CapturedMissingGeneration {
                        schedule,
                        context,
                        observed,
                    } = captured;
                    let mut generator =
                        crate::fresh_generation::existing::prepare_existing_generator(
                            context,
                            &minecraft_dir,
                        )?;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation preparation cancelled"
                    );
                    let terrain = generator.restore_captured_terrain()?;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "generation preparation cancelled"
                    );
                    anyhow::ensure!(
                        observed.stamp.is_current(),
                        "missing generation capture is stale"
                    );
                    Ok(PreparedMissingGeneration {
                        schedule,
                        generator,
                        terrain,
                        observed,
                    })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-prepare".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(captured, error)| MissingGenerationPrepareStartError {
            captured,
            error: anyhow::Error::new(error).context("cannot start missing generation preparation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<PreparedMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("missing generation preparation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(prepared) = result {
                crate::generation_staging::discard_async(prepared);
            }
            anyhow::bail!("missing generation preparation was cancelled or became stale");
        }
        Ok(Some(result?))
    }
}

impl Drop for MissingGenerationPrepareWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Biomes and their generator remain isolated until live and disk inputs are
/// independently revalidated and the remaining generation stages complete.
pub(crate) struct BiomedMissingGeneration {
    work: crate::fresh_generation::existing::CapturedBiomeSchedule,
    generator: crate::fresh_generation::existing::PreparedExistingGenerator,
    terrain: crate::fresh_generation::existing::RestoredSavedTerrain,
    live_terrain: crate::fresh_generation::existing::LiveGenerationTerrainStage,
    evaluator: native_resources::density::DensityEvaluator,
    observed: MissingGenerationTargets,
}

impl BiomedMissingGeneration {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.observed.is_current(streamer, session)
            && self
                .generator
                .verify_live_terrain_stage(session, &self.live_terrain)
                .is_ok()
    }

    pub fn targets(&self) -> &[ChunkPos] {
        self.observed.targets()
    }

    #[cfg(test)]
    pub(crate) fn biome_chunk(
        &self,
        position: ChunkPos,
    ) -> Option<Arc<native_session::worldgen::QuartBiomeChunk>> {
        self.work.biomes().chunk([position.x, position.z]).cloned()
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<(
        crate::fresh_generation::existing::CapturedBiomeSchedule,
        crate::fresh_generation::existing::PreparedExistingGenerator,
        crate::fresh_generation::existing::RestoredSavedTerrain,
        crate::fresh_generation::existing::LiveGenerationTerrainStage,
        native_resources::density::DensityEvaluator,
        MissingGenerationTargets,
    )> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("biome generation is stale");
        }
        Ok((
            self.work,
            self.generator,
            self.terrain,
            self.live_terrain,
            self.evaluator,
            self.observed,
        ))
    }
}

pub(crate) struct MissingGenerationBiomeStartError {
    pub prepared: PreparedMissingGeneration,
    pub error: anyhow::Error,
}

impl MissingGenerationBiomeStartError {
    /// A transient input can be retried at a later tick with the returned
    /// capture, provided that capture is still current.
    pub fn pending(&self) -> Option<native_session::loaded::GenerationTerrainPending> {
        self.error
            .downcast_ref::<native_session::loaded::GenerationTerrainPending>()
            .copied()
    }
}

pub(crate) struct MissingGenerationBiomeWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<BiomedMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationBiomeWorker {
    /// Retain the prepared capture if the worker cannot be started.
    pub fn start(
        prepared: PreparedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> std::result::Result<Self, MissingGenerationBiomeStartError> {
        if !prepared.is_current(streamer, session) {
            return Err(MissingGenerationBiomeStartError {
                prepared,
                error: anyhow::anyhow!("prepared missing generation is stale"),
            });
        }
        let live_draft = match prepared.generator.capture_live_terrain_stage_draft(
            session,
            &prepared.terrain,
            &prepared.schedule,
        ) {
            Ok(draft) => draft,
            Err(error) => {
                return Err(MissingGenerationBiomeStartError {
                    prepared,
                    error: error.context("cannot capture intermediate live terrain"),
                });
            }
        };
        let observed = prepared.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            (prepared, live_draft),
            move |(prepared, live_draft)| {
                let result = (|| -> Result<BiomedMissingGeneration> {
                    use native_session::worldgen::schedule::GenerationStage;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "biome generation cancelled"
                    );
                    anyhow::ensure!(
                        prepared.observed.stamp.is_current(),
                        "prepared missing generation is stale"
                    );
                    let PreparedMissingGeneration {
                        schedule,
                        mut generator,
                        terrain,
                        observed,
                    } = prepared;
                    let live_terrain = live_draft.validate_checked(|| {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "biome generation cancelled"
                        );
                        anyhow::ensure!(
                            observed.stamp.is_current(),
                            "prepared missing generation is stale"
                        );
                        Ok(())
                    })?;
                    let mut work =
                        generator.begin_captured_generation_schedule_checked(schedule, || {
                            anyhow::ensure!(
                                !worker_cancelled.load(Ordering::Acquire),
                                "biome generation cancelled"
                            );
                            anyhow::ensure!(
                                observed.stamp.is_current(),
                                "prepared missing generation is stale"
                            );
                            Ok(())
                        })?;
                    let positions: Vec<_> = work
                        .schedule()
                        .requirements()
                        .filter_map(|(pos, required)| {
                            (required >= GenerationStage::Biomes
                                && work
                                    .schedule()
                                    .completed(pos)
                                    .is_some_and(|stage| stage < GenerationStage::Biomes))
                            .then_some(pos)
                        })
                        .collect();
                    let mut evaluator = native_resources::density::DensityEvaluator::default();
                    for position in positions {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "biome generation cancelled"
                        );
                        anyhow::ensure!(
                            observed.stamp.is_current(),
                            "prepared missing generation is stale"
                        );
                        generator.run_captured_biomes(&mut work, &mut evaluator, position)?;
                    }
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "biome generation cancelled"
                    );
                    anyhow::ensure!(
                        observed.stamp.is_current(),
                        "prepared missing generation is stale"
                    );
                    Ok(BiomedMissingGeneration {
                        work,
                        generator,
                        terrain,
                        live_terrain,
                        evaluator,
                        observed,
                    })
                })();
                let _ = sender.send(result);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-biomes".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|((prepared, _), error)| MissingGenerationBiomeStartError {
            prepared,
            error: anyhow::Error::new(error).context("cannot start biome generation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<BiomedMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("biome generation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(work) = result {
                crate::generation_staging::discard_async(work);
            }
            anyhow::bail!("biome generation was cancelled or became stale");
        }
        let work = result?;
        if !work.is_current(streamer, session) {
            crate::generation_staging::discard_async(work);
            anyhow::bail!("biome generation live inputs became stale");
        }
        Ok(Some(work))
    }
}

impl Drop for MissingGenerationBiomeWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// A bounded terrain pass. Saved terrain remains separate and needs its own
/// restoration and live-state validation before later stages can use it.
pub(crate) struct TerrainBatchMissingGeneration {
    state: BiomedMissingGeneration,
    generated: Vec<ChunkPos>,
    saved: Vec<(
        ChunkPos,
        native_session::worldgen::schedule::GenerationStage,
    )>,
    remaining: usize,
}

impl TerrainBatchMissingGeneration {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.state.is_current(streamer, session)
    }
    pub fn generated(&self) -> &[ChunkPos] {
        &self.generated
    }
    pub fn saved(
        &self,
    ) -> &[(
        ChunkPos,
        native_session::worldgen::schedule::GenerationStage,
    )] {
        &self.saved
    }
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    /// Continue with the same generator and evaluator after rechecking the
    /// observed targets. This does not establish live or save safety.
    pub fn into_checked_state(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<BiomedMissingGeneration> {
        if !self.state.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("terrain generation is stale");
        }
        Ok(self.state)
    }
}

pub(crate) struct MissingGenerationTerrainStartError {
    pub biomed: BiomedMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationTerrainWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<TerrainBatchMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationTerrainWorker {
    /// For multiple structure keys, infer an order only when all possible
    /// orders have identical terrain contributions. Otherwise the caller
    /// must supply the corresponding Java iteration order.
    pub fn start(
        biomed: BiomedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        limit: usize,
        structure_orders: BTreeMap<ChunkPos, Vec<native_resources::packs::ResourceId>>,
    ) -> std::result::Result<Self, MissingGenerationTerrainStartError> {
        if !biomed.is_current(streamer, session) || limit == 0 {
            let error = if limit == 0 {
                "terrain generation limit must be positive"
            } else {
                "biome generation is stale"
            };
            return Err(MissingGenerationTerrainStartError {
                biomed,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = biomed.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            biomed,
            move |mut state| {
                let result = (|| -> Result<TerrainBatchMissingGeneration> {
                    use crate::fresh_generation::existing::CapturedTerrainInput;
                    use native_session::worldgen::schedule::GenerationStage;
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "terrain generation cancelled"
                    );
                    anyhow::ensure!(
                        state.observed.stamp.is_current(),
                        "biome generation is stale"
                    );
                    let mut seen = BTreeSet::new();
                    let positions: Vec<_> = state
                        .observed
                        .targets()
                        .iter()
                        .copied()
                        .chain(state.work.schedule().requirements().filter_map(
                            |(pos, required)| (required >= GenerationStage::Terrain).then_some(pos),
                        ))
                        .filter(|pos| seen.insert(*pos))
                        .collect();
                    let mut generated = Vec::new();
                    let mut saved = Vec::new();
                    let mut remaining = 0;
                    for position in positions {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "terrain generation cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "biome generation is stale"
                        );
                        if state
                            .work
                            .schedule()
                            .completed(position)
                            .is_some_and(|stage| stage >= GenerationStage::Terrain)
                        {
                            continue;
                        }
                        let input = state
                            .generator
                            .captured_terrain_input(&state.work, position)?;
                        let (resume, keys) = match input {
                            CapturedTerrainInput::Saved { stage } => {
                                anyhow::ensure!(
                                    state.terrain.world().chunks.contains_key(&position),
                                    "saved terrain was not restored"
                                );
                                saved.push((position, stage));
                                continue;
                            }
                            CapturedTerrainInput::New { structure_keys } => (false, structure_keys),
                            CapturedTerrainInput::Resume { structure_keys } => {
                                (true, structure_keys)
                            }
                        };
                        if generated.len() == limit {
                            remaining += 1;
                            continue;
                        }
                        let inferred_order;
                        let order = if let Some(order) = structure_orders.get(&position) {
                            let actual: BTreeSet<_> = order.iter().cloned().collect();
                            let expected: BTreeSet<_> = keys.iter().cloned().collect();
                            anyhow::ensure!(
                                order.len() == actual.len() && actual == expected,
                                "structure order does not cover references exactly"
                            );
                            order.as_slice()
                        } else if keys.len() <= 1 {
                            keys.as_slice()
                        } else {
                            inferred_order = state
                                .generator
                                .unambiguous_captured_terrain_order(&state.work, position)?
                                .with_context(|| {
                                    format!(
                                        "Java structure order is required for terrain {},{}",
                                        position.x, position.z
                                    )
                                })?;
                            inferred_order.as_slice()
                        };
                        if resume {
                            state.generator.run_captured_saved_terrain(
                                &mut state.work,
                                &mut state.evaluator,
                                position,
                                order,
                            )?;
                        } else {
                            state
                                .generator
                                .run_captured_new_terrain_with_structure_order(
                                    &mut state.work,
                                    &mut state.evaluator,
                                    position,
                                    order,
                                )?;
                        }
                        generated.push(position);
                    }
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "terrain generation cancelled"
                    );
                    anyhow::ensure!(
                        state.observed.stamp.is_current(),
                        "biome generation is stale"
                    );
                    Ok(TerrainBatchMissingGeneration {
                        state,
                        generated,
                        saved,
                        remaining,
                    })
                })();
                let _ = sender.send(result);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-terrain".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(biomed, error)| MissingGenerationTerrainStartError {
            biomed,
            error: anyhow::Error::new(error).context("cannot start terrain generation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<TerrainBatchMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("terrain generation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(work) = result {
                crate::generation_staging::discard_async(work);
            }
            anyhow::bail!("terrain generation was cancelled or became stale");
        }
        let work = result?;
        if !work.is_current(streamer, session) {
            crate::generation_staging::discard_async(work);
            anyhow::bail!("terrain generation live inputs became stale");
        }
        Ok(Some(work))
    }
}

impl Drop for MissingGenerationTerrainWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Terrain assembled against one live block snapshot. It cannot advance to
/// features, lighting, play or saving until the remaining state is bound.
pub(crate) struct StagedMissingTerrain {
    batch: crate::fresh_generation::existing::StagedLiveTerrainBatch,
    queued_light: Option<crate::fresh_generation::existing::CapturedQueuedLight>,
    sealed_light: Option<crate::fresh_generation::existing::CapturedStagedLight>,
    light_stamp: Option<native_session::observed_terrain::SessionLightReplayStamp>,
    generator: crate::fresh_generation::existing::PreparedExistingGenerator,
    restored: crate::fresh_generation::existing::RestoredSavedTerrain,
    evaluator: native_resources::density::DensityEvaluator,
    live: crate::fresh_generation::existing::LiveGenerationTerrainStage,
    observed: MissingGenerationTargets,
}

impl StagedMissingTerrain {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.observed.is_current(streamer, session)
            && self.batch.verify_observed_light_context().is_ok()
            && !(self.queued_light.is_some() && self.sealed_light.is_some())
            && self
                .sealed_light
                .as_ref()
                .is_none_or(|light| self.batch.matches_sealed_observed_light(light))
            && self
                .light_stamp
                .as_ref()
                .is_none_or(|stamp| session.verify_terrain_light_stamp(stamp).is_ok())
            && self
                .generator
                .verify_live_terrain_stage(session, &self.live)
                .is_ok()
    }

    pub fn snapshot(&self) -> Arc<World> {
        self.batch.snapshot()
    }

    #[cfg(test)]
    pub(crate) fn recorded_generated_entities(
        &self,
        position: ChunkPos,
    ) -> Result<&[native_persistence::nbt::Tag]> {
        self.batch.recorded_generated_entities(position)
    }

    pub fn heightmaps(&self, position: ChunkPos) -> Result<native_persistence::nbt::Tag> {
        self.batch.heightmaps(position)
    }

    pub fn biome_chunk(
        &self,
        position: ChunkPos,
    ) -> Option<Arc<native_session::worldgen::QuartBiomeChunk>> {
        self.batch.biome_chunk(position)
    }

    pub fn completed_stage(
        &self,
        position: ChunkPos,
    ) -> Option<native_session::worldgen::schedule::GenerationStage> {
        self.batch.completed_stage(position)
    }

    pub fn ready_features(&self) -> Vec<ChunkPos> {
        self.batch.ready_features()
    }

    pub fn unfinished_features(&self) -> Vec<ChunkPos> {
        self.batch.unfinished_features()
    }

    pub fn feature_order(&self) -> &[ChunkPos] {
        self.batch.feature_order()
    }

    pub fn ready_queued_light(&self, position: ChunkPos, operation: StagedLightOperation) -> bool {
        let available = self.queued_light.is_some()
            || (self.sealed_light.is_some() && operation == StagedLightOperation::Propagate);
        available && self.batch.ready_queued_light(position, operation.stage())
    }

    fn seal_observed_light(&mut self) -> Result<()> {
        if let Some(light) = &self.sealed_light {
            return self.batch.verify_sealed_observed_light(light);
        }
        let light = self
            .queued_light
            .take()
            .context("observed light is not bound")?;
        match self.batch.try_seal_observed_light(light) {
            Ok(sealed) => {
                self.sealed_light = Some(sealed);
                Ok(())
            }
            Err((light, error)) => {
                self.queued_light = Some(light);
                Err(error)
            }
        }
    }

    /// Bind a previously verified revision. The caller must revalidate its
    /// session stamp before accepting or publishing this detached work.
    fn bind_verified_observed_engine(
        &mut self,
        engine: &native_session::worldgen::QueuedGenerationLightEngine,
        world: &Arc<World>,
        stamp: native_session::observed_terrain::SessionLightReplayStamp,
        check: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.queued_light.is_none() && self.sealed_light.is_none(),
            "observed light is already bound"
        );
        engine.verify_complete_saved_world(world)?;
        let light =
            self.generator
                .bind_staged_live_observed_engine(&mut self.batch, engine, check)?;
        self.queued_light = Some(light);
        self.light_stamp = Some(stamp);
        Ok(())
    }
}

pub(crate) struct MissingGenerationObservedLightStartError {
    pub terrain: StagedMissingTerrain,
    pub error: anyhow::Error,
}

pub(crate) enum MissingGenerationObservedLightResult {
    Completed(StagedMissingTerrain),
    Failed {
        terrain: StagedMissingTerrain,
        error: anyhow::Error,
    },
}

/// Bind a shared observed light revision without scanning generation terrain
/// on the simulation thread. A returned result is still a private draft.
pub(crate) struct MissingGenerationObservedLightWorker {
    observed: MissingGenerationTargets,
    stamp: native_session::observed_terrain::SessionLightReplayStamp,
    cancelled: Arc<AtomicBool>,
    result: Receiver<MissingGenerationObservedLightResult>,
    finished: bool,
}

impl MissingGenerationObservedLightWorker {
    pub fn start(
        terrain: StagedMissingTerrain,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        observation: &native_session::observed_terrain::TerrainObservation,
        replay: &native_session::observed_terrain::SessionLightReplay,
    ) -> std::result::Result<Self, MissingGenerationObservedLightStartError> {
        let verified = (|| -> Result<_> {
            anyhow::ensure!(
                terrain.is_current(streamer, session),
                "staged terrain is stale"
            );
            anyhow::ensure!(
                terrain.queued_light.is_none(),
                "observed light is already bound"
            );
            session.verify_terrain_light_replay(observation, replay)?;
            let stamp = replay.stamp(observation)?;
            session.verify_terrain_light_stamp(&stamp)?;
            Ok(stamp)
        })();
        let stamp = match verified {
            Ok(stamp) => stamp,
            Err(error) => return Err(MissingGenerationObservedLightStartError { terrain, error }),
        };
        let observed = terrain.observed.clone();
        let engine = replay.engine_snapshot();
        let world = Arc::clone(replay.world());
        let worker_stamp = stamp.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            (terrain, engine, world, worker_stamp),
            move |(mut terrain, engine, world, stamp)| {
                let work = (|| -> Result<()> {
                    let observed = terrain.observed.clone();
                    let mut check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire)
                                && observed.stamp.is_current(),
                            "observed light binding was cancelled or became stale"
                        );
                        Ok(())
                    };
                    check()?;
                    terrain.bind_verified_observed_engine(&engine, &world, stamp, &mut check)?;
                    check()?;
                    Ok(())
                })();
                let outcome = match work {
                    Ok(()) => MissingGenerationObservedLightResult::Completed(terrain),
                    Err(error) => MissingGenerationObservedLightResult::Failed { terrain, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-observed-light".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|((terrain, _, _, _), error)| {
            MissingGenerationObservedLightStartError {
                terrain,
                error: anyhow::Error::new(error).context("cannot start observed light binding"),
            }
        })?;
        Ok(Self {
            observed,
            stamp,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<MissingGenerationObservedLightResult>> {
        if self.finished {
            return Ok(None);
        }
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || session.verify_terrain_light_stamp(&self.stamp).is_err()
        {
            self.cancel();
            self.finished = true;
            crate::generation_staging::discard_receiver(&mut self.result);
            anyhow::bail!("observed light binding was cancelled or became stale");
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("observed light binding stopped unexpectedly");
            }
        };
        self.finished = true;
        let terrain = match &result {
            MissingGenerationObservedLightResult::Completed(terrain)
            | MissingGenerationObservedLightResult::Failed { terrain, .. } => terrain,
        };
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || session.verify_terrain_light_stamp(&self.stamp).is_err()
            || !terrain.is_current(streamer, session)
        {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("observed light binding was cancelled or became stale");
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationObservedLightWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingGenerationStagedAssemblyStartError {
    pub terrain: TerrainBatchMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationStagedAssemblyWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<StagedMissingTerrain>>,
    finished: bool,
}

impl MissingGenerationStagedAssemblyWorker {
    pub fn start(
        terrain: TerrainBatchMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> std::result::Result<Self, MissingGenerationStagedAssemblyStartError> {
        if !terrain.is_current(streamer, session) || terrain.remaining != 0 {
            let error = if terrain.remaining != 0 {
                "terrain generation is incomplete"
            } else {
                "terrain generation is stale"
            };
            return Err(MissingGenerationStagedAssemblyStartError {
                terrain,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = terrain.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |terrain| {
                let result = (|| -> Result<StagedMissingTerrain> {
                    let TerrainBatchMissingGeneration { state, saved, .. } = terrain;
                    let BiomedMissingGeneration {
                        work,
                        mut generator,
                        terrain: restored,
                        live_terrain: live,
                        evaluator,
                        observed,
                    } = state;
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "staged terrain assembly cancelled"
                        );
                        anyhow::ensure!(observed.stamp.is_current(), "terrain generation is stale");
                        Ok(())
                    };
                    let batch = generator.assemble_captured_terrain_with_live_stage_checked(
                        work,
                        &restored,
                        &live,
                        saved.into_iter().map(|(position, _)| position),
                        check,
                    )?;
                    Ok(StagedMissingTerrain {
                        batch,
                        queued_light: None,
                        sealed_light: None,
                        light_stamp: None,
                        generator,
                        restored,
                        evaluator,
                        live,
                        observed,
                    })
                })();
                let _ = sender.send(result);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-live-terrain".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(terrain, error)| MissingGenerationStagedAssemblyStartError {
                terrain,
                error: anyhow::Error::new(error).context("cannot start staged terrain assembly"),
            },
        )?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<StagedMissingTerrain>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("staged terrain assembly stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(batch) = result {
                crate::generation_staging::discard_async(batch);
            }
            anyhow::bail!("staged terrain assembly was cancelled or became stale");
        }
        let staged = result?;
        if !staged.is_current(streamer, session) {
            crate::generation_staging::discard_async(staged);
            anyhow::bail!("live terrain changed during staged assembly");
        }
        Ok(Some(staged))
    }
}

impl Drop for MissingGenerationStagedAssemblyWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Feature output based on the staged live blocks. Additional live inputs,
/// lighting and side effects remain unverified and cannot be published.
pub(crate) enum StagedMissingFeatureResult {
    Completed {
        terrain: StagedMissingTerrain,
        position: ChunkPos,
        placements: Vec<bool>,
    },
    Failed {
        terrain: StagedMissingTerrain,
        error: anyhow::Error,
    },
}

pub(crate) struct StagedMissingFeatureStartError {
    pub terrain: StagedMissingTerrain,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationStagedFeatureWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<StagedMissingFeatureResult>,
    finished: bool,
}

impl MissingGenerationStagedFeatureWorker {
    /// A feature that needs light is rejected unless an observed engine was
    /// bound to the same terrain revision. Ocean ruin spawns sample the live
    /// session environment without sharing its mutable game state.
    pub fn start(
        terrain: StagedMissingTerrain,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        position: ChunkPos,
    ) -> std::result::Result<Self, StagedMissingFeatureStartError> {
        let error = if !terrain.is_current(streamer, session) {
            Some(anyhow::anyhow!("staged terrain is stale"))
        } else if terrain.sealed_light.is_some() {
            Some(anyhow::anyhow!("feature generation is already sealed"))
        } else {
            terrain.batch.require_ready_features(position).err()
        };
        if let Some(error) = error {
            return Err(StagedMissingFeatureStartError { terrain, error });
        }
        let observed = terrain.observed.clone();
        let environment = session.live_generation_environment();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |mut terrain| {
                let result = (|| -> Result<Vec<bool>> {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire),
                        "staged feature generation cancelled"
                    );
                    anyhow::ensure!(
                        terrain.observed.stamp.is_current(),
                        "staged terrain is stale"
                    );
                    let placements = terrain
                        .generator
                        .run_staged_live_features_with_session_environment(
                            &mut terrain.batch,
                            position,
                            terrain.queued_light.as_mut(),
                            &environment,
                        )?;
                    terrain.batch.refresh_observed_light_context()?;
                    Ok(placements)
                })();
                let outcome = match result {
                    Ok(placements) => StagedMissingFeatureResult::Completed {
                        terrain,
                        position,
                        placements,
                    },
                    Err(error) => StagedMissingFeatureResult::Failed { terrain, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-live-features".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(terrain, error)| StagedMissingFeatureStartError {
            terrain,
            error: anyhow::Error::new(error).context("cannot start staged feature generation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<StagedMissingFeatureResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("staged feature generation stopped unexpectedly");
            }
        };
        self.finished = true;
        let current = match &result {
            StagedMissingFeatureResult::Completed { terrain, .. }
            | StagedMissingFeatureResult::Failed { terrain, .. } => {
                terrain.is_current(streamer, session)
            }
        };
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || !current
        {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("staged feature generation was cancelled or became stale");
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationStagedFeatureWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StagedLightOperation {
    Initialize,
    Propagate,
}

impl StagedLightOperation {
    fn stage(self) -> native_session::worldgen::schedule::GenerationStage {
        use native_session::worldgen::schedule::GenerationStage;
        match self {
            Self::Initialize => GenerationStage::InitializeLight,
            Self::Propagate => GenerationStage::Light,
        }
    }
}

pub(crate) struct MissingGenerationStagedLightStartError {
    pub terrain: StagedMissingTerrain,
    pub error: anyhow::Error,
}

/// A light operation and its still-private terrain. The caller must keep the
/// observed engine and remaining live and save checks with this result.
pub(crate) enum StagedMissingLightResult {
    Completed {
        terrain: StagedMissingTerrain,
        position: ChunkPos,
        operation: StagedLightOperation,
        visible: Option<native_world::generation_light::VisibleLightSnapshot>,
    },
    Failed {
        terrain: StagedMissingTerrain,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationStagedLightWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<StagedMissingLightResult>,
    finished: bool,
}

impl MissingGenerationStagedLightWorker {
    /// Run one caller-ordered light operation off the simulation thread.
    /// A failure returns the private terrain and observed engine for retry.
    pub fn start(
        terrain: StagedMissingTerrain,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        position: ChunkPos,
        operation: StagedLightOperation,
    ) -> std::result::Result<Self, MissingGenerationStagedLightStartError> {
        let error = if !terrain.is_current(streamer, session) {
            Some("staged terrain is stale")
        } else if terrain.queued_light.is_none() && terrain.sealed_light.is_none() {
            Some("observed light is not bound")
        } else if operation == StagedLightOperation::Initialize && terrain.queued_light.is_none() {
            Some("observed light initialization is already sealed")
        } else if !terrain.ready_queued_light(position, operation) {
            Some("queued light dependencies are incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationStagedLightStartError {
                terrain,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = terrain.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |mut terrain| {
                let work =
                    (|| -> Result<Option<native_world::generation_light::VisibleLightSnapshot>> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "staged light operation cancelled"
                        );
                        anyhow::ensure!(
                            terrain.observed.stamp.is_current(),
                            "staged terrain is stale"
                        );
                        let visible = match operation {
                            StagedLightOperation::Initialize => {
                                let light = terrain
                                    .queued_light
                                    .as_mut()
                                    .context("observed light is not bound")?;
                                terrain.generator.initialize_staged_live_queued_light(
                                    &mut terrain.batch,
                                    light,
                                    position,
                                )?;
                                None
                            }
                            StagedLightOperation::Propagate => {
                                if let Some(light) = &mut terrain.queued_light {
                                    Some(terrain.generator.propagate_staged_live_queued_light(
                                        &mut terrain.batch,
                                        light,
                                        position,
                                    )?)
                                } else {
                                    let light = terrain
                                        .sealed_light
                                        .as_mut()
                                        .context("observed light is not bound")?;
                                    Some(terrain.generator.propagate_staged_live_light(
                                        &mut terrain.batch,
                                        light,
                                        position,
                                    )?)
                                }
                            }
                        };
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire)
                                && terrain.observed.stamp.is_current(),
                            "staged light operation was cancelled or became stale"
                        );
                        Ok(visible)
                    })();
                let outcome = match work {
                    Ok(visible) => StagedMissingLightResult::Completed {
                        terrain,
                        position,
                        operation,
                        visible,
                    },
                    Err(error) => StagedMissingLightResult::Failed { terrain, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-staged-light".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(terrain, error)| MissingGenerationStagedLightStartError {
            terrain,
            error: anyhow::Error::new(error).context("cannot start staged light operation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<StagedMissingLightResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("staged light operation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("staged light operation was cancelled or became stale");
        }
        let terrain = match &result {
            StagedMissingLightResult::Completed { terrain, .. }
            | StagedMissingLightResult::Failed { terrain, .. } => terrain,
        };
        if !terrain.is_current(streamer, session) {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("live generation inputs changed during staged light operation");
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationStagedLightWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingGenerationObservedDraftStartError {
    pub terrain: StagedMissingTerrain,
    pub error: anyhow::Error,
}

/// A LIGHT-stage document remains tied to the detached terrain and observed
/// engine. It does not authorize a live-world update or a disk write.
pub(crate) enum StagedMissingObservedDraftResult {
    Completed {
        terrain: StagedMissingTerrain,
        position: ChunkPos,
        draft: crate::fresh_generation::existing::CapturedNewLitDraft,
    },
    Failed {
        terrain: StagedMissingTerrain,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationObservedDraftWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<StagedMissingObservedDraftResult>,
    finished: bool,
}

impl MissingGenerationObservedDraftWorker {
    /// Seal observed light and prepare one private chunk document off-thread.
    /// Failed work retains its engine and terrain for a possible retry.
    pub fn start(
        terrain: StagedMissingTerrain,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        position: ChunkPos,
        last_update: i64,
    ) -> std::result::Result<Self, MissingGenerationObservedDraftStartError> {
        use native_session::worldgen::schedule::GenerationStage;
        let error = if !terrain.is_current(streamer, session) {
            Some("staged terrain is stale")
        } else if terrain.queued_light.is_none() && terrain.sealed_light.is_none() {
            Some("observed light is not bound")
        } else if terrain
            .completed_stage(position)
            .is_none_or(|stage| stage < GenerationStage::Light)
        {
            Some("light generation is incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationObservedDraftStartError {
                terrain,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = terrain.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |mut terrain| {
                let work = (|| -> Result<_> {
                    let observed = terrain.observed.clone();
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "observed light draft cancelled"
                        );
                        anyhow::ensure!(observed.stamp.is_current(), "staged terrain is stale");
                        Ok(())
                    };
                    check()?;
                    terrain.seal_observed_light()?;
                    check()?;
                    let light = terrain
                        .sealed_light
                        .as_ref()
                        .context("observed light is not sealed")?;
                    let draft = terrain.generator.draft_staged_live_new_lit_chunk(
                        &terrain.batch,
                        light,
                        native_persistence::world::ChunkPos {
                            x: position.x,
                            z: position.z,
                        },
                        last_update,
                    )?;
                    check()?;
                    Ok(draft)
                })();
                let outcome = match work {
                    Ok(draft) => StagedMissingObservedDraftResult::Completed {
                        terrain,
                        position,
                        draft,
                    },
                    Err(error) => StagedMissingObservedDraftResult::Failed { terrain, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-observed-draft".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(terrain, error)| MissingGenerationObservedDraftStartError {
                terrain,
                error: anyhow::Error::new(error).context("cannot start observed light draft"),
            },
        )?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<StagedMissingObservedDraftResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("observed light draft stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("observed light draft was cancelled or became stale");
        }
        let current = match &result {
            StagedMissingObservedDraftResult::Completed { terrain, draft, .. } => {
                terrain.is_current(streamer, session)
                    && terrain
                        .sealed_light
                        .as_ref()
                        .is_some_and(|light| terrain.batch.matches_observed_lit_draft(light, draft))
            }
            StagedMissingObservedDraftResult::Failed { terrain, .. } => {
                terrain.is_current(streamer, session)
            }
        };
        if !current {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("live inputs changed during observed light drafting");
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationObservedDraftWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Private generation data. Saved-source captures also guard POI and supported
/// entities; observed captures retain their terrain and light observations.
/// Later stages still need independent checks before attaching or writing.
pub(crate) struct AssembledMissingGeneration {
    batch: crate::fresh_generation::existing::CapturedTerrainBatch,
    generator: crate::fresh_generation::existing::PreparedExistingGenerator,
    restored: crate::fresh_generation::existing::RestoredSavedTerrain,
    evaluator: native_resources::density::DensityEvaluator,
    observed: MissingGenerationTargets,
    live: AssembledGenerationLive,
    expanded_live: Vec<Arc<ExpandedGenerationLiveGuards>>,
}

/// Live dependencies introduced after the original generation capture.
/// Every later owner of the batch must retain and recheck these guards.
struct ExpandedGenerationLiveGuards {
    terrain: native_session::loaded::GenerationTerrainStage,
    entities: Option<native_session::loaded::GenerationEntityGuard>,
    poi: Option<native_session::loaded::GenerationPoiGuard>,
}

impl ExpandedGenerationLiveGuards {
    fn is_current(&self, session: &LoadedSession) -> bool {
        session
            .verify_generation_terrain_stage(&self.terrain)
            .is_ok()
            && self
                .entities
                .as_ref()
                .is_none_or(|guard| session.verify_generation_entities(guard).is_ok())
            && self
                .poi
                .as_ref()
                .is_none_or(|guard| session.verify_generation_poi(guard).is_ok())
    }
}

enum AssembledGenerationLive {
    Saved(crate::fresh_generation::existing::LiveGenerationInputs),
    Observed {
        terrain: crate::fresh_generation::existing::LiveGenerationTerrainStage,
        light_stamp: native_session::observed_terrain::SessionLightReplayStamp,
        features: crate::fresh_generation::existing::CapturedObservedFeatureProvenance,
    },
}

impl AssembledMissingGeneration {
    fn is_observed(&self) -> bool {
        matches!(&self.live, AssembledGenerationLive::Observed { .. })
    }

    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.observed.is_current(streamer, session)
            && self
                .expanded_live
                .iter()
                .all(|guard| guard.is_current(session))
            && match &self.live {
                AssembledGenerationLive::Saved(live) => {
                    self.generator.verify_live_inputs(session, live).is_ok()
                }
                AssembledGenerationLive::Observed {
                    terrain,
                    light_stamp,
                    features,
                } => {
                    self.generator
                        .verify_live_terrain_stage(session, terrain)
                        .is_ok()
                        && session.verify_terrain_light_stamp(light_stamp).is_ok()
                        && features.matches_batch(&self.batch)
                }
            }
    }

    pub fn batch(&self) -> &crate::fresh_generation::existing::CapturedTerrainBatch {
        &self.batch
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<(
        crate::fresh_generation::existing::CapturedTerrainBatch,
        crate::fresh_generation::existing::PreparedExistingGenerator,
        crate::fresh_generation::existing::RestoredSavedTerrain,
        native_resources::density::DensityEvaluator,
        MissingGenerationTargets,
        crate::fresh_generation::existing::LiveGenerationInputs,
    )> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("terrain assembly is stale");
        }
        if self.is_observed() {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("observed generation context must be retained");
        }
        if !self.expanded_live.is_empty() {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("expanded generation guards must be retained");
        }
        let AssembledGenerationLive::Saved(live) = self.live else {
            unreachable!("observed generation was rejected")
        };
        Ok((
            self.batch,
            self.generator,
            self.restored,
            self.evaluator,
            self.observed,
            live,
        ))
    }
}

pub(crate) struct MissingGenerationAssemblyStartError {
    pub terrain: TerrainBatchMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationAssemblyWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<AssembledMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationAssemblyWorker {
    pub fn start(
        terrain: TerrainBatchMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> std::result::Result<Self, MissingGenerationAssemblyStartError> {
        if !terrain.is_current(streamer, session) || terrain.remaining != 0 {
            let error = if terrain.remaining != 0 {
                "terrain generation is incomplete"
            } else {
                "terrain generation is stale"
            };
            return Err(MissingGenerationAssemblyStartError {
                terrain,
                error: anyhow::anyhow!(error),
            });
        }
        let live = match terrain
            .state
            .generator
            .capture_live_inputs_with_deferred_shapes(session, &terrain.state.terrain)
        {
            Ok(live) => live,
            Err(error) => {
                return Err(MissingGenerationAssemblyStartError {
                    terrain,
                    error: error.context("cannot bind live generation inputs"),
                });
            }
        };
        let observed = terrain.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |terrain| {
                let result = (|| -> Result<AssembledMissingGeneration> {
                    let TerrainBatchMissingGeneration { state, saved, .. } = terrain;
                    let BiomedMissingGeneration {
                        work,
                        generator,
                        terrain: restored,
                        live_terrain: _,
                        evaluator,
                        observed,
                    } = state;
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "terrain assembly cancelled"
                        );
                        anyhow::ensure!(observed.stamp.is_current(), "terrain generation is stale");
                        Ok(())
                    };
                    let batch = generator.assemble_captured_terrain_with_saved_checked(
                        work,
                        &restored,
                        saved.into_iter().map(|(position, _)| position),
                        check,
                    )?;
                    Ok(AssembledMissingGeneration {
                        batch,
                        generator,
                        restored,
                        evaluator,
                        observed,
                        live: AssembledGenerationLive::Saved(live),
                        expanded_live: Vec::new(),
                    })
                })();
                let _ = sender.send(result);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-assembly".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(terrain, error)| MissingGenerationAssemblyStartError {
            terrain,
            error: anyhow::Error::new(error).context("cannot start terrain assembly"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<AssembledMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("terrain assembly stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(batch) = result {
                crate::generation_staging::discard_async(batch);
            }
            anyhow::bail!("terrain assembly was cancelled or became stale");
        }
        let assembled = result?;
        if !assembled.is_current(streamer, session) {
            crate::generation_staging::discard_async(assembled);
            anyhow::bail!("live generation inputs changed during terrain assembly");
        }
        Ok(Some(assembled))
    }
}

impl Drop for MissingGenerationAssemblyWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Result of one feature pass; this is not yet a playable or writable chunk.
pub(crate) struct FeaturedMissingGeneration {
    state: AssembledMissingGeneration,
    position: ChunkPos,
    placements: Vec<bool>,
}

impl FeaturedMissingGeneration {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.state.is_current(streamer, session)
    }

    pub fn position(&self) -> ChunkPos {
        self.position
    }

    pub fn placements(&self) -> &[bool] {
        &self.placements
    }

    pub fn into_checked_state(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<AssembledMissingGeneration> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("feature generation is stale");
        }
        Ok(self.state)
    }
}

pub(crate) struct MissingGenerationFeatureStartError {
    pub assembled: AssembledMissingGeneration,
    pub error: anyhow::Error,
}

/// A failed pass returns its unchanged terrain so recoverable missing inputs
/// can be supplied without regenerating the entire surrounding area.
pub(crate) enum MissingGenerationFeatureResult {
    Completed(FeaturedMissingGeneration),
    Failed {
        assembled: AssembledMissingGeneration,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationFeatureWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<MissingGenerationFeatureResult>,
    finished: bool,
}

impl MissingGenerationFeatureWorker {
    /// The optional light must already be bound to this exact terrain revision.
    /// A feature that needs unavailable light fails rather than assuming it.
    pub fn start(
        assembled: AssembledMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        position: ChunkPos,
        light: Option<crate::fresh_generation::existing::CapturedFeatureLight>,
    ) -> std::result::Result<Self, MissingGenerationFeatureStartError> {
        use native_session::worldgen::schedule::GenerationStage;
        let error = if !assembled.is_current(streamer, session) {
            Some("terrain assembly is stale")
        } else if assembled.is_observed() {
            Some("observed feature generation is already sealed")
        } else if assembled
            .batch
            .saved_stage(position)
            .is_some_and(|stage| stage >= GenerationStage::Features)
        {
            Some("saved chunk already completed features")
        } else if !assembled
            .batch
            .schedule()
            .ready(position, GenerationStage::Features)
        {
            Some("features dependencies are incomplete")
        } else if light
            .as_ref()
            .is_some_and(|light| !light.matches_batch(&assembled.batch))
        {
            Some("feature light belongs to another terrain revision")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationFeatureStartError {
                assembled,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = assembled.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            assembled,
            move |mut state| {
                let result = (|| -> Result<Vec<bool>> {
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "feature generation cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "terrain assembly is stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let context = state.generator.prepare_captured_decoration(
                        &state.batch,
                        native_persistence::world::ChunkPos {
                            x: position.x,
                            z: position.z,
                        },
                    )?;
                    check()?;
                    let placements = match light.as_ref() {
                        Some(light) => state.generator.run_captured_features_with_initial_light(
                            &mut state.batch,
                            &context,
                            light,
                        )?,
                        None => state
                            .generator
                            .run_captured_features(&mut state.batch, &context)?,
                    };
                    check()?;
                    Ok(placements)
                })();
                let outcome = match result {
                    Ok(placements) => {
                        MissingGenerationFeatureResult::Completed(FeaturedMissingGeneration {
                            state,
                            position,
                            placements,
                        })
                    }
                    Err(error) => MissingGenerationFeatureResult::Failed {
                        assembled: state,
                        error,
                    },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-features".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(assembled, error)| MissingGenerationFeatureStartError {
            assembled,
            error: anyhow::Error::new(error).context("cannot start feature generation"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<MissingGenerationFeatureResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("feature generation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("feature generation was cancelled or became stale");
        }
        let live_current = match &result {
            MissingGenerationFeatureResult::Completed(featured) => {
                featured.is_current(streamer, session)
            }
            MissingGenerationFeatureResult::Failed { assembled, .. } => {
                assembled.is_current(streamer, session)
            }
        };
        if !live_current {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("live generation inputs changed during feature generation");
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationFeatureWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Initialized light remains an intermediate result: saved and live lighting
/// must be reconciled before the generated chunks can be published.
pub(crate) struct InitializedMissingGenerationLight {
    state: AssembledMissingGeneration,
    light: crate::fresh_generation::existing::CapturedStagedLight,
}

impl InitializedMissingGenerationLight {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.state.is_current(streamer, session)
            && match &self.state.live {
                AssembledGenerationLive::Saved(_) => true,
                AssembledGenerationLive::Observed { features, .. } => {
                    features.matches_light(&self.state.batch, &self.light)
                }
            }
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<(
        AssembledMissingGeneration,
        crate::fresh_generation::existing::CapturedStagedLight,
    )> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("initialized generation light is stale");
        }
        if self.state.is_observed() {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("observed light context must be retained");
        }
        Ok((self.state, self.light))
    }
}

pub(crate) struct MissingGenerationLightStartError {
    pub assembled: AssembledMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationLightWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<InitializedMissingGenerationLight>>,
    finished: bool,
}

impl MissingGenerationLightWorker {
    /// Initialize the caller-selected, feature-complete chunks in order.
    /// The caller must independently establish the source light provenance.
    /// Failure after the worker starts discards the partially initialized batch;
    /// it must be regenerated rather than retried from an unknown revision.
    pub fn start(
        assembled: AssembledMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        positions: Vec<ChunkPos>,
    ) -> std::result::Result<Self, MissingGenerationLightStartError> {
        use native_session::worldgen::schedule::GenerationStage;
        let unique: BTreeSet<_> = positions.iter().copied().collect();
        let error = if !assembled.is_current(streamer, session) {
            Some("terrain assembly is stale")
        } else if assembled.is_observed() {
            Some("observed light initialization is already sealed")
        } else if positions.is_empty() || unique.len() != positions.len() {
            Some("light initialization requires distinct chunk positions")
        } else if positions.iter().any(|&pos| {
            !assembled
                .batch
                .schedule()
                .ready(pos, GenerationStage::InitializeLight)
        }) {
            Some("light initialization dependencies are incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationLightStartError {
                assembled,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = assembled.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            assembled,
            move |mut state| {
                let work = (|| -> Result<InitializedMissingGenerationLight> {
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "light initialization cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "terrain assembly is stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let mut light = state.generator.begin_captured_initial_light(&state.batch)?;
                    for pos in positions {
                        check()?;
                        state.generator.initialize_captured_light(
                            &mut state.batch,
                            &mut light,
                            pos,
                        )?;
                    }
                    check()?;
                    let light = state.generator.seal_captured_light(&state.batch, light)?;
                    Ok(InitializedMissingGenerationLight { state, light })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-light".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(assembled, error)| MissingGenerationLightStartError {
            assembled,
            error: anyhow::Error::new(error).context("cannot start light initialization"),
        })?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<InitializedMissingGenerationLight>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("light initialization stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(light) = result {
                crate::generation_staging::discard_async(light);
            }
            anyhow::bail!("light initialization was cancelled or became stale");
        }
        let initialized = result?;
        if !initialized.is_current(streamer, session) {
            crate::generation_staging::discard_async(initialized);
            anyhow::bail!("live generation inputs changed during light initialization");
        }
        Ok(Some(initialized))
    }
}

impl Drop for MissingGenerationLightWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Apply light operations in the caller's order, checking cancellation and
/// source identity between chunks. A failed pass must be discarded.
pub(crate) fn propagate_captured_light_sequence(
    generator: &crate::fresh_generation::existing::PreparedExistingGenerator,
    batch: &mut crate::fresh_generation::existing::CapturedTerrainBatch,
    light: &mut crate::fresh_generation::existing::CapturedStagedLight,
    positions: &[ChunkPos],
    mut check: impl FnMut() -> Result<()>,
) -> Result<()> {
    for &position in positions {
        check()?;
        generator.propagate_captured_light(batch, light, position)?;
    }
    check()
}

/// Propagated light is still isolated and cannot yet be attached or saved.
pub(crate) struct PropagatedMissingGenerationLight {
    initialized: InitializedMissingGenerationLight,
    positions: Vec<ChunkPos>,
}

impl PropagatedMissingGenerationLight {
    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        self.initialized.is_current(streamer, session)
    }

    pub fn positions(&self) -> &[ChunkPos] {
        &self.positions
    }

    pub fn into_checked_light(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<InitializedMissingGenerationLight> {
        if !self.is_current(streamer, session) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("propagated generation light is stale");
        }
        Ok(self.initialized)
    }
}

pub(crate) struct MissingGenerationPropagationStartError {
    pub initialized: InitializedMissingGenerationLight,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationPropagationWorker {
    observed: MissingGenerationTargets,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PropagatedMissingGenerationLight>>,
    finished: bool,
}

impl MissingGenerationPropagationWorker {
    /// Propagate in the supplied order after all required neighbors are initialized.
    /// The isolated state is discarded if a running pass fails or is cancelled.
    pub fn start(
        initialized: InitializedMissingGenerationLight,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        positions: Vec<ChunkPos>,
    ) -> std::result::Result<Self, MissingGenerationPropagationStartError> {
        use native_session::worldgen::schedule::GenerationStage;
        let unique: BTreeSet<_> = positions.iter().copied().collect();
        let error = if !initialized.is_current(streamer, session) {
            Some("initialized generation light is stale")
        } else if positions.is_empty() || unique.len() != positions.len() {
            Some("light propagation requires distinct chunk positions")
        } else if positions.iter().any(|&pos| {
            !initialized
                .state
                .batch
                .schedule()
                .ready(pos, GenerationStage::Light)
        }) {
            Some("light propagation dependencies are incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationPropagationStartError {
                initialized,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            initialized,
            move |mut initialized| {
                let work = (|| -> Result<PropagatedMissingGenerationLight> {
                    let state = &mut initialized.state;
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "light propagation cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "terrain assembly is stale"
                        );
                        Ok(())
                    };
                    propagate_captured_light_sequence(
                        &state.generator,
                        &mut state.batch,
                        &mut initialized.light,
                        &positions,
                        check,
                    )?;
                    Ok(PropagatedMissingGenerationLight {
                        initialized,
                        positions,
                    })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-light-propagation".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(initialized, error)| MissingGenerationPropagationStartError {
                initialized,
                error: anyhow::Error::new(error).context("cannot start light propagation"),
            },
        )?;
        Ok(Self {
            observed,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
    ) -> Result<Option<PropagatedMissingGenerationLight>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("light propagation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(light) = result {
                crate::generation_staging::discard_async(light);
            }
            anyhow::bail!("light propagation was cancelled or became stale");
        }
        let propagated = result?;
        if !propagated.is_current(streamer, session) {
            crate::generation_staging::discard_async(propagated);
            anyhow::bail!("live generation inputs changed during light propagation");
        }
        Ok(Some(propagated))
    }
}

impl Drop for MissingGenerationPropagationWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

fn merge_generation_reservations(
    existing: &BTreeSet<[i32; 4]>,
    additional: impl IntoIterator<Item = [i32; 4]>,
) -> Result<BTreeSet<[i32; 4]>> {
    let mut combined = existing.clone();
    for uuid in additional {
        anyhow::ensure!(
            combined.insert(uuid),
            "postprocessing drop conflicts with a reserved entity UUID"
        );
    }
    Ok(combined)
}

/// Spawn inputs captured at a simulation boundary. The caller must supply
/// the current values again before accepting or publishing a worker result.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MissingGenerationSpawnInputs {
    pub spawn_mobs: bool,
    pub clocks: BTreeMap<native_resources::packs::ResourceId, i64>,
    pub border: native_session::respawn::RespawnBorder,
    pub last_update: i64,
    pub player_uuid: Option<[i32; 4]>,
}

impl MissingGenerationSpawnInputs {
    fn from_timing(
        timing: native_session::loaded::LiveGenerationTiming,
        player_uuid: Option<[i32; 4]>,
    ) -> Self {
        Self {
            spawn_mobs: timing.spawn_mobs,
            clocks: timing.clocks,
            border: timing.border,
            last_update: timing.game_time,
            player_uuid,
        }
    }

    /// Sample all spawn inputs from the same running session boundary.
    pub fn capture(session: &LoadedSession) -> Result<Self> {
        Ok(Self::from_timing(
            session.live_generation_timing()?,
            session.player_uuid(),
        ))
    }

    fn initial_used_uuids(&self) -> BTreeSet<[i32; 4]> {
        self.player_uuid.into_iter().collect()
    }

    fn captured(&self) -> crate::fresh_generation::existing::CapturedCreatureSpawnInputs<'_> {
        crate::fresh_generation::existing::CapturedCreatureSpawnInputs {
            spawn_mobs: self.spawn_mobs,
            clocks: &self.clocks,
            border: self.border,
            last_update: self.last_update,
        }
    }
}

fn require_spawn_entity_reservations(
    spawned: &BTreeSet<[i32; 4]>,
    reserved: &BTreeSet<[i32; 4]>,
    player: Option<[i32; 4]>,
) -> Result<()> {
    anyhow::ensure!(
        spawned.is_subset(reserved),
        "completed spawn entity UUID is not reserved"
    );
    anyhow::ensure!(
        player.is_none_or(|uuid| reserved.contains(&uuid) && !spawned.contains(&uuid)),
        "completed spawn conflicts with the player UUID"
    );
    Ok(())
}

/// Check only completed spawn records; live and uncaptured identities still
/// need separate validation before anything is published or saved.
fn validate_captured_spawn_reservations<'a>(
    generator: &crate::fresh_generation::existing::PreparedExistingGenerator,
    batch: &crate::fresh_generation::existing::CapturedTerrainBatch,
    light: &crate::fresh_generation::existing::CapturedStagedLight,
    spawns: impl IntoIterator<
        Item = crate::fresh_generation::existing::CapturedPostprocessingSpawn<'a>,
    >,
    inputs: &MissingGenerationSpawnInputs,
    reserved: &BTreeSet<[i32; 4]>,
) -> Result<()> {
    let spawned =
        generator.capture_completed_spawn_entity_ids(batch, light, spawns, inputs.captured())?;
    require_spawn_entity_reservations(&spawned, reserved, inputs.player_uuid)
}

/// An observed-light spawn pass and all of its staged structure context.
/// This remains private until later generation and live-world checks finish.
pub(crate) struct ObservedSpawnedMissingGeneration {
    terrain: StagedMissingTerrain,
    inputs: MissingGenerationSpawnInputs,
    spawns: Vec<crate::fresh_generation::existing::CapturedCompletedSpawn>,
    used_uuids: BTreeSet<[i32; 4]>,
}

impl ObservedSpawnedMissingGeneration {
    fn dependencies_match(&self, inputs: &MissingGenerationSpawnInputs) -> bool {
        let Some(light) = &self.terrain.sealed_light else {
            return false;
        };
        !self.spawns.is_empty()
            && self.inputs.spawn_mobs == inputs.spawn_mobs
            && self.inputs.player_uuid == inputs.player_uuid
            && self.spawns.iter().all(|spawn| {
                self.terrain
                    .batch
                    .matches_observed_spawn(light, spawn, self.inputs.captured())
                    && self
                        .terrain
                        .batch
                        .matches_observed_spawn(light, spawn, inputs.captured())
            })
    }

    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> bool {
        self.inputs == *inputs
            && MissingGenerationSpawnInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && self.terrain.is_current(streamer, session)
            && self.dependencies_match(inputs)
    }

    pub fn spawns(&self) -> &[crate::fresh_generation::existing::CapturedCompletedSpawn] {
        &self.spawns
    }

    #[cfg(test)]
    pub(crate) fn reserves_uuid(&self, uuid: [i32; 4]) -> bool {
        self.used_uuids.contains(&uuid)
    }

    /// Transfer the same terrain, observed light and feature provenance to
    /// the common private postprocessing path without copying their contents.
    pub fn into_postprocessing(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> std::result::Result<SpawnedMissingGeneration, (Self, anyhow::Error)> {
        let error = if !self.is_current(streamer, session, inputs) {
            Some("observed spawn generation is stale")
        } else if self.terrain.light_stamp.is_none()
            || self.terrain.queued_light.is_some()
            || self.terrain.sealed_light.is_none()
        {
            Some("observed light context is incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err((self, anyhow::anyhow!(error)));
        }
        let Self {
            terrain,
            inputs,
            spawns,
            used_uuids,
        } = self;
        let StagedMissingTerrain {
            batch,
            queued_light: _,
            sealed_light,
            light_stamp,
            generator,
            restored,
            evaluator,
            live,
            observed,
        } = terrain;
        let light = sealed_light.expect("observed light was checked");
        let (batch, features) = batch.into_observed_parts();
        let state = AssembledMissingGeneration {
            batch,
            generator,
            restored,
            evaluator,
            observed,
            live: AssembledGenerationLive::Observed {
                terrain: live,
                light_stamp: light_stamp.expect("observed light stamp was checked"),
                features,
            },
            expanded_live: Vec::new(),
        };
        Ok(SpawnedMissingGeneration {
            initialized: InitializedMissingGenerationLight { state, light },
            inputs,
            spawns,
            used_uuids,
        })
    }

    /// Preserve the precise spawn proofs when only unrelated timing changes.
    pub fn rebase_inputs(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> Result<()> {
        anyhow::ensure!(
            MissingGenerationSpawnInputs::capture(session)? == *inputs
                && self.terrain.is_current(streamer, session),
            "live spawn inputs are stale"
        );
        anyhow::ensure!(
            self.dependencies_match(inputs),
            "spawn dependencies changed"
        );
        crate::fresh_generation::existing::CapturedCompletedSpawn::rebase_new_chunk_times(
            &mut self.spawns,
            self.inputs.last_update,
            inputs.last_update,
        )?;
        self.inputs = inputs.clone();
        Ok(())
    }
}

pub(crate) struct MissingGenerationObservedSpawnStartError {
    pub terrain: StagedMissingTerrain,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationObservedSpawnWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationSpawnInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<ObservedSpawnedMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationObservedSpawnWorker {
    /// Run ordered creature generation against the retained observed light.
    /// A running failure discards the partial batch instead of publishing it.
    pub fn start(
        terrain: StagedMissingTerrain,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        positions: Vec<ChunkPos>,
        inputs: MissingGenerationSpawnInputs,
    ) -> std::result::Result<Self, MissingGenerationObservedSpawnStartError> {
        let current = match MissingGenerationSpawnInputs::capture(session) {
            Ok(current) => current,
            Err(error) => {
                return Err(MissingGenerationObservedSpawnStartError {
                    terrain,
                    error: error.context("cannot sample live spawn inputs"),
                });
            }
        };
        let unique: BTreeSet<_> = positions.iter().copied().collect();
        let error = if !terrain.is_current(streamer, session) || current != inputs {
            Some("observed generation inputs are stale")
        } else if terrain.queued_light.is_none() && terrain.sealed_light.is_none() {
            Some("observed light is not bound")
        } else if !inputs.border.is_valid() {
            Some("invalid mob spawn border")
        } else if positions.is_empty() || unique.len() != positions.len() {
            Some("spawn generation requires distinct chunk positions")
        } else if positions.iter().any(|&pos| !terrain.batch.ready_spawn(pos)) {
            Some("spawn generation dependencies are incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationObservedSpawnStartError {
                terrain,
                error: anyhow::anyhow!(error),
            });
        }

        let observed = terrain.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            terrain,
            move |mut terrain| {
                let work = (|| -> Result<ObservedSpawnedMissingGeneration> {
                    let stamp = terrain.observed.stamp.clone();
                    let mut check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "observed spawn generation cancelled"
                        );
                        anyhow::ensure!(stamp.is_current(), "staged terrain is stale");
                        Ok(())
                    };
                    check()?;
                    terrain.seal_observed_light()?;
                    let mut construct = |id: &native_resources::packs::ResourceId| {
                        Ok(
                            native_session::worldgen::FreshCreatureRandom::from_entropy(id)?
                                .construction,
                        )
                    };
                    let mut used_uuids = worker_inputs.initial_used_uuids();
                    let light = terrain
                        .sealed_light
                        .as_mut()
                        .context("observed light is not sealed")?;
                    let spawns = terrain.generator.complete_staged_live_spawns(
                        &mut terrain.batch,
                        light,
                        positions,
                        worker_inputs.captured(),
                        &mut used_uuids,
                        &mut construct,
                        &mut check,
                    )?;
                    check()?;
                    Ok(ObservedSpawnedMissingGeneration {
                        terrain,
                        inputs: worker_inputs,
                        spawns,
                        used_uuids,
                    })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-observed-spawn".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(terrain, error)| MissingGenerationObservedSpawnStartError {
                terrain,
                error: anyhow::Error::new(error).context("cannot start observed spawn generation"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> Result<Option<ObservedSpawnedMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("observed spawn generation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(spawned) = result {
                crate::generation_staging::discard_async(spawned);
            }
            anyhow::bail!("observed spawn generation was cancelled or became stale");
        }
        let mut spawned = result?;
        if spawned.inputs != self.inputs {
            crate::generation_staging::discard_async(spawned);
            anyhow::bail!("observed spawn worker returned mismatched inputs");
        }
        if let Err(error) = spawned.rebase_inputs(streamer, session, inputs) {
            crate::generation_staging::discard_async(spawned);
            return Err(error.context("live inputs changed during observed creature spawning"));
        }
        Ok(Some(spawned))
    }
}

impl Drop for MissingGenerationObservedSpawnWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Spawn-complete drafts remain isolated until all later generation stages,
/// entity identities, live state and save dependencies have been validated.
pub(crate) struct SpawnedMissingGeneration {
    initialized: InitializedMissingGenerationLight,
    inputs: MissingGenerationSpawnInputs,
    spawns: Vec<crate::fresh_generation::existing::CapturedCompletedSpawn>,
    // Include the player and attempted constructions so a later neighbor
    // uses the same uniqueness set as the original batch.
    used_uuids: BTreeSet<[i32; 4]>,
}

impl SpawnedMissingGeneration {
    #[cfg(test)]
    pub(crate) fn verify_observed_fresh_workers_rejected(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        position: ChunkPos,
    ) -> Result<Self> {
        let Self {
            initialized: InitializedMissingGenerationLight { state, light },
            inputs,
            spawns,
            used_uuids,
        } = self;
        let feature =
            match MissingGenerationFeatureWorker::start(state, streamer, session, position, None) {
                Ok(_) => anyhow::bail!("observed features were accepted for regeneration"),
                Err(failure) => failure,
            };
        anyhow::ensure!(
            feature.error.to_string().contains("observed"),
            "unexpected observed feature error"
        );
        let initial = match MissingGenerationLightWorker::start(
            feature.assembled,
            streamer,
            session,
            vec![position],
        ) {
            Ok(_) => anyhow::bail!("observed light was accepted for reinitialization"),
            Err(failure) => failure,
        };
        anyhow::ensure!(
            initial.error.to_string().contains("observed"),
            "unexpected observed light error"
        );
        Ok(Self {
            initialized: InitializedMissingGenerationLight {
                state: initial.assembled,
                light,
            },
            inputs,
            spawns,
            used_uuids,
        })
    }

    fn dependencies_match(&self, inputs: &MissingGenerationSpawnInputs) -> bool {
        !self.spawns.is_empty()
            && self.inputs.spawn_mobs == inputs.spawn_mobs
            && self.inputs.player_uuid == inputs.player_uuid
            && self.spawns.iter().all(|spawn| {
                spawn.matches_state(
                    &self.initialized.state.batch,
                    &self.initialized.light,
                    self.inputs.captured(),
                ) && spawn.matches_state(
                    &self.initialized.state.batch,
                    &self.initialized.light,
                    inputs.captured(),
                )
            })
    }

    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> bool {
        self.inputs == *inputs
            && MissingGenerationSpawnInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && self.initialized.is_current(streamer, session)
            && self.spawns.iter().all(|spawn| {
                spawn.matches_state(
                    &self.initialized.state.batch,
                    &self.initialized.light,
                    inputs.captured(),
                )
            })
    }

    pub fn spawns(&self) -> &[crate::fresh_generation::existing::CapturedCompletedSpawn] {
        &self.spawns
    }

    /// Reuse a completed spawn after time advances only when every spawn's
    /// actual rule, clock, border, player identity and terrain dependencies
    /// still match.
    /// Empty spawn passes do not depend on clocks or the border; planned mob
    /// spawns retain their precise proof. Later postprocessing still needs its
    /// own timing and live-effect reconciliation.
    pub fn rebase_inputs(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> Result<()> {
        anyhow::ensure!(
            MissingGenerationSpawnInputs::capture(session)? == *inputs
                && self.initialized.is_current(streamer, session),
            "live spawn inputs are stale"
        );
        anyhow::ensure!(!self.spawns.is_empty(), "spawn results are missing");
        anyhow::ensure!(
            self.dependencies_match(inputs),
            "spawn dependencies changed"
        );
        crate::fresh_generation::existing::CapturedCompletedSpawn::rebase_new_chunk_times(
            &mut self.spawns,
            self.inputs.last_update,
            inputs.last_update,
        )?;
        self.inputs = inputs.clone();
        Ok(())
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> Result<(
        InitializedMissingGenerationLight,
        Vec<crate::fresh_generation::existing::CapturedCompletedSpawn>,
    )> {
        if !self.is_current(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("captured spawn generation is stale");
        }
        if self.initialized.state.is_observed() {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("observed spawn context must be retained");
        }
        Ok((self.initialized, self.spawns))
    }
}

pub(crate) struct MissingGenerationSpawnStartError {
    pub initialized: InitializedMissingGenerationLight,
    pub error: anyhow::Error,
}

pub(crate) struct MissingGenerationSpawnWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationSpawnInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<SpawnedMissingGeneration>>,
    finished: bool,
}

impl MissingGenerationSpawnWorker {
    /// Generate creatures in the caller's chunk order without blocking the
    /// simulation thread. Failed or cancelled running batches are discarded.
    pub fn start(
        initialized: InitializedMissingGenerationLight,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        positions: Vec<ChunkPos>,
        inputs: MissingGenerationSpawnInputs,
    ) -> std::result::Result<Self, MissingGenerationSpawnStartError> {
        use native_session::worldgen::schedule::GenerationStage;
        let current = match MissingGenerationSpawnInputs::capture(session) {
            Ok(current) => current,
            Err(error) => {
                return Err(MissingGenerationSpawnStartError {
                    initialized,
                    error: error.context("cannot sample live spawn inputs"),
                });
            }
        };
        let unique: BTreeSet<_> = positions.iter().copied().collect();
        let error = if !initialized.is_current(streamer, session) || current != inputs {
            Some("initialized generation light is stale")
        } else if !inputs.border.is_valid() {
            Some("invalid mob spawn border")
        } else if positions.is_empty() || unique.len() != positions.len() {
            Some("spawn generation requires distinct chunk positions")
        } else if positions.iter().any(|&pos| {
            !initialized
                .state
                .batch
                .schedule()
                .ready(pos, GenerationStage::Spawn)
        }) {
            Some("spawn generation dependencies are incomplete")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationSpawnStartError {
                initialized,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = initialized.state.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            initialized,
            move |mut initialized| {
                let work = (|| -> Result<SpawnedMissingGeneration> {
                    let stamp = initialized.state.observed.stamp.clone();
                    let mut check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "spawn generation cancelled"
                        );
                        anyhow::ensure!(stamp.is_current(), "terrain assembly is stale");
                        Ok(())
                    };
                    let mut construct = |id: &native_resources::packs::ResourceId| {
                        Ok(
                            native_session::worldgen::FreshCreatureRandom::from_entropy(id)?
                                .construction,
                        )
                    };
                    let mut used_uuids = worker_inputs.initial_used_uuids();
                    let mut spawns = Vec::with_capacity(positions.len());
                    for position in positions {
                        spawns.push(initialized.state.generator.complete_captured_spawn(
                            &mut initialized.state.batch,
                            &mut initialized.light,
                            position,
                            worker_inputs.captured(),
                            &mut used_uuids,
                            &mut construct,
                            &mut check,
                        )?);
                    }
                    for spawn in &mut spawns {
                        spawn.refresh_heightmaps(
                            &initialized.state.batch,
                            &initialized.light,
                            worker_inputs.captured(),
                        )?;
                    }
                    check()?;
                    Ok(SpawnedMissingGeneration {
                        initialized,
                        inputs: worker_inputs,
                        spawns,
                        used_uuids,
                    })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-spawn".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(initialized, error)| MissingGenerationSpawnStartError {
            initialized,
            error: anyhow::Error::new(error).context("cannot start spawn generation"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationSpawnInputs,
    ) -> Result<Option<SpawnedMissingGeneration>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("spawn generation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) || !self.observed.is_current(streamer, session) {
            if let Ok(spawned) = result {
                crate::generation_staging::discard_async(spawned);
            }
            anyhow::bail!("spawn generation was cancelled or became stale");
        }
        let mut spawned = result?;
        if spawned.inputs != self.inputs {
            crate::generation_staging::discard_async(spawned);
            anyhow::bail!("spawn worker returned mismatched inputs");
        }
        if let Err(error) = spawned.rebase_inputs(streamer, session, inputs) {
            crate::generation_staging::discard_async(spawned);
            return Err(error.context("live generation inputs changed during creature spawning"));
        }
        Ok(Some(spawned))
    }
}

impl Drop for MissingGenerationSpawnWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Values that affect conversion and postprocessing of spawned chunks. The
/// caller must sample them from the live session at a tick boundary and supply
/// the current values again before accepting or publishing a result.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MissingGenerationPostprocessingInputs {
    pub spawn: MissingGenerationSpawnInputs,
    pub game_time: i64,
    pub next_sub_tick: i64,
    pub water_source_conversion: bool,
}

impl MissingGenerationPostprocessingInputs {
    /// Sample the spawn and postprocessing inputs in one session snapshot.
    pub fn capture(session: &LoadedSession) -> Result<Self> {
        let timing = session.live_generation_timing()?;
        let game_time = timing.game_time;
        let next_sub_tick = timing.next_sub_tick;
        let water_source_conversion = timing.water_source_conversion;
        Ok(Self {
            spawn: MissingGenerationSpawnInputs::from_timing(timing, session.player_uuid()),
            game_time,
            next_sub_tick,
            water_source_conversion,
        })
    }

    fn captured(&self) -> crate::fresh_generation::existing::CapturedPostprocessingInputs<'_> {
        crate::fresh_generation::existing::CapturedPostprocessingInputs {
            spawn_mobs: self.spawn.spawn_mobs,
            clocks: &self.spawn.clocks,
            border: Some(self.spawn.border),
            game_time: self.game_time,
            next_sub_tick: self.next_sub_tick,
            water_source_conversion: self.water_source_conversion,
        }
    }
}

/// A private completed pass. Other live state and storage dependencies still
/// need reconciliation before its chunks can be attached or saved.
pub(crate) struct PostprocessedMissingGeneration {
    spawned: SpawnedMissingGeneration,
    inputs: MissingGenerationPostprocessingInputs,
    targets: Vec<ChunkPos>,
    completed: crate::fresh_generation::existing::CapturedMixedPostprocessedRegion,
}

impl PostprocessedMissingGeneration {
    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && MissingGenerationPostprocessingInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && self.spawned.is_current(streamer, session, &inputs.spawn)
            && self.completed.matches_state(
                &self.spawned.initialized.state.batch,
                &self.spawned.initialized.light,
                inputs.captured(),
            )
            && self
                .targets
                .iter()
                .all(|position| self.completed.region().chunks.contains(position))
    }

    pub fn targets(&self) -> &[ChunkPos] {
        &self.targets
    }

    /// The old pass can only be replayed if all non-timing dependencies are
    /// still valid in the same live session. This does not publish anything.
    fn can_replay_ticks(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        let initialized = &self.spawned.initialized;
        self.inputs.spawn == self.spawned.inputs
            && MissingGenerationPostprocessingInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && initialized.is_current(streamer, session)
            && self.spawned.dependencies_match(&inputs.spawn)
            && self.completed.can_replay_ticks(
                &initialized.state.batch,
                &initialized.light,
                self.inputs.captured(),
                inputs.captured(),
            )
            && self
                .targets
                .iter()
                .all(|position| self.completed.region().chunks.contains(position))
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<(
        SpawnedMissingGeneration,
        crate::fresh_generation::existing::CapturedMixedPostprocessedRegion,
    )> {
        if !self.is_current(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("captured postprocessing is stale");
        }
        Ok((self.spawned, self.completed))
    }

    /// Restart postprocessing from the retained spawns after an incompatible
    /// tick replay. Recheck and rebase the spawn inputs before the retry.
    pub fn into_spawned_for_retry(
        mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<SpawnedMissingGeneration> {
        if !self.can_replay_ticks(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("postprocessing dependencies changed before retry");
        }
        if let Err(error) = self.spawned.rebase_inputs(streamer, session, &inputs.spawn) {
            crate::generation_staging::discard_async(self);
            return Err(error.context("spawn generation became stale before retry"));
        }
        let Self {
            spawned, completed, ..
        } = self;
        crate::generation_staging::discard_async(completed);
        Ok(spawned)
    }
}

pub(crate) struct MissingGenerationPostprocessingStartError {
    pub spawned: SpawnedMissingGeneration,
    pub error: anyhow::Error,
}

/// A private pass stopped before the callback that needs this neighbor.
/// The completed callbacks and tick ordering belong to the same captured
/// inputs and cannot be published without the later live and save checks.
pub(crate) struct PausedMissingPostprocessing {
    identity: Arc<()>,
    spawned: SpawnedMissingGeneration,
    inputs: MissingGenerationPostprocessingInputs,
    targets: Vec<ChunkPos>,
    next_target: usize,
    stage: crate::fresh_generation::existing::CapturedMixedPostprocessingStage,
}

impl PausedMissingPostprocessing {
    #[cfg(test)]
    pub(crate) fn expanded_live_guard_count(&self) -> usize {
        self.spawned.initialized.state.expanded_live.len()
    }

    #[cfg(test)]
    pub(crate) fn original_inputs_current_without_expansion(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        let guards = std::mem::take(&mut self.spawned.initialized.state.expanded_live);
        let current = self.is_current(streamer, session, inputs);
        self.spawned.initialized.state.expanded_live = guards;
        current
    }

    pub fn waiting_neighbor(&self) -> Option<ChunkPos> {
        self.stage.waiting_neighbor()
    }

    /// Return requested, completed and saved stages for the waiting neighbor.
    pub fn waiting_neighbor_progress(
        &self,
    ) -> Option<(
        Option<native_session::worldgen::schedule::GenerationStage>,
        Option<native_session::worldgen::schedule::GenerationStage>,
        Option<native_session::worldgen::schedule::GenerationStage>,
    )> {
        let position = self.waiting_neighbor()?;
        let batch = &self.spawned.initialized.state.batch;
        Some((
            batch.schedule().required(position),
            batch.schedule().completed(position),
            batch.saved_stage(position),
        ))
    }

    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && MissingGenerationPostprocessingInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && self.next_target < self.targets.len()
            && self.stage.waiting_neighbor().is_some()
            && self.spawned.is_current(streamer, session, &inputs.spawn)
            && self.stage.matches_state(
                &self.spawned.initialized.state.batch,
                &self.spawned.initialized.light,
                inputs.captured(),
            )
    }

    fn can_replay_ticks(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        let initialized = &self.spawned.initialized;
        self.inputs.spawn == self.spawned.inputs
            && MissingGenerationPostprocessingInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
            && initialized.is_current(streamer, session)
            && self.spawned.dependencies_match(&inputs.spawn)
            && self.next_target < self.targets.len()
            && self.stage.can_replay_ticks(
                &initialized.state.batch,
                &initialized.light,
                self.inputs.captured(),
                inputs.captured(),
            )
    }

    /// Discard the partial callback pass while retaining its original spawns.
    pub fn into_spawned(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<SpawnedMissingGeneration> {
        if !self.is_current(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("paused postprocessing is stale");
        }
        let Self { spawned, stage, .. } = self;
        crate::generation_staging::discard_async(stage);
        Ok(spawned)
    }
}

/// Additional disk sources for the exact neighbor requested by a paused
/// callback. The paused pass and its original capture are not modified.
pub(crate) struct CapturedMissingNeighborDependencies {
    paused: PausedMissingPostprocessing,
    inputs: MissingGenerationPostprocessingInputs,
    neighbor: ChunkPos,
    schedule: native_session::worldgen::schedule::GenerationSchedule,
    extension: native_persistence::world::GenerationContextExtension,
}

impl CapturedMissingNeighborDependencies {
    fn matches_capture(&self) -> bool {
        self.paused.waiting_neighbor() == Some(self.neighbor)
            && self.schedule.required(self.neighbor).is_some_and(|stage| {
                stage >= native_session::worldgen::schedule::GenerationStage::Spawn
            })
            && self
                .paused
                .spawned
                .initialized
                .state
                .generator
                .matches_context_extension(&self.extension)
    }

    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && self.paused.is_current(streamer, session, inputs)
            && self.matches_capture()
    }

    fn can_replay_ticks(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == self.paused.inputs
            && self.paused.can_replay_ticks(streamer, session, inputs)
            && self.matches_capture()
    }

    pub fn neighbor(&self) -> ChunkPos {
        self.neighbor
    }

    pub fn added_positions(&self) -> impl Iterator<Item = SavedChunkPos> + '_ {
        self.extension.additions().keys().copied()
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<(
        PausedMissingPostprocessing,
        native_session::worldgen::schedule::GenerationSchedule,
        native_persistence::world::GenerationContextExtension,
    )> {
        if !self.is_current(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("neighbor capture is stale");
        }
        Ok((self.paused, self.schedule, self.extension))
    }

    /// Keep the captured extension while replaying a compatible tick change.
    pub fn into_replay_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<(
        PausedMissingPostprocessing,
        native_session::worldgen::schedule::GenerationSchedule,
        native_persistence::world::GenerationContextExtension,
    )> {
        if !self.can_replay_ticks(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("neighbor capture cannot be replayed against current ticks");
        }
        Ok((self.paused, self.schedule, self.extension))
    }

    /// Recover the same source capture after the paused tick pass is replayed.
    pub fn bind_replayed_parts(
        paused: PausedMissingPostprocessing,
        schedule: native_session::worldgen::schedule::GenerationSchedule,
        extension: native_persistence::world::GenerationContextExtension,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> Result<Self> {
        let neighbor = match paused.waiting_neighbor() {
            Some(neighbor) => neighbor,
            None => {
                crate::generation_staging::discard_async((paused, schedule, extension));
                anyhow::bail!("replayed postprocessing is not waiting for a neighbor");
            }
        };
        let captured = Self {
            paused,
            inputs,
            neighbor,
            schedule,
            extension,
        };
        if !captured.is_current(streamer, session, &captured.inputs) {
            crate::generation_staging::discard_async(captured);
            anyhow::bail!("replayed neighbor capture is stale");
        }
        Ok(captured)
    }

    /// Discard the separate capture without changing the paused callback.
    pub fn into_paused(self) -> PausedMissingPostprocessing {
        let Self {
            paused,
            schedule,
            extension,
            ..
        } = self;
        crate::generation_staging::discard_async((schedule, extension));
        paused
    }
}

pub(crate) struct MissingGenerationNeighborCaptureStartError {
    pub paused: PausedMissingPostprocessing,
    pub error: anyhow::Error,
}

pub(crate) enum MissingGenerationNeighborCaptureResult {
    Completed(CapturedMissingNeighborDependencies),
    NeedsTickReplay(CapturedMissingNeighborDependencies),
    Cancelled {
        paused: PausedMissingPostprocessing,
    },
    NeedsPausedTickReplay {
        paused: PausedMissingPostprocessing,
        error: Option<anyhow::Error>,
    },
    Failed {
        paused: PausedMissingPostprocessing,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationNeighborCaptureWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<MissingGenerationNeighborCaptureResult>,
    finished: bool,
}

impl MissingGenerationNeighborCaptureWorker {
    /// Open and capture the expanded source neighborhood off the event loop.
    /// A failed or cancelled capture returns the original paused pass.
    pub fn start_opening(
        paused: PausedMissingPostprocessing,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        world_dir: std::path::PathBuf,
        dimension: native_persistence::world::DimensionId,
        guard: native_persistence::save::WorldSessionGuard,
    ) -> std::result::Result<Self, MissingGenerationNeighborCaptureStartError> {
        let state = &paused.spawned.initialized.state;
        let error = if !paused.is_current(streamer, session, &inputs) {
            Some("paused postprocessing is stale")
        } else if !state.observed.stamp.belongs_to_session(&guard) {
            Some("neighbor capture belongs to another world")
        } else if &dimension != state.generator.inputs().sources().dimension() {
            Some("neighbor capture belongs to another dimension")
        } else if paused.waiting_neighbor().is_none() {
            Some("postprocessing is not waiting for a neighbor")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationNeighborCaptureStartError {
                paused,
                error: anyhow::anyhow!(error),
            });
        }
        let observed = state.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            paused,
            move |paused| {
                let work = (|| -> Result<_> {
                    let state = &paused.spawned.initialized.state;
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "neighbor capture cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "generation capture is stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let neighbor = paused
                        .waiting_neighbor()
                        .context("waiting neighbor is missing")?;
                    let mut schedule = state.batch.schedule().clone();
                    schedule.request(
                        neighbor,
                        native_session::worldgen::schedule::GenerationStage::Spawn,
                    )?;
                    check()?;
                    let mut reader = WorldReader::open_with_session(&world_dir, dimension, guard)?;
                    let extension = state.generator.capture_schedule_extension(
                        &mut reader,
                        &state.observed.stamp,
                        &schedule,
                        &check,
                    )?;
                    check()?;
                    Ok((neighbor, schedule, extension))
                })();
                let outcome = match work {
                    Ok((neighbor, schedule, extension)) => {
                        MissingGenerationNeighborCaptureResult::Completed(
                            CapturedMissingNeighborDependencies {
                                paused,
                                inputs: worker_inputs,
                                neighbor,
                                schedule,
                                extension,
                            },
                        )
                    }
                    Err(_) if worker_cancelled.load(Ordering::Acquire) => {
                        MissingGenerationNeighborCaptureResult::Cancelled { paused }
                    }
                    Err(error) => MissingGenerationNeighborCaptureResult::Failed { paused, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-neighbor-capture".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(paused, error)| MissingGenerationNeighborCaptureStartError {
                paused,
                error: anyhow::Error::new(error).context("cannot start neighbor capture"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationNeighborCaptureResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor capture stopped unexpectedly");
            }
        };
        self.finished = true;
        if !self.observed.is_current(streamer, session) {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("live inputs changed during neighbor capture");
        }
        let cancelled = self.cancelled.load(Ordering::Acquire);
        let result = match result {
            MissingGenerationNeighborCaptureResult::Completed(captured)
                if captured.inputs == self.inputs
                    && captured.is_current(streamer, session, inputs) =>
            {
                if cancelled {
                    MissingGenerationNeighborCaptureResult::Cancelled {
                        paused: captured.into_paused(),
                    }
                } else {
                    MissingGenerationNeighborCaptureResult::Completed(captured)
                }
            }
            MissingGenerationNeighborCaptureResult::Completed(captured)
                if captured.inputs == self.inputs
                    && captured.can_replay_ticks(streamer, session, inputs) =>
            {
                if cancelled {
                    MissingGenerationNeighborCaptureResult::NeedsPausedTickReplay {
                        paused: captured.into_paused(),
                        error: None,
                    }
                } else {
                    MissingGenerationNeighborCaptureResult::NeedsTickReplay(captured)
                }
            }
            MissingGenerationNeighborCaptureResult::Cancelled { paused }
                if paused.inputs == self.inputs && paused.is_current(streamer, session, inputs) =>
            {
                MissingGenerationNeighborCaptureResult::Cancelled { paused }
            }
            MissingGenerationNeighborCaptureResult::Failed { paused, error }
                if paused.inputs == self.inputs && paused.is_current(streamer, session, inputs) =>
            {
                if cancelled {
                    MissingGenerationNeighborCaptureResult::Cancelled { paused }
                } else {
                    MissingGenerationNeighborCaptureResult::Failed { paused, error }
                }
            }
            MissingGenerationNeighborCaptureResult::Cancelled { paused }
                if paused.inputs == self.inputs
                    && paused.can_replay_ticks(streamer, session, inputs) =>
            {
                MissingGenerationNeighborCaptureResult::NeedsPausedTickReplay {
                    paused,
                    error: None,
                }
            }
            MissingGenerationNeighborCaptureResult::Failed { paused, error }
                if paused.inputs == self.inputs
                    && paused.can_replay_ticks(streamer, session, inputs) =>
            {
                MissingGenerationNeighborCaptureResult::NeedsPausedTickReplay {
                    paused,
                    error: (!cancelled).then_some(error),
                }
            }
            stale => {
                crate::generation_staging::discard_async(stale);
                anyhow::bail!("paused postprocessing became stale during neighbor capture");
            }
        };
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationNeighborCaptureWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Live evidence for the expanded source neighborhood. This is retained
/// separately from the paused callback and never authorizes publication.
pub(crate) struct PreparedNeighborLiveInputs {
    guards: Arc<ExpandedGenerationLiveGuards>,
    paused_identity: Arc<()>,
    source_count: usize,
    covered: Vec<ChunkPos>,
    neighbor: ChunkPos,
    added: Vec<SavedChunkPos>,
    saved: Vec<SavedChunkPos>,
    starts: Vec<ChunkPos>,
    biomes: Option<crate::fresh_generation::existing::CapturedNeighborBiomes>,
    terrain_draft: Option<Box<crate::fresh_generation::existing::CapturedNeighborTerrain>>,
    terrain_joined: bool,
}

impl PreparedNeighborLiveInputs {
    fn is_current(&self, session: &LoadedSession) -> bool {
        self.guards.is_current(session)
    }

    /// Reattach the same live evidence after the paused pass's tick replay.
    pub fn bind_replayed(
        self,
        paused: PausedMissingPostprocessing,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> Result<PreparedMissingNeighborStarts> {
        let prepared = PreparedMissingNeighborStarts {
            paused: Box::new(paused),
            inputs,
            live: self,
        };
        if !prepared.is_current(streamer, session, &prepared.inputs) {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("replayed neighbor inputs are stale");
        }
        Ok(prepared)
    }
}

/// An expanded private schedule with its newly required structure starts.
/// Later worker stages may also add references and biome volumes; terrain,
/// light and spawn still need to be completed independently.
pub(crate) struct PreparedMissingNeighborStarts {
    paused: Box<PausedMissingPostprocessing>,
    inputs: MissingGenerationPostprocessingInputs,
    live: PreparedNeighborLiveInputs,
}

impl PreparedMissingNeighborStarts {
    fn join_terrain_checked(&mut self, check: impl FnMut() -> Result<()>) -> Result<()> {
        let PausedMissingPostprocessing { spawned, stage, .. } = self.paused.as_mut();
        let SpawnedMissingGeneration {
            initialized,
            spawns,
            ..
        } = spawned;
        let InitializedMissingGenerationLight { state, light } = initialized;
        anyhow::ensure!(
            !state
                .expanded_live
                .iter()
                .any(|guard| Arc::ptr_eq(guard, &self.live.guards)),
            "neighbor live guards were already attached"
        );
        state.expanded_live.reserve(1);
        let draft = self
            .live
            .terrain_draft
            .as_deref()
            .context("neighbor terrain draft is missing")?;
        state.generator.join_captured_neighbor_terrain(
            &mut state.batch,
            light,
            stage,
            spawns,
            draft,
            &state.restored,
            &self.live.guards.terrain,
            self.inputs.spawn.captured(),
            self.inputs.captured(),
            check,
        )?;
        state.expanded_live.push(Arc::clone(&self.live.guards));
        let draft = self.live.terrain_draft.take();
        self.live.terrain_joined = true;
        crate::generation_staging::discard_async(draft);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn reject_neighbor_join_after_preparation(&mut self) -> Result<()> {
        let draft = self
            .live
            .terrain_draft
            .as_deref()
            .context("neighbor terrain draft is missing")?;
        anyhow::ensure!(
            draft.saved().is_empty(),
            "test requires generated terrain only"
        );
        let failure_at = 3 + draft.generated().len() + draft.resumed().len();
        let mut checks = 0;
        let result = self.join_terrain_checked(|| {
            checks += 1;
            anyhow::ensure!(checks < failure_at, "injected neighbor join cancellation");
            Ok(())
        });
        anyhow::ensure!(
            checks == failure_at
                && result
                    .is_err_and(|error| format!("{error:#}")
                        .contains("injected neighbor join cancellation")),
            "join did not reach the injected cancellation point"
        );
        Ok(())
    }

    fn matches_schedule(&self) -> bool {
        use native_session::worldgen::schedule::GenerationStage;
        let state = &self.paused.spawned.initialized.state;
        let batch = &state.batch;
        Arc::ptr_eq(&self.paused.identity, &self.live.paused_identity)
            && state.generator.inputs().sources().chunks().len() == self.live.source_count
            && batch
                .schedule()
                .requirements()
                .map(|(position, _)| position)
                .eq(self.live.covered.iter().copied())
            && self.paused.waiting_neighbor() == Some(self.live.neighbor)
            && batch
                .schedule()
                .required(self.live.neighbor)
                .is_some_and(|stage| stage >= GenerationStage::Spawn)
            && self.live.starts.iter().all(|&position| {
                batch
                    .schedule()
                    .completed(position)
                    .is_some_and(|stage| stage >= GenerationStage::StructureStarts)
            })
            && self.live.biomes.as_ref().is_none_or(|prepared| {
                prepared.references.iter().all(|&position| {
                    batch
                        .schedule()
                        .completed(position)
                        .is_some_and(|stage| stage >= GenerationStage::StructureReferences)
                }) && prepared
                    .generated
                    .iter()
                    .chain(&prepared.restored)
                    .all(|&position| {
                        batch
                            .schedule()
                            .completed(position)
                            .is_some_and(|stage| stage >= GenerationStage::Biomes)
                            && batch.biomes().chunk([position.x, position.z]).is_some()
                    })
            })
            && self
                .live
                .terrain_draft
                .as_ref()
                .is_none_or(|draft| draft.matches_batch(batch))
            && (!self.live.terrain_joined || self.live.terrain_draft.is_none())
    }

    fn live_is_current(&self, session: &LoadedSession) -> bool {
        if self.live.terrain_joined {
            self.paused
                .spawned
                .initialized
                .state
                .expanded_live
                .iter()
                .any(|guard| Arc::ptr_eq(guard, &self.live.guards))
        } else {
            self.live.is_current(session)
        }
    }

    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && self.paused.is_current(streamer, session, inputs)
            && self.matches_schedule()
            && self.live_is_current(session)
    }

    fn can_replay_ticks(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == self.paused.inputs
            && self.paused.can_replay_ticks(streamer, session, inputs)
            && self.matches_schedule()
            && self.live_is_current(session)
    }

    pub fn neighbor(&self) -> ChunkPos {
        self.live.neighbor
    }

    #[cfg(test)]
    pub(crate) fn terrain_joined(&self) -> bool {
        self.live.terrain_joined
    }

    pub fn added_positions(&self) -> &[SavedChunkPos] {
        &self.live.added
    }

    pub fn saved_positions(&self) -> &[SavedChunkPos] {
        &self.live.saved
    }

    pub fn prepared_starts(&self) -> &[ChunkPos] {
        &self.live.starts
    }

    #[cfg(test)]
    pub(crate) fn prepared_biomes(
        &self,
    ) -> Option<&crate::fresh_generation::existing::CapturedNeighborBiomes> {
        self.live.biomes.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn biome_chunk(
        &self,
        position: ChunkPos,
    ) -> Option<Arc<native_session::worldgen::QuartBiomeChunk>> {
        self.paused
            .spawned
            .initialized
            .state
            .batch
            .biomes()
            .chunk([position.x, position.z])
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn prepared_terrain(
        &self,
    ) -> Option<&crate::fresh_generation::existing::CapturedNeighborTerrain> {
        self.live.terrain_draft.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn terrain_snapshot(&self) -> Arc<native_world::loaded::World> {
        self.paused
            .spawned
            .initialized
            .state
            .batch
            .terrain()
            .snapshot()
    }

    #[cfg(test)]
    pub(crate) fn terrain(&self) -> &native_session::worldgen::CarvedTerrainWorld {
        self.paused.spawned.initialized.state.batch.terrain()
    }

    #[cfg(test)]
    pub(crate) fn restored_terrain(
        &self,
    ) -> &crate::fresh_generation::existing::RestoredSavedTerrain {
        &self.paused.spawned.initialized.state.restored
    }

    #[cfg(test)]
    pub(crate) fn saved_stage(
        &self,
        position: ChunkPos,
    ) -> Option<native_session::worldgen::schedule::GenerationStage> {
        self.paused
            .spawned
            .initialized
            .state
            .batch
            .saved_stage(position)
    }

    #[cfg(test)]
    pub(crate) fn postprocessing_ticks(
        &self,
    ) -> native_session::worldgen::chunk_ticks::ActivatedRegionTicks {
        self.paused.stage.ticks().activated_snapshot()
    }

    #[cfg(test)]
    pub(crate) fn expanded_live_guard_count(&self) -> usize {
        self.paused.expanded_live_guard_count()
    }

    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<(PausedMissingPostprocessing, PreparedNeighborLiveInputs)> {
        if !self.is_current(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("prepared neighbor starts are stale");
        }
        Ok((*self.paused, self.live))
    }

    pub fn into_replay_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<(PausedMissingPostprocessing, PreparedNeighborLiveInputs)> {
        if !self.can_replay_ticks(streamer, session, inputs) {
            crate::generation_staging::discard_async(self);
            anyhow::bail!("prepared neighbor starts cannot replay current ticks");
        }
        Ok((*self.paused, self.live))
    }
}

pub(crate) struct MissingNeighborStartPreparationError {
    pub captured: CapturedMissingNeighborDependencies,
    pub error: anyhow::Error,
}

pub(crate) enum MissingNeighborStartPreparationResult {
    Completed(PreparedMissingNeighborStarts),
    NeedsTickReplay(PreparedMissingNeighborStarts),
}

pub(crate) struct MissingNeighborStartPreparationWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PreparedMissingNeighborStarts>>,
    finished: bool,
}

impl MissingNeighborStartPreparationWorker {
    /// Capture live inputs before preparing starts on a worker. A failure or
    /// cancellation after spawning discards the private partial batch; the
    /// running session and disk are never modified.
    pub fn start(
        captured: CapturedMissingNeighborDependencies,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingNeighborStartPreparationError> {
        if !captured.is_current(streamer, session, &inputs) {
            return Err(MissingNeighborStartPreparationError {
                captured,
                error: anyhow::anyhow!("neighbor capture is stale"),
            });
        }
        let draft = match session.capture_generation_terrain_live_draft(
            captured
                .schedule
                .requirements()
                .map(|(position, _)| position),
        ) {
            Ok(draft) => draft,
            Err(error) => {
                return Err(MissingNeighborStartPreparationError { captured, error });
            }
        };
        let mut entity_sources = BTreeMap::new();
        let mut poi_sources = BTreeMap::new();
        for (position, source) in captured.extension.additions() {
            let position = ChunkPos {
                x: position.x,
                z: position.z,
            };
            entity_sources.insert(
                position,
                source
                    .entities
                    .as_ref()
                    .map(|chunk| Arc::clone(&chunk.document)),
            );
            poi_sources.insert(
                position,
                source.poi.as_ref().map(|chunk| Arc::clone(&chunk.document)),
            );
        }
        let guards = (|| -> Result<_> {
            if entity_sources.is_empty() {
                return Ok((None, None));
            }
            Ok((
                Some(session.capture_generation_entity_draft(&entity_sources)?),
                Some(
                    session.capture_generation_poi_with_deferred_shapes_and_unstarted_ticks(
                        &poi_sources,
                    )?,
                ),
            ))
        })();
        let (entities, poi) = match guards {
            Ok(guards) => guards,
            Err(error) => {
                return Err(MissingNeighborStartPreparationError { captured, error });
            }
        };
        let observed = captured.paused.spawned.initialized.state.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            (captured, draft, entities, poi),
            move |(captured, draft, entities, poi)| {
                let work = (|| -> Result<_> {
                    let CapturedMissingNeighborDependencies {
                        mut paused,
                        neighbor,
                        schedule,
                        extension,
                        ..
                    } = captured;
                    let stamp = paused.spawned.initialized.state.observed.stamp.clone();
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                            "neighbor start preparation was cancelled or became stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let entities = entities
                        .map(|draft| draft.validate_checked(&check))
                        .transpose()?;
                    check()?;
                    let added: Vec<_> = extension.additions().keys().copied().collect();
                    let covered: Vec<_> = schedule
                        .requirements()
                        .map(|(position, _)| position)
                        .collect();
                    let saved: Vec<_> = extension
                        .additions()
                        .iter()
                        .filter_map(|(&position, source)| {
                            source.terrain.is_some().then_some(position)
                        })
                        .collect();
                    let used_uuids = merge_generation_reservations(
                        &paused.spawned.used_uuids,
                        paused.stage.generated_drop_uuids(),
                    )?;
                    let state = &mut paused.spawned.initialized.state;
                    let starts = state.generator.prepare_captured_neighbor_starts(
                        &mut state.batch,
                        schedule,
                        extension,
                        &used_uuids,
                        &check,
                    )?;
                    check()?;
                    if !saved.is_empty() {
                        state.restored = state.generator.restore_captured_terrain()?;
                    }
                    let terrain = state.generator.bind_expanded_live_terrain_draft(
                        draft,
                        &state.restored,
                        &check,
                    )?;
                    let source_count = state.generator.inputs().sources().chunks().len();
                    check()?;
                    Ok(PreparedMissingNeighborStarts {
                        live: PreparedNeighborLiveInputs {
                            guards: Arc::new(ExpandedGenerationLiveGuards {
                                terrain,
                                entities,
                                poi,
                            }),
                            paused_identity: Arc::clone(&paused.identity),
                            source_count,
                            covered,
                            neighbor,
                            added,
                            saved,
                            starts,
                            biomes: None,
                            terrain_draft: None,
                            terrain_joined: false,
                        },
                        paused: Box::new(paused),
                        inputs: worker_inputs,
                    })
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-neighbor-structure-starts".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|((captured, draft, entities, poi), error)| {
            crate::generation_staging::discard_async((draft, entities, poi));
            MissingNeighborStartPreparationError {
                captured,
                error: anyhow::Error::new(error).context("cannot start neighbor preparation"),
            }
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingNeighborStartPreparationResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor start preparation stopped unexpectedly");
            }
        };
        self.finished = true;
        let prepared = result?;
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || prepared.inputs != self.inputs
        {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("neighbor start preparation was cancelled or became stale");
        }
        if prepared.is_current(streamer, session, inputs) {
            Ok(Some(MissingNeighborStartPreparationResult::Completed(
                prepared,
            )))
        } else if prepared.can_replay_ticks(streamer, session, inputs) {
            Ok(Some(
                MissingNeighborStartPreparationResult::NeedsTickReplay(prepared),
            ))
        } else {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("live inputs changed during neighbor start preparation");
        }
    }
}

impl Drop for MissingNeighborStartPreparationWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingNeighborBiomeStartError {
    pub prepared: PreparedMissingNeighborStarts,
    pub error: anyhow::Error,
}

/// Runs only the newly required reference and biome stages. The paused pass
/// and its live guards remain attached, including across a later tick replay.
pub(crate) struct MissingNeighborBiomeWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PreparedMissingNeighborStarts>>,
    finished: bool,
}

impl MissingNeighborBiomeWorker {
    pub fn start(
        prepared: PreparedMissingNeighborStarts,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingNeighborBiomeStartError> {
        if !prepared.is_current(streamer, session, &inputs) || prepared.live.biomes.is_some() {
            return Err(MissingNeighborBiomeStartError {
                prepared,
                error: anyhow::anyhow!("neighbor inputs are stale or biomes already prepared"),
            });
        }
        let observed = prepared.paused.spawned.initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            prepared,
            move |mut prepared| {
                let work = (|| -> Result<_> {
                    let state = &mut prepared.paused.spawned.initialized.state;
                    let stamp = state.observed.stamp.clone();
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                            "neighbor biome preparation was cancelled or became stale"
                        );
                        Ok(())
                    };
                    let biomes = state.generator.prepare_captured_neighbor_biomes(
                        &mut state.batch,
                        &state.restored,
                        &mut state.evaluator,
                        &check,
                    )?;
                    check()?;
                    prepared.live.biomes = Some(biomes);
                    Ok(prepared)
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-neighbor-biomes".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(prepared, error)| MissingNeighborBiomeStartError {
            prepared,
            error: anyhow::Error::new(error).context("cannot start neighbor biome preparation"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingNeighborStartPreparationResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor biome preparation stopped unexpectedly");
            }
        };
        self.finished = true;
        let prepared = result?;
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || prepared.inputs != self.inputs
        {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("neighbor biome preparation was cancelled or became stale");
        }
        if prepared.is_current(streamer, session, inputs) {
            Ok(Some(MissingNeighborStartPreparationResult::Completed(
                prepared,
            )))
        } else if prepared.can_replay_ticks(streamer, session, inputs) {
            Ok(Some(
                MissingNeighborStartPreparationResult::NeedsTickReplay(prepared),
            ))
        } else {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("live inputs changed during neighbor biome preparation");
        }
    }
}

impl Drop for MissingNeighborBiomeWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingNeighborTerrainStartError {
    pub prepared: PreparedMissingNeighborStarts,
    pub error: anyhow::Error,
}

/// Prepare additional terrain in bounded batches without replacing the
/// terrain snapshot retained by an interrupted postprocessing pass.
pub(crate) struct MissingNeighborTerrainWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<PreparedMissingNeighborStarts>>,
    finished: bool,
}

impl MissingNeighborTerrainWorker {
    pub fn start(
        prepared: PreparedMissingNeighborStarts,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        limit: usize,
        structure_orders: BTreeMap<ChunkPos, Vec<native_resources::packs::ResourceId>>,
    ) -> std::result::Result<Self, MissingNeighborTerrainStartError> {
        if !prepared.is_current(streamer, session, &inputs)
            || prepared.live.biomes.is_none()
            || prepared.live.terrain_joined
            || prepared
                .live
                .terrain_draft
                .as_ref()
                .is_some_and(|draft| draft.remaining() == 0)
            || limit == 0
        {
            return Err(MissingNeighborTerrainStartError {
                prepared,
                error: anyhow::anyhow!(
                    "neighbor terrain inputs are stale, incomplete or already prepared, or limit is zero"
                ),
            });
        }
        let observed = prepared.paused.spawned.initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            (prepared, structure_orders),
            move |(mut prepared, structure_orders)| {
                let work = (|| -> Result<_> {
                    let state = &mut prepared.paused.spawned.initialized.state;
                    let stamp = state.observed.stamp.clone();
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                            "neighbor terrain preparation was cancelled or became stale"
                        );
                        Ok(())
                    };
                    let draft = state.generator.prepare_captured_neighbor_terrain(
                        &state.batch,
                        &state.restored,
                        &mut state.evaluator,
                        prepared.live.terrain_draft.take().map(|draft| *draft),
                        prepared.live.neighbor,
                        limit,
                        &structure_orders,
                        &check,
                    )?;
                    check()?;
                    prepared.live.terrain_draft = Some(Box::new(draft));
                    Ok(prepared)
                })();
                let _ = sender.send(work);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-neighbor-terrain".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|((prepared, _), error)| MissingNeighborTerrainStartError {
            prepared,
            error: anyhow::Error::new(error).context("cannot start neighbor terrain preparation"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingNeighborStartPreparationResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor terrain preparation stopped unexpectedly");
            }
        };
        self.finished = true;
        let prepared = result?;
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || prepared.inputs != self.inputs
        {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("neighbor terrain preparation was cancelled or became stale");
        }
        if prepared.is_current(streamer, session, inputs) {
            Ok(Some(MissingNeighborStartPreparationResult::Completed(
                prepared,
            )))
        } else if prepared.can_replay_ticks(streamer, session, inputs) {
            Ok(Some(
                MissingNeighborStartPreparationResult::NeedsTickReplay(prepared),
            ))
        } else {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("live inputs changed during neighbor terrain preparation");
        }
    }
}

impl Drop for MissingNeighborTerrainWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingNeighborTerrainJoinStartError {
    pub prepared: PreparedMissingNeighborStarts,
    pub error: anyhow::Error,
}

pub(crate) enum MissingNeighborTerrainJoinResult {
    Completed(PreparedMissingNeighborStarts),
    NeedsTickReplay(PreparedMissingNeighborStarts),
    Failed {
        prepared: PreparedMissingNeighborStarts,
        error: anyhow::Error,
        needs_tick_replay: bool,
    },
}

/// Attach prepared terrain off the event loop while retaining the interrupted
/// callbacks and all live guards. A failed join returns the original draft.
pub(crate) struct MissingNeighborTerrainJoinWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<(PreparedMissingNeighborStarts, Result<()>)>,
    finished: bool,
}

impl MissingNeighborTerrainJoinWorker {
    pub fn start(
        prepared: PreparedMissingNeighborStarts,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingNeighborTerrainJoinStartError> {
        if !prepared.is_current(streamer, session, &inputs)
            || prepared.live.terrain_joined
            || prepared
                .live
                .terrain_draft
                .as_ref()
                .is_none_or(|draft| draft.remaining() != 0)
        {
            return Err(MissingNeighborTerrainJoinStartError {
                prepared,
                error: anyhow::anyhow!("neighbor terrain is stale, incomplete or already joined"),
            });
        }
        let observed = prepared.paused.spawned.initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            prepared,
            move |mut prepared| {
                let stamp = prepared
                    .paused
                    .spawned
                    .initialized
                    .state
                    .observed
                    .stamp
                    .clone();
                let work = prepared.join_terrain_checked(|| {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                        "neighbor terrain join was cancelled or became stale"
                    );
                    Ok(())
                });
                let _ = sender.send((prepared, work));
            },
            |task| {
                thread::Builder::new()
                    .name("missing-neighbor-terrain-join".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(prepared, error)| MissingNeighborTerrainJoinStartError {
            prepared,
            error: anyhow::Error::new(error).context("cannot start neighbor terrain join"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingNeighborTerrainJoinResult>> {
        if self.finished {
            return Ok(None);
        }
        let (prepared, result) = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("neighbor terrain join stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire)
            || !self.observed.is_current(streamer, session)
            || prepared.inputs != self.inputs
        {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("neighbor terrain join was cancelled or became stale");
        }
        let needs_tick_replay = if prepared.is_current(streamer, session, inputs) {
            false
        } else if prepared.can_replay_ticks(streamer, session, inputs) {
            true
        } else {
            crate::generation_staging::discard_async(prepared);
            anyhow::bail!("live inputs changed during neighbor terrain join");
        };
        match result {
            Ok(()) if needs_tick_replay => Ok(Some(
                MissingNeighborTerrainJoinResult::NeedsTickReplay(prepared),
            )),
            Ok(()) => Ok(Some(MissingNeighborTerrainJoinResult::Completed(prepared))),
            Err(error) => Ok(Some(MissingNeighborTerrainJoinResult::Failed {
                prepared,
                error,
                needs_tick_replay,
            })),
        }
    }
}

impl Drop for MissingNeighborTerrainJoinWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

pub(crate) struct MissingGenerationPostprocessingResumeError {
    pub paused: PausedMissingPostprocessing,
    pub error: anyhow::Error,
}

/// Missing neighbors preserve the private pass for an ordered retry. A failed
/// neighbor spawn may invalidate its batch, so that state is discarded.
pub(crate) enum MissingGenerationPostprocessingResult {
    Completed(PostprocessedMissingGeneration),
    /// The pass is still compatible, but its ticks must be replayed against
    /// the current session before it can participate in later work.
    NeedsTickReplay(PostprocessedMissingGeneration),
    Cancelled {
        spawned: SpawnedMissingGeneration,
    },
    NeedsChunk {
        paused: PausedMissingPostprocessing,
        position: ChunkPos,
    },
    NeedsPausedTickReplay {
        paused: PausedMissingPostprocessing,
        position: ChunkPos,
    },
    Failed {
        spawned: SpawnedMissingGeneration,
        error: anyhow::Error,
    },
    ResumeFailed {
        error: anyhow::Error,
    },
    CancelledDuringResume,
}

enum PostprocessingAdvance {
    Completed(crate::fresh_generation::existing::CapturedMixedPostprocessedRegion),
    NeedsChunk {
        stage: crate::fresh_generation::existing::CapturedMixedPostprocessingStage,
        next_target: usize,
        position: ChunkPos,
    },
}

fn advance_missing_postprocessing(
    spawned: &mut SpawnedMissingGeneration,
    inputs: &MissingGenerationPostprocessingInputs,
    targets: &[ChunkPos],
    next_target: usize,
    mut stage: crate::fresh_generation::existing::CapturedMixedPostprocessingStage,
    cancelled: &AtomicBool,
) -> Result<PostprocessingAdvance> {
    use native_session::worldgen::PostprocessingAttempt;
    let initialized = &mut spawned.initialized;
    let state = &mut initialized.state;
    let check = || -> Result<()> {
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire),
            "postprocessing cancelled"
        );
        anyhow::ensure!(
            state.observed.stamp.is_current(),
            "terrain assembly is stale"
        );
        Ok(())
    };
    let captured = inputs.captured();
    for (index, &position) in targets.iter().enumerate().skip(next_target) {
        loop {
            check()?;
            match stage.try_poll(&state.batch, &initialized.light, captured, position, 256)? {
                PostprocessingAttempt::Progress { complete: true } => break,
                PostprocessingAttempt::Progress { complete: false } => {}
                PostprocessingAttempt::NeedsChunk(position) => {
                    return Ok(PostprocessingAdvance::NeedsChunk {
                        stage,
                        next_target: index,
                        position,
                    });
                }
            }
        }
    }
    check()?;
    state.generator.drain_captured_mixed_postprocessing_light(
        &state.batch,
        &initialized.light,
        &mut stage,
        captured,
    )?;
    check()?;
    Ok(PostprocessingAdvance::Completed(stage.finish(
        &state.batch,
        &initialized.light,
        captured,
    )?))
}

pub(crate) struct MissingGenerationPostprocessingWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<MissingGenerationPostprocessingResult>,
    finished: bool,
}

impl MissingGenerationPostprocessingWorker {
    /// Convert all supplied spawns and process the selected chunks in order.
    /// A missing neighbor preserves the interrupted private pass.
    pub fn start(
        mut spawned: SpawnedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        targets: Vec<ChunkPos>,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingGenerationPostprocessingStartError> {
        let current = match MissingGenerationPostprocessingInputs::capture(session) {
            Ok(current) => current,
            Err(error) => {
                return Err(MissingGenerationPostprocessingStartError {
                    spawned,
                    error: error.context("cannot sample live postprocessing inputs"),
                });
            }
        };
        let unique: BTreeSet<_> = targets.iter().copied().collect();
        let available: BTreeSet<_> = spawned
            .spawns
            .iter()
            .map(|spawn| spawn.position())
            .collect();
        let error = if current != inputs {
            Some("spawn generation is stale")
        } else if targets.is_empty() || unique.len() != targets.len() {
            Some("postprocessing requires distinct chunk positions")
        } else if !unique.is_subset(&available) {
            Some("postprocessing target has no captured spawn")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationPostprocessingStartError {
                spawned,
                error: anyhow::anyhow!(error),
            });
        }
        if let Err(error) = spawned.rebase_inputs(streamer, session, &inputs.spawn) {
            return Err(MissingGenerationPostprocessingStartError {
                spawned,
                error: error.context("spawn generation is stale"),
            });
        }
        let observed = spawned.initialized.state.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            spawned,
            move |mut spawned| {
                let stage = (|| -> Result<_> {
                    let initialized = &mut spawned.initialized;
                    let state = &mut initialized.state;
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "postprocessing cancelled"
                        );
                        anyhow::ensure!(
                            state.observed.stamp.is_current(),
                            "terrain assembly is stale"
                        );
                        Ok(())
                    };
                    check()?;
                    validate_captured_spawn_reservations(
                        &state.generator,
                        &state.batch,
                        &initialized.light,
                        spawned
                            .spawns
                            .iter()
                            .map(|spawn| spawn.as_postprocessing_spawn()),
                        &worker_inputs.spawn,
                        &spawned.used_uuids,
                    )?;
                    check()?;
                    let captured = worker_inputs.captured();
                    let converted = state.generator.begin_captured_mixed_postprocessing_region(
                        &state.batch,
                        &initialized.light,
                        spawned
                            .spawns
                            .iter()
                            .map(|spawn| spawn.as_postprocessing_spawn()),
                        captured,
                    )?;
                    check()?;
                    state.generator.run_captured_mixed_postprocessing(
                        &state.batch,
                        &initialized.light,
                        converted,
                        targets.iter().copied(),
                        captured,
                    )
                })();
                let work = stage.and_then(|stage| {
                    advance_missing_postprocessing(
                        &mut spawned,
                        &worker_inputs,
                        &targets,
                        0,
                        stage,
                        &worker_cancelled,
                    )
                });
                let outcome = match work {
                    Ok(PostprocessingAdvance::Completed(completed)) => {
                        MissingGenerationPostprocessingResult::Completed(
                            PostprocessedMissingGeneration {
                                spawned,
                                inputs: worker_inputs,
                                targets,
                                completed,
                            },
                        )
                    }
                    Ok(PostprocessingAdvance::NeedsChunk {
                        stage,
                        next_target,
                        position,
                    }) => MissingGenerationPostprocessingResult::NeedsChunk {
                        paused: PausedMissingPostprocessing {
                            identity: Arc::new(()),
                            spawned,
                            inputs: worker_inputs,
                            targets,
                            next_target,
                            stage,
                        },
                        position,
                    },
                    Err(error) => MissingGenerationPostprocessingResult::Failed { spawned, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-postprocessing".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(spawned, error)| MissingGenerationPostprocessingStartError {
                spawned,
                error: anyhow::Error::new(error).context("cannot start postprocessing"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    /// Resume after the requested neighbor has reached the LIGHT stage in the
    /// same captured batch. Its spawn is completed before retrying the exact
    /// interrupted callback; no finished callback is repeated.
    pub fn resume(
        paused: PausedMissingPostprocessing,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingGenerationPostprocessingResumeError> {
        use native_session::worldgen::schedule::GenerationStage;
        let neighbor = paused.waiting_neighbor();
        let terrain_guard = paused.stage.creature_spawn_terrain_guard();
        let drop_uuids: BTreeSet<_> = paused.stage.generated_drop_uuids().collect();
        let error = if !paused.is_current(streamer, session, &inputs) {
            Some("paused postprocessing is stale")
        } else if terrain_guard.is_none() {
            Some("postprocessing light was drained or the pass failed")
        } else if drop_uuids
            .iter()
            .any(|uuid| paused.spawned.used_uuids.contains(uuid))
        {
            Some("postprocessing drop conflicts with a reserved entity UUID")
        } else if neighbor.is_none() {
            Some("postprocessing is not waiting for a neighbor")
        } else if neighbor.is_some_and(|pos| {
            paused
                .spawned
                .spawns
                .iter()
                .any(|spawn| spawn.position() == pos)
                || !paused
                    .spawned
                    .initialized
                    .state
                    .batch
                    .schedule()
                    .ready(pos, GenerationStage::Spawn)
        }) {
            Some("neighbor spawn dependencies are incomplete or already registered")
        } else {
            None
        };
        if let Some(error) = error {
            return Err(MissingGenerationPostprocessingResumeError {
                paused,
                error: anyhow::anyhow!(error),
            });
        }
        let neighbor = neighbor.expect("validated waiting neighbor");
        let terrain_guard = terrain_guard.expect("validated postprocessing terrain guard");
        let observed = paused.spawned.initialized.state.observed.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            paused,
            move |paused| {
                let PausedMissingPostprocessing {
                    identity: _,
                    mut spawned,
                    inputs: worker_inputs,
                    targets,
                    next_target,
                    mut stage,
                } = paused;
                if worker_cancelled.load(Ordering::Acquire) {
                    crate::generation_staging::discard_async(stage);
                    let _ =
                        sender.send(MissingGenerationPostprocessingResult::Cancelled { spawned });
                    return;
                }
                let next = (|| -> Result<_> {
                    let stamp = spawned.initialized.state.observed.stamp.clone();
                    let mut check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "neighbor spawn cancelled"
                        );
                        anyhow::ensure!(stamp.is_current(), "terrain assembly is stale");
                        Ok(())
                    };
                    let mut construct = |id: &native_resources::packs::ResourceId| {
                        let construction =
                            native_session::worldgen::FreshCreatureRandom::from_entropy(id)?
                                .construction;
                        anyhow::ensure!(
                            !drop_uuids.contains(&construction.uuid),
                            "generated creature UUID conflicts with a postprocessing drop"
                        );
                        Ok(construction)
                    };
                    let initialized = &mut spawned.initialized;
                    let state = &mut initialized.state;
                    check()?;
                    state
                        .generator
                        .validate_captured_entity_reservations(&state.batch, &drop_uuids)?;
                    check()?;
                    state
                        .generator
                        .set_creature_terrain_guard(Some(terrain_guard));
                    let result = state.generator.complete_captured_spawn(
                        &mut state.batch,
                        &mut initialized.light,
                        neighbor,
                        worker_inputs.spawn.captured(),
                        &mut spawned.used_uuids,
                        &mut construct,
                        &mut check,
                    );
                    state.generator.set_creature_terrain_guard(None);
                    let next = result?;
                    validate_captured_spawn_reservations(
                        &state.generator,
                        &state.batch,
                        &initialized.light,
                        [next.as_postprocessing_spawn()],
                        &worker_inputs.spawn,
                        &spawned.used_uuids,
                    )?;
                    check()?;
                    Ok(next)
                })();
                let next = match next {
                    Ok(next) => next,
                    Err(error) => {
                        let _ = sender
                            .send(MissingGenerationPostprocessingResult::ResumeFailed { error });
                        return;
                    }
                };
                let initialized = &mut spawned.initialized;
                let state = &mut initialized.state;
                if let Err(error) = state.generator.add_captured_mixed_postprocessing_neighbor(
                    &state.batch,
                    &initialized.light,
                    &mut stage,
                    next.as_postprocessing_spawn(),
                    worker_inputs.captured(),
                ) {
                    let _ =
                        sender.send(MissingGenerationPostprocessingResult::ResumeFailed { error });
                    return;
                }
                spawned.spawns.push(next);
                let work = advance_missing_postprocessing(
                    &mut spawned,
                    &worker_inputs,
                    &targets,
                    next_target,
                    stage,
                    &worker_cancelled,
                );
                let outcome = match work {
                    Ok(PostprocessingAdvance::Completed(completed)) => {
                        MissingGenerationPostprocessingResult::Completed(
                            PostprocessedMissingGeneration {
                                spawned,
                                inputs: worker_inputs,
                                targets,
                                completed,
                            },
                        )
                    }
                    Ok(PostprocessingAdvance::NeedsChunk {
                        stage,
                        next_target,
                        position,
                    }) => MissingGenerationPostprocessingResult::NeedsChunk {
                        paused: PausedMissingPostprocessing {
                            identity: Arc::new(()),
                            spawned,
                            inputs: worker_inputs,
                            targets,
                            next_target,
                            stage,
                        },
                        position,
                    },
                    Err(error) => MissingGenerationPostprocessingResult::Failed { spawned, error },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-postprocessing-resume".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(paused, error)| MissingGenerationPostprocessingResumeError {
                paused,
                error: anyhow::Error::new(error).context("cannot resume postprocessing"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationPostprocessingResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("postprocessing stopped unexpectedly");
            }
        };
        self.finished = true;
        if !self.observed.is_current(streamer, session)
            || !MissingGenerationPostprocessingInputs::capture(session)
                .is_ok_and(|current| current == *inputs)
        {
            crate::generation_staging::discard_async(result);
            anyhow::bail!("postprocessing became stale");
        }
        let result = match result {
            MissingGenerationPostprocessingResult::Completed(completed)
                if completed.inputs == self.inputs
                    && completed.is_current(streamer, session, inputs) =>
            {
                MissingGenerationPostprocessingResult::Completed(completed)
            }
            MissingGenerationPostprocessingResult::Completed(completed)
                if completed.inputs == self.inputs
                    && completed.can_replay_ticks(streamer, session, inputs) =>
            {
                MissingGenerationPostprocessingResult::NeedsTickReplay(completed)
            }
            MissingGenerationPostprocessingResult::NeedsChunk { paused, position }
                if paused.inputs == self.inputs
                    && paused.waiting_neighbor() == Some(position)
                    && paused.is_current(streamer, session, inputs) =>
            {
                MissingGenerationPostprocessingResult::NeedsChunk { paused, position }
            }
            MissingGenerationPostprocessingResult::NeedsChunk { paused, position }
                if paused.inputs == self.inputs
                    && paused.waiting_neighbor() == Some(position)
                    && paused.can_replay_ticks(streamer, session, inputs) =>
            {
                MissingGenerationPostprocessingResult::NeedsPausedTickReplay { paused, position }
            }
            result
                if self.inputs == *inputs
                    && match &result {
                        MissingGenerationPostprocessingResult::Cancelled { spawned }
                        | MissingGenerationPostprocessingResult::Failed { spawned, .. } => {
                            spawned.is_current(streamer, session, &inputs.spawn)
                        }
                        MissingGenerationPostprocessingResult::ResumeFailed { .. }
                        | MissingGenerationPostprocessingResult::CancelledDuringResume => true,
                        _ => false,
                    } =>
            {
                result
            }
            stale => {
                crate::generation_staging::discard_async(stale);
                anyhow::bail!("live generation inputs changed during postprocessing");
            }
        };
        if self.cancelled.load(Ordering::Acquire) {
            let mut spawned = match result {
                MissingGenerationPostprocessingResult::Completed(completed)
                | MissingGenerationPostprocessingResult::NeedsTickReplay(completed) => {
                    let PostprocessedMissingGeneration {
                        spawned, completed, ..
                    } = completed;
                    crate::generation_staging::discard_async(completed);
                    spawned
                }
                MissingGenerationPostprocessingResult::NeedsChunk { paused, .. }
                | MissingGenerationPostprocessingResult::NeedsPausedTickReplay { paused, .. } => {
                    let PausedMissingPostprocessing { spawned, stage, .. } = paused;
                    crate::generation_staging::discard_async(stage);
                    spawned
                }
                MissingGenerationPostprocessingResult::Cancelled { spawned }
                | MissingGenerationPostprocessingResult::Failed { spawned, .. } => spawned,
                MissingGenerationPostprocessingResult::ResumeFailed { .. }
                | MissingGenerationPostprocessingResult::CancelledDuringResume => {
                    return Ok(Some(
                        MissingGenerationPostprocessingResult::CancelledDuringResume,
                    ));
                }
            };
            if !spawned.is_current(streamer, session, &inputs.spawn)
                && let Err(error) = spawned.rebase_inputs(streamer, session, &inputs.spawn)
            {
                crate::generation_staging::discard_async(spawned);
                return Err(error.context("cancelled spawn generation became stale"));
            }
            return Ok(Some(MissingGenerationPostprocessingResult::Cancelled {
                spawned,
            }));
        }
        Ok(Some(result))
    }
}

impl Drop for MissingGenerationPostprocessingWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

fn check_replayed_generated_ticks(
    generated: &native_session::worldgen::chunk_ticks::RegionTicks,
    live: &native_session::worldgen::chunk_ticks::RegionTicks,
) -> Result<()> {
    anyhow::ensure!(
        generated.game_time() == live.game_time()
            && generated.next_sub_tick() == live.next_sub_tick()
            && generated
                .registration_order()
                .iter()
                .all(|&pos| generated.chunk(pos) == live.chunk(pos)),
        "replayed live and generated tick queues differ"
    );
    Ok(())
}

/// The postprocessing pass and its scheduling replay share one live queue
/// capture. Terrain, entities, holder callbacks and saves still need their
/// own reconciliation before either part can affect the running world.
pub(crate) struct ReplayedMissingGenerationTicks {
    postprocessed: PostprocessedMissingGeneration,
    inputs: MissingGenerationPostprocessingInputs,
    replayed: native_session::loaded::ReplayedGeneratedTicks,
    prepared: crate::fresh_generation::existing::CapturedMixedTickRebase,
    transfer: Result<native_session::loaded::PreparedGeneratedTickTransfer>,
}

pub(crate) struct MissingGenerationTickRebaseError {
    pub postprocessed: PostprocessedMissingGeneration,
    pub error: anyhow::Error,
}

impl ReplayedMissingGenerationTicks {
    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && self
                .postprocessed
                .can_replay_ticks(streamer, session, inputs)
            && self.replayed.is_current(session)
            && self.transfer.as_ref().map_or(true, |transfer| {
                transfer.is_current(&self.replayed, session)
            })
    }

    pub fn targets(&self) -> &[ChunkPos] {
        self.postprocessed.targets()
    }

    /// Reuse the completed pass at the captured time without running its
    /// callbacks again. The returned queues still do not authorize attaching
    /// chunks or writing a world.
    pub fn into_rebased(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<
        (
            PostprocessedMissingGeneration,
            native_session::loaded::ReplayedGeneratedTicks,
            Result<native_session::loaded::PreparedGeneratedTickTransfer>,
        ),
        MissingGenerationTickRebaseError,
    > {
        if !self.is_current(streamer, session, inputs) {
            let Self {
                postprocessed,
                replayed,
                prepared,
                transfer,
                ..
            } = self;
            crate::generation_staging::discard_async((replayed, prepared, transfer));
            return Err(MissingGenerationTickRebaseError {
                postprocessed,
                error: anyhow::anyhow!("replayed generation ticks are stale"),
            });
        }
        let Self {
            mut postprocessed,
            replayed,
            prepared,
            transfer,
            ..
        } = self;
        let spawned = &mut postprocessed.spawned;
        let result = postprocessed.completed.apply_tick_rebase(prepared, || {
            spawned.rebase_inputs(streamer, session, &inputs.spawn)
        });
        if let Err((prepared, error)) = result {
            crate::generation_staging::discard_async((replayed, prepared, transfer));
            return Err(MissingGenerationTickRebaseError {
                postprocessed,
                error: error.context("cannot rebase completed postprocessing"),
            });
        }
        postprocessed.inputs = inputs.clone();
        Ok((postprocessed, replayed, transfer))
    }
}

pub(crate) struct MissingGenerationTickReplayStartError {
    pub postprocessed: PostprocessedMissingGeneration,
    pub error: anyhow::Error,
}

pub(crate) enum MissingGenerationTickReplayResult {
    Completed(ReplayedMissingGenerationTicks),
    /// The live timing or queues advanced while the worker ran. The original
    /// pass can be retried against a fresh capture if its dependencies hold.
    Retry {
        postprocessed: PostprocessedMissingGeneration,
    },
    Stale {
        postprocessed: PostprocessedMissingGeneration,
    },
    Cancelled {
        postprocessed: PostprocessedMissingGeneration,
    },
    Failed {
        postprocessed: PostprocessedMissingGeneration,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationTickReplayWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<(
        PostprocessedMissingGeneration,
        Result<(
            native_session::loaded::ReplayedGeneratedTicks,
            crate::fresh_generation::existing::CapturedMixedTickRebase,
            Result<native_session::loaded::PreparedGeneratedTickTransfer>,
        )>,
    )>,
    finished: bool,
}

impl MissingGenerationTickReplayWorker {
    /// Fork and replay live queues on a worker. Cancellation, queue conflicts
    /// and clock advancement return the untouched pass for a checked retry.
    pub fn start(
        postprocessed: PostprocessedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingGenerationTickReplayStartError> {
        if !postprocessed.can_replay_ticks(streamer, session, &inputs) {
            return Err(MissingGenerationTickReplayStartError {
                postprocessed,
                error: anyhow::anyhow!("postprocessing dependencies changed"),
            });
        }
        let capture = match session.capture_saved_tick_queues() {
            Ok(capture)
                if capture.game_time() == inputs.game_time
                    && capture.next_sub_tick() == inputs.next_sub_tick =>
            {
                capture
            }
            Ok(_) => {
                return Err(MissingGenerationTickReplayStartError {
                    postprocessed,
                    error: anyhow::anyhow!("live tick timing differs from postprocessing inputs"),
                });
            }
            Err(error) => {
                return Err(MissingGenerationTickReplayStartError {
                    postprocessed,
                    error: error.context("cannot capture live tick queues"),
                });
            }
        };
        let observed = postprocessed.spawned.initialized.state.observed.clone();
        let stamp = observed.stamp.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            postprocessed,
            move |postprocessed| {
                let work = (|| -> Result<_> {
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                        "tick replay was cancelled or became stale"
                    );
                    let replayed =
                        capture.replay_generated_ticks(postprocessed.completed.region().ticks())?;
                    let prepared = postprocessed
                        .completed
                        .prepare_tick_rebase(capture.game_time(), capture.next_sub_tick())?;
                    check_replayed_generated_ticks(prepared.ticks(), replayed.ticks())?;
                    // Keep the replay usable even when an unsupported tick
                    // prevents a later transfer to the live typed queues.
                    let transfer = replayed.prepare_transfer_for_targets(postprocessed.targets());
                    anyhow::ensure!(
                        !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                        "tick replay was cancelled or became stale"
                    );
                    Ok((replayed, prepared, transfer))
                })();
                let _ = sender.send((postprocessed, work));
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-tick-replay".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(postprocessed, error)| MissingGenerationTickReplayStartError {
                postprocessed,
                error: anyhow::Error::new(error).context("cannot start generated tick replay"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationTickReplayResult>> {
        if self.finished {
            return Ok(None);
        }
        let (postprocessed, result) = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("generated tick replay stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationTickReplayResult::Cancelled {
                postprocessed,
            }));
        }
        if !self.observed.is_current(streamer, session)
            || !postprocessed.can_replay_ticks(streamer, session, inputs)
        {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationTickReplayResult::Stale {
                postprocessed,
            }));
        }
        if self.inputs != *inputs {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationTickReplayResult::Retry {
                postprocessed,
            }));
        }
        Ok(Some(match result {
            Ok((replayed, prepared, transfer)) if replayed.is_current(session) => {
                MissingGenerationTickReplayResult::Completed(ReplayedMissingGenerationTicks {
                    postprocessed,
                    inputs: inputs.clone(),
                    replayed,
                    prepared,
                    transfer,
                })
            }
            Ok((replayed, prepared, transfer)) => {
                crate::generation_staging::discard_async((replayed, prepared, transfer));
                MissingGenerationTickReplayResult::Retry { postprocessed }
            }
            Err(error) => MissingGenerationTickReplayResult::Failed {
                postprocessed,
                error,
            },
        }))
    }
}

impl Drop for MissingGenerationTickReplayWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// An interrupted pass and the live queue snapshot against which its tick
/// history was rebased. Other live effects still need reconciliation.
pub(crate) struct ReplayedPausedMissingGenerationTicks {
    paused: PausedMissingPostprocessing,
    inputs: MissingGenerationPostprocessingInputs,
    replayed: native_session::loaded::ReplayedGeneratedTicks,
}

pub(crate) struct MissingGenerationPausedTickReplayError {
    pub paused: PausedMissingPostprocessing,
    pub error: anyhow::Error,
}

impl ReplayedPausedMissingGenerationTicks {
    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.inputs == *inputs
            && self.paused.is_current(streamer, session, inputs)
            && self.replayed.is_current(session)
    }

    /// The returned pass can resume the same callback, but neither part
    /// authorizes publishing generated chunks or changing saved files.
    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<
        (
            PausedMissingPostprocessing,
            native_session::loaded::ReplayedGeneratedTicks,
        ),
        MissingGenerationPausedTickReplayError,
    > {
        if !self.is_current(streamer, session, inputs) {
            let Self {
                paused, replayed, ..
            } = self;
            crate::generation_staging::discard_async(replayed);
            return Err(MissingGenerationPausedTickReplayError {
                paused,
                error: anyhow::anyhow!("replayed paused generation ticks are stale"),
            });
        }
        Ok((self.paused, self.replayed))
    }
}

pub(crate) enum MissingGenerationPausedTickReplayResult {
    Completed(ReplayedPausedMissingGenerationTicks),
    Retry {
        paused: PausedMissingPostprocessing,
    },
    Stale {
        paused: PausedMissingPostprocessing,
    },
    Cancelled {
        paused: PausedMissingPostprocessing,
    },
    Failed {
        paused: PausedMissingPostprocessing,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationPausedTickReplayWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<(
        PausedMissingPostprocessing,
        Result<native_session::loaded::ReplayedGeneratedTicks>,
    )>,
    finished: bool,
}

impl MissingGenerationPausedTickReplayWorker {
    /// Rebase a paused pass against a live queue capture without blocking the
    /// event loop or rerunning any already-completed callback.
    pub fn start(
        paused: PausedMissingPostprocessing,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingGenerationPausedTickReplayError> {
        if !paused.can_replay_ticks(streamer, session, &inputs) {
            return Err(MissingGenerationPausedTickReplayError {
                paused,
                error: anyhow::anyhow!("paused postprocessing dependencies changed"),
            });
        }
        let capture = match session.capture_saved_tick_queues() {
            Ok(capture)
                if capture.game_time() == inputs.game_time
                    && capture.next_sub_tick() == inputs.next_sub_tick =>
            {
                capture
            }
            Ok(_) => {
                return Err(MissingGenerationPausedTickReplayError {
                    paused,
                    error: anyhow::anyhow!("live tick timing differs from paused inputs"),
                });
            }
            Err(error) => {
                return Err(MissingGenerationPausedTickReplayError {
                    paused,
                    error: error.context("cannot capture live tick queues"),
                });
            }
        };
        let observed = paused.spawned.initialized.state.observed.clone();
        let stamp = observed.stamp.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            paused,
            move |mut paused| {
                let work = (|| -> Result<_> {
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                            "paused tick replay was cancelled or became stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let replayed = capture.replay_generated_ticks(paused.stage.ticks())?;
                    check()?;
                    let previous_inputs = paused.inputs.clone();
                    let SpawnedMissingGeneration { initialized, spawns, .. } = &mut paused.spawned;
                    let previous = paused.stage.rebase_tick_clock(
                        &initialized.state.batch,
                        &initialized.light,
                        previous_inputs.captured(),
                        worker_inputs.captured(),
                        |generated| check_replayed_generated_ticks(generated, replayed.ticks()),
                        || {
                            check()?;
                            crate::fresh_generation::existing::CapturedCompletedSpawn::rebase_new_chunk_times(
                                spawns,
                                previous_inputs.spawn.last_update,
                                worker_inputs.spawn.last_update,
                            )
                        },
                    )?;
                    paused.spawned.inputs = worker_inputs.spawn.clone();
                    paused.inputs = worker_inputs.clone();
                    drop(previous);
                    check()?;
                    Ok(replayed)
                })();
                let _ = sender.send((paused, work));
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-paused-tick-replay".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(paused, error)| MissingGenerationPausedTickReplayError {
            paused,
            error: anyhow::Error::new(error).context("cannot start paused tick replay"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationPausedTickReplayResult>> {
        if self.finished {
            return Ok(None);
        }
        let (paused, result) = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("paused tick replay stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationPausedTickReplayResult::Cancelled {
                paused,
            }));
        }
        if !self.observed.is_current(streamer, session)
            || !paused.can_replay_ticks(streamer, session, inputs)
        {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationPausedTickReplayResult::Stale {
                paused,
            }));
        }
        if self.inputs != *inputs {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationPausedTickReplayResult::Retry {
                paused,
            }));
        }
        Ok(Some(match result {
            Ok(replayed)
                if replayed.is_current(session) && paused.is_current(streamer, session, inputs) =>
            {
                MissingGenerationPausedTickReplayResult::Completed(
                    ReplayedPausedMissingGenerationTicks {
                        paused,
                        inputs: inputs.clone(),
                        replayed,
                    },
                )
            }
            Ok(replayed) => {
                crate::generation_staging::discard_async(replayed);
                MissingGenerationPausedTickReplayResult::Retry { paused }
            }
            Err(error) => MissingGenerationPausedTickReplayResult::Failed { paused, error },
        }))
    }
}

impl Drop for MissingGenerationPausedTickReplayWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// A generated storage candidate and the exact private pass that produced it.
/// Live effects, other converted chunks, clocks and disk writes still require
/// reconciliation before this can be attached to a session or saved.
pub(crate) struct PreparedMissingGenerationSave {
    postprocessed: PostprocessedMissingGeneration,
    candidate: crate::fresh_generation::existing::CapturedMixedSaveCandidate,
    runtime: Box<MaterializedMissingGeneration>,
    materialized_positions: Vec<ChunkPos>,
}

/// Runtime terrain and the heightmaps encoded by the same completed pass.
/// Source and replacement entity/POI documents remain in `data`.
pub(crate) struct MaterializedMissingGeneration {
    pub data: native_persistence::save::MaterializedCapturedGeneration,
    pub heightmaps: BTreeMap<ChunkPos, native_persistence::heightmap::SpawnHeightmaps>,
}

pub(crate) struct MissingGenerationSavePartsError {
    pub prepared: Box<PreparedMissingGenerationSave>,
    pub error: anyhow::Error,
}

impl MissingGenerationSavePartsError {
    /// Discard the retained candidate away from the event loop when a retry
    /// is not possible or desired.
    pub fn discard(self) -> anyhow::Error {
        crate::generation_staging::discard_async(self.prepared);
        self.error
    }
}

fn materialized_generation_heightmaps(
    completed: &crate::fresh_generation::existing::CapturedMixedPostprocessedRegion,
    targets: &[ChunkPos],
    data: &native_persistence::save::MaterializedCapturedGeneration,
    mut check: impl FnMut() -> Result<()>,
) -> Result<BTreeMap<ChunkPos, native_persistence::heightmap::SpawnHeightmaps>> {
    use native_persistence::heightmap::SpawnHeightmaps;

    anyhow::ensure!(
        data.chunks.len() == targets.len(),
        "materialized generation coverage differs"
    );
    let mut heightmaps = BTreeMap::new();
    for &pos in targets {
        check()?;
        let key = native_persistence::world::ChunkPos { x: pos.x, z: pos.z };
        let chunk = data
            .chunks
            .get(&key)
            .context("materialized chunk is missing")?;
        anyhow::ensure!(
            data.world.chunks.get(&pos).is_some_and(|chunk| {
                chunk.position == pos && chunk.status.as_deref() == Some("minecraft:full")
            }),
            "materialized runtime terrain is not FULL"
        );
        let expected = completed
            .region()
            .heightmaps()
            .get(&pos)
            .context("completed heightmaps are missing")?
            .spawn_heightmaps();
        let actual = SpawnHeightmaps::read(&chunk.terrain.document, expected.bounds())?;
        anyhow::ensure!(
            actual.is_complete() && actual == expected,
            "materialized heightmaps differ from postprocessing"
        );
        anyhow::ensure!(
            heightmaps.insert(pos, actual).is_none(),
            "duplicate materialized generation target"
        );
    }
    check()?;
    Ok(heightmaps)
}

impl PreparedMissingGenerationSave {
    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        self.candidate.matches_pass(&self.postprocessed.completed)
            && self.postprocessed.is_current(streamer, session, inputs)
    }

    pub fn targets(&self) -> &[ChunkPos] {
        self.postprocessed.targets()
    }

    /// Chunk documents and runtime terrain covered by this candidate.
    /// Converted neighbors can extend beyond the requested targets.
    pub fn materialized_positions(&self) -> &[ChunkPos] {
        &self.materialized_positions
    }

    /// Recover the completed pass for tick replay. Encoded and materialized
    /// outputs still carry the old clock, so discard them off the event loop.
    pub fn into_postprocessed_for_replay(self) -> PostprocessedMissingGeneration {
        let Self {
            postprocessed,
            candidate,
            runtime,
            materialized_positions: _,
        } = self;
        crate::generation_staging::discard_async((candidate, runtime));
        postprocessed
    }

    /// No returned part authorizes publication or a save by itself. A stale
    /// result retains the complete candidate for a checked retry.
    pub fn into_checked_parts(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<
        (
            PostprocessedMissingGeneration,
            crate::fresh_generation::existing::CapturedMixedSaveCandidate,
            Box<MaterializedMissingGeneration>,
        ),
        MissingGenerationSavePartsError,
    > {
        if !self.is_current(streamer, session, inputs) {
            return Err(MissingGenerationSavePartsError {
                prepared: Box::new(self),
                error: anyhow::anyhow!("captured save candidate is stale"),
            });
        }
        Ok((self.postprocessed, self.candidate, self.runtime))
    }
}

pub(crate) struct MissingGenerationSaveStartError {
    pub postprocessed: PostprocessedMissingGeneration,
    pub error: anyhow::Error,
}

/// A reported error or cancellation retains the private postprocessing result
/// so its caller can retry with an appropriate validator.
pub(crate) enum MissingGenerationSaveResult {
    Completed(PreparedMissingGenerationSave),
    /// Only timing changed; retain the encoded and materialized candidate.
    NeedsTickReplay {
        prepared: PreparedMissingGenerationSave,
    },
    /// Non-timing inputs changed; keep the pass so its caller can decide how
    /// to recover without publishing the obsolete candidate.
    Stale {
        postprocessed: PostprocessedMissingGeneration,
    },
    Cancelled {
        postprocessed: PostprocessedMissingGeneration,
    },
    Failed {
        postprocessed: PostprocessedMissingGeneration,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationSaveWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<MissingGenerationSaveResult>,
    finished: bool,
}

#[derive(Clone, Copy)]
enum MissingGenerationSaveCoverage {
    Requested,
    Converted,
}

impl MissingGenerationSaveWorker {
    /// Encode and materialize postprocessed terrain, entities and POIs on a
    /// worker. The POI validator must use the captured generation registry.
    /// The result remains private and cannot be written or attached yet.
    pub fn start(
        postprocessed: PostprocessedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        region_timestamp_seconds: u32,
        validate_poi_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>
        + Send
        + 'static,
    ) -> std::result::Result<Self, MissingGenerationSaveStartError> {
        Self::start_with_coverage(
            postprocessed,
            streamer,
            session,
            inputs,
            region_timestamp_seconds,
            validate_poi_type,
            MissingGenerationSaveCoverage::Requested,
        )
    }

    /// Prepare the same candidate together with every converted neighbor.
    /// Deferred callbacks and the remaining live effects still need a
    /// coordinated publication; this does not authorize writing the world.
    pub fn start_with_converted_neighbors(
        postprocessed: PostprocessedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        region_timestamp_seconds: u32,
        validate_poi_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>
        + Send
        + 'static,
    ) -> std::result::Result<Self, MissingGenerationSaveStartError> {
        Self::start_with_coverage(
            postprocessed,
            streamer,
            session,
            inputs,
            region_timestamp_seconds,
            validate_poi_type,
            MissingGenerationSaveCoverage::Converted,
        )
    }

    fn start_with_coverage(
        postprocessed: PostprocessedMissingGeneration,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
        region_timestamp_seconds: u32,
        mut validate_poi_type: impl FnMut(&native_persistence::nbt::JavaString) -> Result<()>
        + Send
        + 'static,
        coverage: MissingGenerationSaveCoverage,
    ) -> std::result::Result<Self, MissingGenerationSaveStartError> {
        if !postprocessed.is_current(streamer, session, &inputs) {
            return Err(MissingGenerationSaveStartError {
                postprocessed,
                error: anyhow::anyhow!("postprocessed generation is stale"),
            });
        }
        if postprocessed.spawned.initialized.state.is_observed() {
            return Err(MissingGenerationSaveStartError {
                postprocessed,
                error: anyhow::anyhow!(
                    "observed structure, entity and live-light changes need save reconciliation"
                ),
            });
        }
        let observed = postprocessed.spawned.initialized.state.observed.clone();
        let worker_inputs = inputs.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            postprocessed,
            move |mut postprocessed| {
                let work = (|| -> Result<_> {
                    let initialized = &mut postprocessed.spawned.initialized;
                    let state = &mut initialized.state;
                    let stamp = state.observed.stamp.clone();
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire),
                            "save candidate preparation cancelled"
                        );
                        anyhow::ensure!(stamp.is_current(), "terrain assembly is stale");
                        Ok(())
                    };
                    let captured = worker_inputs.captured();
                    check()?;
                    let converted = match coverage {
                        MissingGenerationSaveCoverage::Requested => None,
                        MissingGenerationSaveCoverage::Converted => {
                            Some(state.generator.captured_mixed_converted_preview(
                                &state.batch,
                                &initialized.light,
                                &postprocessed.completed,
                                captured,
                                &check,
                            )?)
                        }
                    };
                    let components = if let Some(converted) = &converted {
                        state.generator.captured_mixed_converted_components(
                            &state.batch,
                            &initialized.light,
                            &postprocessed.completed,
                            converted,
                            captured,
                            &check,
                        )?
                    } else {
                        let sections = state.generator.captured_mixed_postprocessed_sections(
                            &state.batch,
                            &initialized.light,
                            &postprocessed.completed,
                            postprocessed.targets.iter().copied(),
                            captured,
                        )?;
                        check()?;
                        state.generator.captured_mixed_postprocessed_components(
                            &state.batch,
                            &initialized.light,
                            &postprocessed.completed,
                            &sections,
                            captured,
                        )?
                    };
                    check()?;
                    let drafts = state.generator.draft_captured_mixed_full_chunks(
                        &state.batch,
                        &initialized.light,
                        &postprocessed.completed,
                        &components,
                        captured,
                    )?;
                    check()?;
                    let poi = if let Some(converted) = &converted {
                        state
                            .generator
                            .draft_captured_mixed_converted_existing_poi(
                                &state.batch,
                                &initialized.light,
                                &postprocessed.completed,
                                &components,
                                converted,
                                captured,
                                &mut validate_poi_type,
                            )?
                    } else {
                        state.generator.draft_captured_mixed_existing_poi(
                            &state.batch,
                            &initialized.light,
                            &postprocessed.completed,
                            &components,
                            captured,
                            &mut validate_poi_type,
                        )?
                    };
                    check()?;
                    let candidate = state.generator.stage_captured_mixed_full_save_plan(
                        &state.batch,
                        &initialized.light,
                        &postprocessed.completed,
                        &components,
                        &drafts,
                        &poi,
                        captured,
                        region_timestamp_seconds,
                    )?;
                    check()?;
                    let data = state.generator.materialize_captured_mixed_save_candidate(
                        &postprocessed.completed,
                        &candidate,
                        &check,
                    )?;
                    let materialized_positions = match coverage {
                        MissingGenerationSaveCoverage::Requested => postprocessed.targets.clone(),
                        MissingGenerationSaveCoverage::Converted => postprocessed
                            .completed
                            .region()
                            .ticks()
                            .registration_order()
                            .to_vec(),
                    };
                    let heightmaps = materialized_generation_heightmaps(
                        &postprocessed.completed,
                        &materialized_positions,
                        &data,
                        &check,
                    )?;
                    check()?;
                    Ok((
                        candidate,
                        Box::new(MaterializedMissingGeneration { data, heightmaps }),
                        materialized_positions,
                    ))
                })();
                let outcome = match work {
                    Ok((candidate, runtime, materialized_positions)) => {
                        MissingGenerationSaveResult::Completed(PreparedMissingGenerationSave {
                            postprocessed,
                            candidate,
                            runtime,
                            materialized_positions,
                        })
                    }
                    Err(error) => MissingGenerationSaveResult::Failed {
                        postprocessed,
                        error,
                    },
                };
                let _ = sender.send(outcome);
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-save-candidate".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(|(postprocessed, error)| MissingGenerationSaveStartError {
            postprocessed,
            error: anyhow::Error::new(error).context("cannot start save candidate preparation"),
        })?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationSaveResult>> {
        if self.finished {
            return Ok(None);
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("save candidate preparation stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) {
            return Ok(Some(MissingGenerationSaveResult::Cancelled {
                postprocessed: discard_save_candidate(result),
            }));
        }
        let postprocessed = match &result {
            MissingGenerationSaveResult::Completed(prepared) => &prepared.postprocessed,
            MissingGenerationSaveResult::NeedsTickReplay { prepared } => &prepared.postprocessed,
            MissingGenerationSaveResult::Stale { postprocessed }
            | MissingGenerationSaveResult::Cancelled { postprocessed }
            | MissingGenerationSaveResult::Failed { postprocessed, .. } => postprocessed,
        };
        let current = match &result {
            MissingGenerationSaveResult::Completed(prepared) => {
                prepared.is_current(streamer, session, inputs)
            }
            _ => postprocessed.is_current(streamer, session, inputs),
        };
        if self.inputs == *inputs && current {
            return Ok(Some(result));
        }
        if !self.observed.is_current(streamer, session)
            || !postprocessed.can_replay_ticks(streamer, session, inputs)
        {
            return Ok(Some(MissingGenerationSaveResult::Stale {
                postprocessed: discard_save_candidate(result),
            }));
        }
        Ok(Some(match result {
            MissingGenerationSaveResult::Completed(prepared) => {
                MissingGenerationSaveResult::NeedsTickReplay { prepared }
            }
            other => other,
        }))
    }
}

fn discard_save_candidate(result: MissingGenerationSaveResult) -> PostprocessedMissingGeneration {
    match result {
        MissingGenerationSaveResult::Completed(prepared) => {
            prepared.into_postprocessed_for_replay()
        }
        MissingGenerationSaveResult::NeedsTickReplay { prepared } => {
            prepared.into_postprocessed_for_replay()
        }
        MissingGenerationSaveResult::Stale { postprocessed }
        | MissingGenerationSaveResult::Cancelled { postprocessed }
        | MissingGenerationSaveResult::Failed { postprocessed, .. } => postprocessed,
    }
}

impl Drop for MissingGenerationSaveWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

type PreparedSaveTickReplay = (
    native_session::loaded::ReplayedGeneratedTicks,
    crate::fresh_generation::existing::CapturedMixedTickRebase,
    crate::fresh_generation::existing::CapturedMixedSaveTimingRebase,
    Result<native_session::loaded::PreparedGeneratedTickTransfer>,
);

/// A timing replay and replacement storage fields for an existing save
/// candidate. None of these detached results authorizes publication.
pub(crate) struct ReplayedMissingGenerationSave {
    prepared: PreparedMissingGenerationSave,
    inputs: MissingGenerationPostprocessingInputs,
    replay: PreparedSaveTickReplay,
}

pub(crate) struct MissingGenerationSaveTickRebaseError {
    pub prepared: PreparedMissingGenerationSave,
    pub error: anyhow::Error,
}

impl ReplayedMissingGenerationSave {
    pub fn is_current(
        &self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> bool {
        let (replayed, _, _, transfer) = &self.replay;
        self.inputs == *inputs
            && self
                .prepared
                .candidate
                .matches_pass(&self.prepared.postprocessed.completed)
            && self
                .prepared
                .postprocessed
                .can_replay_ticks(streamer, session, inputs)
            && replayed.is_current(session)
            && transfer
                .as_ref()
                .map_or(true, |transfer| transfer.is_current(replayed, session))
    }

    /// Rebase the pass and both detached outputs together, or return the
    /// original candidate and pass unchanged for another checked retry.
    pub fn into_rebased(
        self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<
        (
            PreparedMissingGenerationSave,
            native_session::loaded::ReplayedGeneratedTicks,
            Result<native_session::loaded::PreparedGeneratedTickTransfer>,
        ),
        MissingGenerationSaveTickRebaseError,
    > {
        if !self.is_current(streamer, session, inputs) {
            let Self {
                prepared, replay, ..
            } = self;
            crate::generation_staging::discard_async(replay);
            return Err(MissingGenerationSaveTickRebaseError {
                prepared,
                error: anyhow::anyhow!("replayed save timing is stale"),
            });
        }
        let Self {
            mut prepared,
            replay: (replayed, ticks, timing, transfer),
            ..
        } = self;
        let spawned = &mut prepared.postprocessed.spawned;
        let result = prepared.candidate.apply_tick_rebase(
            &mut prepared.postprocessed.completed,
            &mut prepared.runtime.data,
            ticks,
            timing,
            || spawned.rebase_inputs(streamer, session, &inputs.spawn),
        );
        if let Err((ticks, timing, error)) = result {
            crate::generation_staging::discard_async((replayed, ticks, timing, transfer));
            return Err(MissingGenerationSaveTickRebaseError {
                prepared,
                error: error.context("cannot rebase captured save timing"),
            });
        }
        prepared.postprocessed.inputs = inputs.clone();
        Ok((prepared, replayed, transfer))
    }
}

pub(crate) struct MissingGenerationSaveTickReplayStartError {
    pub prepared: PreparedMissingGenerationSave,
    pub error: anyhow::Error,
}

pub(crate) enum MissingGenerationSaveTickReplayResult {
    Completed(ReplayedMissingGenerationSave),
    Retry {
        prepared: PreparedMissingGenerationSave,
    },
    Stale {
        prepared: PreparedMissingGenerationSave,
    },
    Cancelled {
        prepared: PreparedMissingGenerationSave,
    },
    Failed {
        prepared: PreparedMissingGenerationSave,
        error: anyhow::Error,
    },
}

pub(crate) struct MissingGenerationSaveTickReplayWorker {
    observed: MissingGenerationTargets,
    inputs: MissingGenerationPostprocessingInputs,
    cancelled: Arc<AtomicBool>,
    result: Receiver<(
        PreparedMissingGenerationSave,
        Result<PreparedSaveTickReplay>,
    )>,
    finished: bool,
}

impl MissingGenerationSaveTickReplayWorker {
    /// Reuse a candidate when its timing changed. Replay and NBT preparation
    /// run off the simulation thread; cancellation and failures retain it.
    pub fn start(
        prepared: PreparedMissingGenerationSave,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: MissingGenerationPostprocessingInputs,
    ) -> std::result::Result<Self, MissingGenerationSaveTickReplayStartError> {
        if !prepared
            .candidate
            .matches_pass(&prepared.postprocessed.completed)
            || !prepared
                .postprocessed
                .can_replay_ticks(streamer, session, &inputs)
        {
            return Err(MissingGenerationSaveTickReplayStartError {
                prepared,
                error: anyhow::anyhow!("save candidate dependencies changed"),
            });
        }
        let capture = match session.capture_saved_tick_queues() {
            Ok(capture)
                if capture.game_time() == inputs.game_time
                    && capture.next_sub_tick() == inputs.next_sub_tick =>
            {
                capture
            }
            Ok(_) => {
                return Err(MissingGenerationSaveTickReplayStartError {
                    prepared,
                    error: anyhow::anyhow!("live tick timing differs from save inputs"),
                });
            }
            Err(error) => {
                return Err(MissingGenerationSaveTickReplayStartError {
                    prepared,
                    error: error.context("cannot capture live tick queues"),
                });
            }
        };
        let observed = prepared
            .postprocessed
            .spawned
            .initialized
            .state
            .observed
            .clone();
        let stamp = observed.stamp.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        crate::generation_staging::spawn_with_payload(
            prepared,
            move |prepared| {
                let work = (|| -> Result<_> {
                    let check = || -> Result<()> {
                        anyhow::ensure!(
                            !worker_cancelled.load(Ordering::Acquire) && stamp.is_current(),
                            "save tick replay was cancelled or became stale"
                        );
                        Ok(())
                    };
                    check()?;
                    let completed = &prepared.postprocessed.completed;
                    let replayed = capture.replay_generated_ticks(completed.region().ticks())?;
                    let ticks = completed
                        .prepare_tick_rebase(capture.game_time(), capture.next_sub_tick())?;
                    check_replayed_generated_ticks(ticks.ticks(), replayed.ticks())?;
                    let generator = &prepared.postprocessed.spawned.initialized.state.generator;
                    let timing = generator.prepare_captured_mixed_save_timing(
                        completed,
                        &prepared.candidate,
                        &prepared.runtime.data,
                        prepared.materialized_positions(),
                        &ticks,
                        check,
                    )?;
                    let transfer =
                        replayed.prepare_transfer_for_targets(prepared.materialized_positions());
                    check()?;
                    Ok((replayed, ticks, timing, transfer))
                })();
                let _ = sender.send((prepared, work));
            },
            |task| {
                thread::Builder::new()
                    .name("missing-generation-save-tick-replay".into())
                    .spawn(task)
                    .map(|_| ())
            },
        )
        .map_err(
            |(prepared, error)| MissingGenerationSaveTickReplayStartError {
                prepared,
                error: anyhow::Error::new(error).context("cannot start save tick replay"),
            },
        )?;
        Ok(Self {
            observed,
            inputs,
            cancelled,
            result,
            finished: false,
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn try_result(
        &mut self,
        streamer: &ChunkStreamer,
        session: &LoadedSession,
        inputs: &MissingGenerationPostprocessingInputs,
    ) -> Result<Option<MissingGenerationSaveTickReplayResult>> {
        if self.finished {
            return Ok(None);
        }
        let (prepared, result) = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.finished = true;
                anyhow::bail!("save tick replay stopped unexpectedly");
            }
        };
        self.finished = true;
        if self.cancelled.load(Ordering::Acquire) {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationSaveTickReplayResult::Cancelled {
                prepared,
            }));
        }
        if !self.observed.is_current(streamer, session)
            || !prepared
                .candidate
                .matches_pass(&prepared.postprocessed.completed)
            || !prepared
                .postprocessed
                .can_replay_ticks(streamer, session, inputs)
        {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationSaveTickReplayResult::Stale {
                prepared,
            }));
        }
        if self.inputs != *inputs {
            crate::generation_staging::discard_async(result);
            return Ok(Some(MissingGenerationSaveTickReplayResult::Retry {
                prepared,
            }));
        }
        Ok(Some(match result {
            Ok(replay) if replay.0.is_current(session) => {
                MissingGenerationSaveTickReplayResult::Completed(ReplayedMissingGenerationSave {
                    prepared,
                    inputs: inputs.clone(),
                    replay,
                })
            }
            Ok(replay) => {
                crate::generation_staging::discard_async(replay);
                MissingGenerationSaveTickReplayResult::Retry { prepared }
            }
            Err(error) => MissingGenerationSaveTickReplayResult::Failed { prepared, error },
        }))
    }
}

impl Drop for MissingGenerationSaveTickReplayWorker {
    fn drop(&mut self) {
        self.cancel();
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

#[cfg(all(test, target_os = "windows"))]
pub(crate) fn exercise_failed_save_tick_rebase(
    replay: ReplayedMissingGenerationSave,
) -> Result<ReplayedMissingGenerationSave> {
    let ReplayedMissingGenerationSave {
        mut prepared,
        inputs,
        replay: (replayed, ticks, timing, transfer),
    } = replay;
    let before: Vec<_> = prepared
        .candidate
        .decode_outputs(|| Ok(()))?
        .iter()
        .map(|output| native_persistence::nbt::write(&output.terrain.document))
        .collect::<Result<_>>()?;
    let terrain: Vec<_> = prepared
        .runtime
        .data
        .chunks
        .values()
        .map(|chunk| Arc::clone(&chunk.terrain))
        .collect();
    let other = prepared
        .postprocessed
        .completed
        .prepare_tick_rebase(inputs.game_time, inputs.next_sub_tick)?;
    let (_, timing, error) = match prepared.candidate.apply_tick_rebase(
        &mut prepared.postprocessed.completed,
        &mut prepared.runtime.data,
        other,
        timing,
        || Ok(()),
    ) {
        Ok(()) => anyhow::bail!("another tick replay was accepted for the save"),
        Err(error) => error,
    };
    anyhow::ensure!(
        error.to_string().contains("timing changed"),
        "wrong replay error: {error}"
    );
    let (ticks, timing, error) = match prepared.candidate.apply_tick_rebase(
        &mut prepared.postprocessed.completed,
        &mut prepared.runtime.data,
        ticks,
        timing,
        || anyhow::bail!("injected spawn update failure"),
    ) {
        Ok(()) => anyhow::bail!("failed spawn update changed the candidate"),
        Err(error) => error,
    };
    anyhow::ensure!(
        error.to_string().contains("injected spawn update failure"),
        "wrong spawn error: {error}"
    );
    anyhow::ensure!(
        prepared
            .candidate
            .matches_pass(&prepared.postprocessed.completed),
        "failed rebase changed the pass"
    );
    let after: Vec<_> = prepared
        .candidate
        .decode_outputs(|| Ok(()))?
        .iter()
        .map(|output| native_persistence::nbt::write(&output.terrain.document))
        .collect::<Result<_>>()?;
    anyhow::ensure!(before == after, "failed rebase changed encoded terrain");
    anyhow::ensure!(
        terrain
            .iter()
            .zip(prepared.runtime.data.chunks.values())
            .all(|(before, chunk)| Arc::ptr_eq(before, &chunk.terrain)),
        "failed rebase changed runtime terrain"
    );
    Ok(ReplayedMissingGenerationSave {
        prepared,
        inputs,
        replay: (replayed, ticks, timing, transfer),
    })
}

/// Build a controlled scheduling observation around real captured generation
/// data so the worker's ownership and result path can be exercised in tests.
#[cfg(test)]
pub(crate) fn light_worker_test_fixture(
    generator: crate::fresh_generation::existing::PreparedExistingGenerator,
    batch: crate::fresh_generation::existing::CapturedTerrainBatch,
    restored: crate::fresh_generation::existing::RestoredSavedTerrain,
    light: crate::fresh_generation::existing::CapturedStagedLight,
    session: &LoadedSession,
    guard: native_persistence::save::WorldSessionGuard,
    target: ChunkPos,
) -> Result<(ChunkStreamer, InitializedMissingGenerationLight)> {
    let live = generator.capture_live_inputs(session, &restored)?;
    let stamp = guard.read_stamp()?;
    let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None))?;
    streamer.center = session.player_chunk();
    streamer.respawn = session.requested_respawn_window();
    streamer.shape_required = session.required_shape_update_chunks();
    streamer.light_required = session.missing_sky_chunks().clone();
    streamer.simulation_required = Arc::clone(session.simulation_dependencies());
    streamer.targets = vec![target];
    streamer.missing.insert(target);
    streamer.observed_epoch = Some(stamp.epoch());
    streamer._world_guard = Some(guard);
    let observed = streamer
        .missing_generation_targets(session, 1)
        .context("test generation observation unavailable")?;
    anyhow::ensure!(
        observed.targets() == [target],
        "test generation target unavailable"
    );
    let state = AssembledMissingGeneration {
        batch,
        generator,
        restored,
        evaluator: native_resources::density::DensityEvaluator::default(),
        observed,
        live: AssembledGenerationLive::Saved(live),
        expanded_live: Vec::new(),
    };
    Ok((streamer, InitializedMissingGenerationLight { state, light }))
}

impl MissingGenerationTargets {
    pub fn targets(&self) -> &[ChunkPos] {
        &self.targets
    }

    pub fn is_current(&self, streamer: &ChunkStreamer, session: &LoadedSession) -> bool {
        if !Arc::ptr_eq(&self.owner, &streamer.generation_owner)
            || !streamer.generation_observation_matches(session, &self.stamp)
        {
            return false;
        }
        let matches = match self.selection {
            MissingGenerationSelection::Prioritized => {
                streamer.prioritized_missing_targets(session, self.targets.len()) == self.targets
            }
            MissingGenerationSelection::Holder(position) => {
                self.targets.as_slice() == [position]
                    && streamer.holder_required.contains(&position)
                    && streamer.generation_target_is_missing(
                        session,
                        &session.pending_stream_positions(),
                        position,
                    )
            }
        };
        matches && self.stamp.is_current()
    }
}

fn select_generation_targets(
    shape_required: &BTreeSet<ChunkPos>,
    light_required: &BTreeSet<ChunkPos>,
    targets: &[ChunkPos],
    simulation_required: &BTreeSet<ChunkPos>,
    limit: usize,
    mut eligible: impl FnMut(ChunkPos) -> bool,
) -> Vec<ChunkPos> {
    let mut seen = BTreeSet::new();
    shape_required
        .iter()
        .chain(light_required.iter())
        .chain(targets.iter())
        .chain(simulation_required.iter())
        .copied()
        .filter(|pos| eligible(*pos) && seen.insert(*pos))
        .take(limit)
        .collect()
}

impl ChunkStreamer {
    /// Ensure a holder reader uses this streamer's locked world and dimension.
    pub(crate) fn validate_holder_world(
        &self,
        stamp: &WorldReadStamp,
        dimension: &native_persistence::world::DimensionId,
    ) -> Result<()> {
        let guard = self
            ._world_guard
            .as_ref()
            .context("chunk streamer has no bound world lock")?;
        anyhow::ensure!(
            stamp.belongs_to_session(guard) && stamp.is_current(),
            "chunk streamer belongs to another or changed world"
        );
        anyhow::ensure!(
            self.dimension.as_ref() == Some(dimension),
            "chunk streamer dimension differs"
        );
        Ok(())
    }

    fn generation_observation_matches(
        &self,
        session: &LoadedSession,
        stamp: &WorldReadStamp,
    ) -> bool {
        let Some(guard) = &self._world_guard else {
            return false;
        };
        let Some(center) = self.center else {
            return false;
        };
        if !stamp.belongs_to_session(guard)
            || !stamp.is_current()
            || self.observed_epoch != Some(stamp.epoch())
            || Some(center) != session.player_chunk()
            || self.respawn != session.requested_respawn_window()
            || self.shape_required != session.required_shape_update_chunks()
            || &self.light_required != session.missing_sky_chunks()
            || (!Arc::ptr_eq(&self.simulation_required, session.simulation_dependencies())
                && self.simulation_required.as_ref() != session.simulation_dependencies().as_ref())
            || (!Arc::ptr_eq(&self.holder_required, session.holder_dependencies())
                && self.holder_required.as_ref() != session.holder_dependencies().as_ref())
        {
            return false;
        }
        stamp.is_current()
    }

    fn generation_observation_stamp(&self, session: &LoadedSession) -> Option<WorldReadStamp> {
        let stamp = self._world_guard.as_ref()?.read_stamp().ok()?;
        self.generation_observation_matches(session, &stamp)
            .then_some(stamp)
    }

    fn generation_target_is_missing(
        &self,
        session: &LoadedSession,
        pending_stream: &BTreeSet<ChunkPos>,
        pos: ChunkPos,
    ) -> bool {
        self.missing.contains(&pos)
            && !self.pending.contains(&pos)
            && !self.awaiting_attachment.contains(&pos)
            && !self.awaiting_competing_attachment.contains(&pos)
            && !pending_stream.contains(&pos)
            && !session.has_resident_or_parked_chunk(pos)
    }

    /// Prioritize absent chunks needed by deferred shape or sky-light updates,
    /// then the active streaming order and simulation dependencies. Return no
    /// snapshot if the world or session moved since the last service call.
    pub(crate) fn missing_generation_targets(
        &self,
        session: &LoadedSession,
        limit: usize,
    ) -> Option<MissingGenerationTargets> {
        let stamp = self.generation_observation_stamp(session)?;
        let targets = self.prioritized_missing_targets(session, limit);
        if !stamp.is_current() {
            return None;
        }
        Some(MissingGenerationTargets {
            targets,
            stamp,
            owner: Arc::clone(&self.generation_owner),
            selection: MissingGenerationSelection::Prioritized,
        })
    }

    fn prioritized_missing_targets(&self, session: &LoadedSession, limit: usize) -> Vec<ChunkPos> {
        let pending_stream = session.pending_stream_positions();
        let required: BTreeSet<_> = self
            .simulation_required
            .union(&self.holder_required)
            .copied()
            .collect();
        select_generation_targets(
            &self.shape_required,
            &self.light_required,
            &self.targets,
            &required,
            limit,
            |pos| self.generation_target_is_missing(session, &pending_stream, pos),
        )
    }

    /// Observe one missing holder dependency without tying its lifetime to
    /// unrelated changes in the general streaming priority order.
    pub(crate) fn first_missing_holder_generation_target(
        &self,
        session: &LoadedSession,
        candidates: impl IntoIterator<Item = ChunkPos>,
    ) -> Option<MissingGenerationTargets> {
        let stamp = self.generation_observation_stamp(session)?;
        let pending_stream = session.pending_stream_positions();
        let position = candidates.into_iter().find(|&position| {
            self.holder_required.contains(&position)
                && self.generation_target_is_missing(session, &pending_stream, position)
        })?;
        if !stamp.is_current() {
            return None;
        }
        Some(MissingGenerationTargets {
            targets: vec![position],
            stamp,
            owner: Arc::clone(&self.generation_owner),
            selection: MissingGenerationSelection::Holder(position),
        })
    }

    pub fn radius(&self) -> u32 {
        self.radius
    }

    #[cfg(test)]
    pub(crate) fn is_incomplete(&self, position: ChunkPos) -> bool {
        self.incomplete.contains(&position)
    }

    pub fn set_radius(&mut self, radius: u32) {
        let radius = radius.max(1);
        if self.radius != radius {
            self.radius = radius;
            // Force the next service call to rebuild the worker window and
            // update the session even when the player has not moved.
            self.center = None;
        }
    }

    pub fn start(
        mut reader: WorldReader,
        defaults: Defaults,
        radius: u32,
        missing: BTreeSet<ChunkPos>,
        heightmap_context: Option<(HeightBounds, Arc<HeightmapTags>)>,
    ) -> Result<Self> {
        let guard = reader.session_guard();
        let dimension = reader.dimension().clone();
        let epoch = guard
            .as_ref()
            .map(|guard| guard.read_stamp().map(|stamp| stamp.epoch()))
            .transpose()?;
        // The caller's missing set predates this stamp and may have raced a writer.
        let missing = if guard.is_some() {
            BTreeSet::new()
        } else {
            missing
        };
        let mut entity_reader = reader.fork_for_region_reads()?;
        let mut streamer = Self::with_split_entity_source(
            radius,
            missing,
            move |pos, entities_only| {
                anyhow::ensure!(!entities_only, "entity retry sent to terrain reader");
                let Some(bundle) = reader.read_chunk_with_poi(pos.x, pos.z)? else {
                    return Ok(None);
                };
                if !bundle.terrain.is_full() {
                    return Err(IncompleteSavedTerrain.into());
                }
                let saved = SavedChunkPos { x: pos.x, z: pos.z };
                let chunk = Arc::new(bundle.terrain);
                let area = ChunkArea {
                    center: saved,
                    radius: 0,
                    chunks: BTreeMap::from([(saved, Arc::clone(&chunk))]),
                    missing: Vec::new(),
                };
                let world = area.materialize_with_defaults(reader.dimension(), &defaults)?;
                let poi = poi_data_from_read(bundle.poi, pos);
                let heightmaps = heightmap_context.as_ref().and_then(|(bounds, tags)| {
                    match native_session::spawn_heightmaps::prepare(&chunk, &world, *bounds, tags) {
                        Ok(maps) => Some(maps),
                        Err(error) => {
                            eprintln!(
                                "Could not prepare spawn heightmaps for chunk {}, {}: {error:#}",
                                pos.x, pos.z
                            );
                            None
                        }
                    }
                });
                Ok(Some(ChunkPayload {
                    world: Some(world),
                    entities: SavedEntityData::Unavailable,
                    poi,
                    heightmaps,
                }))
            },
            move |pos, retry| {
                if retry {
                    let sidecars = entity_reader.read_chunk_sidecars(pos.x, pos.z)?;
                    return Ok((
                        entity_data_from_read(sidecars.entities, pos),
                        Some(poi_data_from_read(sidecars.poi, pos)),
                    ));
                }
                let entities = match entity_reader.read_entity_chunk(pos.x, pos.z) {
                    Err(error) if error.is::<native_persistence::save::WorldIoBusy>() => {
                        return Err(error);
                    }
                    result => entity_data_from_read(result, pos),
                };
                Ok((entities, None))
            },
        )?;
        streamer._world_guard = guard;
        streamer.observed_epoch = epoch;
        streamer.dimension = Some(dimension);
        Ok(streamer)
    }

    #[cfg(test)]
    fn with_source(
        radius: u32,
        missing: BTreeSet<ChunkPos>,
        mut read: impl FnMut(ChunkPos) -> Result<Option<World>> + Send + 'static,
    ) -> Result<Self> {
        Self::with_entity_source(radius, missing, move |pos, _| {
            Ok(read(pos)?.map(|world| ChunkPayload {
                world: Some(world),
                entities: SavedEntityData::Unavailable,
                poi: SavedPoiData::Unavailable,
                heightmaps: None,
            }))
        })
    }

    fn with_entity_source(
        radius: u32,
        missing: BTreeSet<ChunkPos>,
        mut read: impl FnMut(ChunkPos, bool) -> Result<Option<ChunkPayload>> + Send + 'static,
    ) -> Result<Self> {
        let (requests, request_rx) = mpsc::sync_channel::<Request>(8);
        let (response_tx, responses) = mpsc::channel();
        let window = Arc::new(Mutex::new(None::<ActiveWindows>));
        let worker_window = Arc::clone(&window);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("minecraft-chunk-reader".into())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    let pos = request.pos;
                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let current = *worker_window
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let stale = !request.priority_required
                        && current.is_some_and(|windows| !windows.contains(pos));
                    let result = if stale {
                        Ok(None)
                    } else {
                        read(pos, request.entities_only).map_err(classify_read_error)
                    };
                    if response_tx
                        .send(Response {
                            pos,
                            result,
                            stale,
                            entities_only: request.entities_only,
                            priority_required: request.priority_required,
                            stamp: request.stamp,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .context("cannot start the chunk reader thread")?;
        Ok(Self {
            requests: Some(requests),
            responses,
            entity_reader: None,
            window,
            stop,
            center: None,
            respawn: None,
            radius: radius.max(1),
            targets: Vec::new(),
            settled_prefix: 0,
            #[cfg(test)]
            skipped_target_checks: 0,
            pending: BTreeSet::new(),
            awaiting_attachment: BTreeSet::new(),
            awaiting_competing_attachment: BTreeSet::new(),
            missing,
            incomplete: BTreeSet::new(),
            failed: BTreeMap::new(),
            entity_retry: BTreeMap::new(),
            shape_required: BTreeSet::new(),
            light_required: BTreeSet::new(),
            simulation_required: Arc::new(BTreeSet::new()),
            holder_required: Arc::new(BTreeSet::new()),
            simulation_targets: Vec::new(),
            simulation_settled_prefix: 0,
            _world_guard: None,
            observed_epoch: None,
            generation_owner: Arc::new(()),
            dimension: None,
        })
    }

    /// Read entity sidecars on a separate worker, joining each initial result
    /// with its terrain and POI under the original world stamp. This preserves
    /// the existing atomic session attachment until holder-driven entity
    /// loading can accept the two results independently.
    fn with_split_entity_source(
        radius: u32,
        missing: BTreeSet<ChunkPos>,
        terrain: impl FnMut(ChunkPos, bool) -> Result<Option<ChunkPayload>> + Send + 'static,
        mut sidecars: impl FnMut(ChunkPos, bool) -> Result<(SavedEntityData, Option<SavedPoiData>)>
        + Send
        + 'static,
    ) -> Result<Self> {
        let mut streamer = Self::with_entity_source(radius, missing, terrain)?;
        let (requests, request_rx) = mpsc::sync_channel::<EntityReadRequest>(8);
        let (response_tx, responses) = mpsc::channel();
        let window = Arc::clone(&streamer.window);
        let stop = Arc::clone(&streamer.stop);
        thread::Builder::new()
            .name("minecraft-entity-reader".into())
            .spawn(move || {
                while let Ok(EntityReadRequest { request, terrain }) = request_rx.recv() {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let pos = request.pos;
                    let current = *window
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let stale = !request.priority_required
                        && current.is_some_and(|windows| !windows.contains(pos));
                    let result = if stale {
                        Ok(None)
                    } else {
                        let retry = terrain.is_none();
                        debug_assert_eq!(retry, request.entities_only);
                        sidecars(pos, retry)
                            .map(|(entities, poi)| {
                                let mut payload = terrain.unwrap_or_else(|| ChunkPayload {
                                    world: None,
                                    entities: SavedEntityData::Unavailable,
                                    poi: poi.unwrap_or(SavedPoiData::Unavailable),
                                    heightmaps: None,
                                });
                                payload.entities = entities;
                                Some(payload)
                            })
                            .map_err(classify_read_error)
                    };
                    if response_tx
                        .send(Response {
                            pos,
                            result,
                            stale,
                            entities_only: request.entities_only,
                            priority_required: request.priority_required,
                            stamp: request.stamp,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .context("cannot start the entity reader thread")?;
        streamer.entity_reader = Some(EntityReader {
            requests,
            responses,
            deferred: None,
        });
        Ok(streamer)
    }

    fn try_send_request(&self, request: Request) -> Result<(), TrySendError<Request>> {
        if request.entities_only
            && let Some(reader) = &self.entity_reader
        {
            return reader
                .requests
                .try_send(EntityReadRequest {
                    request,
                    terrain: None,
                })
                .map_err(|error| match error {
                    TrySendError::Full(request) => TrySendError::Full(request.request),
                    TrySendError::Disconnected(request) => {
                        TrySendError::Disconnected(request.request)
                    }
                });
        }
        match &self.requests {
            Some(sender) => sender.try_send(request),
            None => Err(TrySendError::Disconnected(request)),
        }
    }

    /// Retry a joined terrain result without accumulating an unbounded queue
    /// while entity I/O is slow. Obsolete joins never reach the session.
    fn flush_deferred_entity(&mut self, windows: ActiveWindows) -> Result<bool> {
        let Some(job) = self
            .entity_reader
            .as_mut()
            .and_then(|reader| reader.deferred.take())
        else {
            return Ok(false);
        };
        let pos = job.request.pos;
        let needed = windows.contains(pos)
            || self.shape_required.contains(&pos)
            || self.light_required.contains(&pos)
            || self.simulation_required.contains(&pos)
            || self.holder_required.contains(&pos);
        if !needed
            || job
                .request
                .stamp
                .as_ref()
                .is_some_and(|stamp| !stamp.is_current())
        {
            self.pending.remove(&pos);
            self.settled_prefix = 0;
            self.simulation_settled_prefix = 0;
            return Ok(true);
        }
        let reader = self
            .entity_reader
            .as_mut()
            .expect("deferred entity reader exists");
        match reader.requests.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(job)) => reader.deferred = Some(job),
            Err(TrySendError::Disconnected(_)) => {
                anyhow::bail!("entity reader stopped unexpectedly")
            }
        }
        Ok(false)
    }

    pub fn service(&mut self, session: &mut LoadedSession) -> Result<()> {
        session.set_simulation_view_distance(self.radius);
        let active_stamp = match &self._world_guard {
            Some(guard) => match guard.read_stamp() {
                Ok(stamp) => Some(stamp),
                Err(_) => return Ok(()),
            },
            None => None,
        };
        let epoch = active_stamp.as_ref().map(WorldReadStamp::epoch);
        if self.observed_epoch != epoch {
            self.missing.clear();
            self.incomplete.clear();
            self.failed.clear();
            self.entity_retry.clear();
            self.settled_prefix = 0;
            self.center = None;
            self.observed_epoch = epoch;
        }
        let stale = session.take_stale_streamed_chunks();
        let stale_received = !stale.is_empty();
        for pos in stale {
            self.missing.remove(&pos);
            self.incomplete.remove(&pos);
            self.failed.remove(&pos);
            self.awaiting_attachment.remove(&pos);
            self.awaiting_competing_attachment.remove(&pos);
            if session.has_resident_or_parked_chunk(pos) {
                self.entity_retry.insert(pos, (Instant::now(), 0));
            }
        }
        let center = session
            .player_chunk()
            .context("player is outside the supported block coordinate range")?;
        let moved = self.center != Some(center);
        let respawn = session.requested_respawn_window();
        let windows_changed = moved || self.respawn != respawn;
        let windows = ActiveWindows {
            primary: (center, self.radius),
            respawn,
        };
        let shape_required = session.required_shape_update_chunks();
        let light_required = session.missing_sky_chunks();
        let simulation_changed =
            !Arc::ptr_eq(&self.simulation_required, session.simulation_dependencies())
                || !Arc::ptr_eq(&self.holder_required, session.holder_dependencies());
        if simulation_changed {
            self.simulation_required = Arc::clone(session.simulation_dependencies());
            self.holder_required = Arc::clone(session.holder_dependencies());
        }
        if windows_changed || simulation_changed {
            self.simulation_settled_prefix = 0;
            self.simulation_targets = self
                .simulation_required
                .union(&self.holder_required)
                .copied()
                .filter(|pos| !windows.contains(*pos))
                .collect();
            self.simulation_targets.sort_by_key(|pos| {
                let dx = (i64::from(pos.x) - i64::from(center.x)).abs();
                let dz = (i64::from(pos.z) - i64::from(center.z)).abs();
                (dx.max(dz), dx * dx + dz * dz, pos.z, pos.x)
            });
        }
        if self.shape_required != shape_required
            || &self.light_required != light_required
            || simulation_changed
        {
            self.shape_required = shape_required;
            self.light_required = light_required.clone();
            self.awaiting_competing_attachment.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.missing.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.incomplete.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.failed.retain(|pos, _| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.entity_retry.retain(|pos, _| {
                windows.contains(*pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
        }
        if windows_changed {
            self.settled_prefix = 0;
            self.center = Some(center);
            self.respawn = respawn;
            *self
                .window
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(windows);
            let mut seen = BTreeSet::new();
            self.targets = respawn
                .into_iter()
                .flat_map(|(center, radius)| targets(center, radius))
                .chain(targets(center, self.radius))
                .filter(|pos| seen.insert(*pos))
                .collect();
            // Missing entries are only useful in an active window. Keeping
            // every absent chunk ever visited grows without bound and can
            // suppress a fresh disk read when a distant area is revisited.
            self.missing.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.incomplete.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.awaiting_competing_attachment.retain(|pos| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.entity_retry.retain(|pos, _| {
                windows.contains(*pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            self.failed.retain(|pos, _| {
                windows.contains(*pos)
                    || self.shape_required.contains(pos)
                    || self.light_required.contains(pos)
                    || self.simulation_required.contains(pos)
                    || self.holder_required.contains(pos)
            });
            for &pos in &self.targets {
                if matches!(
                    session.saved_entity_chunk(pos),
                    Some(SavedEntityData::Unavailable)
                ) || (session.can_retry_poi_chunk(pos)
                    && matches!(
                        session.saved_poi_chunk(pos),
                        Some(SavedPoiData::Unavailable)
                    ))
                {
                    self.entity_retry
                        .entry(pos)
                        .or_insert((Instant::now() + Duration::from_secs(5), 0));
                }
            }
            if moved {
                session.queue_chunk_window(center, self.radius);
            }
            session.queue_respawn_window(respawn);
            let snapshot = session.snapshot();
            let world = snapshot
                .world
                .loaded()
                .context("streamed session has no loaded world")?;
            for pos in self.targets.iter().filter(|pos| {
                within(**pos, windows.primary)
                    && (self.missing.contains(pos) || self.incomplete.contains(pos))
            }) {
                if !world.missing_chunks.contains(pos) {
                    session.queue_streamed_chunk(
                        *pos,
                        None,
                        None,
                        None,
                        None,
                        active_stamp.clone(),
                    );
                }
            }
        }
        let mut received = false;
        loop {
            received |= self.flush_deferred_entity(windows)?;
            let entity_response = self
                .entity_reader
                .as_ref()
                .map(|reader| reader.responses.try_recv());
            let (response, from_entity_reader) = match entity_response {
                Some(Ok(response)) => (response, true),
                Some(Err(TryRecvError::Disconnected)) => {
                    anyhow::bail!("entity reader stopped unexpectedly")
                }
                _ => {
                    if self
                        .entity_reader
                        .as_ref()
                        .is_some_and(|reader| reader.deferred.is_some())
                    {
                        break;
                    }
                    match self.responses.try_recv() {
                        Ok(response) => (response, false),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            anyhow::bail!("chunk reader stopped unexpectedly")
                        }
                    }
                }
            };
            received = true;
            // The player may move while an I/O operation is running. Do not
            // let an obsolete result poison a future visit to that chunk.
            if response.stale
                || (!windows.contains(response.pos)
                    && !self.shape_required.contains(&response.pos)
                    && !self.light_required.contains(&response.pos)
                    && !self.simulation_required.contains(&response.pos)
                    && !self.holder_required.contains(&response.pos))
                || response
                    .stamp
                    .as_ref()
                    .is_some_and(|stamp| !stamp.is_current())
            {
                self.pending.remove(&response.pos);
                continue;
            }
            if !from_entity_reader
                && self.entity_reader.is_some()
                && !response.entities_only
                && matches!(&response.result, Ok(Some(payload)) if payload.world.is_some())
            {
                let Response {
                    pos,
                    result,
                    priority_required,
                    stamp,
                    ..
                } = response;
                let Ok(Some(terrain)) = result else {
                    unreachable!("terrain result was checked")
                };
                let job = EntityReadRequest {
                    request: Request {
                        pos,
                        entities_only: false,
                        priority_required,
                        stamp,
                    },
                    terrain: Some(terrain),
                };
                let reader = self.entity_reader.as_mut().expect("entity reader exists");
                match reader.requests.try_send(job) {
                    Ok(()) => {}
                    Err(TrySendError::Full(job)) => reader.deferred = Some(job),
                    Err(TrySendError::Disconnected(_)) => {
                        anyhow::bail!("entity reader stopped unexpectedly")
                    }
                }
                continue;
            }
            self.pending.remove(&response.pos);
            match response.result {
                Ok(Some(ChunkPayload {
                    world,
                    entities,
                    poi,
                    heightmaps,
                })) => {
                    self.incomplete.remove(&response.pos);
                    session.queue_streamed_chunk(
                        response.pos,
                        world,
                        Some(entities),
                        Some(poi),
                        heightmaps,
                        response.stamp,
                    );
                    self.awaiting_attachment.insert(response.pos);
                }
                Ok(None) if response.entities_only => {
                    schedule_retry(&mut self.entity_retry, response.pos);
                }
                Ok(None) => {
                    self.failed.remove(&response.pos);
                    self.incomplete.remove(&response.pos);
                    if session.has_chunk_or_pending(response.pos) {
                        self.missing.remove(&response.pos);
                        if !session.has_resident_or_parked_chunk(response.pos) {
                            self.awaiting_competing_attachment.insert(response.pos);
                        }
                        continue;
                    }
                    self.missing.insert(response.pos);
                    if within(response.pos, (center, self.radius)) {
                        session.queue_streamed_chunk(
                            response.pos,
                            None,
                            None,
                            None,
                            None,
                            response.stamp,
                        );
                    }
                }
                Err(ReadFailure::Busy) => {
                    // An in-flight read raced a source capture. The
                    // next service pass can retry without I/O backoff.
                }
                Err(ReadFailure::Incomplete) => {
                    self.failed.remove(&response.pos);
                    self.missing.remove(&response.pos);
                    if session.has_chunk_or_pending(response.pos) {
                        self.incomplete.remove(&response.pos);
                        if !session.has_resident_or_parked_chunk(response.pos) {
                            self.awaiting_competing_attachment.insert(response.pos);
                        }
                        continue;
                    }
                    self.incomplete.insert(response.pos);
                    if within(response.pos, (center, self.radius)) {
                        session.queue_streamed_chunk(
                            response.pos,
                            None,
                            None,
                            None,
                            None,
                            response.stamp,
                        );
                    }
                }
                Err(ReadFailure::Failed(error)) => {
                    if response.entities_only {
                        schedule_retry(&mut self.entity_retry, response.pos);
                    } else if !session.has_resident_or_parked_chunk(response.pos) {
                        // A queued competing chunk can still fail validation.
                        // Keep the retry until it is actually resident.
                        schedule_retry(&mut self.failed, response.pos);
                    } else {
                        self.failed.remove(&response.pos);
                    }
                    eprintln!(
                        "Could not load chunk {}, {}: {error}",
                        response.pos.x, response.pos.z
                    );
                }
            }
        }
        // The competing source may still be rejected at the tick boundary.
        // It need not come from this disk read, so do not infer its sidecars
        // from the absent terrain response.
        let competing_settled: Vec<_> = if self.awaiting_competing_attachment.is_empty() {
            Vec::new()
        } else {
            let pending = session.pending_stream_data_positions();
            self.awaiting_competing_attachment
                .difference(&pending)
                .copied()
                .collect()
        };
        let competing_settled_any = !competing_settled.is_empty();
        for pos in competing_settled {
            self.awaiting_competing_attachment.remove(&pos);
        }
        // Reads are only applied by the session at a tick boundary. A valid
        // region record can still fail position or data validation there, so
        // do not treat a successful read as a successful attachment.
        let attached: Vec<_> = if self.awaiting_attachment.is_empty() {
            Vec::new()
        } else {
            let pending = session.pending_stream_data_positions();
            self.awaiting_attachment
                .difference(&pending)
                .copied()
                .collect()
        };
        for pos in attached {
            self.awaiting_attachment.remove(&pos);
            if !windows.contains(pos)
                && !self.shape_required.contains(&pos)
                && !self.light_required.contains(&pos)
                && !self.simulation_required.contains(&pos)
                && !self.holder_required.contains(&pos)
            {
                continue;
            }
            if !session.has_resident_or_parked_chunk(pos) {
                schedule_retry(&mut self.failed, pos);
                continue;
            }
            self.failed.remove(&pos);
            if matches!(
                session.saved_entity_chunk(pos),
                None | Some(SavedEntityData::Unavailable)
            ) || (session.can_retry_poi_chunk(pos)
                && matches!(
                    session.saved_poi_chunk(pos),
                    None | Some(SavedPoiData::Unavailable)
                ))
            {
                schedule_retry(&mut self.entity_retry, pos);
            } else {
                self.entity_retry.remove(&pos);
            }
        }
        // Another path may have attached the chunk while its failed read was
        // waiting. A stale terrain error must not block entity-only retries.
        self.failed
            .retain(|pos, _| !session.has_resident_or_parked_chunk(*pos));
        self.incomplete
            .retain(|pos| !session.has_resident_or_parked_chunk(*pos));
        if self
            .entity_reader
            .as_ref()
            .is_some_and(|reader| reader.deferred.is_some())
        {
            for error in session.take_stream_errors() {
                eprintln!("Could not attach streamed {error}");
            }
            return Ok(());
        }
        let now = Instant::now();
        let entity_retry_due = self.entity_retry.iter().any(|(pos, (at, _))| {
            *at <= now
                && !self.pending.contains(pos)
                && !self.awaiting_attachment.contains(pos)
                && !self.awaiting_competing_attachment.contains(pos)
                && !self.failed.contains_key(pos)
                && !self.missing.contains(pos)
                && !self.incomplete.contains(pos)
        });
        let terrain_retry_due = self.failed.iter().any(|(pos, (at, _))| {
            *at <= now
                && !self.pending.contains(pos)
                && !self.awaiting_attachment.contains(pos)
                && !self.awaiting_competing_attachment.contains(pos)
                && !self.missing.contains(pos)
                && !self.incomplete.contains(pos)
                && !session.has_chunk_or_pending(*pos)
        });
        let retry_due = entity_retry_due || terrain_retry_due;
        // Shape and sky-light updates can need saved chunks outside the render window.
        // Recheck every service call, including after a full request queue.
        for &pos in self.shape_required.iter().chain(self.light_required.iter()) {
            if self.missing.contains(&pos)
                || self.incomplete.contains(&pos)
                || self.pending.contains(&pos)
                || self.awaiting_attachment.contains(&pos)
                || self.awaiting_competing_attachment.contains(&pos)
                || session.has_chunk_or_pending(pos)
                || self.failed.get(&pos).is_some_and(|(at, _)| *at > now)
            {
                continue;
            }
            match self.try_send_request(Request {
                pos,
                entities_only: false,
                priority_required: true,
                stamp: active_stamp.clone(),
            }) {
                Ok(()) => {
                    self.pending.insert(pos);
                }
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => {
                    anyhow::bail!("chunk reader stopped unexpectedly")
                }
            }
        }
        if windows_changed || received || retry_due || stale_received || competing_settled_any {
            if stale_received || competing_settled_any {
                self.settled_prefix = 0;
            }
            while let Some(&pos) = self.targets.get(self.settled_prefix) {
                if !self.missing.contains(&pos)
                    && !self.incomplete.contains(&pos)
                    && !self.failed.contains_key(&pos)
                    && !session.has_resident_or_parked_chunk(pos)
                {
                    break;
                }
                self.settled_prefix += 1;
            }
            // Entity retries can become due for already settled chunks.
            // Rescan in the original target order only when a retry is due.
            let start = if retry_due { 0 } else { self.settled_prefix };
            #[cfg(test)]
            {
                self.skipped_target_checks += start as u64;
            }
            for &pos in &self.targets[start..] {
                let retry = self
                    .entity_retry
                    .get(&pos)
                    .is_some_and(|(at, _)| *at <= now);
                let terrain_retry = self.failed.get(&pos).is_some_and(|(at, _)| *at <= now);
                if self.missing.contains(&pos)
                    || self.incomplete.contains(&pos)
                    || (self.failed.contains_key(&pos) && !terrain_retry)
                    || self.pending.contains(&pos)
                    || self.awaiting_attachment.contains(&pos)
                    || self.awaiting_competing_attachment.contains(&pos)
                    || (session.has_chunk_or_pending(pos) && !retry)
                {
                    continue;
                }
                match self.try_send_request(Request {
                    pos,
                    entities_only: retry && session.has_chunk_or_pending(pos),
                    priority_required: false,
                    stamp: active_stamp.clone(),
                }) {
                    Ok(()) => {
                        self.pending.insert(pos);
                    }
                    Err(TrySendError::Full(_)) => break,
                    Err(TrySendError::Disconnected(_)) => {
                        anyhow::bail!("chunk reader stopped unexpectedly")
                    }
                }
            }
        }
        // Prefetch simulation dependencies outside the render/respawn windows
        // after visible targets. They stay parked until actual ticking-future
        // preparation is implemented; loading them alone does not make them tick.
        if stale_received || competing_settled_any {
            self.simulation_settled_prefix = 0;
        }
        while let Some(&pos) = self.simulation_targets.get(self.simulation_settled_prefix) {
            if !self.missing.contains(&pos)
                && !self.incomplete.contains(&pos)
                && !self.failed.contains_key(&pos)
                && !session.has_resident_or_parked_chunk(pos)
            {
                break;
            }
            self.simulation_settled_prefix += 1;
        }
        let simulation_start = if retry_due {
            0
        } else {
            self.simulation_settled_prefix
        };
        for &pos in &self.simulation_targets[simulation_start..] {
            let retry = self
                .entity_retry
                .get(&pos)
                .is_some_and(|(at, _)| *at <= now);
            let terrain_retry = self.failed.get(&pos).is_some_and(|(at, _)| *at <= now);
            if self.missing.contains(&pos)
                || self.incomplete.contains(&pos)
                || (self.failed.contains_key(&pos) && !terrain_retry)
                || self.pending.contains(&pos)
                || self.awaiting_attachment.contains(&pos)
                || self.awaiting_competing_attachment.contains(&pos)
                || (session.has_chunk_or_pending(pos) && !retry)
            {
                continue;
            }
            match self.try_send_request(Request {
                pos,
                entities_only: retry && session.has_chunk_or_pending(pos),
                priority_required: true,
                stamp: active_stamp.clone(),
            }) {
                Ok(()) => {
                    self.pending.insert(pos);
                }
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => {
                    anyhow::bail!("chunk reader stopped unexpectedly")
                }
            }
        }
        for error in session.take_stream_errors() {
            eprintln!("Could not attach streamed {error}");
        }
        Ok(())
    }
}

fn classify_read_error(error: anyhow::Error) -> ReadFailure {
    if error.is::<native_persistence::save::WorldIoBusy>() {
        ReadFailure::Busy
    } else if error.is::<IncompleteSavedTerrain>() {
        ReadFailure::Incomplete
    } else {
        ReadFailure::Failed(format!("{error:#}"))
    }
}

fn schedule_retry(retries: &mut BTreeMap<ChunkPos, (Instant, u32)>, pos: ChunkPos) {
    let attempts = retries
        .get(&pos)
        .map_or(0, |(_, attempts)| attempts.saturating_add(1));
    let delay = 5_u64.saturating_mul(1_u64 << attempts.min(4));
    retries.insert(pos, (Instant::now() + Duration::from_secs(delay), attempts));
}

pub(crate) fn read_entity_data(reader: &mut WorldReader, pos: ChunkPos) -> SavedEntityData {
    entity_data_from_read(reader.read_entity_chunk(pos.x, pos.z), pos)
}

fn entity_data_from_read(
    result: Result<Option<native_persistence::world::SavedEntityChunk>>,
    pos: ChunkPos,
) -> SavedEntityData {
    match result {
        Ok(None) => SavedEntityData::Empty,
        Ok(Some(chunk)) => SavedEntityData::Present(Arc::new(chunk)),
        Err(error) => {
            eprintln!(
                "Could not read entity chunk {}, {}: {error:#}",
                pos.x, pos.z
            );
            SavedEntityData::Unavailable
        }
    }
}

pub(crate) fn read_poi_data(reader: &mut WorldReader, pos: ChunkPos) -> SavedPoiData {
    poi_data_from_read(reader.read_poi_chunk(pos.x, pos.z), pos)
}

fn poi_data_from_read(
    result: Result<Option<native_persistence::world::SavedPoiChunk>>,
    pos: ChunkPos,
) -> SavedPoiData {
    match result {
        Ok(None) => SavedPoiData::Missing,
        Ok(Some(chunk)) => SavedPoiData::Present(Arc::new(chunk)),
        Err(error) => {
            eprintln!("Could not read POI chunk {}, {}: {error:#}", pos.x, pos.z);
            SavedPoiData::Unavailable
        }
    }
}

impl Drop for ChunkStreamer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.requests.take();
    }
}

fn within(pos: ChunkPos, (center, radius): Window) -> bool {
    (i64::from(pos.x) - i64::from(center.x)).abs() <= i64::from(radius)
        && (i64::from(pos.z) - i64::from(center.z)).abs() <= i64::from(radius)
}

fn targets(center: ChunkPos, radius: u32) -> Vec<ChunkPos> {
    let mut positions = Vec::new();
    let radius = i64::from(radius);
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            let (Ok(x), Ok(z)) = (
                i32::try_from(i64::from(center.x) + dx),
                i32::try_from(i64::from(center.z) + dz),
            ) else {
                continue;
            };
            // A chunk whose blocks cannot be represented by the renderer remains unavailable.
            if x.checked_mul(16).is_none() || z.checked_mul(16).is_none() {
                continue;
            }
            positions.push(ChunkPos { x, z });
        }
    }
    positions.sort_by_key(|pos| {
        let dx = (i64::from(pos.x) - i64::from(center.x)).abs();
        let dz = (i64::from(pos.z) - i64::from(center.z)).abs();
        (dx.max(dz), dx * dx + dz * dz, pos.z, pos.x)
    });
    positions
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{IVec3, Vec3};
    use native_session::{PlayerCommand, PlayerState, loaded::BuildBounds};
    use native_world::loaded::{BLOCK_COUNT, BlockState, Chunk, Section};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[test]
    fn generation_reservations_reject_duplicate_drops_without_changing_existing() -> Result<()> {
        let player = [1, 2, 3, 4];
        let creature = [5, 6, 7, 8];
        let drop = [9, 10, 11, 12];
        let existing = BTreeSet::from([player, creature]);
        assert_eq!(
            merge_generation_reservations(&existing, [drop])?,
            BTreeSet::from([player, creature, drop])
        );
        assert!(merge_generation_reservations(&existing, [player]).is_err());
        assert!(merge_generation_reservations(&existing, [drop, drop]).is_err());
        assert_eq!(existing, BTreeSet::from([player, creature]));
        Ok(())
    }

    #[test]
    fn completed_spawn_reservations_include_passengers_and_exclude_player() -> Result<()> {
        let creature = [1, 2, 3, 4];
        let passenger = [5, 6, 7, 8];
        let player = [9, 10, 11, 12];
        let attempted = [13, 14, 15, 16];
        let spawned = BTreeSet::from([creature, passenger]);
        let reserved = BTreeSet::from([creature, passenger, player, attempted]);
        require_spawn_entity_reservations(&spawned, &reserved, Some(player))?;
        require_spawn_entity_reservations(&spawned, &reserved, None)?;
        assert!(
            require_spawn_entity_reservations(
                &spawned,
                &BTreeSet::from([creature, player]),
                Some(player),
            )
            .is_err()
        );
        assert!(require_spawn_entity_reservations(&spawned, &reserved, Some(passenger)).is_err());
        assert!(require_spawn_entity_reservations(&spawned, &spawned, Some(player)).is_err());
        assert_eq!(
            reserved,
            BTreeSet::from([creature, passenger, player, attempted])
        );
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn locked_world_fixture() -> (tempfile::TempDir, WorldReader) {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::{
            nbt::{self, NamedTag, Tag},
            world::DimensionId,
        };
        use std::io::Write;
        let parent =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stream-lock-tests");
        std::fs::create_dir_all(&parent).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("world-")
            .tempdir_in(parent)
            .unwrap();
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![("DataVersion".into(), Tag::Int(5023))]),
            )]),
        };
        let mut output = GzEncoder::new(Vec::new(), Compression::default());
        output.write_all(&nbt::write(&level).unwrap()).unwrap();
        std::fs::write(dir.path().join("level.dat"), output.finish().unwrap()).unwrap();
        let reader =
            WorldReader::open_for_session(dir.path(), DimensionId::parse("overworld").unwrap())
                .unwrap();
        (dir, reader)
    }

    #[cfg(windows)]
    fn wait_for_world_unlock(root: &std::path::Path) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if native_persistence::save::WorldWriteGuard::acquire(root).is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "chunk reader kept the world locked after stopping"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn generation_targets_prioritize_shape_and_light_dependencies_without_duplicates() {
        let a = ChunkPos { x: -2, z: 0 };
        let b = ChunkPos { x: 3, z: 1 };
        let c = ChunkPos { x: 0, z: 0 };
        let d = ChunkPos { x: 1, z: 0 };
        let shape = BTreeSet::from([a, b]);
        let light = BTreeSet::from([b, d]);
        let window = [c, a, d, b];
        let extra = ChunkPos { x: 40, z: -6 };
        let simulation = BTreeSet::from([a, extra]);
        assert_eq!(
            select_generation_targets(&shape, &light, &window, &BTreeSet::new(), 3, |_| true),
            vec![a, b, d]
        );
        assert_eq!(
            select_generation_targets(&shape, &light, &window, &BTreeSet::new(), 9, |pos| pos != b),
            vec![a, d, c]
        );
        assert!(
            select_generation_targets(&shape, &light, &window, &BTreeSet::new(), 0, |_| true)
                .is_empty()
        );
        assert_eq!(
            select_generation_targets(&shape, &light, &window, &simulation, 9, |_| true),
            vec![a, b, d, c, extra]
        );
    }

    #[test]
    fn chunk_read_retries_a_busy_world_without_error_backoff() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker_attempts = Arc::clone(&attempts);
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |position| {
            if position == target && worker_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(native_persistence::save::WorldIoBusy.into());
            }
            Ok(Some(chunk_world(position)))
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            streamer.service(&mut session)?;
            assert!(!streamer.failed.contains_key(&target));
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(target) {
                break;
            }
            anyhow::ensure!(Instant::now() < deadline, "busy chunk was not retried");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(attempts.load(Ordering::SeqCst) >= 2);
        assert!(!streamer.failed.contains_key(&target));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn bounded_deferred_retirement_preserves_holder_request_order() -> Result<()> {
        use crate::saved_full_stream::{SavedFullStream, SavedFullUnavailable};
        use native_persistence::{chunk_tickets::TicketKind, world::DimensionId};
        use native_session::{
            distance_updates::DistanceUpdates, loading_holders::LoadingHolders,
            simulation_player::PlayerSimulation, simulation_tickets::SimulationTickets,
        };

        let (directory, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("world lock missing")?;
        let dimension = DimensionId::parse("overworld")?;
        let home = ChunkPos { x: 0, z: 0 };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            },
        )
        .map_err(anyhow::Error::msg)?;
        session.bind_saved_world_session(guard.clone())?;
        let mut streamer = ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None)?;
        let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
        let centers: Vec<_> = (0..8)
            .map(|index| ChunkPos {
                x: 64 + index * 32,
                z: 0,
            })
            .collect();
        for &center in &centers {
            assert!(player.add_ticket(center, TicketKind::Forced, 32));
        }
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        while updates.run(&mut player, &mut holders)? {}
        let mut bridge = SavedFullStream::start(
            directory.path().to_path_buf(),
            dimension,
            guard,
            &session,
            &holders,
        )?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let original = loop {
            bridge.service(&mut holders, &mut streamer, &mut session)?;
            bridge.defer_unavailable(4_096);
            session.update(Duration::from_millis(50));
            let positions: Vec<_> = bridge.deferred_positions().collect();
            if positions.len() >= 40 {
                break positions;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "deferred requests did not arrive"
            );
            thread::sleep(Duration::from_millis(2));
        };

        // Different frame budgets must not change the next generation order.
        let mut foreign = LoadingHolders::new()?;
        assert!(bridge.retire_deferred(&mut foreign, 1).is_err());
        assert_eq!(bridge.deferred_positions().collect::<Vec<_>>(), original);
        for budget in [0, 1, 3, 7, 32, 1, 64] {
            bridge.retire_deferred(&mut holders, budget)?;
            assert_eq!(bridge.deferred_positions().collect::<Vec<_>>(), original);
        }

        // Removing entries outside the retirement scan must leave its cursor
        // valid, and the other requests must retain their relative order.
        for &expected in original.iter().take(4) {
            let (request, kind) = bridge.take_unavailable().context("request missing")?;
            assert_eq!(request.position(), expected);
            assert_eq!(kind, SavedFullUnavailable::Missing);
            holders.defer_generation_request(request)?;
        }
        let remaining = original[4..].to_vec();
        for _ in 0..remaining.len() + 1 {
            bridge.retire_deferred(&mut holders, 1)?;
            assert_eq!(bridge.deferred_positions().collect::<Vec<_>>(), remaining);
        }

        // Demotion still retires every obsolete request with a one-item budget.
        let demoted = centers
            .iter()
            .copied()
            .find(|center| {
                remaining.iter().any(|position| {
                    (position.x - center.x).abs() <= 1 && (position.z - center.z).abs() <= 1
                })
            })
            .context("no deferred request near a forced center")?;
        assert!(player.remove_ticket(demoted, TicketKind::Forced, 32));
        while updates.run(&mut player, &mut holders)? {}
        for _ in 0..remaining.len() * 2 {
            bridge.retire_deferred(&mut holders, 1)?;
        }
        let after: Vec<_> = bridge.deferred_positions().collect();
        let mut expected_order = remaining.iter().filter(|pos| after.contains(pos));
        assert!(after.iter().all(|pos| expected_order.next() == Some(pos)));
        assert!(expected_order.next().is_none());
        assert!(
            after.len() < remaining.len(),
            "demoted requests were not retired"
        );
        assert!(after.iter().all(|position| {
            (position.x - demoted.x).abs() > 1 || (position.z - demoted.z).abs() > 1
        }));
        bridge.return_pending(&mut holders)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn missing_holder_generation_keeps_its_future_pending_across_retries_and_demotion() -> Result<()>
    {
        use crate::saved_full_stream::SavedFullStream;
        use native_persistence::{chunk_tickets::TicketKind, world::DimensionId};
        use native_session::{
            distance_updates::DistanceUpdates, loading_holders::LoadingHolders,
            simulation_player::PlayerSimulation, simulation_tickets::SimulationTickets,
            ticking_preparation::FullFutureResult,
        };

        let (directory, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("world lock missing")?;
        let dimension = DimensionId::parse("overworld")?;
        let mut blocking_reader =
            WorldReader::open_with_session(directory.path(), dimension.clone(), guard.clone())?;
        let home = ChunkPos { x: 0, z: 0 };
        let center = ChunkPos { x: 4, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        session.bind_saved_world_session(guard.clone())?;
        let mut streamer = ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None)?;
        let mut player = PlayerSimulation::new(SimulationTickets::with_loading_tracker(), 2);
        player.add_ticket(center, TicketKind::Forced, 32);
        let mut updates = DistanceUpdates::default();
        let mut holders = LoadingHolders::new()?;
        assert!(updates.run(&mut player, &mut holders)?);
        assert!(!updates.run(&mut player, &mut holders)?);
        let mut bridge = SavedFullStream::start(
            directory.path().to_path_buf(),
            dimension,
            guard.clone(),
            &session,
            &holders,
        )?;
        assert!(
            bridge
                .begin_missing_generation(&holders, &streamer, &session)?
                .is_none()
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        let assignment = loop {
            bridge.service(&mut holders, &mut streamer, &mut session)?;
            session.update(Duration::from_millis(50));
            if let Some(assignment) =
                bridge.begin_missing_generation(&holders, &streamer, &session)?
            {
                break assignment;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "missing holder request timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        let target = assignment.position();
        assert!(session.holder_dependencies().contains(&target));
        assert!(bridge.missing_generation_is_current(
            &assignment,
            &holders,
            &streamer,
            &session
        )?);
        assert_ne!(holders.full_result(target), Some(FullFutureResult::Full));
        let other = LoadingHolders::new()?;
        assert!(!bridge.missing_generation_is_current(&assignment, &other, &streamer, &session)?);
        let rejected = match bridge.start_missing_capture(assignment, &other, &streamer, &session) {
            Ok(_) => anyhow::bail!("another holder coordinator started the capture"),
            Err(rejected) => rejected,
        };
        assert!(rejected.error.to_string().contains("stale"));
        let mut capture = bridge
            .start_missing_capture(rejected.generation, &holders, &streamer, &session)
            .map_err(|rejected| rejected.error)?;
        assert_eq!(capture.position(), target);
        capture.cancel();
        loop {
            match capture.try_result(&bridge, &holders, &streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("cancelled capture returned a result"),
                Err(error) => {
                    assert!(format!("{error:#}").contains("cancelled"));
                    break;
                }
            }
            anyhow::ensure!(Instant::now() < deadline, "cancelled capture timed out");
            thread::sleep(Duration::from_millis(2));
        }
        let assignment = capture.into_generation();
        assert!(bridge.missing_generation_is_current(
            &assignment,
            &holders,
            &streamer,
            &session
        )?);

        // A failed or cancelled pass can be retried. Even a requested disk
        // rescan cannot complete the holder while no FULL chunk is attached.
        assert!(bridge.end_missing_generation(assignment, true)?);
        let second = loop {
            bridge.service(&mut holders, &mut streamer, &mut session)?;
            session.update(Duration::from_millis(50));
            if let Some(assignment) =
                bridge.begin_missing_generation(&holders, &streamer, &session)?
            {
                break assignment;
            }
            anyhow::ensure!(Instant::now() < deadline, "generation retry timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let second_target = second.position();
        assert_ne!(
            holders.full_result(second_target),
            Some(FullFutureResult::Full)
        );
        // Hold a read-only capture across demotion, making the busy path
        // deterministic instead of relying on the capture worker's timing.
        let (entered, capturing) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let blocking = thread::spawn(move || -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let result =
                    blocking_reader.capture_generation_sources(std::iter::once_with(|| {
                        entered.send(()).unwrap();
                        released.recv_timeout(Duration::from_secs(10)).unwrap();
                        native_persistence::world::ChunkPos { x: 0, z: 0 }
                    }));
                match result {
                    Ok(_) => return Ok(()),
                    Err(error)
                        if error
                            .to_string()
                            .contains("another world write is already in progress")
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => return Err(error),
                }
            }
        });
        capturing.recv_timeout(Duration::from_secs(10))?;
        assert!(
            guard
                .read_stamp()
                .err()
                .context("test capture did not reserve world I/O")?
                .is::<native_persistence::save::WorldIoBusy>()
        );
        let mut second_capture = bridge
            .start_missing_capture(second, &holders, &streamer, &session)
            .map_err(|rejected| rejected.error)?;
        player.remove_ticket(center, TicketKind::Forced, 32);
        assert!(updates.run(&mut player, &mut holders)?);
        assert!(!updates.run(&mut player, &mut holders)?);
        assert!(
            second_capture
                .try_result(&bridge, &holders, &streamer, &session)
                .is_err()
        );
        let second = second_capture.into_generation();
        assert!(!bridge.missing_generation_is_current(&second, &holders, &streamer, &session)?);
        bridge.service(&mut holders, &mut streamer, &mut session)?;
        assert!(!bridge.end_missing_generation(second, false)?);
        release.send(())?;
        blocking
            .join()
            .map_err(|_| anyhow::anyhow!("capture thread panicked"))??;
        assert_ne!(
            holders.full_result(second_target),
            Some(FullFutureResult::Full)
        );
        bridge.return_pending(&mut holders)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn simulation_dependencies_are_streamed_outside_render_window_and_released() {
        let (_dir, reader) = locked_world_fixture();
        let captured = reader.capture_chunk_tickets().unwrap();
        let guard = reader.session_guard().unwrap();
        let home = ChunkPos { x: 0, z: 0 };
        let halo = ChunkPos { x: 2, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.bind_saved_world_session(guard).unwrap();
        session
            .install_player_simulation(&captured, 1, 1, false)
            .unwrap();
        assert!(session.simulation_dependencies().contains(&halo));
        let mut streamer =
            ChunkStreamer::with_source(1, BTreeSet::new(), |pos| Ok(Some(chunk_world(pos))))
                .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(halo) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "simulation dependency was not streamed"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&halo)
        );
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if !streamer.simulation_targets.is_empty()
                && streamer.simulation_settled_prefix == streamer.simulation_targets.len()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "simulation dependencies did not settle"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let settled = streamer.simulation_settled_prefix;
        streamer.service(&mut session).unwrap();
        assert_eq!(streamer.simulation_settled_prefix, settled);
        session.set_game_mode(native_session::GameMode::Spectator);
        session.update(Duration::from_millis(50));
        assert!(!session.simulation_dependencies().contains(&halo));
        session.update(Duration::from_millis(50));
        assert!(!session.has_resident_or_parked_chunk(halo));
        streamer.service(&mut session).unwrap();
        assert!(!streamer.simulation_required.contains(&halo));
    }

    #[cfg(windows)]
    #[test]
    fn holder_dependencies_stream_and_release_chunks_outside_the_render_window() {
        let (_dir, reader) = locked_world_fixture();
        let guard = reader.session_guard().unwrap();
        let stamp = guard.read_stamp().unwrap();
        let dimension = native_persistence::world::DimensionId::parse("overworld").unwrap();
        let home = ChunkPos { x: 0, z: 0 };
        let halo = ChunkPos { x: 3, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.bind_saved_world_session(guard).unwrap();
        session
            .set_holder_dependencies(&stamp, &dimension, Arc::new(BTreeSet::from([halo])))
            .unwrap();
        let mut streamer =
            ChunkStreamer::with_source(1, BTreeSet::new(), |pos| Ok(Some(chunk_world(pos))))
                .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(halo) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "holder dependency was not streamed"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&halo)
        );
        session
            .set_holder_dependencies(&stamp, &dimension, Arc::new(BTreeSet::new()))
            .unwrap();
        session.update(Duration::from_millis(50));
        session.update(Duration::from_millis(50));
        assert!(!session.has_resident_or_parked_chunk(halo));
        streamer.service(&mut session).unwrap();
        assert!(!streamer.holder_required.contains(&halo));
    }

    #[cfg(windows)]
    #[test]
    fn observed_light_binding_cancels_without_waiting_for_a_worker() -> Result<()> {
        use native_session::observed_terrain::SessionLightReplay;
        use native_session::worldgen::QueuedGenerationLightEngine;
        use native_world::generation_light::QueuedSectionLightTracker;

        let (_world, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("session guard missing")?;
        let disk_stamp = guard.read_stamp()?;
        let mut session = LoadedSession::new(
            World::new("minecraft:overworld"),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            },
        )
        .map_err(anyhow::Error::msg)?;
        let target = ChunkPos { x: 1, z: 0 };
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None))?;
        streamer.center = session.player_chunk();
        streamer.targets = vec![target];
        streamer.missing.insert(target);
        streamer.observed_epoch = Some(disk_stamp.epoch());
        streamer._world_guard = Some(guard);
        let observed = streamer
            .missing_generation_targets(&session, 1)
            .context("missing generation observation")?;
        assert_eq!(observed.targets(), &[target]);

        let (observation, initial) = session.begin_terrain_observation()?;
        let tracker = QueuedSectionLightTracker::fresh(true, false, [])
            .context("empty light tracker unavailable")?;
        let engine = QueuedGenerationLightEngine::new_from_world(
            Arc::clone(&initial),
            42,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            tracker,
            [],
            BTreeMap::new(),
            false,
            |_| None,
        )?;
        let replay = SessionLightReplay::new(&observation, initial, engine)?;
        let stamp = replay.stamp(&observation)?;
        session.verify_terrain_light_stamp(&stamp)?;

        // Keep each channel open without sending a result. Cancellation and
        // observation invalidation must return without waiting for a worker.
        let (first_sender, first_receiver) = mpsc::channel();
        let mut cancelled = MissingGenerationObservedLightWorker {
            observed: observed.clone(),
            stamp: stamp.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            result: first_receiver,
            finished: false,
        };
        assert!(cancelled.try_result(&streamer, &session)?.is_none());
        cancelled.cancel();
        assert!(cancelled.try_result(&streamer, &session).is_err());
        assert!(cancelled.finished);
        drop(first_sender);

        let (second_sender, second_receiver) = mpsc::channel();
        let mut stale = MissingGenerationObservedLightWorker {
            observed,
            stamp,
            cancelled: Arc::new(AtomicBool::new(false)),
            result: second_receiver,
            finished: false,
        };
        session.end_terrain_observation(&observation)?;
        assert!(stale.try_result(&streamer, &session).is_err());
        assert!(stale.cancelled.load(Ordering::Acquire));
        assert!(stale.finished);
        drop(second_sender);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn missing_generation_waits_for_empty_stream_results() -> Result<()> {
        use native_persistence::world::DimensionId;

        let (_world, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("session guard missing")?;
        let stamp = guard.read_stamp()?;
        let dimension = DimensionId::parse("overworld")?;
        let home = ChunkPos { x: 0, z: 0 };
        let first = ChunkPos { x: 1, z: 0 };
        let second = ChunkPos { x: 0, z: 1 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        session.bind_saved_world_session(guard.clone())?;
        session.set_holder_dependencies(
            &stamp,
            &dimension,
            Arc::new(BTreeSet::from([first, second])),
        )?;
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None))?;
        streamer.center = session.player_chunk();
        streamer.respawn = session.requested_respawn_window();
        streamer.shape_required = session.required_shape_update_chunks();
        streamer.light_required = session.missing_sky_chunks().clone();
        streamer.simulation_required = Arc::clone(session.simulation_dependencies());
        streamer.holder_required = Arc::clone(session.holder_dependencies());
        streamer.targets = vec![first, second];
        streamer.missing.extend([first, second]);
        streamer.observed_epoch = Some(stamp.epoch());
        streamer._world_guard = Some(guard);

        let original = streamer
            .missing_generation_targets(&session, 2)
            .context("generation observation unavailable")?;
        assert_eq!(original.targets(), &[first, second]);
        let holder = streamer
            .first_missing_holder_generation_target(&session, [first, second])
            .context("holder observation unavailable")?;
        assert_eq!(holder.targets(), &[first]);

        // An empty disk response is still queued for the simulation tick even
        // though it carries no terrain or sidecars.
        session.queue_streamed_chunk(first, None, None, None, None, Some(stamp));
        assert!(!session.pending_stream_data_positions().contains(&first));
        assert!(session.pending_stream_positions().contains(&first));
        assert!(!original.is_current(&streamer, &session));
        assert!(!holder.is_current(&streamer, &session));
        assert_eq!(
            streamer
                .missing_generation_targets(&session, 2)
                .context("generation observation unavailable")?
                .targets(),
            &[second]
        );
        assert_eq!(
            streamer
                .first_missing_holder_generation_target(&session, [first, second])
                .context("holder observation unavailable")?
                .targets(),
            &[second]
        );

        session.update(Duration::from_millis(50));
        assert!(!session.pending_stream_positions().contains(&first));
        assert!(
            session
                .snapshot()
                .world
                .loaded()
                .context("world missing")?
                .missing_chunks
                .contains(&first)
        );
        streamer.center = session.player_chunk();
        streamer.respawn = session.requested_respawn_window();
        streamer.shape_required = session.required_shape_update_chunks();
        streamer.light_required = session.missing_sky_chunks().clone();
        streamer.simulation_required = Arc::clone(session.simulation_dependencies());
        streamer.holder_required = Arc::clone(session.holder_dependencies());
        assert!(
            streamer
                .missing_generation_targets(&session, 2)
                .context("generation observation unavailable")?
                .targets()
                .contains(&first)
        );
        assert_eq!(
            streamer
                .first_missing_holder_generation_target(&session, [first, second])
                .context("holder observation unavailable")?
                .targets(),
            &[first]
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn missing_generation_requests_reject_stale_or_competing_inputs() {
        use native_persistence::{
            nbt::{self, NamedTag, Tag},
            world::DimensionId,
        };
        use native_session::worldgen::schedule::GenerationStage;
        let (world, reader) = locked_world_fixture();
        std::fs::create_dir_all(world.path().join("data/minecraft")).unwrap();
        std::fs::create_dir_all(world.path().join("datapacks")).unwrap();
        let settings = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "data".into(),
                    Tag::Compound(vec![("seed".into(), Tag::Long(42))]),
                ),
            ]),
        };
        std::fs::write(
            world.path().join("data/minecraft/world_gen_settings.dat"),
            nbt::write(&settings).unwrap(),
        )
        .unwrap();
        let guard = reader.session_guard().unwrap();
        let home = ChunkPos { x: 0, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let mut streamer =
            ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None).unwrap();
        assert!(streamer.missing_generation_targets(&session, 3).is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if streamer.pending.is_empty() && streamer.missing.len() == 8 {
                break;
            }
            assert!(Instant::now() < deadline, "missing chunk reads timed out");
            thread::sleep(Duration::from_millis(2));
        }
        let batch = streamer.missing_generation_targets(&session, 3).unwrap();
        assert_eq!(batch.targets.len(), 3);
        assert!(batch.is_current(&streamer, &session));
        let wrong_dimension = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("the_nether").unwrap(),
            guard.clone(),
        )
        .unwrap();
        assert!(
            MissingGenerationCaptureWorker::start(
                batch.clone(),
                &streamer,
                &session,
                wrong_dimension
            )
            .is_err()
        );
        let (_other_world, other_reader) = locked_world_fixture();
        assert!(
            MissingGenerationCaptureWorker::start(batch.clone(), &streamer, &session, other_reader)
                .is_err()
        );
        let capture_reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
            guard.clone(),
        )
        .unwrap();
        let mut capture = MissingGenerationCaptureWorker::start(
            batch.clone(),
            &streamer,
            &session,
            capture_reader,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let captured = loop {
            if let Some(result) = capture.try_result(&streamer, &session).unwrap() {
                break result;
            }
            assert!(
                Instant::now() < deadline,
                "generation input capture timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(captured.context.inputs().settings().seed(), 42);
        assert!(captured.is_current(&streamer, &session));
        assert_eq!(captured.targets(), batch.targets.as_slice());
        for target in &batch.targets {
            assert_eq!(
                captured.schedule.required(*target),
                Some(GenerationStage::Full)
            );
        }
        assert!(captured.schedule.requested_chunks() > batch.targets.len());
        assert_eq!(
            captured.context.inputs().sources().chunks().len(),
            captured.schedule.requested_chunks()
        );
        for target in &batch.targets {
            let source = &captured.context.inputs().sources().chunks()[&SavedChunkPos {
                x: target.x,
                z: target.z,
            }];
            assert!(source.terrain.is_none() && source.entities.is_none() && source.poi.is_none());
        }
        assert!(capture.try_result(&streamer, &session).unwrap().is_none());
        let capture_reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
            guard.clone(),
        )
        .unwrap();
        let mut cancelled_capture = MissingGenerationCaptureWorker::start(
            batch.clone(),
            &streamer,
            &session,
            capture_reader,
        )
        .unwrap();
        cancelled_capture.cancel();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match cancelled_capture.try_result(&streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => panic!("cancelled generation capture was accepted"),
                Err(error) => {
                    assert!(error.to_string().contains("cancelled"));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "cancelled generation capture timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
        // A terrain miss alone does not prove that an entity sidecar is absent.
        // Simulate an external writer that bypasses the session lock.
        let first = batch.targets[0];
        let entity = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("Position".into(), Tag::IntArray(vec![first.x, first.z])),
                (
                    "Entities".into(),
                    Tag::List {
                        element_type: nbt::TagType::Compound,
                        values: vec![],
                    },
                ),
            ]),
        };
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut compressor, &nbt::write(&entity).unwrap()).unwrap();
        let compressed = compressor.finish().unwrap();
        assert!(compressed.len() + 5 <= 4096);
        let mut region = vec![0u8; 3 * 4096];
        let index = (first.x.rem_euclid(32) + first.z.rem_euclid(32) * 32) as usize;
        region[index * 4..index * 4 + 4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
        region[8192..8196].copy_from_slice(&((compressed.len() + 1) as u32).to_be_bytes());
        region[8196] = 2;
        region[8197..8197 + compressed.len()].copy_from_slice(&compressed);
        let entity_dir = world.path().join("dimensions/minecraft/overworld/entities");
        std::fs::create_dir_all(&entity_dir).unwrap();
        std::fs::write(
            entity_dir.join(format!(
                "r.{}.{}.mca",
                first.x.div_euclid(32),
                first.z.div_euclid(32)
            )),
            region,
        )
        .unwrap();
        let capture_reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
            guard.clone(),
        )
        .unwrap();
        let mut sidecar_capture = MissingGenerationCaptureWorker::start(
            batch.clone(),
            &streamer,
            &session,
            capture_reader,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match sidecar_capture.try_result(&streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => panic!("existing entity sidecar was accepted"),
                Err(error) => {
                    assert!(
                        error.to_string().contains("existing saved data"),
                        "{error:#}"
                    );
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "sidecar generation capture timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let capture_reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld").unwrap(),
            guard.clone(),
        )
        .unwrap();
        let mut stale_capture = MissingGenerationCaptureWorker::start(
            batch.clone(),
            &streamer,
            &session,
            capture_reader,
        )
        .unwrap();
        session.queue_loaded_chunk(first, chunk_world(first));
        assert!(!batch.is_current(&streamer, &session));
        assert!(!captured.is_current(&streamer, &session));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match stale_capture.try_result(&streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => panic!("stale generation capture was accepted"),
                Err(error) => {
                    assert!(error.to_string().contains("stale"));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "stale generation capture timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let next = streamer.missing_generation_targets(&session, 3).unwrap();
        assert!(!next.targets.contains(&first));
        let foreign = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
        assert!(!next.is_current(&foreign, &session));
        drop(guard.acquire_write().unwrap());
        assert!(!next.stamp.is_current());
        assert!(!next.is_current(&streamer, &session));
        assert!(streamer.missing_generation_targets(&session, 3).is_none());
        drop(batch);
        drop(next);
        drop(capture);
        drop(cancelled_capture);
        drop(sidecar_capture);
        drop(stale_capture);
        drop(captured);
        drop(streamer);
        drop(guard);
        wait_for_world_unlock(world.path());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn missing_generation_prepares_captured_world_off_thread() -> Result<()> {
        use native_persistence::{
            nbt,
            world::DimensionId,
            worldgen_settings::{NewWorldOptions, draft_baked_worldgen_settings},
        };
        use native_session::worldgen::schedule::GenerationStage;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let (world, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("session guard missing")?;
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let worldgen = draft_baked_worldgen_settings(
            &mut resources,
            "minecraft:normal",
            NewWorldOptions {
                seed: 42,
                generate_structures: false,
                bonus_chest: false,
            },
        )?;
        std::fs::create_dir_all(world.path().join("data/minecraft"))?;
        std::fs::create_dir_all(world.path().join("datapacks"))?;
        std::fs::write(
            world.path().join("data/minecraft/world_gen_settings.dat"),
            nbt::write(&worldgen)?,
        )?;
        let player = PlayerState {
            position: Vec3::new(8.5, 80.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            World::new("minecraft:overworld"),
            IVec3::ZERO,
            BuildBounds {
                min_y: -64,
                max_y: 320,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        let mut streamer = ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            streamer.service(&mut session)?;
            session.update(Duration::from_millis(50));
            if streamer.pending.is_empty() && streamer.missing.len() == 9 {
                break;
            }
            anyhow::ensure!(Instant::now() < deadline, "missing chunk reads timed out");
            thread::sleep(Duration::from_millis(2));
        }
        let targets = streamer
            .missing_generation_targets(&session, 1)
            .context("targets missing")?;
        let target = targets.targets()[0];
        let reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld")?,
            guard.clone(),
        )?;
        let mut capture =
            MissingGenerationCaptureWorker::start(targets, &streamer, &session, reader)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let captured = loop {
            if let Some(result) = capture.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "generation capture timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut prepare =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared = loop {
            if let Some(result) = prepare.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "generation preparation timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(prepared.targets(), &[target]);
        assert_eq!(
            prepared.schedule.required(target),
            Some(GenerationStage::Full)
        );
        assert_eq!(prepared.generator.inputs().settings().seed(), 42);
        assert!(prepared.terrain.world().chunks.is_empty());
        assert!(prepared.is_current(&streamer, &session));
        let (schedule, generator, terrain, observed) =
            prepared.into_checked_parts(&streamer, &session)?;
        let prepared = PreparedMissingGeneration {
            schedule,
            generator,
            terrain,
            observed,
        };
        let live = prepared
            .generator
            .capture_live_inputs(&session, &prepared.terrain)?;
        prepared.generator.verify_live_inputs(&session, &live)?;
        let capture_again = |session: &LoadedSession| -> Result<CapturedMissingGeneration> {
            let targets = streamer
                .missing_generation_targets(session, 1)
                .context("targets missing")?;
            let reader = WorldReader::open_with_session(
                world.path(),
                DimensionId::parse("overworld")?,
                guard.clone(),
            )?;
            let mut worker =
                MissingGenerationCaptureWorker::start(targets, &streamer, session, reader)?;
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(result) = worker.try_result(&streamer, session)? {
                    return Ok(result);
                }
                anyhow::ensure!(Instant::now() < deadline, "generation capture timed out");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let captured = capture_again(&session)?;
        let mut prepare_biomes =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared_biomes = loop {
            if let Some(result) = prepare_biomes.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "biome preparation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let waiting_neighbor = prepared_biomes
            .schedule
            .requirements()
            .find_map(|(pos, stage)| {
                (stage >= GenerationStage::Biomes
                    && pos != target
                    && !streamer.missing.contains(&pos))
                .then_some(pos)
            })
            .context("no pending-input fixture position")?;
        session.queue_entity_chunk(waiting_neighbor, SavedEntityData::Empty);
        let failure =
            match MissingGenerationBiomeWorker::start(prepared_biomes, &streamer, &session) {
                Ok(_) => anyhow::bail!("pending streamed input was accepted"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.pending(),
            Some(native_session::loaded::GenerationTerrainPending::Chunk(
                waiting_neighbor
            ))
        );
        session.update(Duration::from_millis(50));
        assert!(failure.prepared.is_current(&streamer, &session));
        let mut biome_worker =
            MissingGenerationBiomeWorker::start(failure.prepared, &streamer, &session)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let biomed = loop {
            if let Some(result) = biome_worker.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "biome generation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(biomed.targets(), &[target]);
        assert_eq!(
            biomed.work.schedule().completed(target),
            Some(GenerationStage::Biomes)
        );
        assert!(
            biomed
                .work
                .schedule()
                .ready(target, GenerationStage::Terrain)
        );
        assert!(biomed.work.biomes().chunk([target.x, target.z]).is_some());
        let biome_live = biomed
            .generator
            .capture_live_inputs(&session, &biomed.terrain)?;
        biomed.generator.verify_live_inputs(&session, &biome_live)?;
        let (work, generator, terrain, live_terrain, evaluator, observed) =
            biomed.into_checked_parts(&streamer, &session)?;
        let biomed = BiomedMissingGeneration {
            work,
            generator,
            terrain,
            live_terrain,
            evaluator,
            observed,
        };
        let failure = match MissingGenerationTerrainWorker::start(
            biomed,
            &streamer,
            &session,
            0,
            BTreeMap::new(),
        ) {
            Ok(_) => anyhow::bail!("zero terrain budget was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("positive"));
        let mut terrain_worker = MissingGenerationTerrainWorker::start(
            failure.biomed,
            &streamer,
            &session,
            1,
            BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let first_terrain = loop {
            if let Some(result) = terrain_worker.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "terrain generation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(first_terrain.generated(), &[target]);
        assert!(first_terrain.saved().is_empty());
        assert!(first_terrain.remaining() > 0);
        let first_remaining = first_terrain.remaining();
        assert_eq!(
            first_terrain.state.work.schedule().completed(target),
            Some(GenerationStage::Terrain)
        );
        assert!(
            first_terrain
                .state
                .work
                .new_terrain_chunk(SavedChunkPos {
                    x: target.x,
                    z: target.z
                })
                .is_some()
        );
        let incomplete_stage = match MissingGenerationStagedAssemblyWorker::start(
            first_terrain,
            &streamer,
            &session,
        ) {
            Ok(_) => anyhow::bail!("incomplete terrain was accepted for staged assembly"),
            Err(error) => error,
        };
        assert!(incomplete_stage.error.to_string().contains("incomplete"));
        let incomplete = match MissingGenerationAssemblyWorker::start(
            incomplete_stage.terrain,
            &streamer,
            &session,
        ) {
            Ok(_) => anyhow::bail!("incomplete terrain was accepted for assembly"),
            Err(error) => error,
        };
        assert!(incomplete.error.to_string().contains("incomplete"));
        let biomed = incomplete.terrain.into_checked_state(&streamer, &session)?;
        let mut second_terrain_worker =
            MissingGenerationTerrainWorker::start(biomed, &streamer, &session, 1, BTreeMap::new())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let second_terrain = loop {
            if let Some(result) = second_terrain_worker.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "second terrain generation timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(second_terrain.generated().len(), 1);
        assert_ne!(second_terrain.generated()[0], target);
        assert_eq!(second_terrain.remaining() + 1, first_remaining);
        assert!(
            second_terrain
                .state
                .work
                .new_terrain_chunk(SavedChunkPos {
                    x: target.x,
                    z: target.z
                })
                .is_some()
        );
        let captured = capture_again(&session)?;
        let mut prepare_cancelled_biomes =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared_cancelled_biomes = loop {
            if let Some(result) = prepare_cancelled_biomes.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "cancelled biome preparation timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        let mut cancelled_biomes =
            MissingGenerationBiomeWorker::start(prepared_cancelled_biomes, &streamer, &session)
                .map_err(|failure| failure.error)?;
        cancelled_biomes.cancel();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match cancelled_biomes.try_result(&streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("cancelled biome generation was accepted"),
                Err(error) => {
                    anyhow::ensure!(
                        error.to_string().contains("cancelled"),
                        "unexpected cancellation error: {error:#}"
                    );
                    break;
                }
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "cancelled biome generation timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let captured = capture_again(&session)?;
        let mut cancelled =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
                .map_err(|failure| failure.error)?;
        cancelled.cancel();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match cancelled.try_result(&streamer, &session) {
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("cancelled preparation was accepted"),
                Err(error) => {
                    anyhow::ensure!(
                        error.to_string().contains("cancelled"),
                        "unexpected cancellation error: {error:#}"
                    );
                    break;
                }
            }
            anyhow::ensure!(Instant::now() < deadline, "cancelled preparation timed out");
            thread::sleep(Duration::from_millis(2));
        }
        let captured = capture_again(&session)?;
        let mut prepare_cancelled_terrain =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game.clone())
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared_cancelled_terrain = loop {
            if let Some(result) = prepare_cancelled_terrain.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "terrain preparation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut terrain_biomes =
            MissingGenerationBiomeWorker::start(prepared_cancelled_terrain, &streamer, &session)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let biomed_for_cancellation = loop {
            if let Some(result) = terrain_biomes.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "terrain biome preparation timed out"
            );
            thread::sleep(Duration::from_millis(2));
        };
        let mut cancelled_terrain = MissingGenerationTerrainWorker::start(
            biomed_for_cancellation,
            &streamer,
            &session,
            1,
            BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        cancelled_terrain.cancel();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match cancelled_terrain.try_result(&streamer, &session) {
                Err(error) => {
                    assert!(error.to_string().contains("cancelled"));
                    break;
                }
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("cancelled terrain was published"),
            }
            anyhow::ensure!(Instant::now() < deadline, "terrain cancellation timed out");
            thread::sleep(Duration::from_millis(2));
        }
        // Keep the selected missing target unchanged while another staged
        // neighbor acquires pending streaming. Both workers must reject their
        // results based on the live terrain guard, not just target selection.
        let stale_capture = capture_again(&session)?;
        let captured_for_stale_biomes = capture_again(&session)?;
        let mut prepare_stale_biomes = MissingGenerationPrepareWorker::start(
            captured_for_stale_biomes,
            &streamer,
            &session,
            game.clone(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared_for_stale_biomes = loop {
            if let Some(result) = prepare_stale_biomes.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "stale biome setup timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let staged_neighbor = prepared_for_stale_biomes
            .schedule
            .requirements()
            .find_map(|(pos, stage)| {
                (stage >= GenerationStage::Biomes
                    && pos != target
                    && !streamer.missing.contains(&pos))
                .then_some(pos)
            })
            .context("no independent staged neighbor")?;
        let captured_for_stale_terrain = capture_again(&session)?;
        let mut prepare_stale_terrain = MissingGenerationPrepareWorker::start(
            captured_for_stale_terrain,
            &streamer,
            &session,
            game.clone(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared_for_stale_terrain = loop {
            if let Some(result) = prepare_stale_terrain.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "stale terrain setup timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut prepare_terrain_biomes =
            MissingGenerationBiomeWorker::start(prepared_for_stale_terrain, &streamer, &session)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let biomed_for_stale_terrain = loop {
            if let Some(result) = prepare_terrain_biomes.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "stale terrain biomes timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut stale_biomes =
            MissingGenerationBiomeWorker::start(prepared_for_stale_biomes, &streamer, &session)
                .map_err(|failure| failure.error)?;
        let mut stale_terrain = MissingGenerationTerrainWorker::start(
            biomed_for_stale_terrain,
            &streamer,
            &session,
            1,
            BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        session.queue_loaded_chunk(staged_neighbor, chunk_world(staged_neighbor));
        assert!(stale_biomes.observed.is_current(&streamer, &session));
        assert!(stale_terrain.observed.is_current(&streamer, &session));
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match stale_biomes.try_result(&streamer, &session) {
                Err(error) => {
                    assert!(error.to_string().contains("live inputs became stale"));
                    break;
                }
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("stale biome result was accepted"),
            }
            anyhow::ensure!(Instant::now() < deadline, "stale biome check timed out");
            thread::sleep(Duration::from_millis(2));
        }
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match stale_terrain.try_result(&streamer, &session) {
                Err(error) => {
                    assert!(error.to_string().contains("live inputs became stale"));
                    break;
                }
                Ok(None) => {}
                Ok(Some(_)) => anyhow::bail!("stale terrain result was accepted"),
            }
            anyhow::ensure!(Instant::now() < deadline, "stale terrain check timed out");
            thread::sleep(Duration::from_millis(2));
        }
        session.queue_loaded_chunk(target, chunk_world(target));
        assert!(!prepared.is_current(&streamer, &session));
        assert!(!second_terrain.is_current(&streamer, &session));
        assert!(
            second_terrain
                .state
                .generator
                .verify_live_inputs(&session, &biome_live)
                .is_err()
        );
        assert!(
            prepared
                .generator
                .verify_live_inputs(&session, &live)
                .is_err()
        );
        let failure =
            match MissingGenerationPrepareWorker::start(stale_capture, &streamer, &session, game) {
                Ok(_) => anyhow::bail!("stale capture was accepted"),
                Err(failure) => failure,
            };
        assert!(failure.error.to_string().contains("stale"));
        assert!(!failure.captured.is_current(&streamer, &session));
        drop(failure);
        let failure = match MissingGenerationBiomeWorker::start(prepared, &streamer, &session) {
            Ok(_) => anyhow::bail!("stale biome generation was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("stale"));
        assert!(
            failure
                .prepared
                .into_checked_parts(&streamer, &session)
                .is_err()
        );
        assert!(
            second_terrain
                .into_checked_state(&streamer, &session)
                .is_err()
        );
        drop(second_terrain_worker);
        drop(terrain_worker);
        drop(cancelled_biomes);
        drop(cancelled_terrain);
        drop(stale_biomes);
        drop(stale_terrain);
        drop(prepare_terrain_biomes);
        drop(prepare_stale_biomes);
        drop(prepare_stale_terrain);
        drop(terrain_biomes);
        drop(prepare_cancelled_terrain);
        drop(prepare_cancelled_biomes);
        drop(biome_worker);
        drop(prepare_biomes);
        drop(cancelled);
        drop(prepare);
        drop(capture);
        drop(streamer);
        drop(guard);
        wait_for_world_unlock(world.path());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn missing_generation_preserves_saved_terrain_neighbor() -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::{
            nbt::{self, NamedTag, Tag, TagType},
            world::DimensionId,
            worldgen_settings::{NewWorldOptions, draft_baked_worldgen_settings},
        };
        use native_resources::packs::ResourceProvider;
        use native_session::worldgen::schedule::GenerationStage;
        use serde_json::json;
        use std::io::Write;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let (world, reader) = locked_world_fixture();
        let guard = reader.session_guard().context("session guard missing")?;
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let settings = draft_baked_worldgen_settings(
            &mut resources,
            "minecraft:normal",
            NewWorldOptions {
                seed: 42,
                generate_structures: false,
                bonus_chest: false,
            },
        )?;
        std::fs::create_dir_all(world.path().join("data/minecraft"))?;
        std::fs::create_dir_all(world.path().join("datapacks"))?;
        std::fs::write(
            world.path().join("data/minecraft/world_gen_settings.dat"),
            nbt::write(&settings)?,
        )?;
        let pack = world.path().join("datapacks/stream-test");
        let dimension_file = pack.join("data/minecraft/dimension/overworld.json");
        let biome_file = pack.join("data/minecraft/worldgen/biome/plains.json");
        std::fs::create_dir_all(dimension_file.parent().unwrap())?;
        std::fs::create_dir_all(biome_file.parent().unwrap())?;
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"description":"test","min_format":121,"max_format":121}}"#,
        )?;
        std::fs::write(
            &dimension_file,
            serde_json::to_vec(&json!({
                "type":"minecraft:overworld",
                "generator":{"type":"minecraft:noise","settings":"minecraft:overworld",
                    "biome_source":{"type":"minecraft:fixed","biome":"minecraft:plains"}}
            }))?,
        )?;
        let mut plains: serde_json::Value = serde_json::from_slice(
            &resources
                .read_data("data/minecraft/worldgen/biome/plains.json")?
                .context("plains biome missing")?,
        )?;
        plains["features"] = json!([[{
            "feature":{"type":"minecraft:simple_block", "to_place":{"id":"minecraft:melon"}, "schedule_tick":true},
            "placement":[{"type":"minecraft:offset","x":8,"y":8,"z":8},
                {"type":"minecraft:block_predicate_filter", "predicate":{"type":"minecraft:not", "predicate":{"type":"minecraft:would_survive", "state":"minecraft:brown_mushroom"}}}]
        }]]);
        std::fs::write(&biome_file, serde_json::to_vec(&plains)?)?;
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    (
                        "DataPacks".into(),
                        Tag::Compound(vec![
                            (
                                "Enabled".into(),
                                Tag::List {
                                    element_type: TagType::String,
                                    values: vec![
                                        Tag::String("vanilla".into()),
                                        Tag::String("file/stream-test".into()),
                                    ],
                                },
                            ),
                            (
                                "Disabled".into(),
                                Tag::List {
                                    element_type: TagType::End,
                                    values: vec![],
                                },
                            ),
                        ]),
                    ),
                ]),
            )]),
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&level)?)?;
        std::fs::write(world.path().join("level.dat"), gzip.finish()?)?;
        let saved_pos = ChunkPos { x: 1, z: 0 };
        let sections = (-4i8..20)
            .map(|y| {
                Tag::Compound(vec![
                    ("Y".into(), Tag::Byte(y)),
                    (
                        "block_states".into(),
                        Tag::Compound(vec![(
                            "palette".into(),
                            Tag::List {
                                element_type: TagType::String,
                                values: vec![Tag::String("minecraft:air".into())],
                            },
                        )]),
                    ),
                    (
                        "biomes".into(),
                        Tag::Compound(vec![(
                            "palette".into(),
                            Tag::List {
                                element_type: TagType::String,
                                values: vec![Tag::String("minecraft:plains".into())],
                            },
                        )]),
                    ),
                ])
            })
            .collect();
        let stale_surface = [25; 256];
        let saved_heightmaps = native_persistence::heightmap::encode_generated_heightmaps(
            native_persistence::heightmap::HeightBounds {
                min_y: -64,
                max_y: 320,
            },
            &native_persistence::heightmap::GeneratedHeightmaps {
                world_surface: Some(&stale_surface),
                ocean_floor: None,
                motion_blocking: None,
                motion_blocking_no_leaves: None,
                world_surface_wg: None,
                ocean_floor_wg: None,
            },
        )?;
        let mut saved_marks = native_core::postprocessing::PostProcessing::new(-64, 384)
            .context("invalid test bounds")?;
        saved_marks.mark(17, 0, 1);
        saved_marks.mark(17, 0, 1);
        let saved = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("xPos".into(), Tag::Int(saved_pos.x)),
                ("zPos".into(), Tag::Int(saved_pos.z)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                ("custom".into(), Tag::Int(73)),
                ("Heightmaps".into(), saved_heightmaps.clone()),
                (
                    "PostProcessing".into(),
                    native_persistence::postprocessing::encode(&saved_marks),
                ),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: sections,
                    },
                ),
                (
                    "structures".into(),
                    Tag::Compound(vec![
                        ("starts".into(), Tag::Compound(vec![])),
                        ("References".into(), Tag::Compound(vec![])),
                    ]),
                ),
            ]),
        };
        let bytes = nbt::write(&saved)?;
        let sectors = (bytes.len() + 5).div_ceil(4096);
        anyhow::ensure!(sectors < 256, "saved terrain fixture is too large");
        let mut region = vec![0; 8192 + sectors * 4096];
        region[4..8].copy_from_slice(&((2u32 << 8) | sectors as u32).to_be_bytes());
        region[8192..8196].copy_from_slice(&u32::try_from(bytes.len() + 1)?.to_be_bytes());
        region[8196] = 3;
        region[8197..8197 + bytes.len()].copy_from_slice(&bytes);
        let region_dir = world.path().join("dimensions/minecraft/overworld/region");
        std::fs::create_dir_all(&region_dir)?;
        let region_path = region_dir.join("r.0.0.mca");
        std::fs::write(&region_path, &region)?;
        let player = PlayerState {
            position: Vec3::new(8.5, 80.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            World::new("minecraft:overworld"),
            IVec3::ZERO,
            BuildBounds {
                min_y: -64,
                max_y: 320,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        let mut streamer = ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            streamer.service(&mut session)?;
            session.update(Duration::from_millis(50));
            if streamer.pending.is_empty()
                && streamer.missing.len() == 8
                && session.has_resident_or_parked_chunk(saved_pos)
                && !session.pending_stream_data_positions().contains(&saved_pos)
            {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "saved terrain streaming timed out"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let targets = streamer
            .missing_generation_targets(&session, 1)
            .context("targets missing")?;
        let target = targets.targets()[0];
        let reader = WorldReader::open_with_session(
            world.path(),
            DimensionId::parse("overworld")?,
            guard.clone(),
        )?;
        let mut capture =
            MissingGenerationCaptureWorker::start(targets, &streamer, &session, reader)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let captured = loop {
            if let Some(result) = capture.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "capture timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut prepare =
            MissingGenerationPrepareWorker::start(captured, &streamer, &session, game)
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        let prepared = loop {
            if let Some(result) = prepare.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "preparation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(prepared.terrain.world().chunks.contains_key(&saved_pos));
        let mut biome = MissingGenerationBiomeWorker::start(prepared, &streamer, &session)
            .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let biomed = loop {
            if let Some(result) = biome.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "biome generation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let mut terrain = MissingGenerationTerrainWorker::start(
            biomed,
            &streamer,
            &session,
            128,
            BTreeMap::new(),
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let result = loop {
            if let Some(result) = terrain.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "terrain generation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(result.generated().first(), Some(&target));
        assert_eq!(result.remaining(), 0);
        assert!(result.saved().contains(&(saved_pos, GenerationStage::Full)));
        assert_eq!(
            result.state.work.schedule().completed(saved_pos),
            Some(GenerationStage::Biomes)
        );
        assert!(
            result
                .state
                .work
                .new_terrain_chunk(SavedChunkPos {
                    x: saved_pos.x,
                    z: saved_pos.z
                })
                .is_none()
        );
        assert_eq!(
            result
                .state
                .terrain
                .world()
                .block(16, 0, 0)
                .map(|state| state.name.as_str()),
            Some("minecraft:air")
        );
        assert_eq!(std::fs::read(&region_path)?, region);
        let mut assembly = MissingGenerationAssemblyWorker::start(result, &streamer, &session)
            .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let assembled = loop {
            if let Some(result) = assembly.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "terrain assembly timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(assembled.is_current(&streamer, &session));
        let batch = assembled.batch();
        assert_eq!(
            batch.schedule().completed(saved_pos),
            Some(GenerationStage::Terrain)
        );
        assert_eq!(batch.saved_stage(saved_pos), Some(GenerationStage::Full));
        assert!(batch.schedule().ready(target, GenerationStage::Features));
        assert_eq!(
            batch
                .terrain()
                .snapshot()
                .block(16, 0, 0)
                .map(|block| block.name.as_str()),
            Some("minecraft:air")
        );
        assert!(batch.terrain().snapshot().chunks.contains_key(&target));
        assert_eq!(
            batch.terrain().generated_heightmap_data(saved_pos)?,
            saved_heightmaps
        );
        assert_eq!(
            batch.terrain().postprocessing_marks_to_date(saved_pos),
            Some(saved_marks)
        );
        assert!(batch.terrain().fluid_postprocessing(saved_pos).is_none());
        assert!(
            batch
                .sources()
                .get(&SavedChunkPos {
                    x: saved_pos.x,
                    z: saved_pos.z
                })
                .is_some_and(Option::is_some)
        );
        assert_eq!(std::fs::read(&region_path)?, region);
        let (mut batch, mut generator, restored, evaluator, observed, live) =
            assembled.into_checked_parts(&streamer, &session)?;
        let context = generator.prepare_captured_decoration(
            &batch,
            SavedChunkPos {
                x: saved_pos.x,
                z: saved_pos.z,
            },
        )?;
        let before = batch.terrain().snapshot();
        let error = generator
            .run_captured_features(&mut batch, &context)
            .unwrap_err();
        assert!(error.to_string().contains("already completed features"));
        assert!(Arc::ptr_eq(&before, &batch.terrain().snapshot()));
        drop(before);
        let assembled = AssembledMissingGeneration {
            batch,
            generator,
            restored,
            evaluator,
            observed,
            live: AssembledGenerationLive::Saved(live),
            expanded_live: Vec::new(),
        };
        let failure = match MissingGenerationFeatureWorker::start(
            assembled, &streamer, &session, saved_pos, None,
        ) {
            Ok(_) => anyhow::bail!("completed saved features were accepted"),
            Err(failure) => failure,
        };
        assert!(
            failure
                .error
                .to_string()
                .contains("already completed features")
        );
        let before = failure.assembled.batch().terrain().snapshot();
        let before_maps = failure
            .assembled
            .batch()
            .terrain()
            .generated_heightmap_data(saved_pos)?;
        let mut features = MissingGenerationFeatureWorker::start(
            failure.assembled,
            &streamer,
            &session,
            target,
            None,
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let failed = loop {
            if let Some(result) = features.try_result(&streamer, &session)? {
                match result {
                    MissingGenerationFeatureResult::Failed { assembled, error } => {
                        assert!(
                            format!("{error:#}").contains("raw brightness unavailable"),
                            "{error:#}"
                        );
                        break assembled;
                    }
                    MissingGenerationFeatureResult::Completed(_) => {
                        anyhow::bail!("light-dependent feature succeeded without light");
                    }
                }
            }
            anyhow::ensure!(Instant::now() < deadline, "feature generation timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(Arc::ptr_eq(&before, &failed.batch().terrain().snapshot()));
        assert_eq!(
            failed
                .batch()
                .terrain()
                .generated_heightmap_data(saved_pos)?,
            before_maps
        );
        assert_eq!(
            failed.batch().schedule().completed(target),
            Some(GenerationStage::Terrain)
        );
        let columns = (-1..=1).flat_map(|dz| {
            (-1..=1).map(move |dx| ChunkPos {
                x: target.x + dx,
                z: target.z + dz,
            })
        });
        let visible =
            native_world::generation_light::VisibleLightSnapshot::fresh_after_section_updates(
                true,
                true,
                [],
                columns,
            )
            .context("test light snapshot unavailable")?;
        let light = failed
            .generator
            .bind_captured_initial_feature_light(&failed.batch, visible)?;
        drop(before);
        let mut retried =
            MissingGenerationFeatureWorker::start(failed, &streamer, &session, target, Some(light))
                .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let featured = loop {
            if let Some(result) = retried.try_result(&streamer, &session)? {
                match result {
                    MissingGenerationFeatureResult::Completed(featured) => break featured,
                    MissingGenerationFeatureResult::Failed { error, .. } => return Err(error),
                }
            }
            anyhow::ensure!(Instant::now() < deadline, "feature retry timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(featured.position(), target);
        assert_eq!(featured.placements(), &[true]);
        let assembled = featured.into_checked_state(&streamer, &session)?;
        assert_eq!(
            assembled.batch().schedule().completed(target),
            Some(GenerationStage::Features)
        );
        assert_eq!(
            assembled
                .batch()
                .terrain()
                .snapshot()
                .block(target.x * 16 + 8, -56, target.z * 16 + 8)
                .map(|block| block.name.as_str()),
            Some("minecraft:melon")
        );
        assert_eq!(
            assembled
                .batch()
                .terrain()
                .snapshot()
                .block(16, 0, 0)
                .map(|block| block.name.as_str()),
            Some("minecraft:air")
        );
        assert_eq!(std::fs::read(&region_path)?, region);
        let failure =
            match MissingGenerationLightWorker::start(assembled, &streamer, &session, Vec::new()) {
                Ok(_) => anyhow::bail!("empty light initialization was accepted"),
                Err(failure) => failure,
            };
        assert!(failure.error.to_string().contains("distinct"));
        let failure = match MissingGenerationLightWorker::start(
            failure.assembled,
            &streamer,
            &session,
            vec![target, target],
        ) {
            Ok(_) => anyhow::bail!("duplicate light initialization was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("distinct"));
        let failure = match MissingGenerationLightWorker::start(
            failure.assembled,
            &streamer,
            &session,
            vec![saved_pos],
        ) {
            Ok(_) => anyhow::bail!("unprepared light initialization was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("incomplete"));
        let mut light = MissingGenerationLightWorker::start(
            failure.assembled,
            &streamer,
            &session,
            vec![target],
        )
        .map_err(|failure| failure.error)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        let initialized = loop {
            if let Some(result) = light.try_result(&streamer, &session)? {
                break result;
            }
            anyhow::ensure!(Instant::now() < deadline, "light initialization timed out");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(initialized.is_current(&streamer, &session));
        let failure = match MissingGenerationPropagationWorker::start(
            initialized,
            &streamer,
            &session,
            Vec::new(),
        ) {
            Ok(_) => anyhow::bail!("empty light propagation was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("distinct"));
        let failure = match MissingGenerationPropagationWorker::start(
            failure.initialized,
            &streamer,
            &session,
            vec![target, target],
        ) {
            Ok(_) => anyhow::bail!("duplicate light propagation was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("distinct"));
        let failure = match MissingGenerationPropagationWorker::start(
            failure.initialized,
            &streamer,
            &session,
            vec![target],
        ) {
            Ok(_) => anyhow::bail!("light propagation without initialized neighbors was accepted"),
            Err(failure) => failure,
        };
        assert!(failure.error.to_string().contains("incomplete"));
        let (assembled, initialized_light) = failure
            .initialized
            .into_checked_parts(&streamer, &session)?;
        assert_eq!(
            assembled.batch().schedule().completed(target),
            Some(GenerationStage::InitializeLight)
        );
        drop(initialized_light);
        drop(light);
        session.queue_loaded_chunk(saved_pos, chunk_world(saved_pos));
        assert!(assembled.observed.is_current(&streamer, &session));
        assert!(!assembled.is_current(&streamer, &session));
        let observed = assembled.observed.clone();
        let (sender, result) = mpsc::channel();
        sender
            .send(MissingGenerationFeatureResult::Completed(
                FeaturedMissingGeneration {
                    state: assembled,
                    position: target,
                    placements: vec![true],
                },
            ))
            .map_err(|_| anyhow::anyhow!("test result receiver disappeared"))?;
        let mut stale_features = MissingGenerationFeatureWorker {
            observed,
            cancelled: Arc::new(AtomicBool::new(false)),
            result,
            finished: false,
        };
        assert!(stale_features.try_result(&streamer, &session).is_err());
        drop(stale_features);
        drop(sender);
        drop(retried);
        drop(features);
        drop(assembly);
        drop(terrain);
        drop(biome);
        drop(prepare);
        drop(capture);
        drop(streamer);
        drop(guard);
        wait_for_world_unlock(world.path());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn streamer_retains_the_world_lock_until_it_stops() {
        let (world, reader) = locked_world_fixture();
        let streamer =
            ChunkStreamer::start(reader, BTreeMap::new(), 1, BTreeSet::new(), None).unwrap();
        assert!(native_persistence::save::WorldWriteGuard::acquire(world.path()).is_err());
        drop(streamer);
        wait_for_world_unlock(world.path());
    }

    #[cfg(windows)]
    #[test]
    fn closing_does_not_release_the_lock_while_a_background_read_is_running() {
        let (world, reader) = locked_world_fixture();
        let guard = reader.session_guard().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |_| {
            let _hold_reader = &reader;
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(None)
        })
        .unwrap();
        streamer._world_guard = Some(guard);
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(ChunkPos { x: 0, z: 0 }),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        streamer.service(&mut session).unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(streamer);
        assert!(native_persistence::save::WorldWriteGuard::acquire(world.path()).is_err());
        release_tx.send(()).unwrap();
        wait_for_world_unlock(world.path());
    }

    #[cfg(windows)]
    #[test]
    fn stopped_reader_does_not_unlock_a_still_active_session() {
        let (world, reader) = locked_world_fixture();
        let guard = reader.session_guard().unwrap();
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |_| {
            let _hold_reader = &reader;
            panic!("simulated reader failure");
        })
        .unwrap();
        streamer._world_guard = Some(guard);
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(ChunkPos { x: 0, z: 0 }),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while streamer.service(&mut session).is_ok() {
            assert!(Instant::now() < deadline, "reader failure was not detected");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(native_persistence::save::WorldWriteGuard::acquire(world.path()).is_err());
        drop(streamer);
        wait_for_world_unlock(world.path());
    }

    #[cfg(windows)]
    #[test]
    fn writer_invalidates_queued_results_and_retries_missing_chunks() {
        let (_world, reader) = locked_world_fixture();
        let guard = reader.session_guard().unwrap();
        let stamp = guard.read_stamp().unwrap();
        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let missing = ChunkPos { x: 0, z: 1 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.queue_streamed_chunk(
            target,
            Some(chunk_world(target)),
            Some(SavedEntityData::Empty),
            Some(SavedPoiData::Missing),
            None,
            Some(stamp.clone()),
        );
        session.queue_streamed_chunk(missing, None, None, None, None, Some(stamp));
        let mut streamer =
            ChunkStreamer::with_entity_source(1, BTreeSet::from([target]), move |pos, _| {
                Ok((pos == target).then(|| ChunkPayload {
                    world: Some(chunk_world(pos)),
                    entities: SavedEntityData::Empty,
                    poi: SavedPoiData::Missing,
                    heightmaps: None,
                }))
            })
            .unwrap();
        streamer.observed_epoch = Some(guard.read_stamp().unwrap().epoch());
        streamer._world_guard = Some(guard.clone());
        drop(guard.acquire_write().unwrap());
        session.update(Duration::from_millis(50));
        assert!(!session.has_resident_or_parked_chunk(target));
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .missing_chunks
                .contains(&missing)
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(target) {
                break;
            }
            assert!(Instant::now() < deadline, "stale chunk was not retried");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(
            session.saved_entity_chunk(target),
            Some(SavedEntityData::Empty)
        ));
        assert!(matches!(
            session.saved_poi_chunk(target),
            Some(SavedPoiData::Missing)
        ));
    }

    #[test]
    fn retries_unavailable_entities_or_poi_for_a_resident_chunk() {
        for retry_poi in [false, true] {
            let home = ChunkPos { x: 0, z: 0 };
            let player = PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                chunk_world(home),
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            session
                .set_initial_entity_chunk(
                    home,
                    if retry_poi {
                        SavedEntityData::Empty
                    } else {
                        SavedEntityData::Unavailable
                    },
                )
                .unwrap();
            session
                .set_initial_poi_chunk(
                    home,
                    if retry_poi {
                        SavedPoiData::Unavailable
                    } else {
                        SavedPoiData::Missing
                    },
                )
                .unwrap();
            let mut streamer =
                ChunkStreamer::with_entity_source(1, BTreeSet::new(), move |pos, entities_only| {
                    if pos == home {
                        assert!(entities_only);
                    }
                    Ok((pos == home).then_some(ChunkPayload {
                        world: None,
                        entities: SavedEntityData::Empty,
                        poi: SavedPoiData::Missing,
                        heightmaps: None,
                    }))
                })
                .unwrap();
            streamer.service(&mut session).unwrap();
            assert!(streamer.entity_retry.contains_key(&home));
            streamer.entity_retry.get_mut(&home).unwrap().0 = Instant::now();
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                if matches!(
                    session.saved_entity_chunk(home),
                    Some(SavedEntityData::Empty)
                ) && matches!(session.saved_poi_chunk(home), Some(SavedPoiData::Missing))
                {
                    break;
                }
                assert!(Instant::now() < deadline, "entity retry did not complete");
                thread::sleep(Duration::from_millis(2));
            }
            streamer.service(&mut session).unwrap();
            assert!(!streamer.entity_retry.contains_key(&home));
        }
    }

    #[test]
    fn transient_terrain_errors_retry_with_backoff_and_recover() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let missing: BTreeSet<_> = targets(home, 1)
            .into_iter()
            .filter(|&pos| pos != home && pos != target)
            .collect();
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker_attempts = Arc::clone(&attempts);
        let mut streamer = ChunkStreamer::with_source(1, missing, move |pos| {
            assert_eq!(pos, target);
            if worker_attempts.fetch_add(1, AtomicOrdering::SeqCst) < 2 {
                anyhow::bail!("temporary read error")
            }
            Ok(Some(chunk_world(pos)))
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        for expected_attempt in 0..=1 {
            loop {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                if streamer
                    .failed
                    .get(&target)
                    .is_some_and(|(_, n)| *n == expected_attempt)
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "terrain failure was not recorded"
                );
                thread::sleep(Duration::from_millis(2));
            }
            assert!(!streamer.missing.contains(&target));
            assert!(!session.has_resident_or_parked_chunk(target));
            assert!(streamer.failed[&target].0 > Instant::now());
            streamer.failed.get_mut(&target).unwrap().0 = Instant::now();
        }
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(target) {
                break;
            }
            assert!(Instant::now() < deadline, "terrain retry did not recover");
            thread::sleep(Duration::from_millis(2));
        }
        streamer.service(&mut session).unwrap();
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 3);
        assert!(!streamer.failed.contains_key(&target));
        assert!(!streamer.missing.contains(&target));
    }

    #[test]
    fn rejected_entity_and_poi_attachments_retry_after_the_tick() {
        use native_persistence::{
            nbt::{NamedTag, Tag},
            world::{SavedEntityChunk, SavedPoiChunk},
        };
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let missing = targets(home, 1)
            .into_iter()
            .filter(|&pos| pos != home && pos != target)
            .collect();
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker_attempts = Arc::clone(&attempts);
        let mut streamer =
            ChunkStreamer::with_entity_source(1, missing, move |pos, entities_only| {
                assert_eq!(pos, target);
                let attempt = worker_attempts.fetch_add(1, AtomicOrdering::SeqCst);
                if attempt == 0 {
                    assert!(!entities_only);
                    let document = Arc::new(NamedTag {
                        name: "".into(),
                        value: Tag::Compound(vec![]),
                    });
                    let wrong = SavedChunkPos { x: 9, z: 9 };
                    Ok(Some(ChunkPayload {
                        world: Some(chunk_world(target)),
                        entities: SavedEntityData::Present(Arc::new(SavedEntityChunk {
                            position: wrong,
                            document: Arc::clone(&document),
                        })),
                        poi: SavedPoiData::Present(Arc::new(SavedPoiChunk {
                            position: wrong,
                            document,
                            sections: BTreeMap::new(),
                        })),
                        heightmaps: None,
                    }))
                } else {
                    assert!(entities_only);
                    Ok(Some(ChunkPayload {
                        world: None,
                        entities: SavedEntityData::Empty,
                        poi: SavedPoiData::Missing,
                        heightmaps: None,
                    }))
                }
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !streamer.awaiting_attachment.contains(&target) {
            streamer.service(&mut session).unwrap();
            assert!(Instant::now() < deadline, "initial read did not finish");
            thread::sleep(Duration::from_millis(2));
        }
        // Repeated render frames must not start another read before the tick.
        for _ in 0..5 {
            streamer.service(&mut session).unwrap();
        }
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 1);
        session.update(Duration::from_millis(50));
        streamer.service(&mut session).unwrap();
        assert!(session.has_resident_or_parked_chunk(target));
        assert!(matches!(
            session.saved_entity_chunk(target),
            Some(SavedEntityData::Unavailable)
        ));
        assert!(streamer.entity_retry.contains_key(&target));
        streamer.entity_retry.get_mut(&target).unwrap().0 = Instant::now();
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if matches!(
                session.saved_entity_chunk(target),
                Some(SavedEntityData::Empty)
            ) && matches!(session.saved_poi_chunk(target), Some(SavedPoiData::Missing))
            {
                streamer.service(&mut session).unwrap();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "attachment retry did not recover"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 2);
        assert!(!streamer.entity_retry.contains_key(&target));
    }

    #[test]
    fn rejected_terrain_attachment_retries_without_marking_the_chunk_missing() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let missing = targets(home, 1)
            .into_iter()
            .filter(|&pos| pos != home && pos != target)
            .collect();
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker_attempts = Arc::clone(&attempts);
        let mut streamer = ChunkStreamer::with_source(1, missing, move |pos| {
            assert_eq!(pos, target);
            if worker_attempts.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                Ok(Some(World::new("minecraft:the_nether")))
            } else {
                Ok(Some(chunk_world(target)))
            }
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !streamer.failed.contains_key(&target) {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            assert!(
                Instant::now() < deadline,
                "terrain rejection was not recorded"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!streamer.missing.contains(&target));
        assert!(!session.has_resident_or_parked_chunk(target));
        streamer.failed.get_mut(&target).unwrap().0 = Instant::now();
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if session.has_resident_or_parked_chunk(target) {
                streamer.service(&mut session).unwrap();
                break;
            }
            assert!(
                Instant::now() < deadline,
                "terrain attachment did not recover"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 2);
        assert!(!streamer.failed.contains_key(&target));
        assert!(!streamer.missing.contains(&target));
    }

    #[test]
    fn entity_only_failures_do_not_mark_resident_terrain_missing() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let home = ChunkPos { x: 0, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session
            .set_initial_entity_chunk(home, SavedEntityData::Unavailable)
            .unwrap();
        session
            .set_initial_poi_chunk(home, SavedPoiData::Missing)
            .unwrap();
        let missing: BTreeSet<_> = targets(home, 1)
            .into_iter()
            .filter(|&pos| pos != home)
            .collect();
        let attempts = Arc::new(AtomicUsize::new(0));
        let worker_attempts = Arc::clone(&attempts);
        let mut streamer =
            ChunkStreamer::with_entity_source(1, missing, move |pos, entities_only| {
                assert_eq!(pos, home);
                assert!(entities_only);
                match worker_attempts.fetch_add(1, AtomicOrdering::SeqCst) {
                    0 => anyhow::bail!("temporary entity read failure"),
                    1 => Ok(None),
                    _ => Ok(Some(ChunkPayload {
                        world: None,
                        entities: SavedEntityData::Empty,
                        poi: SavedPoiData::Missing,
                        heightmaps: None,
                    })),
                }
            })
            .unwrap();
        streamer.service(&mut session).unwrap();
        // Another loader can supply terrain while an old failure is pending.
        streamer.failed.insert(home, (Instant::now(), 0));
        streamer.service(&mut session).unwrap();
        assert!(!streamer.failed.contains_key(&home));
        let deadline = Instant::now() + Duration::from_secs(5);
        for expected_attempt in 1..=2 {
            streamer.entity_retry.get_mut(&home).unwrap().0 = Instant::now();
            loop {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                if streamer
                    .entity_retry
                    .get(&home)
                    .is_some_and(|(_, n)| *n == expected_attempt)
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "entity retry failure was not recorded"
                );
                thread::sleep(Duration::from_millis(2));
            }
            assert!(!streamer.missing.contains(&home));
            assert!(!streamer.failed.contains_key(&home));
            assert!(session.has_resident_or_parked_chunk(home));
        }
        streamer.entity_retry.get_mut(&home).unwrap().0 = Instant::now();
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            if matches!(
                session.saved_entity_chunk(home),
                Some(SavedEntityData::Empty)
            ) {
                break;
            }
            assert!(Instant::now() < deadline, "entity retry did not recover");
            thread::sleep(Duration::from_millis(2));
        }
        streamer.service(&mut session).unwrap();
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 3);
        assert!(!streamer.entity_retry.contains_key(&home));
    }

    #[test]
    fn obsolete_missing_and_error_responses_do_not_poison_future_loads() {
        let home = ChunkPos { x: 0, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
        let (sender, receiver) = mpsc::channel();
        streamer.responses = receiver;
        streamer.center = Some(home);
        let missing = ChunkPos { x: 4, z: 0 };
        let failed = ChunkPos { x: 5, z: 0 };
        streamer.pending.extend([missing, failed]);
        sender
            .send(Response {
                pos: missing,
                result: Ok(None),
                stale: false,
                entities_only: false,
                priority_required: false,
                stamp: None,
            })
            .unwrap();
        sender
            .send(Response {
                pos: failed,
                result: Err("transient".into()),
                stale: false,
                entities_only: false,
                priority_required: false,
                stamp: None,
            })
            .unwrap();
        streamer.service(&mut session).unwrap();
        assert!(!streamer.missing.contains(&missing));
        assert!(!streamer.failed.contains_key(&failed));
        assert!(!streamer.pending.contains(&missing));
        assert!(!streamer.pending.contains(&failed));
    }

    #[test]
    fn absent_or_failed_read_does_not_hide_a_concurrently_delivered_chunk() {
        for (already_attached, sidecars_known, failed_read) in [
            (false, true, false),
            (true, true, false),
            (false, false, false),
            (true, false, false),
            (false, true, true),
            (true, true, true),
            (false, false, true),
            (true, false, true),
        ] {
            let home = ChunkPos { x: 0, z: 0 };
            let target = ChunkPos { x: 1, z: 0 };
            let player = PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                chunk_world(home),
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            if sidecars_known {
                session.queue_loaded_chunk_with_poi(
                    target,
                    chunk_world(target),
                    SavedEntityData::Empty,
                    Some(SavedPoiData::Missing),
                    None,
                );
            } else {
                session.queue_loaded_chunk(target, chunk_world(target));
            }
            if already_attached {
                session.update(Duration::from_millis(50));
                assert!(session.has_resident_or_parked_chunk(target));
            }

            let mut streamer =
                ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
            let (response_tx, responses) = mpsc::channel();
            let (requests, request_rx) = mpsc::sync_channel(8);
            streamer.responses = responses;
            streamer.requests = Some(requests);
            streamer.center = Some(home);
            streamer.targets = vec![target];
            streamer.pending.insert(target);
            response_tx
                .send(Response {
                    pos: target,
                    result: if failed_read {
                        Err("temporary read failure".into())
                    } else {
                        Ok(None)
                    },
                    stale: false,
                    entities_only: false,
                    priority_required: false,
                    stamp: None,
                })
                .unwrap();

            streamer.service(&mut session).unwrap();
            assert!(
                !streamer.missing.contains(&target),
                "delivered chunk was cached as absent"
            );
            assert!(
                !streamer.entity_retry.contains_key(&target),
                "sidecars must not be inferred from an absent terrain read"
            );
            session.update(Duration::from_millis(50));
            assert!(session.has_resident_or_parked_chunk(target));
            streamer.service(&mut session).unwrap();
            assert!(!streamer.failed.contains_key(&target));
            assert!(
                request_rx.try_recv().is_err(),
                "resident terrain should not be re-read"
            );
            if sidecars_known {
                assert!(matches!(
                    session.saved_entity_chunk(target),
                    Some(SavedEntityData::Empty)
                ));
                assert!(matches!(
                    session.saved_poi_chunk(target),
                    Some(SavedPoiData::Missing)
                ));
            } else {
                assert!(matches!(
                    session.saved_entity_chunk(target),
                    Some(SavedEntityData::Unavailable)
                ));
            }
        }
    }

    #[test]
    fn absent_or_failed_read_retries_if_competing_chunk_is_rejected() {
        for failed_read in [false, true] {
            let home = ChunkPos { x: 0, z: 0 };
            let target = ChunkPos { x: 1, z: 0 };
            let player = PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                chunk_world(home),
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            session.queue_loaded_chunk(target, World::new("minecraft:the_nether"));
            let mut streamer =
                ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
            let (response_tx, responses) = mpsc::channel();
            let (requests, request_rx) = mpsc::sync_channel(8);
            streamer.responses = responses;
            streamer.requests = Some(requests);
            streamer.center = Some(home);
            streamer.targets = vec![target];
            streamer.pending.insert(target);
            response_tx
                .send(Response {
                    pos: target,
                    result: if failed_read {
                        Err("temporary read failure".into())
                    } else {
                        Ok(None)
                    },
                    stale: false,
                    entities_only: false,
                    priority_required: false,
                    stamp: None,
                })
                .unwrap();
            streamer.service(&mut session).unwrap();
            if failed_read {
                assert!(streamer.failed.contains_key(&target));
            } else {
                assert!(streamer.awaiting_competing_attachment.contains(&target));
            }
            assert!(request_rx.try_recv().is_err());
            session.update(Duration::from_millis(50));
            assert!(!session.has_chunk_or_pending(target));
            if failed_read {
                streamer.failed.get_mut(&target).unwrap().0 = Instant::now();
            }
            streamer.service(&mut session).unwrap();
            let request = request_rx
                .try_recv()
                .expect("rejected terrain was not retried");
            assert_eq!(request.pos, target);
            assert!(!request.entities_only);
            assert!(!streamer.missing.contains(&target));
        }
    }

    #[test]
    fn competing_attachment_waits_for_sidecars_before_retrying_terrain() {
        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let other = ChunkPos { x: -1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.queue_loaded_chunk(target, World::new("minecraft:the_nether"));
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
        let (response_tx, responses) = mpsc::channel();
        let (requests, request_rx) = mpsc::sync_channel(8);
        streamer.responses = responses;
        streamer.requests = Some(requests);
        streamer.center = Some(home);
        streamer.targets = vec![target];
        streamer.pending.insert(target);
        response_tx
            .send(Response {
                pos: target,
                result: Ok(None),
                stale: false,
                entities_only: false,
                priority_required: false,
                stamp: None,
            })
            .unwrap();
        streamer.service(&mut session).unwrap();
        assert!(streamer.awaiting_competing_attachment.contains(&target));
        assert!(request_rx.try_recv().is_err());

        // The competing terrain is rejected, but a separate sidecar is still
        // awaiting the next tick. An unrelated read can trigger a window scan.
        session.update(Duration::from_millis(50));
        assert!(!session.has_chunk_or_pending(target));
        session.queue_entity_chunk(target, SavedEntityData::Empty);
        streamer.pending.insert(other);
        response_tx
            .send(Response {
                pos: other,
                result: Ok(None),
                stale: false,
                entities_only: false,
                priority_required: false,
                stamp: None,
            })
            .unwrap();
        streamer.service(&mut session).unwrap();
        assert!(streamer.awaiting_competing_attachment.contains(&target));
        assert!(
            request_rx.try_recv().is_err(),
            "terrain was requested while the competing sidecar was pending"
        );

        session.update(Duration::from_millis(50));
        streamer.service(&mut session).unwrap();
        let request = request_rx.try_recv().expect("terrain was not retried");
        assert_eq!(request.pos, target);
        assert!(!request.entities_only);
    }

    #[cfg(windows)]
    #[test]
    fn holder_dependency_waits_for_competing_sidecars_before_retry() {
        let (_world, reader) = locked_world_fixture();
        let guard = reader.session_guard().unwrap();
        let stamp = guard.read_stamp().unwrap();
        let dimension = native_persistence::world::DimensionId::parse("overworld").unwrap();
        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 3, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.bind_saved_world_session(guard).unwrap();
        session
            .set_holder_dependencies(&stamp, &dimension, Arc::new(BTreeSet::from([target])))
            .unwrap();
        session.queue_loaded_chunk(target, World::new("minecraft:the_nether"));
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), |_| Ok(None)).unwrap();
        let (response_tx, responses) = mpsc::channel();
        let (requests, request_rx) = mpsc::sync_channel(8);
        streamer.responses = responses;
        streamer.requests = Some(requests);
        streamer.center = Some(home);
        streamer.targets.clear();
        streamer.pending.insert(target);
        response_tx
            .send(Response {
                pos: target,
                result: Ok(None),
                stale: false,
                entities_only: false,
                priority_required: false,
                stamp: None,
            })
            .unwrap();
        streamer.service(&mut session).unwrap();
        assert!(streamer.awaiting_competing_attachment.contains(&target));
        assert!(request_rx.try_recv().is_err());

        session.update(Duration::from_millis(50));
        assert!(!session.has_chunk_or_pending(target));
        session.queue_entity_chunk(target, SavedEntityData::Empty);
        streamer.service(&mut session).unwrap();
        assert!(streamer.awaiting_competing_attachment.contains(&target));
        assert!(request_rx.try_recv().is_err());

        session.update(Duration::from_millis(50));
        streamer.service(&mut session).unwrap();
        let request = request_rx
            .try_recv()
            .expect("holder terrain was not retried");
        assert_eq!(request.pos, target);
        assert!(!request.entities_only);
        assert!(request.priority_required);
    }

    #[test]
    fn streamer_reloads_released_tick_terrain_without_duplicating_ticks() {
        use native_persistence::nbt::{self, NamedTag, Tag, TagType};
        use native_world::loaded::{
            SavedBlockEntities, SavedBlockTick, SavedChunkActivation, SavedFluidTick,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 1, z: 0 };
        let tick_position = [target.x * 16 + 1, 2, target.z * 16 + 1];
        let tick = |id: &str| {
            Tag::Compound(vec![
                ("i".into(), Tag::String(id.into())),
                ("x".into(), Tag::Int(tick_position[0])),
                ("y".into(), Tag::Int(tick_position[1])),
                ("z".into(), Tag::Int(tick_position[2])),
                ("t".into(), Tag::Int(10_000)),
                ("p".into(), Tag::Int(0)),
            ])
        };
        let list = |value| Tag::List {
            element_type: TagType::Compound,
            values: vec![value],
        };
        let activation = nbt::write(&NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("block_ticks".into(), list(tick("minecraft:sand"))),
                ("fluid_ticks".into(), list(tick("minecraft:water"))),
            ]),
        })
        .unwrap();
        let mut source = chunk_world(target);
        source.remember_saved_chunk_source_with_activation(
            target,
            [23; 32],
            SavedChunkActivation::Encoded(activation.into()),
        );
        source
            .saved_block_entities
            .insert(target, SavedBlockEntities::Empty);
        source.saved_block_ticks.insert(
            target,
            vec![SavedBlockTick {
                block: "minecraft:sand".into(),
                position: tick_position,
                delay: 10_000,
                priority: 0,
            }],
        );
        source.saved_fluid_ticks.insert(
            target,
            vec![SavedFluidTick {
                fluid: "minecraft:water".into(),
                position: tick_position,
                delay: 10_000,
                priority: 0,
            }],
        );
        let mut world = chunk_world(home);
        world.remember_saved_chunk_source_with_activation(
            home,
            [17; 32],
            SavedChunkActivation::Empty,
        );
        world
            .saved_block_entities
            .insert(home, SavedBlockEntities::Empty);
        world.import_chunk(&source, target).unwrap();
        let mut session = LoadedSession::new(
            world,
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            },
        )
        .unwrap();
        // This fixture tests scheduled tick reloads and has no weather heightmaps.
        session.set_random_tick_speed(0);
        for pos in [home, target] {
            session
                .set_initial_entity_chunk(pos, SavedEntityData::Empty)
                .unwrap();
            session
                .set_initial_poi_chunk(pos, SavedPoiData::Missing)
                .unwrap();
        }
        session.require_saved_chunk_sources().unwrap();
        session.set_initial_game_time(100).unwrap();
        assert_eq!(
            session.install_saved_tick_orders(&[home, target]).unwrap(),
            (true, true)
        );
        session.update(Duration::from_millis(50));
        session.queue_chunk_window(ChunkPos { x: 50, z: 0 }, 0);
        session.update(Duration::from_millis(50));
        assert!(!session.has_resident_or_parked_chunk(target));
        let before_blocks = session.draft_block_ticks(target).unwrap();
        let before_fluids = session.draft_fluid_ticks(target).unwrap();
        assert_eq!(before_blocks.len(), 1);
        assert_eq!(before_fluids.len(), 1);

        let reads = Arc::new(AtomicUsize::new(0));
        let reader_count = Arc::clone(&reads);
        let mut streamer = ChunkStreamer::with_entity_source(1, BTreeSet::new(), move |pos, _| {
            if pos != target {
                return Ok(None);
            }
            reader_count.fetch_add(1, Ordering::SeqCst);
            Ok(Some(ChunkPayload {
                world: Some(source.clone()),
                entities: SavedEntityData::Empty,
                poi: SavedPoiData::Missing,
                heightmaps: None,
            }))
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut elapsed_ticks = 0;
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            elapsed_ticks += 1;
            if session.has_resident_or_parked_chunk(target) {
                break;
            }
            assert!(Instant::now() < deadline, "released chunk was not reloaded");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(reads.load(Ordering::SeqCst) >= 1);
        let after_blocks = session.draft_block_ticks(target).unwrap();
        let after_fluids = session.draft_fluid_ticks(target).unwrap();
        assert_eq!(after_blocks.len(), 1);
        assert_eq!(after_fluids.len(), 1);
        assert_eq!(after_blocks[0].position, tick_position);
        assert_eq!(after_fluids[0].position, tick_position);
        assert_eq!(
            after_blocks[0].delay,
            before_blocks[0].delay - elapsed_ticks
        );
        assert_eq!(
            after_fluids[0].delay,
            before_fluids[0].delay - elapsed_ticks
        );
    }

    pub(super) fn chunk_world(pos: ChunkPos) -> World {
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(BlockState {
            name: "minecraft:air".into(),
            properties: BTreeMap::new(),
        });
        let stone = world.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let mut blocks = Box::new([air; BLOCK_COUNT]);
        for z in 0..16 {
            for x in 0..16 {
                blocks[x + z * 16] = stone;
            }
        }
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                block_light_correct: false,
                position: pos,
                status: Some("minecraft:full".into()),
                sections: BTreeMap::from([(
                    0,
                    Arc::new(Section {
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

    fn lit_chunk_world(pos: ChunkPos) -> World {
        use native_world::loaded::LIGHT_BYTES;
        let mut world = chunk_world(pos);
        let air = world
            .states()
            .find_map(|(id, state)| (state.name == "minecraft:air").then_some(id))
            .unwrap();
        let chunk = Arc::make_mut(world.chunks.get_mut(&pos).unwrap());
        chunk.block_light_correct = true;
        for y in -1..=2 {
            let section = chunk.sections.entry(y).or_insert_with(|| {
                Arc::new(Section {
                    blocks: (0..=1).contains(&y).then(|| Box::new([air; BLOCK_COUNT])),
                    biomes: None,
                    block_light: None,
                    sky_light: None,
                })
            });
            let section = Arc::make_mut(section);
            section.block_light = Some(Box::new([0; LIGHT_BYTES]));
            section.sky_light = Some(Box::new([0xff; LIGHT_BYTES]));
        }
        world
    }

    #[test]
    fn requests_outside_chunk_needed_by_live_sky_light() {
        use native_world::loaded::SavedFluidTick;
        for exists in [true, false] {
            let source_chunk = ChunkPos { x: 1, z: 0 };
            let target = ChunkPos { x: 2, z: -1 };
            let mut world = World::new("minecraft:overworld");
            for x in -1..=1 {
                for z in -1..=1 {
                    let pos = ChunkPos { x, z };
                    assert!(world.import_chunk(&lit_chunk_world(pos), pos).unwrap());
                }
            }
            let water = world.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            });
            let stone = world.intern_state(BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            });
            world.set_block_id(28, 3, 8, water).unwrap();
            for (x, y, z) in [
                (28, 2, 8),
                (29, 2, 8),
                (27, 3, 8),
                (28, 3, 7),
                (28, 3, 9),
                (30, 3, 8),
                (29, 3, 7),
                (29, 3, 9),
            ] {
                world.set_block_id(x, y, z, stone).unwrap();
            }
            world.saved_fluid_ticks.insert(
                source_chunk,
                vec![SavedFluidTick {
                    fluid: "minecraft:water".into(),
                    position: [28, 3, 8],
                    delay: 0,
                    priority: 0,
                }],
            );
            let player = PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                world,
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            session.set_has_skylight(true).unwrap();
            session.set_random_tick_speed(0);
            let (sent, received) = mpsc::channel();
            let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |pos| {
                sent.send(pos).unwrap();
                Ok((pos == target && exists).then(|| lit_chunk_world(pos)))
            })
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut requests = 0;
            let mut observed = BTreeSet::new();
            loop {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                for pos in received.try_iter() {
                    requests += usize::from(pos == target);
                    observed.insert(pos);
                }
                if requests > 0
                    && ((exists && session.has_resident_or_parked_chunk(target))
                        || (!exists && streamer.missing.contains(&target)))
                {
                    break;
                }
                if Instant::now() >= deadline {
                    let snapshot = session.snapshot();
                    let loaded = snapshot.world.loaded().unwrap();
                    panic!(
                        "sky-light dependency was not read: exists={exists}, requests={requests}, observed={observed:?}, missing={:?}, priority={:?}, shapes={:?}, water={:?}",
                        session.missing_sky_chunks(),
                        streamer.light_required,
                        session.required_shape_update_chunks(),
                        loaded.block(29, 3, 8)
                    );
                }
                thread::sleep(Duration::from_millis(2));
            }
            assert!(!session.required_shape_update_chunks().contains(&target));
            assert!(
                !session
                    .snapshot()
                    .world
                    .loaded()
                    .unwrap()
                    .chunks
                    .contains_key(&target)
            );
            if exists {
                loop {
                    streamer.service(&mut session).unwrap();
                    session.update(Duration::from_millis(50));
                    for pos in received.try_iter() {
                        requests += usize::from(pos == target);
                        observed.insert(pos);
                    }
                    if observed.iter().any(|pos| *pos != target) {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "light work did not advance to another missing neighbor"
                    );
                    thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(requests, 1, "loaded light dependency was requested again");
            } else {
                for _ in 0..10 {
                    streamer.service(&mut session).unwrap();
                    session.update(Duration::from_millis(50));
                    requests += received.try_iter().filter(|pos| *pos == target).count();
                }
                assert_eq!(
                    requests, 1,
                    "missing sky dependency was requested repeatedly"
                );
            }
        }
    }

    #[test]
    fn requests_outside_chunk_needed_by_live_shape_update() {
        use native_world::loaded::SavedFluidTick;
        for exists in [true, false] {
            let home = ChunkPos { x: 0, z: 0 };
            let source_chunk = ChunkPos { x: 1, z: 0 };
            let target = ChunkPos { x: 2, z: 0 };
            let mut source = chunk_world(source_chunk);
            let water = source.intern_state(BlockState {
                name: "minecraft:water".into(),
                properties: BTreeMap::from([("level".into(), "0".into())]),
            });
            let stone = source.intern_state(BlockState {
                name: "minecraft:stone".into(),
                properties: BTreeMap::new(),
            });
            source.set_block_id(30, 3, 8, water).unwrap();
            for (x, y, z) in [(30, 2, 8), (31, 2, 8), (29, 3, 8), (30, 3, 7), (30, 3, 9)] {
                source.set_block_id(x, y, z, stone).unwrap();
            }
            source.saved_fluid_ticks.insert(
                source_chunk,
                vec![SavedFluidTick {
                    fluid: "minecraft:water".into(),
                    position: [30, 3, 8],
                    delay: 0,
                    priority: 0,
                }],
            );
            let mut world = chunk_world(home);
            assert!(world.import_chunk(&source, source_chunk).unwrap());
            let player = PlayerState {
                position: Vec3::new(8.5, 1.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                world,
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            let missing = targets(home, 1)
                .into_iter()
                .filter(|pos| *pos != home && *pos != source_chunk)
                .collect();
            let (sent, received) = mpsc::channel();
            let mut streamer = ChunkStreamer::with_source(1, missing, move |pos| {
                sent.send(pos).unwrap();
                Ok((pos == target && exists).then(|| chunk_world(pos)))
            })
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requests = 0;
            loop {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                requests += received.try_iter().filter(|pos| *pos == target).count();
                if requests > 0
                    && ((exists && session.pending_lichen_update_chunks().next().is_none())
                        || (!exists && streamer.missing.contains(&target)))
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "outside chunk was not read and applied"
                );
                thread::sleep(Duration::from_millis(2));
            }
            if !exists {
                for _ in 0..10 {
                    streamer.service(&mut session).unwrap();
                    session.update(Duration::from_millis(50));
                    requests += received.try_iter().filter(|pos| *pos == target).count();
                }
                assert_eq!(requests, 1, "missing target was requested repeatedly");
                assert!(
                    session
                        .pending_lichen_update_chunks()
                        .any(|pos| pos == target)
                );
            }
            assert!(requests > 0);
            assert!(
                !session
                    .snapshot()
                    .world
                    .loaded()
                    .unwrap()
                    .chunks
                    .contains_key(&target)
            );
        }
    }

    #[test]
    fn requests_outside_chunk_needed_by_a_stair_update() {
        use native_world::loaded::SavedFluidTick;
        let home = ChunkPos { x: 0, z: 0 };
        let source_chunk = ChunkPos { x: 1, z: 0 };
        let target = ChunkPos { x: 2, z: 0 };
        let mut source = chunk_world(source_chunk);
        let water = source.intern_state(BlockState {
            name: "minecraft:water".into(),
            properties: BTreeMap::from([("level".into(), "4".into())]),
        });
        let stone = source.intern_state(BlockState {
            name: "minecraft:stone".into(),
            properties: BTreeMap::new(),
        });
        let stair = source.intern_state(BlockState {
            name: "minecraft:oak_stairs".into(),
            properties: [
                ("facing", "east"),
                ("half", "bottom"),
                ("shape", "inner_right"),
                ("waterlogged", "false"),
            ]
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect(),
        });
        source.set_block_id(30, 3, 8, water).unwrap();
        source.set_block_id(31, 3, 8, stair).unwrap();
        for (x, y, z) in [(30, 2, 8), (29, 3, 8), (30, 3, 7), (30, 3, 9)] {
            source.set_block_id(x, y, z, stone).unwrap();
        }
        source.saved_fluid_ticks.insert(
            source_chunk,
            vec![SavedFluidTick {
                fluid: "minecraft:flowing_water".into(),
                position: [30, 3, 8],
                delay: 0,
                priority: 0,
            }],
        );
        let mut world = chunk_world(home);
        assert!(world.import_chunk(&source, source_chunk).unwrap());
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            world,
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        session.set_vanilla_block_ids(Arc::new(
            [
                "minecraft:air",
                "minecraft:stone",
                "minecraft:oak_stairs",
                "minecraft:water",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ));
        let missing = targets(home, 1)
            .into_iter()
            .filter(|pos| *pos != home && *pos != source_chunk)
            .collect();
        let (sent, received) = mpsc::channel();
        let mut streamer = ChunkStreamer::with_source(1, missing, move |pos| {
            sent.send(pos).unwrap();
            Ok((pos == target).then(|| chunk_world(pos)))
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requested = false;
        loop {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            requested |= received.try_iter().any(|pos| pos == target);
            if requested && session.required_shape_update_chunks().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "stair neighbor was not read and applied"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let snapshot = session.snapshot();
        let world = snapshot.world.loaded().unwrap();
        assert_eq!(
            world.block(31, 3, 8).unwrap().properties["shape"],
            "straight"
        );
        assert!(!world.chunks.contains_key(&target));
    }

    #[test]
    fn changing_radius_without_moving_loads_and_unloads_chunks() {
        let home = ChunkPos { x: 0, z: 0 };
        let far = ChunkPos { x: 2, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |pos| {
            Ok((pos == far).then(|| chunk_world(pos)))
        })
        .unwrap();
        streamer.service(&mut session).unwrap();
        session.update(Duration::from_millis(50));
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&far)
        );
        streamer.set_radius(2);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session
            .snapshot()
            .world
            .loaded()
            .unwrap()
            .chunks
            .contains_key(&far)
        {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            assert!(
                Instant::now() < deadline,
                "expanded window did not load the distant chunk"
            );
            thread::sleep(Duration::from_millis(2));
        }
        streamer.set_radius(1);
        streamer.service(&mut session).unwrap();
        session.update(Duration::from_millis(50));
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&far)
        );
        streamer.set_radius(2);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session
            .snapshot()
            .world
            .loaded()
            .unwrap()
            .chunks
            .contains_key(&far)
        {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            assert!(
                Instant::now() < deadline,
                "expanded window did not reload the distant chunk"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn missing_cache_expires_outside_window_and_rechecks_on_return() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 2, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let worker_reads = Arc::clone(&reads);
        let mut streamer = ChunkStreamer::with_source(2, BTreeSet::new(), move |pos| {
            if pos == target && worker_reads.fetch_add(1, AtomicOrdering::SeqCst) > 0 {
                Ok(Some(chunk_world(pos)))
            } else {
                Ok(None)
            }
        })
        .unwrap();
        // Simulate negative cache entries accumulated during a long journey.
        streamer
            .missing
            .extend((-10_000..=10_000).map(|x| ChunkPos { x, z: 100 }));
        let deadline = Instant::now() + Duration::from_secs(8);
        while !streamer.missing.contains(&target) {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            assert!(Instant::now() < deadline, "first read did not finish");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(streamer.missing.len() <= 25);
        assert_eq!(reads.load(AtomicOrdering::SeqCst), 1);
        assert!(
            session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .missing_chunks
                .contains(&target)
        );

        streamer.set_radius(1);
        streamer.service(&mut session).unwrap();
        session.update(Duration::from_millis(50));
        assert!(!streamer.missing.contains(&target));
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .missing_chunks
                .contains(&target)
        );

        streamer.set_radius(2);
        while !session.has_resident_or_parked_chunk(target) {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            assert!(
                Instant::now() < deadline,
                "returned chunk was not rechecked"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(reads.load(AtomicOrdering::SeqCst), 2);
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .missing_chunks
                .contains(&target)
        );
    }

    #[test]
    fn incomplete_saved_chunk_is_not_missing_and_is_rechecked_after_leaving() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let home = ChunkPos { x: 0, z: 0 };
        let target = ChunkPos { x: 2, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .map_err(anyhow::Error::msg)?;
        let reads = Arc::new(AtomicUsize::new(0));
        let worker_reads = Arc::clone(&reads);
        let mut streamer = ChunkStreamer::with_source(2, BTreeSet::new(), move |position| {
            if position != target {
                return Ok(None);
            }
            if worker_reads.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                Err(IncompleteSavedTerrain.into())
            } else {
                Ok(Some(chunk_world(position)))
            }
        })?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !streamer.incomplete.contains(&target) {
            streamer.service(&mut session)?;
            session.update(Duration::from_millis(50));
            anyhow::ensure!(Instant::now() < deadline, "protochunk read timed out");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!streamer.missing.contains(&target));
        assert!(!session.has_resident_or_parked_chunk(target));
        for _ in 0..10 {
            streamer.service(&mut session)?;
            session.update(Duration::from_millis(50));
        }
        assert_eq!(reads.load(AtomicOrdering::SeqCst), 1);

        streamer.set_radius(1);
        streamer.service(&mut session)?;
        session.update(Duration::from_millis(50));
        assert!(!streamer.incomplete.contains(&target));
        streamer.set_radius(2);
        while !session.has_resident_or_parked_chunk(target) {
            streamer.service(&mut session)?;
            session.update(Duration::from_millis(50));
            anyhow::ensure!(Instant::now() < deadline, "returned chunk was not read");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(reads.load(AtomicOrdering::SeqCst), 2);
        Ok(())
    }

    #[test]
    fn settled_prefix_skips_completed_chunks_but_keeps_nearest_first_order() {
        let home = ChunkPos { x: 0, z: 0 };
        let player = PlayerState {
            position: Vec3::new(8.5, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let (reads_tx, reads_rx) = mpsc::channel();
        let (permit_tx, permit_rx) = mpsc::channel();
        let mut streamer =
            ChunkStreamer::with_entity_source(6, BTreeSet::new(), move |pos, entities_only| {
                assert!(!entities_only);
                permit_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                reads_tx.send(pos).unwrap();
                Ok(Some(ChunkPayload {
                    world: Some(chunk_world(pos)),
                    entities: SavedEntityData::Empty,
                    poi: SavedPoiData::Missing,
                    heightmaps: None,
                }))
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while session.snapshot().world.loaded().unwrap().chunks.len() < 169 {
            streamer.service(&mut session).unwrap();
            permit_tx.send(()).unwrap();
            session.update(Duration::from_millis(50));
            assert!(
                Instant::now() < deadline,
                "streamer did not fill the window"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let reads: Vec<_> = reads_rx.try_iter().collect();
        let expected: Vec<_> = targets(home, 6)
            .into_iter()
            .filter(|&pos| pos != home)
            .collect();
        assert_eq!(reads, expected, "request order changed");
        eprintln!(
            "skipped {} settled target checks",
            streamer.skipped_target_checks
        );
        assert!(
            streamer.skipped_target_checks > 1_000,
            "settled targets should not be rescanned on every response"
        );
        assert!(streamer.settled_prefix > 100);
    }

    #[test]
    fn delayed_neighbor_is_a_barrier_then_becomes_walkable() {
        let home = ChunkPos { x: 0, z: 0 };
        let neighbor = ChunkPos { x: 1, z: 0 };
        let player = PlayerState {
            position: Vec3::new(15.4, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            chunk_world(home),
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |pos| {
            if pos == neighbor {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(Some(chunk_world(pos)))
            } else {
                Ok(None)
            }
        })
        .unwrap();
        streamer.service(&mut session).unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        session.submit_command(PlayerCommand::Move {
            forward: 0.0,
            strafe: 1.0,
            jump: false,
        });
        for _ in 0..30 {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
        }
        assert!(session.snapshot().player.position.x <= 15.700_01);
        assert!(
            !session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&neighbor)
        );
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session
            .snapshot()
            .world
            .loaded()
            .unwrap()
            .chunks
            .contains_key(&neighbor)
            && Instant::now() < deadline
        {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            session
                .snapshot()
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&neighbor)
        );
        for _ in 0..15 {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
        }
        let snapshot = session.snapshot();
        assert!(snapshot.player.position.x + snapshot.origin.x as f32 > 16.0);
    }

    #[test]
    fn distant_respawn_waits_for_the_background_chunk_reader() {
        use native_persistence::world::{
            DimensionId, PlayerRespawnConfig, RespawnData, SavedWorldBorder,
        };
        use native_resources::{
            packs::{ResourceId, ResourceProvider},
            respawn_environment::RespawnEnvironmentRegistry,
            respawn_tags::RespawnBlockTags,
        };
        use native_session::loaded::SavedRespawnSupport;
        use native_world::loaded::BIOME_COUNT;

        struct Provider;
        impl ResourceProvider for Provider {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
                Ok(match path {
                    "data/minecraft/dimension_type/overworld.json" => {
                        Some(br#"{"attributes":{}}"#.to_vec())
                    }
                    "data/minecraft/worldgen/biome/plains.json" => {
                        Some(br#"{"attributes":{}}"#.to_vec())
                    }
                    _ => None,
                })
            }
            fn read_data_stack(&mut self, _: &str) -> Result<Vec<Vec<u8>>> {
                Ok(vec![br#"{"values":[]}"#.to_vec()])
            }
            fn list_data(&mut self, folder: &str) -> Result<Vec<ResourceId>> {
                Ok(match folder {
                    "worldgen/biome" => vec![ResourceId::parse("minecraft:plains")?],
                    "timeline" => vec![],
                    _ => unreachable!(),
                })
            }
        }
        for (immediate, edge) in [(false, false), (true, false), (false, true), (true, true)] {
            let home = ChunkPos { x: 0, z: 0 };
            let remote = ChunkPos {
                x: 1_000_000,
                z: -1_000_000,
            };
            let local = if edge { 15 } else { 8 };
            let spawn = IVec3::new(remote.x * 16 + local, 1, remote.z * 16 + local);
            let mut distant = chunk_world(remote);
            let bed = distant.intern_state(BlockState {
                name: "minecraft:red_bed".into(),
                properties: BTreeMap::from([
                    ("facing".into(), "north".into()),
                    ("part".into(), "head".into()),
                    ("occupied".into(), "false".into()),
                ]),
            });
            distant
                .set_block_id(spawn.x, spawn.y, spawn.z, bed)
                .unwrap();
            let biome = distant.intern_biome("minecraft:plains".into());
            let chunk = distant.chunks.get_mut(&remote).unwrap();
            Arc::make_mut(Arc::make_mut(chunk).sections.get_mut(&0).unwrap()).biomes =
                Some(Box::new([biome; BIOME_COUNT]));
            let player = PlayerState {
                position: Vec3::new(8.5, 20.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                chunk_world(home),
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            let ids = [
                "air",
                "stone",
                "grass_block",
                "dirt",
                "stone_bricks",
                "red_bed",
            ]
            .into_iter()
            .map(|id| format!("minecraft:{id}"))
            .collect();
            session
                .set_saved_respawn_support(SavedRespawnSupport {
                    config: PlayerRespawnConfig {
                        data: RespawnData {
                            dimension: DimensionId::parse("overworld").unwrap(),
                            position: spawn.to_array(),
                            yaw: 0.0,
                            pitch: 0.0,
                        },
                        forced: false,
                    },
                    environment: Arc::new(
                        RespawnEnvironmentRegistry::load(&mut Provider, "minecraft:overworld")
                            .unwrap(),
                    ),
                    tags: Arc::new(RespawnBlockTags::load(&mut Provider, ids).unwrap()),
                    border: SavedWorldBorder::default(),
                    max_health: 20.0,
                })
                .unwrap();
            session.set_player_vitals(native_session::survival::PlayerVitals {
                health: 1.0,
                ..Default::default()
            });
            session.set_death_rules(native_session::DeathRules {
                immediate_respawn: immediate,
                ..Default::default()
            });
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let mut streamer = ChunkStreamer::with_source(1, BTreeSet::new(), move |pos| {
                if pos == remote {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(Some(distant.clone()))
                } else if within(pos, (remote, 1)) {
                    Ok(Some(chunk_world(pos)))
                } else {
                    Ok(None)
                }
            })
            .unwrap();
            for _ in 0..100 {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                if session.snapshot().death.is_some() {
                    break;
                }
            }
            assert!(
                session.snapshot().death.is_some(),
                "player must die from the fall"
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                streamer.service(&mut session).unwrap();
                match started_rx.try_recv() {
                    Ok(()) => break,
                    Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    error => panic!("respawn chunk reader did not start: {error:?}"),
                }
            }
            assert!(!session.snapshot().death.unwrap().can_respawn);
            release_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while session
                .snapshot()
                .death
                .is_some_and(|death| !death.can_respawn)
                && Instant::now() < deadline
            {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                thread::sleep(Duration::from_millis(2));
            }
            let before = session.snapshot();
            if !immediate {
                assert!(
                    before.death.unwrap().can_respawn,
                    "immediate={immediate} edge={edge}"
                );
                assert!(!before.world.loaded().unwrap().chunks.contains_key(&remote));
                session.submit_command(PlayerCommand::Respawn);
                session.update(Duration::from_millis(50));
            }
            let after = session.snapshot();
            assert!(after.death.is_none(), "immediate={immediate} edge={edge}");
            let absolute = after.player.position.as_dvec3() + after.origin.as_dvec3();
            assert!((absolute.x - f64::from(spawn.x)).abs() < 4.0);
            assert!((absolute.z - f64::from(spawn.z)).abs() < 4.0);
            assert!(after.world.loaded().unwrap().chunks.contains_key(&remote));
        }
    }

    #[test]
    fn distant_world_spawn_waits_for_streamed_heightmaps_and_entities() {
        use native_persistence::{
            nbt::{NamedTag, Tag},
            world::{DimensionId, LoadedChunk, RespawnData, SavedWorldBorder},
        };
        use native_resources::packs::ResourceProvider;
        use native_session::loaded::WorldRespawnSupport;

        struct Provider;
        impl ResourceProvider for Provider {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data_stack(&mut self, _: &str) -> Result<Vec<Vec<u8>>> {
                Ok(vec![br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block","minecraft:stone_bricks"]}"#.to_vec()])
            }
        }
        for (immediate, edge, moving, outside) in [
            (false, false, false, false),
            (true, false, false, false),
            (false, true, false, false),
            (true, true, false, false),
            (false, false, true, false),
            (true, false, true, false),
            (false, true, true, false),
            (true, true, true, false),
            (false, false, true, true),
            (true, false, true, true),
        ] {
            let home = ChunkPos { x: 0, z: 0 };
            let remote = ChunkPos {
                x: 1_000_000,
                z: -1_000_000,
            };
            let local = if edge { 15 } else { 8 };
            let spawn = IVec3::new(
                remote.x * 16 + if outside { 31 } else { local },
                if moving { 31 } else { 5 },
                remote.z * 16 + local,
            );
            let player = PlayerState {
                position: Vec3::new(8.5, 20.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                vertical_velocity: 0.0,
                on_ground: false,
                pose: native_session::PlayerPose::Standing,
            };
            let mut session = LoadedSession::new(
                chunk_world(home),
                IVec3::ZERO,
                BuildBounds {
                    min_y: 0,
                    max_y: 32,
                },
                player,
            )
            .unwrap();
            let ids = ["air", "stone", "dirt", "grass_block", "stone_bricks"]
                .into_iter()
                .map(|name| format!("minecraft:{name}"))
                .collect();
            let tags = Arc::new(HeightmapTags::load(&mut Provider, &ids).unwrap());
            session.set_spawn_heightmap_tags(Arc::clone(&tags)).unwrap();
            session.set_saved_respawn_absent().unwrap();
            session
                .set_world_respawn_support(WorldRespawnSupport {
                    spawn: RespawnData {
                        dimension: DimensionId::parse("overworld").unwrap(),
                        position: spawn.to_array(),
                        yaw: 25.0,
                        pitch: 10.0,
                    },
                    border: if outside {
                        SavedWorldBorder {
                            center_x: f64::from(remote.x * 16 + 8),
                            center_z: f64::from(remote.z * 16 + 8),
                            size: 16.0,
                            lerp_target: 8.0,
                            lerp_time: 100_000,
                            ..Default::default()
                        }
                    } else if moving {
                        SavedWorldBorder {
                            lerp_target: 59_999_000.0,
                            lerp_time: 100_000,
                            ..Default::default()
                        }
                    } else {
                        SavedWorldBorder::default()
                    },
                    max_health: 20.0,
                    radius: 0,
                    adventure: moving,
                    ceiling_spawn_height: None,
                })
                .unwrap();
            session.set_player_vitals(native_session::survival::PlayerVitals {
                health: 1.0,
                ..Default::default()
            });
            session.set_death_rules(native_session::DeathRules {
                immediate_respawn: immediate,
                ..Default::default()
            });
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let mut streamer =
                ChunkStreamer::with_entity_source(1, BTreeSet::new(), move |pos, _| {
                    if pos == remote {
                        started_tx.send(()).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                    if !within(pos, (remote, 1)) {
                        return Ok(None);
                    }
                    let world = chunk_world(pos);
                    let saved = LoadedChunk {
                        position: SavedChunkPos { x: pos.x, z: pos.z },
                        data_version: 5023,
                        status: Some("minecraft:full".into()),
                        document: Arc::new(NamedTag {
                            name: "".into(),
                            value: Tag::Compound(vec![]),
                        }),
                        sections: Vec::new(),
                    };
                    let maps = native_session::spawn_heightmaps::prepare(
                        &saved,
                        &world,
                        HeightBounds {
                            min_y: 0,
                            max_y: 32,
                        },
                        &tags,
                    )?;
                    Ok(Some(ChunkPayload {
                        world: Some(world),
                        entities: SavedEntityData::Empty,
                        poi: SavedPoiData::Missing,
                        heightmaps: Some(maps),
                    }))
                })
                .unwrap();
            for _ in 0..100 {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                if session.snapshot().death.is_some() {
                    break;
                }
            }
            assert!(session.snapshot().death.is_some());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                streamer.service(&mut session).unwrap();
                match started_rx.try_recv() {
                    Ok(()) => break,
                    Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    error => panic!("world spawn reader did not start: {error:?}"),
                }
            }
            assert!(!session.snapshot().death.unwrap().can_respawn);
            for _ in 0..12 {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
            }
            let waiting = session.snapshot().death.unwrap();
            assert!(!waiting.can_respawn);
            assert_eq!(waiting.respawn_pending, immediate);
            release_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while session
                .snapshot()
                .death
                .is_some_and(|death| !death.can_respawn)
                && Instant::now() < deadline
            {
                streamer.service(&mut session).unwrap();
                session.update(Duration::from_millis(50));
                thread::sleep(Duration::from_millis(2));
            }
            if !immediate {
                assert!(session.snapshot().death.unwrap().can_respawn, "edge={edge}");
                assert!(
                    !session
                        .snapshot()
                        .world
                        .loaded()
                        .unwrap()
                        .chunks
                        .contains_key(&remote)
                );
                session.submit_command(PlayerCommand::Respawn);
                session.update(Duration::from_millis(50));
                let deadline = Instant::now() + Duration::from_secs(5);
                while session.snapshot().death.is_some() && Instant::now() < deadline {
                    streamer.service(&mut session).unwrap();
                    session.update(Duration::from_millis(50));
                    thread::sleep(Duration::from_millis(2));
                }
            }
            let after = session.snapshot();
            assert!(
                after.death.is_none(),
                "immediate={immediate}, edge={edge}, moving={moving}, outside={outside}"
            );
            let absolute = after.player.position.as_dvec3() + after.origin.as_dvec3();
            assert_eq!(
                absolute,
                glam::DVec3::new(
                    f64::from(if outside { remote.x * 16 + 8 } else { spawn.x }) + 0.5,
                    1.0,
                    f64::from(spawn.z) + 0.5,
                )
            );
            assert!(after.world.loaded().unwrap().chunks.contains_key(&remote));
        }
    }

    #[test]
    fn targets_are_nearest_first_and_coordinate_overflow_is_excluded() {
        let center = ChunkPos { x: -1, z: 1 };
        let positions = targets(center, 1);
        assert_eq!(positions.len(), 9);
        assert_eq!(positions[0], center);
        assert!(positions.iter().all(|pos| within(*pos, (center, 1))));
        assert!(targets(ChunkPos { x: i32::MAX, z: 0 }, 1).is_empty());
    }

    #[test]
    fn reads_neighbor_from_anvil_without_modifying_world_files() {
        use flate2::{
            Compression,
            write::{GzEncoder, ZlibEncoder},
        };
        use native_persistence::{
            nbt::{self, NamedTag, Tag, TagType},
            world::DimensionId,
        };
        use std::io::Write;

        struct HeightTagsProvider;
        impl native_resources::packs::ResourceProvider for HeightTagsProvider {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn read_data_stack(&mut self, _: &str) -> Result<Vec<Vec<u8>>> {
                Ok(vec![br#"{"values":["minecraft:stone","minecraft:dirt","minecraft:grass_block","minecraft:stone_bricks"]}"#.to_vec()])
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![("DataVersion".into(), Tag::Int(5023))]),
            )]),
        };
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&nbt::write(&level).unwrap()).unwrap();
        let level_bytes = gzip.finish().unwrap();
        std::fs::write(temp.path().join("level.dat"), &level_bytes).unwrap();
        let mut region = vec![0u8; 4 * 4096];
        for x in 0..=1 {
            let (palette, floor_index, air_index) = if x == 0 {
                (vec!["minecraft:air", "minecraft:stone"], 1u64, 0u64)
            } else {
                (vec!["minecraft:stone", "minecraft:air"], 0u64, 1u64)
            };
            let words: Vec<i64> = (0..256)
                .map(|word| {
                    let value = if word < 16 { floor_index } else { air_index };
                    (0..16).fold(0u64, |bits, offset| bits | (value << (offset * 4))) as i64
                })
                .collect();
            let section = Tag::Compound(vec![
                ("Y".into(), Tag::Byte(0)),
                (
                    "block_states".into(),
                    Tag::Compound(vec![
                        (
                            "palette".into(),
                            Tag::List {
                                element_type: TagType::String,
                                values: palette.iter().map(|s| Tag::String((*s).into())).collect(),
                            },
                        ),
                        ("data".into(), Tag::LongArray(words)),
                    ]),
                ),
            ]);
            let chunk = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    ("xPos".into(), Tag::Int(x)),
                    ("zPos".into(), Tag::Int(0)),
                    ("Status".into(), Tag::String("minecraft:full".into())),
                    (
                        "sections".into(),
                        Tag::List {
                            element_type: TagType::Compound,
                            values: vec![section],
                        },
                    ),
                ]),
            };
            let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
            zlib.write_all(&nbt::write(&chunk).unwrap()).unwrap();
            let compressed = zlib.finish().unwrap();
            assert!(compressed.len() + 5 <= 4096);
            let sector = x as usize + 2;
            region[x as usize * 4..x as usize * 4 + 4]
                .copy_from_slice(&(((sector as u32) << 8) | 1).to_be_bytes());
            let base = sector * 4096;
            region[base..base + 4].copy_from_slice(&((compressed.len() + 1) as u32).to_be_bytes());
            region[base + 4] = 2;
            region[base + 5..base + 5 + compressed.len()].copy_from_slice(&compressed);
        }
        let region_dir = temp.path().join("dimensions/minecraft/overworld/region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let region_path = region_dir.join("r.0.0.mca");
        std::fs::write(&region_path, &region).unwrap();
        let entity_document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("Position".into(), Tag::IntArray(vec![1, 0])),
                (
                    "Entities".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("id".into(), Tag::String("minecraft:pig".into())),
                            ("unknown".into(), Tag::Int(42)),
                        ])],
                    },
                ),
            ]),
        };
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(&nbt::write(&entity_document).unwrap())
            .unwrap();
        let compressed = zlib.finish().unwrap();
        assert!(compressed.len() + 5 <= 4096);
        let mut entity_region = vec![0u8; 3 * 4096];
        entity_region[4..8].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
        entity_region[8192..8196].copy_from_slice(&((compressed.len() + 1) as u32).to_be_bytes());
        entity_region[8196] = 2;
        entity_region[8197..8197 + compressed.len()].copy_from_slice(&compressed);
        let entity_dir = temp.path().join("dimensions/minecraft/overworld/entities");
        std::fs::create_dir_all(&entity_dir).unwrap();
        let entity_path = entity_dir.join("r.0.0.mca");
        std::fs::write(&entity_path, &entity_region).unwrap();
        let poi_document = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "Sections".into(),
                    Tag::Compound(vec![(
                        "0".into(),
                        Tag::Compound(vec![
                            ("Valid".into(), Tag::Byte(1)),
                            (
                                "Records".into(),
                                Tag::List {
                                    element_type: TagType::Compound,
                                    values: vec![Tag::Compound(vec![
                                        ("pos".into(), Tag::IntArray(vec![16, 1, 0])),
                                        ("type".into(), Tag::String("minecraft:home".into())),
                                        ("free_tickets".into(), Tag::Int(0)),
                                    ])],
                                },
                            ),
                        ]),
                    )]),
                ),
            ]),
        };
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(&nbt::write(&poi_document).unwrap()).unwrap();
        let compressed_poi = zlib.finish().unwrap();
        let mut poi_region = vec![0u8; 3 * 4096];
        poi_region[4..8].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
        poi_region[8192..8196].copy_from_slice(&((compressed_poi.len() + 1) as u32).to_be_bytes());
        poi_region[8196] = 2;
        poi_region[8197..8197 + compressed_poi.len()].copy_from_slice(&compressed_poi);
        let poi_dir = temp.path().join("dimensions/minecraft/overworld/poi");
        std::fs::create_dir_all(&poi_dir).unwrap();
        let poi_path = poi_dir.join("r.0.0.mca");
        std::fs::write(&poi_path, &poi_region).unwrap();
        let dimension = DimensionId::parse("minecraft:overworld").unwrap();
        let mut reader = WorldReader::open(temp.path(), dimension).unwrap();
        let area = reader.read_area(SavedChunkPos { x: 0, z: 0 }, 0).unwrap();
        let world = area.materialize(reader.dimension()).unwrap();
        let player = PlayerState {
            position: Vec3::new(15.4, 1.0, 8.5),
            yaw: 0.0,
            pitch: 0.0,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let mut session = LoadedSession::new(
            world,
            IVec3::ZERO,
            BuildBounds {
                min_y: 0,
                max_y: 32,
            },
            player,
        )
        .unwrap();
        let registry = ["air", "stone", "dirt", "grass_block", "stone_bricks"]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let tags = Arc::new(HeightmapTags::load(&mut HeightTagsProvider, &registry).unwrap());
        session.set_spawn_heightmap_tags(Arc::clone(&tags)).unwrap();
        session
            .prepare_initial_spawn_heightmaps(&area.chunks[&SavedChunkPos { x: 0, z: 0 }])
            .unwrap();
        assert_eq!(session.spawn_column_heights(0, 0).unwrap().world_surface, 0);
        assert!(session.spawn_column_heights(16, 0).is_err());
        let mut streamer = ChunkStreamer::start(
            reader,
            BTreeMap::new(),
            0,
            BTreeSet::new(),
            Some((
                HeightBounds {
                    min_y: 0,
                    max_y: 32,
                },
                tags,
            )),
        )
        .unwrap();
        session.submit_command(PlayerCommand::Move {
            forward: 0.0,
            strafe: 1.0,
            jump: false,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while {
            let snapshot = session.snapshot();
            snapshot.player.position.x + snapshot.origin.x as f32 <= 16.0
                && Instant::now() < deadline
        } {
            streamer.service(&mut session).unwrap();
            session.update(Duration::from_millis(50));
            thread::sleep(Duration::from_millis(2));
        }
        let snapshot = session.snapshot();
        assert!(snapshot.player.position.x + snapshot.origin.x as f32 > 16.0);
        assert!(
            snapshot
                .world
                .loaded()
                .unwrap()
                .chunks
                .contains_key(&ChunkPos { x: 1, z: 0 })
        );
        let Some(SavedEntityData::Present(entities)) =
            session.saved_entity_chunk(ChunkPos { x: 1, z: 0 })
        else {
            panic!("streamed entity data was not preserved");
        };
        assert_eq!(*entities.document, entity_document);
        let Some(SavedPoiData::Present(poi)) = session.saved_poi_chunk(ChunkPos { x: 1, z: 0 })
        else {
            panic!("streamed POI data was not preserved")
        };
        assert_eq!(*poi.document, poi_document);
        assert_eq!(
            session.spawn_column_heights(16, 0).unwrap(),
            native_session::world_spawn::SpawnColumnHeights {
                motion_blocking: 0,
                world_surface: 0,
                ocean_floor: 0,
            }
        );
        assert_eq!(
            std::fs::read(temp.path().join("level.dat")).unwrap(),
            level_bytes
        );
        assert_eq!(std::fs::read(region_path).unwrap(), region);
        assert_eq!(std::fs::read(entity_path).unwrap(), entity_region);
        assert_eq!(std::fs::read(poi_path).unwrap(), poi_region);

        // A missing region really is empty, but a truncated region must not
        // become a false negative for future entity collision checks.
        let bad_path = entity_dir.join("r.1.0.mca");
        std::fs::write(&bad_path, [1, 2, 3]).unwrap();
        let mut reader = WorldReader::open(
            temp.path(),
            DimensionId::parse("minecraft:overworld").unwrap(),
        )
        .unwrap();
        assert!(matches!(
            read_entity_data(&mut reader, ChunkPos { x: 64, z: 0 }),
            SavedEntityData::Empty
        ));
        assert!(matches!(
            read_entity_data(&mut reader, ChunkPos { x: 32, z: 0 }),
            SavedEntityData::Unavailable
        ));
        assert!(reader.read_chunk(1, 0).unwrap().is_some());
        assert_eq!(std::fs::read(bad_path).unwrap(), [1, 2, 3]);
        let bad_poi = poi_dir.join("r.1.0.mca");
        std::fs::write(&bad_poi, [1, 2, 3]).unwrap();
        assert!(matches!(
            read_poi_data(&mut reader, ChunkPos { x: 64, z: 0 }),
            SavedPoiData::Missing
        ));
        assert!(matches!(
            read_poi_data(&mut reader, ChunkPos { x: 32, z: 0 }),
            SavedPoiData::Unavailable
        ));
        assert_eq!(std::fs::read(bad_poi).unwrap(), [1, 2, 3]);
    }
}
