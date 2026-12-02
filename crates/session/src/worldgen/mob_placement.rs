//! Block-backed placement queries for the supported generated block states.
use anyhow::{Context, Result, ensure};
use glam::IVec3;
use native_resources::mob_spawn_placement::{MobPlacementWorld, MobSpawnHeightmap};
use native_resources::packs::ResourceId;
use native_resources::worldgen_mob_spawner::{
    AttemptRejection, ChunkCreatureSpawner, CreatureAttempt, CreatureSpawnProgress,
};
use native_world::{
    loaded::{BlockState, ChunkPos, World},
    mob_spawn_blocks::{
        MobSpawnBlockFacts, common_mob_spawn_block_facts, mob_spawn_leaf_support,
        mob_spawn_leaf_waterlogged,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::FreshTerrainBatch;
use crate::respawn::RespawnBorder;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeneratedCreatureProbeProgress {
    Pending,
    Rejected,
    /// Placement passed; entity-size collision and mob rules remain to check.
    NeedsCollision(IVec3),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratedCreatureCollisionProgress {
    Rejected,
    /// WorldGenRegion's null-entity collision query passed; check the
    /// entity type's spawn rules before attempting construction.
    NeedsSpawnRules(native_resources::worldgen_mob_geometry::CreatureSpawnGeometry),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratedCreatureRuleProgress {
    Rejected,
    /// The registered spawn predicate passed. Entity creation and the mob's
    /// own spawn checks must still be performed in Java's order.
    NeedsConstruction(native_resources::worldgen_mob_geometry::CreatureSpawnGeometry),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeneratedCreaturePose {
    pub geometry: native_resources::worldgen_mob_geometry::CreatureSpawnGeometry,
    pub yaw: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratedCreatureInstanceRuleProgress {
    Rejected,
    NeedsObstruction(GeneratedCreaturePose),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratedCreatureObstructionProgress {
    Rejected,
    /// The constructed entity still needs finalizeSpawn and chunk storage.
    NeedsFinalization(GeneratedCreaturePose),
}

pub struct GeneratedCreatureProbe {
    attempt: CreatureAttempt,
    top_search: native_resources::mob_spawn_placement::TopMobSpawnPosition,
    top: Option<IVec3>,
    can_summon: bool,
    rejected: bool,
    placement_passed: bool,
    collision_passed: bool,
    rules_passed: bool,
    turtle_rule_world: Option<Arc<World>>,
    constructed_yaw: Option<f32>,
    instance_rules_passed: bool,
    obstruction_passed: bool,
    finalized: bool,
}

impl GeneratedCreatureProbe {
    pub fn new(attempt: CreatureAttempt, min_y: i32, has_ceiling: bool, can_summon: bool) -> Self {
        Self {
            top_search: native_resources::mob_spawn_placement::TopMobSpawnPosition::new(
                attempt.x,
                attempt.z,
                min_y,
                has_ceiling,
            ),
            attempt,
            top: None,
            can_summon,
            rejected: false,
            placement_passed: false,
            collision_passed: false,
            rules_passed: false,
            turtle_rule_world: None,
            constructed_yaw: None,
            instance_rules_passed: false,
            obstruction_passed: false,
            finalized: false,
        }
    }

    /// Resolve the collision position and spawn AABB after placement passes.
    /// Unknown entity dimensions remain unresolved.
    pub fn collision_geometry(
        &self,
        top: IVec3,
    ) -> Result<native_resources::worldgen_mob_geometry::CreatureSpawnGeometry> {
        ensure!(
            self.placement_passed && !self.rejected && self.top == Some(top),
            "creature placement is unresolved"
        );
        let dimensions = native_resources::worldgen_mob_geometry::known_creature_spawn_dimensions(
            &self.attempt.entity,
        )
        .context("unverified creature spawn dimensions")?;
        native_resources::worldgen_mob_geometry::creature_spawn_geometry(
            self.attempt.x.div_euclid(16),
            self.attempt.z.div_euclid(16),
            self.attempt.x,
            top.y,
            self.attempt.z,
            dimensions,
        )
    }

    /// Test the WorldGenRegion null-entity collision query. Its entity query
    /// is always empty and its border check accepts a null entity. A block
    /// collision skips the random walk; missing data leaves the attempt pending.
    pub fn check_collision(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        world: &GeneratedMobPlacementView<'_>,
    ) -> Result<GeneratedCreatureCollisionProgress> {
        ensure!(
            planner.next(0)? == CreatureSpawnProgress::Attempt(self.attempt.clone()),
            "creature planner attempt changed"
        );
        let top = self.top.context("creature placement is unresolved")?;
        let geometry = self.collision_geometry(top)?;
        if !super::mob_collision::no_block_collision(geometry, |pos| world.block(pos))? {
            planner.reject(AttemptRejection::CollisionRuleOrConstruction)?;
            self.rejected = true;
            return Ok(GeneratedCreatureCollisionProgress::Rejected);
        }
        self.collision_passed = true;
        Ok(GeneratedCreatureCollisionProgress::NeedsSpawnRules(
            geometry,
        ))
    }

    /// Apply the registered chunk-generation spawn predicate. The tags must
    /// belong to this batch's unchanged data-pack stack. A failed rule skips
    /// the candidate without consuming the planner's random walk.
    pub fn check_spawn_rules(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        world: &mut GeneratedMobPlacementView<'_>,
        tags: &native_resources::worldgen_mob_rules::GroundSpawnTags,
    ) -> Result<GeneratedCreatureRuleProgress> {
        ensure!(
            self.collision_passed && !self.rejected && !self.rules_passed,
            "creature collision has not passed or rules were already checked"
        );
        ensure!(
            planner.next(0)? == CreatureSpawnProgress::Attempt(self.attempt.clone()),
            "creature planner attempt changed"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let pos = geometry_block_position(geometry)?;
        let mut inputs = GeneratedGroundRuleWorld { view: world, tags };
        if !native_resources::worldgen_mob_rules::check_ground_creature_spawn(
            &self.attempt.entity,
            pos,
            &mut inputs,
        )? {
            planner.reject(AttemptRejection::CollisionRuleOrConstruction)?;
            self.rejected = true;
            return Ok(GeneratedCreatureRuleProgress::Rejected);
        }
        if self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "turtle" {
            self.turtle_rule_world = Some(Arc::clone(&world.world));
        }
        self.rules_passed = true;
        Ok(GeneratedCreatureRuleProgress::NeedsConstruction(geometry))
    }

    /// Call only after the selected entity's real constructor succeeds. Java
    /// draws the yaw from the chunk-generation RNG before its instance rules.
    /// This does not construct or persist an entity.
    pub fn mark_constructed(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
    ) -> Result<GeneratedCreaturePose> {
        ensure!(
            self.rules_passed && !self.rejected && self.constructed_yaw.is_none(),
            "creature is not ready for construction"
        );
        ensure!(
            planner.next(0)? == CreatureSpawnProgress::Attempt(self.attempt.clone()),
            "creature planner attempt changed"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = planner.entity_created()?;
        self.constructed_yaw = Some(yaw);
        Ok(GeneratedCreaturePose { geometry, yaw })
    }

    /// Check the constructed animal's instance rule before obstruction and
    /// finalization. A rejection performs Java's post-construction walk.
    pub fn check_instance_rules(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        world: &mut GeneratedMobPlacementView<'_>,
    ) -> Result<GeneratedCreatureInstanceRuleProgress> {
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        ensure!(
            !self.rejected
                && !self.instance_rules_passed
                && planner.created_attempt() == Some(self.attempt.clone()),
            "constructed creature is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let pos = geometry_block_position(geometry)?;
        let passes = if self.attempt.entity.namespace == "minecraft"
            && self.attempt.entity.path == "turtle"
        {
            // The registered turtle rule already required tagged sand below
            // this exact position. Its instance rule accepts that sand for
            // every fluid and brightness state, provided terrain is unchanged.
            ensure!(
                self.turtle_rule_world
                    .as_ref()
                    .is_some_and(|checked| Arc::ptr_eq(checked, &world.world)),
                "turtle placement terrain changed after its spawn rule"
            );
            true
        } else {
            native_resources::worldgen_mob_rules::check_animal_instance_spawn(
                &self.attempt.entity,
                pos,
                world,
            )?
        };
        if !passes {
            planner.finish_entity(false)?;
            self.rejected = true;
            return Ok(GeneratedCreatureInstanceRuleProgress::Rejected);
        }
        self.instance_rules_passed = true;
        Ok(GeneratedCreatureInstanceRuleProgress::NeedsObstruction(
            GeneratedCreaturePose { geometry, yaw },
        ))
    }

    /// Check the constructed entity's actual bounding box. WorldGenRegion's
    /// entity obstruction query is empty; fluids are checked first by Java.
    /// The caller must supply the constructed entity's current box, not the
    /// earlier entity-type spawn box.
    pub fn check_obstruction(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        world: &mut GeneratedMobPlacementView<'_>,
        entity_bounds: native_world::movement::BoundingBox,
    ) -> Result<GeneratedCreatureObstructionProgress> {
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        ensure!(
            self.instance_rules_passed
                && !self.obstruction_passed
                && !self.rejected
                && planner.created_attempt() == Some(self.attempt.clone()),
            "creature instance rules have not passed or entity is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        if super::mob_obstruction::contains_any_liquid(
            entity_bounds,
            world.min_y,
            world.max_y,
            world,
        )? {
            planner.finish_entity(false)?;
            self.rejected = true;
            return Ok(GeneratedCreatureObstructionProgress::Rejected);
        }
        self.obstruction_passed = true;
        Ok(GeneratedCreatureObstructionProgress::NeedsFinalization(
            GeneratedCreaturePose { geometry, yaw },
        ))
    }

    /// Record a genuinely constructed and finalized entity and its passenger
    /// traversal. The caller supplies the real final block positions and
    /// serialized results in Java traversal order, after all species-specific
    /// initialization. Failure leaves both planner and batch unchanged.
    pub fn record_finalized(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        batch: &mut FreshTerrainBatch,
        additions: Vec<super::GeneratedEntityAddition>,
    ) -> Result<()> {
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "creature is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed creature is no longer pending"
        );
        let mut next = planner.clone();
        next.finish_entity(true)?;
        batch.record_finalized_creature(&self.attempt, additions)?;
        *planner = next;
        self.finalized = true;
        Ok(())
    }

    /// Finalize a constructed sheep and record its serialized traversal.
    /// `position` must be the entity's actual block position; `serialize` must
    /// serialize the real constructed entity after applying the supplied
    /// initialization. It must not commit external side effects. On error,
    /// this probe, the batch, planner, region RNG and group remain unchanged.
    pub fn finalize_sheep_and_record(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        batch: &mut FreshTerrainBatch,
        position: [i32; 3],
        tags: &native_resources::worldgen_region_random::SheepBiomeTags,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        has_follow_range_bonus: bool,
        serialize: impl FnOnce(
            native_resources::worldgen_region_random::SheepInitialization,
        ) -> Result<Vec<super::GeneratedEntityAddition>>,
    ) -> Result<native_resources::worldgen_region_random::SheepInitialization> {
        ensure!(
            self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "sheep",
            "pending creature is not a sheep"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "sheep is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed sheep is no longer pending"
        );
        let mut next_random = random.clone();
        let mut next_group = *group;
        let initialization = batch.initialize_sheep(
            position,
            tags,
            &mut next_random,
            &mut next_group,
            has_follow_range_bonus,
        )?;
        let additions = serialize(initialization)?;
        self.record_finalized(planner, batch, additions)?;
        *random = next_random;
        *group = next_group;
        Ok(initialization)
    }

    /// Finalize and record an unmodified sheep using the verified vanilla
    /// defaults. `uuid` must be the unique identity assigned when the entity
    /// was constructed; it must not be drawn from the region random source.
    /// This is an intermediate protochunk record, not a live mob or world save.
    pub fn finalize_fresh_sheep_and_record(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        batch: &mut FreshTerrainBatch,
        tags: &native_resources::worldgen_region_random::SheepBiomeTags,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
    ) -> Result<native_resources::worldgen_region_random::SheepInitialization> {
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry
            .position
            .map(|coordinate| coordinate.floor() as i32);
        self.finalize_sheep_and_record(
            planner,
            batch,
            position,
            tags,
            random,
            group,
            false,
            |initialization| {
                Ok(vec![super::GeneratedEntityAddition {
                    block_position: position,
                    record: super::GeneratedEntityRecord::Saved(super::draft_fresh_sheep(
                        uuid,
                        geometry.position,
                        yaw,
                        initialization,
                    )?),
                }])
            },
        )
    }

    /// Prepare a fresh sheep without publishing its entity record. The caller
    /// can discard the entire pending spawn operation before chunk publication.
    pub(super) fn prepare_fresh_sheep(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        batch: &FreshTerrainBatch,
        tags: &native_resources::worldgen_region_random::SheepBiomeTags,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
    ) -> Result<super::GeneratedEntityAddition> {
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let position = geometry_block_position(geometry)?;
        let biome = batch.creature_biome_at(position.to_array())?;
        self.prepare_sheep_with_biome(planner, &biome, tags, random, group, uuid)
    }

    /// Prepare the same sheep record against an independently captured biome.
    /// The caller must use the actual entity position and matching pack tags.
    pub fn prepare_sheep_with_biome(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        biome: &native_resources::packs::ResourceId,
        tags: &native_resources::worldgen_region_random::SheepBiomeTags,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
    ) -> Result<super::GeneratedEntityAddition> {
        ensure!(
            self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "sheep",
            "pending creature is not a sheep"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "sheep is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed sheep is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry_block_position(geometry)?.to_array();
        let mut next_random = random.clone();
        let mut next_group = *group;
        let (warm, cold) = tags.membership(biome)?;
        let initialized = native_resources::worldgen_region_random::finalize_sheep(
            &mut next_random,
            &mut next_group,
            false,
            warm,
            cold,
        );
        let tag = super::draft_fresh_sheep(uuid, geometry.position, yaw, initialized)?;
        let mut next_planner = planner.clone();
        next_planner.finish_entity(true)?;
        *planner = next_planner;
        *random = next_random;
        *group = next_group;
        self.finalized = true;
        Ok(super::GeneratedEntityAddition {
            block_position: position,
            record: super::GeneratedEntityRecord::Saved(tag),
        })
    }

    /// Prepare a horse without publishing the spawn stage. Random and group
    /// state are committed only when serialization and the planner both pass.
    pub fn prepare_fresh_horse(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::HorseGroupData,
        uuid: [i32; 4],
    ) -> Result<super::GeneratedEntityAddition> {
        ensure!(
            self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "horse",
            "pending creature is not a horse"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "horse is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed horse is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry_block_position(geometry)?.to_array();
        let mut next_random = random.clone();
        let mut next_group = *group;
        let initialized = native_resources::worldgen_region_random::finalize_horse(
            &mut next_random,
            &mut next_group,
            false,
        );
        let tag = super::draft_fresh_horse(uuid, geometry.position, yaw, initialized)?;
        let mut next_planner = planner.clone();
        next_planner.finish_entity(true)?;
        *planner = next_planner;
        *random = next_random;
        *group = next_group;
        self.finalized = true;
        Ok(super::GeneratedEntityAddition {
            block_position: position,
            record: super::GeneratedEntityRecord::Saved(tag),
        })
    }

    /// Prepare a turtle while retaining atomic planner and RNG updates.
    pub fn prepare_fresh_turtle(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
    ) -> Result<super::GeneratedEntityAddition> {
        ensure!(
            self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "turtle",
            "pending creature is not a turtle"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "turtle is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed turtle is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry_block_position(geometry)?.to_array();
        let mut next_random = random.clone();
        let mut next_group = *group;
        let initialized = native_resources::worldgen_region_random::finalize_animal_base(
            &mut next_random,
            &mut next_group,
            false,
        );
        let tag = super::draft_fresh_turtle(uuid, geometry.position, yaw, initialized)?;
        let mut next_planner = planner.clone();
        next_planner.finish_entity(true)?;
        *planner = next_planner;
        *random = next_random;
        *group = next_group;
        self.finalized = true;
        Ok(super::GeneratedEntityAddition {
            block_position: position,
            record: super::GeneratedEntityRecord::Saved(tag),
        })
    }

    /// Prepare a donkey while retaining atomic planner and RNG updates.
    pub fn prepare_fresh_donkey(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::DonkeyGroupData,
        uuid: [i32; 4],
    ) -> Result<super::GeneratedEntityAddition> {
        ensure!(
            self.attempt.entity.namespace == "minecraft" && self.attempt.entity.path == "donkey",
            "pending creature is not a donkey"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "donkey is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed donkey is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry_block_position(geometry)?.to_array();
        let mut next_random = random.clone();
        let mut next_group = *group;
        let initialized = native_resources::worldgen_region_random::finalize_donkey(
            &mut next_random,
            &mut next_group,
            false,
        );
        let tag = super::draft_fresh_donkey(uuid, geometry.position, yaw, initialized)?;
        let mut next_planner = planner.clone();
        next_planner.finish_entity(true)?;
        *planner = next_planner;
        *random = next_random;
        *group = next_group;
        self.finalized = true;
        Ok(super::GeneratedEntityAddition {
            block_position: position,
            record: super::GeneratedEntityRecord::Saved(tag),
        })
    }

    /// Prepare a finalized farm animal without publishing the spawn stage.
    /// The chicken timer is sampled by the independently constructed entity.
    pub(super) fn prepare_fresh_farm_animal(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        batch: &FreshTerrainBatch,
        variants: &native_resources::animal_variants::FarmAnimalSpawnVariants,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
        chicken_egg_time: Option<i32>,
        moon: Option<&native_resources::moon_phase::Environment>,
    ) -> Result<super::GeneratedEntityAddition> {
        self.prepare_farm_animal_with(
            planner,
            variants,
            random,
            group,
            uuid,
            chicken_egg_time,
            |position, random, group| {
                batch.initialize_farm_animal_with_moon(
                    position, variants, random, group, false, moon,
                )
            },
        )
    }

    /// Prepare a farm animal against a caller-verified saved-world context.
    /// The environment must resolve the actual biome, static moon and structures.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_farm_animal_in_environment(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        variants: &native_resources::animal_variants::FarmAnimalSpawnVariants,
        environment: &mut impl native_resources::animal_variants::SpawnVariantEnvironment,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
        chicken_egg_time: Option<i32>,
    ) -> Result<super::GeneratedEntityAddition> {
        self.prepare_farm_animal_with(
            planner,
            variants,
            random,
            group,
            uuid,
            chicken_egg_time,
            |_, random, group| variants.finalize_in_environment(environment, random, group, false),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_farm_animal_with(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        variants: &native_resources::animal_variants::FarmAnimalSpawnVariants,
        random: &mut native_resources::worldgen_region_random::RegionRandom,
        group: &mut native_resources::worldgen_region_random::AnimalGroupData,
        uuid: [i32; 4],
        chicken_egg_time: Option<i32>,
        initialize: impl FnOnce(
            [i32; 3],
            &mut native_resources::worldgen_region_random::RegionRandom,
            &mut native_resources::worldgen_region_random::AnimalGroupData,
        )
            -> Result<native_resources::animal_variants::FarmAnimalInitialization>,
    ) -> Result<super::GeneratedEntityAddition> {
        use native_resources::animal_variants::FarmAnimal;
        let species = match (
            self.attempt.entity.namespace.as_str(),
            self.attempt.entity.path.as_str(),
        ) {
            ("minecraft", "pig") => FarmAnimal::Pig,
            ("minecraft", "cow") => FarmAnimal::Cow,
            ("minecraft", "chicken") => FarmAnimal::Chicken,
            _ => anyhow::bail!("pending creature is not a supported farm animal"),
        };
        ensure!(
            variants.species() == species,
            "farm animal registry does not match creature"
        );
        ensure!(
            self.obstruction_passed && !self.rejected && !self.finalized,
            "animal is not ready for finalization"
        );
        ensure!(
            planner.created_attempt() == Some(self.attempt.clone()),
            "constructed animal is no longer pending"
        );
        let geometry =
            self.collision_geometry(self.top.context("creature position is missing")?)?;
        let yaw = self
            .constructed_yaw
            .context("creature has not been constructed")?;
        let position = geometry_block_position(geometry)?.to_array();
        let mut next_random = random.clone();
        let mut next_group = *group;
        let initialized = initialize(position, &mut next_random, &mut next_group)?;
        let tag = super::draft_fresh_farm_animal(
            species,
            uuid,
            geometry.position,
            yaw,
            variants.default_variant(),
            &initialized,
            chicken_egg_time,
        )?;
        let mut next_planner = planner.clone();
        next_planner.finish_entity(true)?;
        *planner = next_planner;
        *random = next_random;
        *group = next_group;
        self.finalized = true;
        Ok(super::GeneratedEntityAddition {
            block_position: position,
            record: super::GeneratedEntityRecord::Saved(tag),
        })
    }

    /// Resolve one pending planner attempt against generated blocks. Missing
    /// heightmap inputs or unsupported block states return an error without
    /// advancing the planner. The caller still checks collision and mob rules.
    pub fn poll(
        &mut self,
        planner: &mut ChunkCreatureSpawner,
        world: &mut GeneratedMobPlacementView<'_>,
        budget: usize,
    ) -> Result<GeneratedCreatureProbeProgress> {
        ensure!(!self.rejected, "creature probe was already rejected");
        ensure!(
            planner.next(0)? == CreatureSpawnProgress::Attempt(self.attempt.clone()),
            "creature planner attempt changed"
        );
        if self.top.is_none() {
            self.top = self.top_search.poll(world, budget)?;
            if self.top.is_none() {
                return Ok(GeneratedCreatureProbeProgress::Pending);
            }
        } else if budget == 0 {
            return Ok(GeneratedCreatureProbeProgress::Pending);
        }
        let top = self.top.expect("top position was resolved");
        if !self.can_summon
            || !native_resources::mob_spawn_placement::on_ground_spawn_position_ok_for_entity(
                world,
                top,
                &self.attempt.entity,
            )?
        {
            planner.reject(AttemptRejection::Placement)?;
            self.rejected = true;
            return Ok(GeneratedCreatureProbeProgress::Rejected);
        }
        self.placement_passed = true;
        Ok(GeneratedCreatureProbeProgress::NeedsCollision(top))
    }
}

fn geometry_block_position(
    geometry: native_resources::worldgen_mob_geometry::CreatureSpawnGeometry,
) -> Result<IVec3> {
    let coords = geometry.position;
    ensure!(
        coords.iter().all(|v| v.is_finite()
            && v.floor() >= f64::from(i32::MIN)
            && v.floor() <= f64::from(i32::MAX)),
        "creature rule position overflow"
    );
    Ok(IVec3::new(
        coords[0].floor() as i32,
        coords[1].floor() as i32,
        coords[2].floor() as i32,
    ))
}

enum PlacementSource<'a> {
    Fresh(&'a FreshTerrainBatch),
    Captured {
        terrain: &'a super::CarvedTerrainWorld,
        light: &'a native_world::generation_light::VisibleLightSnapshot,
        registry: &'a native_resources::block_registry::GeneratedBlockRegistry,
        ambient_light: f32,
    },
}

#[derive(Clone, Copy)]
enum PlacementBlockFacts {
    Common(MobSpawnBlockFacts),
    Leaves { waterlogged: bool },
}

struct PrimedMobHeightmaps {
    original: Option<Arc<super::ore::FinalHeightmaps>>,
    updated: super::ore::FinalHeightmaps,
}

/// Identity of a chunk's captured generation heightmaps.
#[derive(Clone)]
pub struct GeneratedHeightmapRevision {
    source: Arc<World>,
    position: ChunkPos,
    maps: Option<Arc<super::ore::FinalHeightmaps>>,
}

impl GeneratedHeightmapRevision {
    pub fn is_same_terrain(&self, terrain: &super::CarvedTerrainWorld) -> bool {
        Arc::ptr_eq(&self.source, &terrain.world)
    }

    pub fn is_current(&self, terrain: &super::CarvedTerrainWorld) -> bool {
        self.is_same_terrain(terrain)
            && match (&self.maps, terrain.final_heightmaps.get(&self.position)) {
                (None, None) => true,
                (Some(before), Some(current)) => Arc::ptr_eq(before, current),
                _ => false,
            }
    }

    /// Retain this chunk's map identity across a proven append-only terrain
    /// expansion. Spawn inputs and observed light require separate checks.
    pub fn rebase_after_append(
        &self,
        proof: &super::GeneratedTerrainAppendProof,
        before: &super::CarvedTerrainWorld,
        after: &super::CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world)
                && Arc::ptr_eq(&proof.after, &after.world)
                && self.is_current(before),
            "heightmap append proof is stale"
        );
        self.rebase_unchanged_chunk(before, after)
    }

    /// Retain the map revision only if this chunk was not changed by the
    /// reconciled feature pass. Historical spawn and light inputs still need
    /// independent validation by the caller.
    pub fn rebase_after_light_invariant_features(
        &self,
        proof: &super::GeneratedLightInvariantFeatureProof,
        before: &super::CarvedTerrainWorld,
        after: &super::CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world)
                && Arc::ptr_eq(&proof.after, &after.world)
                && self.is_current(before),
            "feature heightmap proof is stale"
        );
        self.rebase_unchanged_chunk(before, after)
    }

    /// Retain an earlier heightmap only when the reconciled feature pass did
    /// not change this chunk or its maps. Light and spawn ordering still need
    /// independent validation by the caller.
    pub fn rebase_after_features_without_light_tasks(
        &self,
        proof: &super::GeneratedNoLightTaskFeatureProof,
        before: &super::CarvedTerrainWorld,
        after: &super::CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            Arc::ptr_eq(&proof.before, &before.world)
                && Arc::ptr_eq(&proof.after, &after.world)
                && self.is_current(before),
            "feature heightmap proof is stale"
        );
        self.rebase_unchanged_chunk(before, after)
    }

    fn rebase_unchanged_chunk(
        &self,
        before: &super::CarvedTerrainWorld,
        after: &super::CarvedTerrainWorld,
    ) -> Result<Self> {
        ensure!(
            before
                .world
                .chunks
                .get(&self.position)
                .is_some_and(|chunk| {
                    after
                        .world
                        .chunks
                        .get(&self.position)
                        .is_some_and(|next| Arc::ptr_eq(chunk, next))
                })
                && match (&self.maps, after.final_heightmaps.get(&self.position)) {
                    (None, None) => true,
                    (Some(before), Some(after)) => Arc::ptr_eq(before, after),
                    _ => false,
                },
            "heightmap or chunk changed during terrain transition"
        );
        Ok(Self {
            source: Arc::clone(&after.world),
            position: self.position,
            maps: self.maps.clone(),
        })
    }
}

/// Unpublished lazy heightmap priming tied to a single terrain snapshot.
/// A first query primes every column, as Java's ProtoChunk.getHeight does.
pub struct GeneratedMobHeightmapPriming {
    source: Arc<World>,
    min_y: i32,
    max_y: i32,
    entries: BTreeMap<ChunkPos, PrimedMobHeightmaps>,
}

fn heightmap_index(kind: MobSpawnHeightmap) -> usize {
    match kind {
        MobSpawnHeightmap::WorldSurface => 0,
        MobSpawnHeightmap::OceanFloor => 1,
        MobSpawnHeightmap::MotionBlocking => 2,
        MobSpawnHeightmap::MotionBlockingNoLeaves => 3,
    }
}

impl GeneratedMobHeightmapPriming {
    fn matches_terrain(&self, terrain: &super::CarvedTerrainWorld) -> bool {
        Arc::ptr_eq(&self.source, &terrain.world)
            && self.entries.iter().all(|(pos, entry)| {
                match (&entry.original, terrain.final_heightmaps.get(pos)) {
                    (None, None) => true,
                    (Some(original), Some(current)) => Arc::ptr_eq(original, current),
                    _ => false,
                }
            })
    }

    /// Check whether this unpublished history can still be applied.
    pub fn is_current(&self, terrain: &super::CarvedTerrainWorld) -> bool {
        self.matches_terrain(terrain)
    }

    /// Whether any previously missing map was actually initialized.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Query one position, priming its complete missing protochunk map in the
    /// private history. The captured terrain itself is not modified.
    pub fn height(
        &mut self,
        terrain: &super::CarvedTerrainWorld,
        x: i32,
        z: i32,
        kind: MobSpawnHeightmap,
        tags: &native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<i32> {
        ensure!(
            self.matches_terrain(terrain),
            "mob heightmap priming is stale"
        );
        let pos = ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        let index = heightmap_index(kind);
        let column = (x.rem_euclid(16) + z.rem_euclid(16) * 16) as usize;
        if let Some(entry) = self.entries.get(&pos) {
            if entry.updated.primed & (1 << index) != 0 {
                return Ok(entry.updated.values[index][column]);
            }
        } else if let Some(height) = terrain.primed_mob_spawn_height(x, z, kind)? {
            return Ok(height);
        }
        let chunk = self
            .source
            .chunks
            .get(&pos)
            .context("mob heightmap chunk is missing")?;
        ensure!(
            self.min_y.rem_euclid(16) == 0 && self.max_y.rem_euclid(16) == 0,
            "invalid mob heightmap bounds"
        );
        let mut values = [self.min_y; 256];
        let mut pending = [true; 256];
        let mut remaining = pending.len();
        let mut predicates = BTreeMap::new();
        let mut matches = |id| -> Result<bool> {
            if let Some(&matches) = predicates.get(&id) {
                return Ok(matches);
            }
            let state = self
                .source
                .state(id)
                .context("mob heightmap state is missing")?;
            let result = unprimed_heightmap_matches(state, kind, tags)?;
            predicates.insert(id, result);
            Ok(result)
        };
        for section_y in (self.min_y.div_euclid(16)..self.max_y.div_euclid(16)).rev() {
            let section = chunk
                .sections
                .get(&i8::try_from(section_y)?)
                .context("mob heightmap section is missing")?;
            let blocks = section
                .blocks
                .as_ref()
                .context("mob heightmap blocks are missing")?;
            let first = blocks[0];
            if blocks.iter().all(|&id| id == first) {
                if matches(first)? {
                    for column in 0..256 {
                        if pending[column] {
                            values[column] = section_y * 16 + 16;
                        }
                    }
                    break;
                }
                continue;
            }
            for column in 0..256 {
                if !pending[column] {
                    continue;
                }
                for local_y in (0..16usize).rev() {
                    let id = blocks[column + local_y * 256];
                    if matches(id)? {
                        values[column] = section_y * 16 + local_y as i32 + 1;
                        pending[column] = false;
                        remaining -= 1;
                        break;
                    }
                }
            }
            if remaining == 0 {
                break;
            }
        }
        let entry = self.entries.entry(pos).or_insert_with(|| {
            let original = terrain.final_heightmaps.get(&pos).cloned();
            let updated =
                original
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| super::ore::FinalHeightmaps {
                        values: Box::new([[self.min_y; 256]; 4]),
                        primed: 0,
                    });
            PrimedMobHeightmaps { original, updated }
        });
        entry.updated.values[index] = values;
        entry.updated.primed |= 1 << index;
        Ok(values[column])
    }
}

impl super::CarvedTerrainWorld {
    pub fn mob_heightmap_revision(&self, position: ChunkPos) -> Result<GeneratedHeightmapRevision> {
        ensure!(
            self.world.chunks.contains_key(&position),
            "mob heightmap chunk is missing"
        );
        Ok(GeneratedHeightmapRevision {
            source: self.snapshot(),
            position,
            maps: self.final_heightmaps.get(&position).cloned(),
        })
    }

    /// Prepare a private heightmap history without changing the terrain.
    pub fn mob_heightmap_priming(&self) -> Result<GeneratedMobHeightmapPriming> {
        let max_y = self
            .min_y
            .checked_add(self.height)
            .context("mob heightmap bounds overflow")?;
        ensure!(self.height > 0, "invalid mob heightmap bounds");
        Ok(GeneratedMobHeightmapPriming {
            source: self.snapshot(),
            min_y: self.min_y,
            max_y,
            entries: BTreeMap::new(),
        })
    }

    /// Commit all primed maps together; unrelated and already primed maps are
    /// retained exactly. A stale source leaves every chunk unchanged.
    pub fn apply_mob_heightmap_priming(
        &mut self,
        priming: &GeneratedMobHeightmapPriming,
    ) -> Result<()> {
        ensure!(
            priming.matches_terrain(self),
            "mob heightmap priming is stale"
        );
        for (&position, entry) in &priming.entries {
            self.final_heightmaps
                .insert(position, Arc::new(entry.updated.clone()));
        }
        Ok(())
    }
}

/// Checks the terrain actually read by a resumed spawn against the private
/// postprocessing revision, including the converted chunk's heightmaps.
#[derive(Clone)]
pub struct GeneratedCreatureTerrainGuard {
    world: Arc<World>,
    converted_chunks: Arc<BTreeSet<ChunkPos>>,
    changed_heights: Arc<BTreeMap<(i32, i32), [i32; 4]>>,
    min_y: i32,
}

impl GeneratedCreatureTerrainGuard {
    pub(super) fn new(
        world: Arc<World>,
        converted_chunks: BTreeSet<ChunkPos>,
        changed_heights: BTreeMap<(i32, i32), [i32; 4]>,
        min_y: i32,
    ) -> Self {
        Self {
            world,
            converted_chunks: Arc::new(converted_chunks),
            changed_heights: Arc::new(changed_heights),
            min_y,
        }
    }

    pub(super) fn check_block(&self, position: IVec3, expected: &BlockState) -> Result<()> {
        ensure!(
            self.world.block(position.x, position.y, position.z) == Some(expected),
            "postprocessing changed creature spawn block at {position:?}"
        );
        Ok(())
    }

    pub(super) fn check_height(
        &self,
        x: i32,
        z: i32,
        kind: MobSpawnHeightmap,
        primed: bool,
        height: i32,
    ) -> Result<()> {
        let index = match kind {
            MobSpawnHeightmap::WorldSurface => 0,
            MobSpawnHeightmap::OceanFloor => 1,
            MobSpawnHeightmap::MotionBlocking => 2,
            MobSpawnHeightmap::MotionBlockingNoLeaves => 3,
        };
        let chunk = ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        // Conversion copies already-primed maps and initializes missing FULL
        // maps to zero. Only edited columns can subsequently change them.
        let converted = self
            .changed_heights
            .get(&(x, z))
            .map(|heights| heights[index])
            .or_else(|| (!primed && self.converted_chunks.contains(&chunk)).then_some(self.min_y));
        ensure!(
            converted.is_none_or(|converted| converted == height),
            "postprocessing changed creature spawn height at ({x}, {z})"
        );
        Ok(())
    }
}

pub struct GeneratedMobPlacementView<'a> {
    source: PlacementSource<'a>,
    world: Arc<World>,
    heightmap: MobSpawnHeightmap,
    border: RespawnBorder,
    prevent_inside: &'a BTreeSet<String>,
    height_tags: &'a native_resources::heightmap_tags::HeightmapTags,
    min_y: i32,
    max_y: i32,
    sea_level: i32,
    void_air: BlockState,
    last_facts: Option<(IVec3, PlacementBlockFacts)>,
    computed_heights: BTreeMap<(i32, i32), i32>,
    rule_light: BTreeMap<ChunkPos, native_world::generation_light::VisibleLightSnapshot>,
    fluid_states: BTreeMap<native_world::loaded::BlockStateId, bool>,
    terrain_guard: Option<GeneratedCreatureTerrainGuard>,
    heightmap_priming: Option<&'a mut GeneratedMobHeightmapPriming>,
}

impl<'a> GeneratedMobPlacementView<'a> {
    /// Tags must come from the same unchanged pack stack as the batch.
    pub fn new(
        batch: &'a FreshTerrainBatch,
        heightmap: MobSpawnHeightmap,
        border: RespawnBorder,
        prevent_inside: &'a BTreeSet<String>,
        height_tags: &'a native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<Self> {
        ensure!(
            batch.is_complete(),
            "finish generation before mob placement"
        );
        ensure!(border.is_valid(), "invalid mob spawn border");
        let world = batch.snapshot().context("generated terrain is missing")?;
        let (min_y, max_y) = batch.build_bounds()?;
        Ok(Self {
            source: PlacementSource::Fresh(batch),
            world,
            heightmap,
            border,
            prevent_inside,
            height_tags,
            min_y,
            max_y,
            sea_level: batch.sea_level(),
            void_air: BlockState {
                name: "minecraft:void_air".into(),
                properties: Default::default(),
            },
            last_facts: None,
            computed_heights: BTreeMap::new(),
            rule_light: BTreeMap::new(),
            fluid_states: BTreeMap::new(),
            terrain_guard: None,
            heightmap_priming: None,
        })
    }

    /// Read a frozen, already-lit intermediate terrain and a complete visible
    /// light revision. The caller must verify all inputs belong to one pack,
    /// world revision and dimension, and that the light remains current.
    #[allow(clippy::too_many_arguments)]
    pub fn from_captured_terrain(
        terrain: &'a super::CarvedTerrainWorld,
        light: &'a native_world::generation_light::VisibleLightSnapshot,
        registry: &'a native_resources::block_registry::GeneratedBlockRegistry,
        ambient_light: f32,
        min_y: i32,
        height: i32,
        sea_level: i32,
        heightmap: MobSpawnHeightmap,
        border: RespawnBorder,
        prevent_inside: &'a BTreeSet<String>,
        height_tags: &'a native_resources::heightmap_tags::HeightmapTags,
    ) -> Result<Self> {
        ensure!(border.is_valid(), "invalid mob spawn border");
        ensure!(
            height > 0
                && ambient_light.is_finite()
                && min_y == terrain.min_y
                && height == terrain.height,
            "invalid captured dimension"
        );
        let max_y = min_y
            .checked_add(height)
            .context("mob placement height overflow")?;
        ensure!(light.has_block_channel(), "captured block light is missing");
        Ok(Self {
            source: PlacementSource::Captured {
                terrain,
                light,
                registry,
                ambient_light,
            },
            world: terrain.snapshot(),
            heightmap,
            border,
            prevent_inside,
            height_tags,
            min_y,
            max_y,
            sea_level,
            void_air: BlockState {
                name: "minecraft:void_air".into(),
                properties: Default::default(),
            },
            last_facts: None,
            computed_heights: BTreeMap::new(),
            rule_light: BTreeMap::new(),
            fluid_states: BTreeMap::new(),
            terrain_guard: None,
            heightmap_priming: None,
        })
    }

    /// The caller must also verify the light-engine revision and input order.
    pub fn set_terrain_guard(&mut self, guard: GeneratedCreatureTerrainGuard) {
        // A prior fact lookup may have observed this position before the
        // guard was installed; force the next lookup to validate it again.
        self.last_facts = None;
        self.terrain_guard = Some(guard);
    }

    /// Preserve first-use priming for unconverted chunks in the caller's
    /// private spawn history. Converted FULL chunks already own their maps.
    pub fn set_heightmap_priming(
        &mut self,
        priming: &'a mut GeneratedMobHeightmapPriming,
    ) -> Result<()> {
        let PlacementSource::Captured { terrain, .. } = &self.source else {
            anyhow::bail!("heightmap priming requires captured terrain");
        };
        ensure!(
            priming.is_current(terrain),
            "mob heightmap priming is stale"
        );
        self.heightmap_priming = Some(priming);
        Ok(())
    }

    fn source_block(&self, pos: IVec3) -> Result<&BlockState> {
        let chunk = ChunkPos {
            x: pos.x.div_euclid(16),
            z: pos.z.div_euclid(16),
        };
        ensure!(
            self.world.chunks.contains_key(&chunk),
            "mob placement chunk is missing"
        );
        if pos.y < self.min_y || pos.y >= self.max_y {
            return Ok(&self.void_air);
        }
        self.world
            .block(pos.x, pos.y, pos.z)
            .context("mob placement block is missing")
    }

    fn block(&self, pos: IVec3) -> Result<&BlockState> {
        let state = self.source_block(pos)?;
        if pos.y < self.min_y || pos.y >= self.max_y {
            return Ok(state);
        }
        if let Some(guard) = &self.terrain_guard {
            guard.check_block(pos, state)?;
        }
        Ok(state)
    }
    fn block_facts(&mut self, pos: IVec3) -> Result<PlacementBlockFacts> {
        if let Some((cached_pos, facts)) = self.last_facts {
            if cached_pos == pos {
                return Ok(facts);
            }
        }
        let state = self.block(pos)?;
        let facts = if let Some(waterlogged) = mob_spawn_leaf_waterlogged(state) {
            PlacementBlockFacts::Leaves { waterlogged }
        } else {
            PlacementBlockFacts::Common(
                common_mob_spawn_block_facts(state)
                    .with_context(|| format!("unsupported mob spawn block state {state:?}"))?,
            )
        };
        self.last_facts = Some((pos, facts));
        Ok(facts)
    }

    fn facts(&mut self, pos: IVec3) -> Result<MobSpawnBlockFacts> {
        match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => Ok(facts),
            PlacementBlockFacts::Leaves { .. } => {
                anyhow::bail!(
                    "entity-dependent mob spawn block state {:?}",
                    self.block(pos)?
                )
            }
        }
    }

    fn rule_raw_brightness(&mut self, position: IVec3) -> Result<u8> {
        let chunk = ChunkPos {
            x: position.x.div_euclid(16),
            z: position.z.div_euclid(16),
        };
        if !self.rule_light.contains_key(&chunk) {
            let snapshot = match &self.source {
                PlacementSource::Fresh(batch) => batch.light_snapshot([chunk])?,
                PlacementSource::Captured { light, .. } => (*light).clone(),
            };
            self.rule_light.insert(chunk, snapshot);
        }
        self.rule_light[&chunk]
            .raw_brightness(position.to_array(), 0)
            .context("creature spawn light is unavailable")
    }

    #[cfg(test)]
    pub(super) fn set_rule_light_for_test(
        &mut self,
        pos: ChunkPos,
        light: native_world::generation_light::VisibleLightSnapshot,
    ) {
        self.rule_light.insert(pos, light);
    }

    #[cfg(test)]
    pub(super) fn set_sea_level_for_test(&mut self, sea_level: i32) {
        self.sea_level = sea_level;
    }
}

impl super::mob_obstruction::FluidScanWorld for GeneratedMobPlacementView<'_> {
    fn require_chunk(&mut self, pos: ChunkPos) -> Result<()> {
        ensure!(
            self.world.chunks.contains_key(&pos),
            "creature obstruction chunk is missing"
        );
        Ok(())
    }
    fn has_fluid(&mut self, pos: IVec3) -> Result<bool> {
        let id = self
            .world
            .block_id(pos.x, pos.y, pos.z)
            .context("creature obstruction block is missing")?;
        if let Some(guard) = &self.terrain_guard {
            let state = self
                .world
                .state(id)
                .context("creature obstruction state is missing")?;
            guard.check_block(pos, state)?;
        }
        if let Some(&fluid) = self.fluid_states.get(&id) {
            return Ok(fluid);
        }
        let state = self
            .world
            .state(id)
            .context("creature obstruction block state is missing")?;
        ensure!(
            match &self.source {
                PlacementSource::Fresh(batch) => batch
                    .generated_block_registry()?
                    .is_canonical_state(&state.name, &state.properties),
                PlacementSource::Captured { registry, .. } =>
                    registry.is_canonical_state(&state.name, &state.properties),
            },
            "unverified creature obstruction block state {state:?}"
        );
        let fluid = native_world::fluid::FluidState::from_block(state)
            .map_err(anyhow::Error::msg)?
            .is_some();
        self.fluid_states.insert(id, fluid);
        Ok(fluid)
    }
}

struct GeneratedGroundRuleWorld<'a, 'b> {
    view: &'a mut GeneratedMobPlacementView<'b>,
    tags: &'a native_resources::worldgen_mob_rules::GroundSpawnTags,
}

impl native_resources::worldgen_mob_rules::GroundCreatureSpawnWorld
    for GeneratedGroundRuleWorld<'_, '_>
{
    fn raw_brightness(&mut self, position: IVec3) -> Result<u8> {
        self.view.rule_raw_brightness(position)
    }
    fn tagged_ground(
        &mut self,
        position: IVec3,
        tag: native_resources::worldgen_mob_rules::GroundSpawnTag,
    ) -> Result<bool> {
        Ok(self.tags.contains(tag, &self.view.block(position)?.name))
    }
    fn sea_level(&mut self) -> Result<i32> {
        Ok(self.view.sea_level)
    }
}

impl native_resources::worldgen_mob_rules::AnimalInstanceSpawnWorld
    for GeneratedMobPlacementView<'_>
{
    fn is_grass_block(&mut self, position: IVec3) -> Result<bool> {
        Ok(self.block(position)?.name == "minecraft:grass_block")
    }
    fn raw_brightness(&mut self, position: IVec3) -> Result<u8> {
        self.rule_raw_brightness(position)
    }
    fn ambient_light(&mut self) -> Result<f32> {
        match &self.source {
            PlacementSource::Fresh(batch) => batch.ambient_light(),
            PlacementSource::Captured { ambient_light, .. } => Ok(*ambient_light),
        }
    }
}

impl MobPlacementWorld for GeneratedMobPlacementView<'_> {
    fn height(&mut self, x: i32, z: i32) -> Result<i32> {
        let primed = match &self.source {
            PlacementSource::Fresh(batch) => batch.primed_mob_spawn_height(x, z, self.heightmap)?,
            PlacementSource::Captured { terrain, .. } => {
                terrain.primed_mob_spawn_height(x, z, self.heightmap)?
            }
        };
        let chunk = ChunkPos {
            x: x.div_euclid(16),
            z: z.div_euclid(16),
        };
        let converted = self
            .terrain_guard
            .as_ref()
            .is_some_and(|guard| guard.converted_chunks.contains(&chunk));
        let height = if let Some(height) = primed {
            height
        } else if !converted && self.heightmap_priming.is_some() {
            let PlacementSource::Captured { terrain, .. } = &self.source else {
                unreachable!("heightmap priming requires captured terrain");
            };
            self.heightmap_priming.as_deref_mut().unwrap().height(
                terrain,
                x,
                z,
                self.heightmap,
                self.height_tags,
            )?
        } else if let Some(&height) = self.computed_heights.get(&(x, z)) {
            height
        } else {
            // This scan resolves one source heightmap value. Its individual
            // block reads are not exposed to the spawn; compare the final
            // value with the converted map before returning it instead.
            let mut height = self.min_y;
            for y in (self.min_y..self.max_y).rev() {
                let state = self.source_block(IVec3::new(x, y, z))?;
                if unprimed_heightmap_matches(state, self.heightmap, self.height_tags)? {
                    height = y + 1;
                    break;
                }
            }
            self.computed_heights.insert((x, z), height);
            height
        };
        if let Some(guard) = &self.terrain_guard {
            guard.check_height(x, z, self.heightmap, primed.is_some(), height)?;
        }
        Ok(height)
    }
    fn is_air(&mut self, pos: IVec3) -> Result<bool> {
        Ok(match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => facts.air,
            PlacementBlockFacts::Leaves { .. } => false,
        })
    }
    fn pathfindable_land(&mut self, pos: IVec3) -> Result<bool> {
        Ok(match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => facts.pathfindable_land,
            PlacementBlockFacts::Leaves { .. } => false,
        })
    }
    fn within_border(&mut self, pos: IVec3) -> Result<bool> {
        Ok(f64::from(pos.x) >= self.border.min_x
            && f64::from(pos.x) < self.border.max_x
            && f64::from(pos.z) >= self.border.min_z
            && f64::from(pos.z) < self.border.max_z)
    }
    fn valid_spawn_support(&mut self, pos: IVec3) -> Result<bool> {
        Ok(self.facts(pos)?.valid_support)
    }
    fn valid_spawn_support_for_entity(&mut self, pos: IVec3, entity: &ResourceId) -> Result<bool> {
        match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => Ok(facts.valid_support),
            PlacementBlockFacts::Leaves { .. } => {
                mob_spawn_leaf_support(self.block(pos)?, &entity.namespace, &entity.path)
                    .context("unsupported entity-specific leaf spawn support")
            }
        }
    }
    fn full_collision(&mut self, pos: IVec3) -> Result<bool> {
        Ok(match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => facts.full_collision,
            PlacementBlockFacts::Leaves { .. } => true,
        })
    }
    fn signal_source(&mut self, pos: IVec3) -> Result<bool> {
        Ok(self.facts(pos)?.signal_source)
    }
    fn fluid_empty(&mut self, pos: IVec3) -> Result<bool> {
        Ok(match self.block_facts(pos)? {
            PlacementBlockFacts::Common(facts) => facts.fluid_empty,
            PlacementBlockFacts::Leaves { waterlogged } => !waterlogged,
        })
    }
    fn prevents_mob_spawning(&mut self, pos: IVec3) -> Result<bool> {
        Ok(self.prevent_inside.contains(&self.block(pos)?.name))
    }
    fn dangerous_to_entity(&mut self, pos: IVec3) -> Result<bool> {
        Ok(self.facts(pos)?.dangerous)
    }
}

fn unprimed_heightmap_matches(
    state: &BlockState,
    kind: MobSpawnHeightmap,
    tags: &native_resources::heightmap_tags::HeightmapTags,
) -> Result<bool> {
    let air = matches!(
        state.name.as_str(),
        "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    );
    if air {
        ensure!(state.properties.is_empty(), "malformed air block state");
        return Ok(false);
    }
    if kind == MobSpawnHeightmap::WorldSurface {
        return Ok(true);
    }
    let motion = tags.for_block(&state.name)?;
    let blocks_motion = match kind {
        MobSpawnHeightmap::OceanFloor | MobSpawnHeightmap::MotionBlocking => motion.blocks_motion,
        MobSpawnHeightmap::MotionBlockingNoLeaves => motion.blocks_motion_no_leaves,
        MobSpawnHeightmap::WorldSurface => unreachable!(),
    };
    if blocks_motion || kind == MobSpawnHeightmap::OceanFloor {
        return Ok(blocks_motion);
    }
    if let Some(waterlogged) = mob_spawn_leaf_waterlogged(state) {
        return Ok(waterlogged);
    }
    let facts = common_mob_spawn_block_facts(state)
        .with_context(|| format!("unsupported fluid state in mob heightmap: {state:?}"))?;
    Ok(!facts.fluid_empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_resources::{heightmap_tags::HeightmapTags, packs::ResourceProvider};

    struct Data;
    impl ResourceProvider for Data {
        fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn read_data(&mut self, path: &str) -> Result<Option<Vec<u8>>> {
            Ok(match path {
                "data/minecraft/tags/block/blocks_motion_in_heightmap.json" => {
                    Some(br#"{"values":["minecraft:stone","minecraft:oak_leaves"]}"#.to_vec())
                }
                "data/minecraft/tags/block/blocks_motion_in_heightmap_no_leaves.json" => {
                    Some(br#"{"values":["minecraft:stone"]}"#.to_vec())
                }
                _ => None,
            })
        }
    }
    fn state(name: &str, property: Option<(&str, &str)>) -> BlockState {
        BlockState {
            name: format!("minecraft:{name}"),
            properties: property
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    fn priming_fixture() -> (super::super::CarvedTerrainWorld, HeightmapTags, ChunkPos) {
        use native_world::loaded::{BLOCK_COUNT, Chunk, Section};
        let pos = ChunkPos { x: -1, z: 0 };
        let mut world = World::new("minecraft:overworld");
        let air = world.intern_state(state("air", None));
        let stone = world.intern_state(state("stone", None));
        let water = world.intern_state(state("water", Some(("level", "0"))));
        let mut lower = Box::new([air; BLOCK_COUNT]);
        lower[15 * 256] = stone;
        lower[1 + 7 * 256] = water;
        let section = |blocks| {
            Arc::new(Section {
                blocks: Some(blocks),
                biomes: None,
                block_light: None,
                sky_light: None,
            })
        };
        world.chunks.insert(
            pos,
            Arc::new(Chunk {
                position: pos,
                status: Some("minecraft:light".into()),
                block_light_correct: false,
                sections: BTreeMap::from([
                    (-1, section(lower)),
                    (0, section(Box::new([air; BLOCK_COUNT]))),
                ]),
            }),
        );
        let terrain = super::super::CarvedTerrainWorld::new(super::super::MaterializedTerrain {
            world,
            position: pos,
            seed: 42,
            min_y: -16,
            height: 32,
            postprocessing: vec![false; 8192].into(),
            noise_postprocessing: None,
            surface_postprocessing: None,
            carver_postprocessing: None,
        });
        let registry = ["air", "stone", "water", "short_grass", "oak_leaves"]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let tags = HeightmapTags::load(&mut Data, &registry).unwrap();
        (terrain, tags, pos)
    }

    #[test]
    fn mob_priming_records_every_column_and_rejects_stale_terrain() {
        let (mut terrain, tags, pos) = priming_fixture();
        let before_maps = terrain.mob_heightmap_revision(pos).unwrap();
        let mut history = terrain.mob_heightmap_priming().unwrap();
        let kind = MobSpawnHeightmap::MotionBlockingNoLeaves;
        assert_eq!(history.height(&terrain, -16, 0, kind, &tags).unwrap(), 0);
        assert_eq!(history.height(&terrain, -15, 0, kind, &tags).unwrap(), -8);
        assert_eq!(history.height(&terrain, -14, 0, kind, &tags).unwrap(), -16);
        assert!(
            terrain
                .primed_mob_spawn_height(-16, 0, kind)
                .unwrap()
                .is_none()
        );
        assert!(!history.is_empty());
        terrain.apply_mob_heightmap_priming(&history).unwrap();
        assert!(!before_maps.is_current(&terrain));
        for (x, expected) in [(-16, 0), (-15, -8), (-14, -16)] {
            assert_eq!(
                terrain.primed_mob_spawn_height(x, 0, kind).unwrap(),
                Some(expected)
            );
        }
        assert!(terrain.apply_mob_heightmap_priming(&history).is_err());

        let mut preserving = terrain.mob_heightmap_priming().unwrap();
        let ocean = MobSpawnHeightmap::OceanFloor;
        assert_eq!(
            preserving.height(&terrain, -15, 0, ocean, &tags).unwrap(),
            -16
        );
        terrain.apply_mob_heightmap_priming(&preserving).unwrap();
        assert_eq!(
            terrain.primed_mob_spawn_height(-15, 0, kind).unwrap(),
            Some(-8)
        );
        assert_eq!(
            terrain.primed_mob_spawn_height(-15, 0, ocean).unwrap(),
            Some(-16)
        );

        let mut stale = terrain.mob_heightmap_priming().unwrap();
        let other = MobSpawnHeightmap::WorldSurface;
        assert_eq!(stale.height(&terrain, -15, 0, other, &tags).unwrap(), -8);
        let snapshot = terrain.snapshot();
        let changed = Arc::make_mut(&mut terrain.world);
        let stone = changed.intern_state(state("stone", None));
        changed.set_block_id(-15, -9, 0, stone).unwrap();
        assert!(!Arc::ptr_eq(&snapshot, &terrain.snapshot()));
        assert!(terrain.apply_mob_heightmap_priming(&stale).is_err());
        assert_eq!(
            terrain.primed_mob_spawn_height(-15, 0, other).unwrap(),
            None
        );
        assert_eq!(
            terrain.primed_mob_spawn_height(-15, 0, kind).unwrap(),
            Some(-8)
        );
        assert!(terrain.final_heightmaps.contains_key(&pos));
    }

    #[test]
    fn conflicting_mob_priming_keeps_the_first_map() {
        let (mut terrain, tags, pos) = priming_fixture();
        let mut first = terrain.mob_heightmap_priming().unwrap();
        let mut second = terrain.mob_heightmap_priming().unwrap();
        first
            .height(&terrain, -16, 0, MobSpawnHeightmap::WorldSurface, &tags)
            .unwrap();
        second
            .height(&terrain, -16, 0, MobSpawnHeightmap::OceanFloor, &tags)
            .unwrap();
        terrain.apply_mob_heightmap_priming(&first).unwrap();
        assert!(!second.is_current(&terrain));
        assert!(terrain.apply_mob_heightmap_priming(&second).is_err());
        assert_eq!(
            terrain
                .primed_mob_spawn_height(-16, 0, MobSpawnHeightmap::WorldSurface)
                .unwrap(),
            Some(0)
        );
        assert_eq!(
            terrain
                .primed_mob_spawn_height(-16, 0, MobSpawnHeightmap::OceanFloor)
                .unwrap(),
            None
        );
        assert!(terrain.final_heightmaps.contains_key(&pos));
    }

    #[test]
    fn failed_mob_priming_does_not_record_a_partial_map() {
        let (mut terrain, tags, _) = priming_fixture();
        let world = Arc::make_mut(&mut terrain.world);
        let unknown = world.intern_state(state("unsupported", None));
        world.set_block_id(-1, -1, 15, unknown).unwrap();
        let mut history = terrain.mob_heightmap_priming().unwrap();
        let kind = MobSpawnHeightmap::MotionBlockingNoLeaves;
        assert!(history.height(&terrain, -16, 0, kind, &tags).is_err());
        assert!(history.is_empty());
        assert_eq!(terrain.primed_mob_spawn_height(-16, 0, kind).unwrap(), None);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn mob_priming_matches_all_java_heightmap_columns() {
        let java = super::super::postprocessing_world::tests::java_results_with_args(
            "CreatureHeightmapPrimingOracle",
            include_str!("../../tests/java/CreatureHeightmapPrimingOracle.java"),
            &[],
        );
        let kinds = [
            (MobSpawnHeightmap::WorldSurface, "WORLD_SURFACE"),
            (MobSpawnHeightmap::OceanFloor, "OCEAN_FLOOR"),
            (MobSpawnHeightmap::MotionBlocking, "MOTION_BLOCKING"),
            (
                MobSpawnHeightmap::MotionBlockingNoLeaves,
                "MOTION_BLOCKING_NO_LEAVES",
            ),
        ];
        let mut actual = Vec::new();
        for (kind, name) in kinds {
            let (terrain, tags, pos) = priming_fixture();
            let mut history = terrain.mob_heightmap_priming().unwrap();
            history.height(&terrain, -16, 0, kind, &tags).unwrap();
            let values = &history.entries[&pos].updated.values[heightmap_index(kind)];
            let mut line = name.to_string();
            for value in values {
                line.push_str(&format!(" {value}"));
            }
            actual.push(line);
        }
        assert_eq!(java, actual);
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3"]
    fn captured_creature_height_records_unconverted_map_priming() -> Result<()> {
        use native_world::generation_light::VisibleLightSnapshot;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = native_resources::packs::ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let (mut terrain, tags, pos) = priming_fixture();
        let light = VisibleLightSnapshot::new(true, false);
        let border = RespawnBorder {
            min_x: -100.0,
            max_x: 100.0,
            min_z: -100.0,
            max_z: 100.0,
        };
        let prevent_inside = BTreeSet::new();
        let kind = MobSpawnHeightmap::MotionBlockingNoLeaves;
        let mut history = terrain.mob_heightmap_priming()?;
        {
            let mut view = GeneratedMobPlacementView::from_captured_terrain(
                &terrain,
                &light,
                &registry,
                0.0,
                -16,
                32,
                0,
                kind,
                border,
                &prevent_inside,
                &tags,
            )?;
            view.set_heightmap_priming(&mut history)?;
            assert_eq!(view.height(-16, 0)?, 0);
            assert_eq!(view.height(-15, 0)?, -8);
        }
        assert!(!history.is_empty());
        assert_eq!(terrain.primed_mob_spawn_height(-15, 0, kind)?, None);
        terrain.apply_mob_heightmap_priming(&history)?;
        assert_eq!(terrain.primed_mob_spawn_height(-15, 0, kind)?, Some(-8));

        let (terrain, _, _) = priming_fixture();
        let mut converted_history = terrain.mob_heightmap_priming()?;
        {
            let mut view = GeneratedMobPlacementView::from_captured_terrain(
                &terrain,
                &light,
                &registry,
                0.0,
                -16,
                32,
                0,
                kind,
                border,
                &prevent_inside,
                &tags,
            )?;
            view.set_terrain_guard(GeneratedCreatureTerrainGuard::new(
                terrain.snapshot(),
                BTreeSet::from([pos]),
                BTreeMap::new(),
                -16,
            ));
            view.set_heightmap_priming(&mut converted_history)?;
            assert!(view.height(-16, 0).is_err());
        }
        assert!(converted_history.is_empty());
        Ok(())
    }
    #[test]
    fn missing_heightmap_predicates_follow_active_tags_and_fluid_state() {
        let registry = ["air", "stone", "water", "short_grass", "oak_leaves"]
            .into_iter()
            .map(|name| format!("minecraft:{name}"))
            .collect();
        let tags = HeightmapTags::load(&mut Data, &registry).unwrap();
        let kinds = [
            MobSpawnHeightmap::WorldSurface,
            MobSpawnHeightmap::OceanFloor,
            MobSpawnHeightmap::MotionBlocking,
            MobSpawnHeightmap::MotionBlockingNoLeaves,
        ];
        for (state, expected) in [
            (state("air", None), [false, false, false, false]),
            (state("stone", None), [true, true, true, true]),
            (
                state("water", Some(("level", "0"))),
                [true, false, true, true],
            ),
            (state("short_grass", None), [true, false, false, false]),
        ] {
            for (kind, expected) in kinds.into_iter().zip(expected) {
                assert_eq!(
                    unprimed_heightmap_matches(&state, kind, &tags).unwrap(),
                    expected,
                    "{state:?} {kind:?}"
                );
            }
        }
        let leaves = state("oak_leaves", None);
        assert!(
            unprimed_heightmap_matches(&leaves, MobSpawnHeightmap::MotionBlocking, &tags).unwrap()
        );
        assert!(
            unprimed_heightmap_matches(&leaves, MobSpawnHeightmap::MotionBlockingNoLeaves, &tags)
                .is_err()
        );
        for waterlogged in ["false", "true"] {
            let mut leaves = state("oak_leaves", None);
            leaves.properties = [
                ("distance".into(), "3".into()),
                ("persistent".into(), "false".into()),
                ("waterlogged".into(), waterlogged.into()),
            ]
            .into();
            assert_eq!(
                unprimed_heightmap_matches(
                    &leaves,
                    MobSpawnHeightmap::MotionBlockingNoLeaves,
                    &tags
                )
                .unwrap(),
                waterlogged == "true"
            );
        }
        assert!(
            unprimed_heightmap_matches(
                &state("unknown", None),
                MobSpawnHeightmap::OceanFloor,
                &tags
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn unprimed_predicates_match_java_heightmap_types() {
        use serde_json::Value;
        use std::{path::PathBuf, process::Command};
        let registry = [
            "air",
            "stone",
            "water",
            "short_grass",
            "oak_leaves",
            "grass_block",
            "redstone_ore",
            "seagrass",
        ]
        .into_iter()
        .map(|name| format!("minecraft:{name}"))
        .collect();
        let tags = HeightmapTags::load(&mut Data, &registry).unwrap();
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
            .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let source = temp.path().join("MobUnprimedHeightOracle.java");
        std::fs::write(
            &source,
            include_str!("../../tests/java/MobUnprimedHeightOracle.java"),
        )
        .unwrap();
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg(&source));
        let output = temp.path().join("output.json");
        run(Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&cp)
            .arg("MobUnprimedHeightOracle")
            .arg(&output));
        let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        let kinds = [
            MobSpawnHeightmap::WorldSurface,
            MobSpawnHeightmap::OceanFloor,
            MobSpawnHeightmap::MotionBlocking,
            MobSpawnHeightmap::MotionBlockingNoLeaves,
        ];
        let mut checked = 0;
        for row in rows {
            let state = BlockState {
                name: row["name"].as_str().unwrap().into(),
                properties: serde_json::from_value(row["properties"].clone()).unwrap(),
            };
            for (index, kind) in kinds.into_iter().enumerate() {
                match unprimed_heightmap_matches(&state, kind, &tags) {
                    Ok(actual) => {
                        assert_eq!(
                            actual,
                            row["matches"][index].as_bool().unwrap(),
                            "{state:?} {kind:?}"
                        );
                        checked += 1;
                    }
                    Err(_) => assert_eq!(state.name, "minecraft:oak_leaves"),
                }
            }
        }
        assert!(checked > 150, "only {checked} predicates checked");
    }
}
