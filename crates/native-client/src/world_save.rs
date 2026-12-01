//! Prepare checked, nonblocking saves for a loaded world session.
//!
//! This adapter verifies the resources and recorded terrain edits used by the
//! partial save flow. Complete gameplay coverage must still be established
//! before exposing it as a general-purpose world save.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use native_persistence::{
    edit::BlockChange,
    save::{WorldSavePlan, WorldSessionGuard},
    world::DimensionId,
};
use native_resources::{
    block_registry::GeneratedBlockRegistry, datapack_snapshot::DataPackSnapshot,
    datapacks::DataPackSettings, heightmap_tags::HeightmapTags, packs::ResourceStack,
};
use native_session::{GameSession, loaded::LoadedSession, save_flow::PartialSaveFlow};
use native_world::{
    fluid::FluidState,
    loaded::{BlockEdit, BlockPosition, BlockState},
};

pub(crate) struct WorldSaveContext {
    world_dir: PathBuf,
    dimension: DimensionId,
    guard: WorldSessionGuard,
    snapshot: Arc<DataPackSnapshot>,
    selection: DataPackSettings,
    tags: Arc<HeightmapTags>,
    registry: Arc<GeneratedBlockRegistry>,
}

/// Real-world writes remain disabled until the complete gameplay effects of a
/// session can be proven and round-tripped against Java 26.3.
pub(crate) fn gameplay_save_context() -> std::result::Result<WorldSaveContext, String> {
    Err("World saving is not available until gameplay changes can be preserved safely".into())
}

/// A failed start preserves the live session for retry or continued play.
pub(crate) struct WorldSaveStartError {
    session: Box<LoadedSession>,
    error: anyhow::Error,
}

impl WorldSaveStartError {
    pub fn into_parts(self) -> (LoadedSession, anyhow::Error) {
        (*self.session, self.error)
    }
}

impl std::fmt::Debug for WorldSaveStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorldSaveStartError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl WorldSaveContext {
    /// Reuse the same world lock if an interrupted write needs recovery.
    pub fn recovery_guard(&self) -> WorldSessionGuard {
        self.guard.clone()
    }

    /// Resolve data-pack-dependent heightmap tags and the verified client
    /// block registry on a loading worker, before freezing the session.
    pub fn prepare(
        world_dir: PathBuf,
        dimension: DimensionId,
        guard: WorldSessionGuard,
        session: &LoadedSession,
        resources: &mut ResourceStack,
    ) -> Result<Self> {
        let snapshot = resources
            .data_pack_snapshot()
            .context("save resources have no data-pack snapshot")?;
        let selection = resources
            .data_pack_snapshot_selection()
            .context("save resources have no data-pack selection")?
            .clone();
        session.verify_save_data_packs(&snapshot, &selection, &guard)?;
        snapshot.verify()?;
        let ids = resources.vanilla_block_ids()?;
        let tags = HeightmapTags::load(resources, &ids)?;
        let registry = resources.vanilla_generated_block_registry()?;
        snapshot.verify()?;
        session.verify_save_data_packs(&snapshot, &selection, &guard)?;
        let live = session.snapshot();
        let world = live
            .world
            .loaded()
            .context("save session terrain is unavailable")?;
        ensure!(
            DimensionId::parse(&world.dimension)? == dimension,
            "save resources belong to another dimension"
        );
        Ok(Self {
            world_dir,
            dimension,
            guard,
            snapshot,
            selection,
            tags: Arc::new(tags),
            registry: Arc::new(registry),
        })
    }

