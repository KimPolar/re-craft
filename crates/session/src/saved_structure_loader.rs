//! Restore saved starts on the reader thread using the session's frozen packs.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use native_persistence::{
    nbt::{NamedTag, Tag},
    structure_template::StructureTemplate,
    world::TARGET_DATA_VERSION,
};
use native_resources::{
    datapack_snapshot::DataPackSnapshot,
    datapacks::DataPackSettings,
    packs::{ResourceId, ResourceProvider, ResourceStack},
};
use native_world::loaded::ChunkPos;
use serde_json::Value;

use crate::{
    ticking_preparation::LoadedStructureStarts,
    worldgen::saved_structure_starts::restore_saved_structure_starts_with_templates,
};

/// The installed client and the immutable data-pack selection of the session.
pub struct SavedStructureResources {
    pub minecraft_dir: PathBuf,
    pub packs: Arc<DataPackSnapshot>,
    pub selection: DataPackSettings,
}

pub(crate) struct SavedStructureLoader {
    resources: ResourceStack,
    registry: BTreeSet<ResourceId>,
    definitions: BTreeMap<ResourceId, Value>,
    templates: BTreeMap<ResourceId, [i32; 3]>,
}

impl SavedStructureLoader {
    pub(crate) fn open(inputs: SavedStructureResources) -> Result<Self> {
        let mut resources = ResourceStack::open(&inputs.minecraft_dir)?;
        let warnings = resources.configure_snapshot_data(inputs.packs, &inputs.selection)?;
        ensure!(
            warnings.is_empty(),
            "saved structure data packs could not be restored: {}",
            warnings.join("; ")
        );
        let registry = resources
            .list_data("worldgen/structure")?
            .into_iter()
            .collect();
        Ok(Self {
            resources,
            registry,
            definitions: BTreeMap::new(),
            templates: BTreeMap::new(),
        })
    }

    pub(crate) fn load(
        &mut self,
        position: ChunkPos,
        document: &NamedTag,
    ) -> Result<Arc<LoadedStructureStarts>> {
        ensure!(
            matches!(
                document.value.get("DataVersion"),
                Some(Tag::Int(TARGET_DATA_VERSION))
            ),
            "unsupported saved structure data version"
        );
        let structures = unique_field(&document.value, "structures")?;
        let starts = match structures {
            None => None,
            Some(value @ Tag::Compound(_)) => unique_field(value, "starts")?,
            Some(_) => bail!("saved structures are not a compound"),
        };
        let loader = RefCell::new(self);
        let restored = restore_saved_structure_starts_with_templates(
            position,
            starts,
            |id| loader.borrow_mut().definition(id),
            |id| loader.borrow_mut().template_size(id),
        )?;
        Ok(Arc::new(LoadedStructureStarts::new(position, restored)))
    }

    fn definition(&mut self, id: &ResourceId) -> Result<Option<Value>> {
        if !self.registry.contains(id) {
            return Ok(None);
        }
        if let Some(value) = self.definitions.get(id) {
            return Ok(Some(value.clone()));
        }
        let path = format!("data/{}/worldgen/structure/{}.json", id.namespace, id.path);
        let bytes = self
            .resources
            .read_data(&path)?
            .with_context(|| format!("missing structure definition {path}"))?;
        let value = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid structure definition {path}"))?;
        self.definitions.insert(id.clone(), value);
        Ok(self.definitions.get(id).cloned())
    }

    fn template_size(&mut self, id: &ResourceId) -> Result<Option<[i32; 3]>> {
        if let Some(&size) = self.templates.get(id) {
            return Ok(Some(size));
        }
        let Some(template) = StructureTemplate::load(&mut self.resources, id)? else {
            return Ok(None);
        };
        ensure!(
            template.data_version == Some(TARGET_DATA_VERSION),
            "unsupported saved structure template data version"
        );
        self.templates.insert(id.clone(), template.size);
        Ok(Some(template.size))
    }
}

fn unique_field<'a>(value: &'a Tag, name: &str) -> Result<Option<&'a Tag>> {
    let Tag::Compound(fields) = value else {
        bail!("saved chunk root is not a compound")
    };
    let mut matches = fields.iter().filter(|(key, _)| key.matches(name));
    let field = matches.next().map(|(_, value)| value);
    ensure!(
        matches.next().is_none(),
        "duplicate saved structure field {name}"
    );
    Ok(field)
}
