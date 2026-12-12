//! The accessible-chunk future used to confirm a holder's FULL status.
//!
//! The caller supplies real generation futures and forwards their completions
//! in the order they occur. This does not itself load or activate a chunk.

use anyhow::{Result, ensure};
use native_world::loaded::ChunkPos;

use crate::{
    chunk_visibility::{FutureCompletion, FutureObservation},
    worldgen::schedule::GenerationStage,
};

/// Identity of one generation future, shared only when it is the same future.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GenerationFutureId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationFutureResult {
    /// A generated LevelChunk; valid for the center and its neighbors.
    LevelChunk,
    /// A generation-stage ProtoChunk before conversion to a LevelChunk.
    ProtoChunk,
    /// Java's post-conversion wrapper around a completed LevelChunk.
    ImposterProtoChunk,
    /// Another ChunkAccess implementation; valid only for a neighbor.
    OtherChunk,
    Unavailable,
    Exceptional,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GenerationFuture {
    pub id: GenerationFutureId,
    pub result: Option<GenerationFutureResult>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessibleState {
    Waiting,
    Available,
    Unavailable,
    Exceptional,
}

#[derive(Clone, Copy, Debug)]
struct Dependency {
    position: ChunkPos,
    stage: GenerationStage,
    future: GenerationFuture,
}

/// The requests made by `ChunkMap.prepareAccessibleChunk`, in Java order.
/// Java wraps signed coordinates while walking the 3-by-3 neighborhood.
pub fn accessible_dependencies(center: ChunkPos) -> [(ChunkPos, GenerationStage); 9] {
    std::array::from_fn(|index| {
        let pos = ChunkPos {
            x: center.x.wrapping_add((index % 3) as i32 - 1),
            z: center.z.wrapping_add((index / 3) as i32 - 1),
        };
        let stage = if index == 4 {
            GenerationStage::Full
        } else {
            GenerationStage::InitializeLight
        };
        (pos, stage)
    })
}

/// One actual accessible future. Completions run synchronously, unlike the
/// later holder status notification, which must enter the main executor.
pub struct AccessibleChunk {
    dependencies: [Option<Dependency>; 9],
    count: usize,
    state: AccessibleState,
}

impl AccessibleChunk {
    /// Request each existing holder in Z-major order. A missing holder returns
    /// an unavailable future immediately; earlier requests still took place.
    pub fn start(
        center: ChunkPos,
        mut request: impl FnMut(ChunkPos, GenerationStage) -> Option<GenerationFuture>,
    ) -> Result<Self> {
        let mut preparation = Self {
            dependencies: [None; 9],
            count: 0,
            state: AccessibleState::Waiting,
        };
        for (position, stage) in accessible_dependencies(center) {
            let Some(mut future) = request(position, stage) else {
                preparation.state = AccessibleState::Unavailable;
                return Ok(preparation);
            };
            for entry in preparation.dependencies[..preparation.count]
                .iter_mut()
                .flatten()
                .filter(|entry| entry.future.id == future.id)
            {
                let observed = match (entry.future.result, future.result) {
                    (Some(a), Some(b)) => {
                        ensure!(a == b, "shared generation future observations disagree");
                        Some(a)
                    }
                    (Some(result), None) | (None, Some(result)) => Some(result),
                    (None, None) => None,
                };
                entry.future.result = observed;
                future.result = observed;
            }
            preparation.dependencies[preparation.count] = Some(Dependency {
                position,
                stage,
                future,
            });
            preparation.count += 1;
        }
        preparation.update_state();
        Ok(preparation)
    }

    pub fn dependencies(
        &self,
    ) -> impl ExactSizeIterator<Item = (ChunkPos, GenerationStage, GenerationFuture)> + '_ {
        self.dependencies[..self.count].iter().map(|entry| {
            let entry = entry.expect("populated dependency");
            (entry.position, entry.stage, entry.future)
        })
    }

    pub fn state(&self) -> AccessibleState {
        self.state
    }

    /// Observe this exact future when registering a holder-status callback.
    pub fn observation(&self) -> FutureObservation {
        match self.state {
            AccessibleState::Waiting => FutureObservation::Pending,
            AccessibleState::Available => FutureObservation::Completed(FutureCompletion::Available),
            AccessibleState::Unavailable => {
                FutureObservation::Completed(FutureCompletion::Unavailable)
            }
            AccessibleState::Exceptional => {
                FutureObservation::Completed(FutureCompletion::Exceptional)
            }
        }
    }

    /// Deliver one source completion, including all uses of a shared future.
    /// Once the accessible future is completed, late notifications do nothing.
    pub fn complete(
        &mut self,
        id: GenerationFutureId,
        result: GenerationFutureResult,
    ) -> Result<bool> {
        if self.state != AccessibleState::Waiting {
            return Ok(false);
        }
        let mut found = false;
        let mut changed = false;
        for entry in self.dependencies[..self.count]
            .iter_mut()
            .flatten()
            .filter(|entry| entry.future.id == id)
        {
            found = true;
            if entry.future.result.is_none() {
                entry.future.result = Some(result);
                changed = true;
            }
        }
        ensure!(
            found,
            "generation future is not part of this accessible request"
        );
        if changed {
            self.update_state();
        }
        Ok(changed)
    }

    /// Complete the exposed future as unloaded when the holder is demoted.
    pub fn cancel(&mut self) -> bool {
        self.complete_externally(AccessibleState::Unavailable)
    }

    /// Model exceptional completion of the exposed future by its owner.
    pub fn complete_exceptionally(&mut self) -> bool {
        self.complete_externally(AccessibleState::Exceptional)
    }

    fn complete_externally(&mut self, state: AccessibleState) -> bool {
        if self.state != AccessibleState::Waiting {
            return false;
        }
        self.state = state;
        true
    }

    fn update_state(&mut self) {
        let results = self.dependencies[..self.count]
            .iter()
            .map(|entry| entry.expect("populated dependency").future.result);
        if results.clone().any(|result| result.is_none()) {
            return;
        }
        self.state = if results
            .clone()
            .any(|result| result == Some(GenerationFutureResult::Exceptional))
        {
            AccessibleState::Exceptional
        } else if results
            .clone()
            .any(|result| result == Some(GenerationFutureResult::Unavailable))
        {
            AccessibleState::Unavailable
        } else if self.dependencies[4]
            .expect("center dependency")
            .future
            .result
            != Some(GenerationFutureResult::LevelChunk)
        {
            // Java casts the successful center ChunkAccess to LevelChunk.
            AccessibleState::Exceptional
        } else {
            AccessibleState::Available
        };
    }
}
