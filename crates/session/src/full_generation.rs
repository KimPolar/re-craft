//! Generation futures owned by a chunk holder.
//!
//! A loading level controls whether a holder can expose FULL, but neither a
//! ticket nor a saved chunk by itself completes a generation future. The
//! caller still has to validate and deliver the actual generation result and
//! forward each returned completion to the ticking executor in its observed
//! order.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use crate::{
    accessible_chunk::{GenerationFuture, GenerationFutureId, GenerationFutureResult},
    ticking_preparation::{FullFuture, FullFutureId, FullFutureResult},
    worldgen::schedule::GenerationStage,
};

/// Allocates identities for generation futures used by one holder coordinator.
/// ID zero represents Java's shared, already-unavailable generation future.
pub struct FullFutureIds {
    next: u64,
}

impl Default for FullFutureIds {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl FullFutureIds {
    fn allocate(&mut self) -> Result<FullFutureId> {
        let id = self.next;
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("FULL future identity exhausted"))?;
        Ok(FullFutureId(id))
    }

    fn unavailable(&self) -> FullFuture {
        FullFuture {
            id: FullFutureId(0),
            result: Some(FullFutureResult::Unavailable),
        }
    }
}

/// Identity retained by a generation task for one holder instance. A later
/// holder at the same coordinates cannot accept this holder's result.
#[derive(Clone)]
pub struct FullGenerationOwner(Arc<()>);

impl FullGenerationOwner {
    pub(crate) fn same_holder(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// One source completion delivered in the order the Java holder completes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GenerationFutureCompletion {
    pub stage: GenerationStage,
    pub id: GenerationFutureId,
    pub result: GenerationFutureResult,
}

/// Generation future slots for a holder. The non-FULL slots are allocated
/// only when requested, so existing FULL-only loading avoids that allocation.
/// New holders initially have no allowed status, even if a ticket was assigned.
pub struct FullGenerationHolder {
    owner: Arc<()>,
    highest_allowed: Option<GenerationStage>,
    started_work: Option<GenerationStage>,
    full: Option<FullFuture>,
    stages: Option<Box<[Option<GenerationFuture>; 9]>>,
}

impl Default for FullGenerationHolder {
    fn default() -> Self {
        Self {
            owner: Arc::new(()),
            highest_allowed: None,
            started_work: None,
            full: None,
            stages: None,
        }
    }
}

impl FullGenerationHolder {
    pub fn owner(&self) -> FullGenerationOwner {
        FullGenerationOwner(Arc::clone(&self.owner))
    }

    /// Whether the last applied holder status permits requesting FULL.
    pub fn allows_full(&self) -> bool {
        self.allows(GenerationStage::Full)
    }

    pub fn allows(&self, stage: GenerationStage) -> bool {
        self.highest_allowed.is_some_and(|highest| stage <= highest)
    }

    pub(crate) fn highest_allowed(&self) -> Option<GenerationStage> {
        self.highest_allowed
    }

    /// Java searches the requested future slots above the latest started work,
    /// including a completed slot, when a ticket demotion replaces a task.
    pub(crate) fn highest_unstarted_request(&self) -> Option<GenerationStage> {
        let highest = self.highest_allowed?;
        GenerationStage::ALL[..=highest as usize]
            .iter()
            .rev()
            .copied()
            .find(|stage| {
                self.started_work.is_none_or(|started| *stage > started)
                    && if *stage == GenerationStage::Full {
                        self.full.is_some()
                    } else {
                        self.stages
                            .as_ref()
                            .is_some_and(|slots| slots[*stage as usize].is_some())
                    }
            })
    }

    /// Acquire exactly the next generation stage. A stage already started by
    /// another task is shared rather than started again.
    pub(crate) fn acquire_stage(&mut self, stage: GenerationStage) -> Result<bool> {
        if self.started_work == stage.previous() {
            self.started_work = Some(stage);
            return Ok(true);
        }
        ensure!(
            self.started_work.is_some_and(|started| stage <= started),
            "generation stage started before its predecessor"
        );
        Ok(false)
    }

    pub(crate) fn stage_was_started(&self, stage: GenerationStage) -> bool {
        self.started_work.is_some_and(|started| stage <= started)
    }

    pub(crate) fn stage_pending_or_missing(&self, stage: GenerationStage) -> bool {
        if stage == GenerationStage::Full {
            return self.full.is_none_or(|future| future.result.is_none());
        }
        self.stages
            .as_ref()
            .and_then(|slots| slots[stage as usize])
            .is_none_or(|future| future.result.is_none())
    }