    /// Start a partial save without blocking on lighting or disk I/O. Existing
    /// POI types must be recognized by the built-in 26.3 registry.
    pub fn start(
        &self,
        session: LoadedSession,
        timestamp: u32,
    ) -> std::result::Result<PartialSaveFlow, WorldSaveStartError> {
        let check = (|| -> Result<()> {
            session.verify_save_data_packs(&self.snapshot, &self.selection, &self.guard)?;
            let snapshot = session.snapshot();
            let world = snapshot
                .world
                .loaded()
                .context("save session terrain is unavailable")?;
            ensure!(
                DimensionId::parse(&world.dimension)? == self.dimension,
                "save session dimension changed"
            );
            Ok(())
        })();
        if let Err(error) = check {
            return Err(WorldSaveStartError {
                session: Box::new(session),
                error,
            });
        }
        let frozen = session.freeze_partial_save().map_err(|error| {
            let (session, error) = error.into_parts();
            WorldSaveStartError {
                session: Box::new(session),
                error,
            }
        })?;
        let snapshot = frozen.session().snapshot();
        let Some(world) = snapshot.world.loaded() else {
            return Err(WorldSaveStartError {
                session: Box::new(frozen.resume()),
                error: anyhow::anyhow!("frozen save terrain is unavailable"),
            });
        };
        let edits = world.block_edits_snapshot();
        let planning_edits = Arc::clone(&edits);
        let planning_registry = Arc::clone(&self.registry);
        let writing_registry = Arc::clone(&self.registry);
        let tags = Arc::clone(&self.tags);
        let planning_dimension = self.dimension.clone();
        let writing_dimension = self.dimension.clone();
        PartialSaveFlow::start(
            frozen,
            self.world_dir.clone(),
            self.dimension.clone(),
            self.guard.clone(),
            move |session, sources| {
                let resolve = |saved: &native_persistence::palette::BlockState| {
                    resolve_saved_state(&planning_registry, saved)
                };
                let plan = session.draft_captured_partial_save(
                    sources,
                    &tags,
                    |saved| {
                        let state = resolve(saved)?;
                        Ok((
                            matches!(
                                state.name.as_str(),
                                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                            ),
                            FluidState::from_block(&state)
                                .map_err(anyhow::Error::msg)?
                                .is_some(),
                        ))
                    },
                    &resolve,
                    |state| {
                        ensure!(
                            planning_registry.is_canonical_state(&state.name, &state.properties),
                            "unsupported block state"
                        );
                        Ok(())
                    },
                    validate_poi_type,
                    timestamp,
                )?;
                verify_plan_edits(
                    &plan,
                    &planning_dimension,
                    &planning_edits,
                    &planning_registry,
                )?;
                Ok(plan)
            },
            move |dimension, change| {
                verify_change(
                    dimension,
                    change,
                    &writing_dimension,
                    &edits,
                    &writing_registry,
                )
            },
        )
        .map_err(|error| {
            let (frozen, error) = error.into_parts();
            WorldSaveStartError {
                session: Box::new(frozen.resume()),
                error,
            }
        })
    }
}

fn validate_poi_type(id: &native_persistence::nbt::JavaString) -> Result<()> {
    let id = String::from_utf16(&id.0).context("invalid POI type identifier")?;
    ensure!(
        native_world::poi::is_builtin_type(&id),
        "unknown 26.3 POI type {id:?}"
    );
    Ok(())
}

fn resolve_saved_state(
    registry: &GeneratedBlockRegistry,
    saved: &native_persistence::palette::BlockState,
) -> Result<BlockState> {
    let name = String::from_utf16(&saved.name.0)?;
    let mut supplied = BTreeMap::new();
    for (key, value) in &saved.properties {
        ensure!(
            supplied
                .insert(String::from_utf16(&key.0)?, String::from_utf16(&value.0)?)
                .is_none(),
            "duplicate block property"
        );
    }
    let (name, properties) =
        registry.resolve(&serde_json::json!({"id": name, "properties": supplied}))?;
    ensure!(
        supplied
            .iter()
            .all(|(key, value)| properties.get(key) == Some(value)),
        "unsupported saved block property"
    );
    Ok(BlockState { name, properties })
}

fn verify_change(
    dimension: &DimensionId,
    change: &BlockChange,
    expected_dimension: &DimensionId,
    edits: &BTreeMap<BlockPosition, BlockEdit>,
    registry: &GeneratedBlockRegistry,
) -> Result<()> {
    ensure!(
        dimension == expected_dimension,
        "block edit belongs to another dimension"
    );
    let position = BlockPosition {
        x: change.x,
        y: change.y,
        z: change.z,
    };
    let edit = edits
        .get(&position)
        .context("save contains an unrecorded block edit")?;
    ensure!(
        edit.original.as_ref() == Some(&resolve_saved_state(registry, &change.expected)?),
        "saved block source differs at {position:?}"
    );
    ensure!(
        edit.replacement == resolve_saved_state(registry, &change.replacement)?,
        "saved block replacement differs at {position:?}"
    );
    Ok(())
}

