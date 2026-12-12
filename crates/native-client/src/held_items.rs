//! Load ordinary cuboid and generated item models away from the render thread.
//!
//! Item properties and special renderers still need
//! their own resolvers. Unsupported definitions remain absent from this cache.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    io::Cursor,
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
};

use anyhow::{Context, Result, bail, ensure};
use glam::{Quat, Vec3};
use image::{ImageFormat, ImageReader, RgbaImage};
use native_persistence::nbt::Tag;
use native_resources::{
    biomes::ColorMap,
    geometry::{self, Vertex},
    models,
    packs::{ResourceId, ResourceProvider, ResourceStack},
};
use native_session::inventory::ItemStack;
use serde_json::Value;

use crate::generated_item;

#[derive(Clone, Copy, Debug)]
pub struct DisplayTransform {
    pub translation: Vec3,
    pub rotation: Vec3,
    pub scale: Vec3,
}

impl DisplayTransform {
    fn parse(value: Option<&Value>) -> Result<Self> {
        let Some(value) = value else {
            return Ok(Self {
                translation: Vec3::ZERO,
                rotation: Vec3::ZERO,
                scale: Vec3::ONE,
            });
        };
        let object = value
            .as_object()
            .context("display transform must be an object")?;
        let vector = |name: &str, default: Vec3| -> Result<Vec3> {
            let Some(value) = object.get(name) else {
                return Ok(default);
            };
            let values = value
                .as_array()
                .context("display vector must be an array")?;
            ensure!(
                values.len() == 3,
                "display vector must have three coordinates"
            );
            let mut result = [0.0; 3];
            for (out, value) in result.iter_mut().zip(values) {
                *out = value
                    .as_f64()
                    .context("display coordinate must be a number")? as f32;
                ensure!(out.is_finite(), "display coordinate must be finite");
            }
            Ok(Vec3::from_array(result))
        };
        Ok(Self {
            translation: (vector("translation", Vec3::ZERO)? / 16.0)
                .clamp(Vec3::splat(-5.0), Vec3::splat(5.0)),
            rotation: vector("rotation", Vec3::ZERO)?,
            scale: vector("scale", Vec3::ONE)?.clamp(Vec3::splat(-4.0), Vec3::splat(4.0)),
        })
    }

    pub fn rotation(self, left: bool) -> Quat {
        let radians = self.rotation * (std::f32::consts::PI / 180.0);
        let sign = if left { -1.0 } else { 1.0 };
        Quat::from_rotation_x(radians.x)
            * Quat::from_rotation_y(radians.y * sign)
            * Quat::from_rotation_z(radians.z * sign)
    }
}

pub struct TexturedQuad {
    pub vertices: [Vertex; 4],
    pub normal: [f32; 3],
    pub texture: Arc<RgbaImage>,
    pub tint: [f32; 3],
    pub layer: u8,
}

pub struct SpriteLayer {
    pub texture: Arc<RgbaImage>,
    pub tint: [f32; 3],
    pub glint_uv: Option<[f32; 4]>,
}

pub struct HeldModel {
    pub quads: Vec<TexturedQuad>,
    pub particle_texture: Option<Arc<RgbaImage>>,
    pub numeric_item_id: Option<i32>,
    pub glint: bool,
    /// Atlas coordinates per distinct texture for world and hand rendering.
    pub glint_materials: Vec<(Arc<RgbaImage>, Option<[f32; 4]>)>,
    pub right: DisplayTransform,
    pub left: DisplayTransform,
    pub first_right: DisplayTransform,
    pub first_left: DisplayTransform,
    pub ground: DisplayTransform,
    pub gui: DisplayTransform,
    pub gui_side_light: bool,
    pub gui_icon: Option<Arc<RgbaImage>>,
    /// Atlas bounds for an untransformed single-layer GUI sprite, when known.
    pub gui_glint_uv: Option<[f32; 4]>,
    /// Atlas coordinates at each visible icon pixel for transformed or layered models.
    pub gui_glint_pixels: Option<Box<[[u16; 3]; 256]>>,
    /// Per-face bounds only for glint models that require GUI rasterization.
    pub gui_glint_quads: Option<Vec<Option<[f32; 4]>>>,
    pub sprite_layers: Vec<SpriteLayer>,
}

pub(crate) struct Loader {
    stack: ResourceStack,
    grass: Option<ColorMap>,
    textures: HashMap<String, Weak<RgbaImage>>,
    item_atlas: Option<Option<native_resources::vanilla_stitcher::StitchLayout>>,
    block_atlas: Option<Option<native_resources::vanilla_stitcher::StitchLayout>>,
    item_registry: Option<Option<native_resources::item_registry::ItemRegistry>>,
}

/// Item properties that can change a supported item model or tint.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ModelKey {
    id: String,
    trim_material: Option<String>,
    dye: Option<u32>,
    potion_color: Option<u32>,
    banner_patterns: Option<Vec<crate::banner_item::Layer>>,
    shield_base_color: Option<Option<u32>>,
    glint: bool,
    lodestone_tracker: bool,
    using_item: bool,
    /// Raw numeric-property bits. A missing owner yields zero in Java.
    compass_angle: u32,
    /// The level used by `context_dimension`; None means there is no level.
    context_dimension: Option<String>,
    /// Raw value of the active `minecraft:time` property.
    time_value: u32,
}

impl ModelKey {
    fn plain(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            trim_material: None,
            dye: None,
            potion_color: None,
            banner_patterns: Some(Vec::new()),
            shield_base_color: Some(None),
            glint: false,
            lodestone_tracker: false,
            using_item: false,
            compass_angle: 0.0_f32.to_bits(),
            context_dimension: None,
            time_value: 0.0_f32.to_bits(),
        }
    }

    fn from_item(item: &ItemStack) -> Self {
        let trim_material = item
            .components()
            .get("minecraft:trim")
            .and_then(|trim| trim.get("material"))
            .and_then(|tag| match tag {
                Tag::String(value) => String::from_utf16(&value.0).ok(),
                _ => None,
            })
            .and_then(|id| ResourceId::parse(&id).ok())
            .map(|id| format!("{}:{}", id.namespace, id.path));
        let dye = item
            .components()
            .get("minecraft:dyed_color")
            .and_then(Tag::as_java_int)
            .map(|value| value as u32 & 0xffffff);
        Self {
            id: item.id().to_owned(),
            trim_material,
            dye,
            potion_color: native_session::survival::potion_color(item.components()),
            banner_patterns: crate::banner_item::patterns(item.components()),
            shield_base_color: crate::banner_item::base_color(item.components()),
            glint: item.has_glint(),
            lodestone_tracker: item
                .components()
                .get("minecraft:lodestone_tracker")
                .is_some()
                && item
                    .components()
                    .get("!minecraft:lodestone_tracker")
                    .is_none(),
            using_item: false,
            compass_angle: 0.0_f32.to_bits(),
            context_dimension: None,
            time_value: 0.0_f32.to_bits(),
        }
    }
}

#[cfg(test)]
fn selected_model<'a>(entry: &'a Value, key: &ModelKey) -> Result<&'a Value> {
    selected_model_with_transformations(entry, key).map(|(model, _)| model)
}

fn selected_model_with_transformations<'a>(
    mut entry: &'a Value,
    key: &ModelKey,
) -> Result<(&'a Value, Vec<&'a Value>)> {
    let mut transformations = Vec::new();
    for _ in 0..32 {
        if let Some(transformation) = entry.get("transformation") {
            transformations.push(transformation);
        }
        match entry.get("type").and_then(Value::as_str) {
            Some("minecraft:model" | "model" | "minecraft:special" | "special") => {
                return Ok((entry, transformations));
            }
            Some("minecraft:condition" | "condition") => {
                let condition = match entry.get("property").and_then(Value::as_str) {
                    Some("minecraft:using_item" | "using_item") => key.using_item,
                    Some("minecraft:has_component" | "has_component") => {
                        ensure!(
                            matches!(
                                entry.get("component").and_then(Value::as_str),
                                Some("minecraft:lodestone_tracker" | "lodestone_tracker")
                            ),
                            "unsupported item condition component"
                        );
                        let ignore_default = match entry.get("ignore_default") {
                            None => false,
                            Some(Value::Bool(value)) => *value,
                            _ => bail!("invalid ignore_default"),
                        };
                        ensure!(
                            !ignore_default || key.id == "minecraft:compass",
                            "unknown component prototype"
                        );
                        key.lodestone_tracker
                    }
                    _ => bail!("unsupported item condition"),
                };
                entry = entry
                    .get(if condition { "on_true" } else { "on_false" })
                    .context("item condition has no selected model")?;
            }
            Some("minecraft:range_dispatch" | "range_dispatch") => {
                let property = match entry.get("property").and_then(Value::as_str) {
                    Some("minecraft:compass" | "compass") => {
                        ensure!(
                            matches!(
                                entry.get("target").and_then(Value::as_str),
                                Some("spawn" | "lodestone" | "recovery")
                            ),
                            "unsupported compass target"
                        );
                        f32::from_bits(key.compass_angle)
                    }
                    Some("minecraft:time" | "time") => {
                        ensure!(
                            entry
                                .get("source")
                                .and_then(Value::as_str)
                                .and_then(crate::clock_motion::Source::parse)
                                .is_some(),
                            "unsupported time source"
                        );
                        ensure!(
                            entry.get("wobble").is_none_or(Value::is_boolean),
                            "invalid time wobble"
                        );
                        f32::from_bits(key.time_value)
                    }
                    _ => bail!("unsupported numeric item property"),
                };
                let scale = match entry.get("scale") {
                    None => 1.0,
                    Some(value) => value.as_f64().context("invalid item range scale")? as f32,
                };
                ensure!(scale.is_finite(), "invalid item range scale");
                let value = property * scale;
                let entries = entry
                    .get("entries")
                    .and_then(Value::as_array)
                    .context("missing item range entries")?;
                ensure!(entries.len() <= 4096, "too many item range entries");
                let mut sorted = Vec::with_capacity(entries.len());
                for candidate in entries {
                    let threshold = candidate
                        .get("threshold")
                        .and_then(Value::as_f64)
                        .context("invalid item range threshold")?
                        as f32;
                    ensure!(threshold.is_finite(), "invalid item range threshold");
                    let model = candidate.get("model").context("missing item range model")?;
                    sorted.push((threshold, model));
                }
                sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
                let index = if value.is_nan() {
                    None
                } else if sorted.len() < 16 {
                    sorted
                        .iter()
                        .position(|(threshold, _)| *threshold > value)
                        .unwrap_or(sorted.len())
                        .checked_sub(1)
                } else {
                    // Arrays.binarySearch(float[], float) chooses the first
                    // encountered equal midpoint, even for duplicate keys.
                    let mut low = 0_usize;
                    let mut high = sorted.len();
                    let mut found = None;
                    while low < high {
                        let mid = low + (high - low - 1) / 2;
                        match sorted[mid].0.total_cmp(&value) {
                            std::cmp::Ordering::Less => low = mid + 1,
                            std::cmp::Ordering::Greater => high = mid,
                            std::cmp::Ordering::Equal => {
                                found = Some(mid);
                                break;
                            }
                        }
                    }
                    found.or_else(|| low.checked_sub(1))
                };
                entry = index
                    .map(|index| sorted[index].1)
                    .or_else(|| entry.get("fallback"))
                    .context("item range has no matching model")?;
            }
            Some("minecraft:select" | "select") => {
                let value = match entry.get("property").and_then(Value::as_str) {
                    Some("minecraft:trim_material" | "trim_material") => {
                        key.trim_material.as_deref()
                    }
                    Some("minecraft:context_dimension" | "context_dimension") => {
                        key.context_dimension.as_deref()
                    }
                    _ => bail!("unsupported item select property"),
                };
                let selected = value.and_then(|material| {
                    entry
                        .get("cases")?
                        .as_array()?
                        .iter()
                        .find(|case| {
                            let matches = |value: &Value| {
                                value
                                    .as_str()
                                    .and_then(|id| ResourceId::parse(id).ok())
                                    .is_some_and(|id| {
                                        format!("{}:{}", id.namespace, id.path) == material
                                    })
                            };
                            case.get("when").is_some_and(|when| match when {
                                Value::Array(values) => values.iter().any(matches),
                                value => matches(value),
                            })
                        })
                        .and_then(|case| case.get("model"))
                });
                entry = selected
                    .or_else(|| entry.get("fallback"))
                    .context("item select has no matching model")?;
            }
            _ => bail!("unsupported item model type"),
        }
    }
    bail!("item model nesting is too deep")
}

fn compass_range_branch<'a>(definition: &'a Value, key: &ModelKey) -> Option<&'a Value> {
    let branch = if key.id == "minecraft:recovery_compass" {
        definition.get("model")?
    } else if key.id == "minecraft:compass"
        && definition
            .pointer("/model/property")
            .and_then(Value::as_str)
            .is_some_and(|value| matches!(value, "minecraft:has_component" | "has_component"))
    {
        definition.pointer(if key.lodestone_tracker {
            "/model/on_true"
        } else {
            "/model/on_false"
        })?
    } else {
        return None;
    };
    (branch
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|value| matches!(value, "minecraft:range_dispatch" | "range_dispatch"))
        && branch
            .get("property")
            .and_then(Value::as_str)
            .is_some_and(|value| matches!(value, "minecraft:compass" | "compass"))
        && branch.get("wobble").is_none_or(Value::is_boolean))
    .then_some(branch)
}

/// Locate the active time property and its stable path within the baked item
/// definition. Different branches have independent Java wobblers and RNGs.
fn time_range_branch(
    definition: &Value,
    key: &ModelKey,
) -> Option<(String, crate::clock_motion::Source, bool)> {
    let mut entry = definition.get("model")?;
    let mut path = key.id.clone();
    for _ in 0..32 {
        match entry.get("type")?.as_str()? {
            "minecraft:select" | "select" => {
                let value = match entry.get("property")?.as_str()? {
                    "minecraft:context_dimension" | "context_dimension" => {
                        key.context_dimension.as_deref()
                    }
                    "minecraft:trim_material" | "trim_material" => key.trim_material.as_deref(),
                    _ => return None,
                };
                let selected = value.and_then(|expected| {
                    entry
                        .get("cases")?
                        .as_array()?
                        .iter()
                        .enumerate()
                        .find(|(_, case)| {
                            let matches = |value: &Value| {
                                value
                                    .as_str()
                                    .and_then(|id| ResourceId::parse(id).ok())
                                    .is_some_and(|id| {
                                        format!("{}:{}", id.namespace, id.path) == expected
                                    })
                            };
                            case.get("when").is_some_and(|when| match when {
                                Value::Array(values) => values.iter().any(matches),
                                value => matches(value),
                            })
                        })
                });
                if let Some((index, case)) = selected
                    && let Some(model) = case.get("model")
                {
                    path.push_str(&format!("/case/{index}"));
                    entry = model;
                } else {
                    path.push_str("/fallback");
                    entry = entry.get("fallback")?;
                }
            }
            "minecraft:condition" | "condition" => {
                let condition = match entry.get("property")?.as_str()? {
                    "minecraft:using_item" | "using_item" => key.using_item,
                    "minecraft:has_component" | "has_component"
                        if matches!(
                            entry.get("component")?.as_str()?,
                            "minecraft:lodestone_tracker" | "lodestone_tracker"
                        ) =>
                    {
                        key.lodestone_tracker
                    }
                    _ => return None,
                };
                let branch = if condition { "on_true" } else { "on_false" };
                path.push('/');
                path.push_str(branch);
                entry = entry.get(branch)?;
            }
            "minecraft:range_dispatch" | "range_dispatch"
                if matches!(entry.get("property")?.as_str()?, "minecraft:time" | "time") =>
            {
                let source = crate::clock_motion::Source::parse(entry.get("source")?.as_str()?)?;
                let wobble = match entry.get("wobble") {
                    None => true,
                    Some(value) => value.as_bool()?,
                };
                return Some((path, source, wobble));
            }
            _ => return None,
        }
    }
    None
}

fn uses_item_property(value: &Value, property: &str) -> bool {
    match value {
        Value::Object(object) => {
            object
                .get("property")
                .and_then(Value::as_str)
                .is_some_and(|value| {
                    value == property || value.strip_prefix("minecraft:") == Some(property)
                })
                || object
                    .values()
                    .any(|value| uses_item_property(value, property))
        }
        Value::Array(values) => values
            .iter()
            .any(|value| uses_item_property(value, property)),
        _ => false,
    }
}