    pub(crate) fn stage_succeeded(&self, stage: GenerationStage) -> bool {
        if stage == GenerationStage::Full {
            return self
                .full
                .is_some_and(|future| future.result == Some(FullFutureResult::Full));
        }
        self.stages
            .as_ref()
            .and_then(|slots| slots[stage as usize])
            .is_some_and(|future| {
                matches!(
                    future.result,
                    Some(
                        GenerationFutureResult::LevelChunk
                            | GenerationFutureResult::ProtoChunk
                            | GenerationFutureResult::ImposterProtoChunk
                            | GenerationFutureResult::OtherChunk
                    )
                )
            })
    }

    pub(crate) fn owns(&self, owner: &FullGenerationOwner) -> bool {
        Arc::ptr_eq(&self.owner, &owner.0)
    }

    pub(crate) fn has_full_future(&self) -> bool {
        self.full.is_some()
    }

    pub(crate) fn full_result(&self) -> Option<FullFutureResult> {
        if !self.allows_full() {
            return None;
        }
        self.full_result_unchecked()
    }

    pub(crate) fn full_result_unchecked(&self) -> Option<FullFutureResult> {
        self.full?.result
    }

    /// Apply the holder's ticket level during the highest-status pass.
    /// Pending futures are completed in ascending stage order; invoke the
    /// supplied callback synchronously before proceeding to the next stage.
    /// Completed futures remain in the holder, even while disallowed.
    pub fn update_highest_allowed_status(
        &mut self,
        ticket_level: i32,
        mut completed: impl FnMut(GenerationFutureCompletion),
    ) {
        // ChunkLevel.generationStatus subtracts 33 using Java int arithmetic.
        let distance = ticket_level.wrapping_sub(33);
        let next = if distance <= 0 {
            Some(GenerationStage::Full)
        } else {
            GenerationStage::Full
                .accumulated()
                .get(distance as usize)
                .copied()
        };
        let previous = std::mem::replace(&mut self.highest_allowed, next);
        if next >= previous {
            return;
        }
        let first = next.map_or(0, |stage| stage as usize + 1);
        let last = previous.expect("a demotion has a previous status") as usize;
        if let Some(stages) = self.stages.as_mut() {
            for index in first..=last.min(stages.len() - 1) {
                let slot = &mut stages[index];
                if slot.is_some_and(|future| future.result.is_none()) {
                    let future = slot.as_mut().expect("pending generation future");
                    future.result = Some(GenerationFutureResult::Unavailable);
                    completed(GenerationFutureCompletion {
                        stage: GenerationStage::ALL[index],
                        id: future.id,
                        result: GenerationFutureResult::Unavailable,
                    });
                    *slot = None;
                }
            }
        }
        if last == GenerationStage::Full as usize
            && self.full.is_some_and(|future| future.result.is_none())
        {
            let future = self.full.as_mut().expect("pending FULL future");
            future.result = Some(FullFutureResult::Unavailable);
            completed(GenerationFutureCompletion {
                stage: GenerationStage::Full,
                id: GenerationFutureId(future.id.0),
                result: GenerationFutureResult::Unavailable,
            });
            self.full = None;
        }
    }

    /// Return this holder's current FULL future, creating it when required.
    /// This only requests generation: it does not complete or start I/O.
    pub fn request_full(&mut self, ids: &mut FullFutureIds) -> Result<FullFuture> {
        if !self.allows_full() {
            return Ok(ids.unavailable());
        }
        if let Some(future) = self.full {
            return Ok(future);
        }
        let future = FullFuture {
            id: ids.allocate()?,
            result: None,
        };
        self.full = Some(future);
        Ok(future)
    }

    /// Publish a validated FULL result from this holder's generation task.
    /// If the previous pending future was cancelled, Java's late completion
    /// fills the holder's current FULL slot, which may be a later request.
    /// The caller must independently validate the task's world and inputs.
    ///
    /// A returned completion must be delivered to the shared ticking executor;
    /// `None` means no future existed when the result was installed.
    pub fn complete_full(
        &mut self,
        owner: &FullGenerationOwner,
        ids: &mut FullFutureIds,
    ) -> Result<Option<(FullFutureId, FullFutureResult)>> {
        ensure!(
            self.owns(owner),
            "FULL generation result belongs to another holder"
        );
        if let Some(future) = &mut self.full {
            ensure!(future.result.is_none(), "FULL generation already completed");
            future.result = Some(FullFutureResult::Full);
            return Ok(Some((future.id, FullFutureResult::Full)));
        }
        self.full = Some(FullFuture {
            id: ids.allocate()?,
            result: Some(FullFutureResult::Full),
        });
        Ok(None)
    }