fn verify_plan_edits(
    plan: &WorldSavePlan,
    dimension: &DimensionId,
    edits: &BTreeMap<BlockPosition, BlockEdit>,
    registry: &GeneratedBlockRegistry,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    plan.visit_existing_block_changes(|actual_dimension, change| {
        verify_change(actual_dimension, change, dimension, edits, registry)?;
        ensure!(
            seen.insert(BlockPosition {
                x: change.x,
                y: change.y,
                z: change.z
            }),
            "save contains a duplicate block edit"
        );
        Ok(())
    })?;
    ensure!(seen.len() == edits.len(), "save omits recorded block edits");
    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use native_persistence::{
        edit::{BlockChange, draft_chunk_blocks},
        nbt::{NamedTag, Tag, TagType},
        palette,
        world::ChunkPos,
    };

    #[test]
    fn partial_save_is_not_authorized_for_regular_gameplay() {
        assert!(gameplay_save_context().is_err());
    }

    #[test]
    fn saved_poi_types_are_checked_before_planning() {
        use native_persistence::nbt::JavaString;

        assert!(validate_poi_type(&JavaString::from("minecraft:home")).is_ok());
        assert!(validate_poi_type(&JavaString::from(":meeting")).is_ok());
        for id in ["custom:home", "minecraft:unknown", "minecraft:home:extra"] {
            assert!(validate_poi_type(&JavaString::from(id)).is_err(), "{id}");
        }
        assert!(validate_poi_type(&JavaString(vec![0xd800])).is_err());
    }

    #[test]
    fn poi_draft_rejects_unknown_existing_records_without_mutation() -> Result<()> {
        use native_persistence::{
            poi::{PoiBlockChange, draft_ordered_poi_notifications},
            world::SavedPoiChunk,
        };

        let position = ChunkPos { x: 0, z: 0 };
        let source = |id: &str| {
            SavedPoiChunk::from_document(
                NamedTag {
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
                                                ("pos".into(), Tag::IntArray(vec![0, 4, 0])),
                                                ("type".into(), Tag::String(id.into())),
                                            ])],
                                        },
                                    ),
                                ]),
                            )]),
                        ),
                    ]),
                },
                position,
            )
        };
        let change = PoiBlockChange {
            position: [1, 4, 0],
            expected: BlockState {
                name: "minecraft:air".into(),
                properties: BTreeMap::new(),
            },
            replacement: BlockState {
                name: "minecraft:lodestone".into(),
                properties: BTreeMap::new(),
            },
        };
        let known = source("minecraft:home")?;
        let draft = draft_ordered_poi_notifications(
            Some(&known),
            position,
            std::slice::from_ref(&change),
            |_| Ok(()),
            validate_poi_type,
        )?;
        assert!(draft.document().is_some());

        let unknown = source("mod:custom_poi")?;
        let before = native_persistence::nbt::write(&unknown.document)?;
        assert!(
            draft_ordered_poi_notifications(
                Some(&unknown),
                position,
                &[change],
                |_| Ok(()),
                validate_poi_type,
            )
            .is_err()
        );
        assert_eq!(native_persistence::nbt::write(&unknown.document)?, before);
        Ok(())
    }

    #[test]
    #[ignore = "requires the installed Minecraft 26.3 client"]
    fn save_plan_rejects_missing_extra_and_changed_edits() -> Result<()> {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut resources = ResourceStack::open(&game)?;
        let registry = resources.vanilla_generated_block_registry()?;
        let saved = |name: &str| palette::BlockState {
            name: name.into(),
            properties: Vec::new(),
        };
        let state = |name: &str| BlockState {
            name: name.into(),
            properties: BTreeMap::new(),
        };
        let original = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                ("xPos".into(), Tag::Int(0)),
                ("zPos".into(), Tag::Int(0)),
                ("Status".into(), Tag::String("minecraft:full".into())),
                (
                    "sections".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("Y".into(), Tag::Byte(0)),
                            (
                                "block_states".into(),
                                Tag::Compound(vec![(
                                    "palette".into(),
                                    Tag::List {
                                        element_type: TagType::String,
                                        values: vec![Tag::String("minecraft:stone".into())],
                                    },
                                )]),
                            ),
                        ])],
                    },
                ),
            ]),
        };
        let change = BlockChange {
            x: 0,
            y: 0,
            z: 0,
            expected: saved("minecraft:stone"),
            replacement: saved("minecraft:dirt"),
        };
        let draft = draft_chunk_blocks(&original, ChunkPos { x: 0, z: 0 }, &[change])?;
        let dimension = DimensionId::parse("overworld")?;
        let mut plan = WorldSavePlan::new();
        plan.add_chunk(dimension.clone(), draft, 1)?;
        let position = BlockPosition { x: 0, y: 0, z: 0 };
        let edit = BlockEdit {
            position,
            original: Some(state("minecraft:stone")),
            replacement: state("minecraft:dirt"),
        };
        let mut edits = BTreeMap::from([(position, edit)]);
        verify_plan_edits(&plan, &dimension, &edits, &registry)?;
        assert!(
            verify_plan_edits(&plan, &DimensionId::parse("the_nether")?, &edits, &registry)
                .is_err()
        );
        edits.get_mut(&position).unwrap().replacement = state("minecraft:air");
        assert!(verify_plan_edits(&plan, &dimension, &edits, &registry).is_err());
        edits.get_mut(&position).unwrap().replacement = state("minecraft:dirt");
        edits.get_mut(&position).unwrap().original = None;
        assert!(verify_plan_edits(&plan, &dimension, &edits, &registry).is_err());
        edits.get_mut(&position).unwrap().original = Some(state("minecraft:stone"));
        let extra_position = BlockPosition { x: 1, y: 0, z: 0 };
        edits.insert(
            extra_position,
            BlockEdit {
                position: extra_position,
                original: Some(state("minecraft:stone")),
                replacement: state("minecraft:dirt"),
            },
        );
        assert!(verify_plan_edits(&plan, &dimension, &edits, &registry).is_err());
        edits.clear();
        assert!(verify_plan_edits(&plan, &dimension, &edits, &registry).is_err());
        Ok(())
    }
}