impl Loader {
    /// Bake blockstate variants on the resource worker for falling blocks.
    /// Keep alternatives separate so entities with different seeds can share
    /// the same CPU model and GPU upload.
    fn load_moving_block_models(
        &mut self,
        state: &native_world::loaded::BlockState,
    ) -> Result<MovingBlockModels> {
        let baked = geometry::bake_blockstate(&mut self.stack, &state.name, &state.properties)?;
        let mut groups = Vec::with_capacity(baked.groups.len());
        for group in baked.groups {
            let mut variants = Vec::with_capacity(group.len());
            for weighted in group {
                let mut quads = Vec::with_capacity(weighted.model.quads.len());
                for quad in weighted.model.quads {
                    let texture = self.texture(&quad.texture.sprite)?;
                    quads.push(TexturedQuad {
                        vertices: quad.vertices,
                        normal: quad.direction.normal(),
                        texture,
                        tint: [1.0; 3],
                        layer: 0,
                    });
                }
                let transform = DisplayTransform::parse(None)?;
                variants.push(Arc::new(HeldModel {
                    quads,
                    particle_texture: None,
                    numeric_item_id: None,
                    glint: false,
                    glint_materials: Vec::new(),
                    right: transform,
                    left: transform,
                    first_right: transform,
                    first_left: transform,
                    ground: transform,
                    gui: transform,
                    gui_side_light: true,
                    gui_icon: None,
                    gui_glint_uv: None,
                    gui_glint_pixels: None,
                    gui_glint_quads: None,
                    sprite_layers: Vec::new(),
                }));
            }
            groups.push(variants);
        }
        Ok(MovingBlockModels {
            definition: baked.definition,
            groups,
        })
    }

    pub(crate) fn load_plant_particle_sprites(
        &mut self,
    ) -> Result<
        std::collections::BTreeMap<
            native_session::loaded::TerrainParticleKind,
            (Arc<RgbaImage>, bool),
        >,
    > {
        use native_session::loaded::TerrainParticleKind;
        let mut result = std::collections::BTreeMap::new();
        for kind in [
            TerrainParticleKind::ShortGrass,
            TerrainParticleKind::Fern,
            TerrainParticleKind::DeadBush,
            TerrainParticleKind::HoneyBlock,
        ] {
            let loaded: Result<_> = (|| {
                let groups = native_resources::blockstates::resolve_blockstate(
                    &mut self.stack,
                    kind.id(),
                    &std::collections::BTreeMap::new(),
                )?;
                let model_id = &groups
                    .first()
                    .and_then(|group| group.first())
                    .context("block has no particle model")?
                    .model;
                let model = models::resolve_model(
                    &mut self.stack,
                    &format!("{}:{}", model_id.namespace, model_id.path),
                )?;
                let texture = model.texture("particle")?;
                let image = self.texture(&texture.sprite)?;
                let opaque = image.pixels().all(|pixel| pixel[3] == 0 || pixel[3] == 255);
                Ok((image, opaque))
            })();
            match loaded {
                Ok(sprite) => {
                    result.insert(kind, sprite);
                }
                Err(error) => eprintln!("Cannot load {} particle sprite: {error:#}", kind.id()),
            }
        }
        Ok(result)
    }

    pub(crate) fn load_large_smoke_sprites(
        &mut self,
    ) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "large_smoke")
    }

    pub(crate) fn load_bubble_sprites(
        &mut self,
    ) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "bubble")
    }
    pub(crate) fn load_bubble_column_up_sprites(
        &mut self,
    ) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "bubble_column_up")
    }
    pub(crate) fn load_current_down_sprites(
        &mut self,
    ) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "current_down")
    }
    pub(crate) fn load_splash_sprites(
        &mut self,
    ) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "splash")
    }
    pub(crate) fn load_soul_sprites(&mut self) -> Result<crate::particle_sprites::ParticleSprites> {
        crate::particle_sprites::ParticleSprites::load(&mut self.stack, "soul")
    }
    pub(crate) fn load_armor(
        &mut self,
        key: &crate::equipment_visual::ArmorKey,
    ) -> Result<crate::equipment_visual::ArmorAppearance> {
        crate::equipment_visual::load(&mut self.stack, key)
    }

    pub(crate) fn from_stack(mut stack: ResourceStack) -> Self {
        let grass = stack
            .read_asset("assets/minecraft/textures/colormap/grass.png")
            .ok()
            .flatten()
            .and_then(|bytes| decode_png(bytes, 256).ok())
            .and_then(|image| ColorMap::new(image).ok());
        Self {
            stack,
            grass,
            textures: HashMap::new(),
            item_atlas: None,
            block_atlas: None,
            item_registry: None,
        }
    }

    fn glint_uv(&mut self, sprite: &ResourceId) -> Option<[f32; 4]> {
        fn bounds(
            layout: &native_resources::vanilla_stitcher::StitchLayout,
            sprite: &ResourceId,
        ) -> Option<[f32; 4]> {
            let position = layout.placements.get(sprite)?;
            let x = position.x + position.padding;
            let y = position.y + position.padding;
            Some([
                x as f32 / layout.width as f32,
                y as f32 / layout.height as f32,
                (x + position.width) as f32 / layout.width as f32,
                (y + position.height) as f32 / layout.height as f32,
            ])
        }
        // Java's MaterialBaker resolves the item atlas before the block atlas.
        let item = self.item_atlas.get_or_insert_with(|| {
            native_resources::vanilla_atlas::item_layout(&mut self.stack).ok()
        });
        let item = item.as_ref()?;
        if let Some(uv) = bounds(item, sprite) {
            return Some(uv);
        }
        let block = self.block_atlas.get_or_insert_with(|| {
            native_resources::vanilla_atlas::block_layout(&mut self.stack, 4).ok()
        });
        bounds(block.as_ref()?, sprite)
    }

    fn texture(&mut self, id: &ResourceId) -> Result<Arc<RgbaImage>> {
        let path = id.asset_path("textures", "png");
        if let Some(image) = self.textures.get(&path).and_then(Weak::upgrade) {
            return Ok(image);
        }
        let image = if let Some(asset) = self.stack.read_asset_with_metadata(&path)? {
            let image = decode_png(asset.bytes, 4096)?;
            // Held item animation is not yet advanced after its initial frame.
            native_resources::sprites::first_frame(&image, asset.metadata.as_deref())?
        } else {
            self.paletted_item_texture(id)?
                .with_context(|| format!("missing {path}"))?
        };
        let image = Arc::new(image);
        self.textures.insert(path, Arc::downgrade(&image));
        if self.textures.len() > 256 {
            self.textures.retain(|_, image| image.strong_count() != 0);
        }
        Ok(image)
    }

    fn banner_textures(
        &mut self,
        color: u32,
        patterns: &[crate::banner_item::Layer],
    ) -> Result<(Arc<RgbaImage>, Arc<RgbaImage>)> {
        let body = self.texture(&ResourceId::parse("minecraft:entity/banner/banner_base")?)?;
        let mut flag = body.as_ref().clone();
        let base = self.texture(&ResourceId::parse("minecraft:entity/banner/base")?)?;
        crate::banner_item::overlay(&mut flag, &base, color)?;
        for layer in patterns {
            let asset = crate::banner_item::asset_id(&mut self.stack, &layer.pattern)?;
            let sprite = ResourceId {
                namespace: asset.namespace,
                path: format!("entity/banner/{}", asset.path),
            };
            let texture = self.texture(&sprite)?;
            crate::banner_item::overlay(&mut flag, &texture, layer.color)?;
        }
        Ok((body, Arc::new(flag)))
    }

    fn shield_texture(
        &mut self,
        base_color: Option<u32>,
        patterns: &[crate::banner_item::Layer],
    ) -> Result<Arc<RgbaImage>> {
        if base_color.is_none() && patterns.is_empty() {
            return self.texture(&ResourceId::parse(
                "minecraft:entity/shield/shield_base_nopattern",
            )?);
        }
        let base = self.texture(&ResourceId::parse("minecraft:entity/shield/shield_base")?)?;
        let mut shield = base.as_ref().clone();
        let mask = self.texture(&ResourceId::parse("minecraft:entity/shield/base")?)?;
        crate::banner_item::overlay(&mut shield, &mask, base_color.unwrap_or(0xf9fffe))?;
        for layer in patterns {
            let asset = crate::banner_item::asset_id(&mut self.stack, &layer.pattern)?;
            let sprite = ResourceId {
                namespace: asset.namespace,
                path: format!("entity/shield/{}", asset.path),
            };
            let texture = self.texture(&sprite)?;
            crate::banner_item::overlay(&mut shield, &texture, layer.color)?;
        }
        Ok(Arc::new(shield))
    }

    /// Resolve generated item sprites such as armor trims through the active
    /// atlas sources and palette textures instead of assuming a PNG exists.
    fn paletted_item_texture(&mut self, id: &ResourceId) -> Result<Option<RgbaImage>> {
        let atlases = self
            .stack
            .read_asset_stack("assets/minecraft/atlases/items.json")?;
        for atlas in atlases.iter().rev() {
            let atlas: Value = serde_json::from_slice(atlas).context("invalid item atlas JSON")?;
            let Some(sources) = atlas.get("sources").and_then(Value::as_array) else {
                continue;
            };
            for source in sources.iter().rev() {
                if !matches!(
                    source.get("type").and_then(Value::as_str),
                    Some("minecraft:paletted_permutations" | "paletted_permutations")
                ) {
                    continue;
                }
                let Some(textures) = source.get("textures").and_then(Value::as_array) else {
                    continue;
                };
                let Some(permutations) = source.get("permutations").and_then(Value::as_object)
                else {
                    continue;
                };
                for texture in textures {
                    let Some(texture) = texture.as_str() else {
                        continue;
                    };
                    let texture = ResourceId::parse(texture)?;
                    for (name, palette) in permutations {
                        if texture.namespace != id.namespace
                            || format!("{}_{}", texture.path, name) != id.path
                        {
                            continue;
                        }
                        let palette_key = ResourceId::parse(
                            source
                                .get("palette_key")
                                .and_then(Value::as_str)
                                .context("missing palette key")?,
                        )?;
                        let palette =
                            ResourceId::parse(palette.as_str().context("invalid palette id")?)?;
                        let base_path = texture.asset_path("textures", "png");
                        let base = self
                            .stack
                            .read_asset_with_metadata(&base_path)?
                            .context("missing uncolored item sprite")?;
                        let image = decode_png(base.bytes, 4096)?;
                        let image = native_resources::sprites::first_frame(
                            &image,
                            base.metadata.as_deref(),
                        )?;
                        let read_palette =
                            |stack: &mut ResourceStack, id: &ResourceId| -> Result<RgbaImage> {
                                let path = id.asset_path("textures/palettes", "png");
                                decode_png(
                                    stack
                                        .read_asset(&path)?
                                        .with_context(|| format!("missing palette {path}"))?,
                                    4096,
                                )
                            };
                        let source_palette = read_palette(&mut self.stack, &palette_key)?;
                        let target_palette = read_palette(&mut self.stack, &palette)?;
                        return Ok(Some(apply_palette(
                            image,
                            &source_palette,
                            &target_palette,
                        )?));
                    }
                }
            }
        }
        Ok(None)
    }

    #[cfg(test)]
    fn load(&mut self, item: &str) -> Result<HeldModel> {
        self.load_visual(&ModelKey::plain(item))
    }

    #[cfg(test)]
    fn load_visual(&mut self, key: &ModelKey) -> Result<HeldModel> {
        self.load_visual_observing(key, |_| {})
    }

    fn load_visual_observing(
        &mut self,
        key: &ModelKey,
        observe: impl FnOnce(&Value),
    ) -> Result<HeldModel> {
        if self.item_registry.is_none() {
            self.item_registry = Some(self.stack.vanilla_item_registry().ok());
        }
        let id = ResourceId::parse(&key.id)?;
        let numeric_item_id = self
            .item_registry
            .as_ref()
            .and_then(|registry| registry.as_ref())
            .and_then(|registry| registry.id(&format!("{}:{}", id.namespace, id.path)));
        let path = id.asset_path("items", "json");
        let bytes = self
            .stack
            .read_asset(&path)?
            .with_context(|| format!("missing {path}"))?;
        let definition: Value = serde_json::from_slice(&bytes)?;
        observe(&definition);
        let (entry, transformations) = selected_model_with_transformations(
            definition.get("model").context("missing item model")?,
            key,
        )?;
        let special = matches!(
            entry.get("type").and_then(Value::as_str),
            Some("minecraft:special" | "special")
        );
        let name = entry
            .get(if special { "base" } else { "model" })
            .and_then(Value::as_str)
            .context("missing model name")?;
        let model = models::resolve_model(&mut self.stack, name)?;
        let display = model.fields.get("display");
        let right = DisplayTransform::parse(display.and_then(|v| v.get("thirdperson_righthand")))?;
        let left = DisplayTransform::parse(display.and_then(|v| v.get("thirdperson_lefthand")))?;
        let first_right =
            DisplayTransform::parse(display.and_then(|v| v.get("firstperson_righthand")))?;
        let first_left =
            DisplayTransform::parse(display.and_then(|v| v.get("firstperson_lefthand")))?;
        let ground = DisplayTransform::parse(display.and_then(|v| v.get("ground")))?;
        let gui = DisplayTransform::parse(display.and_then(|v| v.get("gui")))?;
        let gui_side_light = match model.fields.get("gui_light") {
            None => true,
            Some(Value::String(value)) if value == "side" => true,
            Some(Value::String(value)) if value == "front" => false,
            Some(_) => bail!("unsupported GUI light mode"),
        };
        let tints = entry.get("tints").and_then(Value::as_array);
        let color_for = |index: usize, loader: &Self| -> Result<[f32; 3]> {
            let color = match tints.and_then(|a| a.get(index)) {
                Some(tint) => loader.tint(tint, key)?,
                None => 0xffffff,
            };
            Ok([
                ((color >> 16) & 255) as f32 / 255.0,
                ((color >> 8) & 255) as f32 / 255.0,
                (color & 255) as f32 / 255.0,
            ])
        };
        let mut sprite_layers = Vec::new();
        let mut quads = Vec::new();
        let mut glint_materials: Vec<(Arc<RgbaImage>, Option<[f32; 4]>)> = Vec::new();
        let flat_gui = model.generated
            && !gui_side_light
            && gui.rotation == Vec3::ZERO
            && gui.translation == Vec3::ZERO
            && gui.scale == Vec3::ONE;
        let mut gui_glint_quads = (key.glint && !flat_gui && !special).then(Vec::new);
        let mut shield = false;
        if special {
            let special_model = entry.get("model").context("missing special model")?;
            let patterns = key
                .banner_patterns
                .as_ref()
                .context("invalid banner pattern components")?;
            match special_model.get("type").and_then(Value::as_str) {
                Some("minecraft:banner" | "banner") => {
                    let color = crate::banner_item::color(
                        special_model
                            .get("color")
                            .and_then(Value::as_str)
                            .context("missing banner color")?,
                    )
                    .context("invalid banner color")?;
                    let (body_texture, flag_texture) = self.banner_textures(color, patterns)?;
                    let (body, flag) = crate::banner_item::geometry(entry.get("transformation"))?;
                    for (geometry, texture) in [(body, body_texture), (flag, flag_texture)] {
                        quads.extend(geometry.into_iter().map(|quad| TexturedQuad {
                            vertices: quad.vertices,
                            normal: quad.normal,
                            texture: Arc::clone(&texture),
                            tint: [1.; 3],
                            layer: 0,
                        }));
                    }
                }
                Some("minecraft:shield" | "shield") => {
                    shield = true;
                    let base_color = key.shield_base_color.context("invalid shield base color")?;
                    let texture = self.shield_texture(base_color, patterns)?;
                    let mut geometry = crate::banner_item::shield_geometry();
                    crate::banner_item::transform_geometry(&mut geometry, &transformations)?;
                    quads.extend(geometry.into_iter().map(|quad| TexturedQuad {
                        vertices: quad.vertices,
                        normal: quad.normal,
                        texture: Arc::clone(&texture),
                        tint: [1.; 3],
                        layer: 0,
                    }));
                    if key.glint {
                        glint_materials.push((texture, None));
                    }
                }
                _ => bail!("unsupported special item renderer"),
            }
        } else if model.generated {
            let textures = model
                .fields
                .get("textures")
                .and_then(Value::as_object)
                .context("generated item has no textures")?;
            for layer in 0..5_u8 {
                let name = format!("layer{layer}");
                if !textures.contains_key(&name) {
                    break;
                }
                let sprite = model.texture(&name)?.sprite;
                let texture = self.texture(&sprite)?;
                let tint = color_for(usize::from(layer), self)?;
                let glint_uv = key.glint.then(|| self.glint_uv(&sprite)).flatten();
                if key.glint
                    && !glint_materials
                        .iter()
                        .any(|(image, _)| Arc::ptr_eq(image, &texture))
                {
                    glint_materials.push((Arc::clone(&texture), glint_uv));
                }
                let generated = generated_item::bake(Arc::clone(&texture), tint, layer)?;
                if let Some(bounds) = &mut gui_glint_quads {
                    bounds.extend(std::iter::repeat_n(glint_uv, generated.len()));
                }
                quads.extend(generated);
                sprite_layers.push(SpriteLayer {
                    texture,
                    tint,
                    glint_uv,
                });
            }
        } else {
            let baked = geometry::bake_untransformed(&model)?;
            for quad in baked.quads {
                let tint = match usize::try_from(quad.tint_index) {
                    Ok(index) => color_for(index, self)?,
                    Err(_) => [1.0; 3],
                };
                let texture = self.texture(&quad.texture.sprite)?;
                let glint_uv = key
                    .glint
                    .then(|| self.glint_uv(&quad.texture.sprite))
                    .flatten();
                if let Some(bounds) = &mut gui_glint_quads {
                    bounds.push(glint_uv);
                }
                if key.glint
                    && !glint_materials
                        .iter()
                        .any(|(image, _)| Arc::ptr_eq(image, &texture))
                {
                    glint_materials.push((Arc::clone(&texture), glint_uv));
                }
                quads.push(TexturedQuad {
                    vertices: quad.vertices,
                    normal: quad.direction.normal(),
                    texture,
                    tint,
                    layer: 0,
                });
            }
        }
        ensure!(!quads.is_empty(), "item uses an unsupported or empty model");
        let gui_glint_uv = if sprite_layers.len() == 1
            && !gui_side_light
            && gui.rotation == Vec3::ZERO
            && gui.translation == Vec3::ZERO
            && gui.scale == Vec3::ONE
        {
            sprite_layers[0].glint_uv
        } else {
            None
        };
        let particle_texture = model
            .texture("particle")
            .ok()
            .and_then(|reference| self.texture(&reference.sprite).ok())
            .or_else(|| {
                model
                    .generated
                    .then(|| {
                        sprite_layers
                            .first()
                            .map(|layer| Arc::clone(&layer.texture))
                    })
                    .flatten()
            });
        Ok(HeldModel {
            quads,
            particle_texture,
            numeric_item_id,
            glint: key.glint && (!special || shield),
            glint_materials,
            right,
            left,
            first_right,
            first_left,
            ground,
            gui,
            gui_side_light,
            gui_icon: None,
            gui_glint_uv,
            gui_glint_pixels: None,
            gui_glint_quads,
            sprite_layers,
        })
    }

    fn tint(&self, tint: &Value, key: &ModelKey) -> Result<u32> {
        match tint.get("type").and_then(Value::as_str) {
            Some("minecraft:grass" | "grass") => {
                let temperature = tint
                    .get("temperature")
                    .and_then(Value::as_f64)
                    .context("missing grass temperature")? as f32;
                let downfall = tint
                    .get("downfall")
                    .and_then(Value::as_f64)
                    .context("missing grass downfall")? as f32;
                ensure!(
                    temperature.is_finite() && downfall.is_finite(),
                    "invalid grass tint"
                );
                Ok(self
                    .grass
                    .as_ref()
                    .map_or(0x91bd5a, |map| map.lookup(temperature, downfall)))
            }
            Some("minecraft:constant" | "constant") => Ok(tint
                .get("value")
                .and_then(Value::as_i64)
                .context("unsupported constant tint")?
                as u32
                & 0xffffff),
            Some("minecraft:dye" | "dye") => Ok(key.dye.unwrap_or(
                tint.get("default")
                    .and_then(Value::as_i64)
                    .context("missing dye default")? as u32
                    & 0xffffff,
            )),
            Some("minecraft:potion" | "potion") => Ok(key.potion_color.unwrap_or(
                tint.get("default")
                    .and_then(Value::as_i64)
                    .context("missing potion tint default")? as u32
                    & 0xffffff,
            )),
            _ => bail!("unsupported item tint"),
        }
    }
}

