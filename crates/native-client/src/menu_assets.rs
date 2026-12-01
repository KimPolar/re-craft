//! Vanilla menu textures are read from the user's verified installation at runtime.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use native_resources::{
    asset_index::AssetIndex,
    packs::{ResourceProvider, ResourceStack},
};
use serde_json::Value;

pub struct MenuAssets {
    pub minecraft_dir: std::path::PathBuf,
    pub resource_packs: Vec<std::path::PathBuf>,
    pub world_presets: Option<native_resources::world_presets::WorldPresets>,
    pub chat: crate::chat_hud::ChatSettings,
    pub item_models: Arc<Mutex<crate::held_items::Loader>>,
    pub item_registry: Option<Arc<native_resources::item_registry::ItemRegistry>>,
    pub enchantments: Arc<crate::enchantment_tooltip::Registry>,
    pub trim_registry: Arc<crate::equipment_visual::TrimRegistry>,
    pub main_hand_left: bool,
    pub font: RgbaImage,
    pub nonlatin_font: BitmapFont,
    pub logo: RgbaImage,
    pub edition: RgbaImage,
    pub button: RgbaImage,
    pub button_highlighted: RgbaImage,
    pub button_disabled: RgbaImage,
    pub slider: GuiSprite,
    pub slider_highlighted: GuiSprite,
    pub slider_handle: GuiSprite,
    pub slider_handle_highlighted: GuiSprite,
    pub scroller: GuiSprite,
    pub scroller_background: GuiSprite,
    pub background: RgbaImage,
    pub unknown_pack: RgbaImage,
    pub vanilla_pack: RgbaImage,
    pub select_pack: RgbaImage,
    pub select_pack_highlighted: RgbaImage,
    pub unselect_pack: RgbaImage,
    pub unselect_pack_highlighted: RgbaImage,
    pub move_pack_up: RgbaImage,
    pub move_pack_up_highlighted: RgbaImage,
    pub move_pack_down: RgbaImage,
    pub move_pack_down_highlighted: RgbaImage,
    pub hotbar: RgbaImage,
    pub hotbar_selection: RgbaImage,
    pub hotbar_offhand_left: RgbaImage,
    pub hotbar_offhand_right: RgbaImage,
    pub hud: HudSprites,
    pub tooltip_background: GuiSprite,
    pub tooltip_frame: GuiSprite,
    pub inventory: RgbaImage,
    pub crafting_table: RgbaImage,
    pub chest: RgbaImage,
    pub double_chest: RgbaImage,
    pub recipe_book_button: RgbaImage,
    pub recipe_book_button_highlighted: RgbaImage,
    pub recipe_book: RecipeBookAssets,
    pub player_skin: Arc<crate::player_skin::PlayerSkin>,
    pub grass_top: RgbaImage,
    pub grass_side: RgbaImage,
    pub dirt: RgbaImage,
    pub stone: RgbaImage,
    pub stone_bricks: RgbaImage,
    pub cobblestone: RgbaImage,
    pub experience_orb: RgbaImage,
    pub item_glint: RgbaImage,
    pub item_glint_blur: bool,
    pub item_glint_clamp: bool,
    pub wood_textures: Vec<RgbaImage>,
    pub soil_textures: Vec<RgbaImage>,
    pub destroy_stages: Vec<RgbaImage>,
    pub panorama: Vec<RgbaImage>,
    pub panorama_overlay: RgbaImage,
    pub unicode: HashMap<char, UnicodeGlyph>,
    pub font_options: FontOptions,
    pub language: HashMap<String, String>,
    pub languages: BTreeMap<String, LanguageInfo>,
    pub locale: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontOptions {
    pub uniform: bool,
    pub japanese: bool,
}

impl Default for FontOptions {
    fn default() -> Self {
        crate::menu_settings::VideoSettings::default().into()
    }
}

impl From<crate::menu_settings::VideoSettings> for FontOptions {
    fn from(settings: crate::menu_settings::VideoSettings) -> Self {
        Self {
            uniform: settings.force_unicode_font,
            japanese: settings.japanese_glyph_variants,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageInfo {
    pub name: String,
    pub region: String,
    pub bidirectional: bool,
}

pub struct HudSprites {
    pub crosshair_attack_full: GuiSprite,
    pub crosshair_attack_background: GuiSprite,
    pub crosshair_attack_progress: GuiSprite,
    pub hotbar_attack_background: GuiSprite,
    pub hotbar_attack_progress: GuiSprite,
    pub effect_background: GuiSprite,
    pub effect_background_ambient: GuiSprite,
    pub effect_icons: Vec<GuiSprite>,
    pub inventory_effect_background: GuiSprite,
    pub inventory_effect_background_ambient: GuiSprite,
    pub experience_background: GuiSprite,
    pub experience_progress: GuiSprite,
    pub armor_empty: GuiSprite,
    pub armor_half: GuiSprite,
    pub armor_full: GuiSprite,
    pub heart_container: GuiSprite,
    pub heart_container_hardcore: GuiSprite,
    pub heart_full: GuiSprite,
    pub heart_half: GuiSprite,
    pub heart_hardcore_full: GuiSprite,
    pub heart_hardcore_half: GuiSprite,
    pub heart_poisoned_full: GuiSprite,
    pub heart_poisoned_half: GuiSprite,
    pub heart_poisoned_hardcore_full: GuiSprite,
    pub heart_poisoned_hardcore_half: GuiSprite,
    pub absorption_full: GuiSprite,
    pub absorption_half: GuiSprite,
    pub absorption_hardcore_full: GuiSprite,
    pub absorption_hardcore_half: GuiSprite,
    pub food_empty: GuiSprite,
    pub food_full: GuiSprite,
    pub food_half: GuiSprite,
    pub food_empty_hunger: GuiSprite,
    pub food_full_hunger: GuiSprite,
    pub food_half_hunger: GuiSprite,
    pub air: GuiSprite,
    pub air_bursting: GuiSprite,
    pub air_empty: GuiSprite,
}

impl HudSprites {
    fn load(stack: &mut ResourceStack) -> Result<Self> {
        let effect_icons = crate::status_effect_ui::EFFECTS
            .iter()
            .map(|effect| {
                load_gui_sprite_path(
                    stack,
                    &format!("assets/minecraft/textures/mob_effect/{}.png", effect.id),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let inventory_effect_background = load_gui_sprite_path(
            stack,
            "assets/minecraft/textures/gui/sprites/container/inventory/effect_background.png",
        )?;
        let inventory_effect_background_ambient = load_gui_sprite_path(
            stack,
            "assets/minecraft/textures/gui/sprites/container/inventory/effect_background_ambient.png",
        )?;
        let mut sprite = |name: &str| {
            load_gui_sprite_path(
                stack,
                &format!("assets/minecraft/textures/gui/sprites/hud/{name}.png"),
            )
        };
        Ok(Self {
            crosshair_attack_full: sprite("crosshair_attack_indicator_full")?,
            crosshair_attack_background: sprite("crosshair_attack_indicator_background")?,
            crosshair_attack_progress: sprite("crosshair_attack_indicator_progress")?,
            hotbar_attack_background: sprite("hotbar_attack_indicator_background")?,
            hotbar_attack_progress: sprite("hotbar_attack_indicator_progress")?,
            effect_background: sprite("effect_background")?,
            effect_background_ambient: sprite("effect_background_ambient")?,
            effect_icons,
            inventory_effect_background,
            inventory_effect_background_ambient,
            experience_background: sprite("experience_bar_background")?,
            experience_progress: sprite("experience_bar_progress")?,
            armor_empty: sprite("armor_empty")?,
            armor_half: sprite("armor_half")?,
            armor_full: sprite("armor_full")?,
            heart_container: sprite("heart/container")?,
            heart_container_hardcore: sprite("heart/container_hardcore")?,
            heart_full: sprite("heart/full")?,
            heart_half: sprite("heart/half")?,
            heart_hardcore_full: sprite("heart/hardcore_full")?,
            heart_hardcore_half: sprite("heart/hardcore_half")?,
            heart_poisoned_full: sprite("heart/poisoned_full")?,
            heart_poisoned_half: sprite("heart/poisoned_half")?,
            heart_poisoned_hardcore_full: sprite("heart/poisoned_hardcore_full")?,
            heart_poisoned_hardcore_half: sprite("heart/poisoned_hardcore_half")?,
            absorption_full: sprite("heart/absorbing_full")?,
            absorption_half: sprite("heart/absorbing_half")?,
            absorption_hardcore_full: sprite("heart/absorbing_hardcore_full")?,
            absorption_hardcore_half: sprite("heart/absorbing_hardcore_half")?,
            food_empty: sprite("food_empty")?,
            food_full: sprite("food_full")?,
            food_half: sprite("food_half")?,
            food_empty_hunger: sprite("food_empty_hunger")?,
            food_full_hunger: sprite("food_full_hunger")?,
            food_half_hunger: sprite("food_half_hunger")?,
            air: sprite("air")?,
            air_bursting: sprite("air_bursting")?,
            air_empty: sprite("air_empty")?,
        })
    }
}

pub(crate) fn validate_panorama_faces(images: &[RgbaImage]) -> Result<()> {
    ensure!(images.len() == 6, "Minecraft panorama needs six faces");
    let (width, height) = images[0].dimensions();
    ensure!(
        width > 0 && width == height,
        "Minecraft panorama faces must be square"
    );
    ensure!(
        images
            .iter()
            .all(|image| image.dimensions() == (width, height)),
        "Minecraft panorama faces must have the same size"
    );
    Ok(())
}

pub struct RecipeBookAssets {
    pub panel: RgbaImage,
    pub compass_icon: RgbaImage,
    pub tab: RgbaImage,
    pub tab_selected: RgbaImage,
    pub slot_craftable: RgbaImage,
    pub slot_uncraftable: RgbaImage,
    pub slot_many_craftable: RgbaImage,
    pub slot_many_uncraftable: RgbaImage,
    pub overlay_panel: GuiSprite,
    pub overlay_craftable: GuiSprite,
    pub overlay_craftable_highlighted: GuiSprite,
    pub overlay_uncraftable: GuiSprite,
    pub overlay_uncraftable_highlighted: GuiSprite,
    pub filter_enabled: RgbaImage,
    pub filter_enabled_highlighted: RgbaImage,
    pub filter_disabled: RgbaImage,
    pub filter_disabled_highlighted: RgbaImage,
    pub page_forward: RgbaImage,
    pub page_forward_highlighted: RgbaImage,
    pub page_backward: RgbaImage,
    pub page_backward_highlighted: RgbaImage,
}

pub struct GuiSprite {
    pub image: RgbaImage,
    pub scaling: GuiSpriteScaling,
}

fn load_gui_sprite(stack: &mut ResourceStack, name: &str) -> Result<GuiSprite> {
    let path = format!("assets/minecraft/textures/gui/sprites/recipe_book/{name}.png");
    load_gui_sprite_path(stack, &path)
}

fn load_widget_sprite(stack: &mut ResourceStack, name: &str) -> Result<GuiSprite> {
    load_gui_sprite_path(
        stack,
        &format!("assets/minecraft/textures/gui/sprites/widget/{name}.png"),
    )
}

fn load_gui_sprite_path(stack: &mut ResourceStack, path: &str) -> Result<GuiSprite> {
    let asset = stack
        .read_asset_with_metadata(path)?
        .with_context(|| format!("Missing {path}"))?;
    Ok(GuiSprite {
        image: image::load_from_memory(&asset.bytes)
            .with_context(|| format!("Invalid image {path}"))?
            .to_rgba8(),
        scaling: GuiSpriteScaling::from_metadata(asset.metadata.as_deref()),
    })
}

/// Scaling metadata applies to GUI sprites independently of their pixel resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiSpriteScaling {
    Stretch,
    Tile {
        width: i32,
        height: i32,
    },
    NineSlice {
        width: i32,
        height: i32,
        border: [i32; 4], // left, top, right, bottom
        stretch_inner: bool,
    },
}

impl GuiSpriteScaling {
    fn from_metadata(bytes: Option<&[u8]>) -> Self {
        fn parse(bytes: &[u8]) -> Option<GuiSpriteScaling> {
            let metadata: Value = serde_json::from_slice(bytes).ok()?;
            let scaling = metadata.get("gui")?.get("scaling")?;
            let kind = scaling.get("type")?.as_str()?;
            let kind = kind.strip_prefix("minecraft:").unwrap_or(kind);
            if kind == "stretch" {
                return Some(GuiSpriteScaling::Stretch);
            }
            let integer = |value: &Value| i32::try_from(value.as_i64()?).ok();
            let width = integer(scaling.get("width")?)?;
            let height = integer(scaling.get("height")?)?;
            if width <= 0 || height <= 0 {
                return None;
            }
            if kind == "tile" {
                return Some(GuiSpriteScaling::Tile { width, height });
            }
            if kind != "nine_slice" {
                return None;
            }
            let value = scaling.get("border")?;
            let border = if let Some(side) = integer(value) {
                [side; 4]
            } else {
                [
                    integer(value.get("left")?)?,
                    integer(value.get("top")?)?,
                    integer(value.get("right")?)?,
                    integer(value.get("bottom")?)?,
                ]
            };
            if border.iter().any(|side| *side < 0)
                || i64::from(border[0]) + i64::from(border[2]) >= i64::from(width)
                || i64::from(border[1]) + i64::from(border[3]) >= i64::from(height)
            {
                return None;
            }
            let stretch_inner = match scaling.get("stretch_inner") {
                None => false,
                Some(value) => value.as_bool()?,
            };
            Some(GuiSpriteScaling::NineSlice {
                width,
                height,
                border,
                stretch_inner,
            })
        }
        bytes.and_then(parse).unwrap_or(Self::Stretch)
    }
}

pub struct UnicodeGlyph {
    pub rows: [u32; 16],
    pub bits: u32,
    pub left: u32,
    pub right: u32,
}

/// The default non-Latin bitmap provider precedes unifont in vanilla's font stack.
pub struct BitmapFont {
    pub image: RgbaImage,
    pub cells: HashMap<char, BitmapGlyph>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BitmapGlyph {
    pub x: u32,
    pub y: u32,
    pub advance: i32,
}

fn nonlatin_bitmap_font(definition: &[u8], image: RgbaImage) -> Result<BitmapFont> {
    let definition: Value = serde_json::from_slice(definition)?;
    let provider = definition["providers"]
        .as_array()
        .and_then(|providers| {
            providers.iter().find(|p| {
                p["type"] == "bitmap" && p["file"] == "minecraft:font/nonlatin_european.png"
            })
        })
        .context("Missing non-Latin font provider")?;
    let rows = provider["chars"].as_array().context("Missing font rows")?;
    ensure!(!rows.is_empty(), "Empty font rows");
    let columns = rows[0]
        .as_str()
        .context("Invalid font row")?
        .chars()
        .count();
    ensure!(
        columns > 0 && columns <= 1024 && rows.len() <= 1024,
        "Invalid font grid"
    );
    ensure!(
        provider.get("height").and_then(Value::as_u64).unwrap_or(8) == 8,
        "Unsupported font height"
    );
    ensure!(
        provider["ascent"].as_i64() == Some(7),
        "Unsupported font ascent"
    );
    let width = columns as u32 * 8;
    let height = rows.len() as u32 * 8;
    ensure!(
        image.width() >= width
            && image.height() >= height
            && image.width() % width == 0
            && image.height() % height == 0
            && image.width() / width == image.height() / height,
        "Invalid font texture dimensions"
    );
    let factor = image.height() / height;
    let cell_size = 8 * factor;
    let mut cells = HashMap::new();
    for (y, row) in rows.iter().enumerate() {
        let row = row.as_str().context("Invalid font row")?;
        ensure!(
            row.chars().count() == columns,
            "Inconsistent font row length"
        );
        for (x, ch) in row.chars().enumerate() {
            if ch != '\0' {
                let sx = x as u32 * cell_size;
                let sy = y as u32 * cell_size;
                let actual_width = (0..cell_size)
                    .rev()
                    .find(|&column| {
                        (0..cell_size).any(|row| image.get_pixel(sx + column, sy + row).0[3] != 0)
                    })
                    .map_or(0, |column| column + 1);
                // BitmapProvider rounds the scaled occupied width, then adds one.
                let scale = 8.0_f32 / cell_size as f32;
                let advance = ((f64::from(actual_width as f32 * scale) + 0.5) as i32) + 1;
                cells.insert(
                    ch,
                    BitmapGlyph {
                        x: x as u32 * 8,
                        y: y as u32 * 8,
                        advance,
                    },
                );
            }
        }
    }
    let image = if image.width() == width && image.height() == height {
        image
    } else {
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Nearest)
    };
    Ok(BitmapFont { image, cells })
}

impl MenuAssets {
    pub fn load(minecraft_dir: &Path, packs: &[std::path::PathBuf]) -> Result<Self> {
        Self::load_with_language(minecraft_dir, packs, None)
    }

    pub fn load_with_language(
        minecraft_dir: &Path,
        packs: &[std::path::PathBuf],
        language: Option<&str>,
    ) -> Result<Self> {
        Self::load_with_font(minecraft_dir, packs, language, FontOptions::default())
    }

    pub fn load_with_font(
        minecraft_dir: &Path,
        packs: &[std::path::PathBuf],
        language: Option<&str>,
        font_options: FontOptions,
    ) -> Result<Self> {
        let mut stack = ResourceStack::open(minecraft_dir)?;
        let vanilla_pack = stack
            .vanilla_pack_icon()?
            .and_then(|bytes| {
                image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()
            })
            .map(|image| image.to_rgba8());
        // Java reads this from the client JAR, not from resource packs.
        let deprecated = stack.read_asset("assets/minecraft/lang/deprecated.json")?;
        for pack in packs {
            stack.push_pack(pack)?;
        }
        // Resolve each overlay sprite together with its pack-specific metadata.
        let overlay_panel = load_gui_sprite(&mut stack, "overlay_recipe")?;
        let overlay_craftable = load_gui_sprite(&mut stack, "crafting_overlay")?;
        let overlay_craftable_highlighted =
            load_gui_sprite(&mut stack, "crafting_overlay_highlighted")?;
        let overlay_uncraftable = load_gui_sprite(&mut stack, "crafting_overlay_disabled")?;
        let overlay_uncraftable_highlighted =
            load_gui_sprite(&mut stack, "crafting_overlay_disabled_highlighted")?;
        let slider = load_widget_sprite(&mut stack, "slider")?;
        let slider_highlighted = load_widget_sprite(&mut stack, "slider_highlighted")?;
        let slider_handle = load_widget_sprite(&mut stack, "slider_handle")?;
        let slider_handle_highlighted =
            load_widget_sprite(&mut stack, "slider_handle_highlighted")?;
        let scroller = load_widget_sprite(&mut stack, "scroller")?;
        let scroller_background = load_widget_sprite(&mut stack, "scroller_background")?;
        let hud = HudSprites::load(&mut stack)?;
        let tooltip_background = load_gui_sprite_path(
            &mut stack,
            "assets/minecraft/textures/gui/sprites/tooltip/background.png",
        )?;
        let tooltip_frame = load_gui_sprite_path(
            &mut stack,
            "assets/minecraft/textures/gui/sprites/tooltip/frame.png",
        )?;
        let glint_path = "assets/minecraft/textures/misc/enchanted_glint_item.png";
        let glint_asset = stack
            .read_asset_with_metadata(glint_path)?
            .context("Missing enchanted item glint texture")?;
        let item_glint = image::load_from_memory(&glint_asset.bytes)
            .context("Invalid enchanted item glint texture")?
            .to_rgba8();
        ensure!(
            item_glint.width() > 0 && item_glint.height() > 0,
            "Empty enchanted item glint texture"
        );
        let glint_metadata: Value = glint_asset
            .metadata
            .as_deref()
            .map(serde_json::from_slice)
            .transpose()
            .context("Invalid enchanted item glint metadata")?
            .unwrap_or(Value::Null);
        let glint_texture_metadata = glint_metadata.get("texture");
        let item_glint_blur = glint_texture_metadata
            .and_then(|value| value.get("blur"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let item_glint_clamp = glint_texture_metadata
            .and_then(|value| value.get("clamp"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut image = |path: &str| -> Result<RgbaImage> {
            let bytes = stack
                .read_asset(path)?
                .with_context(|| format!("Missing {path}"))?;
            Ok(image::load_from_memory(&bytes)
                .with_context(|| format!("Invalid image {path}"))?
                .to_rgba8())
        };
        let font = image("assets/minecraft/textures/font/ascii.png")?;
        let nonlatin_image = image("assets/minecraft/textures/font/nonlatin_european.png")?;
        ensure!(
            font.width() >= 128 && font.height() >= 128,
            "Invalid Minecraft font texture"
        );
        let logo = image("assets/minecraft/textures/gui/title/minecraft.png")?;
        let edition = image("assets/minecraft/textures/gui/title/edition.png")?;
        let button = image("assets/minecraft/textures/gui/sprites/widget/button.png")?;
        let button_highlighted =
            image("assets/minecraft/textures/gui/sprites/widget/button_highlighted.png")?;
        let button_disabled =
            image("assets/minecraft/textures/gui/sprites/widget/button_disabled.png")?;
        let background = image("assets/minecraft/textures/gui/menu_background.png")?;
        let unknown_pack = image("assets/minecraft/textures/misc/unknown_pack.png")?;
        let vanilla_pack = vanilla_pack.unwrap_or_else(|| unknown_pack.clone());
        let select_pack =
            image("assets/minecraft/textures/gui/sprites/transferable_list/select.png")?;
        let select_pack_highlighted = image(
            "assets/minecraft/textures/gui/sprites/transferable_list/select_highlighted.png",
        )?;
        let unselect_pack =
            image("assets/minecraft/textures/gui/sprites/transferable_list/unselect.png")?;
        let unselect_pack_highlighted = image(
            "assets/minecraft/textures/gui/sprites/transferable_list/unselect_highlighted.png",
        )?;
        let move_pack_up =
            image("assets/minecraft/textures/gui/sprites/transferable_list/move_up.png")?;
        let move_pack_up_highlighted = image(
            "assets/minecraft/textures/gui/sprites/transferable_list/move_up_highlighted.png",
        )?;
        let move_pack_down =
            image("assets/minecraft/textures/gui/sprites/transferable_list/move_down.png")?;
        let move_pack_down_highlighted = image(
            "assets/minecraft/textures/gui/sprites/transferable_list/move_down_highlighted.png",
        )?;
        let hotbar = image("assets/minecraft/textures/gui/sprites/hud/hotbar.png")?;
        let hotbar_selection =
            image("assets/minecraft/textures/gui/sprites/hud/hotbar_selection.png")?;
        let hotbar_offhand_left =
            image("assets/minecraft/textures/gui/sprites/hud/hotbar_offhand_left.png")?;
        let hotbar_offhand_right =
            image("assets/minecraft/textures/gui/sprites/hud/hotbar_offhand_right.png")?;
        let inventory_image = image("assets/minecraft/textures/gui/container/inventory.png")?;
        ensure!(
            inventory_image.width() >= 256 && inventory_image.height() >= 256,
            "Invalid inventory texture"
        );
        let inventory = image::imageops::crop_imm(
            &inventory_image,
            0,
            0,
            inventory_image.width() * 176 / 256,
            inventory_image.height() * 166 / 256,
        )
        .to_image();
        let crafting_image = image("assets/minecraft/textures/gui/container/crafting_table.png")?;
        ensure!(
            crafting_image.width() >= 256 && crafting_image.height() >= 256,
            "Invalid crafting table texture"
        );
        let crafting_table = image::imageops::crop_imm(
            &crafting_image,
            0,
            0,
            crafting_image.width() * 176 / 256,
            crafting_image.height() * 166 / 256,
        )
        .to_image();
        let chest_image = image("assets/minecraft/textures/gui/container/generic_54.png")?;
        ensure!(
            chest_image.width() >= 256 && chest_image.height() >= 256,
            "Invalid chest texture"
        );
        let width = chest_image.width() * 176 / 256;
        let top = chest_image.height() * 71 / 256;
        let bottom = chest_image.height() * 96 / 256;
        let mut chest = RgbaImage::new(width, top + bottom);
        image::imageops::replace(
            &mut chest,
            &image::imageops::crop_imm(&chest_image, 0, 0, width, top).to_image(),
            0,
            0,
        );
        image::imageops::replace(
            &mut chest,
            &image::imageops::crop_imm(
                &chest_image,
                0,
                chest_image.height() * 126 / 256,
                width,
                bottom,
            )
            .to_image(),
            0,
            top as i64,
        );
        let double_top = chest_image.height() * 125 / 256;
        let mut double_chest = RgbaImage::new(width, double_top + bottom);
        image::imageops::replace(
            &mut double_chest,
            &image::imageops::crop_imm(&chest_image, 0, 0, width, double_top).to_image(),
            0,
            0,
        );
        image::imageops::replace(
            &mut double_chest,
            &image::imageops::crop_imm(
                &chest_image,
                0,
                chest_image.height() * 126 / 256,
                width,
                bottom,
            )
            .to_image(),
            0,
            double_top as i64,
        );
        let recipe_book_button =
            image("assets/minecraft/textures/gui/sprites/recipe_book/button.png")?;
        let recipe_book_button_highlighted =
            image("assets/minecraft/textures/gui/sprites/recipe_book/button_highlighted.png")?;
        let book_image = image("assets/minecraft/textures/gui/recipe_book.png")?;
        ensure!(
            book_image.width() >= 256 && book_image.height() >= 256,
            "Invalid recipe book texture"
        );
        let panel = image::imageops::crop_imm(
            &book_image,
            book_image.width() / 256,
            book_image.height() / 256,
            book_image.width() * 147 / 256,
            book_image.height() * 166 / 256,
        )
        .to_image();
        let compass_icon = image("assets/minecraft/textures/item/compass_00.png")?;
        let mut book_sprite = |name: &str| {
            image(&format!(
                "assets/minecraft/textures/gui/sprites/recipe_book/{name}.png"
            ))
        };
        let recipe_book = RecipeBookAssets {
            panel,
            compass_icon,
            tab: book_sprite("tab")?,
            tab_selected: book_sprite("tab_selected")?,
            slot_craftable: book_sprite("slot_craftable")?,
            slot_uncraftable: book_sprite("slot_uncraftable")?,
            slot_many_craftable: book_sprite("slot_many_craftable")?,
            slot_many_uncraftable: book_sprite("slot_many_uncraftable")?,
            overlay_panel,
            overlay_craftable,
            overlay_craftable_highlighted,
            overlay_uncraftable,
            overlay_uncraftable_highlighted,
            filter_enabled: book_sprite("filter_enabled")?,
            filter_enabled_highlighted: book_sprite("filter_enabled_highlighted")?,
            filter_disabled: book_sprite("filter_disabled")?,
            filter_disabled_highlighted: book_sprite("filter_disabled_highlighted")?,
            page_forward: book_sprite("page_forward")?,
            page_forward_highlighted: book_sprite("page_forward_highlighted")?,
            page_backward: book_sprite("page_backward")?,
            page_backward_highlighted: book_sprite("page_backward_highlighted")?,
        };
        let grass_top = image("assets/minecraft/textures/block/grass_block_top.png")?;
        let grass_side = image("assets/minecraft/textures/block/grass_block_side.png")?;
        let dirt = image("assets/minecraft/textures/block/dirt.png")?;
        let stone = image("assets/minecraft/textures/block/stone.png")?;
        let stone_bricks = image("assets/minecraft/textures/block/stone_bricks.png")?;
        let cobblestone = image("assets/minecraft/textures/block/cobblestone.png")?;
        let experience_orb =
            image("assets/minecraft/textures/entity/experience/experience_orb.png")?;
        let wood_textures = native_core::wood::Wood::texture_names()
            .map(|name| image(&format!("assets/minecraft/textures/block/{name}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let soil_textures = native_resources::DEMO_SOIL_TEXTURES
            .into_iter()
            .chain(["hanging_roots.png"])
            .map(str::to_owned)
            .chain(
                native_core::ore::Ore::ALL
                    .into_iter()
                    .map(|ore| ore.texture_name()),
            )
            .map(|name| image(&format!("assets/minecraft/textures/block/{name}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut destroy_stages = Vec::with_capacity(10);
        for stage in 0..10 {
            let path = format!("assets/minecraft/textures/block/destroy_stage_{stage}.png");
            let texture = image(&path)?;
            ensure!(
                texture.width() > 0 && texture.width() == texture.height(),
                "Invalid breaking texture {path}"
            );
            destroy_stages.push(texture);
        }

        let nonlatin_font = stack
            .read_asset("assets/minecraft/font/include/default.json")?
            .and_then(|definition| nonlatin_bitmap_font(&definition, nonlatin_image).ok())
            .unwrap_or_else(|| BitmapFont {
                image: RgbaImage::new(0, 0),
                cells: HashMap::new(),
            });

        // The client JAR contains one-pixel placeholders for the real panorama. Minecraft's
        // launcher installs these images in the content-addressed asset store instead.
        let index = AssetIndex::load(minecraft_dir)?;
        let mut panorama = Vec::new();
        for face in 0..6 {
            let name = format!("minecraft/textures/gui/title/background/panorama_{face}.png");
            let bytes = match stack.read_pack_asset(&format!("assets/{name}"))? {
                Some(bytes) => bytes,
                None => index.read(minecraft_dir, &name)?,
            };
            panorama.push(
                image::load_from_memory(&bytes)
                    .with_context(|| format!("Invalid Minecraft asset: {name}"))?
                    .to_rgba8(),
            );
        }
        validate_panorama_faces(&panorama)?;
        let overlay_name = "minecraft/textures/gui/title/background/panorama_overlay.png";
        let overlay_bytes = match stack.read_pack_asset(&format!("assets/{overlay_name}"))? {
            Some(bytes) => bytes,
            None => index.read(minecraft_dir, overlay_name)?,
        };
        let panorama_overlay = image::load_from_memory(&overlay_bytes)
            .with_context(|| format!("Invalid Minecraft asset: {overlay_name}"))?
            .to_rgba8();
        ensure!(
            panorama_overlay.width() > 0 && panorama_overlay.height() > 0,
            "Empty Minecraft panorama overlay"
        );
        let unicode = load_unicode_fonts(&mut stack, &index, minecraft_dir, font_options);
        let unicode = if font_options.uniform || font_options.japanese {
            let glyphs = unicode?;
            ensure!(!glyphs.is_empty(), "The selected font has no glyphs");
            glyphs
        } else {
            unicode.unwrap_or_default()
        };
        let options = fs::read_to_string(minecraft_dir.join("options.txt")).unwrap_or_default();
        let chat = crate::chat_hud::ChatSettings::from_options(&options);
        let main_hand_left = options
            .lines()
            .find_map(|line| line.strip_prefix("mainHand:"))
            .and_then(|value| serde_json::from_str::<String>(value).ok())
            .is_some_and(|value| value == "left");
        let mut languages = BTreeMap::new();
        if let Ok(metadata) = index.read(minecraft_dir, "pack.mcmeta") {
            merge_language_metadata(&mut languages, &metadata);
        }
        for metadata in stack.pack_metadata().into_iter().flatten().flatten() {
            merge_language_metadata(&mut languages, &metadata);
        }
        let selection = language.map(|value| format!("lang:{value}"));
        let locale =
            selected_language(selection.as_deref().unwrap_or(&options), &languages).to_owned();
        let namespaces = stack.asset_namespaces()?;
        let mut language = load_language_layers(&mut stack, &namespaces, &locale, |name| {
            index.read(minecraft_dir, name).ok()
        })?;
        if let Some(deprecated) = deprecated {
            apply_deprecated_translations(&mut language, &deprecated);
        }
        let player_skin = Arc::new(crate::player_skin::PlayerSkin::load(&mut stack, None)?);
        let trim_registry = Arc::new(
            crate::equipment_visual::TrimRegistry::load(&mut stack).unwrap_or_else(|error| {
                eprintln!("cannot load trim registry: {error:#}");
                Default::default()
            }),
        );
        let item_registry = stack.vanilla_item_registry().ok().map(Arc::new);
        let enchantments =
            Arc::new(crate::enchantment_tooltip::Registry::load(&mut stack).unwrap_or_default());
        let world_presets = native_resources::world_presets::WorldPresets::load(&mut stack).ok();
        let item_models = Arc::new(Mutex::new(crate::held_items::Loader::from_stack(stack)));
        Ok(Self {
            minecraft_dir: minecraft_dir.to_owned(),
            resource_packs: packs.to_vec(),
            world_presets,
            chat,
            item_models,
            item_registry,
            enchantments,
            trim_registry,
            main_hand_left,
            font,
            nonlatin_font,
            logo,
            edition,
            button,
            button_highlighted,
            button_disabled,
            slider,
            slider_highlighted,
            slider_handle,
            slider_handle_highlighted,
            scroller,
            scroller_background,
            background,
            unknown_pack,
            vanilla_pack,
            select_pack,
            select_pack_highlighted,
            unselect_pack,
            unselect_pack_highlighted,
            move_pack_up,
            move_pack_up_highlighted,
            move_pack_down,
            move_pack_down_highlighted,
            hotbar,
            hotbar_selection,
            hotbar_offhand_left,
            hotbar_offhand_right,
            hud,
            tooltip_background,
            tooltip_frame,
            inventory,
            crafting_table,
            chest,
            double_chest,
            recipe_book_button,
            recipe_book_button_highlighted,
            recipe_book,
            player_skin,
            grass_top,
            grass_side,
            dirt,
            stone,
            stone_bricks,
            cobblestone,
            experience_orb,
            item_glint,
            item_glint_blur,
            item_glint_clamp,
            wood_textures,
            soil_textures,
            destroy_stages,
            panorama,
            panorama_overlay,
            unicode,
            font_options,
            language,
            languages,
            locale,
        })
    }

    pub fn translate<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.language
            .get(key)
            .map(String::as_str)
            .or_else(|| native_translation(&self.locale, key))
            .unwrap_or(fallback)
    }
}

fn selected_language<'a>(options: &'a str, languages: &BTreeMap<String, LanguageInfo>) -> &'a str {
    // Java loads a selected locale only when a pack declares it. English
    // remains the fallback even when its metadata cannot be read.
    options
        .lines()
        .find_map(|line| line.strip_prefix("lang:"))
        .filter(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-/".contains(&b))
                && value
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")
        })
        .filter(|value| *value == "en_us" || languages.contains_key(*value))
        .unwrap_or("en_us")
}

/// LanguageManager keeps the first declaration of each language as packs are
/// visited from the built-in pack through the user packs.
fn merge_language_metadata(languages: &mut BTreeMap<String, LanguageInfo>, bytes: &[u8]) {
    fn parse(bytes: &[u8]) -> Option<Vec<(String, LanguageInfo)>> {
        let root: Value = serde_json::from_slice(bytes).ok()?;
        let entries = root.get("language")?.as_object()?;
        entries
            .iter()
            .map(|(code, value)| {
                if !(1..=16).contains(&code.encode_utf16().count()) {
                    return None;
                }
                let name = value.get("name")?.as_str()?.to_owned();
                let region = value.get("region")?.as_str()?.to_owned();
                if name.is_empty() || region.is_empty() {
                    return None;
                }
                let bidirectional = match value.get("bidirectional") {
                    None => false,
                    Some(value) => value.as_bool()?,
                };
                Some((
                    code.clone(),
                    LanguageInfo {
                        name,
                        region,
                        bidirectional,
                    },
                ))
            })
            .collect()
    }
    if let Some(entries) = parse(bytes) {
        for (code, info) in entries {
            languages.entry(code).or_insert(info);
        }
    }
}

/// Java loads English first, then the selected locale; each resource stack is
/// applied from the built-in assets to the highest-priority resource pack.
fn load_language_layers(
    provider: &mut impl ResourceProvider,
    namespaces: &std::collections::BTreeSet<String>,
    locale: &str,
    mut indexed_asset: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Result<HashMap<String, String>> {
    let mut language = HashMap::new();
    for code in [Some("en_us"), (locale != "en_us").then_some(locale)]
        .into_iter()
        .flatten()
    {
        for namespace in namespaces {
            let name = format!("{namespace}/lang/{code}.json");
            let mut layers = provider.read_asset_stack(&format!("assets/{name}"))?;
            if namespace == "minecraft" {
                if let Some(bytes) = indexed_asset(&name) {
                    layers.insert(0, bytes);
                }
            }
            for bytes in layers {
                if let Some(entries) = parse_language_entries(&bytes) {
                    language.extend(entries);
                }
            }
        }
    }
    Ok(language)
}

/// The Java client applies the built-in removal and rename list after merging
/// English, the selected locale, and every resource pack.
fn apply_deprecated_translations(language: &mut HashMap<String, String>, bytes: &[u8]) {
    #[derive(serde::Deserialize)]
    struct DeprecatedTranslations {
        removed: Vec<String>,
        renamed: HashMap<String, String>,
    }

    let Ok(deprecated) = serde_json::from_slice::<DeprecatedTranslations>(bytes) else {
        return;
    };
    for key in deprecated.removed {
        language.remove(&key);
    }
    for (old, new) in deprecated.renamed {
        if let Some(value) = language.remove(&old) {
            language.insert(new, value);
        } else {
            language.remove(&new);
        }
    }
}

/// Java's language parser accepts JSON primitives and keeps the original
/// spelling of numbers when converting them to strings.
fn parse_language_entries(bytes: &[u8]) -> Option<HashMap<String, String>> {
    use serde_json::value::RawValue;
    use std::sync::OnceLock;

    static UNSUPPORTED_FORMAT: OnceLock<regex::Regex> = OnceLock::new();
    let entries = serde_json::from_slice::<HashMap<String, Box<RawValue>>>(bytes).ok()?;
    let mut out = HashMap::with_capacity(entries.len());
    for (key, raw) in entries {
        let text = raw.get();
        let value = match text.as_bytes().first().copied()? {
            b'"' => serde_json::from_str::<String>(text).ok()?,
            b't' | b'f' | b'-' | b'0'..=b'9' => text.to_owned(),
            _ => return None,
        };
        let value = if value.contains('%') {
            UNSUPPORTED_FORMAT
                .get_or_init(|| regex::Regex::new(r"%([0-9]+\$)?[0-9.]*[df]").unwrap())
                .replace_all(&value, "%${1}s")
                .into_owned()
        } else {
            value
        };
        out.insert(key, value);
    }
    Some(out)
}

fn native_translation(locale: &str, key: &str) -> Option<&'static str> {
    if locale != "ko_kr" {
        return None;
    }
    match key {
        "minecraft_native.recovery.title" => Some("중단된 저장을 복구하시겠습니까?"),
        "minecraft_native.recovery.message" => Some("중단된 저장을 복구해야 합니다."),
        "minecraft_native.recovery.backup" => Some("원본 백업은 보존됩니다."),
        "minecraft_native.recovery.working" => Some("월드 복구 중..."),
        "minecraft_native.unsaved.pause_warning" => Some("변경 사항은 저장되지 않습니다"),
        "minecraft_native.save.retry" => Some("저장 다시 시도"),
        "minecraft_native.save.unavailable" => Some("저장 기능을 사용할 수 없습니다"),
        "minecraft_native.save.discard" => Some("저장하지 않고 나가기"),
        "minecraft_native.save.confirm_discard" => Some("저장하지 않고 나가기 확인"),
        "minecraft_native.save.discard_warning" => Some("저장하지 않은 변경 사항이 사라집니다"),
        "minecraft_native.save.failed" => Some("월드를 저장하지 못했습니다"),
        "minecraft_native.save.close_inventory" => Some("저장하려면 인벤토리를 닫으세요"),
        "minecraft_native.unsaved.world_warning" => {
            Some("실험적 기능: 변경 사항은 저장되지 않습니다")
        }
        _ => None,
    }
}

#[derive(Debug)]
struct UnicodeSizeOverride {
    from: u32,
    to: u32,
    left: u32,
    right: u32,
}

fn unicode_overrides(provider: &Value) -> Vec<UnicodeSizeOverride> {
    provider
        .get("size_overrides")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let code = |key: &str| {
                let mut chars = value.get(key)?.as_str()?.chars();
                let ch = chars.next()?;
                chars.next().is_none().then_some(ch as u32)
            };
            let (from, to) = (code("from")?, code("to")?);
            let left = u32::try_from(value.get("left")?.as_u64()?).ok()?;
            let right = u32::try_from(value.get("right")?.as_u64()?).ok()?;
            (from <= to && left <= right && right < 32).then_some(UnicodeSizeOverride {
                from,
                to,
                left,
                right,
            })
        })
        .collect()
}

fn load_unicode_fonts(
    stack: &mut ResourceStack,
    index: &AssetIndex,
    root: &Path,
    options: FontOptions,
) -> Result<HashMap<char, UnicodeGlyph>> {
    let definition = match stack.read_pack_asset("assets/minecraft/font/include/unifont.json")? {
        Some(bytes) => bytes,
        None => index.read(root, "minecraft/font/include/unifont.json")?,
    };
    let definition: Value =
        serde_json::from_slice(&definition).context("Invalid unicode font definition")?;
    let providers = definition
        .get("providers")
        .and_then(Value::as_array)
        .context("Missing unicode font providers")?;
    let mut result = HashMap::new();
    for provider in providers {
        let kind = provider.get("type").and_then(Value::as_str).unwrap_or("");
        if kind.strip_prefix("minecraft:").unwrap_or(kind) != "unihex"
            || provider
                .get("filter")
                .and_then(|f| f.get("jp"))
                .and_then(Value::as_bool)
                .is_some_and(|required| required != options.japanese)
            || provider
                .get("filter")
                .and_then(|f| f.get("uniform"))
                .and_then(Value::as_bool)
                .is_some_and(|required| required != options.uniform)
        {
            continue;
        }
        let id = native_resources::packs::ResourceId::parse(
            provider
                .get("hex_file")
                .and_then(Value::as_str)
                .context("Missing unicode font file")?,
        )?;
        let name = format!("{}/{}", id.namespace, id.path);
        let bytes = match stack.read_asset(&format!("assets/{name}"))? {
            Some(bytes) => bytes,
            None => index.read(root, &name)?,
        };
        for (code, glyph) in parse_unicode_font(&bytes, &unicode_overrides(provider))? {
            result.entry(code).or_insert(glyph);
        }
    }
    Ok(result)
}

fn parse_unicode_font(
    bytes: &[u8],
    overrides: &[UnicodeSizeOverride],
) -> Result<HashMap<char, UnicodeGlyph>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut data = String::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.name().ends_with(".hex") {
            ensure!(
                entry.size() <= 16 * 1024 * 1024,
                "Unicode font is too large"
            );
            entry.take(16 * 1024 * 1024 + 1).read_to_string(&mut data)?;
        }
    }
    let mut glyphs = HashMap::new();
    for line in data.lines() {
        let Some((code, bitmap)) = line.split_once(':') else {
            continue;
        };
        let Some(ch) = u32::from_str_radix(code, 16).ok().and_then(char::from_u32) else {
            continue;
        };
        if bitmap.len() % 16 != 0 {
            continue;
        }
        let digits = bitmap.len() / 16;
        if !matches!(digits, 2 | 4 | 6 | 8) || !bitmap.is_ascii() {
            continue;
        }
        let mut rows = [0; 16];
        let mut valid = true;
        for (i, row) in rows.iter_mut().enumerate() {
            if let Ok(value) = u32::from_str_radix(&bitmap[i * digits..(i + 1) * digits], 16) {
                *row = value;
            } else {
                valid = false;
                break;
            }
        }
        if valid {
            let bits = (digits * 4) as u32;
            let mask = rows.iter().fold(0, |mask, row| mask | row);
            let (left, right) = overrides
                .iter()
                .find(|range| range.from <= ch as u32 && ch as u32 <= range.to)
                .map(|range| (range.left, range.right))
                .unwrap_or_else(|| {
                    if mask == 0 {
                        (0, bits)
                    } else {
                        (
                            mask.leading_zeros() - (32 - bits),
                            bits - 1 - mask.trailing_zeros(),
                        )
                    }
                });
            glyphs.insert(
                ch,
                UnicodeGlyph {
                    rows,
                    bits,
                    left,
                    right,
                },
            );
        }
    }
    Ok(glyphs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_metadata_uses_first_pack_declaration_and_rejects_invalid_sections() {
        let mut languages = BTreeMap::new();
        merge_language_metadata(&mut languages, br#"{"language":{"en_us":{"name":"English","region":"US"},"ko_kr":{"name":"Korean","region":"Korea","bidirectional":false}}}"#);
        merge_language_metadata(&mut languages, br#"{"language":{"en_us":{"name":"Override","region":"Other"},"custom":{"name":"Custom","region":"World","bidirectional":true}}}"#);
        merge_language_metadata(&mut languages, br#"{"language":{"ignored":{"name":"Valid","region":"Here"},"invalid":{"name":"","region":"Here"}}}"#);
        assert_eq!(languages.len(), 3);
        assert_eq!(languages["en_us"].name, "English");
        assert_eq!(languages["ko_kr"].region, "Korea");
        assert!(languages["custom"].bidirectional);
        assert!(!languages.contains_key("ignored"));
        for invalid in [
            br#"{"language":{"":{"name":"x","region":"x"}}}"#.as_slice(),
            br#"{"language":{"12345678901234567":{"name":"x","region":"x"}}}"#,
            br#"{"language":{"invalid":{"name":"x","region":"x","bidirectional":"yes"}}}"#,
        ] {
            merge_language_metadata(&mut languages, invalid);
            assert_eq!(languages.len(), 3);
        }
        assert_eq!(selected_language("lang:ko_kr\n", &languages), "ko_kr");
        assert_eq!(selected_language("lang:unknown\n", &languages), "en_us");
        assert_eq!(selected_language("lang:../custom\n", &languages), "en_us");
        assert_eq!(selected_language("other:value\n", &languages), "en_us");
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and a Java 25 JDK"]
    fn language_metadata_matches_java() -> Result<()> {
        use std::{io::Write, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let index = AssetIndex::load(&game)?;
        let layers = [
            index.read(&game, "pack.mcmeta")?,
            br#"{"language":{"en_us":{"name":"Override","region":"Other"},"custom":{"name":"Custom","region":"World","bidirectional":true}}}"#.to_vec(),
            br#"{"language":{"ignored":{"name":"Valid","region":"Here"},"invalid":{"name":"","region":"Here"}}}"#.to_vec(),
        ];
        let version = game.join("versions/26.3");
        let manifest: Value = serde_json::from_slice(&fs::read(version.join("26.3.json"))?)?;
        let temp = tempfile::tempdir()?;
        let directory_pack = temp.path().join("directory-pack");
        fs::create_dir(&directory_pack)?;
        fs::write(directory_pack.join("pack.mcmeta"), &layers[1])?;
        let archive_pack = temp.path().join("archive-pack.zip");
        let mut archive = zip::ZipWriter::new(fs::File::create(&archive_pack)?);
        archive.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default())?;
        archive.write_all(&layers[2])?;
        archive.finish()?;
        let mut stack = ResourceStack::open(&game)?;
        stack.push_pack(&directory_pack)?;
        stack.push_pack(&archive_pack)?;
        let mut actual = BTreeMap::new();
        merge_language_metadata(&mut actual, &layers[0]);
        for layer in stack.pack_metadata() {
            if let Some(layer) = layer? {
                merge_language_metadata(&mut actual, &layer);
            }
        }
        assert_eq!(selected_language("lang:custom", &actual), "custom");
        assert_eq!(selected_language("lang:unknown", &actual), "en_us");
        let source = temp.path().join("LanguageMetadataOracle.java");
        fs::write(
            &source,
            include_str!("../tests/java/LanguageMetadataOracle.java"),
        )?;
        let mut classpath = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    classpath.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(classpath)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let mut command = Command::new(java.join("java.exe"));
        command
            .arg("-classpath")
            .arg(&classpath)
            .arg("LanguageMetadataOracle");
        for (number, layer) in layers.iter().enumerate() {
            let path = temp.path().join(format!("layer-{number}.json"));
            fs::write(&path, layer)?;
            command.arg(path);
        }
        let result = command.output()?;
        ensure!(
            result.status.success(),
            "Java oracle failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let expected: Value = serde_json::from_slice(&result.stdout).with_context(|| {
            format!(
                "invalid Java output: {}",
                String::from_utf8_lossy(&result.stdout)
            )
        })?;
        let actual: BTreeMap<_, _> = actual.into_iter().map(|(code, info)| (code, serde_json::json!({
            "name": info.name, "region": info.region, "bidirectional": info.bidirectional
        }))).collect();
        assert_eq!(serde_json::to_value(actual)?, expected);
        Ok(())
    }

    #[test]
    fn language_entries_accept_primitives_and_normalize_numeric_formats() {
        let entries = parse_language_entries(
            br#"{"integer":42,"scientific":1e+02,"negative_zero":-0.00,"flag":true,"text":"%2$04d / %.2f / %s / %%d"}"#,
        )
        .unwrap();
        assert_eq!(entries["integer"], "42");
        assert_eq!(entries["scientific"], "1e+02");
        assert_eq!(entries["negative_zero"], "-0.00");
        assert_eq!(entries["flag"], "true");
        assert_eq!(entries["text"], "%2$s / %s / %s / %%s");
        assert!(parse_language_entries(br#"{"value":null}"#).is_none());
        assert!(parse_language_entries(br#"{"value":[1]}"#).is_none());
    }

    #[test]
    fn deprecated_translations_are_applied_after_layers() {
        let mut language = HashMap::from([
            ("old".into(), "from pack".into()),
            ("new".into(), "overwritten".into()),
            ("removed".into(), "gone".into()),
            ("missing_target".into(), "also gone".into()),
            ("self".into(), "preserved".into()),
        ]);
        apply_deprecated_translations(
            &mut language,
            br#"{"removed":["removed"],"renamed":{"old":"new","missing":"missing_target","self":"self"}}"#,
        );
        assert_eq!(language.get("new").map(String::as_str), Some("from pack"));
        assert_eq!(language.get("self").map(String::as_str), Some("preserved"));
        assert!(!language.contains_key("old"));
        assert!(!language.contains_key("removed"));
        assert!(!language.contains_key("missing_target"));
        let previous = language.clone();
        apply_deprecated_translations(&mut language, br#"{"removed":[],"renamed":[]}"#);
        assert_eq!(language, previous);
    }

    #[test]
    fn languages_merge_english_locale_and_pack_layers() {
        use std::collections::{BTreeMap, BTreeSet};

        struct Layers(BTreeMap<String, Vec<Vec<u8>>>);
        impl ResourceProvider for Layers {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                unreachable!("language loading must use every asset layer")
            }

            fn read_asset_stack(&mut self, path: &str) -> Result<Vec<Vec<u8>>> {
                Ok(self.0.get(path).cloned().unwrap_or_default())
            }
        }
        let bytes = |value: &str| value.as_bytes().to_vec();
        let mut provider = Layers(BTreeMap::from([
            (
                "assets/minecraft/lang/en_us.json".into(),
                vec![
                    bytes(r#"{"english":"English","shared":"base","fallback":"original"}"#),
                    bytes(r#"{"shared":"english pack","pack_only":"present"}"#),
                ],
            ),
            (
                "assets/minecraft/lang/ko_kr.json".into(),
                vec![
                    bytes(r#"{"shared":"lower pack","lower_only":"kept"}"#),
                    bytes(r#"{"shared":"higher pack"}"#),
                ],
            ),
            (
                "assets/example/lang/ko_kr.json".into(),
                vec![bytes(r#"{"example.key":"custom namespace"}"#)],
            ),
        ]));
        let namespaces = BTreeSet::from(["example".into(), "minecraft".into()]);
        let language = load_language_layers(&mut provider, &namespaces, "ko_kr", |name| {
            (name == "minecraft/lang/ko_kr.json")
                .then(|| bytes(r#"{"shared":"한국어","korean_only":"유지"}"#))
        })
        .unwrap();
        for (key, value) in [
            ("english", "English"),
            ("fallback", "original"),
            ("pack_only", "present"),
            ("korean_only", "유지"),
            ("lower_only", "kept"),
            ("shared", "higher pack"),
            ("example.key", "custom namespace"),
        ] {
            assert_eq!(language.get(key).map(String::as_str), Some(value));
        }
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn installed_languages_merge_partial_resource_packs() -> Result<()> {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let index = AssetIndex::load(&game)?;
        let korean: HashMap<String, String> =
            serde_json::from_slice(&index.read(&game, "minecraft/lang/ko_kr.json")?)?;
        let temp = tempfile::tempdir()?;
        let low = temp.path().join("low");
        let high = temp.path().join("high");
        for (pack, locale, data) in [
            (
                &low,
                "en_us",
                r#"{"recraft.test.shared":"english","recraft.test.fallback":"retained"}"#,
            ),
            (
                &low,
                "ko_kr",
                r#"{"recraft.test.shared":"lower","recraft.test.lower":"retained"}"#,
            ),
            (&high, "ko_kr", r#"{"recraft.test.shared":"higher"}"#),
        ] {
            let path = pack
                .join("assets/minecraft/lang")
                .join(format!("{locale}.json"));
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, data)?;
        }
        let custom = high.join("assets/example/lang/ko_kr.json");
        fs::create_dir_all(custom.parent().unwrap())?;
        fs::write(custom, r#"{"recraft.test.custom":"present"}"#)?;
        let mut stack = ResourceStack::open(&game)?;
        stack.push_pack(&low)?;
        stack.push_pack(&high)?;
        let namespaces = stack.asset_namespaces()?;
        let language = load_language_layers(&mut stack, &namespaces, "ko_kr", |name| {
            index.read(&game, name).ok()
        })?;
        for (key, value) in [
            ("recraft.test.shared", "higher"),
            ("recraft.test.fallback", "retained"),
            ("recraft.test.lower", "retained"),
            ("recraft.test.custom", "present"),
        ] {
            assert_eq!(language.get(key).map(String::as_str), Some(value));
        }
        assert_eq!(
            language.get("menu.singleplayer"),
            korean.get("menu.singleplayer")
        );
        assert!(language.contains_key("menu.singleplayer"));
        Ok(())
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and a Java 25 JDK"]
    fn language_layer_order_matches_java() -> Result<()> {
        use std::{
            collections::{BTreeMap, BTreeSet},
            process::Command,
        };

        struct Layers(BTreeMap<String, Vec<Vec<u8>>>);
        impl ResourceProvider for Layers {
            fn read_asset(&mut self, _: &str) -> Result<Option<Vec<u8>>> {
                unreachable!()
            }
            fn read_asset_stack(&mut self, path: &str) -> Result<Vec<Vec<u8>>> {
                Ok(self.0.get(path).cloned().unwrap_or_default())
            }
        }
        let bytes = |s: &str| s.as_bytes().to_vec();
        let mut provider = Layers(BTreeMap::from([
            (
                "assets/minecraft/lang/en_us.json".into(),
                vec![
                    bytes(
                        r#"{"english":"English","shared":"base","fallback":"original","gamerule.keepInventory":"English keep","gamerule.minecraft.keep_inventory":"direct English"}"#,
                    ),
                    bytes(
                        r#"{"shared":"english pack","pack_only":"present","number":1e+02,"negative_zero":-0.00,"flag":true,"format":"%2$04d / %.2f / %s / %%d"}"#,
                    ),
                ],
            ),
            (
                "assets/minecraft/lang/ko_kr.json".into(),
                vec![
                    bytes(r#"{"shared":"lower pack","lower_only":"kept"}"#),
                    bytes(
                        r#"{"shared":"higher pack","gamerule.keepInventory":"pack keep","gamerule.minecraft.keep_inventory":"direct pack"}"#,
                    ),
                ],
            ),
            (
                "assets/example/lang/ko_kr.json".into(),
                vec![bytes(r#"{"example.key":"custom namespace"}"#)],
            ),
        ]));
        let mut actual = load_language_layers(
            &mut provider,
            &BTreeSet::from(["example".into(), "minecraft".into()]),
            "ko_kr",
            |name| {
                (name == "minecraft/lang/ko_kr.json")
                    .then(|| bytes(r#"{"shared":"Korean","korean_only":"retained"}"#))
            },
        )?;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut vanilla = ResourceStack::open(&game)?;
        let deprecated = vanilla
            .read_asset("assets/minecraft/lang/deprecated.json")?
            .context("deprecated translations missing")?;
        apply_deprecated_translations(&mut actual, &deprecated);
        let version = game.join("versions/26.3");
        let manifest: Value = serde_json::from_slice(&fs::read(version.join("26.3.json"))?)?;
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("LanguageLayersOracle.java");
        fs::write(
            &source,
            include_str!("../tests/java/LanguageLayersOracle.java"),
        )?;
        let mut classpath = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    classpath.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(classpath)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java language oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let result = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg("LanguageLayersOracle")
            .output()?;
        ensure!(
            result.status.success(),
            "Java language oracle failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = String::from_utf8(result.stdout)?;
        let lines: Vec<_> = output
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .collect();
        assert_eq!(lines.len(), 13);
        for (key, expected) in lines {
            assert_eq!(
                actual.get(key).map_or(key, String::as_str),
                expected,
                "{key}"
            );
        }
        Ok(())
    }

    #[test]
    fn parses_nonlatin_bitmap_grid_and_rejects_inconsistent_rows() {
        let definition = br#"{"providers":[{"type":"bitmap","file":"minecraft:font/nonlatin_european.png","ascent":7,"chars":["\u03b1\u03b2","\u0000\u03b3"]}]}"#;
        let font = nonlatin_bitmap_font(definition, RgbaImage::new(16, 16)).unwrap();
        assert_eq!(
            font.cells[&'α'],
            BitmapGlyph {
                x: 0,
                y: 0,
                advance: 1
            }
        );
        assert_eq!(
            font.cells[&'β'],
            BitmapGlyph {
                x: 8,
                y: 0,
                advance: 1
            }
        );
        assert_eq!(
            font.cells[&'γ'],
            BitmapGlyph {
                x: 8,
                y: 8,
                advance: 1
            }
        );
        assert!(!font.cells.contains_key(&'\0'));
        let invalid = br#"{"providers":[{"type":"bitmap","file":"minecraft:font/nonlatin_european.png","ascent":7,"chars":["ab","c"]}]}"#;
        assert!(nonlatin_bitmap_font(invalid, RgbaImage::new(16, 16)).is_err());
    }

    #[test]
    fn bitmap_advance_uses_all_original_high_resolution_pixels() {
        let definition = br#"{"providers":[{"type":"bitmap","file":"minecraft:font/nonlatin_european.png","ascent":7,"chars":["\u03b1\u03b2"]}]}"#;
        let mut image = RgbaImage::new(32, 16);
        image.put_pixel(2, 0, image::Rgba([255, 255, 255, 1]));
        image.put_pixel(16 + 15, 0, image::Rgba([255, 255, 255, 255]));
        let font = nonlatin_bitmap_font(definition, image).unwrap();
        assert_eq!(font.cells[&'α'].advance, 3);
        assert_eq!(font.cells[&'β'].advance, 9);
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn korean_native_strings_fit_and_resource_pack_translation_takes_priority() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut assets = MenuAssets::load_with_language(&directory, &[], Some("ko_kr")).unwrap();
        let canvas = crate::menu_draw::Canvas::new(320, 240);
        for key in [
            "minecraft_native.recovery.title",
            "minecraft_native.recovery.message",
            "minecraft_native.recovery.backup",
            "minecraft_native.recovery.working",
            "minecraft_native.unsaved.pause_warning",
            "minecraft_native.unsaved.world_warning",
            "minecraft_native.save.retry",
            "minecraft_native.save.unavailable",
            "minecraft_native.save.discard",
            "minecraft_native.save.confirm_discard",
            "minecraft_native.save.discard_warning",
            "minecraft_native.save.failed",
            "minecraft_native.save.close_inventory",
        ] {
            assets.language.remove(key);
            let text = assets.translate(key, "fallback");
            assert_ne!(text, "fallback");
            assert!(
                canvas.text_width(Some(&assets), text) <= 320,
                "{key}: {text}"
            );
            for c in text
                .chars()
                .filter(|c| ('\u{ac00}'..='\u{d7a3}').contains(c))
            {
                assert!(assets.unicode.contains_key(&c), "missing glyph {c}");
            }
        }
        assert_eq!(
            assets.translate("gui.toTitle", "fallback"),
            "타이틀 화면으로 돌아가기"
        );
        for key in [
            "minecraft_native.recovery.title",
            "minecraft_native.unsaved.pause_warning",
            "minecraft_native.unsaved.world_warning",
        ] {
            assets.language.insert(key.into(), "pack override".into());
            assert_eq!(assets.translate(key, "fallback"), "pack override");
        }
        assets.locale = "en_us".into();
        for key in [
            "minecraft_native.recovery.message",
            "minecraft_native.unsaved.pause_warning",
            "minecraft_native.unsaved.world_warning",
        ] {
            assets.language.remove(key);
            assert_eq!(assets.translate(key, "fallback"), "fallback");
        }
    }

    #[test]
    fn panorama_faces_must_be_six_equally_sized_squares() {
        let square = RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
        let mut faces = vec![square; 6];
        assert!(validate_panorama_faces(&faces).is_ok());
        assert!(validate_panorama_faces(&faces[..5]).is_err());
        faces[4] = RgbaImage::new(8, 7);
        assert!(validate_panorama_faces(&faces).is_err());
        faces[4] = RgbaImage::new(4, 4);
        assert!(validate_panorama_faces(&faces).is_err());
        assert!(validate_panorama_faces(&vec![RgbaImage::new(0, 0); 6]).is_err());
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn panorama_faces_follow_the_resource_pack_and_validate_dimensions() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir().unwrap();
        let background = temp
            .path()
            .join("assets/minecraft/textures/gui/title/background");
        std::fs::create_dir_all(&background).unwrap();
        for face in 0..6 {
            RgbaImage::from_pixel(8, 8, image::Rgba([face * 30, 90, 140, 255]))
                .save(background.join(format!("panorama_{face}.png")))
                .unwrap();
        }
        let assets = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        for face in 0..6 {
            assert_eq!(
                assets.panorama[face].get_pixel(0, 0).0,
                [face as u8 * 30, 90, 140, 255]
            );
        }
        std::fs::remove_file(background.join("panorama_3.png")).unwrap();
        let error = match MenuAssets::load(&directory, &[temp.path().to_path_buf()]) {
            Ok(_) => panic!("mismatched panorama faces were accepted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("same size"), "{error:#}");
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn panorama_overlay_follows_the_selected_resource_pack() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir().unwrap();
        let background = temp
            .path()
            .join("assets/minecraft/textures/gui/title/background");
        std::fs::create_dir_all(&background).unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([23, 67, 109, 127]))
            .save(background.join("panorama_overlay.png"))
            .unwrap();
        let assets = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        assert_eq!(assets.panorama_overlay.dimensions(), (2, 2));
        assert_eq!(
            assets.panorama_overlay.get_pixel(0, 0).0,
            [23, 67, 109, 127]
        );
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn enchanted_glint_uses_resource_pack_texture_and_filter_metadata() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let vanilla = MenuAssets::load(&directory, &[]).unwrap();
        assert!(vanilla.item_glint_blur);
        assert!(!vanilla.item_glint_clamp);
        let temp = tempfile::tempdir().unwrap();
        let textures = temp.path().join("assets/minecraft/textures/misc");
        std::fs::create_dir_all(&textures).unwrap();
        let image = textures.join("enchanted_glint_item.png");
        RgbaImage::from_pixel(4, 4, image::Rgba([23, 67, 109, 255]))
            .save(&image)
            .unwrap();
        let packed = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        assert_eq!(packed.item_glint.get_pixel(0, 0).0, [23, 67, 109, 255]);
        assert!(!packed.item_glint_blur && !packed.item_glint_clamp);
        std::fs::write(
            textures.join("enchanted_glint_item.png.mcmeta"),
            br#"{"texture":{"blur":true,"clamp":true}}"#,
        )
        .unwrap();
        let packed = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        assert!(packed.item_glint_blur && packed.item_glint_clamp);
    }

    #[test]
    fn gui_sprite_metadata_supports_tiled_and_nine_slice_pack_overrides() {
        let vanilla =
            br#"{"gui":{"scaling":{"type":"nine_slice","width":32,"height":32,"border":4}}}"#;
        assert_eq!(
            GuiSpriteScaling::from_metadata(Some(vanilla)),
            GuiSpriteScaling::NineSlice {
                width: 32,
                height: 32,
                border: [4; 4],
                stretch_inner: false,
            }
        );
        let asymmetric = br#"{"gui":{"scaling":{"type":"nine_slice","width":8,"height":9,"border":{"left":1,"top":2,"right":3,"bottom":4},"stretch_inner":true}}}"#;
        assert_eq!(
            GuiSpriteScaling::from_metadata(Some(asymmetric)),
            GuiSpriteScaling::NineSlice {
                width: 8,
                height: 9,
                border: [1, 2, 3, 4],
                stretch_inner: true,
            }
        );
        let tile = br#"{"gui":{"scaling":{"type":"tile","width":8,"height":12}}}"#;
        assert_eq!(
            GuiSpriteScaling::from_metadata(Some(tile)),
            GuiSpriteScaling::Tile {
                width: 8,
                height: 12
            }
        );
        let invalid =
            br#"{"gui":{"scaling":{"type":"nine_slice","width":8,"height":8,"border":4}}}"#;
        assert_eq!(
            GuiSpriteScaling::from_metadata(Some(invalid)),
            GuiSpriteScaling::Stretch
        );
        assert_eq!(
            GuiSpriteScaling::from_metadata(None),
            GuiSpriteScaling::Stretch
        );
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn recipe_overlay_uses_metadata_from_the_selected_resource_pack() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir().unwrap();
        let sprites = temp
            .path()
            .join("assets/minecraft/textures/gui/sprites/recipe_book");
        std::fs::create_dir_all(&sprites).unwrap();
        let image = sprites.join("overlay_recipe.png");
        RgbaImage::from_pixel(8, 8, image::Rgba([17, 85, 170, 255]))
            .save(&image)
            .unwrap();
        let metadata = sprites.join("overlay_recipe.png.mcmeta");
        std::fs::write(
            &metadata,
            br#"{"gui":{"scaling":{"type":"nine_slice","width":8,"height":8,"border":1}}}"#,
        )
        .unwrap();
        RgbaImage::from_pixel(8, 8, image::Rgba([100, 120, 140, 255]))
            .save(sprites.join("crafting_overlay.png"))
            .unwrap();
        std::fs::write(
            sprites.join("crafting_overlay.png.mcmeta"),
            br#"{"gui":{"scaling":{"type":"tile","width":8,"height":8}}}"#,
        )
        .unwrap();
        let assets = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        assert_eq!(
            assets.recipe_book.overlay_panel.image.get_pixel(0, 0).0,
            [17, 85, 170, 255]
        );
        assert_eq!(
            assets.recipe_book.overlay_panel.scaling,
            GuiSpriteScaling::NineSlice {
                width: 8,
                height: 8,
                border: [1; 4],
                stretch_inner: false,
            }
        );
        assert_eq!(
            assets.recipe_book.overlay_craftable.scaling,
            GuiSpriteScaling::Tile {
                width: 8,
                height: 8
            }
        );
        std::fs::remove_file(metadata).unwrap();
        let assets = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        assert_eq!(
            assets.recipe_book.overlay_panel.scaling,
            GuiSpriteScaling::Stretch,
            "a replacement image must not inherit metadata from the vanilla image"
        );
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn world_entity_textures_follow_the_selected_resource_pack() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir().unwrap();
        let textures = temp.path().join("assets/minecraft/textures/block");
        std::fs::create_dir_all(&textures).unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([20, 80, 120, 255]))
            .save(textures.join("oak_log.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([130, 70, 30, 255]))
            .save(textures.join("oak_log_top.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([44, 66, 88, 255]))
            .save(textures.join("coarse_dirt.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([71, 92, 113, 255]))
            .save(textures.join("hanging_roots.png"))
            .unwrap();
        RgbaImage::from_pixel(16, 16, image::Rgba([9, 33, 77, 255]))
            .save(textures.join("diamond_ore.png"))
            .unwrap();
        let orb_textures = temp
            .path()
            .join("assets/minecraft/textures/entity/experience");
        std::fs::create_dir_all(&orb_textures).unwrap();
        RgbaImage::from_pixel(64, 64, image::Rgba([9, 123, 45, 255]))
            .save(orb_textures.join("experience_orb.png"))
            .unwrap();
        let assets = MenuAssets::load(&directory, &[temp.path().to_path_buf()]).unwrap();
        let oak = native_core::wood::Wood::from_id("minecraft:oak_log").unwrap();
        let index = oak.texture_index() as usize;
        assert_eq!(
            assets.wood_textures[index].get_pixel(0, 0).0,
            [20, 80, 120, 255]
        );
        assert_eq!(
            assets.wood_textures[index + 1].get_pixel(0, 0).0,
            [130, 70, 30, 255]
        );
        assert_eq!(assets.soil_textures[0].get_pixel(0, 0).0, [44, 66, 88, 255]);
        assert_eq!(
            assets.soil_textures[native_resources::DEMO_SOIL_TEXTURES.len()]
                .get_pixel(0, 0)
                .0,
            [71, 92, 113, 255]
        );
        assert_eq!(assets.experience_orb.get_pixel(0, 0).0, [9, 123, 45, 255]);
        let diamond = native_core::ore::Ore::Diamond;
        assert_eq!(
            assets.soil_textures
                [native_resources::DEMO_SOIL_TEXTURES.len() + 1 + diamond.index() as usize]
                .get_pixel(0, 0)
                .0,
            [9, 33, 77, 255]
        );
    }

    #[test]
    fn reads_unicode_glyphs_from_the_launcher_font_archive() {
        use std::io::Write;
        let output = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(output);
        zip.start_file("font.hex", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            b"AC00:0000000000043F8400840084008400870104010402040C043004000400040004\ninvalid\n",
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let font = parse_unicode_font(&bytes, &[]).unwrap();
        assert_eq!(font[&'\u{ac00}'].bits, 16);
        assert_eq!(font[&'\u{ac00}'].rows[2], 4);
        assert_eq!(font[&'\u{ac00}'].rows[3], 0x3f84);
    }

    #[test]
    fn unicode_glyph_bounds_use_visible_columns_and_overrides() {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("font.hex", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            "0041:{}\n0042:{}\nAC00:{}\n",
            "18".repeat(16),
            "00".repeat(16),
            "0001".repeat(16)
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let overrides = unicode_overrides(
            &serde_json::json!({"size_overrides": [{"from":"가","to":"힣","left":1,"right":15}]}),
        );
        let font = parse_unicode_font(&bytes, &overrides).unwrap();
        assert_eq!((font[&'A'].left, font[&'A'].right), (3, 4));
        assert_eq!((font[&'B'].left, font[&'B'].right), (0, 8));
        assert_eq!((font[&'가'].left, font[&'가'].right), (1, 15));
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn unicode_provider_uses_resource_pack_definitions_and_order() -> Result<()> {
        use std::io::Write;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let folder = root.join("assets/minecraft/font");
        fs::create_dir_all(folder.join("include"))?;
        fs::write(
            root.join("pack.mcmeta"),
            br#"{"pack":{"description":"font test","min_format":1,"max_format":9999}}"#,
        )?;
        fs::write(folder.join("include/unifont.json"), br#"{"providers":[{"type":"minecraft:unihex","hex_file":"minecraft:font/first.zip","size_overrides":[{"from":"\uAC00","to":"\uD7AF","left":1,"right":15}],"filter":{"jp":false}},{"type":"unihex","hex_file":"minecraft:font/second.zip"}]}"#)?;
        for (name, row) in [("first.zip", "0004"), ("second.zip", "FFFF")] {
            let mut zip = zip::ZipWriter::new(fs::File::create(folder.join(name))?);
            zip.start_file("font.hex", zip::write::SimpleFileOptions::default())?;
            writeln!(zip, "D55C:{}", row.repeat(16))?;
            writeln!(zip, "0041:{}", "18".repeat(16))?;
            zip.finish()?;
        }
        let assets = MenuAssets::load_with_font(
            &game,
            &[root.to_path_buf()],
            None,
            FontOptions {
                uniform: false,
                japanese: false,
            },
        )?;
        let glyph = &assets.unicode[&'한'];
        assert_eq!(glyph.rows[0], 4);
        assert_eq!((glyph.left, glyph.right), (1, 15));
        assert!(assets.unicode.contains_key(&'A'));
        let mut canvas = crate::menu_draw::Canvas::new(16, 10);
        assert_eq!(canvas.text_width(Some(&assets), "한"), 8);
        canvas.text_without_shadow(Some(&assets), 0, 0, "한", [255, 255, 255]);
        assert!(canvas.pixels.iter().any(|pixel| *pixel != 0));
        Ok(())
    }

    #[test]
    #[ignore = "requires Minecraft 26.3 and a Java 25 JDK"]
    fn unicode_glyph_metrics_match_installed_java() -> Result<()> {
        use std::process::Command;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let index = AssetIndex::load(&game)?;
        let definition = index.read(&game, "minecraft/font/include/unifont.json")?;
        let json: Value = serde_json::from_slice(&definition)?;
        let bytes = index.read(&game, "minecraft/font/unifont.zip")?;
        let font = parse_unicode_font(&bytes, &unicode_overrides(&json["providers"][1]))?;
        let version = game.join("versions/26.3");
        let manifest: Value = serde_json::from_slice(&fs::read(version.join("26.3.json"))?)?;
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("UnihexMetricsOracle.java");
        fs::write(
            &source,
            include_str!("../tests/java/UnihexMetricsOracle.java"),
        )?;
        let definition_path = temp.path().join("definition.json");
        let zip_path = temp.path().join("font.zip");
        fs::write(&definition_path, definition)?;
        fs::write(&zip_path, bytes)?;
        let mut classpath = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    classpath.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(classpath)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        ensure!(
            compiled.status.success(),
            "Java oracle compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let result = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg("UnihexMetricsOracle")
            .arg(&definition_path)
            .arg(&zip_path)
            .arg("1")
            .output()?;
        ensure!(
            result.status.success(),
            "Java oracle failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output = String::from_utf8(result.stdout)?;
        let mut checked = 0;
        for line in output.lines() {
            let values: Vec<_> = line.split('\t').collect();
            if values.len() != 4 {
                continue;
            }
            let ch =
                char::from_u32(u32::from_str_radix(values[0], 16)?).context("invalid codepoint")?;
            let glyph = font.get(&ch).with_context(|| format!("missing {ch:?}"))?;
            let expected = (
                values[1].parse::<u32>()?,
                values[2].parse::<u32>()?,
                values[3].parse::<u32>()?,
            );
            assert_eq!(
                (
                    glyph.left,
                    glyph.right,
                    (glyph.right - glyph.left + 1) / 2 + 1
                ),
                expected,
                "{ch:?}"
            );
            checked += 1;
        }
        ensure!(checked > 60_000, "Java font oracle returned too few glyphs");
        assert_eq!(checked, font.len());
        let jp_bytes = index.read(&game, "minecraft/font/unifont_jp.zip")?;
        let jp_font = parse_unicode_font(&jp_bytes, &unicode_overrides(&json["providers"][0]))?;
        let jp_path = temp.path().join("jp.zip");
        fs::write(&jp_path, jp_bytes)?;
        let result = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg("UnihexMetricsOracle")
            .arg(&definition_path)
            .arg(&jp_path)
            .arg("0")
            .output()?;
        ensure!(
            result.status.success(),
            "Java Japanese font oracle failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut stack = ResourceStack::open(&game)?;
        let combined = load_unicode_fonts(
            &mut stack,
            &index,
            &game,
            FontOptions {
                uniform: false,
                japanese: true,
            },
        )?;
        let mut checked_jp = 0;
        let mut changed = 0;
        for line in String::from_utf8(result.stdout)?.lines() {
            let values: Vec<_> = line.split('\t').collect();
            if values.len() != 4 {
                continue;
            }
            let ch =
                char::from_u32(u32::from_str_radix(values[0], 16)?).context("invalid codepoint")?;
            let glyph = combined
                .get(&ch)
                .with_context(|| format!("missing Japanese glyph {ch:?}"))?;
            let jp = jp_font
                .get(&ch)
                .with_context(|| format!("missing Japanese source glyph {ch:?}"))?;
            assert_eq!(
                (
                    glyph.left,
                    glyph.right,
                    (glyph.right - glyph.left + 1) / 2 + 1
                ),
                (values[1].parse()?, values[2].parse()?, values[3].parse()?),
                "{ch:?}"
            );
            assert_eq!(glyph.rows, jp.rows, "Japanese provider priority for {ch:?}");
            if font.get(&ch).is_some_and(|base| base.rows != jp.rows) {
                changed += 1;
            }
            checked_jp += 1;
        }
        ensure!(
            checked_jp > 1000 && changed > 1000,
            "Japanese provider comparison was incomplete"
        );
        assert_eq!(checked_jp, jp_font.len());
        Ok(())
    }
}
