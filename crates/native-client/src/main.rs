#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accessibility_ui;
mod action_bar;
mod ambient_bubbles;
mod attack_hud;
mod attribute_tooltip;
mod audio;
mod banner_item;
mod blur_ui;
mod breaking_render;
mod bubble_particles;
mod chat_hud;
mod chat_input;
mod chest_model;
mod chunk_stream;
mod clipboard;
mod clock_motion;
mod compass_motion;
mod consume_particle_render;
mod consume_particles;
mod creation_packs;
mod death_ui;
mod enchantment_tooltip;
mod end_sky;
mod equipment_visual;
mod experience_hud;
mod file_open;
mod fire_overlay;
mod first_person;
mod fluid_mesh;
mod focus_pause;
mod font_ui;
mod fov_ui;
mod frame_pacer;
mod fresh_generation;
mod game_rules_ui;
mod game_ui;
mod generated_item;
#[cfg(all(test, target_os = "windows"))]
mod generated_save_integration_tests;
mod generation_pipeline;
mod generation_staging;
mod generation_worker;
mod ground_items;
mod gui_gpu;
mod held_items;
mod item_gui;
mod item_render;
mod item_tooltip;
mod language_ui;
mod launch_options;
mod menu;
mod menu_assets;
mod menu_draw;
mod menu_gpu_worker;
mod menu_renderer;
mod menu_settings;
mod menu_software_worker;
mod mesh;
mod mesh_worker;
mod moon_phase;
mod mouse_look;
mod mouse_scroll;
mod mouse_ui;
mod orb_render;
mod pack_icon;
mod pack_metadata;
mod pack_search;
mod particle_sprites;
mod play_save;
mod player_inventory;
mod player_preview;
mod player_skin;
mod potion_tooltip;
mod preview;
mod preview_app;
mod preview_lighting;
mod rain_fog;
mod recipe_book_ui;
mod renderer;
mod saved_full_stream;
mod saved_holder_runtime;
mod saved_ticking_worker;
mod screen_blur;
mod screenshot;
mod sky_background;
mod sky_weather;
mod smoke_particles;
mod soul_particles;
mod sound_ui;
mod star_geometry;
mod star_render;
mod status_effect_ui;
mod sun_render;
mod sunrise_render;
mod surface_particles;
mod survival_hud;
mod text_component;
mod third_person;
mod toggle_key;
mod tooltip;
mod video_ui;
mod visual_look;
mod water_entry_particles;
mod water_overlay;
#[cfg(test)]
mod weather_column_tests;
mod weather_gpu;
mod weather_render;
#[cfg(all(test, target_os = "windows"))]
mod window_test;
mod world_banner;
mod world_creation;
mod world_save;

#[cfg(test)]
use std::collections::BTreeSet;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use glam::{DVec3, IVec3, Vec3};
use native_persistence::nbt::{NamedTag, Tag};
use native_persistence::world::{ChunkArea, ChunkPos, DimensionId, WorldReader};
use native_resources::transforms::{BlockTransformers, ToolKind};
use native_resources::{TextureAtlas, packs::ResourceStack, recipes::CraftingRecipes};
#[cfg(debug_assertions)]
use native_resources::{
    default_minecraft_dir, geometry, load_atlas_with_packs, models, sprites::SpriteAtlas,
};
use native_session::{
    GameSession, LocalSession, PlayerCommand, PlayerState,
    inventory::{ClickButton, InventoryPointerEvent},
    loaded::{BuildBounds, LoadedSession},
};
#[cfg(debug_assertions)]
use std::ffi::OsStr;
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    platform::run_on_demand::EventLoopExtRunOnDemand,
    window::{CursorGrabMode, Window, WindowId},
};

use crate::renderer::Renderer;
use crate::{
    game_ui::{GameUi, PauseAction, hotbar_key, inventory_swap_key},
    menu_assets::MenuAssets,
    recipe_book_ui::BookAction,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("Minecraft Native: {error:#}");
        #[cfg(not(debug_assertions))]
        rfd::MessageDialog::new()
            .set_title("Minecraft")
            .set_description(format!("{error:#}"))
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    #[cfg(debug_assertions)]
    if std::env::args_os().nth(1).is_some() {
        return run_cli();
    }
    #[cfg(not(debug_assertions))]
    let options = launch_options::LaunchOptions::parse(std::env::args_os().skip(1))?;
    #[cfg(debug_assertions)]
    let options = launch_options::LaunchOptions::default();
    menu::run(options)
}

#[cfg(debug_assertions)]
fn run_cli() -> Result<()> {
    let mut minecraft_dir: Option<PathBuf> = None;
    let mut check_install = false;
    let mut smoke_test = false;
    let mut inspect_world: Option<PathBuf> = None;
    let mut view_world: Option<PathBuf> = None;
    let mut play_world: Option<PathBuf> = None;
    let mut inspect_chunk: Option<(i32, i32)> = None;
    let mut inspect_dimension: Option<String> = None;
    let mut inspect_radius: Option<u32> = None;
    let mut inspect_model: Option<String> = None;
    let mut inspect_blockstate: Option<String> = None;
    let mut block_report: Option<PathBuf> = None;
    let mut properties = BTreeMap::new();
    let mut resource_packs = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == OsStr::new("--minecraft-dir") {
            minecraft_dir = Some(
                args.next()
                    .context("--minecraft-dir requires a path")?
                    .into(),
            );
        } else if arg == OsStr::new("--check-install") {
            check_install = true;
        } else if arg == OsStr::new("--smoke-test") {
            smoke_test = true;
        } else if arg == OsStr::new("--resource-pack") {
            resource_packs
                .push(PathBuf::from(args.next().context(
                    "--resource-pack requires a directory or ZIP path",
                )?));
        } else if arg == OsStr::new("--block-report") {
            block_report = Some(
                args.next()
                    .context("--block-report requires a directory")?
                    .into(),
            );
        } else if arg == OsStr::new("--inspect-model") {
            let id = args
                .next()
                .context("--inspect-model requires a model identifier")?;
            inspect_model = Some(
                id.into_string()
                    .map_err(|_| anyhow::anyhow!("model identifier must be UTF-8"))?,
            );
        } else if arg == OsStr::new("--inspect-blockstate") {
            inspect_blockstate = Some(
                args.next()
                    .context("--inspect-blockstate requires a block identifier")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("block identifier must be UTF-8"))?,
            );
        } else if arg == OsStr::new("--property") {
            let property = args
                .next()
                .context("--property requires NAME=VALUE")?
                .into_string()
                .map_err(|_| anyhow::anyhow!("property must be UTF-8"))?;
            let (name, value) = property
                .split_once('=')
                .context("--property requires NAME=VALUE")?;
            if name.is_empty() || value.is_empty() || value.contains('=') {
                bail!("--property requires a nonempty NAME and VALUE");
            }
            if properties
                .insert(name.to_owned(), value.to_owned())
                .is_some()
            {
                bail!("duplicate property {name}");
            }
        } else if arg == OsStr::new("--inspect-world") {
            inspect_world = Some(
                args.next()
                    .context("--inspect-world requires a world directory")?
                    .into(),
            );
        } else if arg == OsStr::new("--view-world") {
            view_world = Some(
                args.next()
                    .context("--view-world requires a world directory")?
                    .into(),
            );
        } else if arg == OsStr::new("--play-world") {
            play_world = Some(
                args.next()
                    .context("--play-world requires a world directory")?
                    .into(),
            );
        } else if arg == OsStr::new("--chunk") {
            let x = args
                .next()
                .context("--chunk requires X and Z coordinates")?;
            let z = args
                .next()
                .context("--chunk requires X and Z coordinates")?;
            inspect_chunk = Some((
                x.to_str()
                    .context("chunk X must be an integer")?
                    .parse()
                    .context("chunk X must be a 32-bit integer")?,
                z.to_str()
                    .context("chunk Z must be an integer")?
                    .parse()
                    .context("chunk Z must be a 32-bit integer")?,
            ));
        } else if arg == OsStr::new("--dimension") {
            let id = args
                .next()
                .context("--dimension requires a namespaced identifier")?;
            inspect_dimension = Some(
                id.into_string()
                    .map_err(|_| anyhow::anyhow!("dimension identifier must be UTF-8"))?,
            );
        } else if arg == OsStr::new("--radius") {
            let radius = args
                .next()
                .context("--radius requires a nonnegative chunk radius")?;
            inspect_radius = Some(
                radius
                    .to_str()
                    .context("radius must be an integer")?
                    .parse()
                    .context("radius must be a nonnegative integer")?,
            );
        } else if arg == OsStr::new("--help") || arg == OsStr::new("-h") {
            println!(
                "Minecraft Native demo\n\nUsage: native-client [--minecraft-dir PATH] [--resource-pack PATH] [--check-install] [--smoke-test]\n       native-client [--minecraft-dir PATH] [--resource-pack PATH] --inspect-model ID\n       native-client [--minecraft-dir PATH] [--resource-pack PATH] --inspect-blockstate ID [--property NAME=VALUE]...\n       native-client --inspect-world PATH [--dimension ID] [--chunk X Z [--radius N]]\n       native-client [--minecraft-dir PATH] [--resource-pack PATH] (--view-world | --play-world) PATH [--block-report DIR] [--dimension ID] [--chunk X Z] [--radius N] [--smoke-test]\n\nWorld play is experimental and never saves. Demo: WASD, mouse, Space, Ctrl or double-tap W to sprint, Shift to sneak, left/right click, 1-9; Escape releases mouse."
            );
            return Ok(());
        } else {
            bail!("unknown argument: {} (use --help)", arg.to_string_lossy());
        }
    }
    if view_world.is_some() && play_world.is_some() {
        bail!("--view-world and --play-world cannot be combined");
    }
    let play = play_world.is_some();
    if let Some(world_dir) = play_world.or(view_world) {
        if inspect_world.is_some()
            || check_install
            || inspect_model.is_some()
            || inspect_blockstate.is_some()
            || !properties.is_empty()
        {
            bail!(
                "world viewing or play cannot be combined with inspection or installation checks"
            );
        }
        let minecraft_dir = match minecraft_dir {
            Some(path) => path,
            None => default_minecraft_dir()?,
        };
        let mut event_loop = EventLoop::new().context("cannot create the Windows event loop")?;
        return view_existing_world(
            &mut event_loop,
            &world_dir,
            &minecraft_dir,
            &resource_packs,
            ViewOptions {
                dimension: inspect_dimension.as_deref(),
                chunk: inspect_chunk,
                radius: inspect_radius.unwrap_or(1),
                smoke_test,
                block_report: block_report.as_deref(),
                play,
                video: menu_settings::VideoSettings::default(),
            },
            None,
        )
        .map(|_| ());
    }
    if block_report.is_some() {
        bail!("--block-report requires --view-world or --play-world");
    }
    if let Some(world_dir) = inspect_world {
        if check_install
            || smoke_test
            || minecraft_dir.is_some()
            || inspect_model.is_some()
            || inspect_blockstate.is_some()
            || !properties.is_empty()
            || !resource_packs.is_empty()
        {
            bail!("--inspect-world cannot be combined with graphics or installation options");
        }
        if inspect_radius.is_some() && inspect_chunk.is_none() {
            bail!("--radius requires --chunk");
        }
        let dimension = DimensionId::parse(
            inspect_dimension
                .as_deref()
                .unwrap_or("minecraft:overworld"),
        )?;
        return inspect(
            &world_dir,
            dimension,
            inspect_chunk,
            inspect_radius.unwrap_or(0),
        );
    }
    if inspect_chunk.is_some() || inspect_dimension.is_some() || inspect_radius.is_some() {
        bail!(
            "--chunk, --dimension and --radius require --inspect-world, --view-world or --play-world"
        );
    }
    if !properties.is_empty() && inspect_blockstate.is_none() {
        bail!("--property requires --inspect-blockstate");
    }
    let minecraft_dir = match minecraft_dir {
        Some(path) => path,
        None => default_minecraft_dir()?,
    };
    if let Some(id) = inspect_model {
        if check_install || smoke_test || inspect_blockstate.is_some() {
            bail!("--inspect-model cannot be combined with graphics or installation checks");
        }
        let mut sources = ResourceStack::open(&minecraft_dir)?;
        for path in &resource_packs {
            sources.push_pack(path)?;
        }
        let model = models::resolve_model(&mut sources, &id)?;
        let elements = model
            .fields
            .get("elements")
            .and_then(|value| value.as_array())
            .map_or(0, Vec::len);
        let textures = model
            .fields
            .get("textures")
            .and_then(|value| value.as_object())
            .map_or(0, |value| value.len());
        println!(
            "Model {id}: {elements} elements, {textures} texture references after inheritance"
        );
        return Ok(());
    }
    if let Some(id) = inspect_blockstate {
        if check_install || smoke_test {
            bail!("--inspect-blockstate cannot be combined with graphics or installation checks");
        }
        let mut sources = ResourceStack::open(&minecraft_dir)?;
        for path in &resource_packs {
            sources.push_pack(path)?;
        }
        let groups = geometry::bake_blockstate(&mut sources, &id, &properties)?.groups;
        let variants: usize = groups.iter().map(Vec::len).sum();
        let quads: usize = groups
            .iter()
            .flatten()
            .map(|model| model.model.quads.len())
            .sum();
        let textures: Vec<_> = groups
            .iter()
            .flatten()
            .flat_map(|model| &model.model.quads)
            .map(|quad| quad.texture.sprite.clone())
            .collect();
        if textures.is_empty() {
            println!(
                "Blockstate {id}: {} model groups, {variants} variants, {quads} quads, no textures",
                groups.len()
            );
        } else {
            let atlas = SpriteAtlas::build(&mut sources, textures, 4096)?;
            println!(
                "Blockstate {id}: {} model groups, {variants} variants, {quads} quads; atlas {}x{}",
                groups.len(),
                atlas.texture.width,
                atlas.texture.height
            );
        }
        return Ok(());
    }
    let atlas = load_atlas_with_packs(&minecraft_dir, &resource_packs)?;
    if check_install {
        println!(
            "Minecraft 26.3 verified: {} (atlas {}x{})",
            minecraft_dir.display(),
            atlas.width,
            atlas.height
        );
        return Ok(());
    }
    let mut event_loop = EventLoop::new().context("cannot create the Windows event loop")?;
    let mut resources = ResourceStack::open(&minecraft_dir)?;
    let tools = load_tool_transformers(&mut resources)?;
    let loot = load_block_loot(&mut resources, &tools)?;
    let enchantments = native_resources::enchantments::OxygenEnchantments::load(&mut resources)?;
    run_demo(
        &mut event_loop,
        atlas,
        smoke_test,
        None,
        SessionContent {
            tools: tools.map(Some),
            loot: Some(Arc::new(loot)),
            enchantments: Some(Arc::new(enchantments)),
            demo_time: clock_motion::DemoTime::load(&mut resources)
                .ok()
                .map(Arc::new),
            ..Default::default()
        },
        menu_settings::VideoSettings::default(),
        None,
        false,
        None,
    )
    .map(|_| ())
}

#[derive(Default)]
struct SessionContent {
    recipes: Option<Arc<CraftingRecipes>>,
    loot: Option<Arc<native_resources::loot::BlockLootTables>>,
    enchantments: Option<Arc<native_resources::enchantments::OxygenEnchantments>>,
    tools: [Option<Arc<BlockTransformers>>; 3],
    demo_time: Option<Arc<clock_motion::DemoTime>>,
}

fn load_tool_transformers(resources: &mut ResourceStack) -> Result<[Arc<BlockTransformers>; 3]> {
    Ok([
        Arc::new(BlockTransformers::load_for(resources, ToolKind::Axe)?),
        Arc::new(BlockTransformers::load_for(resources, ToolKind::Shovel)?),
        Arc::new(BlockTransformers::load_for(resources, ToolKind::Hoe)?),
    ])
}

fn load_block_loot(
    resources: &mut ResourceStack,
    tools: &[Arc<BlockTransformers>; 3],
) -> Result<native_resources::loot::BlockLootTables> {
    let mut loot = native_resources::loot::BlockLootTables::load(resources)?;
    loot.load_interactions(
        resources,
        tools.iter().flat_map(|tool| tool.referenced_loot()),
    )?;
    Ok(loot)
}

enum GameExit {
    ReturnToTitle(menu_settings::VideoSettings, bool, Option<Arc<MenuAssets>>),
    Quit,
}

fn run_demo(
    event_loop: &mut EventLoop<()>,
    atlas: TextureAtlas,
    smoke_test: bool,
    assets: Option<Arc<MenuAssets>>,
    content: SessionContent,
    video: menu_settings::VideoSettings,
    audio: Option<audio::UiAudio>,
    hud_hidden: bool,
    menu_screenshots: Option<std::rc::Rc<screenshot::MenuScreenshots>>,
) -> Result<GameExit> {
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App::new(atlas, smoke_test, assets, content, video);
    app.menu_screenshots = menu_screenshots;
    app.audio = audio.clone();
    if let Some(ui) = &mut app.ui {
        ui.set_audio(audio);
        ui.set_hud_hidden(hud_hidden);
    }
    event_loop
        .run_app_on_demand(&mut app)
        .context("window event loop failed")?;
    if let Some(error) = app.error {
        return Err(error);
    }
    Ok(if app.quit_application {
        GameExit::Quit
    } else {
        GameExit::ReturnToTitle(
            app.video,
            app.ui.as_ref().is_some_and(GameUi::hud_hidden),
            app.ui.as_ref().map(GameUi::menu_assets),
        )
    })
}

struct SavedCamera {
    position: [f64; 3],
    yaw: f32,
    pitch: f32,
    dimension: Option<String>,
}

fn saved_camera(player: &NamedTag) -> Result<Option<SavedCamera>> {
    let Some(position) = native_session::player_data::read_saved_position(player)? else {
        return Ok(None);
    };
    let position = position.to_array();
    let (yaw, pitch) = match player.value.get("Rotation") {
        Some(Tag::List { values, .. }) => match values.as_slice() {
            [Tag::Float(yaw), Tag::Float(pitch)] if yaw.is_finite() && pitch.is_finite() => {
                (*yaw, *pitch)
            }
            _ => bail!("player Rotation must contain two finite floats"),
        },
        None => (0.0, 0.0),
        _ => bail!("player Rotation must be a list"),
    };
    let dimension = match player.value.get("Dimension") {
        Some(Tag::String(value)) => {
            Some(String::from_utf16(&value.0).context("player dimension contains invalid UTF-16")?)
        }
        None => None,
        _ => bail!("player Dimension must be a string"),
    };
    Ok(Some(SavedCamera {
        position,
        yaw,
        pitch,
        dimension,
    }))
}

struct ViewOptions<'a> {
    dimension: Option<&'a str>,
    chunk: Option<(i32, i32)>,
    radius: u32,
    smoke_test: bool,
    block_report: Option<&'a std::path::Path>,
    play: bool,
    video: menu_settings::VideoSettings,
}

struct PreparedPlayWorld {
    scene: preview::PreviewScene,
    session: LoadedSession,
    save_context: std::result::Result<world_save::WorldSaveContext, String>,
    resources: ResourceStack,
    streamer: chunk_stream::ChunkStreamer,
    holder_runtime: Option<saved_holder_runtime::SavedHolderRuntime>,
    smoke_test: bool,
    assets: Option<Arc<MenuAssets>>,
    player_skin: Option<Arc<player_skin::PlayerSkin>>,
    trims: Arc<equipment_visual::TrimRegistry>,
    enchantments: Arc<enchantment_tooltip::Registry>,
    sky_timeline: Option<preview_lighting::SkyTimeline>,
    sky_background: Option<sky_background::SkyBackground>,
    end_sky: Option<end_sky::Texture>,
    sun: Option<sun_render::Texture>,
    moon: Option<sun_render::Texture>,
    video: menu_settings::VideoSettings,
}