pub(crate) fn apply_palette(
    mut image: RgbaImage,
    source: &RgbaImage,
    target: &RgbaImage,
) -> Result<RgbaImage> {
    ensure!(source.len() == target.len(), "palette sizes do not match");
    let mut colors = HashMap::new();
    for (source, target) in source.pixels().zip(target.pixels()) {
        if source[3] != 0 {
            colors.insert([source[0], source[1], source[2]], target.0);
        }
    }
    for pixel in image.pixels_mut() {
        if pixel[3] == 0 {
            continue;
        }
        if let Some(target) = colors.get(&[pixel[0], pixel[1], pixel[2]]) {
            let alpha = (u16::from(pixel[3]) * u16::from(target[3]) / 255) as u8;
            pixel.0 = [target[0], target[1], target[2], alpha];
        }
    }
    Ok(image)
}

pub(crate) fn decode_png(bytes: Vec<u8>, maximum: u32) -> Result<RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(maximum);
    limits.max_image_height = Some(maximum);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?.to_rgba8())
}

enum Entry {
    Pending,
    Missing,
    Ready { model: Arc<HeldModel>, bytes: usize },
}

const MAX_CACHED_MODELS: usize = 64;
const MAX_CACHED_BYTES: usize = 128 * 1024 * 1024;
// Visible models may exceed the idle budget, but remain bounded even in a
// world with an unusually large number of distinct item models.
const MAX_ACTIVE_MODELS: usize = 256;
const MAX_ACTIVE_BYTES: usize = 256 * 1024 * 1024;
type LoadedItem = Option<(Arc<HeldModel>, usize)>;

// Count unique CPU images and quad storage once, on the background worker.
fn estimated_bytes(model: &HeldModel) -> usize {
    let mut textures = HashSet::new();
    let mut bytes = model
        .quads
        .len()
        .saturating_mul(std::mem::size_of::<TexturedQuad>());
    for quad in &model.quads {
        if textures.insert(Arc::as_ptr(&quad.texture)) {
            bytes = bytes.saturating_add(quad.texture.as_raw().len());
        }
    }
    bytes = bytes.saturating_add(
        model
            .gui_icon
            .as_ref()
            .map_or(0, |icon| icon.as_raw().len()),
    );
    bytes = bytes.saturating_add(model.gui_glint_quads.as_ref().map_or(0, |bounds| {
        bounds
            .len()
            .saturating_mul(std::mem::size_of::<Option<[f32; 4]>>())
    }));
    bytes = bytes.saturating_add(
        model
            .glint_materials
            .len()
            .saturating_mul(std::mem::size_of::<(Arc<RgbaImage>, Option<[f32; 4]>)>()),
    );
    bytes = bytes.saturating_add(
        model
            .gui_glint_pixels
            .as_ref()
            .map_or(0, |_| std::mem::size_of::<[[u16; 3]; 256]>()),
    );
    bytes.saturating_add(
        model
            .sprite_layers
            .len()
            .saturating_mul(std::mem::size_of::<SpriteLayer>()),
    )
}

struct MovingBlockModels {
    definition: native_resources::blockstates::BlockstateDefinition,
    groups: Vec<Vec<Arc<HeldModel>>>,
}

impl MovingBlockModels {
    fn select(&self, start: glam::IVec3) -> Option<Vec<Arc<HeldModel>>> {
        let seed = native_resources::blockstates::positional_seed(start.x, start.y, start.z);
        let indices = self.definition.select_indices(seed).ok()?;
        self.groups
            .iter()
            .zip(indices)
            .map(|(group, index)| group.get(index).cloned())
            .collect()
    }

    fn estimated_bytes(&self) -> usize {
        self.groups.iter().flatten().fold(0usize, |total, model| {
            total.saturating_add(estimated_bytes(model))
        })
    }
}

enum MovingBlockEntry {
    Pending,
    Missing,
    Ready {
        models: MovingBlockModels,
        bytes: usize,
    },
}

/// Bounded cache indexed by block state, not entity position. Each baked
/// alternative is shared across every entity that selects it.
pub(crate) struct MovingBlockCache {
    request: mpsc::SyncSender<native_world::loaded::BlockState>,
    response: mpsc::Receiver<(native_world::loaded::BlockState, Option<MovingBlockModels>)>,
    entries: BTreeMap<native_world::loaded::BlockState, MovingBlockEntry>,
    order: VecDeque<native_world::loaded::BlockState>,
    active: BTreeSet<native_world::loaded::BlockState>,
    previous_active: BTreeSet<native_world::loaded::BlockState>,
    bytes: usize,
}

impl MovingBlockCache {
    pub(crate) fn new(loader: Arc<Mutex<Loader>>) -> Self {
        let (request, incoming) = mpsc::sync_channel::<native_world::loaded::BlockState>(32);
        let (outgoing, response) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(state) = incoming.recv() {
                let models = loader.lock().ok().and_then(|mut loader| {
                    match loader.load_moving_block_models(&state) {
                        Ok(models) => Some(models),
                        Err(error) => {
                            eprintln!("Cannot load falling block {}: {error:#}", state.name);
                            None
                        }
                    }
                });
                if outgoing.send((state, models)).is_err() {
                    break;
                }
            }
        });
        Self {
            request,
            response,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            active: BTreeSet::new(),
            previous_active: BTreeSet::new(),
            bytes: 0,
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        std::mem::swap(&mut self.active, &mut self.previous_active);
        self.active.clear();
        for (state, result) in self.response.try_iter() {
            if let Some(entry) = self.entries.get_mut(&state) {
                if let MovingBlockEntry::Ready { bytes, .. } = entry {
                    self.bytes = self.bytes.saturating_sub(*bytes);
                }
                *entry = match result {
                    Some(models) => {
                        let bytes = models.estimated_bytes();
                        self.bytes = self.bytes.saturating_add(bytes);
                        MovingBlockEntry::Ready { models, bytes }
                    }
                    None => MovingBlockEntry::Missing,
                };
            }
        }
        self.trim();
    }

    fn trim(&mut self) {
        while self.order.len() > MAX_CACHED_MODELS
            || (self.bytes > MAX_CACHED_BYTES && self.order.len() > 1)
        {
            let oldest = self
                .order
                .iter()
                .position(|key| !self.active.contains(key) && !self.previous_active.contains(key));
            let hard_limit = self.order.len() > MAX_ACTIVE_MODELS
                || (self.bytes > MAX_ACTIVE_BYTES && self.order.len() > 1);
            let Some(index) = oldest.or_else(|| hard_limit.then_some(0)) else {
                break;
            };
            let Some(oldest) = self.order.remove(index) else {
                break;
            };
            if let Some(MovingBlockEntry::Ready { bytes, .. }) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(bytes);
            }
        }
    }

    pub(crate) fn get(
        &mut self,
        state: &native_world::loaded::BlockState,
        start: glam::IVec3,
    ) -> Option<Vec<Arc<HeldModel>>> {
        if let Some(entry) = self.entries.get(state) {
            if !self.active.contains(state) {
                self.active.insert(state.clone());
            }
            return match entry {
                MovingBlockEntry::Ready { models, .. } => models.select(start),
                MovingBlockEntry::Pending | MovingBlockEntry::Missing => None,
            };
        }
        if self.request.try_send(state.clone()).is_ok() {
            self.active.insert(state.clone());
            self.entries
                .insert(state.clone(), MovingBlockEntry::Pending);
            self.order.push_back(state.clone());
            self.trim();
        }
        None
    }
}

pub struct ItemModelCache {
    request: mpsc::SyncSender<ModelKey>,
    response: mpsc::Receiver<(ModelKey, LoadedItem)>,
    entries: HashMap<ModelKey, Entry>,
    order: VecDeque<ModelKey>,
    bytes: usize,
    frame_started: bool,
    active: HashSet<ModelKey>,
    previous_active: HashSet<ModelKey>,
    compass: CompassCache,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompassContext {
    pub dimension: String,
    pub world_spawn: Option<Arc<native_persistence::world::RespawnData>>,
    pub last_death: native_session::LastDeathLocation,
    pub owner: glam::DVec3,
    pub yaw_degrees: f32,
    pub tick: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClockContext {
    pub dimension: String,
    pub game_time: i64,
    pub environment: crate::clock_motion::Environment,
}

#[derive(Default)]
struct CompassCache {
    definitions: HashMap<String, Arc<Value>>,
    definition_rx: Option<mpsc::Receiver<(String, Arc<Value>)>>,
    variants: HashMap<(ModelKey, String), ModelKey>,
    context: Option<CompassContext>,
    wobbler: crate::compass_motion::Wobbler,
    spawn_wobbler: crate::compass_motion::Wobbler,
    recovery_wobbler: crate::compass_motion::Wobbler,
    random_lodestone: crate::compass_motion::RandomNeedle,
    random_spawn: crate::compass_motion::RandomNeedle,
    random_recovery: crate::compass_motion::RandomNeedle,
    clock_context: Option<ClockContext>,
    clock_properties: HashMap<String, crate::clock_motion::TimeProperty>,
    time_items: HashSet<String>,
    time_definitions_revision: u64,
}

impl ItemModelCache {
    pub fn new(loader: Arc<Mutex<Loader>>) -> Self {
        let (request, incoming) = mpsc::sync_channel::<ModelKey>(32);
        let (outgoing, response) = mpsc::channel();
        let (definition_tx, definition_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut inspected = HashSet::new();
            while let Ok(key) = incoming.recv() {
                let model = loader
                    .lock()
                    .ok()
                    .and_then(|mut loader| {
                        let mut captured = None;
                        let model = loader
                            .load_visual_observing(&key, |definition| {
                                if inspected.insert(key.id.clone())
                                    && (matches!(
                                        key.id.as_str(),
                                        "minecraft:compass" | "minecraft:recovery_compass"
                                    ) || uses_item_property(definition, "time")
                                        || uses_item_property(definition, "context_dimension"))
                                {
                                    captured = Some(Arc::new(definition.clone()));
                                }
                            })
                            .ok();
                        if let Some(definition) = captured {
                            let _ = definition_tx.send((key.id.clone(), definition));
                        }
                        model
                    })
                    .map(|mut model| {
                        if model.glint {
                            if let Some((icon, pixels)) = crate::item_gui::render_with_glint(&model)
                            {
                                model.gui_icon = Some(Arc::new(icon));
                                model.gui_glint_pixels = pixels;
                            }
                        } else {
                            model.gui_icon = crate::item_gui::render(&model).map(Arc::new);
                        }
                        // Only the 16×16 result is needed after rasterization.
                        model.gui_glint_quads = None;
                        let bytes = estimated_bytes(&model);
                        (Arc::new(model), bytes)
                    });
                if outgoing.send((key, model)).is_err() {
                    break;
                }
            }
        });
        Self {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache {
                definition_rx: Some(definition_rx),
                ..Default::default()
            },
        }
    }

    pub(crate) fn set_compass_context(&mut self, context: CompassContext) -> bool {
        let changed = self.compass.context.as_ref() != Some(&context);
        self.compass.context = Some(context);
        changed
    }

    pub(crate) fn set_clock_context(&mut self, context: ClockContext) -> bool {
        let changed = self.compass.clock_context.as_ref() != Some(&context);
        self.compass.clock_context = Some(context);
        changed
    }

    pub(crate) fn item_uses_time(&self, id: &str) -> bool {
        id == "minecraft:clock" || self.compass.time_items.contains(id)
    }

    pub(crate) fn time_definition_revision(&self) -> u64 {
        self.compass.time_definitions_revision
    }

    pub(crate) fn time_item_ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once("minecraft:clock").chain(
            self.compass
                .time_items
                .iter()
                .map(String::as_str)
                .filter(|id| *id != "minecraft:clock"),
        )
    }

    pub(crate) fn clock_requires_frame_updates(&self) -> bool {
        let Some(context) = &self.compass.clock_context else {
            return false;
        };
        self.compass.definitions.iter().any(|(id, definition)| {
            let mut key = ModelKey::plain(id);
            key.context_dimension = Some(context.dimension.clone());
            time_range_branch(definition, &key)
                .is_some_and(|(_, source, _)| source == crate::clock_motion::Source::Random)
        })
    }