    /// Request an actual generation-stage future without marking its work as
    /// complete. FULL uses the same identity as the existing ticking path.
    pub fn request_stage(
        &mut self,
        stage: GenerationStage,
        ids: &mut FullFutureIds,
    ) -> Result<GenerationFuture> {
        if stage == GenerationStage::Full {
            let future = self.request_full(ids)?;
            return Ok(GenerationFuture {
                id: GenerationFutureId(future.id.0),
                result: future.result.map(|result| match result {
                    FullFutureResult::Full => GenerationFutureResult::LevelChunk,
                    FullFutureResult::Unavailable => GenerationFutureResult::Unavailable,
                    FullFutureResult::Exceptional => GenerationFutureResult::Exceptional,
                }),
            });
        }
        if !self.allows(stage) {
            return Ok(GenerationFuture {
                id: GenerationFutureId(0),
                result: Some(GenerationFutureResult::Unavailable),
            });
        }
        let stages = self.stages.get_or_insert_with(|| Box::new([None; 9]));
        let slot = &mut stages[stage as usize];
        if let Some(future) = slot {
            return Ok(*future);
        }
        let future = GenerationFuture {
            id: GenerationFutureId(ids.allocate()?.0),
            result: None,
        };
        *slot = Some(future);
        Ok(future)
    }

    /// Publish one independently validated stage result for this exact holder.
    /// A late result can fill a replacement future on the same holder, but not
    /// a replacement holder at the same position.
    pub fn complete_stage(
        &mut self,
        owner: &FullGenerationOwner,
        ids: &mut FullFutureIds,
        stage: GenerationStage,
        result: GenerationFutureResult,
    ) -> Result<Option<GenerationFutureCompletion>> {
        ensure!(
            self.owns(owner),
            "generation result belongs to another holder"
        );
        ensure!(
            matches!(
                result,
                GenerationFutureResult::LevelChunk
                    | GenerationFutureResult::ProtoChunk
                    | GenerationFutureResult::ImposterProtoChunk
                    | GenerationFutureResult::OtherChunk
            ),
            "only successful chunk results can complete generation"
        );
        if stage == GenerationStage::Full {
            ensure!(
                result == GenerationFutureResult::LevelChunk,
                "FULL requires a LevelChunk"
            );
            return Ok(self
                .complete_full(owner, ids)?
                .map(|(id, _)| GenerationFutureCompletion {
                    stage,
                    id: GenerationFutureId(id.0),
                    result,
                }));
        }
        let stages = self.stages.get_or_insert_with(|| Box::new([None; 9]));
        let slot = &mut stages[stage as usize];
        if let Some(future) = slot {
            ensure!(
                future.result.is_none(),
                "generation stage already completed"
            );
            future.result = Some(result);
            return Ok(Some(GenerationFutureCompletion {
                stage,
                id: future.id,
                result,
            }));
        }
        *slot = Some(GenerationFuture {
            id: GenerationFutureId(ids.allocate()?.0),
            result: Some(result),
        });
        Ok(None)
    }

    /// Replace the already completed pre-FULL ProtoChunk futures after the
    /// caller has actually converted this holder's chunk to a LevelChunk.
    /// Existing subscribers retain their original completed futures.
    pub fn replace_proto_chunks(
        &mut self,
        owner: &FullGenerationOwner,
        ids: &mut FullFutureIds,
    ) -> Result<()> {
        ensure!(self.owns(owner), "conversion belongs to another holder");
        let stages = self
            .stages
            .as_mut()
            .context("generation stages are missing")?;
        for slot in stages.iter() {
            let future = slot.context("generation stage future is missing")?;
            ensure!(
                matches!(
                    future.result,
                    Some(
                        GenerationFutureResult::ProtoChunk
                            | GenerationFutureResult::ImposterProtoChunk
                    )
                ),
                "generation stage did not complete with a ProtoChunk"
            );
        }
        let replacement = GenerationFuture {
            id: GenerationFutureId(ids.allocate()?.0),
            result: Some(GenerationFutureResult::ImposterProtoChunk),
        };
        for slot in stages.iter_mut() {
            *slot = Some(replacement);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "full_generation_tests.rs"]
mod tests;