enum PreparedWorld {
    Play(Box<PreparedPlayWorld>),
    #[cfg(debug_assertions)]
    Preview {
        scene: preview::PreviewScene,
        camera: preview_app::Camera,
        smoke_test: bool,
        video: menu_settings::VideoSettings,
    },
}

#[cfg(debug_assertions)]
fn view_existing_world(
    event_loop: &mut EventLoop<()>,
    world_dir: &std::path::Path,
    minecraft_dir: &std::path::Path,
    packs: &[PathBuf],
    options: ViewOptions<'_>,
    assets: Option<Arc<MenuAssets>>,
) -> Result<GameExit> {
    let prepared = prepare_existing_world(world_dir, minecraft_dir, packs, options, assets)?;
    run_prepared_world(event_loop, prepared, None, false, None)
}

fn run_prepared_world(
    event_loop: &mut EventLoop<()>,
    prepared: PreparedWorld,
    audio: Option<audio::UiAudio>,
    hud_hidden: bool,
    menu_screenshots: Option<std::rc::Rc<screenshot::MenuScreenshots>>,
) -> Result<GameExit> {
    match prepared {
        PreparedWorld::Play(world) => {
            let PreparedPlayWorld {
                scene,
                session,
                save_context,
                resources,
                streamer,
                holder_runtime,
                smoke_test,
                assets,
                player_skin,
                trims,
                enchantments,
                sky_timeline,
                sky_background,
                end_sky,
                sun,
                moon,
                video,
            } = *world;
            preview_app::run_play(
                event_loop,
                scene,
                session,
                save_context,
                resources,
                streamer,
                holder_runtime,
                smoke_test,
                assets,
                player_skin,
                trims,
                enchantments,
                sky_timeline,
                sky_background,
                end_sky,
                sun,
                moon,
                video,
                audio,
                hud_hidden,
                menu_screenshots,
            )
        }
        #[cfg(debug_assertions)]
        PreparedWorld::Preview {
            scene,
            camera,
            smoke_test,
            video,
        } => preview_app::run(event_loop, scene, camera, smoke_test, video),
    }
}

/// Columns may be selected from any starting offset. Include the two-block
/// entity-collision margin and the fallback origin without loading their full
/// bounding square.
#[cfg(test)]
fn initial_spawn_chunk_positions(
    origin: IVec3,
    candidates: Option<&native_session::world_spawn::WorldSpawnCandidates>,
) -> Result<BTreeSet<ChunkPos>> {
    let mut chunks = BTreeSet::new();
    let mut add_column = |x: i32, z: i32| -> Result<()> {
        let min_x = x
            .checked_sub(2)
            .context("spawn X collision range overflow")?
            .div_euclid(16);
        let max_x = x
            .checked_add(2)
            .context("spawn X collision range overflow")?
            .div_euclid(16);
        let min_z = z
            .checked_sub(2)
            .context("spawn Z collision range overflow")?
            .div_euclid(16);
        let max_z = z
            .checked_add(2)
            .context("spawn Z collision range overflow")?
            .div_euclid(16);
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                chunks.insert(ChunkPos { x, z });
            }
        }
        Ok(())
    };
    add_column(origin.x, origin.z)?;
    if let Some(candidates) = candidates {
        for (x, z) in candidates.possible_columns() {
            add_column(x, z)?;
        }
    }
    Ok(chunks)
}

fn vanilla_world_block_registry(
    resources: &mut ResourceStack,
) -> Result<native_resources::block_registry::GeneratedBlockRegistry> {
    resources
        .vanilla_generated_block_registry()
        .context("cannot load vanilla block state defaults")
}

#[cfg(test)]
fn vanilla_world_block_defaults(
    resources: &mut ResourceStack,
) -> Result<native_resources::block_registry::DefaultProperties> {
    Ok(vanilla_world_block_registry(resources)?.default_states())
}

/// All disk reads and CPU scene preparation are independent of the window
/// event loop; GUI launches run this on a background thread.
fn prepare_existing_world(
    world_dir: &std::path::Path,
    minecraft_dir: &std::path::Path,
    packs: &[PathBuf],
    options: ViewOptions<'_>,
    assets: Option<Arc<MenuAssets>>,
) -> Result<PreparedWorld> {
    prepare_world_with_session(world_dir, minecraft_dir, packs, options, assets, None)
}