    fn apply_clock_property(
        &mut self,
        key: &mut ModelKey,
        environment: Option<crate::clock_motion::Environment>,
    ) {
        if key.id != "minecraft:clock" && !self.compass.definitions.contains_key(&key.id) {
            return;
        }
        let Some(context) = &self.compass.clock_context else {
            return;
        };
        key.context_dimension = Some(context.dimension.clone());
        let Some((path, source, wobble)) = self
            .compass
            .definitions
            .get(&key.id)
            .and_then(|definition| time_range_branch(definition, key))
        else {
            return;
        };
        if let Some(value) = self
            .compass
            .clock_properties
            .entry(path)
            .or_default()
            .sample(
                source,
                wobble,
                context.game_time,
                environment.unwrap_or(context.environment),
            )
        {
            key.time_value = value.to_bits();
        }
    }

    /// A non-wobbling compass with no target samples a new random value for
    /// every model evaluation, even when the game tick has not advanced.
    pub(crate) fn compass_requires_frame_updates(&self) -> bool {
        self.compass.definitions.values().any(|definition| {
            ["/model", "/model/on_true", "/model/on_false"]
                .into_iter()
                .filter_map(|path| definition.pointer(path))
                .any(|branch| {
                    branch.get("wobble").and_then(Value::as_bool) == Some(false)
                        && branch
                            .get("type")
                            .and_then(Value::as_str)
                            .is_some_and(|value| {
                                matches!(value, "minecraft:range_dispatch" | "range_dispatch")
                            })
                        && branch
                            .get("property")
                            .and_then(Value::as_str)
                            .is_some_and(|value| matches!(value, "minecraft:compass" | "compass"))
                })
        })
    }

    fn compass_variant(&self, key: &ModelKey) -> Option<(ModelKey, String)> {
        let definition = self.compass.definitions.get(&key.id)?;
        let (selected, transformations) =
            selected_model_with_transformations(definition.get("model")?, key).ok()?;
        let mut base = key.clone();
        base.compass_angle = 0.0_f32.to_bits();
        base.time_value = 0.0_f32.to_bits();
        base.context_dimension = None;
        Some((
            base,
            serde_json::to_string(&(selected, transformations)).ok()?,
        ))
    }

    /// Protect models used in this and the preceding frame. Eviction runs only
    /// after requests are recorded, so a large visible set can finish loading.
    pub fn begin_frame(&mut self) {
        self.frame_started = true;
        std::mem::swap(&mut self.previous_active, &mut self.active);
        self.active.clear();
    }

    /// Returns true when a completed request can change the visible preview.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(receiver) = &self.compass.definition_rx {
            for (id, definition) in receiver.try_iter() {
                if uses_item_property(&definition, "time")
                    && self.compass.time_items.insert(id.clone())
                {
                    self.compass.time_definitions_revision =
                        self.compass.time_definitions_revision.wrapping_add(1);
                }
                self.compass.definitions.insert(id, definition);
            }
        }
        for (id, model) in self.response.try_iter() {
            if let Some(variant) = self.compass_variant(&id) {
                self.compass.variants.insert(variant, id.clone());
            }
            if let Some(entry) = self.entries.get_mut(&id) {
                if let Entry::Ready { bytes, .. } = entry {
                    self.bytes = self.bytes.saturating_sub(*bytes);
                }
                *entry = model.map_or(Entry::Missing, |(model, bytes)| {
                    self.bytes = self.bytes.saturating_add(bytes);
                    Entry::Ready { model, bytes }
                });
                changed = true;
            }
        }
        self.trim();
        changed
    }

    fn trim(&mut self) {
        while self.order.len() > MAX_CACHED_MODELS
            || (self.bytes > MAX_CACHED_BYTES && self.order.len() > 1)
        {
            let oldest = self.order.iter().position(|key| {
                !self.frame_started
                    || (!self.active.contains(key) && !self.previous_active.contains(key))
            });
            let hard_limit = self.order.len() > MAX_ACTIVE_MODELS
                || (self.bytes > MAX_ACTIVE_BYTES && self.order.len() > 1);
            let Some(index) = oldest.or_else(|| hard_limit.then_some(0)) else {
                break;
            };
            let Some(oldest) = self.order.remove(index) else {
                break;
            };
            if let Some(Entry::Ready { bytes, .. }) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(bytes);
            }
            self.compass.variants.retain(|_, key| key != &oldest);
        }
    }

    pub fn get(&mut self, id: &str) -> Option<Arc<HeldModel>> {
        let mut key = ModelKey::plain(id);
        self.apply_clock_property(&mut key, None);
        self.get_key(key)
    }

    pub fn get_item(&mut self, item: &ItemStack) -> Option<Arc<HeldModel>> {
        self.get_item_seeded(item, 0)
    }

    /// Warm an item while it is not yet visible without advancing a baked
    /// compass or time property for an owner Java has not evaluated.
    pub(crate) fn prefetch_item(&mut self, item: &ItemStack) {
        let _ = self.get_key(ModelKey::from_item(item));
    }

    pub(crate) fn get_item_seeded(
        &mut self,
        item: &ItemStack,
        seed: i32,
    ) -> Option<Arc<HeldModel>> {
        self.get_item_with_state(item, seed, false)
    }

    pub(crate) fn get_item_in_use(
        &mut self,
        item: &ItemStack,
        using_item: bool,
    ) -> Option<Arc<HeldModel>> {
        let model = self.get_item_with_state(item, 0, using_item);
        if model.is_none() && using_item {
            // Keep the hand visible until the worker has baked the active variant.
            self.get_item_with_state(item, 0, false)
        } else {
            model
        }
    }

    fn get_item_with_state(
        &mut self,
        item: &ItemStack,
        seed: i32,
        using_item: bool,
    ) -> Option<Arc<HeldModel>> {
        let mut key = ModelKey::from_item(item);
        key.using_item = using_item;
        self.apply_clock_property(&mut key, None);
        if let Some(definition) = self.compass.definitions.get(&key.id)
            && let Some(branch) = compass_range_branch(definition, &key)
            && let Some(context) = self.compass.context.as_ref()
        {
            let wobble = branch
                .get("wobble")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let target = match branch.get("target").and_then(Value::as_str) {
                Some("lodestone") => item
                    .components()
                    .get("minecraft:lodestone_tracker")
                    .and_then(native_session::lodestone::Tracker::parse)
                    .map(|tracker| {
                        let target = tracker
                            .target
                            .filter(|target| {
                                format!("{}:{}", target.dimension.namespace, target.dimension.path)
                                    == context.dimension
                            })
                            .map(|target| target.position);
                        (
                            target,
                            &mut self.compass.wobbler,
                            &mut self.compass.random_lodestone,
                        )
                    }),
                Some("spawn") => context.world_spawn.as_ref().map(|spawn| {
                    let target =
                        (format!("{}:{}", spawn.dimension.namespace, spawn.dimension.path)
                            == context.dimension)
                            .then(|| glam::IVec3::from_array(spawn.position));
                    (
                        target,
                        &mut self.compass.spawn_wobbler,
                        &mut self.compass.random_spawn,
                    )
                }),
                Some("recovery") => match &context.last_death {
                    native_session::LastDeathLocation::Unknown => None,
                    native_session::LastDeathLocation::Absent => Some((
                        None,
                        &mut self.compass.recovery_wobbler,
                        &mut self.compass.random_recovery,
                    )),
                    native_session::LastDeathLocation::At(location) => {
                        let target = (format!(
                            "{}:{}",
                            location.dimension.namespace, location.dimension.path
                        ) == context.dimension)
                            .then_some(location.position);
                        Some((
                            target,
                            &mut self.compass.recovery_wobbler,
                            &mut self.compass.random_recovery,
                        ))
                    }
                },
                _ => None,
            };
            if let Some((target, wobbler, random)) = target {
                let angle = target
                    .and_then(|target| {
                        crate::compass_motion::local_target_angle(
                            wobbler,
                            context.tick,
                            context.yaw_degrees,
                            context.owner,
                            target,
                            wobble,
                        )
                    })
                    .unwrap_or_else(|| random.angle(context.tick, seed, wobble));
                key.compass_angle = angle.to_bits();
            }
        }
        self.get_key(key)
    }

    #[cfg(test)]
    pub(crate) fn get_dropped_item(
        &mut self,
        item: &native_session::items::DroppedItem,
    ) -> Option<Arc<HeldModel>> {
        self.get_dropped_item_with_time(item, crate::clock_motion::Environment::default())
    }

    pub(crate) fn get_dropped_item_with_time(
        &mut self,
        item: &native_session::items::DroppedItem,
        environment: crate::clock_motion::Environment,
    ) -> Option<Arc<HeldModel>> {
        let mut key = ModelKey::from_item(&item.stack);
        self.apply_clock_property(&mut key, Some(environment));
        if let Some(definition) = self.compass.definitions.get(&key.id)
            && let Some(branch) = compass_range_branch(definition, &key)
            && let Some(context) = self.compass.context.as_ref()
        {
            let wobble = branch
                .get("wobble")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let target = match branch.get("target").and_then(Value::as_str) {
                Some("lodestone") => item
                    .stack
                    .components()
                    .get("minecraft:lodestone_tracker")
                    .and_then(native_session::lodestone::Tracker::parse)
                    .map(|tracker| {
                        let pos = tracker
                            .target
                            .filter(|target| {
                                format!("{}:{}", target.dimension.namespace, target.dimension.path)
                                    == context.dimension
                            })
                            .map(|target| target.position);
                        (pos, &mut self.compass.random_lodestone)
                    }),
                Some("spawn") => context.world_spawn.as_ref().map(|spawn| {
                    let pos = (format!("{}:{}", spawn.dimension.namespace, spawn.dimension.path)
                        == context.dimension)
                        .then(|| glam::IVec3::from_array(spawn.position));
                    (pos, &mut self.compass.random_spawn)
                }),
                // A dropped item is not a player, so Java's recovery target is absent.
                Some("recovery") => Some((None, &mut self.compass.random_recovery)),
                _ => None,
            };
            if let Some((target, random)) = target {
                let angle = target
                    .and_then(|target| {
                        crate::compass_motion::dropped_target_angle(
                            item.position,
                            target,
                            item.item_age,
                            item.bob_offset,
                        )
                    })
                    .unwrap_or_else(|| random.angle(context.tick, item.entity_id, wobble));
                key.compass_angle = angle.to_bits();
            }
        }
        self.get_key(key)
    }

    fn get_key(&mut self, mut key: ModelKey) -> Option<Arc<HeldModel>> {
        let variant = self.compass_variant(&key);
        if let Some(existing) = variant.as_ref().and_then(|v| self.compass.variants.get(v))
            && self.entries.contains_key(existing)
        {
            key = existing.clone();
        }
        if let Some(entry) = self.entries.get(&key) {
            if self.frame_started {
                self.active.insert(key);
            }
            return match entry {
                Entry::Ready { model, .. } => Some(Arc::clone(model)),
                _ => None,
            };
        }
        if self.request.try_send(key.clone()).is_ok() {
            if let Some(variant) = variant {
                self.compass.variants.insert(variant, key.clone());
            }
            if self.frame_started {
                self.active.insert(key.clone());
            }
            self.entries.insert(key.clone(), Entry::Pending);
            self.order.push_back(key);
            self.trim();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn plant_particle_sprites_follow_blockstate_model_and_resource_pack() {
        use native_session::loaded::TerrainParticleKind;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let vanilla = open_loader(&game, &[])
            .load_plant_particle_sprites()
            .unwrap();
        assert_eq!(vanilla.len(), 4);
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("blockstates")).unwrap();
        std::fs::create_dir_all(base.join("models/block")).unwrap();
        std::fs::create_dir_all(base.join("textures/block")).unwrap();
        std::fs::write(
            base.join("blockstates/short_grass.json"),
            br#"{"variants":{"":{"model":"minecraft:block/custom_plant"}}}"#,
        )
        .unwrap();
        std::fs::write(
            base.join("blockstates/honey_block.json"),
            br#"{"variants":{"":{"model":"minecraft:block/custom_plant"}}}"#,
        )
        .unwrap();
        std::fs::write(base.join("models/block/custom_plant.json"), br##"{"textures":{"particle":"#texture","texture":"minecraft:block/custom_particle"}}"##).unwrap();
        RgbaImage::from_pixel(4, 4, image::Rgba([7, 11, 13, 255]))
            .save(base.join("textures/block/custom_particle.png"))
            .unwrap();
        let selected = open_loader(&game, &[pack.path().to_path_buf()])
            .load_plant_particle_sprites()
            .unwrap();
        let (image, opaque) = &selected[&TerrainParticleKind::ShortGrass];
        assert_eq!(image.get_pixel(0, 0).0, [7, 11, 13, 255]);
        assert!(*opaque);
        assert_eq!(
            selected[&TerrainParticleKind::HoneyBlock]
                .0
                .get_pixel(0, 0)
                .0,
            [7, 11, 13, 255]
        );
        assert_eq!(selected.len(), 4);
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn bubble_sprites_follow_particle_definition_and_pack() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let sprites = open_loader(&game, &[]).load_bubble_sprites().unwrap();
        assert_eq!(sprites.len(), 1);
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("particles")).unwrap();
        std::fs::create_dir_all(base.join("textures/particle")).unwrap();
        std::fs::write(
            base.join("particles/bubble.json"),
            br#"{"textures":["minecraft:test_bubble","minecraft:test_bubble"]}"#,
        )
        .unwrap();
        RgbaImage::from_pixel(4, 4, image::Rgba([7, 11, 13, 255]))
            .save(base.join("textures/particle/test_bubble.png"))
            .unwrap();
        let sprites = open_loader(&game, &[pack.path().to_path_buf()])
            .load_bubble_sprites()
            .unwrap();
        assert_eq!(sprites.len(), 2);
        let (image, uv) = sprites.get(0).unwrap();
        let (second, second_uv) = sprites.get(1).unwrap();
        assert!(Arc::ptr_eq(image, second));
        assert_eq!(uv, second_uv);
        assert_eq!(
            image
                .get_pixel(
                    (uv[0] * image.width() as f32) as u32,
                    (uv[1] * image.height() as f32) as u32
                )
                .0,
            [7, 11, 13, 255]
        );
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn ambient_bubble_sprites_follow_both_particle_definitions() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut vanilla = open_loader(&game, &[]);
        assert_eq!(vanilla.load_bubble_column_up_sprites().unwrap().len(), 1);
        assert_eq!(vanilla.load_current_down_sprites().unwrap().len(), 1);
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("particles")).unwrap();
        std::fs::create_dir_all(base.join("textures/particle")).unwrap();
        for (definition, texture, color) in [
            ("bubble_column_up", "custom_up", [7, 11, 13, 255]),
            ("current_down", "custom_down", [17, 19, 23, 255]),
        ] {
            std::fs::write(
                base.join(format!("particles/{definition}.json")),
                format!(r#"{{"textures":["minecraft:{texture}"]}}"#),
            )
            .unwrap();
            RgbaImage::from_pixel(4, 4, image::Rgba(color))
                .save(base.join(format!("textures/particle/{texture}.png")))
                .unwrap();
        }
        let mut selected = open_loader(&game, &[pack.path().to_path_buf()]);
        for (sprites, color) in [
            (
                selected.load_bubble_column_up_sprites().unwrap(),
                [7, 11, 13, 255],
            ),
            (
                selected.load_current_down_sprites().unwrap(),
                [17, 19, 23, 255],
            ),
        ] {
            let (image, uv) = sprites.get(0).unwrap();
            assert_eq!(
                image
                    .get_pixel(
                        (uv[0] * image.width() as f32) as u32,
                        (uv[1] * image.height() as f32) as u32
                    )
                    .0,
                color
            );
        }
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn splash_sprites_follow_particle_definition_and_pack() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        assert_eq!(
            open_loader(&game, &[]).load_splash_sprites().unwrap().len(),
            4
        );
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("particles")).unwrap();
        std::fs::create_dir_all(base.join("textures/particle")).unwrap();
        std::fs::write(
            base.join("particles/splash.json"),
            br#"{"textures":["minecraft:test_splash"]}"#,
        )
        .unwrap();
        RgbaImage::from_pixel(4, 4, image::Rgba([7, 11, 13, 255]))
            .save(base.join("textures/particle/test_splash.png"))
            .unwrap();
        let sprites = open_loader(&game, &[pack.path().to_path_buf()])
            .load_splash_sprites()
            .unwrap();
        assert_eq!(sprites.len(), 1);
        let (image, uv) = sprites.get(0).unwrap();
        assert_eq!(
            image
                .get_pixel(
                    (uv[0] * image.width() as f32) as u32,
                    (uv[1] * image.height() as f32) as u32
                )
                .0,
            [7, 11, 13, 255]
        );
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn large_smoke_sprites_follow_particle_definition_and_pack() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let sprites = open_loader(&game, &[]).load_large_smoke_sprites().unwrap();
        assert_eq!(sprites.len(), 8);
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("particles")).unwrap();
        std::fs::create_dir_all(base.join("textures/particle")).unwrap();
        std::fs::write(
            base.join("particles/large_smoke.json"),
            br#"{"textures":["minecraft:test_smoke","minecraft:test_smoke"]}"#,
        )
        .unwrap();
        RgbaImage::from_pixel(4, 4, image::Rgba([7, 11, 13, 255]))
            .save(base.join("textures/particle/test_smoke.png"))
            .unwrap();
        let sprites = open_loader(&game, &[pack.path().to_path_buf()])
            .load_large_smoke_sprites()
            .unwrap();
        assert_eq!(sprites.len(), 2);
        let (image, uv) = sprites.get(0).unwrap();
        let (second, second_uv) = sprites.get(1).unwrap();
        assert!(Arc::ptr_eq(image, second));
        assert_eq!(uv, second_uv);
        assert_eq!(
            image
                .get_pixel(
                    (uv[0] * image.width() as f32) as u32,
                    (uv[1] * image.height() as f32) as u32
                )
                .0,
            [7, 11, 13, 255]
        );
    }

    #[test]
    fn compass_conditions_and_ranges_choose_component_and_threshold() {
        let definition = serde_json::json!({"type":"minecraft:condition","property":"minecraft:has_component","component":"minecraft:lodestone_tracker",
            "on_false":{"type":"minecraft:range_dispatch","property":"minecraft:compass","target":"spawn","scale":32.0,
                "entries":[{"threshold":15.5,"model":{"type":"minecraft:model","model":"half"}},{"threshold":0.0,"model":{"type":"minecraft:model","model":"zero"}}],
                "fallback":{"type":"minecraft:model","model":"fallback"}},
            "on_true":{"type":"minecraft:model","model":"linked"}});
        let mut key = ModelKey::plain("minecraft:compass");
        assert_eq!(selected_model(&definition, &key).unwrap()["model"], "zero");
        key.compass_angle = (15.5_f32 / 32.0).to_bits();
        assert_eq!(selected_model(&definition, &key).unwrap()["model"], "half");
        key.compass_angle = (-0.1_f32).to_bits();
        assert_eq!(
            selected_model(&definition, &key).unwrap()["model"],
            "fallback"
        );
        key.compass_angle = f32::NAN.to_bits();
        assert_eq!(
            selected_model(&definition, &key).unwrap()["model"],
            "fallback"
        );
        key.lodestone_tracker = true;
        assert_eq!(
            selected_model(&definition, &key).unwrap()["model"],
            "linked"
        );
    }

    #[test]
    fn using_item_selects_the_matching_branch_and_keeps_parent_transforms() {
        let definition = serde_json::json!({
            "type": "minecraft:condition", "property": "minecraft:using_item",
            "transformation": {"scale": [1, -1, -1]},
            "on_false": {"type": "minecraft:special", "base": "minecraft:item/shield",
                         "model": {"type": "minecraft:shield"}},
            "on_true": {"type": "minecraft:special", "base": "minecraft:item/shield_blocking",
                        "transformation": {"translation": [1, 0, 0]},
                        "model": {"type": "minecraft:shield"}}
        });
        let mut key = ModelKey::plain("minecraft:shield");
        let (normal, transforms) = selected_model_with_transformations(&definition, &key).unwrap();
        assert_eq!(normal["base"], "minecraft:item/shield");
        assert_eq!(transforms.len(), 1);
        key.using_item = true;
        let (blocking, transforms) =
            selected_model_with_transformations(&definition, &key).unwrap();
        assert_eq!(blocking["base"], "minecraft:item/shield_blocking");
        assert_eq!(transforms.len(), 2);
    }

    #[test]
    fn compass_resource_pack_can_disable_wobble() {
        let (request, _) = mpsc::sync_channel(1);
        let (_, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        let mut definition = serde_json::json!({"model":{
            "type":"minecraft:condition","property":"minecraft:has_component",
            "on_false":{"type":"minecraft:range_dispatch","property":"minecraft:compass","target":"spawn","wobble":false},
            "on_true":{"type":"minecraft:range_dispatch","property":"minecraft:compass","target":"lodestone"}
        }});
        let key = ModelKey::plain("minecraft:compass");
        assert_eq!(
            compass_range_branch(&definition, &key).unwrap()["wobble"],
            false
        );
        cache
            .compass
            .definitions
            .insert(key.id.clone(), Arc::new(definition.clone()));
        assert!(cache.compass_requires_frame_updates());
        definition["model"]["on_false"]["wobble"] = serde_json::json!(true);
        cache
            .compass
            .definitions
            .insert(key.id, Arc::new(definition));
        assert!(!cache.compass_requires_frame_updates());
    }

    #[test]
    fn unwobbled_compass_changes_model_within_the_same_tick() {
        use native_persistence::nbt::Tag;
        let (request, requests) = mpsc::sync_channel(4);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.compass.definitions.insert("minecraft:recovery_compass".into(), Arc::new(serde_json::json!({
            "model":{"type":"minecraft:range_dispatch","property":"minecraft:compass","target":"recovery","wobble":false,
                "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"first"}},
                    {"threshold":0.5,"model":{"type":"minecraft:model","model":"second"}}]}
        })));
        let item = ItemStack::new(
            "minecraft:recovery_compass".into(),
            1,
            64,
            Tag::Compound(vec![]),
        )
        .unwrap();
        let mut context = CompassContext {
            dimension: "minecraft:overworld".into(),
            world_spawn: None,
            last_death: native_session::LastDeathLocation::At(native_session::lodestone::Target {
                dimension: ResourceId::parse("minecraft:overworld").unwrap(),
                position: glam::IVec3::new(10, 0, 0),
            }),
            owner: glam::DVec3::splat(0.5),
            yaw_degrees: 0.0,
            tick: 7,
        };
        cache.set_compass_context(context.clone());
        cache.get_item(&item);
        let first = requests.try_recv().unwrap();
        context.yaw_degrees = 180.0;
        cache.set_compass_context(context);
        cache.get_item(&item);
        let second = requests.try_recv().unwrap();
        assert_eq!(f32::from_bits(first.compass_angle), 0.75);
        assert_eq!(f32::from_bits(second.compass_angle), 0.25);
    }

    #[test]
    fn compass_model_cache_reuses_selected_resource_pack_variant() {
        let (request, requests) = mpsc::sync_channel(16);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.compass.definitions.insert("minecraft:compass".into(), Arc::new(serde_json::json!({
            "model":{"type":"minecraft:range_dispatch","property":"minecraft:compass","target":"lodestone","scale":1.0,
            "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"first"}},
            {"threshold":0.12345,"model":{"type":"minecraft:model","model":"second"}}]}
        })));
        let mut key = ModelKey::plain("minecraft:compass");
        key.compass_angle = 0.13_f32.to_bits();
        assert!(cache.get_key(key.clone()).is_none());
        assert_eq!(requests.try_recv().unwrap(), key);
        key.compass_angle = 0.91_f32.to_bits();
        assert!(cache.get_key(key.clone()).is_none());
        assert!(
            requests.try_recv().is_err(),
            "same selected model must reuse the pending request"
        );
        key.compass_angle = 0.12344_f32.to_bits();
        assert!(cache.get_key(key.clone()).is_none());
        assert_eq!(requests.try_recv().unwrap(), key);
    }

    #[test]
    fn clock_selects_dimension_and_uses_each_owners_environment() {
        let (request, requests) = mpsc::sync_channel(16);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        let definition = serde_json::json!({"model":{
            "type":"minecraft:select", "property":"minecraft:context_dimension",
            "cases":[{"when":["minecraft:overworld", "example:day"], "model":{
                "type":"minecraft:range_dispatch", "property":"minecraft:time", "source":"daytime", "wobble":false,
                "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"day_early"}},
                    {"threshold":0.5,"model":{"type":"minecraft:model","model":"day_late"}}]}}],
            "fallback":{"type":"minecraft:range_dispatch", "property":"minecraft:time", "source":"moon_phase", "wobble":false,
                "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"moon_early"}},
                    {"threshold":0.5,"model":{"type":"minecraft:model","model":"moon_late"}}]}
        }});
        cache
            .compass
            .definitions
            .insert("minecraft:clock".into(), Arc::new(definition));
        let item = ItemStack::new("minecraft:clock".into(), 1, 64, Tag::Compound(vec![])).unwrap();
        cache.set_clock_context(ClockContext {
            dimension: "minecraft:overworld".into(),
            game_time: 8,
            environment: crate::clock_motion::Environment {
                sun_angle: Some(90.0),
                moon_phase: Some(0),
            },
        });
        cache.get_item(&item);
        let held = requests.try_recv().unwrap();
        assert_eq!(f32::from_bits(held.time_value), 0.25);
        assert_eq!(
            selected_model(
                &cache.compass.definitions["minecraft:clock"]["model"],
                &held
            )
            .unwrap()["model"],
            "day_early"
        );
        let dropped = native_session::items::DroppedItem {
            entity_id: 1,
            item_age: 0,
            position: glam::DVec3::ZERO,
            previous_position: glam::DVec3::ZERO,
            stack: item.clone(),
            age: 0,
            bob_offset: 0.0,
        };
        cache.get_dropped_item_with_time(
            &dropped,
            crate::clock_motion::Environment {
                sun_angle: Some(270.0),
                moon_phase: Some(0),
            },
        );
        let dropped = requests.try_recv().unwrap();
        assert_eq!(f32::from_bits(dropped.time_value), 0.75);
        assert_eq!(
            selected_model(
                &cache.compass.definitions["minecraft:clock"]["model"],
                &dropped
            )
            .unwrap()["model"],
            "day_late"
        );
        cache.set_clock_context(ClockContext {
            dimension: "minecraft:the_nether".into(),
            game_time: 8,
            environment: crate::clock_motion::Environment {
                sun_angle: Some(0.0),
                moon_phase: Some(6),
            },
        });
        cache.get_item(&item);
        let nether = requests.try_recv().unwrap();
        assert_eq!(f32::from_bits(nether.time_value), 0.75);
        assert_eq!(
            selected_model(
                &cache.compass.definitions["minecraft:clock"]["model"],
                &nether
            )
            .unwrap()["model"],
            "moon_late"
        );
        assert_eq!(cache.compass.clock_properties.len(), 2);
    }

    #[test]
    fn dynamic_model_cache_distinguishes_parent_transformations() {
        let (request, requests) = mpsc::sync_channel(4);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.compass.definitions.insert("minecraft:clock".into(), Arc::new(serde_json::json!({
            "model":{"type":"minecraft:select","property":"minecraft:context_dimension",
                "cases":[{"when":"minecraft:overworld","model":{
                    "type":"minecraft:model","model":"example:same","transformation":{"translation":[1,0,0]}}}],
                "fallback":{"type":"minecraft:model","model":"example:same","transformation":{"translation":[0,1,0]}}}
        })));
        let mut first = ModelKey::plain("minecraft:clock");
        first.context_dimension = Some("minecraft:overworld".into());
        cache.get_key(first.clone());
        assert_eq!(requests.try_recv().unwrap(), first);
        let mut second = first.clone();
        second.context_dimension = Some("minecraft:the_nether".into());
        cache.get_key(second.clone());
        assert_eq!(requests.try_recv().unwrap(), second);
    }

    #[test]
    fn prefetch_does_not_advance_clock_and_first_owner_sets_tick_target() {
        let (request, _requests) = mpsc::sync_channel(4);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.compass.definitions.insert("minecraft:clock".into(), Arc::new(serde_json::json!({
            "model":{"type":"minecraft:range_dispatch","property":"minecraft:time","source":"daytime",
                "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"first"}}]}
        })));
        let item = ItemStack::new("minecraft:clock".into(), 1, 64, Tag::Compound(vec![])).unwrap();
        let environment = |angle| crate::clock_motion::Environment {
            sun_angle: Some(angle),
            moon_phase: Some(0),
        };
        cache.set_clock_context(ClockContext {
            dimension: "minecraft:overworld".into(),
            game_time: 1,
            environment: environment(90.0),
        });
        cache.prefetch_item(&item);
        assert!(cache.compass.clock_properties.is_empty());
        let mut hand = ModelKey::from_item(&item);
        cache.apply_clock_property(&mut hand, None);
        let mut dropped = ModelKey::from_item(&item);
        cache.apply_clock_property(&mut dropped, Some(environment(270.0)));
        assert_eq!(hand.time_value, dropped.time_value);
        cache.set_clock_context(ClockContext {
            dimension: "minecraft:overworld".into(),
            game_time: 2,
            environment: environment(90.0),
        });
        cache.apply_clock_property(&mut dropped, Some(environment(270.0)));
        cache.apply_clock_property(&mut hand, None);
        assert_eq!(hand.time_value, dropped.time_value);
    }

    #[test]
    fn random_time_property_is_evaluated_every_frame_with_or_without_wobble() {
        let (request, _requests) = mpsc::sync_channel(4);
        let (_results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.set_clock_context(ClockContext {
            dimension: "minecraft:the_nether".into(),
            game_time: 1,
            environment: crate::clock_motion::Environment::default(),
        });
        for wobble in [true, false] {
            cache.compass.definitions.insert("minecraft:clock".into(), Arc::new(serde_json::json!({
                "model":{"type":"minecraft:range_dispatch","property":"minecraft:time","source":"random","wobble":wobble}
            })));
            assert!(cache.clock_requires_frame_updates());
        }
        cache.compass.definitions.insert("minecraft:clock".into(), Arc::new(serde_json::json!({
            "model":{"type":"minecraft:range_dispatch","property":"minecraft:time","source":"daytime"}
        })));
        assert!(!cache.clock_requires_frame_updates());
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn clock_models_load_all_vanilla_frames_in_both_dimension_branches() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        let definition: Value = serde_json::from_slice(
            &loader
                .stack
                .read_asset("assets/minecraft/items/clock.json")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        for dimension in ["minecraft:overworld", "minecraft:the_nether"] {
            for frame in 0..64 {
                let mut key = ModelKey::plain("minecraft:clock");
                key.context_dimension = Some(dimension.into());
                key.time_value = (frame as f32 / 64.0).to_bits();
                assert_eq!(
                    selected_model(&definition["model"], &key).unwrap()["model"],
                    format!("minecraft:item/clock_{frame:02}")
                );
                let model = loader
                    .load_visual(&key)
                    .unwrap_or_else(|error| panic!("{dimension} frame {frame}: {error:#}"));
                assert_eq!(model.sprite_layers.len(), 1);
                assert!(!model.quads.is_empty());
                assert!(crate::item_gui::render(&model).is_some());
            }
        }
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn clock_resource_pack_animates_other_item_models() {
        use std::time::{Duration, Instant};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let pack = tempfile::tempdir().unwrap();
        let items = pack.path().join("assets/minecraft/items");
        std::fs::create_dir_all(&items).unwrap();
        let definition = serde_json::json!({"model":{
            "type":"minecraft:select", "property":"minecraft:context_dimension",
            "cases":[{"when":"minecraft:overworld","model":{
                "type":"minecraft:range_dispatch", "property":"minecraft:time", "source":"daytime", "wobble":false,
                "entries":[{"threshold":0.0,"model":{"type":"minecraft:model","model":"minecraft:item/clock_00"}},
                    {"threshold":0.5,"model":{"type":"minecraft:model","model":"minecraft:item/clock_32"}}]}}]
        }});
        std::fs::write(
            items.join("diamond.json"),
            serde_json::to_vec(&definition).unwrap(),
        )
        .unwrap();
        let mut expected_loader = open_loader(&game, &[]);
        let mut expected = Vec::new();
        for frame in ["00", "32"] {
            let bytes = expected_loader
                .stack
                .read_asset(&format!("assets/minecraft/textures/item/clock_{frame}.png"))
                .unwrap()
                .unwrap();
            expected.push(image::load_from_memory(&bytes).unwrap().to_rgba8());
        }
        let loader = open_loader(&game, &[pack.path().to_path_buf()]);
        let mut cache = ItemModelCache::new(Arc::new(Mutex::new(loader)));
        let item =
            ItemStack::new("minecraft:diamond".into(), 1, 64, Tag::Compound(vec![])).unwrap();
        let context = |sun_angle| ClockContext {
            dimension: "minecraft:overworld".into(),
            game_time: 5,
            environment: crate::clock_motion::Environment {
                sun_angle: Some(sun_angle),
                moon_phase: Some(0),
            },
        };
        cache.set_clock_context(context(90.0));
        cache.get_item(&item);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !cache.item_uses_time(item.id()) {
            cache.poll();
            assert!(
                Instant::now() < deadline,
                "time property was not discovered"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cache.time_definition_revision() > 0);
        for (angle, expected) in [(90.0, &expected[0]), (270.0, &expected[1])] {
            cache.set_clock_context(context(angle));
            let model = loop {
                cache.poll();
                if let Some(model) = cache.get_item(&item) {
                    break model;
                }
                assert!(Instant::now() < deadline, "time model did not load");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(model.sprite_layers[0].texture.as_ref(), expected);
        }
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn compass_and_recovery_compass_models_load_all_vanilla_frames() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        for id in ["minecraft:compass", "minecraft:recovery_compass"] {
            for linked in [false, true] {
                if id == "minecraft:recovery_compass" && linked {
                    continue;
                }
                for frame in 0..32 {
                    let mut key = ModelKey::plain(id);
                    key.lodestone_tracker = linked;
                    key.compass_angle = (frame as f32 / 32.0).to_bits();
                    let model = loader
                        .load_visual(&key)
                        .unwrap_or_else(|error| panic!("{id} {linked} {frame}: {error:#}"));
                    assert_eq!(model.sprite_layers.len(), 1);
                    assert!(!model.quads.is_empty());
                    assert!(crate::item_gui::render(&model).is_some());
                }
            }
        }
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn compass_range_boundaries_match_java() {
        use std::process::Command;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut stack = ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let version = game.join("versions/26.3");
        let metadata: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("CompassRangeOracle.java");
        let output = temp.path().join("ranges.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/CompassRangeOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("CompassRangeOracle")
                .arg(version.join("26.3.jar"))
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "Java oracle failed:\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 33 * 3 * 3);
        let definitions: HashMap<_, Value> = ["compass", "recovery_compass"]
            .into_iter()
            .map(|id| {
                let bytes = stack
                    .read_asset(&format!("assets/minecraft/items/{id}.json"))
                    .unwrap()
                    .unwrap();
                (id, serde_json::from_slice(&bytes).unwrap())
            })
            .collect();
        for row in rows {
            let id = row["id"].as_str().unwrap();
            let mut key = ModelKey::plain(&format!("minecraft:{id}"));
            key.lodestone_tracker = row["linked"].as_bool().unwrap();
            key.compass_angle = row["bits"].as_i64().unwrap() as i32 as u32;
            let model = selected_model(&definitions[id]["model"], &key)
                .ok()
                .and_then(|v| v["model"].as_str());
            assert_eq!(model, row["model"].as_str(), "{row}");
        }
    }

    #[test]
    fn select_uses_trim_material_and_palette_preserves_alpha() {
        let model = serde_json::json!({"type":"minecraft:select","property":"minecraft:trim_material","cases":[{"when":["minecraft:quartz","minecraft:iron"],"model":{"type":"minecraft:model","model":"minecraft:item/trimmed"}}],"fallback":{"type":"minecraft:model","model":"minecraft:item/plain"}});
        let mut key = ModelKey::plain("minecraft:iron_helmet");
        assert_eq!(
            selected_model(&model, &key).unwrap()["model"],
            "minecraft:item/plain"
        );
        key.trim_material = Some("minecraft:quartz".into());
        assert_eq!(
            selected_model(&model, &key).unwrap()["model"],
            "minecraft:item/trimmed"
        );
        key.trim_material = Some("example:unknown".into());
        assert_eq!(
            selected_model(&model, &key).unwrap()["model"],
            "minecraft:item/plain"
        );
        let source = RgbaImage::from_raw(2, 1, vec![10, 20, 30, 255, 40, 50, 60, 0]).unwrap();
        let target =
            RgbaImage::from_raw(2, 1, vec![100, 110, 120, 128, 200, 210, 220, 255]).unwrap();
        let input =
            RgbaImage::from_raw(3, 1, vec![10, 20, 30, 128, 40, 50, 60, 255, 10, 20, 30, 0])
                .unwrap();
        let output = apply_palette(input, &source, &target).unwrap();
        assert_eq!(output.get_pixel(0, 0).0, [100, 110, 120, 64]);
        assert_eq!(output.get_pixel(1, 0).0, [40, 50, 60, 255]);
        assert_eq!(output.get_pixel(2, 0).0, [10, 20, 30, 0]);
    }

    #[test]
    fn model_cache_separates_trim_and_dye_for_the_same_item() {
        let item = |material: &str, dye: i32| {
            ItemStack::new(
                "minecraft:leather_helmet".into(),
                1,
                1,
                Tag::Compound(vec![
                    (
                        "minecraft:trim".into(),
                        Tag::Compound(vec![("material".into(), Tag::String(material.into()))]),
                    ),
                    ("minecraft:dyed_color".into(), Tag::Int(dye)),
                ]),
            )
            .unwrap()
        };
        let first = ModelKey::from_item(&item("quartz", 0x123456));
        let second = ModelKey::from_item(&item("minecraft:iron", 0x123456));
        let third = ModelKey::from_item(&item("minecraft:quartz", 0x654321));
        assert_eq!(first.trim_material.as_deref(), Some("minecraft:quartz"));
        assert_ne!(first, second);
        assert_ne!(first, third);
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn palette_mapping_matches_java_for_transparency_and_duplicate_colors() {
        use std::process::Command;
        const JAVA: &str = r#"
import java.nio.file.*;
import com.google.gson.*;
import net.minecraft.client.resources.palette.Palette;
import net.minecraft.client.resources.palette.PaletteMapping;
public class PaletteOracle {
  public static void main(String[] args) throws Exception {
    var data=JsonParser.parseString(Files.readString(Path.of(args[0]))).getAsJsonObject();
    int[] from=new int[data.getAsJsonArray("from").size()], to=new int[from.length];
    for(int i=0;i<from.length;i++){from[i]=data.getAsJsonArray("from").get(i).getAsInt();to[i]=data.getAsJsonArray("to").get(i).getAsInt();}
    var mapping=PaletteMapping.create(Palette.of(from),Palette.of(to)); var out=new JsonArray();
    for(var value:data.getAsJsonArray("input"))out.add(mapping.apply(value.getAsInt()));
    Files.writeString(Path.of(args[1]),new Gson().toJson(out));
  }
}
"#;
        let source = [0xff112233_u32, 0x00445566, 0x80112233, 0xffabcdef];
        let target = [0xff102030_u32, 0xff405060, 0x80405060, 0x00010203];
        let mut pixels = Vec::new();
        for alpha in 0..=255_u32 {
            for color in [0x112233, 0x445566, 0xabcdef, 0x928374] {
                pixels.push((alpha << 24) | color);
            }
        }
        let signed = |values: &[u32]| values.iter().map(|value| *value as i32).collect::<Vec<_>>();
        let temp = tempfile::tempdir().unwrap();
        let java_source = temp.path().join("PaletteOracle.java");
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(&java_source, JAVA).unwrap();
        std::fs::write(&input, serde_json::to_vec(&serde_json::json!({"from":signed(&source),"to":signed(&target),"input":signed(&pixels)})).unwrap()).unwrap();
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let _verified = ResourceStack::open(&game).unwrap();
        let version = game.join("versions/26.3");
        let metadata: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in metadata["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let run = |command: &mut Command| {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "Java palette oracle failed:\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg(&java_source));
        run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("PaletteOracle")
            .arg(&input)
            .arg(&output));
        let expected: Vec<i32> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        let image = |values: &[u32]| {
            RgbaImage::from_fn(values.len() as u32, 1, |x, _| {
                let value = values[x as usize];
                image::Rgba([
                    (value >> 16) as u8,
                    (value >> 8) as u8,
                    value as u8,
                    (value >> 24) as u8,
                ])
            })
        };
        let actual = apply_palette(image(&pixels), &image(&source), &image(&target)).unwrap();
        for (index, (pixel, expected)) in actual.pixels().zip(expected).enumerate() {
            let argb = (u32::from(pixel[3]) << 24)
                | (u32::from(pixel[0]) << 16)
                | (u32::from(pixel[1]) << 8)
                | u32::from(pixel[2]);
            assert_eq!(argb as i32, expected, "palette sample {index}");
        }
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn armor_models_use_trim_palettes_and_per_item_dye() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        let plain = loader
            .load_visual(&ModelKey::plain("minecraft:iron_helmet"))
            .unwrap();
        assert_eq!(plain.sprite_layers.len(), 1);
        let mut trimmed = ModelKey::plain("minecraft:iron_helmet");
        trimmed.trim_material = Some("minecraft:quartz".into());
        let trimmed = loader.load_visual(&trimmed).unwrap();
        assert_eq!(trimmed.sprite_layers.len(), 2);
        assert!(
            trimmed.sprite_layers[1]
                .texture
                .pixels()
                .any(|pixel| pixel[3] > 0)
        );
        let temp = tempfile::tempdir().unwrap();
        let palette_path = "assets/minecraft/textures/palettes/trim/quartz.png";
        let mut replacement = decode_png(
            loader.stack.read_asset(palette_path).unwrap().unwrap(),
            4096,
        )
        .unwrap();
        for pixel in replacement.pixels_mut() {
            if pixel[3] != 0 {
                pixel[0] = 240;
                pixel[1] = 5;
                pixel[2] = 200;
            }
        }
        let destination = temp.path().join(palette_path);
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        replacement.save(destination).unwrap();
        let mut packed = open_loader(&game, &[temp.path().to_path_buf()]);
        let mut key = ModelKey::plain("minecraft:iron_helmet");
        key.trim_material = Some("minecraft:quartz".into());
        let overridden = packed.load_visual(&key).unwrap();
        assert_ne!(
            trimmed.sprite_layers[1].texture.as_raw(),
            overridden.sprite_layers[1].texture.as_raw()
        );
        let leather = loader
            .load_visual(&ModelKey::plain("minecraft:leather_helmet"))
            .unwrap();
        assert_eq!(leather.sprite_layers.len(), 2);
        let mut dyed = ModelKey::plain("minecraft:leather_helmet");
        dyed.dye = Some(0x123456);
        let dyed = loader.load_visual(&dyed).unwrap();
        assert_ne!(dyed.sprite_layers[0].tint, leather.sprite_layers[0].tint);
        assert_eq!(
            dyed.sprite_layers[0].tint,
            [18.0 / 255.0, 52.0 / 255.0, 86.0 / 255.0]
        );
        assert_eq!(dyed.sprite_layers[1].tint, [1.0; 3]);
    }

    fn open_loader(game: &std::path::Path, packs: &[PathBuf]) -> Loader {
        let mut stack = ResourceStack::open(game).unwrap();
        for path in packs {
            stack.push_pack(path).unwrap();
        }
        Loader::from_stack(stack)
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn shields_render_plain_and_patterns_with_resource_pack_overrides() {
        use native_persistence::nbt::TagType;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let item = |components| {
            ItemStack::new("minecraft:shield".into(), 1, 1, Tag::Compound(components)).unwrap()
        };
        let plain = item(vec![]);
        let colored = item(vec![(
            "minecraft:base_color".into(),
            Tag::String("blue".into()),
        )]);
        let patterned = item(vec![
            ("minecraft:base_color".into(), Tag::String("blue".into())),
            (
                "minecraft:banner_patterns".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![Tag::Compound(vec![
                        ("pattern".into(), Tag::String("minecraft:cross".into())),
                        ("color".into(), Tag::String("red".into())),
                    ])],
                },
            ),
        ]);
        let enchanted = item(vec![(
            "minecraft:enchantment_glint_override".into(),
            Tag::Byte(1),
        )]);
        let mut loader = open_loader(&game, &[]);
        let plain_model = loader.load_visual(&ModelKey::from_item(&plain)).unwrap();
        let colored_model = loader.load_visual(&ModelKey::from_item(&colored)).unwrap();
        let patterned_key = ModelKey::from_item(&patterned);
        let patterned_model = loader.load_visual(&patterned_key).unwrap();
        for model in [&plain_model, &colored_model, &patterned_model] {
            assert_eq!(model.quads.len(), 12);
            assert!(
                crate::item_gui::render(model)
                    .unwrap()
                    .pixels()
                    .any(|p| p[3] != 0)
            );
        }
        assert_ne!(
            plain_model.quads[0].texture.as_raw(),
            colored_model.quads[0].texture.as_raw()
        );
        assert_ne!(
            colored_model.quads[0].texture.as_raw(),
            patterned_model.quads[0].texture.as_raw()
        );
        assert_ne!(
            crate::item_gui::render(&plain_model).unwrap().as_raw(),
            crate::item_gui::render(&patterned_model).unwrap().as_raw()
        );
        let enchanted_model = loader
            .load_visual(&ModelKey::from_item(&enchanted))
            .unwrap();
        assert!(enchanted_model.glint && enchanted_model.glint_materials.len() == 1);
        let mut blocking_key = ModelKey::from_item(&plain);
        blocking_key.using_item = true;
        let blocking = loader.load_visual(&blocking_key).unwrap();
        assert_ne!(
            plain_model.first_right.rotation,
            blocking.first_right.rotation
        );

        let dir = tempfile::tempdir().unwrap();
        let texture = dir
            .path()
            .join("assets/minecraft/textures/entity/shield/cross.png");
        std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
        RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]))
            .save(&texture)
            .unwrap();
        let overridden = open_loader(&game, &[dir.path().to_path_buf()])
            .load_visual(&patterned_key)
            .unwrap();
        assert_ne!(
            overridden.quads[0].texture.as_raw(),
            patterned_model.quads[0].texture.as_raw()
        );

        let worker = Arc::new(Mutex::new(Loader::from_stack(
            ResourceStack::open(&game).unwrap(),
        )));
        let mut cache = ItemModelCache::new(Arc::clone(&worker));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (normal, decorated) = loop {
            cache.poll();
            let models = (cache.get_item(&plain), cache.get_item(&patterned));
            if let (Some(normal), Some(decorated)) = models {
                break (normal, decorated);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "shield model worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let guard = worker.lock().unwrap();
        let fallback = cache.get_item_in_use(&plain, true).unwrap();
        assert!(Arc::ptr_eq(&normal, &fallback));
        drop(guard);
        let active = loop {
            cache.poll();
            if let Some(active) = cache.get_item_in_use(&plain, true)
                && !Arc::ptr_eq(&normal, &active)
            {
                break active;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "shield model worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_ne!(
            normal.gui_icon.as_ref().unwrap().as_raw(),
            decorated.gui_icon.as_ref().unwrap().as_raw()
        );
        assert_ne!(normal.first_right.rotation, active.first_right.rotation);
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn shield_geometry_and_gui_transform_match_java() {
        use std::process::Command;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for lib in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let source = temp.path().join("ShieldGeometryOracle.java");
        let output = temp.path().join("shield.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/ShieldGeometryOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&cp)
                .arg("ShieldGeometryOracle")
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let expected: Value = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        let model = open_loader(&game, &[])
            .load_visual(&ModelKey::plain("minecraft:shield"))
            .unwrap();
        for mode in ["local", "gui"] {
            let vertices = expected[mode].as_array().unwrap();
            assert_eq!(vertices.len(), model.quads.len() * 4);
            for (quad, expected) in model.quads.iter().zip(vertices.chunks_exact(4)) {
                for (vertex, want) in quad.vertices.iter().zip(expected) {
                    let local = Vec3::from_array(vertex.position);
                    let actual = if mode == "gui" {
                        model.gui.translation
                            + model.gui.rotation(false)
                                * (model.gui.scale * (local - Vec3::splat(0.5)))
                    } else {
                        local
                    };
                    for (actual, want) in actual
                        .to_array()
                        .iter()
                        .zip(want["position"].as_array().unwrap())
                    {
                        assert!(
                            (f64::from(*actual) - want.as_f64().unwrap()).abs() < 0.000002,
                            "{mode} {want}"
                        );
                    }
                    for (actual, want) in vertex.uv.iter().zip(want["uv"].as_array().unwrap()) {
                        assert!(
                            (f64::from(*actual) - want.as_f64().unwrap()).abs() < 0.000002,
                            "{mode} {want}"
                        );
                    }
                    let normal = Vec3::from_array(quad.normal);
                    let actual = if mode == "gui" {
                        model.gui.rotation(false) * normal
                    } else {
                        normal
                    };
                    for (actual, want) in actual
                        .to_array()
                        .iter()
                        .zip(want["normal"].as_array().unwrap())
                    {
                        assert!(
                            (f64::from(*actual) - want.as_f64().unwrap()).abs() < 0.000002,
                            "{mode} {want}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn supported_potion_models_use_their_distinct_contents_colors() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        for (potion, expected) in [
            ("night_vision", [194.0 / 255.0, 1.0, 102.0 / 255.0]),
            (
                "water_breathing",
                [152.0 / 255.0, 218.0 / 255.0, 192.0 / 255.0],
            ),
            ("poison", [135.0 / 255.0, 163.0 / 255.0, 99.0 / 255.0]),
            ("slowness", [139.0 / 255.0, 175.0 / 255.0, 224.0 / 255.0]),
            ("swiftness", [51.0 / 255.0, 235.0 / 255.0, 1.0]),
            ("regeneration", [205.0 / 255.0, 92.0 / 255.0, 171.0 / 255.0]),
            ("leaping", [253.0 / 255.0, 1.0, 132.0 / 255.0]),
            (
                "slow_falling",
                [243.0 / 255.0, 207.0 / 255.0, 185.0 / 255.0],
            ),
            ("strength", [1.0, 199.0 / 255.0, 0.0]),
        ] {
            let components = Tag::Compound(vec![(
                "minecraft:potion_contents".into(),
                Tag::Compound(vec![(
                    "potion".into(),
                    Tag::String(format!("minecraft:{potion}").as_str().into()),
                )]),
            )]);
            for (id, max) in [("minecraft:potion", 1), ("minecraft:tipped_arrow", 64)] {
                let item = ItemStack::new(id.into(), 1, max, components.clone()).unwrap();
                let model = loader.load_visual(&ModelKey::from_item(&item)).unwrap();
                assert_eq!(model.sprite_layers.len(), 2);
                assert_eq!(model.sprite_layers[0].tint, expected, "{id} {potion}");
                assert_eq!(model.sprite_layers[1].tint, [1.0; 3]);
            }
        }
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn banner_special_models_load_patterns_and_resource_pack_overrides() {
        use native_persistence::nbt::TagType;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        let plain = ItemStack::new(
            "minecraft:white_banner".into(),
            1,
            16,
            Tag::Compound(vec![]),
        )
        .unwrap();
        let patterned = ItemStack::new(
            "minecraft:white_banner".into(),
            1,
            16,
            Tag::Compound(vec![(
                "minecraft:banner_patterns".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: vec![Tag::Compound(vec![
                        ("pattern".into(), Tag::String("minecraft:cross".into())),
                        ("color".into(), Tag::String("red".into())),
                    ])],
                },
            )]),
        )
        .unwrap();
        let plain_key = ModelKey::from_item(&plain);
        let patterned_key = ModelKey::from_item(&patterned);
        assert_ne!(plain_key, patterned_key);
        let plain_model = loader.load_visual(&plain_key).unwrap();
        let patterned_model = loader.load_visual(&patterned_key).unwrap();
        assert_eq!(plain_model.quads.len(), 18);
        assert_eq!(patterned_model.quads.len(), 18);
        assert_eq!(
            plain_model.quads[0].texture.as_raw(),
            patterned_model.quads[0].texture.as_raw()
        );
        assert_ne!(
            plain_model.quads[12].texture.as_raw(),
            patterned_model.quads[12].texture.as_raw()
        );
        let icon = crate::item_gui::render(&plain_model).unwrap();
        let patterned_icon = crate::item_gui::render(&patterned_model).unwrap();
        assert!(icon.pixels().any(|p| p[3] != 0));
        assert_ne!(icon.as_raw(), patterned_icon.as_raw());
        let worker = Arc::new(Mutex::new(Loader::from_stack(
            ResourceStack::open(&game).unwrap(),
        )));
        let mut cache = ItemModelCache::new(worker);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (cached_plain, cached_patterned) = loop {
            cache.poll();
            let first = cache.get_item(&plain);
            let second = cache.get_item(&patterned);
            if let (Some(first), Some(second)) = (first, second) {
                break (first, second);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "banner model worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_ne!(
            cached_plain.gui_icon.as_ref().unwrap().as_raw(),
            cached_patterned.gui_icon.as_ref().unwrap().as_raw()
        );
        for color in [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "light_gray",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
        ] {
            let model = loader
                .load_visual(&ModelKey::plain(&format!("minecraft:{color}_banner")))
                .unwrap();
            assert_eq!(model.quads.len(), 18);
            assert!(
                crate::item_gui::render(&model)
                    .unwrap()
                    .pixels()
                    .any(|p| p[3] != 0),
                "{color}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let texture = dir
            .path()
            .join("assets/minecraft/textures/entity/banner/cross.png");
        std::fs::create_dir_all(texture.parent().unwrap()).unwrap();
        RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]))
            .save(&texture)
            .unwrap();
        let mut packed = open_loader(&game, &[dir.path().to_path_buf()]);
        let overridden = packed.load_visual(&patterned_key).unwrap();
        assert_ne!(
            overridden.quads[12].texture.as_raw(),
            patterned_model.quads[12].texture.as_raw()
        );

        let world = tempfile::tempdir().unwrap();
        let data = world
            .path()
            .join("datapacks/custom/data/example/banner_pattern");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            world.path().join("datapacks/custom/pack.mcmeta"),
            br#"{"pack":{"description":"custom","min_format":121,"max_format":121}}"#,
        )
        .unwrap();
        std::fs::write(
            data.join("motif.json"),
            br#"{"asset_id":"example:pattern","translation_key":"example.banner"}"#,
        )
        .unwrap();
        let asset = dir
            .path()
            .join("assets/example/textures/entity/banner/pattern.png");
        std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
        RgbaImage::from_pixel(64, 64, image::Rgba([180, 220, 255, 128]))
            .save(&asset)
            .unwrap();
        let mut stack = ResourceStack::open(&game).unwrap();
        stack.push_pack(dir.path()).unwrap();
        let warnings = stack
            .configure_world_data(
                world.path(),
                &native_resources::datapacks::DataPackSettings {
                    enabled: vec!["vanilla".into(), "file/custom".into()],
                    disabled: vec![],
                    enabled_features: vec!["minecraft:vanilla".into()],
                },
            )
            .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let item = |pattern: Tag| {
            ItemStack::new(
                "minecraft:white_banner".into(),
                1,
                16,
                Tag::Compound(vec![(
                    "minecraft:banner_patterns".into(),
                    Tag::List {
                        element_type: TagType::Compound,
                        values: vec![Tag::Compound(vec![
                            ("pattern".into(), pattern),
                            ("color".into(), Tag::String("blue".into())),
                        ])],
                    },
                )]),
            )
            .unwrap()
        };
        let named = item(Tag::String("example:motif".into()));
        let direct = item(Tag::Compound(vec![
            ("asset_id".into(), Tag::String("example:pattern".into())),
            (
                "translation_key".into(),
                Tag::String("example.banner".into()),
            ),
        ]));
        let mut loader = Loader::from_stack(stack);
        let named = loader.load_visual(&ModelKey::from_item(&named)).unwrap();
        let direct = loader.load_visual(&ModelKey::from_item(&direct)).unwrap();
        assert_eq!(
            named.quads[12].texture.as_raw(),
            direct.quads[12].texture.as_raw()
        );
        let enchanted = ItemStack::new(
            patterned.id().into(),
            1,
            16,
            Tag::Compound(vec![(
                "minecraft:enchantment_glint_override".into(),
                Tag::Byte(1),
            )]),
        )
        .unwrap();
        assert!(enchanted.has_glint());
        assert!(
            !loader
                .load_visual(&ModelKey::from_item(&enchanted))
                .unwrap()
                .glint
        );
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn glint_models_use_the_correct_atlases_without_loading_them_for_plain_items() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        loader
            .load_visual(&ModelKey::plain("minecraft:diamond_sword"))
            .unwrap();
        assert!(loader.item_atlas.is_none() && loader.block_atlas.is_none());

        let mut sword = ModelKey::plain("minecraft:diamond_sword");
        sword.glint = true;
        let sword = loader.load_visual(&sword).unwrap();
        assert_eq!(
            sword.numeric_item_id,
            loader
                .item_registry
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .id("minecraft:diamond_sword")
        );
        assert!(sword.numeric_item_id.is_some());
        assert_eq!(sword.ground.translation, Vec3::new(0.0, 0.125, 0.0));
        assert_eq!(sword.ground.scale, Vec3::splat(0.5));
        assert!(sword.gui_glint_uv.is_some());
        assert!(sword.glint && sword.glint_materials.len() == 1);
        assert_eq!(sword.glint_materials[0].1, sword.gui_glint_uv);
        assert!(loader.item_atlas.as_ref().is_some_and(Option::is_some));
        assert!(loader.block_atlas.is_none());

        let mut stone = ModelKey::plain("minecraft:stone");
        stone.glint = true;
        let stone = loader.load_visual(&stone).unwrap();
        assert!(stone.numeric_item_id.is_some());
        assert_eq!(stone.ground.translation, Vec3::new(0.0, 3.0 / 16.0, 0.0));
        assert_eq!(stone.ground.scale, Vec3::splat(0.25));
        assert!(stone.glint_materials.iter().all(|(_, uv)| uv.is_some()));
        assert!(
            stone
                .gui_glint_quads
                .as_ref()
                .unwrap()
                .iter()
                .any(Option::is_some)
        );
        assert!(loader.block_atlas.as_ref().is_some_and(Option::is_some));
        let (_, pixels) = crate::item_gui::render_with_glint(&stone).unwrap();
        assert!(pixels.unwrap().iter().any(|pixel| pixel[2] == 1));

        let mut helmet = ModelKey::plain("minecraft:iron_helmet");
        helmet.glint = true;
        helmet.trim_material = Some("minecraft:quartz".into());
        let helmet = loader.load_visual(&helmet).unwrap();
        assert_eq!(helmet.sprite_layers.len(), 2);
        assert_eq!(helmet.glint_materials.len(), 2);
        assert!(
            helmet
                .sprite_layers
                .iter()
                .all(|layer| layer.glint_uv.is_some())
        );
        for layer in &helmet.sprite_layers {
            assert!(
                helmet
                    .glint_materials
                    .iter()
                    .any(|(texture, bounds)| Arc::ptr_eq(texture, &layer.texture)
                        && *bounds == layer.glint_uv)
            );
        }
        let (_, pixels) = crate::item_gui::render_with_glint(&helmet).unwrap();
        let pixels = pixels.unwrap();
        for layer in &helmet.sprite_layers {
            let [u0, v0, u1, v1] = layer.glint_uv.unwrap();
            assert!(
                pixels.iter().any(|pixel| {
                    let u = f32::from(pixel[0]) / 65535.0;
                    let v = f32::from(pixel[1]) / 65535.0;
                    pixel[2] == 1 && (u0..=u1).contains(&u) && (v0..=v1).contains(&v)
                }),
                "a visible pixel should use each layer's atlas coordinates"
            );
        }

        let pack = tempfile::tempdir().unwrap();
        let definition = pack.path().join("assets/minecraft/atlases/items.json");
        std::fs::create_dir_all(definition.parent().unwrap()).unwrap();
        std::fs::write(
            &definition,
            br#"{"sources":[{"type":"minecraft:single","resource":"minecraft:block/stone"}]}"#,
        )
        .unwrap();
        let custom_model = pack
            .path()
            .join("assets/minecraft/models/item/diamond_sword.json");
        std::fs::create_dir_all(custom_model.parent().unwrap()).unwrap();
        std::fs::write(&custom_model, br#"{"parent":"minecraft:item/handheld","textures":{"layer0":"minecraft:item/diamond_sword"},"display":{"ground":{"rotation":[15,30,0],"translation":[4,8,-2],"scale":[0.3,0.4,0.5]}}}"#).unwrap();
        let mut packed = open_loader(&game, &[pack.path().to_path_buf()]);
        let custom = packed
            .load_visual(&ModelKey::plain("minecraft:diamond_sword"))
            .unwrap();
        assert_eq!(custom.ground.translation, Vec3::new(0.25, 0.5, -0.125));
        assert_eq!(custom.ground.rotation, Vec3::new(15.0, 30.0, 0.0));
        assert_eq!(custom.ground.scale, Vec3::new(0.3, 0.4, 0.5));
        let sprite = ResourceId::parse("minecraft:block/stone").unwrap();
        let uv = packed.glint_uv(&sprite).unwrap();
        let atlas = packed.item_atlas.as_ref().unwrap().as_ref().unwrap();
        let position = &atlas.placements[&sprite];
        assert_eq!(
            uv[0],
            (position.x + position.padding) as f32 / atlas.width as f32
        );
        assert!(packed.block_atlas.is_none(), "item atlas takes precedence");
    }

    #[test]
    fn display_transform_uses_vanilla_defaults_and_limits() {
        let value =
            serde_json::json!({"rotation":[75,45,10],"translation":[96,-96,8],"scale":[5,-5,0.5]});
        let transform = DisplayTransform::parse(Some(&value)).unwrap();
        assert_eq!(transform.translation, Vec3::new(5.0, -5.0, 0.5));
        assert_eq!(transform.scale, Vec3::new(4.0, -4.0, 0.5));
        assert_eq!(transform.rotation, Vec3::new(75.0, 45.0, 10.0));
        assert!(DisplayTransform::parse(Some(&serde_json::json!({"scale":[1,2]}))).is_err());
        assert_eq!(DisplayTransform::parse(None).unwrap().scale, Vec3::ONE);
    }

    fn test_model() -> Arc<HeldModel> {
        let display = DisplayTransform::parse(None).unwrap();
        let image = Arc::new(RgbaImage::new(1, 1));
        Arc::new(HeldModel {
            particle_texture: None,
            numeric_item_id: None,
            quads: crate::generated_item::bake(Arc::clone(&image), [1.0; 3], 0).unwrap(),
            glint: false,
            glint_materials: Vec::new(),
            right: display,
            left: display,
            first_right: display,
            first_left: display,
            ground: display,
            gui: display,
            gui_side_light: false,
            gui_icon: None,
            gui_glint_uv: None,
            gui_glint_pixels: None,
            gui_glint_quads: None,
            sprite_layers: vec![SpriteLayer {
                texture: image,
                tint: [1.0; 3],
                glint_uv: None,
            }],
        })
    }

    #[test]
    fn moving_block_cache_shares_weighted_models_across_positions() {
        use native_resources::blockstates::{BlockstateDefinition, ModelChoice};
        let choice = |name: &str, weight| ModelChoice {
            model: ResourceId::parse(name).unwrap(),
            x_rotation: 0,
            y_rotation: 0,
            uv_lock: false,
            weight,
        };
        let first = test_model();
        let second = test_model();
        let overlay = test_model();
        let definition = BlockstateDefinition {
            multipart: true,
            groups: vec![
                vec![
                    choice("minecraft:block/first", 1),
                    choice("minecraft:block/second", 3),
                ],
                vec![choice("minecraft:block/overlay", 1)],
            ],
        };
        let models = MovingBlockModels {
            definition: definition.clone(),
            groups: vec![
                vec![Arc::clone(&first), Arc::clone(&second)],
                vec![Arc::clone(&overlay)],
            ],
        };
        let (request, requests) = mpsc::sync_channel(8);
        let (results, response) = mpsc::channel();
        let mut cache = MovingBlockCache {
            request,
            response,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            active: BTreeSet::new(),
            previous_active: BTreeSet::new(),
            bytes: 0,
        };
        let state = native_world::loaded::BlockState {
            name: "minecraft:pointed_dripstone".into(),
            properties: BTreeMap::from([("thickness".into(), "tip".into())]),
        };
        cache.begin_frame();
        for x in 0..40 {
            assert!(cache.get(&state, glam::IVec3::new(x, 14, 8)).is_none());
        }
        assert_eq!(requests.try_iter().count(), 1);
        results.send((state.clone(), Some(models))).unwrap();
        cache.begin_frame();
        let mut seen = BTreeSet::new();
        for x in 0..40 {
            let pos = glam::IVec3::new(x, 14, 8);
            let expected = definition
                .select_indices(native_resources::blockstates::positional_seed(
                    pos.x, pos.y, pos.z,
                ))
                .unwrap();
            let selected = cache.get(&state, pos).unwrap();
            assert_eq!(selected.len(), 2);
            assert!(Arc::ptr_eq(
                &selected[0],
                if expected[0] == 0 { &first } else { &second }
            ));
            assert!(Arc::ptr_eq(&selected[1], &overlay));
            seen.insert(expected[0]);
        }
        assert_eq!(seen, BTreeSet::from([0, 1]));
        assert_eq!(cache.entries.len(), 1);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn moving_block_models_follow_resource_pack_variants() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut vanilla = open_loader(&game, &[]);
        for name in ["minecraft:pointed_dripstone", "minecraft:sulfur_spike"] {
            for direction in ["up", "down"] {
                for thickness in ["tip", "tip_merge", "frustum", "middle", "base"] {
                    let state = native_world::loaded::BlockState {
                        name: name.into(),
                        properties: BTreeMap::from([
                            ("vertical_direction".into(), direction.into()),
                            ("thickness".into(), thickness.into()),
                            ("waterlogged".into(), "false".into()),
                        ]),
                    };
                    let models = vanilla.load_moving_block_models(&state).unwrap();
                    let expected = geometry::bake_blockstate(
                        &mut vanilla.stack,
                        &state.name,
                        &state.properties,
                    )
                    .unwrap();
                    let indices = expected
                        .definition
                        .select_indices(native_resources::blockstates::positional_seed(8, 14, 8))
                        .unwrap();
                    let selected = models.select(glam::IVec3::new(8, 14, 8)).unwrap();
                    assert_eq!(
                        selected.len(),
                        expected.groups.len(),
                        "{name} {direction} {thickness}"
                    );
                    for ((actual, group), index) in
                        selected.iter().zip(&expected.groups).zip(indices)
                    {
                        let quads = &group[index].model.quads;
                        assert_eq!(
                            actual.quads.len(),
                            quads.len(),
                            "{name} {direction} {thickness}"
                        );
                        for (actual, expected) in actual.quads.iter().zip(quads) {
                            assert_eq!(
                                actual.vertices, expected.vertices,
                                "{name} {direction} {thickness}"
                            );
                        }
                    }
                }
            }
        }
        let pack = tempfile::tempdir().unwrap();
        let base = pack.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("blockstates")).unwrap();
        std::fs::create_dir_all(base.join("models/block")).unwrap();
        std::fs::create_dir_all(base.join("textures/block")).unwrap();
        std::fs::write(
            base.join("blockstates/pointed_dripstone.json"),
            br#"{
          "variants": {
            "thickness=tip,vertical_direction=down": [
              {"model":"minecraft:block/test_red","weight":1},
              {"model":"minecraft:block/test_blue","weight":3}
            ],
            "thickness=base,vertical_direction=down": {"model":"minecraft:block/test_green","x":180}
          }
        }"#,
        )
        .unwrap();
        for (name, color) in [
            ("red", [255, 0, 0, 255]),
            ("blue", [0, 0, 255, 255]),
            ("green", [0, 255, 0, 255]),
        ] {
            std::fs::write(base.join(format!("models/block/test_{name}.json")),
                format!(r#"{{"parent":"minecraft:block/cube_all","textures":{{"all":"minecraft:block/test_{name}"}}}}"#)).unwrap();
            RgbaImage::from_pixel(16, 16, image::Rgba(color))
                .save(base.join(format!("textures/block/test_{name}.png")))
                .unwrap();
        }
        let mut loader = open_loader(&game, &[pack.path().to_path_buf()]);
        let mut state = native_world::loaded::BlockState {
            name: "minecraft:pointed_dripstone".into(),
            properties: BTreeMap::from([
                ("vertical_direction".into(), "down".into()),
                ("thickness".into(), "tip".into()),
                ("waterlogged".into(), "false".into()),
            ]),
        };
        let models = loader.load_moving_block_models(&state).unwrap();
        let mut colors = BTreeSet::new();
        for x in 0..40 {
            let selected = models.select(glam::IVec3::new(x, 14, 8)).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].quads.len(), 6);
            colors.insert(selected[0].quads[0].texture.get_pixel(0, 0).0);
        }
        assert_eq!(colors, BTreeSet::from([[255, 0, 0, 255], [0, 0, 255, 255]]));
        state.properties.insert("thickness".into(), "base".into());
        let base_model = loader.load_moving_block_models(&state).unwrap();
        let chosen = base_model.select(glam::IVec3::ZERO).unwrap();
        assert_eq!(
            chosen[0].quads[0].texture.get_pixel(0, 0).0,
            [0, 255, 0, 255]
        );
        let expected =
            geometry::bake_blockstate(&mut loader.stack, &state.name, &state.properties).unwrap();
        assert_eq!(
            chosen[0].quads[0].vertices,
            expected.groups[0][0].model.quads[0].vertices
        );
        let mut cache = MovingBlockCache::new(Arc::new(Mutex::new(open_loader(
            &game,
            &[pack.path().to_path_buf()],
        ))));
        let start = glam::IVec3::new(16, 14, -5);
        cache.begin_frame();
        assert!(cache.get(&state, start).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let selected = loop {
            cache.begin_frame();
            if let Some(models) = cache.get(&state, start) {
                break models;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "moving block worker did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert_eq!(
            selected[0].quads[0].texture.get_pixel(0, 0).0,
            [0, 255, 0, 255]
        );
        let reused = cache.get(&state, start).unwrap();
        assert!(Arc::ptr_eq(&selected[0], &reused[0]));
    }

    #[test]
    fn cache_retains_a_full_inventory_and_evicts_when_memory_is_full() {
        let (request, requests) = mpsc::sync_channel(64);
        let (results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        let model = test_model();
        let size = estimated_bytes(&model);
        for index in 0..45 {
            let id = format!("minecraft:item_{index}");
            assert!(cache.get(&id).is_none());
            let key = ModelKey::plain(&id);
            assert_eq!(requests.try_recv().unwrap(), key);
            results
                .send((key, Some((Arc::clone(&model), size))))
                .unwrap();
        }
        assert!(cache.poll());
        for index in 0..45 {
            assert!(cache.get(&format!("minecraft:item_{index}")).is_some());
        }

        // Model sizes come from the worker. Simulate large textures without
        // allocating hundreds of MiB, then check old models are evicted.
        let large_size = MAX_CACHED_BYTES / 32;
        for index in 0..45 {
            results
                .send((
                    ModelKey::plain(&format!("minecraft:item_{index}")),
                    Some((Arc::clone(&model), large_size)),
                ))
                .unwrap();
        }
        assert!(cache.poll());
        assert!(cache.bytes <= MAX_CACHED_BYTES);
        assert!(
            !cache
                .entries
                .contains_key(&ModelKey::plain("minecraft:item_0"))
        );
        assert!(cache.get("minecraft:item_44").is_some());
    }

    #[test]
    fn cache_keeps_large_visible_set_and_reclaims_it_after_use() {
        let (baseline_request, baseline_requests) = mpsc::sync_channel(128);
        let (baseline_results, baseline_response) = mpsc::channel();
        let mut baseline = ItemModelCache {
            request: baseline_request,
            response: baseline_response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        let model = test_model();
        let size = estimated_bytes(&model);
        for index in 0..80 {
            baseline.get(&format!("minecraft:item_{index}"));
        }
        for _ in 0..80 {
            baseline_results
                .send((
                    baseline_requests.try_recv().unwrap(),
                    Some((Arc::clone(&model), size)),
                ))
                .unwrap();
        }
        baseline.poll();
        let baseline_hits = (0..80)
            .filter(|index| baseline.get(&format!("minecraft:item_{index}")).is_some())
            .count();
        assert_eq!(
            baseline_hits, 0,
            "FIFO eviction reproduces the visible-set churn"
        );

        let (request, requests) = mpsc::sync_channel(128);
        let (results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.begin_frame();
        for index in 0..80 {
            assert!(cache.get(&format!("minecraft:item_{index}")).is_none());
        }
        for _ in 0..80 {
            results
                .send((
                    requests.try_recv().unwrap(),
                    Some((Arc::clone(&model), size)),
                ))
                .unwrap();
        }
        assert!(cache.poll());
        cache.begin_frame();
        for index in 0..80 {
            assert!(
                cache.get(&format!("minecraft:item_{index}")).is_some(),
                "visible item {index} was evicted"
            );
        }
        eprintln!(
            "80 visible models: {baseline_hits} cache hits with FIFO, 80 with frame protection"
        );
        assert!(
            requests.try_recv().is_err(),
            "visible items must not reload every frame"
        );
        cache.begin_frame();
        cache.begin_frame();
        cache.poll();
        assert!(cache.entries.len() <= MAX_CACHED_MODELS);
    }

    #[test]
    fn visible_models_still_obey_hard_cache_limits() {
        let (request, _requests) = mpsc::sync_channel(512);
        let (results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        cache.begin_frame();
        for index in 0..(MAX_ACTIVE_MODELS + 40) {
            cache.get(&format!("minecraft:item_{index}"));
        }
        assert_eq!(cache.entries.len(), MAX_ACTIVE_MODELS);
        let model = test_model();
        for index in 40..43 {
            results
                .send((
                    ModelKey::plain(&format!("minecraft:item_{index}")),
                    Some((Arc::clone(&model), MAX_ACTIVE_BYTES / 2)),
                ))
                .unwrap();
        }
        cache.poll();
        assert!(cache.bytes <= MAX_ACTIVE_BYTES);
        assert!(cache.entries.len() <= MAX_ACTIVE_MODELS);
    }

    #[test]
    fn visible_models_finish_loading_through_bounded_worker_queue() {
        let (request, requests) = mpsc::sync_channel(32);
        let (results, response) = mpsc::channel();
        let mut cache = ItemModelCache {
            request,
            response,
            entries: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            frame_started: false,
            active: HashSet::new(),
            previous_active: HashSet::new(),
            compass: CompassCache::default(),
        };
        let model = test_model();
        let size = estimated_bytes(&model);
        let mut hits = 0;
        for _ in 0..8 {
            cache.begin_frame();
            cache.poll();
            hits = (0..80)
                .filter(|index| cache.get(&format!("minecraft:item_{index}")).is_some())
                .count();
            while let Ok(key) = requests.try_recv() {
                results
                    .send((key, Some((Arc::clone(&model), size))))
                    .unwrap();
            }
        }
        assert_eq!(hits, 80);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn local_models_and_pack_override_load_without_blocking_rendering() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        for id in [
            "minecraft:stone",
            "minecraft:dirt",
            "minecraft:grass_block",
            "minecraft:stone_bricks",
            "minecraft:stone_button",
        ] {
            let model = loader
                .load(id)
                .unwrap_or_else(|error| panic!("{id}: {error:#}"));
            assert!(!model.quads.is_empty());
            assert_eq!(model.right.rotation, Vec3::new(75.0, 45.0, 0.0));
            assert_eq!(model.left.rotation, model.right.rotation);
            assert_eq!(model.first_right.scale, Vec3::splat(0.4));
            assert_eq!(model.first_right.rotation, Vec3::new(0.0, 45.0, 0.0));
            assert_eq!(model.first_left.rotation, Vec3::new(0.0, 225.0, 0.0));
        }
        let grass = loader.load("minecraft:grass_block").unwrap();
        assert!(grass.quads.iter().any(|quad| quad.tint != [1.0; 3]));
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("items")).unwrap();
        std::fs::create_dir_all(base.join("models/block")).unwrap();
        std::fs::create_dir_all(base.join("textures/block")).unwrap();
        std::fs::write(
            base.join("items/stone.json"),
            r#"{"model":{"type":"minecraft:model","model":"minecraft:block/test_hand"}}"#,
        )
        .unwrap();
        std::fs::write(base.join("models/block/test_hand.json"), r#"{"parent":"minecraft:block/button_inventory","textures":{"texture":"minecraft:block/test_hand"},"display":{"thirdperson_righthand":{"rotation":[7,13,19]},"firstperson_righthand":{"rotation":[3,7,11]}}}"#).unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([9, 63, 127, 255]))
            .save(base.join("textures/block/test_hand.png"))
            .unwrap();
        let mut loader = open_loader(&game, &[temp.path().to_path_buf()]);
        let model = loader.load("minecraft:stone").unwrap();
        assert_eq!(model.right.rotation, Vec3::new(7.0, 13.0, 19.0));
        assert_eq!(model.left.rotation, model.right.rotation);
        assert_eq!(model.first_right.rotation, Vec3::new(3.0, 7.0, 11.0));
        assert_eq!(model.first_left.rotation, model.first_right.rotation);
        assert_eq!(model.quads[0].texture.get_pixel(0, 0).0, [9, 63, 127, 255]);

        let mut cache = ItemModelCache::new(Arc::new(Mutex::new(loader)));
        assert!(cache.get("minecraft:stone").is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let model = loop {
            cache.poll();
            if let Some(model) = cache.get("minecraft:stone") {
                break model;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background item load did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(model.right.rotation, Vec3::new(7.0, 13.0, 19.0));
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn all_button_item_models_load_from_installed_resources() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        for button in native_core::button::Button::ALL {
            let model = loader
                .load(button.id())
                .unwrap_or_else(|error| panic!("{}: {error:#}", button.id()));
            assert!(!model.quads.is_empty(), "{}", button.id());
            assert!(crate::item_gui::render(&model).is_some(), "{}", button.id());
        }
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn generated_items_and_layered_pack_overrides_load() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut loader = open_loader(&game, &[]);
        for id in [
            "minecraft:diamond_sword",
            "minecraft:iron_pickaxe",
            "minecraft:apple",
        ] {
            let model = loader
                .load(id)
                .unwrap_or_else(|error| panic!("{id}: {error:#}"));
            assert_eq!(model.sprite_layers.len(), 1);
            assert!(model.quads.len() > 2);
            assert_eq!(model.gui.rotation, Vec3::ZERO);
            assert_eq!(model.first_right.rotation, Vec3::new(0.0, -90.0, 25.0));
        }
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("assets/minecraft");
        std::fs::create_dir_all(base.join("items")).unwrap();
        std::fs::create_dir_all(base.join("models/item")).unwrap();
        std::fs::create_dir_all(base.join("textures/item")).unwrap();
        std::fs::write(base.join("items/apple.json"),r#"{"model":{"type":"minecraft:model","model":"minecraft:item/test_layered","tints":[{"type":"minecraft:constant","value":16711680},{"type":"minecraft:constant","value":65280}]}}"#).unwrap();
        std::fs::write(base.join("models/item/test_layered.json"),r#"{"parent":"minecraft:item/generated","textures":{"layer0":"minecraft:item/test_a","layer1":"minecraft:item/test_b"}}"#).unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([255, 255, 255, 255]))
            .save(base.join("textures/item/test_a.png"))
            .unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([255, 255, 255, 128]))
            .save(base.join("textures/item/test_b.png"))
            .unwrap();
        let model = open_loader(&game, &[temp.path().to_path_buf()])
            .load("minecraft:apple")
            .unwrap();
        assert_eq!(model.sprite_layers.len(), 2);
        assert!(Arc::ptr_eq(
            model.particle_texture.as_ref().unwrap(),
            &model.sprite_layers[0].texture
        ));
        assert_eq!(model.sprite_layers[0].tint, [1.0, 0.0, 0.0]);
        assert_eq!(model.sprite_layers[1].tint, [0.0, 1.0, 0.0]);
        assert!(model.quads.iter().any(|quad| quad.layer == 0));
        assert!(model.quads.iter().any(|quad| quad.layer == 1));
        std::fs::write(base.join("models/item/test_layered.json"),r#"{"parent":"minecraft:item/generated","textures":{"layer0":"minecraft:item/test_a","particle":"minecraft:item/test_b"}}"#).unwrap();
        let model = open_loader(&game, &[temp.path().to_path_buf()])
            .load("minecraft:apple")
            .unwrap();
        assert_eq!(
            model.particle_texture.as_ref().unwrap().get_pixel(0, 0).0,
            [255, 255, 255, 128]
        );
    }
}