/// Reuse the world lock held by publication when entering a newly created
/// world, so another process cannot acquire it between creation and play.
fn prepare_world_with_session(
    world_dir: &std::path::Path,
    minecraft_dir: &std::path::Path,
    packs: &[PathBuf],
    options: ViewOptions<'_>,
    assets: Option<Arc<MenuAssets>>,
    session: Option<native_persistence::save::WorldSessionGuard>,
) -> Result<PreparedWorld> {
    let ViewOptions {
        dimension,
        chunk,
        radius,
        smoke_test,
        block_report,
        play,
        video,
    } = options;
    let initial_dimension = DimensionId::parse(dimension.unwrap_or("minecraft:overworld"))?;
    let mut reader = match session {
        Some(session) => WorldReader::open_with_session(world_dir, initial_dimension, session)?,
        None => WorldReader::open_for_session(world_dir, initial_dimension)?,
    };
    let player_data = match reader.read_player() {
        Ok(player) => player,
        Err(error) if chunk.is_some() => {
            eprintln!("Saved player data could not be read; using the selected chunk: {error:#}");
            None
        }
        Err(error) => return Err(error),
    };
    let mut player = player_data
        .as_ref()
        .map(saved_camera)
        .transpose()?
        .flatten();
    // A world can legitimately have no local player yet. Start in the saved
    // shared-spawn dimension and resolve the actual position after loading its
    // terrain, heightmaps and entities.
    let initial_spawn = if play && chunk.is_none() && player_data.is_none() {
        let spawn = reader.world_spawn().context("cannot read world spawn")?;
        if dimension.is_none() {
            reader.set_dimension(spawn.dimension.clone());
        }
        anyhow::ensure!(
            spawn.dimension == *reader.dimension(),
            "world spawn is in another dimension"
        );
        let border = reader.world_border().context("cannot read world border")?;
        let bounds = native_session::respawn::RespawnBorder::from_saved(border, 0)?;
        let (x, z, _) = native_session::world_spawn::border_adjusted_column(
            IVec3::from_array(spawn.position),
            bounds,
            border.center_x,
            border.center_z,
        )?;
        player = Some(SavedCamera {
            position: [
                f64::from(x) + 0.5,
                f64::from(spawn.position[1]),
                f64::from(z) + 0.5,
            ],
            yaw: spawn.yaw,
            pitch: spawn.pitch,
            dimension: None,
        });
        Some((spawn, border))
    } else {
        None
    };
    if dimension.is_none()
        && let Some(saved) = &player
        && let Some(id) = &saved.dimension
    {
        reader.set_dimension(DimensionId::parse(id)?);
    }
    if chunk.is_none()
        && let Some(saved) = &player
        && let Some(saved_dimension) = &saved.dimension
        && DimensionId::parse(saved_dimension)? != *reader.dimension()
    {
        #[cfg(debug_assertions)]
        bail!("saved player is in {saved_dimension}; pass --chunk X Z to view another dimension");
        #[cfg(not(debug_assertions))]
        bail!("saved player is in another dimension: {saved_dimension}");
    }
    let center = match (chunk, &player) {
        (Some((x, z)), _) => ChunkPos { x, z },
        (None, Some(player)) => ChunkPos {
            x: (player.position[0].floor() as i32).div_euclid(16),
            z: (player.position[2].floor() as i32).div_euclid(16),
        },
        (None, None) => {
            #[cfg(debug_assertions)]
            bail!("world has no saved player position; pass --chunk X Z to select an area");
            #[cfg(not(debug_assertions))]
            bail!("world has no saved player position and cannot yet be opened");
        }
    };
    // Load only the immediate playable area before opening the window; the
    // streamer fills the configured render distance in the background.
    let mut area = if initial_spawn.is_some() {
        ChunkArea {
            center,
            radius: 0,
            chunks: BTreeMap::new(),
            missing: Vec::new(),
        }
    } else {
        reader.read_area(center, if play { radius.min(1) } else { radius })?
    };
    let mut incomplete_count = 0;
    if play {
        let mut incomplete = Vec::new();
        area.chunks.retain(|position, chunk| {
            if chunk.is_full() {
                true
            } else {
                incomplete.push(*position);
                false
            }
        });
        incomplete_count = incomplete.len();
        area.missing.extend(incomplete);
    }
    if area.chunks.is_empty() && initial_spawn.is_none() {
        if incomplete_count > 0 {
            bail!("saved chunks in the selected area have not finished generation");
        }
        bail!("no saved chunks found in the selected area");
    }
    let mut resources = ResourceStack::open(minecraft_dir)?;
    let mut generated_block_registry = None;
    let defaults = if let Some(directory) = block_report {
        let defaults = native_resources::block_registry::load(minecraft_dir, directory)
            .context("cannot load block registry report")?;
        println!("Loaded default states for {} blocks", defaults.len());
        defaults
    } else {
        let registry = vanilla_world_block_registry(&mut resources)?;
        let defaults = registry.default_states();
        generated_block_registry = Some(registry);
        defaults
    };
    let mut world = area.materialize_with_defaults(reader.dimension(), &defaults)?;
    let world_seed = match reader.saved_world_seed() {
        Ok(seed) => {
            world.set_biome_world_seed(seed);
            seed
        }
        Err(error) => {
            eprintln!("Cannot read the world seed for biome colors: {error:#}");
            None
        }
    };
    let origin = IVec3::new(
        center
            .x
            .checked_mul(16)
            .context("chunk X outside supported range")?,
        0,
        center
            .z
            .checked_mul(16)
            .context("chunk Z outside supported range")?,
    );
    let camera = if chunk.is_none() {
        let player = player
            .as_ref()
            .context("world has no saved player position")?;
        preview_app::Camera {
            eye: Vec3::new(
                (player.position[0] - f64::from(origin.x)) as f32,
                (player.position[1] + 1.62) as f32,
                (player.position[2] - f64::from(origin.z)) as f32,
            ),
            yaw: (player.yaw + 180.0).to_radians(),
            pitch: (-player.pitch)
                .to_radians()
                .clamp(-native_session::MAX_PITCH, native_session::MAX_PITCH),
        }
    } else {
        let mut surface = None;
        if let Some(chunk) = world.chunks.get(&native_world::loaded::ChunkPos {
            x: center.x,
            z: center.z,
        }) {
            for (&y, section) in chunk.sections.iter().rev() {
                if let Some(blocks) = &section.blocks {
                    for local_y in (0..16).rev() {
                        let id = blocks[8 + 8 * 16 + local_y * 256];
                        if world.state(id).is_some_and(|state| {
                            !matches!(
                                state.name.as_str(),
                                "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
                            )
                        }) {
                            surface = Some(i32::from(y) * 16 + local_y as i32);
                            break;
                        }
                    }
                }
                if surface.is_some() {
                    break;
                }
            }
        }
        preview_app::Camera {
            eye: Vec3::new(8.5, surface.unwrap_or(72) as f32 + 8.0, 15.5),
            yaw: 0.0,
            pitch: -0.65,
        }
    };
    for pack in packs {
        resources.push_pack(pack)?;
    }
    let saved_packs = reader.data_pack_settings()?;
    let pack_settings = native_resources::datapacks::DataPackSettings {
        enabled: saved_packs.enabled,
        disabled: saved_packs.disabled,
        enabled_features: saved_packs.enabled_features,
    };
    let (world_packs, pack_warnings) = match reader.capture_world_data_packs() {
        Ok(packs) => {
            let warnings =
                resources.configure_snapshot_data(Arc::clone(packs.packs()), &pack_settings)?;
            (Some(packs), warnings)
        }
        Err(error) => {
            // Preserve experimental read-only access when a pack cannot be
            // snapshotted. Live postprocessing remains disabled in that case.
            eprintln!("Cannot capture world data packs: {error:#}");
            (
                None,
                resources.configure_world_data(world_dir, &pack_settings)?,
            )
        }
    };
    let holder_mode = world_packs.is_some() && pack_warnings.is_empty();
    let saved_dimensions = reader
        .saved_dimension_types()
        .context("cannot read saved dimension mappings")?;
    let resolved_dimension_type = preview_lighting::resolve_dimension_type(
        &mut resources,
        reader.dimension(),
        saved_dimensions.as_ref(),
    )
    .context("cannot resolve the world's dimension type")?;
    match resolved_dimension_type {
        Some(preview_lighting::ResolvedDimensionType::Named(name)) => {
            world.dimension_type = Some(name)
        }
        Some(preview_lighting::ResolvedDimensionType::Inline(definition)) => {
            world.inline_dimension_type = Some(definition)
        }
        None => {}
    }
    let inline_dimension: Option<serde_json::Value> = world
        .inline_dimension_type
        .as_ref()
        .map(|value| serde_json::from_str(value))
        .transpose()
        .context("invalid inline dimension type")?;
    if play {
        let profile = match (&world.dimension_type, &world.inline_dimension_type) {
            (_, Some(definition)) => {
                preview_lighting::PreviewLighting::from_json(definition.as_bytes())
            }
            (Some(id), None) => preview_lighting::PreviewLighting::load_type(&mut resources, id),
            (None, None) => {
                preview_lighting::PreviewLighting::load(&mut resources, &world.dimension)
            }
        }
        .context("cannot determine dimension bounds for experimental play")?;
        let (min_y, max_y) = profile
            .build_bounds
            .context("dimension type is missing min_y or height")?;
        let initial_player = PlayerState {
            position: camera.eye - Vec3::Y * native_session::EYE_HEIGHT,
            yaw: camera.yaw,
            pitch: camera.pitch,
            vertical_velocity: 0.0,
            on_ground: false,
            pose: native_session::PlayerPose::Standing,
        };
        let rules = reader
            .fluid_game_rules()
            .context("cannot load world game rules")?;
        let difficulty = reader
            .difficulty_settings()
            .context("cannot load world difficulty")?;
        let mut heightmap_tags = match resources.vanilla_block_ids().and_then(|registry| {
            native_resources::heightmap_tags::HeightmapTags::load(&mut resources, &registry)
        }) {
            Ok(tags) => Some(Arc::new(tags)),
            Err(error) => {
                eprintln!("Spawn heightmaps are unavailable: {error:#}");
                None
            }
        };
        let fast_lava = if let Some(definition) = &inline_dimension {
            Some(
                native_resources::fluid_environment::fast_lava_environment_from_definition(
                    &mut resources,
                    definition,
                ),
            )
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                native_resources::fluid_environment::load_fast_lava_environment(
                    &mut resources,
                    dimension_type,
                )
            })
        }
        .and_then(|result| match result {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!(
                    "Fast lava environment is unavailable; using dimension fallback: {error:#}"
                );
                None
            }
        });
        let water_evaporation = if let Some(definition) = &inline_dimension {
            Some(
                native_resources::fluid_environment::water_evaporation_environment_from_definition(
                    &mut resources,
                    definition,
                ),
            )
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                native_resources::fluid_environment::load_water_evaporation_environment(
                    &mut resources,
                    dimension_type,
                )
            })
        }
        .and_then(|result| match result {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("Water evaporation rules are unavailable: {error:#}");
                None
            }
        });
        let sky_timeline = if let Some(definition) = &inline_dimension {
            Some(preview_lighting::SkyTimeline::from_definition(
                &mut resources,
                definition,
            ))
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                preview_lighting::SkyTimeline::load(&mut resources, dimension_type)
            })
        }
        .and_then(|result| match result {
            Ok(timeline) if timeline.is_animated() => Some(timeline),
            Ok(_) => None,
            Err(error) => {
                eprintln!("Sky light timeline unavailable: {error:#}");
                None
            }
        });
        let gameplay_sky_level = if let Some(definition) = &inline_dimension {
            Some(native_resources::sky_light::SkyLevel::from_definition(
                &mut resources,
                definition,
            ))
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                native_resources::sky_light::SkyLevel::load(&mut resources, dimension_type)
            })
        }
        .and_then(|result| match result {
            Ok(level) => Some(Arc::new(level)),
            Err(error) => {
                eprintln!("Gameplay sky light is unavailable: {error:#}");
                None
            }
        });
        let mut sky_background = if let Some(definition) = &inline_dimension {
            Some(sky_background::SkyBackground::from_definition(
                &mut resources,
                definition,
                min_y,
                max_y,
            ))
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                sky_background::SkyBackground::load(&mut resources, dimension_type, min_y, max_y)
            })
        }
        .and_then(|result| match result {
            Ok(background) => background,
            Err(error) => {
                eprintln!("Sky background is unavailable: {error:#}");
                None
            }
        });
        if let Some(background) = &mut sky_background {
            let flat = reader
                .saved_dimension_generators()
                .and_then(|saved| preview_lighting::is_flat_world(&mut resources, saved.as_ref()));
            match flat {
                Ok(value) => background.set_flat_world(value),
                Err(error) => eprintln!("World generator for fog is unavailable: {error:#}"),
            }
        }
        let end_sky = if sky_background
            .as_ref()
            .is_some_and(sky_background::SkyBackground::has_end_sky)
        {
            match end_sky::Texture::load(&mut resources) {
                Ok(texture) => Some(texture),
                Err(error) => {
                    eprintln!("End sky texture is unavailable: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        let sun = if sky_background
            .as_ref()
            .is_some_and(sky_background::SkyBackground::has_overworld_sky)
        {
            match sun_render::Texture::load(&mut resources) {
                Ok(texture) => Some(texture),
                Err(error) => {
                    eprintln!("Sun texture is unavailable: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        let moon = if sky_background
            .as_ref()
            .is_some_and(sky_background::SkyBackground::has_overworld_sky)
        {
            match sun_render::Texture::load_moon(&mut resources) {
                Ok(texture) => Some(texture),
                Err(error) => {
                    eprintln!("Moon textures are unavailable: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        let default_clock = if let Some(definition) = &inline_dimension {
            Some((
                "[unregistered]",
                native_resources::world_clock::dimension_default_clock_from_definition(definition),
            ))
        } else {
            world.dimension_type.as_deref().map(|dimension_type| {
                (
                    dimension_type,
                    native_resources::world_clock::dimension_default_clock(
                        &mut resources,
                        dimension_type,
                    ),
                )
            })
        }
        .and_then(|(dimension_type, result)| match result {
            Ok(clock) => {
                let clock = clock.map(|id| native_persistence::world::DimensionId {
                    namespace: id.namespace,
                    path: id.path,
                });
                Some((Arc::<str>::from(dimension_type), clock))
            }
            Err(error) => {
                eprintln!("Dimension clock is unavailable: {error:#}");
                None
            }
        });
        let natural_spawn_dimension = world.dimension_type.clone();
        // LoadedSession registers resident saved chunks in the world's map order.
        let tick_registration: Vec<_> = world.chunks.keys().copied().collect();
        let mut session =
            LoadedSession::new(world, origin, BuildBounds { min_y, max_y }, initial_player)
                .map_err(anyhow::Error::msg)?;
        if let Some(level) = gameplay_sky_level {
            session.set_gameplay_sky_level(level);
        }
        let world_guard = reader
            .session_guard()
            .context("playable world requires a session lock")?;
        if holder_mode {
            session.bind_saved_world_session_with_loading(world_guard.clone())?;
        } else {
            session.bind_saved_world_session(world_guard.clone())?;
        }
        if let Some(world_packs) = world_packs {
            session.bind_world_data_packs(world_packs)?;
        }
        if holder_mode {
            let natural_spawns = (|| -> Result<_> {
                let categories = Arc::new(resources.vanilla_entity_category_registry()?);
                if let Some(definition) = &inline_dimension {
                    native_resources::natural_spawn_environment::NaturalSpawnEnvironmentRegistry::from_definition(
                        &mut resources,
                        definition,
                        categories,
                    )
                } else {
                    let dimension = natural_spawn_dimension
                        .as_deref()
                        .context("natural spawn dimension type is unavailable")?;
                    native_resources::natural_spawn_environment::NaturalSpawnEnvironmentRegistry::load(
                        &mut resources,
                        dimension,
                        categories,
                    )
                }
            })();
            match natural_spawns {
                Ok(environment) => session.set_natural_spawn_environment(Arc::new(environment))?,
                Err(error) => eprintln!("Natural spawn environment is unavailable: {error:#}"),
            }
        }
        let mut new_player_uuid = None;
        if let Some(seed) = world_seed {
            match reader.random_sequences() {
                Ok(sequences) => session.set_random_sequences(seed, sequences)?,
                Err(error) => eprintln!("World random sequences are unavailable: {error:#}"),
            }
        }
        session
            .set_initial_game_time(reader.game_time()?)
            .map_err(anyhow::Error::msg)?;
        let (block_order, fluid_order) = session.install_saved_tick_orders(&tick_registration)?;
        if !block_order || !fluid_order {
            eprintln!("Saved tick ordering is unavailable for one or more registries");
        }
        if let Err(error) = session.capture_level_time_source(Arc::clone(&reader.level)) {
            eprintln!("Level data is not eligible for a save draft: {error:#}");
        }
        match native_resources::fluid_tags::load_water(&mut resources) {
            Ok(tag) => session.set_farmland_water_tag(Arc::new(tag)),
            Err(error) => eprintln!("Farmland water fluid tag is unavailable: {error:#}"),
        }
        match native_resources::fluid_tags::load_lava(&mut resources) {
            Ok(tag) => session.set_lava_fluid_tag(Arc::new(tag)),
            Err(error) => eprintln!("Lava fluid tag is unavailable: {error:#}"),
        }
        session
            .set_has_skylight(profile.has_skylight)
            .map_err(anyhow::Error::msg)?;
        let mut can_weather = preview_lighting::can_have_weather(reader.dimension(), &profile);
        let weather_order = if rules.advance_weather {
            match preview_lighting::weather_tick_order(
                &mut resources,
                reader.dimension(),
                saved_dimensions.as_ref(),
            ) {
                Ok(Some(order)) if can_weather == Some(order.contains(reader.dimension())) => {
                    Some(order)
                }
                Ok(_) => None,
                Err(error) => {
                    eprintln!("Weather dimension topology is unavailable: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        if rules.advance_weather && weather_order.is_none() && can_weather == Some(true) {
            can_weather = None;
        }
        // WeatherData is server-wide, so commands may change it from any dimension.
        let weather = {
            match reader.weather_document() {
                Ok(source) => {
                    let data = source
                        .as_ref()
                        .map(native_persistence::world::parse_weather_data)
                        .transpose()?
                        .unwrap_or_default();
                    Some((data, source))
                }
                Err(error) => {
                    eprintln!("Saved weather is unavailable: {error:#}");
                    None
                }
            }
        };
        session.set_weather(
            can_weather,
            weather.as_ref().map(|(data, _)| *data),
            rules.advance_weather,
        );
        if let Some(order) = weather_order {
            let current_levels: Vec<_> = order.iter().map(|id| id == reader.dimension()).collect();
            session
                .set_weather_tick_order(&current_levels)
                .map_err(anyhow::Error::msg)?;
        }
        if let Some((_, source)) = &weather {
            session.capture_weather_source(source.as_ref())?;
        }
        if can_weather == Some(true) {
            let climates = native_resources::biome_climate::load_world_climates(&mut resources);
            let sea_level = reader.saved_dimension_generators().and_then(|saved| {
                preview_lighting::generator_sea_level(
                    &mut resources,
                    reader.dimension(),
                    saved.as_ref(),
                )
            });
            match (climates, sea_level) {
                (Ok(climates), Ok(sea_level)) => {
                    session.set_precipitation_environment(Arc::new(climates), sea_level)
                }
                (Err(error), _) | (_, Err(error)) => {
                    eprintln!("Precipitation environment unavailable: {error:#}")
                }
            }
        }
        let clocks = reader.world_clocks_document().and_then(|source| {
            let mut clocks = source
                .as_ref()
                .map(native_persistence::world::parse_world_clocks)
                .transpose()?
                .unwrap_or_default();
            let mut registered = std::collections::BTreeSet::new();
            for id in native_resources::world_clock::registered_clocks(&mut resources)? {
                let id = native_persistence::world::DimensionId::parse(&format!(
                    "{}:{}",
                    id.namespace, id.path
                ))?;
                registered.insert(id.clone());
                clocks.entry(id).or_default();
            }
            Ok((clocks, source, registered))
        });
        match clocks {
            Ok((clocks, Some(source), registered)) => {
                session.set_registered_clocks(Arc::new(registered));
                if let Err(error) =
                    session.restore_saved_world_clocks(&source, clocks, rules.advance_time)
                {
                    eprintln!("World clocks are unavailable: {error:#}");
                }
            }
            Ok((clocks, None, registered)) => {
                session.set_registered_clocks(Arc::new(registered));
                if let Err(error) = session.restore_missing_world_clocks(clocks, rules.advance_time)
                {
                    eprintln!("World clocks are unavailable: {error:#}");
                }
            }
            Err(error) => eprintln!("World clocks are unavailable: {error:#}"),
        }
        if let Some((dimension_type, clock)) = default_clock {
            session.set_default_clock(dimension_type, clock);
        }
        match native_resources::world_clock::time_markers(&mut resources) {
            Ok(markers) => session.set_time_markers(Arc::new(markers)),
            Err(error) => eprintln!("Time markers are unavailable: {error:#}"),
        }
        match native_resources::world_clock::timelines(&mut resources) {
            Ok(timelines) => session.set_timelines(Arc::new(timelines)),
            Err(error) => eprintln!("Timelines are unavailable: {error:#}"),
        }
        if let Some(environment) = fast_lava
            && let Err(error) = session.set_fast_lava_environment(Arc::new(environment))
        {
            eprintln!("Fast lava environment is unavailable; using dimension fallback: {error}");
        }
        if let Some(environment) = water_evaporation {
            session.set_water_evaporation_environment(Arc::new(environment));
        }
        session.set_player_uuid(reader.singleplayer_uuid_words()?);
        if let Some(uuid) = session.player_uuid() {
            match reader.read_player_statistics() {
                Ok(Some(statistics)) => session.restore_player_statistics(uuid, statistics)?,
                Ok(None) => eprintln!("Player statistics are unavailable"),
                Err(error) => eprintln!("Player statistics are unavailable: {error:#}"),
            }
            match reader.scoreboard() {
                Ok(scoreboard) => session.restore_scoreboard(uuid, None, scoreboard)?,
                Err(error) => eprintln!("Scoreboard is unavailable: {error:#}"),
            }
        }
        match reader.world_spawn() {
            Ok(spawn) => session.set_world_spawn(spawn)?,
            Err(error) => eprintln!("World spawn is unavailable for compass rendering: {error:#}"),
        }
        let active_enchantments =
            native_resources::enchantments::OxygenEnchantments::load(&mut resources).map(Arc::new);
        if let Ok(damage_types) = &active_enchantments {
            session.set_orb_damage_tags(Arc::clone(damage_types));
        }
        match resources.vanilla_item_registry() {
            Ok(items) => {
                let items = Arc::new(items);
                session.set_item_registry(Arc::clone(&items));
                match &active_enchantments {
                    Ok(damage_types) => {
                        session.set_item_damage_rules(items, Arc::clone(damage_types))
                    }
                    Err(error) => eprintln!("Item damage rules are unavailable: {error:#}"),
                }
            }
            Err(error) => eprintln!("Item registry is unavailable: {error:#}"),
        }
        match resources.vanilla_entity_collision_registry() {
            Ok(registry) => session.set_entity_collision_registry(Arc::new(registry))?,
            Err(error) => eprintln!("Spawn entity collision registry is unavailable: {error:#}"),
        }
        if let Some(tags) = &heightmap_tags
            && let Err(error) = session.set_spawn_heightmap_tags(Arc::clone(tags))
        {
            eprintln!("Spawn heightmaps are unavailable: {error:#}");
            heightmap_tags = None;
        }
        for (pos, saved) in &area.chunks {
            let pos = native_world::loaded::ChunkPos { x: pos.x, z: pos.z };
            let entities = chunk_stream::read_entity_data(&mut reader, pos);
            session.set_initial_entity_chunk(pos, entities)?;
            let poi = chunk_stream::read_poi_data(&mut reader, pos);
            session.set_initial_poi_chunk(pos, poi)?;
            if heightmap_tags.is_some()
                && let Err(error) = session.prepare_initial_spawn_heightmaps(saved)
            {
                eprintln!(
                    "Could not prepare spawn heightmaps for chunk {}, {}: {error:#}",
                    pos.x, pos.z
                );
            }
        }
        if let Some((spawn, border)) = &initial_spawn {
            let default_mode =
                native_session::GameMode::from_legacy_id(reader.default_game_type_id()?);
            anyhow::ensure!(
                default_mode == native_session::GameMode::Adventure
                    || profile.has_ceiling == Some(false),
                "cannot determine the world spawn in this dimension yet"
            );
            session.set_world_respawn_support(native_session::loaded::WorldRespawnSupport {
                spawn: spawn.clone(),
                border: *border,
                max_health: 20.0,
                radius: rules.respawn_radius,
                adventure: default_mode == native_session::GameMode::Adventure,
                ceiling_spawn_height: None,
            })?;
            session.set_saved_respawn_absent()?;
            let spawn = loop {
                match session.poll_initial_player_spawn() {
                    Ok(Some(spawn)) => break spawn,
                    Ok(None) => continue,
                    Err(error) => {
                        let Some(missing) =
                            error.downcast_ref::<native_session::loaded::MissingSpawnChunk>()
                        else {
                            return Err(error)
                                .context("cannot determine a safe initial player spawn");
                        };
                        let loaded_pos = missing.0;
                        if session.initial_spawn_chunk_loaded(loaded_pos) {
                            return Err(error)
                                .context("cannot determine a safe initial player spawn");
                        }
                        let pos = ChunkPos {
                            x: loaded_pos.x,
                            z: loaded_pos.z,
                        };
                        let saved = Arc::new(reader.read_chunk(pos.x, pos.z)
                            .with_context(|| format!("cannot read initial spawn chunk {}, {}", pos.x, pos.z))?
                            .with_context(|| format!("initial spawn chunk {}, {} is missing and cannot yet be generated", pos.x, pos.z))?);
                        let single = ChunkArea {
                            center: pos,
                            radius: 0,
                            chunks: BTreeMap::from([(pos, Arc::clone(&saved))]),
                            missing: Vec::new(),
                        };
                        let chunk_world =
                            single.materialize_with_defaults(reader.dimension(), &defaults)?;
                        let entities = chunk_stream::read_entity_data(&mut reader, loaded_pos);
                        let poi = chunk_stream::read_poi_data(&mut reader, loaded_pos);
                        let maps = heightmap_tags.as_ref().and_then(|tags| {
                            match native_session::spawn_heightmaps::prepare(&saved, &chunk_world, native_persistence::heightmap::HeightBounds { min_y, max_y }, tags) {
                                Ok(maps) => Some(maps),
                                Err(error) => {
                                    eprintln!("Could not prepare spawn heightmaps for chunk {}, {}: {error:#}", pos.x, pos.z);
                                    None
                                }
                            }
                        });
                        session.import_initial_spawn_chunk(
                            loaded_pos,
                            chunk_world,
                            entities,
                            poi,
                            maps,
                        )?;
                        area.chunks.insert(pos, saved);
                    }
                }
            };
            session
                .restore_saved_motion(
                    spawn.position - origin.as_dvec3(),
                    native_session::player_data::SavedPlayerMotion {
                        velocity: DVec3::ZERO,
                        on_ground: false,
                        fall_distance: 0.0,
                    },
                )
                .map_err(anyhow::Error::msg)?;
            session.set_player_inventory(native_session::inventory::PlayerInventory::default());
        } else if chunk.is_none() {
            let saved = player_data
                .as_ref()
                .context("world has no saved player data")?;
            let saved_camera = player
                .as_ref()
                .context("world has no saved player position")?;
            let position = DVec3::new(
                saved_camera.position[0] - f64::from(origin.x),
                saved_camera.position[1],
                saved_camera.position[2] - f64::from(origin.z),
            );
            let motion = native_session::player_data::read_saved_motion(saved)
                .context("cannot read saved player motion")?;
            session
                .restore_saved_motion(position, motion)
                .map_err(anyhow::Error::msg)?;
        }
        session
            .publish_initial_weather_terrain()
            .map_err(anyhow::Error::msg)?;
        let default_mode = native_session::GameMode::from_legacy_id(reader.default_game_type_id()?);
        let mode = player_data
            .as_ref()
            .and_then(player_inventory::saved_game_mode)
            .unwrap_or(default_mode);
        session.set_game_mode(mode);
        let saved_tickets = reader
            .capture_chunk_tickets()
            .context("cannot capture saved simulation tickets")?;
        if holder_mode {
            session.install_player_simulation_with_loading(
                &saved_tickets,
                u32::from(options.video.simulation_distance),
                radius,
                rules.spectators_generate_chunks,
            )?;
        } else {
            session.install_player_simulation(
                &saved_tickets,
                u32::from(options.video.simulation_distance),
                radius,
                rules.spectators_generate_chunks,
            )?;
        }
        if matches!(
            mode,
            native_session::GameMode::Spectator | native_session::GameMode::Creative
        ) && let Some(saved) = &player_data
        {
            let speed = native_session::player_data::read_saved_flight_speed(saved)
                .context("cannot read saved player flight speed")?;
            session
                .restore_saved_flight_speed(speed)
                .map_err(anyhow::Error::msg)?;
            session
                .restore_saved_walking_speed(native_session::player_data::read_saved_walking_speed(
                    saved,
                )?)
                .map_err(anyhow::Error::msg)?;
            session
                .restore_saved_flying(native_session::player_data::read_saved_flying(saved))
                .map_err(anyhow::Error::msg)?;
        }
        session.set_game_master_permission(reader.allow_commands()?);
        session.set_world_seed(world_seed);
        match resources.vanilla_block_ids() {
            Ok(registry) => {
                session.set_vanilla_block_ids(Arc::new(registry.clone()));
                match generated_block_registry
                    .take()
                    .map(Ok)
                    .unwrap_or_else(|| resources.vanilla_generated_block_registry())
                    .and_then(|states| {
                        native_session::sapling_growth::SaplingGrowthResources::load(
                            &mut resources,
                            &registry,
                            &states,
                        )
                    }) {
                    Ok(growth) => session.set_sapling_growth_resources(Arc::new(growth)),
                    Err(error) => eprintln!("Sapling growth resources are unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_climbable_tag(&mut resources, &registry)
                {
                    Ok(tag) => session.set_movement_climbable_tag(Arc::new(tag)),
                    Err(error) => eprintln!("Movement climbable tag is unavailable: {error:#}"),
                }
                let vibration_events = native_resources::game_event_tags::GameEventTags::load(
                    &mut resources,
                    &native_session::vibration::vanilla_game_events(),
                );
                let vibration_blocks = native_resources::game_event_tags::VibrationBlockTags::load(
                    &mut resources,
                    &registry,
                );
                match (vibration_events, vibration_blocks) {
                    (Ok(events), Ok(blocks)) => {
                        session.set_vibration_tags(Arc::new(events), Arc::new(blocks))
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        eprintln!("Vibration tags are unavailable: {error:#}")
                    }
                }
                match native_resources::fluid_tags::load_washed_away_blocks(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_washed_away_blocks(Arc::new(tag)),
                    Err(error) => eprintln!("Fluid block tag is unavailable: {error:#}"),
                }
                let tags = native_resources::mining_tags::MiningTags::load(&mut resources, &registry)
                    .context("월드의 도구 채굴 태그를 읽을 수 없습니다. 활성 데이터팩과 Minecraft 26.3 설치를 확인하세요")?;
                session.set_mining_tags(Arc::new(tags));
                match native_resources::respawn_tags::load_fire_tag(&mut resources, &registry) {
                    Ok(tag) => session.set_falling_fire_tag(Arc::new(tag)),
                    Err(error) => eprintln!("Falling-block fire tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_fall_damage_resetting_tag(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_fall_damage_resetting_tag(Arc::new(tag)),
                    Err(error) => eprintln!("Fall-damage-resetting tag is unavailable: {error:#}"),
                }
                let leaf_tag = native_resources::packs::ResourceId::parse(
                    "minecraft:prevents_nearby_leaf_decay",
                )?;
                match native_resources::ore_feature::OreBlockTags::load(
                    &mut resources,
                    &registry,
                    &std::collections::BTreeSet::from([leaf_tag]),
                ) {
                    Ok(tags) => session.set_leaf_support_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Leaf support tag is unavailable: {error:#}"),
                }
                let lava_fire_tag = native_resources::packs::ResourceId::parse(
                    "minecraft:blocks_lava_fire_spread",
                )?;
                match native_resources::ore_feature::OreBlockTags::load(
                    &mut resources,
                    &registry,
                    &std::collections::BTreeSet::from([lava_fire_tag]),
                ) {
                    Ok(tags) => session.set_lava_fire_spread_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Lava fire spread tag is unavailable: {error:#}"),
                }
                match native_session::sugar_cane::SugarCaneSupportTags::load(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tags) => session.set_sugar_cane_support_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Sugar cane support tags are unavailable: {error:#}"),
                }
                match native_session::cactus::CactusSupportTags::load(&mut resources, &registry) {
                    Ok(tags) => session.set_cactus_support_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Cactus support tags are unavailable: {error:#}"),
                }
                match native_session::mushroom_random_tick::MushroomSupportTags::load(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tags) => session.set_mushroom_support_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Mushroom support tags are unavailable: {error:#}"),
                }
                let fence_tags = [
                    "minecraft:fences",
                    "minecraft:wooden_fences",
                    "minecraft:shulker_boxes",
                ]
                .into_iter()
                .map(native_resources::packs::ResourceId::parse)
                .collect::<anyhow::Result<std::collections::BTreeSet<_>>>()?;
                match native_resources::ore_feature::OreBlockTags::load(
                    &mut resources,
                    &registry,
                    &fence_tags,
                ) {
                    Ok(tags) => session.set_fence_connection_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Fence connection tags are unavailable: {error:#}"),
                }
                let wall_tags = [
                    "minecraft:walls",
                    "minecraft:wall_post_override",
                    "minecraft:shulker_boxes",
                ]
                .into_iter()
                .map(native_resources::packs::ResourceId::parse)
                .collect::<anyhow::Result<std::collections::BTreeSet<_>>>()?;
                match native_resources::ore_feature::OreBlockTags::load(
                    &mut resources,
                    &registry,
                    &wall_tags,
                ) {
                    Ok(tags) => session.set_wall_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Wall connection tags are unavailable: {error:#}"),
                }
                let speleothem_tag =
                    native_resources::packs::ResourceId::parse("minecraft:speleothems")?;
                match native_resources::ore_feature::OreBlockTags::load(
                    &mut resources,
                    &registry,
                    &std::collections::BTreeSet::from([speleothem_tag]),
                ) {
                    Ok(tags) => session.set_speleothem_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Speleothem block tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_bounce_suppression_tag(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_bounce_suppression_tag(Arc::new(tag)),
                    Err(error) => eprintln!("Bounce suppression tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_farmland_maintainers(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_farmland_maintainers(Arc::new(tag)),
                    Err(error) => eprintln!("Farmland maintenance tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_crop_soils(&mut resources, &registry) {
                    Ok(tag) => session.set_crop_soils(Arc::new(tag)),
                    Err(error) => eprintln!("Crop soil tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_crop_supports(&mut resources, &registry)
                {
                    Ok(tag) => session.set_crop_supports(Arc::new(tag)),
                    Err(error) => eprintln!("Crop support tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::SnowSupportTags::load(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tags) => session.set_snow_support_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Snow support tags are unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_snow_tag(&mut resources, &registry) {
                    Ok(tag) => session.set_snowy_tag(Arc::new(tag)),
                    Err(error) => eprintln!("Snowy block tag is unavailable: {error:#}"),
                }
                match native_resources::fluid_tags::BubbleColumnTags::load(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tags) => session.set_bubble_column_tags(Arc::new(tags)),
                    Err(error) => eprintln!("Bubble-column block tags are unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_kelp_unsupported_blocks(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_kelp_unsupported_blocks(Arc::new(tag)),
                    Err(error) => eprintln!("Kelp support tag is unavailable: {error:#}"),
                }
                match native_resources::respawn_tags::load_seagrass_unsupported_blocks(
                    &mut resources,
                    &registry,
                ) {
                    Ok(tag) => session.set_seagrass_unsupported_blocks(Arc::new(tag)),
                    Err(error) => eprintln!("Seagrass support tag is unavailable: {error:#}"),
                }
            }
            Err(error) => {
                return Err(error.context(
                    "월드의 블록 등록 정보를 읽을 수 없습니다. Minecraft 26.3 설치를 확인하세요",
                ));
            }
        }
        session.set_survival_rules(native_session::survival::SurvivalRules::from_game_rules(
            difficulty.difficulty,
            &rules,
        ));
        session.set_random_tick_speed(rules.random_tick_speed as u32);
        let Some(native_persistence::game_rules::RuleValue::Integer(snow_limit)) =
            rules.value("max_snow_accumulation_height")
        else {
            anyhow::bail!("snow accumulation game rule is unavailable");
        };
        session.set_snow_accumulation_limit(snow_limit)?;
        session.set_fire_spread_radius_around_player(rules.fire_spread_radius_around_player)?;
        session.set_death_rules(native_session::DeathRules {
            keep_inventory: rules.keep_inventory,
            immediate_respawn: rules.immediate_respawn,
            show_death_messages: rules.show_death_messages,
        });
        if let Some(player_data) = &player_data {
            session.set_player_experience(native_session::player_data::read_saved_experience(
                player_data,
            ));
            session.set_player_score(
                player_data
                    .value
                    .get("Score")
                    .and_then(native_persistence::nbt::Tag::as_java_int)
                    .unwrap_or(0),
            );
            session.set_player_vitals(
                native_session::player_data::read_saved_vitals(player_data, difficulty.hardcore)
                    .context("cannot read saved player health and food")?,
            );
            session
                .restore_saved_player_inventory(player_data)
                .context("cannot read saved player inventory")?;
            session
                .set_saved_breathing(
                    native_session::player_data::read_saved_breathing_effects(player_data)
                        .context("cannot read saved breathing effects")?,
                    native_session::player_data::read_saved_oxygen_attribute(player_data)
                        .context("cannot read saved oxygen attribute")?,
                    active_enchantments
                        .as_ref()
                        .map(Arc::clone)
                        .map_err(|error| {
                            anyhow::anyhow!(
                                "cannot load enchantments from the active data packs: {error:#}"
                            )
                        })?,
                )
                .context("cannot evaluate oxygen equipment")?;
            let (armor, toughness) =
                native_session::player_data::read_saved_armor_attributes(player_data)
                    .context("cannot read saved armor attributes")?;
            session
                .set_saved_armor(armor, toughness)
                .context("cannot evaluate armor equipment")?;
            let (safe, multiplier) =
                native_session::player_data::read_saved_fall_attributes(player_data)
                    .context("cannot read saved fall attributes")?;
            session
                .set_saved_bounciness(
                    native_session::player_data::read_saved_bounciness_attribute(player_data)
                        .context("cannot read saved bounciness")?,
                )
                .context("cannot restore saved bounciness")?;
            session
                .set_saved_jump_strength(
                    native_session::player_data::read_saved_jump_strength_attribute(player_data)
                        .context("cannot read saved jump strength")?,
                )
                .context("cannot restore saved jump strength")?;
            session
                .restore_saved_gravity(
                    native_session::player_data::read_saved_gravity_attribute(player_data)
                        .context("cannot read saved gravity")?,
                    native_session::player_data::read_saved_no_gravity(player_data),
                )
                .context("cannot restore saved gravity")?;
            session
                .restore_saved_water_movement_efficiency(
                    native_session::player_data::read_saved_water_movement_efficiency_attribute(
                        player_data,
                    )
                    .context("cannot read saved water movement efficiency")?,
                )
                .context("cannot restore saved water movement efficiency")?;
            session
                .restore_saved_movement_efficiency(
                    native_session::player_data::read_saved_movement_efficiency_attribute(
                        player_data,
                    )
                    .context("cannot read saved movement efficiency")?,
                )
                .context("cannot restore saved movement efficiency")?;
            session
                .restore_saved_mining_attributes(
                    native_session::player_data::read_saved_mining_attributes(player_data)
                        .context("cannot read saved mining attributes")?,
                )
                .context("cannot restore saved mining attributes")?;
            let fall_effects = native_session::player_data::read_saved_fall_effects(player_data)
                .context("cannot read saved fall effects")?;
            session
                .set_saved_fall(safe, multiplier, fall_effects)
                .context("cannot configure fall damage")?;
            match native_session::player_data::read_saved_luck_attribute(player_data) {
                Ok(luck) => session
                    .restore_saved_luck_attribute(luck)
                    .context("cannot restore saved luck")?,
                Err(error) => eprintln!("Luck-dependent chest loot is unavailable: {error:#}"),
            }
            session
                .set_saved_movement_speed(
                    native_session::player_data::read_loaded_movement_speed_attribute(player_data)
                        .context("cannot read saved movement speed")?,
                )
                .context("cannot restore saved movement speed")?;
            session
                .set_saved_attack_speed(
                    native_session::player_data::read_saved_attack_speed_attribute(player_data)
                        .context("cannot read saved attack speed")?,
                )
                .context("cannot restore saved attack speed")?;

            let mut prepare_respawn =
                || -> Result<Option<Option<native_session::loaded::SavedRespawnSupport>>> {
                    let Some(config) = native_persistence::world::read_player_respawn(player_data)?
                    else {
                        return Ok(Some(None));
                    };
                    if config.data.dimension != *reader.dimension() {
                        return Ok(None);
                    }
                    let environment = if let Some(definition) = &inline_dimension {
                        native_resources::respawn_environment::RespawnEnvironmentRegistry::from_definition(&mut resources, definition)?
                    } else {
                        let Some(dimension_type) = session
                            .snapshot()
                            .world
                            .loaded()
                            .and_then(|world| world.dimension_type.clone())
                        else {
                            return Ok(None);
                        };
                        native_resources::respawn_environment::RespawnEnvironmentRegistry::load(
                            &mut resources,
                            &dimension_type,
                        )?
                    };
                    let environment = Arc::new(environment);
                    let blocks = resources.vanilla_block_ids()?;
                    let tags = Arc::new(native_resources::respawn_tags::RespawnBlockTags::load(
                        &mut resources,
                        blocks,
                    )?);
                    Ok(Some(Some(native_session::loaded::SavedRespawnSupport {
                        config,
                        environment,
                        tags,
                        border: reader.world_border()?,
                        max_health: native_session::player_data::read_respawn_max_health(
                            player_data,
                        )?,
                    })))
                };
            match prepare_respawn() {
                Ok(Some(Some(support))) => session.set_saved_respawn_support(support)?,
                Ok(Some(None)) => session.set_saved_respawn_absent()?,
                Ok(None) => {}
                Err(error) => eprintln!("Saved respawn is unavailable: {error:#}"),
            }
            let prepare_world_respawn =
                || -> Result<Option<native_session::loaded::WorldRespawnSupport>> {
                    let spawn = reader.world_spawn()?;
                    if spawn.dimension != *reader.dimension()
                        || (default_mode != native_session::GameMode::Adventure
                            && profile.has_ceiling != Some(false))
                    {
                        return Ok(None);
                    }
                    Ok(Some(native_session::loaded::WorldRespawnSupport {
                        spawn,
                        border: reader.world_border()?,
                        max_health: native_session::player_data::read_respawn_max_health(
                            player_data,
                        )?,
                        radius: rules.respawn_radius,
                        adventure: default_mode == native_session::GameMode::Adventure,
                        ceiling_spawn_height: None,
                    }))
                };
            match prepare_world_respawn() {
                Ok(Some(support)) => session.set_world_respawn_support(support)?,
                Ok(None) => {}
                Err(error) => eprintln!("World respawn is unavailable: {error:#}"),
            }
        } else {
            session.set_new_player_last_death()?;
            session.set_player_vitals(native_session::survival::PlayerVitals {
                hardcore: difficulty.hardcore,
                ..Default::default()
            });
            if initial_spawn.is_some() {
                let uuid = session.initialize_new_player()?;
                new_player_uuid = Some(uuid);
                match reader.scoreboard() {
                    Ok(scoreboard) => session.restore_scoreboard(uuid, None, scoreboard)?,
                    Err(error) => eprintln!("Scoreboard is unavailable: {error:#}"),
                }
            }
        }
        let recipes =
            CraftingRecipes::load(&mut resources).context("cannot load crafting recipes")?;
        for warning in recipes.warnings.iter().take(20) {
            eprintln!("recipe issue: {warning}");
        }
        session.set_crafting_recipes(Arc::new(recipes));
        let transforms = load_tool_transformers(&mut resources)
            .context("cannot load tool block transformations")?;
        let loot = load_block_loot(&mut resources, &transforms)
            .context("cannot load block loot tables")?;
        for warning in loot.warnings.iter().take(20) {
            eprintln!("loot issue: {warning}");
        }
        session.set_block_loot(Arc::new(loot));
        match native_resources::chest_loot::ChestLootTables::load(&mut resources) {
            Ok(loot) => session.set_chest_loot(Arc::new(loot)),
            Err(error) => eprintln!("Chest loot is unavailable: {error:#}"),
        }
        for (kind, transforms) in [ToolKind::Axe, ToolKind::Shovel, ToolKind::Hoe]
            .into_iter()
            .zip(transforms)
        {
            session.set_tool_transformers(kind, transforms);
        }
        session.set_block_drops(rules.block_drops);
        session.set_entity_drops(rules.entity_drops);
        session.set_source_conversion(rules.water_source_conversion, rules.lava_source_conversion);
        if let Err(error) = reader
            .world_border()
            .and_then(|border| session.set_generation_world_settings(rules.spawn_mobs, border))
        {
            eprintln!("Live generation settings are unavailable: {error:#}");
        }
        let player_skin = if assets.is_some() {
            let uuid = match new_player_uuid {
                Some(words) => {
                    let mut bytes = [0u8; 16];
                    for (index, word) in words.iter().enumerate() {
                        bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
                    }
                    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
                    Some(format!(
                        "{}-{}-{}-{}-{}",
                        &hex[0..8],
                        &hex[8..12],
                        &hex[12..16],
                        &hex[16..20],
                        &hex[20..32]
                    ))
                }
                None => reader.singleplayer_uuid()?,
            };
            Some(Arc::new(player_skin::PlayerSkin::load(
                &mut resources,
                uuid.as_deref(),
            )?))
        } else {
            None
        };
        if session.unsupported_states() != 0 {
            eprintln!(
                "{} block states use conservative full-block collision because their shapes are not implemented",
                session.unsupported_states()
            );
        }
        if session.unsupported_outlines() != 0 {
            eprintln!(
                "{} block states use conservative full-block targeting because their outlines are not implemented",
                session.unsupported_outlines()
            );
        }
        let snapshot = session.snapshot();
        let loaded_world = snapshot
            .world
            .loaded()
            .context("saved-world session has no loaded world")?;
        let mut scene = preview::PreviewScene::prepare_with_blend(
            loaded_world,
            &mut resources,
            origin,
            4096,
            video.biome_blend,
        )?;
        scene.warnings.extend(pack_warnings);
        for warning in scene.warnings.iter().take(20) {
            eprintln!("preview issue: {warning}");
        }
        // The coordinator below is exercised on private world copies. A
        // partial-save draft does not yet prove all gameplay effects, so it
        // must not authorize writes to a player's world.
        let save_context = world_save::gameplay_save_context();
        if let Err(error) = &save_context {
            eprintln!("World saving is unavailable: {error}");
        }
        println!(
            "Experimental unsaved world play: {} loaded chunks, {} missing; changes are discarded on exit",
            area.chunks.len(),
            area.missing.len()
        );
        let holder_runtime = if holder_mode {
            let (water_source_conversion, lava_rules) = session.saved_ticking_rules();
            Some(saved_holder_runtime::SavedHolderRuntime::start(
                &session,
                saved_ticking_worker::SavedTickingRequest {
                    minecraft_dir: minecraft_dir.to_path_buf(),
                    world_dir: world_dir.to_path_buf(),
                    world_session: world_guard.clone(),
                    dimension: reader.dimension().clone(),
                    bounds: BuildBounds { min_y, max_y },
                    packs: resources
                        .data_pack_snapshot()
                        .context("world pack snapshot missing")?,
                    selection: resources
                        .data_pack_snapshot_selection()
                        .context("world pack selection missing")?
                        .clone(),
                    water_source_conversion,
                    lava_rules,
                },
            )?)
        } else {
            None
        };
        let streamer = chunk_stream::ChunkStreamer::start(
            reader,
            defaults,
            radius,
            loaded_world.missing_chunks.clone(),
            heightmap_tags.map(|tags| {
                (
                    native_persistence::heightmap::HeightBounds { min_y, max_y },
                    tags,
                )
            }),
        )?;
        let trims = Arc::new(
            equipment_visual::TrimRegistry::load(&mut resources)
                .context("cannot load armor trim definitions")?,
        );
        let enchantments = Arc::new(match enchantment_tooltip::Registry::load(&mut resources) {
            Ok(registry) => registry,
            Err(error) => {
                eprintln!("Enchantment tooltips are unavailable: {error:#}");
                Default::default()
            }
        });
        return Ok(PreparedWorld::Play(Box::new(PreparedPlayWorld {
            scene,
            session,
            save_context,
            resources,
            streamer,
            holder_runtime,
            smoke_test,
            assets,
            player_skin,
            trims,
            enchantments,
            sky_timeline,
            sky_background,
            end_sky,
            sun,
            moon,
            video,
        })));
    }
    #[cfg(debug_assertions)]
    {
        let mut scene = preview::PreviewScene::prepare(&world, &mut resources, origin, 4096)?;
        scene.warnings.extend(pack_warnings);
        println!(
            "Read-only preview: {}:{}; {} loaded chunks, {} missing; {} opaque vertices, {} translucent quads",
            reader.dimension().namespace,
            reader.dimension().path,
            area.chunks.len(),
            area.missing.len(),
            scene.opaque_len(),
            scene.translucent_len()
        );
        if !scene.warnings.is_empty() {
            eprintln!("{} preview issues:", scene.warnings.len());
            for warning in scene.warnings.iter().take(20) {
                eprintln!("  {warning}");
            }
            if scene.warnings.len() > 20 {
                eprintln!("  ... and {} more", scene.warnings.len() - 20);
            }
        }
        Ok(PreparedWorld::Preview {
            scene,
            camera,
            smoke_test,
            video,
        })
    }
    #[cfg(not(debug_assertions))]
    bail!("Unsupported world mode")
}

#[cfg(debug_assertions)]
fn inspect(
    world_dir: &std::path::Path,
    dimension: DimensionId,
    chunk: Option<(i32, i32)>,
    radius: u32,
) -> Result<()> {
    let mut reader = WorldReader::open(world_dir, dimension)?;
    println!(
        "World data version: {} (Minecraft 26.3: 5023); dimension {}:{}",
        reader.info.data_version,
        reader.dimension().namespace,
        reader.dimension().path
    );
    if let Some((x, z)) = chunk {
        let area = reader.read_area(ChunkPos { x, z }, radius)?;
        let block_sections = area
            .chunks
            .values()
            .flat_map(|chunk| &chunk.sections)
            .filter(|section| section.blocks.is_some())
            .count();
        let palettes: usize = area
            .chunks
            .values()
            .flat_map(|chunk| &chunk.sections)
            .filter_map(|section| section.blocks.as_ref())
            .map(|blocks| blocks.states.len())
            .sum();
        let full = area.chunks.values().filter(|chunk| chunk.is_full()).count();
        let runtime_world = area.materialize(reader.dimension())?;
        println!(
            "Area centered at ({x}, {z}), radius {radius}: {} chunks ({full} full), {} missing; {block_sections} block sections, {palettes} palette entries; {} distinct states, {} biomes",
            area.chunks.len(),
            area.missing.len(),
            runtime_world.state_count(),
            runtime_world.biome_count()
        );
    }
    Ok(())
}

#[derive(Default)]
struct InputState {
    forward: bool,
    back: bool,
    left: bool,
    right: bool,
    jump: bool,
    sprint: toggle_key::ToggleKey,
    sneak: toggle_key::ToggleKey,
}

impl InputState {
    fn submit(&self, session: &mut LocalSession) {
        session.submit_command(PlayerCommand::Move {
            forward: i8::from(self.forward) as f32 - i8::from(self.back) as f32,
            strafe: i8::from(self.right) as f32 - i8::from(self.left) as f32,
            jump: self.jump,
        });
        session.submit_command(PlayerCommand::Sprint {
            pressed: self.sprint.down(),
            backward_pressed: self.back,
        });
        session.submit_command(PlayerCommand::Sneak(self.sneak.down()));
    }

    fn release_for_screen(&mut self, settings: menu_settings::VideoSettings) {
        self.forward = false;
        self.back = false;
        self.left = false;
        self.right = false;
        self.jump = false;
        self.sprint.release_for_screen(settings.toggle_sprint);
        self.sneak.release_for_screen(settings.toggle_sneak);
    }

    fn restore_after_screen(&mut self, settings: menu_settings::VideoSettings) {
        self.sprint.restore_after_screen(settings.toggle_sprint);
        self.sneak.restore_after_screen(settings.toggle_sneak);
    }

    fn restore_held_keys(
        &mut self,
        keys: &toggle_key::HeldMovementKeys,
        settings: menu_settings::VideoSettings,
    ) {
        self.forward = keys.forward;
        self.back = keys.back;
        self.left = keys.left;
        self.right = keys.right;
        self.jump = keys.jump;
        keys.restore_hold_keys(
            &mut self.sneak,
            &mut self.sprint,
            settings.toggle_sneak,
            settings.toggle_sprint,
        );
    }
}

fn apply_game_video(
    ui: Option<&GameUi>,
    current: &mut menu_settings::VideoSettings,
    pacer: &mut frame_pacer::FramePacer,
    mut renderer: Option<&mut Renderer>,
) {
    let Some(next) = ui.map(GameUi::video_settings) else {
        return;
    };
    if next.vsync != current.vsync
        && let Some(renderer) = renderer.as_deref_mut()
    {
        renderer.set_vsync(next.vsync);
    }
    if next.max_fps != current.max_fps {
        *pacer = frame_pacer::FramePacer::new(next.max_fps, Instant::now());
    }
    if next.fov != current.fov
        && let Some(renderer) = renderer.as_deref_mut()
    {
        renderer.set_fov(next.fov);
    }
    if next.view_bobbing != current.view_bobbing
        && let Some(renderer) = renderer.as_deref_mut()
    {
        renderer.set_view_bobbing(next.view_bobbing);
    }
    if next.damage_tilt_strength != current.damage_tilt_strength
        && let Some(renderer) = renderer
    {
        renderer.set_damage_tilt_strength(next.damage_tilt_strength.value());
    }
    *current = next;
}

fn fullscreen_mode(enabled: bool) -> Option<winit::window::Fullscreen> {
    enabled.then_some(winit::window::Fullscreen::Borderless(None))
}

fn fullscreen_shortcut(key: PhysicalKey, state: ElementState, repeat: bool) -> bool {
    key == PhysicalKey::Code(KeyCode::F11) && state == ElementState::Pressed && !repeat
}

fn screenshot_shortcut(key: PhysicalKey, state: ElementState, repeat: bool) -> bool {
    key == PhysicalKey::Code(KeyCode::F2) && state == ElementState::Pressed && !repeat
}

fn gameplay_key_command(code: KeyCode, pressed: bool, captured: bool) -> Option<PlayerCommand> {
    if !pressed {
        return None;
    }
    let key = match code {
        KeyCode::KeyQ if captured => native_session::GameplayKey::Drop,
        KeyCode::KeyF if captured => native_session::GameplayKey::SwapHands,
        code => native_session::GameplayKey::Hotbar(hotbar_key(code)?),
    };
    Some(PlayerCommand::GameplayKey(key))
}

fn request_game_screenshot(ui: &Option<GameUi>, renderer: &mut Option<Renderer>) {
    if let (Some(ui), Some(renderer)) = (ui, renderer) {
        renderer.request_screenshot(ui.minecraft_dir().to_owned());
    }
}

fn deliver_menu_screenshots(
    ui: Option<&mut GameUi>,
    screenshots: Option<&screenshot::MenuScreenshots>,
    tick: u64,
) {
    if let (Some(ui), Some(screenshots)) = (ui, screenshots) {
        while let Some((result, age)) = screenshots.take() {
            ui.screenshot_result_with_age(result, tick, age);
        }
    }
}

fn handle_chat_click(ui: &mut GameUi, shift: bool, window: Option<&Window>) {
    if let Some(path) = ui.chat_click(shift)
        && let Err(error) = file_open::open(&path)
    {
        eprintln!("Cannot open screenshot: {error:#}");
    }
    if let Some(text) = ui.take_chat_copy() {
        let mut clipboard = clipboard::SystemClipboard::new(window);
        if let Err(error) = clipboard::Clipboard::write(&mut clipboard, &text) {
            eprintln!("Cannot copy chat text: {error:#}");
        }
    }
}

fn handle_chat_key(
    ui: &mut GameUi,
    key: PhysicalKey,
    state: ElementState,
    text: Option<&str>,
    control: bool,
    shift: bool,
    alt: bool,
    tick: u64,
) -> bool {
    if state != ElementState::Pressed {
        return false;
    }
    if ui.chat_composing() {
        return false;
    }
    if let PhysicalKey::Code(code) = key {
        // Select-all is dispatched using the keyboard layout's logical key.
        if control && !alt && code == KeyCode::KeyA {
            return false;
        }
        let edit_control = control && !(alt && code == KeyCode::KeyA);
        match ui.chat_key(code, edit_control, shift, tick) {
            chat_input::ChatAction::Close | chat_input::ChatAction::Submit(_) => return true,
            chat_input::ChatAction::None => {}
        }
    }
    if (!control || alt)
        && !ui.chat_composing()
        && let Some(text) = text
        && chat_input::ChatInput::accepts_text(text)
    {
        ui.chat_text(text);
    }
    false
}

fn handle_chat_clipboard_shortcut(
    ui: &mut GameUi,
    key: &winit::keyboard::Key,
    state: ElementState,
    control: bool,
    shift: bool,
    alt: bool,
    clipboard: &mut dyn clipboard::Clipboard,
) -> bool {
    if state != ElementState::Pressed || !control || shift || alt || ui.chat_composing() {
        return false;
    }
    let winit::keyboard::Key::Character(character) = key else {
        return false;
    };
    if character.eq_ignore_ascii_case("a") {
        ui.chat_select_all();
    } else if character.eq_ignore_ascii_case("c") || character.eq_ignore_ascii_case("x") {
        match clipboard.write(ui.chat_selected_text()) {
            Ok(()) if character.eq_ignore_ascii_case("x") => ui.chat_delete_selection(),
            Ok(()) => {}
            Err(error) => eprintln!("Cannot copy chat text: {error:#}"),
        }
    } else if character.eq_ignore_ascii_case("v") {
        match clipboard.read() {
            Ok(text) => ui.chat_text(&text),
            Err(error) => eprintln!("Cannot paste chat text: {error:#}"),
        }
    } else {
        return false;
    }
    true
}

fn update_chat_ime_area(window: &Option<Arc<Window>>, ui: &Option<GameUi>) {
    if let (Some(window), Some(ui)) = (window, ui)
        && ui.chat_open()
    {
        let (x, y, scale) = ui.chat_ime_area();
        window.set_ime_cursor_area(
            winit::dpi::PhysicalPosition::new(x, y),
            winit::dpi::PhysicalSize::new(scale, 12 * scale),
        );
    }
}

fn update_pause_ime(window: &Option<Arc<Window>>, ui: &Option<GameUi>) {
    if let Some(window) = window {
        window.set_ime_allowed(ui.as_ref().is_some_and(GameUi::language_search_focused));
        update_language_ime_area(window, ui.as_ref());
    }
}

fn update_language_ime_area(window: &Window, ui: Option<&GameUi>) {
    if let Some((x, y, scale)) = ui
        .filter(|ui| ui.language_search_focused())
        .and_then(GameUi::language_ime_area)
    {
        window.set_ime_cursor_area(
            winit::dpi::PhysicalPosition::new(x, y),
            winit::dpi::PhysicalSize::new(scale, 12 * scale),
        );
    }
}

fn apply_fullscreen(window: &winit::window::Window, enabled: bool) {
    window.set_fullscreen(fullscreen_mode(enabled));
}

fn save_game_video(ui: Option<&mut GameUi>) -> bool {
    let Some(ui) = ui else { return true };
    if !ui.video_needs_save() {
        return true;
    }
    let result = menu_settings::save_video(ui.video_settings());
    let saved = result.is_ok();
    ui.video_save_result(result);
    saved
}

fn save_game_sound(ui: Option<&mut GameUi>) -> bool {
    let Some(ui) = ui else { return true };
    if !ui.sound_needs_save() {
        return true;
    }
    let result = menu_settings::save_sound(ui.sound_settings());
    let saved = result.is_ok();
    ui.sound_save_result(result);
    saved
}

fn finish_game_video(ui: Option<&mut GameUi>) {
    let Some(ui) = ui else { return };
    let mut errors = Vec::new();
    if !save_game_video(Some(&mut *ui)) {
        errors.push(
            ui.video_save_error()
                .unwrap_or("Could not save video settings")
                .to_owned(),
        );
    }
    if !save_game_sound(Some(&mut *ui)) {
        errors.push(
            ui.video_save_error()
                .unwrap_or("Could not save sound settings")
                .to_owned(),
        );
    }
    if !errors.is_empty() {
        rfd::MessageDialog::new()
            .set_title("Minecraft")
            .set_description(errors.join("\n"))
            .show();
    }
}

fn scroll_lines(delta: MouseScrollDelta) -> f64 {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => f64::from(y),
        MouseScrollDelta::PixelDelta(position) => position.y / 20.0,
    }
}

struct App {
    atlas: TextureAtlas,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    session: LocalSession,
    demo_time: Option<Arc<clock_motion::DemoTime>>,
    visual_look: visual_look::VisualLook,
    third_person: third_person::ThirdPersonCamera,
    input: InputState,
    held_keys: toggle_key::HeldMovementKeys,
    mouse_bindings: toggle_key::MouseBindings,
    hotbar_scroll: mouse_scroll::HotbarScroll,
    captured: bool,
    ui: Option<GameUi>,
    menu_screenshots: Option<std::rc::Rc<screenshot::MenuScreenshots>>,
    audio: Option<audio::UiAudio>,
    audio_listener: Option<(glam::DVec3, f32)>,
    inventory_wait: Option<u64>,
    menu_open: bool,
    death_visible: bool,
    inventory_shift: bool,
    inventory_control: bool,
    inventory_alt: bool,
    last_update: Instant,
    occluded: bool,
    video: menu_settings::VideoSettings,
    quit_application: bool,
    frame_pacer: frame_pacer::FramePacer,
    inactivity: frame_pacer::InactivityTracker,
    focus_pause: focus_pause::FocusPause,
    #[cfg(debug_assertions)]
    stats_since: Instant,
    #[cfg(debug_assertions)]
    stats_tick: u64,
    #[cfg(debug_assertions)]
    frames: u64,
    #[cfg(debug_assertions)]
    total_frames: u64,
    #[cfg(debug_assertions)]
    smoke_test: bool,
    error: Option<anyhow::Error>,
}

impl App {
    fn new(
        atlas: TextureAtlas,
        smoke_test: bool,
        assets: Option<Arc<MenuAssets>>,
        content: SessionContent,
        video: menu_settings::VideoSettings,
    ) -> Self {
        let now = Instant::now();
        let _ = smoke_test;
        let mut session = LocalSession::demo();
        session.set_fov_effect_scale(video.fov_effect_scale.value() as f32);
        session.set_sprint_window(video.sprint_window);
        if let Some(recipes) = &content.recipes {
            session.set_crafting_recipes(Arc::clone(recipes));
        }
        if let Some(loot) = content.loot {
            session.set_block_loot(loot);
        }
        if let Some(enchantments) = content.enchantments {
            session.set_enchantments(enchantments);
        }
        for (kind, transforms) in [ToolKind::Axe, ToolKind::Shovel, ToolKind::Hoe]
            .into_iter()
            .zip(content.tools)
        {
            if let Some(transforms) = transforms {
                session.set_tool_transformers(kind, transforms);
            }
        }
        let mut ui = assets.map(GameUi::new);
        if let Some(ui) = &mut ui {
            ui.set_crafting_recipes(content.recipes);
            ui.set_video_settings(video);
        }
        Self {
            atlas,
            window: None,
            renderer: None,
            session,
            demo_time: content.demo_time,
            visual_look: visual_look::VisualLook::default(),
            third_person: third_person::ThirdPersonCamera::default(),
            input: InputState::default(),
            held_keys: toggle_key::HeldMovementKeys::default(),
            mouse_bindings: toggle_key::MouseBindings::default(),
            hotbar_scroll: mouse_scroll::HotbarScroll::default(),
            captured: false,
            ui,
            menu_screenshots: None,
            audio: None,
            audio_listener: None,
            inventory_wait: None,
            menu_open: false,
            death_visible: false,
            inventory_shift: false,
            inventory_control: false,
            inventory_alt: false,
            last_update: now,
            occluded: false,
            video,
            quit_application: false,
            frame_pacer: frame_pacer::FramePacer::new(video.max_fps, now),
            inactivity: frame_pacer::InactivityTracker::new(now),
            focus_pause: focus_pause::FocusPause::default(),
            #[cfg(debug_assertions)]
            stats_since: now,
            #[cfg(debug_assertions)]
            stats_tick: 0,
            #[cfg(debug_assertions)]
            frames: 0,
            #[cfg(debug_assertions)]
            total_frames: 0,
            #[cfg(debug_assertions)]
            smoke_test,
            error: None,
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn capture(&mut self, enabled: bool) {
        if !enabled {
            self.mouse_bindings.reset();
            self.session
                .submit_command(PlayerCommand::ClearGameplayKeys);
            self.session.submit_command(PlayerCommand::StopBreak);
            self.session.submit_command(PlayerCommand::StopUse);
        }
        let mut restored = false;
        let mut focused = false;
        if let Some(window) = &self.window {
            if enabled {
                match window
                    .set_cursor_grab(CursorGrabMode::Locked)
                    .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
                {
                    Ok(()) => {
                        window.set_cursor_visible(false);
                        restored = !self.captured;
                        focused = window.has_focus();
                        self.captured = true;
                    }
                    Err(error) => eprintln!("Could not capture the mouse: {error}"),
                }
            } else {
                let _ = window.set_cursor_grab(CursorGrabMode::None);
                window.set_cursor_visible(true);
                self.captured = false;
            }
        }
        if restored {
            self.held_keys.refresh_system_state(focused);
            self.input.restore_held_keys(&self.held_keys, self.video);
            self.session
                .submit_command(PlayerCommand::GameplayControl(self.inventory_control));
            self.input.submit(&mut self.session);
        }
    }

    fn apply_video(&mut self) {
        let old_fov_effect = self.video.fov_effect_scale;
        let old_sprint_window = self.video.sprint_window;
        let old_fullscreen = self.video.fullscreen;
        apply_game_video(
            self.ui.as_ref(),
            &mut self.video,
            &mut self.frame_pacer,
            self.renderer.as_mut(),
        );
        if self.video.fullscreen != old_fullscreen
            && let Some(window) = &self.window
        {
            apply_fullscreen(window, self.video.fullscreen);
        }
        if self.video.fov_effect_scale != old_fov_effect {
            self.session
                .set_fov_effect_scale(self.video.fov_effect_scale.value() as f32);
        }
        if self.video.sprint_window != old_sprint_window {
            self.session.set_sprint_window(self.video.sprint_window);
        }
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(ui) = &mut self.ui {
            ui.toggle_fullscreen();
            self.apply_video();
            save_game_video(self.ui.as_mut());
        } else {
            self.video.fullscreen = !self.video.fullscreen;
            if let Some(window) = &self.window {
                apply_fullscreen(window, self.video.fullscreen);
            }
            if let Err(error) = menu_settings::save_video(self.video) {
                eprintln!("Could not save video settings: {error:#}");
            }
        }
    }

    fn pause_action(&mut self, action: PauseAction, event_loop: &ActiveEventLoop) {
        self.apply_video();
        match action {
            PauseAction::SaveVideo => {
                save_game_video(self.ui.as_mut());
            }
            PauseAction::SaveSound => {
                save_game_sound(self.ui.as_mut());
            }
            PauseAction::Resume => {
                save_game_video(self.ui.as_mut());
                save_game_sound(self.ui.as_mut());
                if let Some(ui) = &mut self.ui {
                    ui.resume();
                }
                self.input.restore_after_screen(self.video);
                self.input.submit(&mut self.session);
                self.last_update = Instant::now();
                self.capture(true);
            }
            PauseAction::QuitToTitle => {
                finish_game_video(self.ui.as_mut());
                event_loop.exit();
            }
            PauseAction::None => {}
        }
        update_pause_ime(&self.window, &self.ui);
    }

    fn death_action(&mut self, action: death_ui::DeathAction, event_loop: &ActiveEventLoop) {
        match action {
            death_ui::DeathAction::Respawn => self.session.submit_command(PlayerCommand::Respawn),
            death_ui::DeathAction::QuitToTitle => {
                self.pause_action(PauseAction::QuitToTitle, event_loop)
            }
            death_ui::DeathAction::None => {}
        }
    }

    fn key(&mut self, code: KeyCode, pressed: bool, repeat: bool, event_loop: &ActiveEventLoop) {
        let snapshot = self.session.snapshot();
        let screen_open = self.ui.is_none()
            || self.inventory_wait.is_some()
            || snapshot.inventory.is_open()
            || snapshot.death.is_some()
            || self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.paused() || ui.chat_open());
        if self.focus_pause.key(code, pressed, screen_open) {
            self.video.pause_on_lost_focus = !self.video.pause_on_lost_focus;
            if let Some(ui) = &mut self.ui {
                ui.debug_focus_pause(self.video.pause_on_lost_focus, snapshot.tick);
                save_game_video(Some(ui));
            }
            return;
        }
        if snapshot.death.is_some() {
            if let Some(ui) = &mut self.ui {
                ui.sync_death(&snapshot);
                if pressed && !repeat {
                    let action = ui.death_key(code, self.inventory_shift);
                    self.death_action(action, event_loop);
                }
            }
            return;
        }
        if pressed
            && !repeat
            && self.ui.is_some()
            && ((code == KeyCode::KeyE && !self.ui.as_ref().is_some_and(GameUi::paused))
                || (code == KeyCode::Escape && snapshot.inventory.is_open()))
        {
            if self.inventory_wait.is_none() {
                self.inventory_wait = Some(snapshot.tick);
                if self
                    .ui
                    .as_mut()
                    .is_some_and(GameUi::inventory_pointer_cancel)
                {
                    self.session.submit_command(PlayerCommand::InventoryPointer(
                        InventoryPointerEvent::Cancel,
                    ));
                }
                self.session.submit_command(PlayerCommand::ToggleInventory);
                self.input.release_for_screen(self.video);
                self.input.submit(&mut self.session);
                self.capture(false);
            }
            return;
        }
        if self.inventory_wait.is_some() {
            return;
        }
        if self.session.snapshot().inventory.is_open() {
            if pressed
                && let Some(target) = inventory_swap_key(code)
                && let Some(slot) = self.ui.as_ref().and_then(GameUi::inventory_slot)
            {
                self.session
                    .submit_command(PlayerCommand::InventorySwap { slot, target });
                return;
            }
            if pressed
                && code == KeyCode::KeyQ
                && let Some(slot) = self.ui.as_ref().and_then(GameUi::inventory_slot)
            {
                self.session.submit_command(PlayerCommand::InventoryThrow {
                    slot,
                    all: self.inventory_control,
                });
            }
            return;
        }
        if self.ui.as_ref().is_some_and(GameUi::paused) {
            if pressed && (!repeat || matches!(code, KeyCode::ArrowLeft | KeyCode::ArrowRight)) {
                let action = self
                    .ui
                    .as_mut()
                    .unwrap()
                    .pause_key(code, self.inventory_shift);
                self.pause_action(action, event_loop);
            }
            return;
        }
        if pressed
            && !repeat
            && matches!(code, KeyCode::KeyT | KeyCode::Slash)
            && let Some(ui) = &mut self.ui
        {
            ui.open_chat(code == KeyCode::Slash);
            self.input.release_for_screen(self.video);
            self.input.submit(&mut self.session);
            self.capture(false);
            if let Some(window) = &self.window {
                window.set_ime_allowed(true);
            }
            update_chat_ime_area(&self.window, &self.ui);
            return;
        }
        if code == KeyCode::F5 && pressed && !repeat && self.ui.is_some() {
            self.third_person.perspective = self.third_person.perspective.next();
            return;
        }
        if code == KeyCode::F1 && pressed && !repeat {
            if let Some(ui) = &mut self.ui {
                ui.toggle_hud();
            }
            return;
        }
        if code == KeyCode::Escape && pressed && !repeat {
            if let Some(ui) = &mut self.ui {
                let paused = ui.toggle_pause();
                self.input.release_for_screen(self.video);
                self.input.submit(&mut self.session);
                self.capture(!paused);
                self.last_update = Instant::now();
            } else {
                self.capture(false);
            }
            return;
        }
        if let Some(command) = gameplay_key_command(code, pressed, self.captured) {
            self.session.submit_command(command);
            return;
        }
        match code {
            KeyCode::KeyW => self.input.forward = pressed,
            KeyCode::KeyS => self.input.back = pressed,
            KeyCode::KeyA => self.input.left = pressed,
            KeyCode::KeyD => self.input.right = pressed,
            KeyCode::Space => self.input.jump = pressed,
            KeyCode::ControlLeft => {
                self.input
                    .sprint
                    .set(true, pressed, repeat, self.video.toggle_sprint)
            }
            KeyCode::ControlRight => {
                self.input
                    .sprint
                    .set(false, pressed, repeat, self.video.toggle_sprint)
            }
            KeyCode::ShiftLeft => {
                self.input
                    .sneak
                    .set(true, pressed, repeat, self.video.toggle_sneak)
            }
            KeyCode::ShiftRight => {
                self.input
                    .sneak
                    .set(false, pressed, repeat, self.video.toggle_sneak)
            }
            _ => return,
        }
        self.input.submit(&mut self.session);
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(ui) = &mut self.ui {
            ui.advance_video_settings(Instant::now());
        }
        self.apply_video();
        #[cfg(debug_assertions)]
        let now = Instant::now();
        let snapshot = self.session.snapshot();
        let (player_yaw, player_pitch) = self.visual_look.angles(&snapshot);
        let camera = self.third_person.view(
            &snapshot,
            self.session.partial_tick(),
            player_yaw,
            player_pitch,
        );
        if let Some(renderer) = &mut self.renderer {
            renderer.set_detached_camera(self.third_person.perspective.detached());
            renderer.set_view_yaw(camera.yaw);
        }
        deliver_menu_screenshots(
            self.ui.as_mut(),
            self.menu_screenshots.as_deref(),
            snapshot.tick,
        );
        if let (Some(ui), Some(renderer)) = (&mut self.ui, &mut self.renderer) {
            while let Some(result) = renderer.take_screenshot_result() {
                ui.screenshot_result(result, snapshot.tick);
            }
        }
        if self.death_visible != snapshot.death.is_some() {
            self.death_visible = snapshot.death.is_some();
            self.inventory_wait = None;
            if self.death_visible {
                if let Some(ui) = &mut self.ui {
                    ui.close_chat();
                }
                if let Some(window) = &self.window {
                    window.set_ime_allowed(false);
                }
                self.input = InputState::default();
                self.capture(false);
            } else if !snapshot.inventory.is_open() && !self.ui.as_ref().is_some_and(GameUi::paused)
            {
                self.capture(true);
            }
        }
        if let Some(ui) = &mut self.ui {
            ui.sync_death(&snapshot);
        }
        if self.inventory_wait.is_some_and(|tick| snapshot.tick > tick) {
            self.inventory_wait = None;
        }
        if self.ui.is_some() && self.menu_open != snapshot.inventory.is_open() {
            self.menu_open = snapshot.inventory.is_open();
            if self.menu_open {
                self.input.release_for_screen(self.video);
                self.input.submit(&mut self.session);
                self.capture(false);
            } else if snapshot.death.is_none() && !self.ui.as_ref().is_some_and(GameUi::paused) {
                self.input.restore_after_screen(self.video);
                self.input.submit(&mut self.session);
                self.capture(true);
            }
        }
        if let (Some(ui), Some(renderer), Some(window)) =
            (&mut self.ui, &mut self.renderer, &self.window)
        {
            let size = window.inner_size();
            let mut time_environment = |_| {
                self.demo_time
                    .as_ref()
                    .map_or_else(clock_motion::Environment::default, |time| {
                        time.sample(snapshot.game_time)
                    })
            };
            if let Err(error) = ui.draw(
                renderer,
                (size.width, size.height),
                &snapshot,
                snapshot.origin,
                self.session.partial_tick(),
                None,
                Some(&mut time_environment),
            ) {
                self.fail(event_loop, error);
                return;
            }
            renderer.update_local_player(
                ui.player_skin(),
                &snapshot,
                snapshot.origin,
                self.session.partial_tick(),
                player_yaw,
                player_pitch,
                false,
            );
        }
        if let Some(renderer) = &mut self.renderer
            && let Err(error) = renderer.render(
                &snapshot,
                self.session.partial_tick(),
                camera.eye.as_vec3(),
                camera.direction,
            )
        {
            self.fail(event_loop, error);
            #[cfg(debug_assertions)]
            return;
        }
        #[cfg(debug_assertions)]
        {
            self.frames += 1;
            self.total_frames += 1;
            if self.smoke_test && self.total_frames >= 3 {
                println!("Graphics smoke test passed: {} frames", self.total_frames);
                event_loop.exit();
                return;
            }
            let stats_time = now.saturating_duration_since(self.stats_since);
            if stats_time >= Duration::from_secs(1) {
                if let (Some(window), Some(renderer)) = (&self.window, &self.renderer) {
                    let fps = self.frames as f64 / stats_time.as_secs_f64();
                    let tps = (snapshot.tick - self.stats_tick) as f64 / stats_time.as_secs_f64();
                    window.set_title(&format!("Minecraft Native | {} | {:.0} FPS / {:.1} TPS | {:?} [1-9] | click to play, Esc releases mouse", renderer.backend_name, fps, tps, snapshot.selected_block));
                }
                self.frames = 0;
                self.stats_tick = snapshot.tick;
                self.stats_since = now;
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_fullscreen(fullscreen_mode(self.video.fullscreen))
            .with_title("Minecraft 26.3")
            .with_inner_size(winit::dpi::LogicalSize::new(1280, 720))
            .with_min_inner_size(winit::dpi::LogicalSize::new(320, 240));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                self.fail(event_loop, error.into());
                return;
            }
        };
        if let Some(screenshots) = &self.menu_screenshots {
            screenshots.set_window(&window);
        }
        let mut renderer = match Renderer::new(
            Arc::clone(&window),
            &self.atlas,
            self.ui.as_ref().map(GameUi::breaking_textures),
            self.ui.as_ref().map(GameUi::item_textures),
            self.ui.as_ref().map(GameUi::experience_orb_texture),
            self.ui.as_ref().map(GameUi::item_glint_texture),
            self.video.vsync,
        ) {
            Ok(renderer) => renderer,
            Err(error) => {
                self.fail(event_loop, error);
                return;
            }
        };
        renderer.set_fov(self.video.fov);
        renderer.set_view_bobbing(self.video.view_bobbing);
        renderer.set_damage_tilt_strength(self.video.damage_tilt_strength.value());
        #[cfg(debug_assertions)]
        println!("Graphics backend: {}", renderer.backend_name);
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.last_update = Instant::now();
        self.frame_pacer = frame_pacer::FramePacer::new(self.video.max_fps, self.last_update);
        self.inactivity = frame_pacer::InactivityTracker::new(self.last_update);
        #[cfg(debug_assertions)]
        {
            self.stats_since = self.last_update;
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self
            .window
            .as_ref()
            .is_none_or(|window| window.id() != window_id)
        {
            return;
        }
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::CursorMoved { .. }
        ) {
            let now = Instant::now();
            if self.inactivity.input(now, self.video.inactivity_fps_limit) {
                self.frame_pacer.set_limit(self.video.max_fps, now);
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                finish_game_video(self.ui.as_mut());
                self.quit_application = true;
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size);
                }
                if let Some(ui) = &mut self.ui {
                    ui.resize((size.width, size.height));
                }
                update_chat_ime_area(&self.window, &self.ui);
                if let Some(window) = &self.window {
                    update_language_ime_area(window, self.ui.as_ref());
                }
            }
            WindowEvent::Occluded(occluded) => self.occluded = occluded,
            WindowEvent::ModifiersChanged(modifiers) => {
                self.inventory_shift = modifiers.state().shift_key();
                self.inventory_control = modifiers.state().control_key();
                self.session
                    .submit_command(PlayerCommand::GameplayControl(self.inventory_control));
                self.inventory_alt = modifiers.state().alt_key();
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(ui) = &mut self.ui {
                    ui.cursor_moved(position.x, position.y);
                    if let Some(slot) = ui.inventory_pointer_move() {
                        self.session.submit_command(PlayerCommand::InventoryPointer(
                            InventoryPointerEvent::Move { slot },
                        ));
                    }
                }
                update_chat_ime_area(&self.window, &self.ui);
                self.apply_video();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = mouse_scroll::scaled_axes(mouse_scroll::event_axes(delta), self.video);
                if let Some(ui) = &mut self.ui
                    && ui.chat_open()
                {
                    let steps = amount.1.signum() as i32 * if self.inventory_shift { 1 } else { 7 };
                    ui.chat_scroll(steps);
                } else if self.ui.as_ref().is_some_and(GameUi::paused) {
                    if let Some(ui) = &mut self.ui {
                        ui.pause_scroll(amount.1);
                    }
                } else {
                    let snapshot = self.session.snapshot();
                    if self.captured && snapshot.death.is_none() && !snapshot.inventory.is_open() {
                        if let Some(command) = self.hotbar_scroll.game_command(
                            amount,
                            snapshot.game_mode,
                            snapshot.inventory.selected(),
                        ) {
                            self.session.submit_command(command);
                        }
                    }
                }
            }
            WindowEvent::Focused(focused) => {
                self.focus_pause.focus_changed(focused, Instant::now());
                if focused {
                    if self.inventory_wait.is_none()
                        && !self.session.snapshot().inventory.is_open()
                        && !self
                            .ui
                            .as_ref()
                            .is_some_and(|ui| ui.paused() || ui.chat_open())
                    {
                        self.input.restore_after_screen(self.video);
                        self.input.submit(&mut self.session);
                    }
                    return;
                }
                self.held_keys = toggle_key::HeldMovementKeys::default();
                self.inventory_shift = false;
                self.inventory_control = false;
                self.session
                    .submit_command(PlayerCommand::GameplayControl(false));
                self.inventory_alt = false;
                self.input.release_for_screen(self.video);
                self.input.submit(&mut self.session);
                self.capture(false);
                if let Some(ui) = &mut self.ui {
                    ui.chat_release();
                    if ui.inventory_pointer_cancel() {
                        self.session.submit_command(PlayerCommand::InventoryPointer(
                            InventoryPointerEvent::Cancel,
                        ));
                    }
                    ui.recipe_book_unfocus();
                    ui.pause_cancel();
                }
            }
            WindowEvent::Ime(ime) => {
                if let Some(ui) = &mut self.ui
                    && ui.language_search_focused()
                {
                    ui.language_ime(ime);
                    if let Some(window) = &self.window {
                        update_language_ime_area(window, self.ui.as_ref());
                    }
                    return;
                }
                if let Some(ui) = &mut self.ui
                    && ui.chat_open()
                {
                    match ime {
                        winit::event::Ime::Preedit(text, _) => ui.chat_preedit(text),
                        winit::event::Ime::Commit(text) => {
                            if !text.is_empty() {
                                ui.chat_text(&text);
                            }
                        }
                        winit::event::Ime::Disabled => ui.chat_preedit(String::new()),
                        winit::event::Ime::Enabled => {}
                    }
                }
                update_chat_ime_area(&self.window, &self.ui);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    self.held_keys
                        .update(code, event.state == ElementState::Pressed);
                }
                if screenshot_shortcut(event.physical_key, event.state, event.repeat) {
                    request_game_screenshot(&self.ui, &mut self.renderer);
                    return;
                }
                if fullscreen_shortcut(event.physical_key, event.state, event.repeat) {
                    self.toggle_fullscreen();
                    return;
                }
                if event.state == ElementState::Pressed
                    && let PhysicalKey::Code(code) = event.physical_key
                    && let Some(ui) = &mut self.ui
                    && ui.language_search_focused()
                {
                    let mut clipboard = clipboard::SystemClipboard::new(self.window.as_deref());
                    if ui.language_input_key(
                        code,
                        event.text.as_deref(),
                        self.inventory_control,
                        self.inventory_shift,
                        self.inventory_alt,
                        &mut clipboard,
                    ) {
                        if let Some(window) = &self.window {
                            update_language_ime_area(window, self.ui.as_ref());
                        }
                        return;
                    }
                }
                if let Some(ui) = &mut self.ui
                    && ui.chat_open()
                {
                    let mut clipboard = clipboard::SystemClipboard::new(self.window.as_deref());
                    if handle_chat_clipboard_shortcut(
                        ui,
                        &event.logical_key,
                        event.state,
                        self.inventory_control,
                        self.inventory_shift,
                        self.inventory_alt,
                        &mut clipboard,
                    ) {
                        update_chat_ime_area(&self.window, &self.ui);
                        return;
                    }
                    let closed = handle_chat_key(
                        ui,
                        event.physical_key,
                        event.state,
                        event.text.as_deref(),
                        self.inventory_control,
                        self.inventory_shift,
                        self.inventory_alt,
                        self.session.snapshot().tick,
                    );
                    if let Some(command) = ui.take_chat_command() {
                        self.session.submit_command(command);
                    }
                    if closed {
                        if let Some(window) = &self.window {
                            window.set_ime_allowed(false);
                        }
                        self.input.restore_after_screen(self.video);
                        self.input.submit(&mut self.session);
                        self.capture(true);
                    } else {
                        update_chat_ime_area(&self.window, &self.ui);
                    }
                    return;
                }
                if let PhysicalKey::Code(code) = event.physical_key {
                    if self.session.snapshot().death.is_none()
                        && self.session.snapshot().inventory.is_open()
                        && event.state == ElementState::Pressed
                    {
                        if code == KeyCode::Escape
                            && let Some(BookAction::Settings { open, filtering }) =
                                self.ui.as_mut().and_then(GameUi::recipe_book_escape)
                        {
                            self.session
                                .submit_command(PlayerCommand::RecipeBookSettings {
                                    open,
                                    filtering,
                                });
                            return;
                        }
                        if let Some(ui) = &mut self.ui
                            && ui.recipe_book_captures_text()
                            && code != KeyCode::Escape
                        {
                            if code == KeyCode::Backspace {
                                ui.recipe_book_backspace();
                            } else if !self.inventory_control
                                && let Some(text) = &event.text
                            {
                                ui.recipe_book_input(text);
                            }
                            return;
                        }
                    }
                    self.key(
                        code,
                        event.state == ElementState::Pressed,
                        event.repeat,
                        event_loop,
                    );
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button,
                ..
            } => {
                if let Some(ui) = &mut self.ui
                    && ui.chat_open()
                {
                    if button == MouseButton::Left {
                        ui.chat_release();
                    }
                    return;
                }
                if self.session.snapshot().death.is_some() {
                    return;
                }
                if button == MouseButton::Left && self.ui.as_ref().is_some_and(GameUi::paused) {
                    if let Some(ui) = &mut self.ui {
                        ui.pause_release();
                    }
                } else if self.session.snapshot().inventory.is_open() {
                    let button = match button {
                        MouseButton::Left => Some(ClickButton::Primary),
                        MouseButton::Right => Some(ClickButton::Secondary),
                        _ => None,
                    };
                    if let Some(button) = button
                        && let Some(target) =
                            self.ui.as_mut().and_then(GameUi::inventory_pointer_release)
                    {
                        self.session.submit_command(PlayerCommand::InventoryPointer(
                            InventoryPointerEvent::Release {
                                target,
                                button,
                                shift: self.inventory_shift,
                            },
                        ));
                    }
                } else if self.captured && !self.ui.as_ref().is_some_and(GameUi::paused) {
                    match button {
                        MouseButton::Left => self.mouse_bindings.attack(
                            &mut self.session,
                            false,
                            self.video.toggle_attack,
                        ),
                        MouseButton::Right => self.mouse_bindings.use_item(
                            &mut self.session,
                            false,
                            self.video.toggle_use,
                        ),
                        _ => {}
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button,
                ..
            } => {
                if let Some(ui) = &mut self.ui
                    && ui.chat_open()
                {
                    if button == MouseButton::Left {
                        handle_chat_click(ui, self.inventory_shift, self.window.as_deref());
                    }
                    update_chat_ime_area(&self.window, &self.ui);
                    return;
                }
                let snapshot = self.session.snapshot();
                if snapshot.death.is_some() {
                    if button == MouseButton::Left
                        && let Some(ui) = &mut self.ui
                    {
                        ui.sync_death(&snapshot);
                        let action = ui.death_click();
                        self.death_action(action, event_loop);
                    }
                    return;
                }
                if self.inventory_wait.is_some() {
                    return;
                }
                if self.session.snapshot().inventory.is_open() {
                    if self
                        .ui
                        .as_ref()
                        .is_some_and(GameUi::inventory_pointer_active)
                    {
                        return;
                    }
                    if let Some(button) = match button {
                        MouseButton::Left => Some(ClickButton::Primary),
                        MouseButton::Right => Some(ClickButton::Secondary),
                        _ => None,
                    } {
                        let snapshot = self.session.snapshot();
                        let action = self
                            .ui
                            .as_mut()
                            .map(|ui| {
                                ui.recipe_book_click(
                                    button,
                                    self.inventory_shift,
                                    &snapshot.inventory,
                                )
                            })
                            .unwrap_or(BookAction::None);
                        match action {
                            BookAction::None => {}
                            BookAction::Consumed => return,
                            BookAction::Settings { open, filtering } => {
                                self.session
                                    .submit_command(PlayerCommand::RecipeBookSettings {
                                        open,
                                        filtering,
                                    });
                                return;
                            }
                            BookAction::Place {
                                recipe,
                                use_max,
                                close,
                                filtering,
                            } => {
                                self.session.submit_command(PlayerCommand::RecipeBookPlace {
                                    recipe,
                                    use_max,
                                });
                                if close {
                                    self.session.submit_command(
                                        PlayerCommand::RecipeBookSettings {
                                            open: false,
                                            filtering,
                                        },
                                    );
                                }
                                return;
                            }
                        }
                        if let Some(target) = self
                            .ui
                            .as_mut()
                            .and_then(|ui| ui.inventory_pointer_press(button))
                        {
                            self.session.submit_command(PlayerCommand::InventoryPointer(
                                InventoryPointerEvent::Press {
                                    target,
                                    button,
                                    shift: self.inventory_shift,
                                },
                            ));
                        }
                    }
                } else if self.ui.as_ref().is_some_and(GameUi::paused) {
                    if button == MouseButton::Left {
                        let action = self
                            .ui
                            .as_mut()
                            .map(GameUi::click)
                            .unwrap_or(PauseAction::None);
                        self.pause_action(action, event_loop);
                    }
                } else if !self.captured {
                    self.capture(true);
                } else {
                    match button {
                        MouseButton::Left => self.mouse_bindings.attack(
                            &mut self.session,
                            true,
                            self.video.toggle_attack,
                        ),
                        MouseButton::Middle => {
                            self.session.submit_command(PlayerCommand::PickBlock)
                        }
                        MouseButton::Right => {
                            self.mouse_bindings.use_item(
                                &mut self.session,
                                true,
                                self.video.toggle_use,
                            );
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if self.captured
            && let DeviceEvent::MouseMotion { delta } = event
        {
            let now = Instant::now();
            if self.inactivity.input(now, self.video.inactivity_fps_limit) {
                self.frame_pacer.set_limit(self.video.max_fps, now);
            }
            let (yaw, pitch) = mouse_look::look_delta(delta, self.video);
            self.visual_look.turn(&self.session.snapshot(), yaw, pitch);
            self.session
                .submit_command(PlayerCommand::Look { yaw, pitch });
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(ui) = &mut self.ui {
            ui.poll_language_load();
        }
        let now = Instant::now();
        if self.ui.is_some()
            && self
                .focus_pause
                .should_pause(now, false, self.video.pause_on_lost_focus)
        {
            let snapshot = self.session.snapshot();
            let screen_open = self
                .ui
                .as_ref()
                .is_some_and(|ui| ui.paused() || ui.chat_open())
                || snapshot.inventory.is_open()
                || snapshot.death.is_some()
                || self.inventory_wait.is_some();
            if self
                .focus_pause
                .should_pause(now, screen_open, self.video.pause_on_lost_focus)
            {
                self.ui.as_mut().unwrap().toggle_pause();
                self.capture(false);
            }
        }
        if let Some(window) = &self.window {
            if !self.ui.as_ref().is_some_and(GameUi::paused) {
                self.session
                    .update(now.saturating_duration_since(self.last_update));
            }
            let snapshot = self.session.snapshot();
            let particles = self.session.take_consume_particles();
            let item_water_entries = self.session.take_item_water_entries();
            if let Some(ui) = &mut self.ui {
                ui.queue_item_water_entries(item_water_entries);
                ui.update_drown_particles(&snapshot, Vec::new());
                ui.update_splash_particles(&snapshot);
                ui.update_consume_particles(&snapshot, particles);
            }
            if let Some(audio) = &self.audio {
                let (yaw, pitch) = self.visual_look.angles(&snapshot);
                let camera =
                    self.third_person
                        .view(&snapshot, self.session.partial_tick(), yaw, pitch);
                let eye = camera.eye + snapshot.origin.as_dvec3();
                let yaw = camera.yaw;
                if self.audio_listener != Some((eye, yaw)) {
                    audio.set_listener(eye, yaw);
                    self.audio_listener = Some((eye, yaw));
                }
                for sound in self.session.take_pickup_sounds() {
                    audio.play_pickup(sound);
                }
                for sound in self.session.take_consume_sounds() {
                    audio.consume(sound);
                }
                for sound in self.session.take_extinguish_sounds() {
                    audio.extinguish(sound);
                }
            } else {
                self.session.take_pickup_sounds();
                self.session.take_consume_sounds();
                self.session.take_extinguish_sounds();
            }
            self.last_update = now;
            let size = window.inner_size();
            if self.occluded || size.width == 0 || size.height == 0 {
                event_loop
                    .set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(50)));
            } else {
                let fps = self.inactivity.limit(
                    now,
                    self.video.inactivity_fps_limit,
                    self.video.max_fps,
                    false,
                    false,
                );
                self.frame_pacer.set_limit(fps, now);
                if self.frame_pacer.due(now) {
                    window.request_redraw();
                }
                if let Some(deadline) = self.frame_pacer.deadline() {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        deadline.min(now + Duration::from_millis(50)),
                    ));
                } else {
                    event_loop.set_control_flow(ControlFlow::Poll);
                }
            }
        }
    }
}

#[cfg(test)]
mod gameplay_key_tests {
    use super::*;
    use native_session::{GameSession, inventory::PlayerSlot};

    #[test]
    fn repeated_gameplay_keys_submit_each_click_on_a_tick() {
        let mut session = LocalSession::demo();
        let original = session
            .snapshot()
            .inventory
            .slot(PlayerSlot::Storage(0))
            .cloned();
        assert!(original.is_some());
        for expected_offhand in [true, false, true] {
            // The second and third presses represent OS repeat events.
            let command = gameplay_key_command(KeyCode::KeyF, true, true).unwrap();
            session.submit_command(command);
            session.update(Duration::from_millis(50));
            assert_eq!(
                session
                    .snapshot()
                    .inventory
                    .slot(PlayerSlot::Offhand)
                    .is_some(),
                expected_offhand
            );
        }
        for (code, selected) in [
            (KeyCode::Digit1, 0),
            (KeyCode::Digit2, 1),
            (KeyCode::Digit1, 0),
        ] {
            session.submit_command(gameplay_key_command(code, true, true).unwrap());
            session.update(Duration::from_millis(50));
            assert_eq!(session.snapshot().inventory.selected(), selected);
        }
        assert!(gameplay_key_command(KeyCode::KeyF, false, true).is_none());
        assert!(gameplay_key_command(KeyCode::KeyF, true, false).is_none());
        assert!(matches!(
            gameplay_key_command(KeyCode::KeyQ, true, true),
            Some(PlayerCommand::GameplayKey(
                native_session::GameplayKey::Drop
            ))
        ));
    }
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;
    #[test]
    fn fullscreen_key_toggles_once_per_press() {
        assert!(fullscreen_shortcut(
            PhysicalKey::Code(KeyCode::F11),
            ElementState::Pressed,
            false
        ));
        assert!(!fullscreen_shortcut(
            PhysicalKey::Code(KeyCode::F11),
            ElementState::Pressed,
            true
        ));
        assert!(!fullscreen_shortcut(
            PhysicalKey::Code(KeyCode::F11),
            ElementState::Released,
            false
        ));
        assert!(!fullscreen_shortcut(
            PhysicalKey::Code(KeyCode::F10),
            ElementState::Pressed,
            false
        ));
        assert!(fullscreen_mode(false).is_none());
        assert!(matches!(
            fullscreen_mode(true),
            Some(winit::window::Fullscreen::Borderless(None))
        ));
    }
}

#[cfg(test)]
mod chat_shortcut_tests {
    use super::*;

    #[derive(Default)]
    struct MockClipboard {
        value: String,
        fail_write: bool,
        fail_read: bool,
    }
    impl crate::clipboard::Clipboard for MockClipboard {
        fn read(&mut self) -> anyhow::Result<String> {
            if self.fail_read {
                anyhow::bail!("unavailable");
            }
            Ok(self.value.clone())
        }
        fn write(&mut self, text: &str) -> anyhow::Result<()> {
            if self.fail_write {
                anyhow::bail!("unavailable");
            }
            self.value = text.into();
            Ok(())
        }
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn clipboard_shortcuts_use_logical_keys_and_preserve_selection_on_failure() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut ui = GameUi::new(Arc::new(MenuAssets::load(&game, &[]).unwrap()));
        let mut clipboard = MockClipboard::default();
        let shortcut = |ui: &mut GameUi,
                        clipboard: &mut MockClipboard,
                        letter: &str,
                        shift: bool,
                        alt: bool| {
            handle_chat_clipboard_shortcut(
                ui,
                &winit::keyboard::Key::Character(letter.into()),
                ElementState::Pressed,
                true,
                shift,
                alt,
                clipboard,
            )
        };
        ui.open_chat(false);
        ui.chat_text("한글 😀");
        assert!(shortcut(&mut ui, &mut clipboard, "a", false, false));
        assert_eq!(ui.chat_selected_text(), "한글 😀");
        assert!(!shortcut(&mut ui, &mut clipboard, "c", true, false));
        assert!(!shortcut(&mut ui, &mut clipboard, "c", false, true));
        assert!(shortcut(&mut ui, &mut clipboard, "c", false, false));
        assert_eq!(clipboard.value, "한글 😀");
        clipboard.fail_write = true;
        assert!(shortcut(&mut ui, &mut clipboard, "x", false, false));
        assert_eq!(ui.chat_selected_text(), "한글 😀");
        clipboard.fail_write = false;
        assert!(shortcut(&mut ui, &mut clipboard, "x", false, false));
        assert_eq!(ui.chat_selected_text(), "");
        assert!(shortcut(&mut ui, &mut clipboard, "v", false, false));
        assert!(shortcut(&mut ui, &mut clipboard, "a", false, false));
        assert_eq!(ui.chat_selected_text(), "한글 😀");
        clipboard.fail_read = true;
        assert!(shortcut(&mut ui, &mut clipboard, "v", false, false));
        assert_eq!(ui.chat_selected_text(), "한글 😀");
        clipboard.fail_read = false;
        clipboard.value.clear();
        assert!(shortcut(&mut ui, &mut clipboard, "v", false, false));
        assert_eq!(ui.chat_selected_text(), "");
        ui.chat_text("after");
        assert!(shortcut(&mut ui, &mut clipboard, "a", false, false));
        assert_eq!(ui.chat_selected_text(), "after");
        assert!(!handle_chat_key(
            &mut ui,
            PhysicalKey::Code(KeyCode::KeyQ),
            ElementState::Pressed,
            Some("@"),
            true,
            false,
            true,
            0,
        ));
        assert!(shortcut(&mut ui, &mut clipboard, "a", false, false));
        assert_eq!(ui.chat_selected_text(), "@");
    }
}

#[cfg(test)]
mod world_open_tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use native_persistence::nbt::{self, TagType};
    use std::io::Write;

    #[test]
    fn initial_spawn_preloads_every_possible_collision_chunk_without_large_squares() {
        use native_session::world_spawn::WorldSpawnCandidates;
        for radius in [0, 1, 8, 10, 16, 100, 500, 1_000_000] {
            let origin = IVec3::new(8, 64, 8);
            let candidates = WorldSpawnCandidates::new(origin, radius, 2_000_000.0, 0).unwrap();
            let chunks = initial_spawn_chunk_positions(origin, Some(&candidates)).unwrap();
            for offset in [
                0,
                candidates.candidate_count() / 2,
                candidates.candidate_count() - 1,
            ] {
                for (x, z) in
                    WorldSpawnCandidates::new(origin, radius, 2_000_000.0, offset).unwrap()
                {
                    for dx in [-2, 2] {
                        for dz in [-2, 2] {
                            assert!(
                                chunks.contains(&ChunkPos {
                                    x: (x + dx).div_euclid(16),
                                    z: (z + dz).div_euclid(16)
                                }),
                                "radius={radius}, offset={offset}"
                            );
                        }
                    }
                }
            }
            if radius == 500 {
                // The previous square loaded 65×65 chunks; even adding the
                // initial 3×3 area, the candidate set needs fewer than 100.
                assert!(chunks.len() + 9 < 100);
            }
            if radius == 1_000_000 {
                assert!(chunks.len() + 9 < 100);
            }
        }
        assert!(initial_spawn_chunk_positions(IVec3::new(i32::MAX, 0, 0), None).is_err());
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn saved_player_dimension_selects_the_matching_world_data() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let parent = tempfile::tempdir().unwrap();
        fn gzip(path: &std::path::Path, tag: &NamedTag) -> Vec<u8> {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(tag).unwrap()).unwrap();
            let bytes = encoder.finish().unwrap();
            std::fs::write(path, &bytes).unwrap();
            bytes
        }
        for (index, name, expected_type, new_player) in [
            (0, "minecraft:overworld", "minecraft:overworld", false),
            (1, "minecraft:the_nether", "minecraft:the_nether", false),
            (2, "minecraft:the_end", "minecraft:the_end", false),
            (3, "example:custom/nested", "minecraft:the_nether", false),
            (4, "minecraft:overworld", "minecraft:overworld", true),
            (5, "minecraft:overworld", "minecraft:overworld", true),
            (6, "minecraft:overworld", "minecraft:overworld", true),
            (7, "minecraft:overworld", "minecraft:overworld", true),
            (8, "example:custom/inline", "[unregistered]", false),
        ] {
            let root = parent.path().join(format!("world-{index}"));
            std::fs::create_dir_all(&root).unwrap();
            let spawn_radius = match index {
                5 => 500,
                6 => 1_000_000,
                _ => 0,
            };
            let mut level_data = vec![("DataVersion".into(), Tag::Int(5023))];
            if new_player {
                level_data.push((
                    "spawn".into(),
                    Tag::Compound(vec![
                        ("dimension".into(), Tag::String(name.into())),
                        ("pos".into(), Tag::IntArray(vec![8, 65, 8])),
                        ("yaw".into(), Tag::Float(90.0)),
                        ("pitch".into(), Tag::Float(20.0)),
                    ]),
                ));
            } else {
                level_data.push(("singleplayer_uuid".into(), Tag::IntArray(vec![0, 0, 0, 1])));
            }
            let level = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![("Data".into(), Tag::Compound(level_data))]),
            };
            let level_path = root.join("level.dat");
            let level_bytes = gzip(&level_path, &level);
            let player = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    ("Dimension".into(), Tag::String(name.into())),
                    (
                        "Pos".into(),
                        Tag::List {
                            element_type: TagType::Double,
                            values: vec![Tag::Double(8.5), Tag::Double(65.0), Tag::Double(8.5)],
                        },
                    ),
                    (
                        "Rotation".into(),
                        Tag::List {
                            element_type: TagType::Float,
                            values: vec![Tag::Float(0.0), Tag::Float(0.0)],
                        },
                    ),
                ]),
            };
            let player_path = root.join("players/data/00000000-0000-0000-0000-000000000001.dat");
            let player_bytes = (!new_player).then(|| gzip(&player_path, &player));
            if new_player {
                let rules = NamedTag {
                    name: "".into(),
                    value: Tag::Compound(vec![
                        ("DataVersion".into(), Tag::Int(5023)),
                        (
                            "data".into(),
                            Tag::Compound(vec![(
                                "minecraft:respawn_radius".into(),
                                Tag::Int(spawn_radius),
                            )]),
                        ),
                    ]),
                };
                gzip(&root.join("data/minecraft/game_rules.dat"), &rules);
            }
            let settings_path = root.join("data/minecraft/world_gen_settings.dat");
            let settings = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    (
                        "data".into(),
                        Tag::Compound(vec![
                            ("seed".into(), Tag::Long(42)),
                            (
                                "dimensions".into(),
                                Tag::Compound(vec![(
                                    name.into(),
                                    Tag::Compound(vec![
                                        (
                                            "type".into(),
                                            if index == 8 {
                                                Tag::Compound(vec![
                                                    ("min_y".into(), Tag::Int(0)),
                                                    ("height".into(), Tag::Int(256)),
                                                    ("has_skylight".into(), Tag::Byte(0)),
                                                    ("has_ceiling".into(), Tag::Byte(1)),
                                                    ("ambient_light".into(), Tag::Float(0.1)),
                                                    (
                                                        "cardinal_light".into(),
                                                        Tag::String("nether".into()),
                                                    ),
                                                    ("skybox".into(), Tag::String("none".into())),
                                                    (
                                                        "attributes".into(),
                                                        Tag::Compound(vec![
                                                        (
                                                            "minecraft:gameplay/fast_lava".into(),
                                                            Tag::Byte(1),
                                                        ),
                                                        (
                                                            "minecraft:gameplay/water_evaporates"
                                                                .into(),
                                                            Tag::Byte(1),
                                                        ),
                                                    ]),
                                                    ),
                                                ])
                                            } else {
                                                Tag::String(expected_type.into())
                                            },
                                        ),
                                        ("generator".into(), Tag::Compound(vec![])),
                                    ]),
                                )]),
                            ),
                        ]),
                    ),
                ]),
            };
            let settings_bytes = gzip(&settings_path, &settings);
            let chunk = NamedTag {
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
                            ])],
                        },
                    ),
                ]),
            };
            let dimension = DimensionId::parse(name).unwrap();
            let region_directory = root
                .join("dimensions")
                .join(&dimension.namespace)
                .join(&dimension.path)
                .join("region");
            std::fs::create_dir_all(&region_directory).unwrap();
            let positions = if (5..=6).contains(&index) {
                let origin = IVec3::new(8, 65, 8);
                let candidates = native_session::world_spawn::WorldSpawnCandidates::new(
                    origin,
                    spawn_radius,
                    29_999_976.0,
                    0,
                )
                .unwrap();
                let mut positions =
                    initial_spawn_chunk_positions(origin, Some(&candidates)).unwrap();
                for x in -1..=1 {
                    for z in -1..=1 {
                        positions.insert(ChunkPos { x, z });
                    }
                }
                assert!(positions.len() < 100);
                positions
            } else {
                BTreeSet::from([ChunkPos { x: 0, z: 0 }])
            };
            let mut regions = BTreeMap::<(i32, i32), Vec<(ChunkPos, Vec<u8>)>>::new();
            for pos in positions {
                let mut document = chunk.clone();
                let Tag::Compound(fields) = &mut document.value else {
                    unreachable!()
                };
                fields
                    .iter_mut()
                    .find(|(key, _)| key.matches("xPos"))
                    .unwrap()
                    .1 = Tag::Int(pos.x);
                fields
                    .iter_mut()
                    .find(|(key, _)| key.matches("zPos"))
                    .unwrap()
                    .1 = Tag::Int(pos.z);
                let encoded = nbt::write(&document).unwrap();
                assert!(encoded.len() + 5 < 4096);
                regions
                    .entry((pos.x.div_euclid(32), pos.z.div_euclid(32)))
                    .or_default()
                    .push((pos, encoded));
            }
            let mut originals = Vec::new();
            for ((rx, rz), records) in regions {
                let mut region = vec![0u8; (2 + records.len()) * 4096];
                for (number, (pos, encoded)) in records.into_iter().enumerate() {
                    let slot = pos.x.rem_euclid(32) as usize + 32 * pos.z.rem_euclid(32) as usize;
                    let sector = number + 2;
                    region[slot * 4..slot * 4 + 4]
                        .copy_from_slice(&(((sector as u32) << 8) | 1).to_be_bytes());
                    let at = sector * 4096;
                    region[at..at + 4].copy_from_slice(&((encoded.len() + 1) as u32).to_be_bytes());
                    region[at + 4] = 3;
                    region[at + 5..at + 5 + encoded.len()].copy_from_slice(&encoded);
                }
                let path = region_directory.join(format!("r.{rx}.{rz}.mca"));
                std::fs::write(&path, &region).unwrap();
                originals.push((path, region));
            }
            if index == 4 {
                // This unrelated neighboring chunk has a location entry past
                // EOF. The first spawn is safely inside chunk 0, 0 and must
                // not require reading the corrupt neighbor.
                let mut corrupt = vec![0u8; 8192];
                corrupt[1023 * 4..1023 * 4 + 4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
                let path = region_directory.join("r.-1.-1.mca");
                std::fs::write(&path, &corrupt).unwrap();
                originals.push((path, corrupt));
            }
            if index == 7 {
                let (path, region) = &mut originals[0];
                region[0..4].copy_from_slice(&((4u32 << 8) | 1).to_be_bytes());
                std::fs::write(path, region).unwrap();
            }
            let prepared = prepare_existing_world(
                &root,
                &game,
                &[],
                ViewOptions {
                    dimension: None,
                    chunk: None,
                    radius: 1,
                    smoke_test: false,
                    block_report: None,
                    play: true,
                    video: menu_settings::VideoSettings::default(),
                },
                None,
            );
            if index == 7 {
                let error = match prepared {
                    Ok(_) => panic!("corrupt required spawn chunk must fail"),
                    Err(error) => error,
                };
                assert!(format!("{error:#}").contains("cannot read initial spawn chunk 0, 0"));
                for (path, region) in originals {
                    assert_eq!(std::fs::read(path).unwrap(), region);
                }
                continue;
            }
            let prepared = prepared.unwrap();
            let PreparedWorld::Play(prepared) = prepared else {
                panic!("expected play session")
            };
            let snapshot = prepared.session.snapshot();
            let loaded = snapshot.world.loaded().unwrap();
            assert_eq!(loaded.dimension, name);
            if index == 0 {
                let settings = prepared
                    .session
                    .natural_spawn_settings_at(IVec3::new(8, 4, 8))
                    .expect("prepared session must resolve natural spawn attributes");
                assert!(
                    settings
                        .category(native_resources::entity_category::EntityCategory::Creature)
                        .is_some_and(|spawns| !spawns.is_empty())
                );
            }
            if index == 8 {
                assert!(loaded.dimension_type.is_none());
                let definition: serde_json::Value =
                    serde_json::from_str(loaded.inline_dimension_type.as_deref().unwrap()).unwrap();
                assert_eq!(definition["has_skylight"], false);
                assert_eq!(
                    definition["attributes"]["minecraft:gameplay/fast_lava"],
                    true
                );
                assert_eq!(
                    definition["attributes"]["minecraft:gameplay/water_evaporates"],
                    true
                );
            } else {
                assert_eq!(loaded.dimension_type.as_deref(), Some(expected_type));
            }
            let block_x = if (5..=6).contains(&index) {
                snapshot.player.position.x.floor() as i32
            } else {
                0
            };
            let block_z = if (5..=6).contains(&index) {
                snapshot.player.position.z.floor() as i32
            } else {
                0
            };
            assert_eq!(
                loaded.block(block_x, 0, block_z).unwrap().name,
                "minecraft:stone"
            );
            assert_eq!(
                snapshot.player.position.y,
                if new_player { 16.0 } else { 65.0 }
            );
            if new_player {
                if index >= 5 {
                    let origin = IVec3::new(8, 65, 8);
                    let candidates = native_session::world_spawn::WorldSpawnCandidates::new(
                        origin,
                        spawn_radius,
                        29_999_976.0,
                        0,
                    )
                    .unwrap();
                    assert!(
                        candidates
                            .possible_columns()
                            .any(|(x, z)| snapshot.player.position.x == x as f32 + 0.5
                                && snapshot.player.position.z == z as f32 + 0.5)
                    );
                    assert!(
                        loaded.chunks.len() <= 4,
                        "only the first successful candidate and its collision neighbors should be loaded"
                    );
                } else {
                    assert_eq!(snapshot.player.position.x, 8.5);
                    assert_eq!(snapshot.player.position.z, 8.5);
                    if index == 4 {
                        assert_eq!(loaded.chunks.len(), 1);
                    }
                }
                assert_eq!(snapshot.player.yaw, 270_f32.to_radians());
                assert_eq!(snapshot.player.pitch, (-20_f32).to_radians());
                let draft = prepared.session.draft_new_player_state().unwrap();
                assert_eq!(draft.document().value.get("XpSeed"), Some(&Tag::Int(0)));
                assert!(
                    matches!(draft.document().value.get("UUID"), Some(Tag::IntArray(words)) if words.len() == 4)
                );
                assert_eq!(
                    native_session::player_data::read_saved_position(draft.document()).unwrap(),
                    Some(DVec3::new(
                        f64::from(snapshot.player.position.x),
                        16.0,
                        f64::from(snapshot.player.position.z)
                    ))
                );
            }
            assert_eq!(std::fs::read(level_path).unwrap(), level_bytes);
            if let Some(player_bytes) = player_bytes {
                assert_eq!(std::fs::read(player_path).unwrap(), player_bytes);
            } else {
                assert!(!player_path.exists());
            }
            assert_eq!(std::fs::read(settings_path).unwrap(), settings_bytes);
            for (path, region) in originals {
                assert_eq!(std::fs::read(path).unwrap(), region);
            }
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod video_window_tests {
    use super::*;
    use winit::platform::windows::EventLoopBuilderExtWindows;

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn chat_keeps_game_ticking_and_accepts_ime_commits() {
        if !crate::window_test::isolated(
            "video_window_tests::chat_keeps_game_ticking_and_accepts_ime_commits",
        ) {
            return;
        }
        struct Harness {
            app: App,
            opened: Option<Instant>,
            tick_at_open: u64,
            finished: bool,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                let redraw = matches!(event, WindowEvent::RedrawRequested);
                self.app.window_event(event_loop, id, event);
                if redraw && self.opened.is_none() {
                    self.app.key(KeyCode::KeyW, true, false, event_loop);
                    self.app.key(KeyCode::KeyT, true, false, event_loop);
                    assert!(self.app.ui.as_ref().unwrap().chat_open());
                    assert!(!self.app.input.forward);
                    assert!(!self.app.captured);
                    self.tick_at_open = self.app.session.snapshot().tick;
                    self.app.window_event(
                        event_loop,
                        id,
                        WindowEvent::Ime(winit::event::Ime::Preedit("한".into(), Some((3, 3)))),
                    );
                    let ui = self.app.ui.as_mut().unwrap();
                    assert!(ui.chat_composing());
                    assert!(!handle_chat_key(
                        ui,
                        PhysicalKey::Code(KeyCode::Enter),
                        ElementState::Pressed,
                        None,
                        false,
                        false,
                        false,
                        self.tick_at_open
                    ));
                    self.app.window_event(
                        event_loop,
                        id,
                        WindowEvent::Ime(winit::event::Ime::Preedit(String::new(), None)),
                    );
                    self.app.window_event(
                        event_loop,
                        id,
                        WindowEvent::Ime(winit::event::Ime::Commit("한글".into())),
                    );
                    self.opened = Some(Instant::now());
                }
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
                if let Some(opened) = self.opened
                    && opened.elapsed() >= Duration::from_millis(400)
                {
                    assert!(self.app.session.snapshot().tick >= self.tick_at_open + 4);
                    let ui = self.app.ui.as_mut().unwrap();
                    assert!(handle_chat_key(
                        ui,
                        PhysicalKey::Code(KeyCode::Enter),
                        ElementState::Pressed,
                        None,
                        false,
                        false,
                        false,
                        self.app.session.snapshot().tick
                    ));
                    assert!(!ui.chat_open());
                    assert!(
                        matches!(ui.last_system_message(), Some(native_session::SystemMessageKind::LocalChat(text)) if text.as_ref() == "한글")
                    );
                    self.finished = true;
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut harness = Harness {
            app: App::new(
                native_resources::load_atlas(&game).unwrap(),
                false,
                Some(Arc::new(MenuAssets::load(&game, &[]).unwrap())),
                SessionContent::default(),
                menu_settings::VideoSettings::default(),
            ),
            opened: None,
            tick_at_open: 0,
            finished: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(harness.app.error.is_none(), "{:?}", harness.app.error);
        assert!(harness.finished);
    }

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn screenshot_captures_composited_game_and_reports_success() {
        if !crate::window_test::isolated(
            "video_window_tests::screenshot_captures_composited_game_and_reports_success",
        ) {
            return;
        }
        struct Harness {
            app: App,
            requested: bool,
            started: Instant,
            screenshots: Vec<PathBuf>,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                let redraw = matches!(event, WindowEvent::RedrawRequested);
                self.app.window_event(event_loop, id, event);
                if !redraw {
                    return;
                }
                if !self.requested {
                    assert!(screenshot_shortcut(
                        PhysicalKey::Code(KeyCode::F2),
                        ElementState::Pressed,
                        false
                    ));
                    assert!(!screenshot_shortcut(
                        PhysicalKey::Code(KeyCode::F2),
                        ElementState::Pressed,
                        true
                    ));
                    assert!(!screenshot_shortcut(
                        PhysicalKey::Code(KeyCode::F2),
                        ElementState::Released,
                        false
                    ));
                    request_game_screenshot(&self.app.ui, &mut self.app.renderer);
                    self.requested = true;
                } else if let Some(message) = self.app.ui.as_ref().unwrap().last_system_message() {
                    match message {
                        native_session::SystemMessageKind::ScreenshotSaved(name) => {
                            let path = name.as_ref().clone();
                            if !self.screenshots.contains(&path) {
                                self.screenshots.push(path);
                                if self.screenshots.len() == 1 {
                                    self.app
                                        .renderer
                                        .as_mut()
                                        .unwrap()
                                        .force_screenshot_fallback();
                                    request_game_screenshot(&self.app.ui, &mut self.app.renderer);
                                } else {
                                    event_loop.exit();
                                }
                            }
                        }
                        native_session::SystemMessageKind::ScreenshotFailed(error) => {
                            panic!("screenshot failed: {error}")
                        }
                        _ => {}
                    }
                }
                assert!(
                    self.started.elapsed() < Duration::from_secs(30),
                    "screenshot timed out"
                );
                if let Some(window) = &self.app.window {
                    window.request_redraw();
                }
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let mut assets = MenuAssets::load(&game, &[]).unwrap();
        assets.minecraft_dir = temporary.path().to_owned();
        let mut harness = Harness {
            app: App::new(
                native_resources::load_atlas(&game).unwrap(),
                false,
                Some(Arc::new(assets)),
                SessionContent::default(),
                menu_settings::VideoSettings::default(),
            ),
            requested: false,
            started: Instant::now(),
            screenshots: Vec::new(),
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(harness.app.error.is_none(), "{:?}", harness.app.error);
        let size = harness.app.window.as_ref().unwrap().inner_size();
        assert_eq!(harness.screenshots.len(), 2);
        for path in harness.screenshots {
            let image = image::open(path).unwrap().to_rgba8();
            assert_eq!(image.dimensions(), (size.width, size.height));
            assert!(image.pixels().all(|pixel| pixel[3] == 255));
            let first = image.get_pixel(0, 0);
            assert!(
                image.pixels().any(|pixel| pixel != first),
                "captured frame must contain scene and HUD"
            );
        }
    }

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn f1_toggles_hud_only_during_gameplay() {
        if !crate::window_test::isolated("video_window_tests::f1_toggles_hud_only_during_gameplay")
        {
            return;
        }
        struct Harness {
            app: App,
            stage: u8,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                let redraw = matches!(event, WindowEvent::RedrawRequested);
                self.app.window_event(event_loop, id, event);
                if !redraw {
                    return;
                }
                match self.stage {
                    0 => {
                        self.app.key(KeyCode::F1, true, false, event_loop);
                        self.app.key(KeyCode::F1, true, true, event_loop);
                        self.app.key(KeyCode::F1, false, false, event_loop);
                        assert!(self.app.ui.as_ref().unwrap().hud_hidden());
                    }
                    1 => {
                        assert!(self.app.renderer.as_ref().unwrap().hud_hidden());
                        self.app.key(KeyCode::Escape, true, false, event_loop);
                        self.app.key(KeyCode::F1, true, false, event_loop);
                        assert!(self.app.ui.as_ref().unwrap().hud_hidden());
                        self.app.key(KeyCode::Escape, true, false, event_loop);
                        self.app
                            .session
                            .submit_command(PlayerCommand::ToggleInventory);
                        self.app.session.update(Duration::from_millis(50));
                        assert!(self.app.session.snapshot().inventory.is_open());
                        self.app.key(KeyCode::F1, true, false, event_loop);
                        assert!(self.app.ui.as_ref().unwrap().hud_hidden());
                        self.app
                            .session
                            .submit_command(PlayerCommand::ToggleInventory);
                        self.app.session.update(Duration::from_millis(50));
                        assert!(!self.app.session.snapshot().inventory.is_open());
                        self.app.key(KeyCode::F1, true, false, event_loop);
                        assert!(!self.app.ui.as_ref().unwrap().hud_hidden());
                    }
                    _ => {
                        assert!(!self.app.renderer.as_ref().unwrap().hud_hidden());
                        event_loop.exit();
                    }
                }
                self.stage += 1;
                if let Some(window) = &self.app.window {
                    window.request_redraw();
                }
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut harness = Harness {
            app: App::new(
                native_resources::load_atlas(&game).unwrap(),
                false,
                Some(Arc::new(MenuAssets::load(&game, &[]).unwrap())),
                SessionContent::default(),
                menu_settings::VideoSettings::default(),
            ),
            stage: 0,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(harness.app.error.is_none(), "{:?}", harness.app.error);
        assert!(harness.stage >= 3);
    }

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn focus_loss_opens_pause_screen_and_stops_ticks() {
        if !crate::window_test::isolated(
            "video_window_tests::focus_loss_opens_pause_screen_and_stops_ticks",
        ) {
            return;
        }
        struct Harness {
            app: App,
            lost_at: Option<Instant>,
            paused_tick: Option<u64>,
            checked_delay: bool,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                let redraw = matches!(event, WindowEvent::RedrawRequested);
                self.app.window_event(event_loop, id, event);
                if redraw && self.lost_at.is_none() {
                    self.app
                        .window_event(event_loop, id, WindowEvent::Focused(false));
                    self.lost_at = Some(Instant::now());
                    assert!(!self.app.ui.as_ref().unwrap().paused());
                    self.checked_delay = true;
                }
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
                let Some(lost) = self.lost_at else { return };
                if self.app.ui.as_ref().unwrap().paused() && self.paused_tick.is_none() {
                    assert!(lost.elapsed() >= Duration::from_millis(490));
                    self.paused_tick = Some(self.app.session.snapshot().tick);
                }
                if lost.elapsed() >= Duration::from_millis(1100) {
                    assert!(self.checked_delay);
                    assert_eq!(self.app.session.snapshot().tick, self.paused_tick.unwrap());
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let mut harness = Harness {
            app: App::new(
                native_resources::load_atlas(&game).unwrap(),
                false,
                Some(Arc::new(MenuAssets::load(&game, &[]).unwrap())),
                SessionContent::default(),
                menu_settings::VideoSettings::default(),
            ),
            lost_at: None,
            paused_tick: None,
            checked_delay: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(harness.app.error.is_none(), "{:?}", harness.app.error);
        assert!(harness.paused_tick.is_some());
    }

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn paused_game_applies_video_settings_without_advancing_ticks() {
        if !crate::window_test::isolated(
            "video_window_tests::paused_game_applies_video_settings_without_advancing_ticks",
        ) {
            return;
        }
        struct Harness {
            app: App,
            audio: crate::audio::AudioProbe,
            paused_since: Option<Instant>,
            paused_tick: u64,
            paused_frames: usize,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                let redraw = matches!(event, WindowEvent::RedrawRequested);
                self.app.window_event(event_loop, id, event);
                if !redraw {
                    return;
                }
                if self.paused_since.is_none() {
                    self.app.key(KeyCode::Escape, true, false, event_loop);
                    for key in [
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Enter,
                        KeyCode::Tab,
                        KeyCode::ArrowRight,
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Enter,
                    ] {
                        self.app.key(key, true, false, event_loop);
                    }
                    for key in [
                        KeyCode::Tab,
                        KeyCode::Enter,
                        KeyCode::ArrowRight,
                        KeyCode::Tab,
                        KeyCode::Enter,
                    ] {
                        self.app.key(key, true, false, event_loop);
                    }
                    assert_eq!(
                        self.app.video,
                        menu_settings::VideoSettings {
                            vsync: false,
                            max_fps: 130,
                            fov: 71,
                            view_bobbing: true,
                            inactivity_fps_limit: menu_settings::InactivityFpsLimit::Afk,
                            ..menu_settings::VideoSettings::default()
                        }
                    );
                    assert_eq!(
                        self.app
                            .renderer
                            .as_ref()
                            .unwrap()
                            .configured_present_mode(),
                        wgpu::PresentMode::AutoNoVsync
                    );
                    assert_eq!(self.app.renderer.as_ref().unwrap().configured_fov(), 71.0);
                    assert!(self.app.ui.as_ref().unwrap().paused());
                    self.app.ui.as_mut().unwrap().toggle_fullscreen();
                    self.app.apply_video();
                    assert!(self.app.video.fullscreen);
                    assert!(self.app.window.as_ref().unwrap().fullscreen().is_some());
                    self.app.ui.as_mut().unwrap().toggle_fullscreen();
                    self.app.apply_video();
                    assert!(!self.app.video.fullscreen);
                    assert!(self.app.window.as_ref().unwrap().fullscreen().is_none());
                    // Exercise the menu without writing the user's settings during this test.
                    assert_eq!(
                        self.app
                            .ui
                            .as_mut()
                            .unwrap()
                            .pause_key(KeyCode::Escape, false),
                        crate::game_ui::PauseAction::SaveVideo
                    );
                    for key in [
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Enter,
                        KeyCode::Tab,
                        KeyCode::Tab,
                        KeyCode::Enter,
                    ] {
                        self.app.key(key, true, false, event_loop);
                    }
                    assert!(!self.app.video.view_bobbing);
                    assert!(
                        !self
                            .app
                            .renderer
                            .as_ref()
                            .unwrap()
                            .configured_view_bobbing()
                    );
                    assert!(
                        self.audio.click().is_some(),
                        "pause buttons must queue a UI sound"
                    );
                    self.paused_tick = self.app.session.snapshot().tick;
                    self.paused_since = Some(Instant::now());
                } else {
                    self.paused_frames += 1;
                }
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
                if self
                    .paused_since
                    .is_some_and(|start| start.elapsed() >= Duration::from_millis(700))
                {
                    assert_eq!(self.app.session.snapshot().tick, self.paused_tick);
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let atlas = native_resources::load_atlas(&game).unwrap();
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let (audio, probe) = crate::audio::Audio::test_channel();
        let mut harness = Harness {
            app: App::new(
                atlas,
                false,
                Some(assets),
                SessionContent::default(),
                menu_settings::VideoSettings::default(),
            ),
            audio: probe,
            paused_since: None,
            paused_tick: 0,
            paused_frames: 0,
        };
        harness
            .app
            .ui
            .as_mut()
            .unwrap()
            .set_audio(Some(crate::audio::UiAudio::new(audio, game, Vec::new())));
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.app.error.is_none(),
            "game rendering error: {:?}",
            harness.app.error
        );
        assert!(harness.paused_frames > 0);
        println!(
            "Paused for 700ms: {} rendered frames, no simulation ticks",
            harness.paused_frames
        );
    }

    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn capped_game_window_keeps_simulation_ticks_and_uses_selected_vsync() {
        if !crate::window_test::isolated(
            "video_window_tests::capped_game_window_keeps_simulation_ticks_and_uses_selected_vsync",
        ) {
            return;
        }
        struct Harness {
            app: App,
            start: Option<Instant>,
            frames: usize,
            ticks: u64,
        }
        impl ApplicationHandler for Harness {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.app.resumed(event_loop);
                let renderer = self.app.renderer.as_ref().expect("game renderer");
                assert_eq!(
                    renderer.configured_present_mode(),
                    wgpu::PresentMode::AutoNoVsync
                );
                self.start = Some(Instant::now());
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                if matches!(event, WindowEvent::RedrawRequested) {
                    self.frames += 1;
                }
                self.app.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.app.about_to_wait(event_loop);
                if self
                    .start
                    .is_some_and(|start| start.elapsed() >= Duration::from_secs(2))
                {
                    self.ticks = self.app.session.snapshot().tick;
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let atlas = native_resources::load_atlas(&game).unwrap();
        let video = menu_settings::VideoSettings {
            vsync: false,
            max_fps: 10,
            fov: 70,
            view_bobbing: true,
            inactivity_fps_limit: menu_settings::InactivityFpsLimit::Afk,
            ..menu_settings::VideoSettings::default()
        };
        let mut harness = Harness {
            app: App::new(atlas, false, None, SessionContent::default(), video),
            start: None,
            frames: 0,
            ticks: 0,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.app.error.is_none(),
            "game rendering error: {:?}",
            harness.app.error
        );
        assert!(
            (12..=24).contains(&harness.frames),
            "frames={}",
            harness.frames
        );
        assert!(
            (37..=44).contains(&harness.ticks),
            "ticks={}",
            harness.ticks
        );
        println!(
            "Two-second window: {} frames, {} simulation ticks",
            harness.frames, harness.ticks
        );
    }
}
