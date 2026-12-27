//! Windows title screen and the entry points available without command-line arguments.

use std::{
    cell::Cell,
    collections::HashMap,
    num::NonZeroU32,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

#[cfg(debug_assertions)]
use anyhow::bail;
use anyhow::{Context, Result};
use native_persistence::{anvil, nbt::Tag};
#[cfg(test)]
use native_resources::default_minecraft_dir;
use native_resources::load_atlas_with_packs;
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    platform::run_on_demand::EventLoopExtRunOnDemand,
    window::{Window, WindowId},
};

use crate::{
    ViewOptions,
    accessibility_ui::AccessibilityControl,
    fov_ui::FovSlider,
    menu_assets::MenuAssets,
    menu_draw::{Canvas, Rect},
    menu_gpu_worker::{MenuFrame, MenuGpuWorker, MenuOverlay},
    menu_settings::{self, Settings, SoundCategory, SoundSettings, VideoSettings},
    menu_software_worker::{MenuSoftwareWorker, SoftwareFrame},
    mouse_ui::{self, ControlToggle, MouseControl, MouseUi, SprintWindowUi},
    sound_ui::SoundUi,
    video_ui::{VideoControl, VideoUi},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Loading,
    Launching,
    RecoverWorld,
    RecoveringWorld,
    Missing,
    Title,
    Worlds,
    CreateWorld,
    GameRules,
    Options,
    Language,
    Font,
    Controls,
    Mouse,
    Sound,
    Video,
    Accessibility,
    Packs,
    #[cfg(debug_assertions)]
    WorldSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonId {
    ChooseMinecraft,
    Singleplayer,
    Multiplayer,
    Realms,
    Options,
    Language,
    LanguageSearch,
    FontSettings,
    ForceUnicodeFont,
    JapaneseGlyphVariants,
    Controls,
    MouseSettings,
    SprintWindow,
    ToggleSneak,
    ToggleSprint,
    ToggleAttack,
    ToggleUse,
    MouseSensitivity,
    MouseWheelSensitivity,
    MouseDiscreteScroll,
    MouseInvertX,
    MouseInvertY,
    SoundSettings,
    SoundSlider(SoundCategory),
    OptionsFov,
    VideoSettings,
    VideoFps,
    VideoVsync,
    VideoFullscreen,
    VideoBrightness,
    VideoGuiScale,
    VideoInactivity,
    VideoAttackIndicator,
    VideoBlur,
    VideoDistance,
    VideoSimulationDistance,
    VideoBlend,
    VideoWeather,
    Accessibility,
    ViewBobbing,
    FovEffectScale,
    DamageTilt,
    GlintSpeed,
    GlintStrength,
    PanoramaSpeed,
    MenuBlur,
    Quit,
    PlayWorld,
    RecoverWorld,
    #[cfg(debug_assertions)]
    PreviewWorld,
    CreateWorld,
    CreationGameTab,
    CreationWorldTab,
    CreationMoreTab,
    CreationName,
    CreationSeed,
    CreationPreset,
    CreationMode,
    CreationDifficulty,
    CreationCommands,
    CreationStructures,
    CreationBonusChest,
    CreationConfirm,
    CreationGameRules,
    CreationDataPacks,
    GameRuleSearch,
    GameRule(usize),
    GameRuleDone,
    GameRuleCancel,
    Demo,
    BrowseWorld,
    #[cfg(debug_assertions)]
    WorldSettings,
    Packs,
    PackSearch,
    AddPackFile,
    AddPackFolder,
    RemovePack,
    PackUp,
    PackDown,
    Done,
    #[cfg(debug_assertions)]
    Dimension,
    #[cfg(debug_assertions)]
    ChunkX,
    #[cfg(debug_assertions)]
    ChunkZ,
    #[cfg(debug_assertions)]
    Radius,
    Unavailable,
}

impl ButtonId {
    fn mouse_control(self) -> Option<MouseControl> {
        match self {
            Self::MouseSensitivity => Some(MouseControl::Sensitivity),
            Self::MouseWheelSensitivity => Some(MouseControl::WheelSensitivity),
            Self::MouseDiscreteScroll => Some(MouseControl::DiscreteScrolling),
            Self::MouseInvertX => Some(MouseControl::InvertX),
            Self::MouseInvertY => Some(MouseControl::InvertY),
            _ => None,
        }
    }
    fn accessibility_control(self) -> Option<AccessibilityControl> {
        match self {
            Self::ViewBobbing => Some(AccessibilityControl::ViewBobbing),
            Self::FovEffectScale => Some(AccessibilityControl::FovEffectScale),
            Self::DamageTilt => Some(AccessibilityControl::DamageTilt),
            Self::GlintSpeed => Some(AccessibilityControl::GlintSpeed),
            Self::GlintStrength => Some(AccessibilityControl::GlintStrength),
            Self::PanoramaSpeed => Some(AccessibilityControl::PanoramaSpeed),
            Self::MenuBlur => Some(AccessibilityControl::MenuBlur),
            _ => None,
        }
    }
}

struct Button {
    id: ButtonId,
    rect: Rect,
    label: String,
    active: bool,
}

enum Action {
    Quit,
    Launch {
        prepared: Box<PreparedLaunch>,
        return_screen: Screen,
    },
}

enum PreparedLaunch {
    Demo {
        atlas: native_resources::TextureAtlas,
        content: crate::SessionContent,
        assets: Option<Arc<MenuAssets>>,
        video: VideoSettings,
    },
    World(crate::PreparedWorld),
}

/// One worker sends at most one result. If it is abandoned, discard a queued
/// result and close the receiver away from the window event loop.
struct BackgroundResult<T: Send + 'static> {
    receiver: mpsc::Receiver<T>,
    completed: Cell<bool>,
}

impl<T: Send + 'static> BackgroundResult<T> {
    fn new(receiver: mpsc::Receiver<T>) -> Self {
        Self {
            receiver,
            completed: Cell::new(false),
        }
    }

    fn try_recv(&self) -> std::result::Result<T, mpsc::TryRecvError> {
        let result = self.receiver.try_recv();
        if !matches!(&result, Err(mpsc::TryRecvError::Empty)) {
            self.completed.set(true);
        }
        result
    }
}

impl<T: Send + 'static> Drop for BackgroundResult<T> {
    fn drop(&mut self) {
        if !self.completed.get() {
            crate::generation_staging::discard_receiver(&mut self.receiver);
        }
    }
}

struct PendingLaunch {
    result: BackgroundResult<Result<PreparedLaunch>>,
    return_screen: Screen,
    world: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum LaunchRequest {
    Demo,
    World { play: bool },
}

fn spawn_launch(
    prepare: impl FnOnce() -> Result<PreparedLaunch> + Send + 'static,
) -> Result<mpsc::Receiver<Result<PreparedLaunch>>> {
    let (sender, result) = mpsc::channel();
    std::thread::Builder::new()
        .name("world-preparation".into())
        .spawn(move || {
            let _ = sender.send(prepare());
        })?;
    Ok(result)
}

fn take_scroll_steps(remainder: &mut f64, amount: f64) -> i32 {
    if !amount.is_finite() {
        return 0;
    }
    *remainder += amount;
    let steps = remainder.trunc() as i32;
    *remainder -= f64::from(steps);
    steps
}

struct State {
    minecraft_dir: PathBuf,
    menu_screenshots: Option<Rc<crate::screenshot::MenuScreenshots>>,
    audio: Option<crate::audio::Audio>,
    video: VideoSettings,
    panorama_seconds: f64,
    hud_hidden: bool,
    sound: SoundSettings,
    video_dirty: bool,
    #[cfg(test)]
    settings_path: Option<PathBuf>,
    assets: Option<Arc<MenuAssets>>,
    packs: Vec<PathBuf>,
    // The pack screen edits a draft; active assets are reloaded only on close.
    pack_draft: Option<Vec<PathBuf>>,
    pack_kind: PackKind,
    language: Option<String>,
    available_packs: Vec<PathBuf>,
    pack_stamps: HashMap<PathBuf, PackStamp>,
    pack_contents_changed: bool,
    pack_icons: Option<crate::pack_icon::PackIcons>,
    pack_search: crate::chat_input::ChatInput,
    pack_filter_query: String,
    available_pack_rows: Vec<usize>,
    selected_pack_rows: Vec<Option<usize>>,
    selected_pack: Option<usize>,
    available_pack_scroll: usize,
    selected_pack_scroll: usize,
    available_pack_scroll_remainder: f64,
    selected_pack_scroll_remainder: f64,
    screen: Screen,
    worlds: Vec<WorldEntry>,
    selected_world: Option<usize>,
    world_scroll: usize,
    world_scroll_remainder: f64,
    creation: crate::world_creation::WorldCreationSettings,
    creation_tab: CreationTab,
    creation_folder: Option<crate::world_creation::FolderProposalWorker>,
    creation_packs: Option<crate::creation_packs::CreationPacks>,
    creation_pack_load: Option<PendingCreationPacks>,
    error: Option<String>,
    asset_load: Option<PendingAssetLoad>,
    world_load: Option<PendingWorldLoad>,
    pack_load: Option<PendingPackLoad>,
    #[cfg(debug_assertions)]
    dimension: String,
    #[cfg(debug_assertions)]
    chunk_x: String,
    #[cfg(debug_assertions)]
    chunk_z: String,
    #[cfg(debug_assertions)]
    radius: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CreationTab {
    Game,
    World,
    More,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackKind {
    Resource,
    CreationData,
}

enum AssetLoadKind {
    Startup,
    StartupWithoutPacks(String),
    ChooseDirectory,
    ChangePacks(Option<usize>),
    ChangeLanguage(String),
    ChangeFont(crate::menu_assets::FontOptions),
}

struct PendingAssetLoad {
    directory: PathBuf,
    packs: Vec<PathBuf>,
    kind: AssetLoadKind,
    result: BackgroundResult<Result<MenuAssets>>,
}

enum LoadedWorlds {
    List(Vec<WorldEntry>),
    Chosen(Option<WorldEntry>),
}

struct PendingWorldLoad {
    directory: PathBuf,
    result: mpsc::Receiver<LoadedWorlds>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PendingWorldLoad {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        crate::generation_staging::discard_receiver(&mut self.result);
    }
}

/// Stop before opening the next world once a list request is abandoned.
fn collect_world_entries(
    paths: impl IntoIterator<Item = PathBuf>,
    cancelled: &AtomicBool,
    mut read: impl FnMut(PathBuf) -> Option<WorldEntry>,
) -> Option<Vec<WorldEntry>> {
    let mut worlds = Vec::new();
    for path in paths {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        if let Some(world) = read(path) {
            worlds.push(world);
        }
    }
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    worlds.sort_by(WorldEntry::compare);
    Some(worlds)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            modified: metadata.modified().ok(),
            len: metadata.len(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PackStamp {
    root: FileStamp,
    metadata: Option<FileStamp>,
    icon: Option<FileStamp>,
}

#[derive(Debug, Default)]
struct PackScan {
    paths: Vec<PathBuf>,
    stamps: HashMap<PathBuf, PackStamp>,
}

fn pack_file_stamp(path: &Path) -> std::io::Result<Option<FileStamp>> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(FileStamp::from_metadata(&metadata))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn scan_resource_packs(directory: &Path) -> std::io::Result<PackScan> {
    let entries = match std::fs::read_dir(directory.join("resourcepacks")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PackScan::default());
        }
        Err(error) => return Err(error),
    };
    let mut scan = PackScan::default();
    for entry in entries {
        let path = entry?.path();
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let (pack_metadata, icon) = if metadata.is_dir() {
            let Some(pack_metadata) = pack_file_stamp(&path.join("pack.mcmeta"))? else {
                continue;
            };
            (
                Some(pack_metadata),
                pack_file_stamp(&path.join("pack.png"))?,
            )
        } else if metadata.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            (None, None)
        } else {
            continue;
        };
        scan.stamps.insert(
            path.clone(),
            PackStamp {
                root: FileStamp::from_metadata(&metadata),
                metadata: pack_metadata,
                icon,
            },
        );
        scan.paths.push(path);
    }
    scan.paths
        .sort_by_key(|path| path.file_name().map(|name| name.to_os_string()));
    Ok(scan)
}

struct PendingPackLoad {
    directory: PathBuf,
    selected_at_start: Vec<PathBuf>,
    result: mpsc::Receiver<std::io::Result<PackScan>>,
}

struct PendingCreationPacks {
    result: BackgroundResult<Result<crate::creation_packs::CreationPacks>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PendingCreationPacks {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct WorldEntry {
    path: PathBuf,
    name: String,
    data_version: Option<i32>,
    last_played: Option<i64>,
    icon: Option<image::RgbaImage>,
}

impl WorldEntry {
    fn read(path: PathBuf) -> Self {
        let mut name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut data_version = None;
        let mut last_played = None;
        if let Ok((info, level)) = anvil::read_level_document(&path) {
            data_version = Some(info.data_version);
            if let Some(value) = level
                .value
                .get("Data")
                .and_then(|data| data.get("LastPlayed"))
                .and_then(Tag::as_java_long)
            {
                last_played = Some(value);
            }
            if let Some(Tag::String(level_name)) = level
                .value
                .get("Data")
                .and_then(|data| data.get("LevelName"))
            {
                let value = level_name.to_string_lossy();
                if !value.is_empty() {
                    name = value;
                }
            }
        }
        let icon = image::ImageReader::open(path.join("icon.png"))
            .ok()
            .and_then(|mut reader| {
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(512);
                limits.max_image_height = Some(512);
                limits.max_alloc = Some(2 * 1024 * 1024);
                reader.limits(limits);
                reader.decode().ok().map(|image| image.to_rgba8())
            });
        Self {
            path,
            name,
            data_version,
            last_played,
            icon,
        }
    }

    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        other
            .last_played
            .unwrap_or(0)
            .cmp(&self.last_played.unwrap_or(0))
            .then_with(|| java_folder_name(&self.path).cmp(java_folder_name(&other.path)))
    }
}

// LevelSummary.compareTo compares the Java strings returned by Path.getFileName,
// which order UTF-16 code units (including unpaired surrogates on Windows).
#[cfg(windows)]
fn java_folder_name(path: &Path) -> impl Iterator<Item = u16> + '_ {
    use std::os::windows::ffi::OsStrExt;
    path.file_name().unwrap_or_default().encode_wide()
}

#[cfg(not(windows))]
fn java_folder_name(path: &Path) -> impl Iterator<Item = u16> {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .encode_utf16()
        .collect::<Vec<_>>()
        .into_iter()
}

impl State {
    fn from_settings(settings: Settings, options: crate::launch_options::LaunchOptions) -> Self {
        let (directory, packs) = options.resolve(&settings);
        let mut state = Self::new_with_options(directory, packs, settings.language, settings.video);
        state.sound = settings.sound;
        state
    }

    #[cfg(test)]
    fn new(minecraft_dir: PathBuf, packs: Vec<PathBuf>) -> Self {
        Self::new_with_language(minecraft_dir, packs, None)
    }

    #[cfg(test)]
    fn new_with_language(
        minecraft_dir: PathBuf,
        packs: Vec<PathBuf>,
        language: Option<String>,
    ) -> Self {
        Self::new_with_options(minecraft_dir, packs, language, VideoSettings::default())
    }

    fn new_with_options(
        minecraft_dir: PathBuf,
        packs: Vec<PathBuf>,
        language: Option<String>,
        video: VideoSettings,
    ) -> Self {
        let mut state = Self {
            minecraft_dir,
            menu_screenshots: None,
            audio: None,
            video,
            panorama_seconds: 0.0,
            hud_hidden: false,
            sound: SoundSettings::default(),
            video_dirty: false,
            #[cfg(test)]
            settings_path: None,
            assets: None,
            packs,
            pack_draft: None,
            pack_kind: PackKind::Resource,
            language,
            available_packs: Vec::new(),
            pack_stamps: HashMap::new(),
            pack_contents_changed: false,
            pack_icons: None,
            pack_search: crate::chat_input::ChatInput::field(""),
            pack_filter_query: String::new(),
            available_pack_rows: Vec::new(),
            selected_pack_rows: Vec::new(),
            selected_pack: None,
            available_pack_scroll: 0,
            selected_pack_scroll: 0,
            available_pack_scroll_remainder: 0.0,
            selected_pack_scroll_remainder: 0.0,
            screen: Screen::Loading,
            worlds: Vec::new(),
            selected_world: None,
            world_scroll: 0,
            world_scroll_remainder: 0.0,
            creation: crate::world_creation::WorldCreationSettings::new("New World".into()),
            creation_tab: CreationTab::Game,
            creation_folder: None,
            creation_packs: None,
            creation_pack_load: None,
            error: None,
            asset_load: None,
            world_load: None,
            pack_load: None,
            #[cfg(debug_assertions)]
            dimension: String::new(),
            #[cfg(debug_assertions)]
            chunk_x: String::new(),
            #[cfg(debug_assertions)]
            chunk_z: String::new(),
            #[cfg(debug_assertions)]
            radius: "1".into(),
        };
        state.begin_asset_load(
            state.minecraft_dir.clone(),
            state.packs.clone(),
            AssetLoadKind::Startup,
        );
        state
    }

    fn persist_settings(&self, settings: &Settings) -> Result<()> {
        #[cfg(test)]
        return self.settings_path.as_ref().map_or_else(
            || menu_settings::save(settings),
            |path| menu_settings::save_to(path, settings),
        );
        #[cfg(not(test))]
        menu_settings::save(settings)
    }

    fn save_settings(&mut self) {
        let settings = Settings {
            minecraft_dir: Some(self.minecraft_dir.clone()),
            resource_packs: self.packs.clone(),
            language: self.language.clone(),
            video: self.video,
            sound: self.sound,
        };
        let saved = self.persist_settings(&settings);
        if let Err(error) = saved {
            self.error = Some(format!("{error:#}"));
        } else {
            self.video_dirty = false;
        }
    }

    fn begin_asset_load(&mut self, directory: PathBuf, packs: Vec<PathBuf>, kind: AssetLoadKind) {
        let (sender, result) = mpsc::channel();
        let load_directory = directory.clone();
        let load_packs = packs.clone();
        let language = match &kind {
            AssetLoadKind::ChangeLanguage(language) => Some(language.clone()),
            _ => self.language.clone(),
        };
        let font_options = match &kind {
            AssetLoadKind::ChangeFont(options) => *options,
            _ => self.video.into(),
        };
        std::thread::spawn(move || {
            let loaded = load_packs
                .iter()
                .try_for_each(|path| crate::pack_metadata::validate(path))
                .and_then(|()| {
                    MenuAssets::load_with_font(
                        &load_directory,
                        &load_packs,
                        language.as_deref(),
                        font_options,
                    )
                });
            let _ = sender.send(loaded);
        });
        self.error = None;
        self.asset_load = Some(PendingAssetLoad {
            directory,
            packs,
            kind,
            result: BackgroundResult::new(result),
        });
    }

    fn poll_asset_load(&mut self) -> bool {
        let result = match self.asset_load.as_ref().map(|load| load.result.try_recv()) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return false,
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err(anyhow::anyhow!("Resource loading stopped unexpectedly."))
            }
        };
        let load = self.asset_load.take().expect("completed asset load");
        match result {
            Ok(assets) => {
                if let AssetLoadKind::ChangeFont(font) = &load.kind {
                    let mut video = self.video;
                    video.force_unicode_font = font.uniform;
                    video.japanese_glyph_variants = font.japanese;
                    let settings = Settings {
                        minecraft_dir: Some(load.directory.clone()),
                        resource_packs: load.packs.clone(),
                        language: self.language.clone(),
                        video,
                        sound: self.sound,
                    };
                    if let Err(error) = self.persist_settings(&settings) {
                        self.error = Some(format!("{error:#}"));
                        crate::generation_staging::discard_async(assets);
                        return true;
                    }
                    self.video = video;
                    self.video_dirty = false;
                }
                if self.minecraft_dir != load.directory {
                    self.world_load = None;
                }
                self.minecraft_dir = load.directory;
                self.packs = load.packs;
                if let Some(previous) = self.assets.replace(Arc::new(assets)) {
                    crate::generation_staging::discard_async(previous);
                }
                if self.audio.is_none() {
                    self.audio = crate::audio::Audio::new().ok();
                }
                if let Some(audio) = &self.audio {
                    audio.set_gain(self.sound.ui_gain());
                    audio.prepare(&self.minecraft_dir, &self.packs);
                }
                self.error = match &load.kind {
                    AssetLoadKind::StartupWithoutPacks(error) => {
                        Some(format!("Could not load the saved resource packs: {error}"))
                    }
                    _ => None,
                };
                if matches!(self.screen, Screen::Loading | Screen::Missing) {
                    self.screen = Screen::Title;
                }
                if let AssetLoadKind::ChangePacks(selected) = load.kind {
                    self.pack_draft = None;
                    self.pack_contents_changed = false;
                    self.clear_pack_icons();
                    self.selected_pack = selected;
                    self.refresh_packs();
                    self.save_settings();
                } else if matches!(load.kind, AssetLoadKind::ChooseDirectory) {
                    self.selected_pack = None;
                    self.refresh_packs();
                    self.save_settings();
                } else if let AssetLoadKind::ChangeLanguage(language) = load.kind {
                    self.language = Some(language);
                    self.save_settings();
                }
            }
            Err(error) => {
                let message = format!("{error:#}");
                if matches!(load.kind, AssetLoadKind::Startup) && !load.packs.is_empty() {
                    self.begin_asset_load(
                        load.directory,
                        Vec::new(),
                        AssetLoadKind::StartupWithoutPacks(message),
                    );
                } else {
                    if matches!(load.kind, AssetLoadKind::ChangePacks(_))
                        && self.pack_draft.is_some()
                    {
                        self.screen = Screen::Packs;
                    } else if self.assets.is_none() {
                        self.screen = Screen::Missing;
                    }
                    self.error = Some(message);
                }
            }
        }
        true
    }

    fn refresh_worlds(&mut self) {
        let directory = self.minecraft_dir.clone();
        let load_directory = directory.clone();
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        std::thread::spawn(move || {
            let paths = std::fs::read_dir(load_directory.join("saves"))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path());
            if let Some(worlds) = collect_world_entries(paths, &worker_cancelled, |path| {
                (path.is_dir() && path.join("level.dat").is_file()).then(|| WorldEntry::read(path))
            }) {
                let _ = sender.send(LoadedWorlds::List(worlds));
            }
        });
        self.worlds.clear();
        self.selected_world = None;
        self.world_scroll = 0;
        self.world_load = Some(PendingWorldLoad {
            directory,
            result,
            cancelled,
        });
    }

    fn browse_world(&mut self, path: PathBuf) {
        let directory = self.minecraft_dir.clone();
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        std::thread::spawn(move || {
            if worker_cancelled.load(Ordering::Acquire) {
                return;
            }
            let world = path
                .join("level.dat")
                .is_file()
                .then(|| WorldEntry::read(path));
            if !worker_cancelled.load(Ordering::Acquire) {
                let _ = sender.send(LoadedWorlds::Chosen(world));
            }
        });
        self.world_load = Some(PendingWorldLoad {
            directory,
            result,
            cancelled,
        });
    }

    fn poll_world_load(&mut self) -> bool {
        let result = match self.world_load.as_ref().map(|load| load.result.try_recv()) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return false,
            Some(Ok(result)) => Some(result),
            Some(Err(mpsc::TryRecvError::Disconnected)) => None,
        };
        let load = self.world_load.take().expect("completed world load");
        if load.directory != self.minecraft_dir {
            return true;
        }
        match result {
            Some(LoadedWorlds::List(worlds)) => self.worlds = worlds,
            Some(LoadedWorlds::Chosen(Some(world))) => {
                if let Some(i) = self.worlds.iter().position(|item| item.path == world.path) {
                    self.selected_world = Some(i);
                } else {
                    self.worlds.push(world);
                    self.selected_world = Some(self.worlds.len() - 1);
                }
            }
            Some(LoadedWorlds::Chosen(None)) => {
                self.error = Some("The selected folder does not contain level.dat.".into())
            }
            None => self.error = Some("Could not read the world list.".into()),
        }
        true
    }

    fn refresh_packs(&mut self) {
        if self.pack_load.is_some() {
            return;
        }
        let directory = self.minecraft_dir.clone();
        let load_directory = directory.clone();
        let selected_at_start = self.selected_packs().to_vec();
        let (sender, result) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(scan_resource_packs(&load_directory));
        });
        self.pack_load = Some(PendingPackLoad {
            directory,
            selected_at_start,
            result,
        });
    }

    fn poll_pack_load(&mut self) -> bool {
        if self
            .asset_load
            .as_ref()
            .is_some_and(|load| matches!(load.kind, AssetLoadKind::ChangePacks(_)))
        {
            return false;
        }
        let result = match self.pack_load.as_ref().map(|load| load.result.try_recv()) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return false,
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => Err(std::io::Error::other(
                "resource pack worker stopped unexpectedly",
            )),
        };
        let load = self.pack_load.take().expect("completed pack load");
        if load.directory != self.minecraft_dir {
            return true;
        }
        match result {
            Ok(scan) => {
                // The scan can finish after the user has moved a pack between
                // lists. Keep those moves and filter against the current draft.
                let selection_unchanged = self.selected_packs() == load.selected_at_start;
                let scanned: std::collections::HashSet<_> = scan.paths.iter().cloned().collect();
                let local = load.directory.join("resourcepacks");
                let icons_changed = self.pack_stamps.iter().any(|(path, previous)| {
                    scan.stamps
                        .get(path)
                        .is_none_or(|current| current != previous)
                });
                self.pack_contents_changed |= self.selected_packs().iter().any(|path| {
                    self.pack_stamps
                        .get(path)
                        .zip(scan.stamps.get(path))
                        .is_some_and(|(previous, current)| previous != current)
                });
                self.pack_stamps = scan.stamps;
                let focused = self
                    .selected_pack
                    .and_then(|index| self.selected_packs().get(index))
                    .cloned();
                if selection_unchanged && let Some(draft) = &mut self.pack_draft {
                    draft.retain(|path| {
                        path.parent() != Some(local.as_path()) || scanned.contains(path)
                    });
                }
                self.selected_pack = focused
                    .as_ref()
                    .and_then(|path| self.selected_packs().iter().position(|entry| entry == path));
                let selected: std::collections::HashSet<_> =
                    self.selected_packs().iter().cloned().collect();
                let previous = self.available_packs.clone();
                self.available_packs.retain(|path| {
                    !selected.contains(path)
                        && (!selection_unchanged
                            || path.parent() != Some(local.as_path())
                            || scanned.contains(path))
                });
                let mut existing: std::collections::HashSet<_> =
                    self.available_packs.iter().cloned().collect();
                for path in scan.paths {
                    if !selected.contains(&path) && existing.insert(path.clone()) {
                        self.available_packs.push(path);
                    }
                }
                if icons_changed && self.pack_icons.is_some() {
                    self.clear_pack_icons();
                    self.pack_icons = crate::pack_icon::PackIcons::start(self.assets.clone()).ok();
                }
                if previous == self.available_packs
                    && self.selected_packs() == load.selected_at_start
                    && !icons_changed
                {
                    return false;
                }
            }
            Err(error) => {
                self.error = Some(format!("Could not read the resource pack list: {error}"));
            }
        }
        self.available_pack_scroll = self
            .available_pack_scroll
            .min(self.available_packs.len().saturating_sub(1));
        self.selected_pack_scroll = self.selected_pack_scroll.min(self.selected_packs().len());
        self.request_pack_icons();
        self.rebuild_pack_rows();
        true
    }

    fn clear_pack_icons(&mut self) {
        if let Some(icons) = self.pack_icons.take() {
            crate::generation_staging::discard_async(icons);
        }
    }

    fn request_pack_icons(&mut self) {
        if self.pack_icons.is_none() {
            return;
        }
        let paths: Vec<_> = self
            .available_packs
            .iter()
            .chain(self.selected_packs())
            .cloned()
            .collect();
        if let Some(icons) = &mut self.pack_icons {
            for path in paths {
                icons.request(&path);
            }
        }
    }

    fn pack_description(&self, path: &Path) -> Option<&[crate::text_component::Span]> {
        self.pack_icons.as_ref()?.description(path)
    }

    fn rebuild_pack_rows(&mut self) {
        use crate::pack_search::{PackQuery, PackSearchText};
        let query = PackQuery::new(self.pack_search.value());
        let matches_path = |path: &Path| {
            if query.is_blank() {
                return true;
            }
            if let Some(text) = self
                .pack_icons
                .as_ref()
                .and_then(|icons| icons.search_text(path))
            {
                query.matches(text)
            } else {
                let title = path.file_name().unwrap_or_default().to_string_lossy();
                query.matches(&PackSearchText::new(&format!("file/{title}"), &title, ""))
            }
        };
        let available = self
            .available_packs
            .iter()
            .enumerate()
            .filter_map(|(index, path)| matches_path(path).then_some(index))
            .collect();
        let mut selected: Vec<_> = self
            .selected_packs()
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, path)| matches_path(path).then_some(Some(index)))
            .collect();
        let (name_key, description_key, fallback) = match self.pack_kind {
            PackKind::Resource => (
                "resourcePack.vanilla.name",
                "resourcePack.vanilla.description",
                "The default look and feel of Minecraft",
            ),
            PackKind::CreationData => (
                "dataPack.vanilla.name",
                "dataPack.vanilla.description",
                "The default data for Minecraft",
            ),
        };
        let name = self
            .assets
            .as_ref()
            .map_or("Default", |assets| assets.translate(name_key, "Default"));
        let description = self.assets.as_ref().map_or(fallback, |assets| {
            assets.translate(description_key, fallback)
        });
        if query.is_blank() || query.matches(&PackSearchText::new("vanilla", name, description)) {
            selected.push(None);
        }
        self.available_pack_rows = available;
        self.selected_pack_rows = selected;
        self.pack_filter_query = self.pack_search.value().to_owned();
        self.available_pack_scroll = self
            .available_pack_scroll
            .min(self.available_pack_rows.len().saturating_sub(1));
        self.selected_pack_scroll = self
            .selected_pack_scroll
            .min(self.selected_pack_rows.len().saturating_sub(1));
        if self
            .selected_pack
            .is_some_and(|index| !self.selected_pack_rows.contains(&Some(index)))
        {
            self.selected_pack = None;
        }
    }

    fn chosen_world(&self) -> Option<&Path> {
        self.selected_world
            .and_then(|i| self.worlds.get(i))
            .map(|world| world.path.as_path())
    }

    #[cfg(debug_assertions)]
    fn view_options(&self, play: bool) -> Result<ViewOptions<'_>> {
        let chunk = match (self.chunk_x.trim(), self.chunk_z.trim()) {
            ("", "") => None,
            ("", _) | (_, "") => bail!("Enter both chunk X and chunk Z, or leave both empty."),
            (x, z) => Some((
                x.parse().context("Chunk X must be an integer")?,
                z.parse().context("Chunk Z must be an integer")?,
            )),
        };
        let radius: u32 = self
            .radius
            .trim()
            .parse()
            .context("Chunk radius must be a nonnegative integer")?;
        if radius > 32 {
            bail!("Chunk radius must not exceed 32.");
        }
        Ok(ViewOptions {
            dimension: (!self.dimension.trim().is_empty()).then_some(self.dimension.trim()),
            chunk,
            radius: if play {
                u32::from(self.video.render_distance)
            } else {
                radius
            },
            smoke_test: false,
            block_report: None,
            play,
            video: self.video,
        })
    }

    #[cfg(not(debug_assertions))]
    fn view_options(&self, play: bool) -> ViewOptions<'_> {
        ViewOptions {
            dimension: None,
            chunk: None,
            radius: u32::from(self.video.render_distance),
            smoke_test: false,
            block_report: None,
            play,
            video: self.video,
        }
    }

    fn selected_packs(&self) -> &[PathBuf] {
        self.pack_draft.as_deref().unwrap_or(&self.packs)
    }

    fn begin_pack_selection(&mut self) {
        self.pack_kind = PackKind::Resource;
        self.pack_load = None;
        self.available_packs.clear();
        self.pack_stamps.clear();
        self.pack_contents_changed = false;
        self.clear_pack_icons();
        self.pack_icons = crate::pack_icon::PackIcons::start(self.assets.clone()).ok();
        self.pack_search = crate::chat_input::ChatInput::field("");
        self.pack_draft = Some(self.packs.clone());
        self.selected_pack = None;
        self.available_pack_scroll = 0;
        self.selected_pack_scroll = 0;
        self.available_pack_scroll_remainder = 0.0;
        self.selected_pack_scroll_remainder = 0.0;
        self.refresh_packs();
        self.request_pack_icons();
        self.rebuild_pack_rows();
    }

    fn begin_creation_pack_selection(&mut self) {
        self.pack_kind = PackKind::CreationData;
        self.pack_load = None;
        self.clear_pack_icons();
        self.pack_icons = crate::pack_icon::PackIcons::start(self.assets.clone()).ok();
        self.pack_search = crate::chat_input::ChatInput::field("");
        self.pack_draft = Some(
            self.creation_packs
                .as_ref()
                .map_or_else(Vec::new, |packs| packs.selected.clone()),
        );
        self.available_packs = self
            .creation_packs
            .as_ref()
            .map_or_else(Vec::new, |packs| packs.available.clone());
        self.selected_pack = None;
        self.available_pack_scroll = 0;
        self.selected_pack_scroll = 0;
        self.available_pack_scroll_remainder = 0.0;
        self.selected_pack_scroll_remainder = 0.0;
        self.request_pack_icons();
        self.rebuild_pack_rows();
    }

    fn clear_creation_packs(&mut self) {
        self.creation_pack_load = None;
        if let Some(packs) = self.creation_packs.take() {
            crate::generation_staging::discard_async(packs);
        }
    }

    /// Freeze the committed create-screen choices before starting a worker.
    fn freeze_initial_world(&self) -> Result<crate::world_creation::FrozenWorldCreation> {
        anyhow::ensure!(
            self.screen == Screen::CreateWorld
                && self.creation_pack_load.is_none()
                && self.pack_draft.is_none()
                && self.asset_load.is_none(),
            "world creation settings are not ready"
        );
        let frozen = match &self.creation_packs {
            Some(packs) => packs.freeze(&self.creation, self.minecraft_dir.clone()),
            None => self.creation.freeze(self.minecraft_dir.clone(), None),
        };
        frozen.validate()?;
        Ok(frozen)
    }

    fn start_initial_world(
        &self,
        options: crate::generation_pipeline::InitialWorldOptions,
    ) -> Result<crate::generation_pipeline::InitialWorldPipeline> {
        crate::generation_pipeline::InitialWorldPipeline::start(
            self.freeze_initial_world()?,
            options,
        )
    }

    fn cancel_creation_pack_selection(&mut self) {
        self.creation_pack_load = None;
        self.pack_draft = None;
        self.clear_pack_icons();
        self.available_packs.clear();
        self.screen = Screen::CreateWorld;
    }

    fn begin_creation_pack_load(&mut self) -> Result<()> {
        let selected = self
            .pack_draft
            .clone()
            .context("data pack selection is missing")?;
        let available = self.available_packs.clone();
        let minecraft_dir = self.minecraft_dir.clone();
        // Paths from a previous selection live in its private snapshot.
        let previous = self
            .creation_packs
            .as_ref()
            .map(|packs| Arc::clone(&packs.snapshot));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("creation-data-packs".into())
            .spawn(move || {
                let _previous = previous;
                let result = crate::creation_packs::CreationPacks::prepare(
                    &minecraft_dir,
                    &selected,
                    &available,
                    &worker_cancelled,
                );
                let _ = sender.send(result);
            })?;
        self.creation_pack_load = Some(PendingCreationPacks {
            result: BackgroundResult::new(receiver),
            cancelled,
        });
        Ok(())
    }

    fn poll_creation_pack_load(&mut self, alt: bool) -> bool {
        let result = match self
            .creation_pack_load
            .as_ref()
            .map(|load| load.result.try_recv())
        {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return false,
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err(anyhow::anyhow!("data pack worker stopped unexpectedly"))
            }
        };
        self.creation_pack_load = None;
        let result = result.and_then(|packs| {
            if let Err(error) = self
                .creation
                .game_rules
                .validate_features(&packs.selection.enabled_features)
            {
                crate::generation_staging::discard_async(packs);
                return Err(error);
            }
            Ok(packs)
        });
        match result {
            Ok(packs) => {
                self.creation.align_preset_index(&packs.presets, alt);
                if let Some(previous) = self.creation_packs.replace(packs) {
                    crate::generation_staging::discard_async(previous);
                }
                self.pack_draft = None;
                self.clear_pack_icons();
                self.screen = Screen::CreateWorld;
            }
            Err(error) => self.error = Some(format!("Data pack validation failed: {error:#}")),
        }
        true
    }

    fn creation_presets(&self) -> Option<&native_resources::world_presets::WorldPresets> {
        self.creation_packs
            .as_ref()
            .map(|packs| &packs.presets)
            .or_else(|| self.assets.as_ref()?.world_presets.as_ref())
    }

    fn finish_pack_selection(&mut self) {
        let Some(packs) = self.pack_draft.as_ref() else {
            return;
        };
        if *packs == self.packs && !self.pack_contents_changed {
            self.pack_draft = None;
            self.clear_pack_icons();
            return;
        }
        self.begin_asset_load(
            self.minecraft_dir.clone(),
            packs.clone(),
            AssetLoadKind::ChangePacks(None),
        );
    }

    fn add_pack(&mut self, path: PathBuf) {
        let Some(packs) = &mut self.pack_draft else {
            return;
        };
        if packs.contains(&path) {
            self.error = Some("This pack is already selected.".into());
            return;
        }
        if self.pack_kind == PackKind::CreationData
            && packs
                .iter()
                .chain(&self.available_packs)
                .any(|other| other != &path && other.file_name() == path.file_name())
        {
            self.error = Some("Another data pack already has this name.".into());
            return;
        }
        packs.push(path.clone());
        self.available_packs.retain(|available| available != &path);
        self.selected_pack = Some(packs.len() - 1);
        self.selected_pack_scroll = 0;
        self.available_pack_scroll = self
            .available_pack_scroll
            .min(self.available_packs.len().saturating_sub(1));
        if let Some(icons) = &mut self.pack_icons {
            icons.request(&path);
        }
        self.rebuild_pack_rows();
    }

    fn remove_selected_pack(&mut self) {
        let (Some(index), Some(packs)) = (self.selected_pack, &mut self.pack_draft) else {
            return;
        };
        if index >= packs.len() {
            return;
        }
        let path = packs.remove(index);
        if !self.available_packs.contains(&path) {
            self.available_packs.insert(0, path);
        }
        self.selected_pack = None;
        self.selected_pack_scroll = self.selected_pack_scroll.min(packs.len());
        self.rebuild_pack_rows();
    }

    fn move_selected_pack(&mut self, up: bool) {
        let (Some(index), Some(packs)) = (self.selected_pack, &mut self.pack_draft) else {
            return;
        };
        let other = if up {
            index.checked_add(1).filter(|other| *other < packs.len())
        } else {
            index.checked_sub(1).filter(|_| index < packs.len())
        };
        if let Some(other) = other {
            packs.swap(index, other);
            self.selected_pack = Some(other);
            self.rebuild_pack_rows();
        }
    }
}

pub fn run(options: crate::launch_options::LaunchOptions) -> Result<()> {
    let settings = menu_settings::load();
    let mut state = State::from_settings(settings, options);
    let mut event_loop = EventLoop::new().context("Cannot create the Minecraft window")?;
    loop {
        event_loop.set_control_flow(ControlFlow::Wait);
        let mut menu = Menu::new(&mut state);
        event_loop
            .run_app_on_demand(&mut menu)
            .context("Minecraft menu event loop failed")?;
        if let Some(error) = menu.error.take() {
            return Err(error);
        }
        let action = menu.action.take().unwrap_or(Action::Quit);
        drop(menu);
        match action {
            Action::Quit => return Ok(()),
            Action::Launch {
                prepared,
                return_screen,
            } => {
                let audio = state.audio.clone().map(|audio| {
                    crate::audio::UiAudio::new(
                        audio,
                        state.minecraft_dir.clone(),
                        state.packs.clone(),
                    )
                });
                let result = match *prepared {
                    PreparedLaunch::Demo {
                        atlas,
                        content,
                        assets,
                        video,
                    } => crate::run_demo(
                        &mut event_loop,
                        atlas,
                        false,
                        assets,
                        content,
                        video,
                        audio,
                        state.hud_hidden,
                        state.menu_screenshots.clone(),
                    ),
                    PreparedLaunch::World(world) => crate::run_prepared_world(
                        &mut event_loop,
                        world,
                        audio,
                        state.hud_hidden,
                        state.menu_screenshots.clone(),
                    ),
                };
                match result {
                    Ok(crate::GameExit::Quit) => return Ok(()),
                    Ok(crate::GameExit::ReturnToTitle(video, hud_hidden, assets)) => {
                        state.video = video;
                        state.hud_hidden = hud_hidden;
                        let settings = menu_settings::load();
                        state.sound = settings.sound;
                        state.language = settings.language;
                        if let Some(assets) = assets {
                            state.assets = Some(assets);
                        }
                        if let Some(audio) = &state.audio {
                            audio.set_gain(state.sound.ui_gain());
                        }
                        state.screen = Screen::Title;
                    }
                    Err(error) => {
                        state.screen = return_screen;
                        state.error = Some(format!("{error:#}"));
                    }
                }
            }
        }
    }
}

// Opt-in diagnostics for a real window. Excluded from normal release builds.
#[cfg(any(debug_assertions, test))]
#[derive(Default)]
struct MenuFrameTimings {
    screen: Option<Screen>,
    previous: Option<Instant>,
    warmup: usize,
    intervals: Vec<Duration>,
    redraw_costs: Vec<Duration>,
    reported: bool,
}

#[cfg(any(debug_assertions, test))]
impl MenuFrameTimings {
    fn record(
        &mut self,
        screen: Screen,
        start: Instant,
        redraw_cost: Duration,
        refresh_interval: Duration,
        size: (u32, u32),
        gpu: bool,
    ) {
        if self.screen != Some(screen) {
            *self = Self {
                screen: Some(screen),
                ..Self::default()
            };
        }
        if self.reported {
            return;
        }
        let previous = self.previous.replace(start);
        if self.warmup < 30 {
            self.warmup += 1;
            return;
        }
        if let Some(previous) = previous {
            self.intervals.push(start.duration_since(previous));
            self.redraw_costs.push(redraw_cost);
        }
        if self.intervals.len() == 300 {
            self.intervals.sort_unstable();
            self.redraw_costs.sort_unstable();
            let slow = self
                .intervals
                .iter()
                .filter(|interval| **interval > MENU_FRAME_INTERVAL + MENU_FRAME_INTERVAL / 2)
                .count();
            eprintln!(
                "Menu frame timings: screen={screen:?} size={}x{} gpu={gpu} refresh={refresh_interval:?} schedule={MENU_FRAME_INTERVAL:?} samples=300 redraw-interval median={:?} p95={:?} p99={:?} max={:?} over-1.5-schedule={slow}; redraw-call median={:?} p95={:?} p99={:?}. Intervals are CPU event timings, not display scanout.",
                size.0,
                size.1,
                self.intervals[150],
                self.intervals[285],
                self.intervals[297],
                self.intervals[299],
                self.redraw_costs[150],
                self.redraw_costs[285],
                self.redraw_costs[297],
            );
            self.reported = true;
        }
    }
}

struct PanoramaClock {
    last: Instant,
    seconds: f64,
    speed: f64,
}

// A completed panorama may still be shown after a pointer or focus change,
// but never after the underlying screen, size, GUI scale, assets or blur changed.
struct SoftwareScene {
    screen: Screen,
    size: (u32, u32),
    scale: u32,
    blur: u8,
    assets: Option<Weak<MenuAssets>>,
}

fn same_asset_identity<T>(left: Option<&Weak<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Weak::ptr_eq(left, &Arc::downgrade(right)),
        (None, None) => true,
        _ => false,
    }
}

impl SoftwareScene {
    fn matches(
        &self,
        screen: Screen,
        size: (u32, u32),
        scale: u32,
        blur: u8,
        assets: &Option<Arc<MenuAssets>>,
    ) -> bool {
        self.screen == screen
            && self.size == size
            && self.scale == scale
            && self.blur == blur
            && same_asset_identity(self.assets.as_ref(), assets.as_ref())
    }
}

impl PanoramaClock {
    fn new(now: Instant, speed: f64) -> Self {
        Self {
            last: now,
            seconds: 0.0,
            speed,
        }
    }

    fn sample(&mut self, now: Instant, speed: f64) -> f32 {
        self.seconds = wrap_panorama_seconds(
            self.seconds + now.saturating_duration_since(self.last).as_secs_f64() * self.speed,
        );
        self.last = now;
        self.speed = speed;
        self.seconds as f32
    }
}

/// Java wraps its panorama angle to [-180, 180) degrees. This clock uses two
/// degrees per second, so one revolution is 180 seconds. Keep the clock small
/// before converting to f32; otherwise a long-running menu loses frame steps.
pub(crate) fn wrap_panorama_seconds(seconds: f64) -> f64 {
    if (-90.0..90.0).contains(&seconds) {
        return seconds;
    }
    let mut wrapped = seconds % 180.0;
    if wrapped >= 90.0 {
        wrapped -= 180.0;
    } else if wrapped < -90.0 {
        wrapped += 180.0;
    }
    wrapped
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum PackFocus {
    Available(PathBuf),
    Selected(PathBuf),
    Default,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackTabTarget {
    Available,
    Selected,
    Button(ButtonId),
}

struct Menu<'a> {
    state: &'a mut State,
    window: Option<Arc<Window>>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    gpu: Option<MenuGpuWorker>,
    software: Option<MenuSoftwareWorker>,
    software_overlay: Option<Arc<Canvas>>,
    software_generation: u64,
    software_scene: Option<SoftwareScene>,
    software_frame_due: bool,
    screenshots: Option<Rc<crate::screenshot::MenuScreenshots>>,
    screenshot_requests: std::collections::VecDeque<PathBuf>,
    #[cfg(test)]
    software_presented: Option<((u32, u32), u64, usize)>,
    overlay_dirty: bool,
    caret_owner: Option<ButtonId>,
    caret_rendered: Option<(ButtonId, bool)>,
    hover_buttons: Option<Rc<[Button]>>,
    occluded: bool,
    refresh_interval: Duration,
    cursor: (i32, i32),
    cursor_raw: Option<(f64, f64)>,
    focused: Option<ButtonId>,
    pack_focus: Option<PackFocus>,
    modifiers: winit::keyboard::ModifiersState,
    action: Option<Action>,
    error: Option<anyhow::Error>,
    panorama: PanoramaClock,
    next_frame: Instant,
    next_pack_scan: Instant,
    inactivity: crate::frame_pacer::InactivityTracker,
    #[cfg(any(debug_assertions, test))]
    frame_timings: Option<MenuFrameTimings>,
    dialog: Option<mpsc::Receiver<(ButtonId, Option<PathBuf>)>>,
    last_world_click: Option<(usize, Instant)>,
    last_language_click: Option<(String, Instant)>,
    language_ui: Option<crate::language_ui::LanguageUi>,
    game_rules_ui: Option<crate::game_rules_ui::GameRulesUi>,
    size: (u32, u32),
    scale: u32,
    video_ui: VideoUi,
    sound_ui: SoundUi,
    mouse_ui: MouseUi,
    sprint_window_ui: SprintWindowUi,
    accessibility_ui: crate::accessibility_ui::AccessibilityUi,
    fov_ui: FovSlider,
    slider_mouse_pressed: bool,
    pending_launch: Option<PendingLaunch>,
    pending_recovery: Option<mpsc::Receiver<Result<bool>>>,
    recovery_world: Option<PathBuf>,
    recovery_return_screen: Screen,
}

impl<'a> Menu<'a> {
    fn open_game_rules(&mut self) {
        self.game_rules_ui = Some(crate::game_rules_ui::GameRulesUi::new(
            self.state.creation.game_rules,
            self.state.assets.as_deref(),
            &[],
        ));
        self.state.screen = Screen::GameRules;
        self.focused = Some(ButtonId::GameRuleSearch);
    }

    fn accept_game_rules(&mut self) -> bool {
        let Some(rules) = self.game_rules_ui.as_ref().and_then(|ui| ui.result()) else {
            return false;
        };
        self.state.creation.game_rules = rules;
        self.game_rules_ui = None;
        self.state.screen = Screen::CreateWorld;
        self.focused = None;
        true
    }

    fn cancel_game_rules(&mut self) {
        self.game_rules_ui = None;
        self.state.screen = Screen::CreateWorld;
        self.focused = None;
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
    }

    fn cancel_language(&mut self) {
        self.language_ui = None;
        self.state.screen = Screen::Options;
        self.focused = None;
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
    }

    fn request_screenshot(&mut self) {
        if self.screenshots.is_none() {
            self.state.error = Some("Screenshot writer unavailable".into());
            self.invalidate();
        } else if self.screenshot_requests.len() >= 4 {
            self.state.error = Some("Screenshot queue is full".into());
            self.invalidate();
        } else {
            self.screenshot_requests
                .push_back(self.state.minecraft_dir.clone());
            self.software_frame_due = true;
        }
    }

    fn new(state: &'a mut State) -> Self {
        if state.screen == Screen::Packs {
            state.rebuild_pack_rows();
        }
        let video_ui = VideoUi::new(state.video);
        let fov_ui = FovSlider::new(state.video.fov);
        let mut panorama = PanoramaClock::new(Instant::now(), state.video.panorama_speed.value());
        panorama.seconds = state.panorama_seconds;
        Self {
            state,
            window: None,
            surface: None,
            gpu: None,
            software: None,
            software_overlay: None,
            software_generation: 0,
            software_scene: None,
            software_frame_due: false,
            screenshots: None,
            screenshot_requests: std::collections::VecDeque::new(),
            #[cfg(test)]
            software_presented: None,
            overlay_dirty: true,
            caret_owner: None,
            caret_rendered: None,
            hover_buttons: None,
            occluded: false,
            refresh_interval: Duration::from_nanos(1_000_000_000 / 60),
            cursor: (-1, -1),
            cursor_raw: None,
            focused: None,
            pack_focus: None,
            modifiers: winit::keyboard::ModifiersState::empty(),
            action: None,
            error: None,
            panorama,
            next_frame: Instant::now(),
            next_pack_scan: Instant::now(),
            inactivity: crate::frame_pacer::InactivityTracker::new(Instant::now()),
            #[cfg(any(debug_assertions, test))]
            frame_timings: std::env::var_os("NATIVE_MENU_FRAME_TIMINGS")
                .map(|_| MenuFrameTimings::default()),
            dialog: None,
            last_world_click: None,
            last_language_click: None,
            language_ui: None,
            game_rules_ui: None,
            size: (0, 0),
            scale: 1,
            video_ui,
            sound_ui: SoundUi::default(),
            mouse_ui: MouseUi::default(),
            sprint_window_ui: SprintWindowUi::default(),
            accessibility_ui: crate::accessibility_ui::AccessibilityUi::default(),
            fov_ui,
            slider_mouse_pressed: false,
            pending_launch: None,
            pending_recovery: None,
            recovery_world: None,
            recovery_return_screen: Screen::Worlds,
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
        self.error = Some(error);
        event_loop.exit();
    }

    fn play_button_sound(&mut self) {
        if self.state.assets.is_none() {
            return;
        }
        if self.state.audio.is_none() {
            self.state.audio = crate::audio::Audio::new().ok();
        }
        if let Some(audio) = &self.state.audio {
            audio.set_gain(self.state.sound.ui_gain());
            audio.click(&self.state.minecraft_dir, &self.state.packs);
        }
    }

    fn toggle_fullscreen(&mut self) {
        self.state.video.fullscreen = !self.state.video.fullscreen;
        self.state.video_dirty = true;
        if let Some(window) = &self.window {
            crate::apply_fullscreen(window, self.state.video.fullscreen);
        }
        self.invalidate();
    }

    fn update_gui_scale(&mut self) {
        self.scale = gui_scale_for_font(
            self.size.0,
            self.size.1,
            self.state.video.gui_scale,
            self.state.video.force_unicode_font,
        );
        if let Some((x, y)) = self.cursor_raw {
            self.cursor = gui_cursor(self.size, self.scale, (x, y));
        }
        let (_, height) = self.logical_size();
        self.video_ui.resize(height);
        self.accessibility_ui.resize(height);
        self.sound_ui.resize(height);
    }

    fn begin_launch(&mut self, request: LaunchRequest) -> Result<()> {
        if self.pending_launch.is_some() {
            return Ok(());
        }
        let directory = self.state.minecraft_dir.clone();
        let packs = self.state.packs.clone();
        let assets = self.state.assets.clone();
        let video = self.state.video;
        let return_screen = self.state.screen;
        let launch_world = match request {
            LaunchRequest::World { .. } => Some(
                self.state
                    .chosen_world()
                    .context("Select a world first")?
                    .to_path_buf(),
            ),
            LaunchRequest::Demo => None,
        };
        let result = match request {
            LaunchRequest::Demo => spawn_launch(move || {
                let atlas = load_atlas_with_packs(&directory, &packs)?;
                let mut resources = native_resources::packs::ResourceStack::open(&directory)?;
                let recipes = native_resources::recipes::CraftingRecipes::load(&mut resources)?;
                let tools = crate::load_tool_transformers(&mut resources)?;
                let loot = crate::load_block_loot(&mut resources, &tools)?;
                let enchantments =
                    native_resources::enchantments::OxygenEnchantments::load(&mut resources)?;
                let demo_time = crate::clock_motion::DemoTime::load(&mut resources).ok();
                Ok(PreparedLaunch::Demo {
                    atlas,
                    content: crate::SessionContent {
                        recipes: Some(Arc::new(recipes)),
                        loot: Some(Arc::new(loot)),
                        enchantments: Some(Arc::new(enchantments)),
                        tools: tools.map(Some),
                        demo_time: demo_time.map(Arc::new),
                    },
                    assets,
                    video,
                })
            })?,
            LaunchRequest::World { play } => {
                let world = launch_world.clone().context("Select a world first")?;
                #[cfg(debug_assertions)]
                let options = self.state.view_options(play)?;
                #[cfg(not(debug_assertions))]
                let options = self.state.view_options(play);
                let dimension = options.dimension.map(str::to_owned);
                let report = options.block_report.map(Path::to_path_buf);
                let chunk = options.chunk;
                let radius = options.radius;
                let smoke_test = options.smoke_test;
                let video = options.video;
                spawn_launch(move || {
                    let options = ViewOptions {
                        dimension: dimension.as_deref(),
                        chunk,
                        radius,
                        smoke_test,
                        block_report: report.as_deref(),
                        play,
                        video,
                    };
                    crate::prepare_existing_world(&world, &directory, &packs, options, assets)
                        .map(PreparedLaunch::World)
                })?
            }
        };
        self.state.error = None;
        self.state.screen = Screen::Launching;
        self.pending_launch = Some(PendingLaunch {
            result: BackgroundResult::new(result),
            return_screen,
            world: launch_world,
        });
        self.invalidate();
        Ok(())
    }

    fn poll_launch(&mut self, event_loop: &ActiveEventLoop) {
        let result = match self
            .pending_launch
            .as_ref()
            .map(|pending| pending.result.try_recv())
        {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return,
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err(anyhow::anyhow!("World loading stopped unexpectedly."))
            }
        };
        let pending = self.pending_launch.take().expect("completed launch");
        match result {
            Ok(prepared) => {
                self.action = Some(Action::Launch {
                    prepared: Box::new(prepared),
                    return_screen: pending.return_screen,
                });
                event_loop.exit();
            }
            Err(error) => {
                if error
                    .downcast_ref::<native_persistence::save::InterruptedWorldSave>()
                    .is_some()
                    && let Some(world) = pending.world
                {
                    self.recovery_world = Some(world);
                    self.recovery_return_screen = pending.return_screen;
                    self.state.screen = Screen::RecoverWorld;
                    self.state.error = None;
                    self.focused = Some(ButtonId::Done);
                } else {
                    self.state.screen = pending.return_screen;
                    self.state.error = Some(self.world_error_text(&error));
                }
                self.invalidate();
            }
        }
    }

    fn world_error_text(&self, error: &anyhow::Error) -> String {
        if error
            .downcast_ref::<native_persistence::save::WorldInUse>()
            .is_some()
        {
            self.state
                .assets
                .as_ref()
                .map_or("World is already in use.", |assets| {
                    assets.translate("selectWorld.locked", "World is already in use.")
                })
                .to_owned()
        } else {
            format!("{error:#}")
        }
    }

    fn begin_recovery(&mut self) -> Result<()> {
        if self.pending_recovery.is_some() {
            return Ok(());
        }
        let world = self
            .recovery_world
            .clone()
            .context("Select a world first")?;
        let (sender, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("world-recovery".into())
            .spawn(move || {
                let _ = sender
                    .send(native_persistence::save::WorldWriteGuard::recover_interrupted(&world));
            })?;
        self.state.error = None;
        self.state.screen = Screen::RecoveringWorld;
        self.pending_recovery = Some(result);
        self.focused = None;
        self.invalidate();
        Ok(())
    }

    fn poll_recovery(&mut self) {
        let result = match self.pending_recovery.as_ref().map(mpsc::Receiver::try_recv) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return,
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err(anyhow::anyhow!("World recovery stopped unexpectedly."))
            }
        };
        self.pending_recovery = None;
        match result {
            Ok(_) => {
                self.state.screen = self.recovery_return_screen;
                self.recovery_world = None;
                self.state.error = None;
            }
            Err(error) => {
                self.state.screen = Screen::RecoverWorld;
                self.state.error = Some(self.world_error_text(&error));
                self.focused = Some(ButtonId::Done);
            }
        }
        self.invalidate();
    }

    fn use_software_renderer(&mut self) -> Result<()> {
        let window = self
            .window
            .as_ref()
            .context("Menu window unavailable")?
            .clone();
        self.gpu = None;
        let context =
            softbuffer::Context::new(window.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
        self.surface = Some(
            softbuffer::Surface::new(&context, window.clone())
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        );
        self.software = Some(MenuSoftwareWorker::new(window)?);
        self.software_overlay = None;
        self.software_scene = None;
        self.overlay_dirty = true;
        Ok(())
    }

    fn animation_active(&self) -> bool {
        self.state.assets.is_some() && !self.occluded && self.size.0 > 0 && self.size.1 > 0
    }

    fn update_caret(&mut self, now: Instant) -> Option<(ButtonId, bool)> {
        let owner = match (self.state.screen, self.state.creation_tab, self.focused) {
            (Screen::CreateWorld, CreationTab::Game, Some(ButtonId::CreationName)) => {
                Some(ButtonId::CreationName)
            }
            (Screen::CreateWorld, CreationTab::World, Some(ButtonId::CreationSeed)) => {
                Some(ButtonId::CreationSeed)
            }
            (Screen::Language, _, Some(ButtonId::LanguageSearch)) if self.language_ui.is_some() => {
                Some(ButtonId::LanguageSearch)
            }
            (Screen::GameRules, _, Some(ButtonId::GameRuleSearch))
                if self.game_rules_ui.is_some() =>
            {
                Some(ButtonId::GameRuleSearch)
            }
            (Screen::Packs, _, Some(ButtonId::PackSearch)) => Some(ButtonId::PackSearch),
            (Screen::GameRules, _, Some(ButtonId::GameRule(index)))
                if self
                    .game_rules_ui
                    .as_ref()
                    .is_some_and(|ui| ui.is_integer(index)) =>
            {
                Some(ButtonId::GameRule(index))
            }
            _ => None,
        };
        if owner != self.caret_owner {
            self.caret_owner = owner;
            self.caret_rendered = None;
            self.overlay_dirty = true;
            match owner {
                Some(ButtonId::CreationName) => self.state.creation.name.reset_focus_at(now),
                Some(ButtonId::CreationSeed) => self.state.creation.seed.reset_focus_at(now),
                Some(ButtonId::LanguageSearch) => {
                    if let Some(ui) = &mut self.language_ui {
                        ui.search.reset_focus_at(now);
                    }
                }
                Some(ButtonId::GameRuleSearch) => {
                    if let Some(ui) = &mut self.game_rules_ui {
                        ui.search.reset_focus_at(now);
                    }
                }
                Some(ButtonId::PackSearch) => self.state.pack_search.reset_focus_at(now),
                Some(ButtonId::GameRule(index)) => {
                    if let Some(input) = self
                        .game_rules_ui
                        .as_mut()
                        .and_then(|ui| ui.input_mut(index))
                    {
                        input.reset_focus_at(now);
                    }
                }
                _ => {}
            }
        }
        let input = match owner {
            Some(ButtonId::CreationName) => Some(&self.state.creation.name),
            Some(ButtonId::CreationSeed) => Some(&self.state.creation.seed),
            Some(ButtonId::LanguageSearch) => self.language_ui.as_ref().map(|ui| &ui.search),
            Some(ButtonId::GameRuleSearch) => self.game_rules_ui.as_ref().map(|ui| &ui.search),
            Some(ButtonId::PackSearch) => Some(&self.state.pack_search),
            Some(ButtonId::GameRule(index)) => {
                self.game_rules_ui.as_ref().and_then(|ui| ui.input(index))
            }
            _ => None,
        };
        let current = owner
            .zip(input)
            .map(|(id, input)| (id, !input.composing() && input.blink_key_at(now) % 2 == 0));
        if current != self.caret_rendered {
            self.overlay_dirty = true;
        }
        current
    }

    fn invalidate(&mut self) {
        self.hover_buttons = None;
        self.invalidate_overlay();
    }

    fn invalidate_overlay(&mut self) {
        self.overlay_dirty = true;
        // While the panorama is running, coalesce interaction changes into the
        // next scheduled frame instead of rendering an extra frame per input.
        if !self.animation_active()
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
    }

    fn logical_size(&self) -> (i32, i32) {
        let size = gui_size(self.size, self.scale);
        (size.0 as i32, size.1 as i32)
    }

    fn clamp_pack_scrolls(&mut self) {
        let visible = ((self.logical_size().1 - 148) / 36).max(1) as usize;
        self.state.available_pack_scroll = self
            .state
            .available_pack_scroll
            .min(self.state.available_pack_rows.len().saturating_sub(visible));
        self.state.selected_pack_scroll = self
            .state
            .selected_pack_scroll
            .min(self.state.selected_pack_rows.len().saturating_sub(visible));
    }

    fn hover_buttons(&mut self) -> Rc<[Button]> {
        if let Some(buttons) = &self.hover_buttons {
            return Rc::clone(buttons);
        }
        let buttons: Rc<[Button]> = self.buttons().into();
        self.hover_buttons = Some(Rc::clone(&buttons));
        buttons
    }

    fn hover_target(
        &self,
        buttons: &[Button],
        cursor: (i32, i32),
    ) -> (
        Option<ButtonId>,
        Option<(bool, usize, Option<PackIconAction>)>,
    ) {
        let button = buttons
            .iter()
            .find(|button| button.active && self.button_contains(button, cursor))
            .map(|button| button.id);
        if self.state.screen == Screen::GameRules {
            let (w, h) = self.logical_size();
            let rule = self
                .game_rules_ui
                .as_ref()
                .and_then(|ui| ui.hovered_rule(w, h, cursor));
            return (button, rule.map(|index| (false, index, None)));
        }
        if self.state.screen != Screen::Packs || cursor.1 < 66 {
            return (button, None);
        }
        let (w, h) = self.logical_size();
        let row = (cursor.1 - 66) / 36;
        let row_y = (cursor.1 - 66) % 36;
        let visible = (h - 148).max(0) / 36;
        if row >= visible || row_y >= 34 {
            return (button, None);
        }
        let row = row as usize;
        let hovered = if (w / 2 - 213..w / 2 - 17).contains(&cursor.0) {
            let index = self.state.available_pack_scroll + row;
            (index < self.state.available_pack_rows.len()).then(|| {
                let icon = pack_icon_rect(pack_row_rect(w, row, true));
                (
                    true,
                    index,
                    pack_icon_action(PackControls::Available, icon, cursor),
                )
            })
        } else if (w / 2 + 17..w / 2 + 213).contains(&cursor.0) {
            let index = self.state.selected_pack_scroll + row;
            let count = self.state.selected_packs().len();
            self.state
                .selected_pack_rows
                .get(index)
                .copied()
                .flatten()
                .map(|actual| {
                    let controls = PackControls::Selected {
                        can_move_up: actual + 1 < count,
                        can_move_down: actual > 0,
                    };
                    let icon = pack_icon_rect(pack_row_rect(w, row, false));
                    (false, index, pack_icon_action(controls, icon, cursor))
                })
        } else {
            None
        };
        (button, hovered)
    }

    fn click_pack_row(&mut self, cursor: (i32, i32)) -> bool {
        if self.state.screen != Screen::Packs
            || self.state.asset_load.is_some()
            || self.state.creation_pack_load.is_some()
            || cursor.1 < 66
        {
            return false;
        }
        let (width, height) = self.logical_size();
        let row = ((cursor.1 - 66) / 36) as usize;
        if row >= (height - 148).max(0) as usize / 36 {
            return false;
        }
        let available = pack_row_rect(width, row, true);
        if available.contains(cursor.0, cursor.1) {
            let index = self.state.available_pack_scroll + row;
            if let Some(path) = self
                .state
                .available_pack_rows
                .get(index)
                .and_then(|index| self.state.available_packs.get(*index))
                .cloned()
            {
                if pack_icon_action(PackControls::Available, pack_icon_rect(available), cursor)
                    == Some(PackIconAction::Select)
                {
                    self.state.add_pack(path.clone());
                    self.focus_pack(PackFocus::Selected(path));
                } else {
                    self.focus_pack(PackFocus::Available(path));
                }
                return true;
            }
            return false;
        }
        let selected = pack_row_rect(width, row, false);
        if !selected.contains(cursor.0, cursor.1) {
            return false;
        }
        let visual = self.state.selected_pack_scroll + row;
        let Some(index) = self.state.selected_pack_rows.get(visual).copied() else {
            return false;
        };
        let Some(index) = index else {
            self.focus_pack(PackFocus::Default);
            return true;
        };
        let count = self.state.selected_packs().len();
        let path = self.state.selected_packs()[index].clone();
        self.state.selected_pack = Some(index);
        let controls = PackControls::Selected {
            can_move_up: index + 1 < count,
            can_move_down: index > 0,
        };
        let focus = match pack_icon_action(controls, pack_icon_rect(selected), cursor) {
            Some(PackIconAction::Unselect) => {
                self.state.remove_selected_pack();
                PackFocus::Available(path)
            }
            Some(PackIconAction::MoveUp) => {
                self.state.move_selected_pack(true);
                PackFocus::Selected(path)
            }
            Some(PackIconAction::MoveDown) => {
                self.state.move_selected_pack(false);
                PackFocus::Selected(path)
            }
            Some(PackIconAction::Select) | None => PackFocus::Selected(path),
        };
        self.focus_pack(focus);
        true
    }

    fn focus_pack(&mut self, focus: PackFocus) {
        let visible = ((self.logical_size().1 - 148) / 36).max(1) as usize;
        let location = match &focus {
            PackFocus::Available(path) => self
                .state
                .available_pack_rows
                .iter()
                .position(|index| self.state.available_packs[*index] == *path)
                .map(|index| (true, index, None)),
            PackFocus::Selected(path) => self
                .state
                .selected_pack_rows
                .iter()
                .position(|index| {
                    index.is_some_and(|index| self.state.selected_packs()[index] == *path)
                })
                .map(|row| (false, row, self.state.selected_pack_rows[row])),
            PackFocus::Default => self
                .state
                .selected_pack_rows
                .iter()
                .position(Option::is_none)
                .map(|row| (false, row, None)),
        };
        let Some((available, row, selected)) = location else {
            self.pack_focus = None;
            return;
        };
        let scroll = if available {
            &mut self.state.available_pack_scroll
        } else {
            &mut self.state.selected_pack_scroll
        };
        if row < *scroll {
            *scroll = row;
        } else if row >= *scroll + visible {
            *scroll = row + 1 - visible;
        }
        self.state.selected_pack = selected;
        self.state.pack_search.set_preedit(String::new());
        self.state.pack_search.end_drag();
        self.focused = None;
        self.pack_focus = Some(focus);
        if let Some(window) = &self.window {
            window.set_ime_allowed(false);
        }
    }

    fn pack_key(&mut self, code: Option<KeyCode>, shift: bool) -> bool {
        if self.state.screen != Screen::Packs
            || self.focused.is_some()
            || self.state.creation_pack_load.is_some()
        {
            return false;
        }
        let Some(focus) = self.pack_focus.clone() else {
            return false;
        };
        match code {
            Some(KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space) => match focus {
                PackFocus::Available(path) => {
                    if self.state.available_packs.contains(&path) {
                        self.state.add_pack(path.clone());
                        self.focus_pack(PackFocus::Selected(path));
                    }
                }
                PackFocus::Selected(path) => {
                    if let Some(index) = self.state.selected_packs().iter().position(|p| p == &path)
                    {
                        self.state.selected_pack = Some(index);
                        self.state.remove_selected_pack();
                        self.focus_pack(PackFocus::Available(path));
                    }
                }
                PackFocus::Default => {}
            },
            Some(KeyCode::ArrowUp | KeyCode::ArrowDown) => {
                let up = code == Some(KeyCode::ArrowUp);
                match focus {
                    PackFocus::Available(path) => {
                        if let Some(index) =
                            self.state.available_packs.iter().position(|p| p == &path)
                        {
                            if shift {
                                let other = if up {
                                    index.checked_sub(1)
                                } else {
                                    (index + 1 < self.state.available_packs.len())
                                        .then_some(index + 1)
                                };
                                if let Some(other) = other {
                                    self.state.available_packs.swap(index, other);
                                    self.state.rebuild_pack_rows();
                                    self.focus_pack(PackFocus::Available(path));
                                }
                            } else if let Some(row) = self
                                .state
                                .available_pack_rows
                                .iter()
                                .position(|item| *item == index)
                            {
                                let next = if up {
                                    row.checked_sub(1)
                                } else {
                                    (row + 1 < self.state.available_pack_rows.len())
                                        .then_some(row + 1)
                                };
                                if let Some(next) = next {
                                    self.focus_pack(PackFocus::Available(
                                        self.state.available_packs
                                            [self.state.available_pack_rows[next]]
                                            .clone(),
                                    ));
                                }
                            }
                        }
                    }
                    PackFocus::Selected(path) => {
                        if let Some(index) =
                            self.state.selected_packs().iter().position(|p| p == &path)
                        {
                            if shift {
                                self.state.selected_pack = Some(index);
                                self.state.move_selected_pack(up);
                                self.focus_pack(PackFocus::Selected(path));
                            } else if let Some(row) = self
                                .state
                                .selected_pack_rows
                                .iter()
                                .position(|item| *item == Some(index))
                            {
                                let next = if up {
                                    row.checked_sub(1)
                                } else {
                                    (row + 1 < self.state.selected_pack_rows.len())
                                        .then_some(row + 1)
                                };
                                if let Some(next) = next {
                                    let focus = match self.state.selected_pack_rows[next] {
                                        Some(index) => PackFocus::Selected(
                                            self.state.selected_packs()[index].clone(),
                                        ),
                                        None => PackFocus::Default,
                                    };
                                    self.focus_pack(focus);
                                }
                            }
                        }
                    }
                    PackFocus::Default => {
                        if !shift
                            && up
                            && let Some(row) = self
                                .state
                                .selected_pack_rows
                                .iter()
                                .position(Option::is_none)
                            && let Some(Some(index)) = row
                                .checked_sub(1)
                                .and_then(|row| self.state.selected_pack_rows.get(row))
                                .copied()
                        {
                            self.focus_pack(PackFocus::Selected(
                                self.state.selected_packs()[index].clone(),
                            ));
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn pack_tab(&mut self, shift: bool) -> bool {
        if self.state.screen != Screen::Packs {
            return false;
        }
        if self.state.creation_pack_load.is_some() {
            self.pack_focus = None;
            self.focused = Some(ButtonId::Done);
            return true;
        }
        self.state.pack_search.set_preedit(String::new());
        self.state.pack_search.end_drag();
        let mut targets = vec![PackTabTarget::Button(ButtonId::PackSearch)];
        if !self.state.available_pack_rows.is_empty() {
            targets.push(PackTabTarget::Available);
        }
        if !self.state.selected_pack_rows.is_empty() {
            targets.push(PackTabTarget::Selected);
        }
        targets.extend(
            self.buttons()
                .into_iter()
                .filter(|button| button.active && button.id != ButtonId::PackSearch)
                .map(|button| PackTabTarget::Button(button.id)),
        );
        let current = self
            .focused
            .map(PackTabTarget::Button)
            .or_else(|| match &self.pack_focus {
                Some(PackFocus::Available(_)) => Some(PackTabTarget::Available),
                Some(PackFocus::Selected(_) | PackFocus::Default) => Some(PackTabTarget::Selected),
                None => None,
            });
        let next = current
            .and_then(|target| targets.iter().position(|candidate| *candidate == target))
            .map_or_else(
                || if shift { targets.len() - 1 } else { 0 },
                |index| {
                    if shift {
                        (index + targets.len() - 1) % targets.len()
                    } else {
                        (index + 1) % targets.len()
                    }
                },
            );
        match targets[next] {
            PackTabTarget::Available => self.focus_pack(PackFocus::Available(
                self.state.available_packs[self.state.available_pack_rows[0]].clone(),
            )),
            PackTabTarget::Selected => match self.state.selected_pack_rows[0] {
                Some(index) => self.focus_pack(PackFocus::Selected(
                    self.state.selected_packs()[index].clone(),
                )),
                None => self.focus_pack(PackFocus::Default),
            },
            PackTabTarget::Button(id) => {
                self.pack_focus = None;
                self.focused = Some(id);
                if let Some(window) = &self.window {
                    window.set_ime_allowed(id == ButtonId::PackSearch);
                }
            }
        }
        true
    }

    fn button_contains(&self, button: &Button, cursor: (i32, i32)) -> bool {
        if let ButtonId::SoundSlider(category) = button.id {
            let (w, h) = self.logical_size();
            return self.sound_ui.hit(w, h, cursor) == Some(category);
        }
        if let Some(control) = button.id.accessibility_control() {
            let (w, h) = self.logical_size();
            return self.accessibility_ui.hit_control(w, h, cursor) == Some(control);
        }
        let expected = match button.id {
            ButtonId::VideoFps => Some(VideoControl::Framerate),
            ButtonId::VideoVsync => Some(VideoControl::Vsync),
            ButtonId::VideoFullscreen => Some(VideoControl::Fullscreen),
            ButtonId::VideoBrightness => Some(VideoControl::Brightness),
            ButtonId::VideoGuiScale => Some(VideoControl::GuiScale),
            ButtonId::VideoInactivity => Some(VideoControl::Inactivity),
            ButtonId::VideoAttackIndicator => Some(VideoControl::AttackIndicator),
            ButtonId::VideoBlur => Some(VideoControl::MenuBlur),
            ButtonId::VideoDistance => Some(VideoControl::RenderDistance),
            ButtonId::VideoSimulationDistance => Some(VideoControl::SimulationDistance),
            ButtonId::VideoBlend => Some(VideoControl::BiomeBlend),
            ButtonId::VideoWeather => Some(VideoControl::WeatherRadius),
            _ => None,
        };
        if let Some(expected) = expected {
            let (w, h) = self.logical_size();
            self.video_ui.hit(w, h, cursor) == Some(expected)
        } else {
            button.rect.contains(cursor.0, cursor.1)
        }
    }

    fn buttons(&self) -> Vec<Button> {
        let (w, h) = self.logical_size();
        let x = w / 2 - 100;
        let y = h / 4 + 48;
        let tr = |key: &str, fallback: &str| {
            self.state.assets.as_ref().map_or_else(
                || fallback.to_owned(),
                |assets| assets.translate(key, fallback).to_owned(),
            )
        };
        let mut result = Vec::new();
        let mut add = |id, x, y, width, label: String, active| {
            result.push(Button {
                id,
                rect: Rect {
                    x,
                    y,
                    w: width,
                    h: 20,
                },
                label,
                active,
            })
        };
        match self.state.screen {
            Screen::Launching | Screen::RecoveringWorld => {}
            Screen::RecoverWorld => {
                add(
                    ButtonId::RecoverWorld,
                    w / 2 - 154,
                    h / 2 + 28,
                    150,
                    tr("mco.backup.button.restore", "Restore"),
                    true,
                );
                add(
                    ButtonId::Done,
                    w / 2 + 4,
                    h / 2 + 28,
                    150,
                    tr("gui.cancel", "Cancel"),
                    true,
                );
            }
            Screen::Loading => {
                add(
                    ButtonId::Quit,
                    x,
                    h / 2 + 24,
                    200,
                    tr("menu.quit", "Quit Game"),
                    true,
                );
            }
            Screen::Missing => {
                add(
                    ButtonId::ChooseMinecraft,
                    x,
                    h / 2,
                    200,
                    "Choose Minecraft Folder...".into(),
                    true,
                );
                add(
                    ButtonId::Quit,
                    x,
                    h / 2 + 24,
                    200,
                    tr("menu.quit", "Quit Game"),
                    true,
                );
            }
            Screen::Title => {
                add(
                    ButtonId::Singleplayer,
                    x,
                    y,
                    200,
                    tr("menu.singleplayer", "Singleplayer"),
                    true,
                );
                add(
                    ButtonId::Multiplayer,
                    x,
                    y + 24,
                    200,
                    tr("menu.multiplayer", "Multiplayer"),
                    false,
                );
                add(
                    ButtonId::Realms,
                    x,
                    y + 48,
                    200,
                    tr("menu.online", "Minecraft Realms"),
                    false,
                );
                add(
                    ButtonId::Options,
                    x,
                    y + 84,
                    98,
                    tr("menu.options", "Options..."),
                    true,
                );
                add(
                    ButtonId::Quit,
                    x + 102,
                    y + 84,
                    98,
                    tr("menu.quit", "Quit Game"),
                    true,
                );
            }
            Screen::Worlds => {
                let selected =
                    self.state.world_load.is_none() && self.state.chosen_world().is_some();
                add(
                    ButtonId::PlayWorld,
                    w / 2 - 154,
                    h - 76,
                    150,
                    tr("selectWorld.select", "Play Selected World"),
                    selected,
                );
                add(
                    ButtonId::CreateWorld,
                    w / 2 + 4,
                    h - 76,
                    150,
                    tr("selectWorld.create", "Create New World"),
                    self.state.world_load.is_none(),
                );
                #[cfg(debug_assertions)]
                add(
                    ButtonId::PreviewWorld,
                    w / 2 - 154,
                    h - 52,
                    100,
                    "Preview".into(),
                    selected,
                );
                #[cfg(debug_assertions)]
                add(
                    ButtonId::WorldSettings,
                    w / 2 - 50,
                    h - 52,
                    100,
                    "World Settings...".into(),
                    true,
                );
                #[cfg(debug_assertions)]
                add(
                    ButtonId::BrowseWorld,
                    w / 2 + 54,
                    h - 52,
                    100,
                    "Open Folder...".into(),
                    self.state.world_load.is_none(),
                );
                #[cfg(not(debug_assertions))]
                add(
                    ButtonId::BrowseWorld,
                    x,
                    h - 52,
                    200,
                    "Open Folder...".into(),
                    self.state.world_load.is_none(),
                );
                add(
                    ButtonId::Demo,
                    w / 2 - 154,
                    h - 28,
                    150,
                    "Play Demo World".into(),
                    true,
                );
                add(
                    ButtonId::Done,
                    w / 2 + 4,
                    h - 28,
                    150,
                    tr("gui.cancel", "Cancel"),
                    true,
                );
            }
            Screen::CreateWorld => {
                use crate::world_creation::{Difficulty, GameMode};
                let settings = &self.state.creation;
                let top = ((h - 32) / 2 - 70).max(40);
                for (i, (id, key, fallback)) in [
                    (
                        ButtonId::CreationGameTab,
                        "createWorld.tab.game.title",
                        "Game",
                    ),
                    (
                        ButtonId::CreationWorldTab,
                        "createWorld.tab.world.title",
                        "World",
                    ),
                    (
                        ButtonId::CreationMoreTab,
                        "createWorld.tab.more.title",
                        "More",
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    add(
                        id,
                        w / 2 - 150 + i as i32 * 100,
                        0,
                        100,
                        tr(key, fallback),
                        true,
                    );
                }
                let yes_no = |value| {
                    if value {
                        tr("options.on", "ON")
                    } else {
                        tr("options.off", "OFF")
                    }
                };
                match self.state.creation_tab {
                    CreationTab::Game => {
                        let (mode_key, mode) = if settings.is_debug() {
                            ("selectWorld.gameMode.spectator", "Spectator")
                        } else {
                            match settings.mode {
                                GameMode::Survival => ("selectWorld.gameMode.survival", "Survival"),
                                GameMode::Hardcore => ("selectWorld.gameMode.hardcore", "Hardcore"),
                                GameMode::Creative => ("selectWorld.gameMode.creative", "Creative"),
                            }
                        };
                        let (difficulty_key, difficulty) = match settings.effective_difficulty() {
                            Difficulty::Peaceful => ("options.difficulty.peaceful", "Peaceful"),
                            Difficulty::Easy => ("options.difficulty.easy", "Easy"),
                            Difficulty::Normal => ("options.difficulty.normal", "Normal"),
                            Difficulty::Hard => ("options.difficulty.hard", "Hard"),
                        };
                        add(
                            ButtonId::CreationName,
                            w / 2 - 104,
                            top + 12,
                            208,
                            settings.name.value().to_owned(),
                            true,
                        );
                        add(
                            ButtonId::CreationMode,
                            w / 2 - 105,
                            top + 40,
                            210,
                            format!(
                                "{}: {}",
                                tr("selectWorld.gameMode", "Game Mode"),
                                tr(mode_key, mode)
                            ),
                            !settings.is_debug(),
                        );
                        add(
                            ButtonId::CreationDifficulty,
                            w / 2 - 105,
                            top + 68,
                            210,
                            format!(
                                "{}: {}",
                                tr("options.difficulty", "Difficulty"),
                                tr(difficulty_key, difficulty)
                            ),
                            !settings.is_hardcore(),
                        );
                        add(
                            ButtonId::CreationCommands,
                            w / 2 - 105,
                            top + 96,
                            210,
                            format!(
                                "{}: {}",
                                tr("selectWorld.allowCommands", "Allow Cheats"),
                                yes_no(settings.effective_allow_commands())
                            ),
                            !settings.is_hardcore() && !settings.is_debug(),
                        );
                    }
                    CreationTab::World => {
                        let preset_key = format!(
                            "generator.{}.{}",
                            settings.preset.namespace, settings.preset.path
                        );
                        add(
                            ButtonId::CreationPreset,
                            w / 2 - 155,
                            top,
                            210,
                            format!(
                                "{}: {}",
                                tr("selectWorld.mapType", "World Type"),
                                tr(&preset_key, &preset_key)
                            ),
                            self.state.creation_presets().is_some(),
                        );
                        add(
                            ButtonId::Unavailable,
                            w / 2 + 59,
                            top,
                            96,
                            tr("selectWorld.customizeType", "Customize"),
                            false,
                        );
                        add(
                            ButtonId::CreationSeed,
                            w / 2 - 154,
                            top + 42,
                            308,
                            settings.seed.value().to_owned(),
                            true,
                        );
                        add(
                            ButtonId::CreationStructures,
                            w / 2 - 155,
                            top + 72,
                            310,
                            format!(
                                "{}: {}",
                                tr("selectWorld.mapFeatures", "Generate Structures"),
                                yes_no(settings.effective_generate_structures())
                            ),
                            !settings.is_debug(),
                        );
                        add(
                            ButtonId::CreationBonusChest,
                            w / 2 - 155,
                            top + 100,
                            310,
                            format!(
                                "{}: {}",
                                tr("selectWorld.bonusItems", "Bonus Chest"),
                                yes_no(settings.effective_bonus_chest())
                            ),
                            !settings.is_hardcore() && !settings.is_debug(),
                        );
                    }
                    CreationTab::More => {
                        add(
                            ButtonId::CreationGameRules,
                            w / 2 - 105,
                            top + 20,
                            210,
                            tr("selectWorld.gameRules", "Game Rules"),
                            true,
                        );
                        add(
                            ButtonId::CreationDataPacks,
                            w / 2 - 105,
                            top + 48,
                            210,
                            tr("selectWorld.dataPacks", "Data Packs"),
                            true,
                        );
                    }
                }
                add(
                    ButtonId::CreationConfirm,
                    w / 2 - 154,
                    h - 28,
                    150,
                    tr("selectWorld.create", "Create New World"),
                    false,
                );
                add(
                    ButtonId::Done,
                    w / 2 + 4,
                    h - 28,
                    150,
                    tr("gui.cancel", "Cancel"),
                    true,
                );
            }
            Screen::GameRules => {
                if let Some(ui) = &self.game_rules_ui {
                    let search = crate::game_rules_ui::GameRulesUi::search_rect(w);
                    add(
                        ButtonId::GameRuleSearch,
                        search.x,
                        search.y,
                        search.w,
                        String::new(),
                        true,
                    );
                    for (index, rect, label) in ui.controls(w, h, self.state.assets.as_deref()) {
                        add(
                            ButtonId::GameRule(index),
                            rect.x,
                            rect.y,
                            rect.w,
                            label,
                            true,
                        );
                    }
                    add(
                        ButtonId::GameRuleDone,
                        w / 2 - 154,
                        h - 27,
                        150,
                        tr("gui.done", "Done"),
                        ui.result().is_some(),
                    );
                    add(
                        ButtonId::GameRuleCancel,
                        w / 2 + 4,
                        h - 27,
                        150,
                        tr("gui.cancel", "Cancel"),
                        true,
                    );
                }
            }
            Screen::Options => {
                for (row, (left, right)) in [
                    (
                        ("options.fov", "FOV: Normal"),
                        ("options.difficulty", "Difficulty"),
                    ),
                    (
                        ("options.skinCustomisation", "Skin Customization..."),
                        ("options.sounds", "Music & Sounds..."),
                    ),
                    (
                        ("options.video", "Video Settings..."),
                        ("options.controls", "Controls..."),
                    ),
                    (
                        ("options.language", "Language..."),
                        ("options.chat.title", "Chat Settings..."),
                    ),
                    (
                        ("options.resourcepack", "Resource Packs..."),
                        ("options.accessibility.title", "Accessibility Settings..."),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    let y = 35 + row as i32 * 24;
                    let left_id = match left.0 {
                        "options.fov" => ButtonId::OptionsFov,
                        "options.resourcepack" => ButtonId::Packs,
                        "options.video" => ButtonId::VideoSettings,
                        "options.language" => ButtonId::Language,
                        _ => ButtonId::Unavailable,
                    };
                    add(
                        left_id,
                        w / 2 - 155,
                        y,
                        150,
                        tr(left.0, left.1),
                        left_id != ButtonId::Unavailable,
                    );
                    let right_id = match right.0 {
                        "options.accessibility.title" => ButtonId::Accessibility,
                        "options.sounds" => ButtonId::SoundSettings,
                        "options.controls" => ButtonId::Controls,
                        _ => ButtonId::Unavailable,
                    };
                    add(
                        right_id,
                        w / 2 + 5,
                        y,
                        150,
                        tr(right.0, right.1),
                        right_id != ButtonId::Unavailable,
                    );
                }
                add(
                    ButtonId::ChooseMinecraft,
                    x,
                    h - 52,
                    200,
                    "Minecraft Folder...".into(),
                    true,
                );
                add(ButtonId::Done, x, h - 28, 200, tr("gui.done", "Done"), true);
            }
            Screen::Language => {
                let search = crate::language_ui::LanguageUi::search_rect(w);
                add(
                    ButtonId::LanguageSearch,
                    search.x,
                    search.y,
                    search.w,
                    String::new(),
                    true,
                );
                let font = crate::language_ui::LanguageUi::font_rect(w, h);
                add(
                    ButtonId::FontSettings,
                    font.x,
                    font.y,
                    font.w,
                    tr("options.font", "Font Settings..."),
                    true,
                );
                let done = crate::language_ui::LanguageUi::done_rect(w, h);
                add(
                    ButtonId::Done,
                    done.x,
                    done.y,
                    done.w,
                    tr("gui.done", "Done"),
                    true,
                );
            }
            Screen::Font => {
                for (id, control, enabled) in [
                    (
                        ButtonId::ForceUnicodeFont,
                        crate::font_ui::FontControl::Unicode,
                        self.state.video.force_unicode_font,
                    ),
                    (
                        ButtonId::JapaneseGlyphVariants,
                        crate::font_ui::FontControl::Japanese,
                        self.state.video.japanese_glyph_variants,
                    ),
                ] {
                    let rect = crate::font_ui::rect(w, control);
                    add(
                        id,
                        rect.x,
                        rect.y,
                        rect.w,
                        crate::font_ui::label(self.state.assets.as_deref(), control, enabled),
                        true,
                    );
                }
                add(ButtonId::Done, x, h - 27, 200, tr("gui.done", "Done"), true);
            }
            Screen::Controls => {
                let rect = mouse_ui::controls_mouse_button(w);
                add(
                    ButtonId::MouseSettings,
                    rect.x,
                    rect.y,
                    rect.w,
                    tr("options.mouse_settings", "Mouse Settings..."),
                    true,
                );
                let rect = SprintWindowUi::rect(w);
                add(
                    ButtonId::SprintWindow,
                    rect.x,
                    rect.y,
                    rect.w,
                    String::new(),
                    true,
                );
                for (id, toggle, fallback, enabled) in [
                    (
                        ButtonId::ToggleSneak,
                        ControlToggle::Sneak,
                        "Sneak",
                        self.state.video.toggle_sneak,
                    ),
                    (
                        ButtonId::ToggleSprint,
                        ControlToggle::Sprint,
                        "Sprint",
                        self.state.video.toggle_sprint,
                    ),
                    (
                        ButtonId::ToggleAttack,
                        ControlToggle::Attack,
                        "Attack/Destroy",
                        self.state.video.toggle_attack,
                    ),
                    (
                        ButtonId::ToggleUse,
                        ControlToggle::Use,
                        "Use Item/Place Block",
                        self.state.video.toggle_use,
                    ),
                ] {
                    let rect = mouse_ui::control_toggle_rect(w, toggle);
                    let label = self.state.assets.as_deref().map_or_else(
                        || format!("{fallback}: {}", if enabled { "Toggle" } else { "Hold" }),
                        |assets| mouse_ui::control_toggle_label(assets, toggle, self.state.video),
                    );
                    add(id, rect.x, rect.y, rect.w, label, true);
                }
                add(ButtonId::Done, x, h - 27, 200, tr("gui.done", "Done"), true);
            }
            Screen::Mouse => {
                for (id, control) in [
                    (ButtonId::MouseSensitivity, MouseControl::Sensitivity),
                    (
                        ButtonId::MouseWheelSensitivity,
                        MouseControl::WheelSensitivity,
                    ),
                    (
                        ButtonId::MouseDiscreteScroll,
                        MouseControl::DiscreteScrolling,
                    ),
                    (ButtonId::MouseInvertX, MouseControl::InvertX),
                    (ButtonId::MouseInvertY, MouseControl::InvertY),
                ] {
                    let rect = mouse_ui::mouse_control_rect(w, control);
                    add(id, rect.x, rect.y, rect.w, String::new(), true);
                }
                add(ButtonId::Done, x, h - 27, 200, tr("gui.done", "Done"), true);
            }
            Screen::Sound => {
                for category in SoundCategory::ALL {
                    let rect = self.sound_ui.rect(w, category);
                    add(
                        ButtonId::SoundSlider(category),
                        rect.x,
                        rect.y,
                        rect.w,
                        String::new(),
                        true,
                    );
                }
                add(ButtonId::Done, x, h - 27, 200, tr("gui.done", "Done"), true);
            }
            Screen::Video => {
                for (id, control) in [
                    (ButtonId::VideoFps, VideoControl::Framerate),
                    (ButtonId::VideoVsync, VideoControl::Vsync),
                    (ButtonId::VideoInactivity, VideoControl::Inactivity),
                    (ButtonId::VideoGuiScale, VideoControl::GuiScale),
                    (ButtonId::VideoFullscreen, VideoControl::Fullscreen),
                    (ButtonId::VideoBrightness, VideoControl::Brightness),
                    (ButtonId::VideoBlend, VideoControl::BiomeBlend),
                    (ButtonId::VideoDistance, VideoControl::RenderDistance),
                    (
                        ButtonId::VideoSimulationDistance,
                        VideoControl::SimulationDistance,
                    ),
                    (ButtonId::VideoBlur, VideoControl::MenuBlur),
                    (ButtonId::VideoWeather, VideoControl::WeatherRadius),
                    (
                        ButtonId::VideoAttackIndicator,
                        VideoControl::AttackIndicator,
                    ),
                ] {
                    let rect = self.video_ui.control_rect(w, control);
                    add(
                        id,
                        rect.x,
                        rect.y,
                        rect.w,
                        String::new(),
                        matches!(
                            id,
                            ButtonId::VideoBlur
                                | ButtonId::VideoBrightness
                                | ButtonId::VideoDistance
                                | ButtonId::VideoSimulationDistance
                                | ButtonId::VideoBlend
                                | ButtonId::VideoWeather
                                | ButtonId::VideoAttackIndicator
                        ) || self.video_ui.visible(h, rect),
                    );
                }
                add(ButtonId::Done, x, h - 27, 200, tr("gui.done", "Done"), true);
            }
            Screen::Accessibility => {
                for id in [
                    ButtonId::MenuBlur,
                    ButtonId::ViewBobbing,
                    ButtonId::FovEffectScale,
                    ButtonId::DamageTilt,
                    ButtonId::GlintSpeed,
                    ButtonId::GlintStrength,
                    ButtonId::PanoramaSpeed,
                ] {
                    let rect = self
                        .accessibility_ui
                        .control_rect(w, id.accessibility_control().unwrap());
                    add(id, rect.x, rect.y, rect.w, String::new(), true);
                }
                add(
                    ButtonId::Unavailable,
                    w / 2 - 155,
                    h - 27,
                    150,
                    tr("options.accessibility.link", "Accessibility Guide..."),
                    false,
                );
                add(
                    ButtonId::Done,
                    w / 2 + 5,
                    h - 27,
                    150,
                    tr("gui.done", "Done"),
                    true,
                );
            }
            Screen::Packs => {
                let packs = self.state.selected_packs();
                let selected = self.state.selected_pack.is_some_and(|i| i < packs.len());
                add(
                    ButtonId::PackSearch,
                    w / 2 - 100,
                    30,
                    200,
                    String::new(),
                    true,
                );
                add(
                    ButtonId::AddPackFile,
                    w / 2 - 154,
                    h - 76,
                    150,
                    "Add ZIP...".into(),
                    true,
                );
                add(
                    ButtonId::AddPackFolder,
                    w / 2 + 4,
                    h - 76,
                    150,
                    "Add Folder...".into(),
                    true,
                );
                add(
                    ButtonId::RemovePack,
                    w / 2 - 154,
                    h - 52,
                    98,
                    "Remove".into(),
                    selected,
                );
                add(
                    ButtonId::PackUp,
                    w / 2 - 52,
                    h - 52,
                    98,
                    "Move Up".into(),
                    self.state
                        .selected_pack
                        .is_some_and(|i| i + 1 < packs.len()),
                );
                add(
                    ButtonId::PackDown,
                    w / 2 + 50,
                    h - 52,
                    104,
                    "Move Down".into(),
                    self.state
                        .selected_pack
                        .is_some_and(|i| i > 0 && i < packs.len()),
                );
                add(ButtonId::Done, x, h - 28, 200, tr("gui.done", "Done"), true);
            }
            #[cfg(debug_assertions)]
            Screen::WorldSettings => {
                for (i, (id, name, value)) in [
                    (ButtonId::Dimension, "Dimension", &self.state.dimension),
                    (ButtonId::ChunkX, "Chunk X", &self.state.chunk_x),
                    (ButtonId::ChunkZ, "Chunk Z", &self.state.chunk_z),
                    (ButtonId::Radius, "Chunk radius", &self.state.radius),
                ]
                .into_iter()
                .enumerate()
                {
                    let value = if value.is_empty() { "(player)" } else { value };
                    add(
                        id,
                        x,
                        36 + i as i32 * 24,
                        200,
                        format!("{name}: {value}"),
                        true,
                    );
                }
                add(ButtonId::Done, x, h - 28, 200, tr("gui.done", "Done"), true);
            }
        }
        if let Some(search) = result.iter_mut().find(|button| {
            matches!(
                button.id,
                ButtonId::LanguageSearch | ButtonId::GameRuleSearch | ButtonId::PackSearch
            )
        }) {
            search.rect.h = 15;
        }
        if self.state.asset_load.is_some() {
            for button in &mut result {
                if button.id != ButtonId::Quit {
                    button.active = false;
                }
            }
        }
        if self.state.creation_pack_load.is_some() {
            for button in &mut result {
                button.active = button.id == ButtonId::Done;
                if button.id == ButtonId::Done {
                    button.label = tr("gui.cancel", "Cancel");
                }
            }
        }
        result
    }

    fn do_button(&mut self, id: ButtonId, event_loop: &ActiveEventLoop) {
        let returning_to_language = id == ButtonId::Done && self.state.screen == Screen::Font;
        self.state.error = None;
        if self.focused != Some(id)
            && let Some(field) = self.creation_field()
        {
            field.set_preedit(String::new());
            field.end_drag();
        }
        match id {
            ButtonId::Quit => {
                self.action = Some(Action::Quit);
                event_loop.exit();
            }
            ButtonId::Singleplayer => {
                self.state.refresh_worlds();
                self.state.screen = Screen::Worlds;
            }
            ButtonId::Language => {
                if let Some(assets) = &self.state.assets {
                    self.language_ui = Some(crate::language_ui::LanguageUi::new(
                        assets,
                        self.logical_size().1,
                    ));
                    self.state.screen = Screen::Language;
                    self.focused = Some(ButtonId::LanguageSearch);
                    self.last_language_click = None;
                }
            }
            ButtonId::LanguageSearch => self.focused = Some(ButtonId::LanguageSearch),
            ButtonId::PackSearch => self.focused = Some(ButtonId::PackSearch),
            ButtonId::FontSettings => self.state.screen = Screen::Font,
            ButtonId::ForceUnicodeFont | ButtonId::JapaneseGlyphVariants => {
                let mut font: crate::menu_assets::FontOptions = self.state.video.into();
                if id == ButtonId::ForceUnicodeFont {
                    font.uniform = !font.uniform;
                } else {
                    font.japanese = !font.japanese;
                }
                self.state.begin_asset_load(
                    self.state.minecraft_dir.clone(),
                    self.state.packs.clone(),
                    AssetLoadKind::ChangeFont(font),
                );
            }
            ButtonId::CreateWorld => {
                self.state.clear_creation_packs();
                let name = self.state.assets.as_ref().map_or_else(
                    || "New World".to_owned(),
                    |assets| {
                        assets
                            .translate("selectWorld.newWorld", "New World")
                            .to_owned()
                    },
                );
                self.state.creation =
                    crate::world_creation::WorldCreationSettings::new(name.clone());
                if let Some(presets) = self
                    .state
                    .assets
                    .as_ref()
                    .and_then(|assets| assets.world_presets.as_ref())
                {
                    self.state
                        .creation
                        .align_preset_index(presets, self.modifiers.alt_key());
                }
                match crate::world_creation::FolderProposalWorker::new(
                    self.state.minecraft_dir.join("saves"),
                    name,
                ) {
                    Ok(mut worker) => {
                        worker.request(self.state.creation.name.value());
                        self.state.creation_folder = Some(worker);
                    }
                    Err(error) => {
                        self.state.creation_folder = None;
                        self.state.error = Some(format!("Cannot check the world folder: {error}"));
                    }
                }
                self.state.creation_tab = CreationTab::Game;
                self.state.screen = Screen::CreateWorld;
            }
            ButtonId::CreationGameTab => self.state.creation_tab = CreationTab::Game,
            ButtonId::CreationWorldTab => self.state.creation_tab = CreationTab::World,
            ButtonId::CreationMoreTab => self.state.creation_tab = CreationTab::More,
            ButtonId::CreationName | ButtonId::CreationSeed => self.focused = Some(id),
            ButtonId::CreationPreset => {
                if let Some(presets) = self.state.creation_presets().cloned() {
                    self.state.creation.cycle_preset(
                        &presets,
                        self.modifiers.alt_key(),
                        self.modifiers.shift_key(),
                    );
                }
            }
            ButtonId::CreationMode => {
                use crate::world_creation::GameMode;
                if self.state.creation.is_debug() {
                    return;
                }
                self.state.creation.mode =
                    match (self.state.creation.mode, self.modifiers.shift_key()) {
                        (GameMode::Survival, false) | (GameMode::Creative, true) => {
                            GameMode::Hardcore
                        }
                        (GameMode::Hardcore, false) | (GameMode::Survival, true) => {
                            GameMode::Creative
                        }
                        (GameMode::Creative, false) | (GameMode::Hardcore, true) => {
                            GameMode::Survival
                        }
                    };
            }
            ButtonId::CreationDifficulty => {
                use crate::world_creation::Difficulty;
                let state = &mut self.state.creation;
                if !state.is_hardcore() {
                    state.difficulty = match (state.difficulty, self.modifiers.shift_key()) {
                        (Difficulty::Peaceful, false) | (Difficulty::Normal, true) => {
                            Difficulty::Easy
                        }
                        (Difficulty::Easy, false) | (Difficulty::Hard, true) => Difficulty::Normal,
                        (Difficulty::Normal, false) | (Difficulty::Peaceful, true) => {
                            Difficulty::Hard
                        }
                        (Difficulty::Hard, false) | (Difficulty::Easy, true) => {
                            Difficulty::Peaceful
                        }
                    };
                }
            }
            ButtonId::CreationCommands => {
                let state = &mut self.state.creation;
                if !state.is_hardcore() && !state.is_debug() {
                    state.allow_commands = Some(!state.effective_allow_commands());
                }
            }
            ButtonId::CreationStructures => {
                if !self.state.creation.is_debug() {
                    self.state.creation.generate_structures ^= true;
                }
            }
            ButtonId::CreationBonusChest => {
                if !self.state.creation.is_hardcore() && !self.state.creation.is_debug() {
                    self.state.creation.bonus_chest ^= true;
                }
            }
            ButtonId::CreationConfirm => {}
            ButtonId::CreationGameRules => self.open_game_rules(),
            ButtonId::CreationDataPacks => {
                self.state.begin_creation_pack_selection();
                self.pack_focus = None;
                self.state.screen = Screen::Packs;
                self.focused = Some(ButtonId::PackSearch);
            }
            ButtonId::GameRuleSearch => self.focused = Some(id),
            ButtonId::GameRule(index) => {
                if let Some(ui) = &mut self.game_rules_ui {
                    ui.toggle(index);
                    self.focused = Some(id);
                }
            }
            ButtonId::GameRuleDone => {
                self.accept_game_rules();
            }
            ButtonId::GameRuleCancel => self.cancel_game_rules(),
            ButtonId::Options => self.state.screen = Screen::Options,
            ButtonId::SoundSettings => {
                self.sound_ui = SoundUi::default();
                self.state.screen = Screen::Sound;
                self.focused = None;
            }
            ButtonId::SoundSlider(category) => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |=
                    self.sound_ui
                        .start(width, self.cursor.0, category, &mut self.state.sound);
                if let Some(audio) = &self.state.audio {
                    audio.set_gain(self.state.sound.ui_gain());
                }
            }
            ButtonId::OptionsFov => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |=
                    self.fov_ui
                        .start(width, self.cursor.0, &mut self.state.video);
            }
            ButtonId::Controls => self.state.screen = Screen::Controls,
            ButtonId::SprintWindow => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |=
                    self.sprint_window_ui
                        .start(width, self.cursor.0, &mut self.state.video);
            }
            ButtonId::ToggleSneak => {
                self.state.video.toggle_sneak = !self.state.video.toggle_sneak;
                self.state.video_dirty = true;
            }
            ButtonId::ToggleSprint => {
                self.state.video.toggle_sprint = !self.state.video.toggle_sprint;
                self.state.video_dirty = true;
            }
            ButtonId::ToggleAttack => {
                self.state.video.toggle_attack = !self.state.video.toggle_attack;
                self.state.video_dirty = true;
            }
            ButtonId::ToggleUse => {
                self.state.video.toggle_use = !self.state.video.toggle_use;
                self.state.video_dirty = true;
            }
            ButtonId::MouseSettings => {
                self.mouse_ui = MouseUi::default();
                self.state.screen = Screen::Mouse;
            }
            ButtonId::MouseSensitivity => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |=
                    self.mouse_ui
                        .start(width, self.cursor.0, &mut self.state.video);
            }
            ButtonId::MouseWheelSensitivity => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |= self.mouse_ui.start_control(
                    width,
                    self.cursor.0,
                    MouseControl::WheelSensitivity,
                    &mut self.state.video,
                );
            }
            ButtonId::MouseDiscreteScroll => {
                self.state.video.discrete_mouse_scroll = !self.state.video.discrete_mouse_scroll;
                self.state.video_dirty = true;
            }
            ButtonId::MouseInvertX => {
                self.state.video.invert_mouse_x = !self.state.video.invert_mouse_x;
                self.state.video_dirty = true;
            }
            ButtonId::MouseInvertY => {
                self.state.video.invert_mouse_y = !self.state.video.invert_mouse_y;
                self.state.video_dirty = true;
            }
            ButtonId::VideoSettings => {
                self.video_ui = VideoUi::new(self.state.video);
                self.state.screen = Screen::Video;
            }
            ButtonId::Accessibility => {
                self.accessibility_ui = crate::accessibility_ui::AccessibilityUi::default();
                self.state.screen = Screen::Accessibility;
            }
            ButtonId::ViewBobbing => {
                self.state.video.view_bobbing = !self.state.video.view_bobbing;
                self.state.video_dirty = true;
            }
            ButtonId::FovEffectScale
            | ButtonId::DamageTilt
            | ButtonId::GlintSpeed
            | ButtonId::GlintStrength
            | ButtonId::PanoramaSpeed
            | ButtonId::MenuBlur => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |= self.accessibility_ui.start_slider(
                    width,
                    self.cursor.0,
                    id.accessibility_control().unwrap(),
                    &mut self.state.video,
                );
            }
            ButtonId::VideoVsync => {
                self.state.video.vsync = !self.state.video.vsync;
                self.state.video_dirty = true;
            }
            ButtonId::VideoFullscreen => self.toggle_fullscreen(),
            ButtonId::VideoGuiScale => {
                self.state.video.gui_scale =
                    next_gui_scale(self.size.0, self.size.1, self.state.video.gui_scale);
                self.state.video_dirty = true;
                self.update_gui_scale();
            }
            ButtonId::VideoInactivity => {
                self.state.video.inactivity_fps_limit =
                    self.state.video.inactivity_fps_limit.next();
                self.state.video_dirty = true;
            }
            ButtonId::VideoAttackIndicator => {
                self.state.video.attack_indicator = self.state.video.attack_indicator.next();
                self.state.video_dirty = true;
            }
            ButtonId::VideoFps => {
                let (width, _) = self.logical_size();
                if self
                    .video_ui
                    .start_slider(width, self.cursor.0, &mut self.state.video)
                {
                    self.state.video_dirty = true;
                }
            }
            ButtonId::VideoBlur => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |= self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::MenuBlur,
                    &mut self.state.video,
                );
            }
            ButtonId::VideoBlend => {
                let (width, _) = self.logical_size();
                self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::BiomeBlend,
                    &mut self.state.video,
                );
            }
            ButtonId::VideoWeather => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |= self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::WeatherRadius,
                    &mut self.state.video,
                );
            }
            ButtonId::VideoBrightness => {
                let (width, _) = self.logical_size();
                self.state.video_dirty |= self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::Brightness,
                    &mut self.state.video,
                );
            }
            ButtonId::VideoDistance => {
                let (width, _) = self.logical_size();
                self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::RenderDistance,
                    &mut self.state.video,
                );
            }
            ButtonId::VideoSimulationDistance => {
                let (width, _) = self.logical_size();
                self.video_ui.start_control_slider(
                    width,
                    self.cursor.0,
                    VideoControl::SimulationDistance,
                    &mut self.state.video,
                );
            }
            ButtonId::Packs => {
                self.state.begin_pack_selection();
                self.pack_focus = None;
                self.state.screen = Screen::Packs;
                self.focused = Some(ButtonId::PackSearch);
            }
            #[cfg(debug_assertions)]
            ButtonId::WorldSettings => self.state.screen = Screen::WorldSettings,
            ButtonId::Done => {
                if self.state.screen == Screen::Packs
                    && self.state.pack_kind == PackKind::CreationData
                {
                    if self.state.creation_pack_load.is_some() {
                        self.state.creation_pack_load = None;
                    } else if let Err(error) = self.state.begin_creation_pack_load() {
                        self.state.error = Some(format!("Cannot prepare data packs: {error:#}"));
                    }
                    self.pack_focus = None;
                    self.focused = Some(ButtonId::Done);
                    if let Some(window) = &self.window {
                        window.set_ime_allowed(false);
                    }
                    self.invalidate();
                    return;
                }
                if self.state.screen == Screen::Packs {
                    self.state.finish_pack_selection();
                    self.pack_focus = None;
                }
                if self.state.screen == Screen::Language {
                    let selected = self
                        .language_ui
                        .as_ref()
                        .and_then(|ui| ui.selected())
                        .map(str::to_owned);
                    if let Some(language) = selected
                        && self
                            .state
                            .assets
                            .as_ref()
                            .is_some_and(|assets| assets.locale != language)
                    {
                        self.state.begin_asset_load(
                            self.state.minecraft_dir.clone(),
                            self.state.packs.clone(),
                            AssetLoadKind::ChangeLanguage(language),
                        );
                    }
                    self.language_ui = None;
                }
                if self.state.screen == Screen::Video {
                    self.state.video_dirty |= self.video_ui.apply_pending_distance(
                        &mut self.state.video,
                        Instant::now(),
                        true,
                    );
                }
                if matches!(
                    self.state.screen,
                    Screen::Video
                        | Screen::Options
                        | Screen::Accessibility
                        | Screen::Sound
                        | Screen::Mouse
                        | Screen::Controls
                ) && self.state.video_dirty
                {
                    self.state.save_settings();
                }
                self.video_ui.release(self.state.video);
                self.accessibility_ui.release();
                self.fov_ui.release(self.state.video);
                self.sound_ui.release();
                self.mouse_ui.release();
                self.fov_ui.keyboard_adjust = false;
                self.state.screen = match self.state.screen {
                    Screen::Worlds => {
                        self.state.world_load = None;
                        Screen::Title
                    }
                    Screen::Options => Screen::Title,
                    Screen::CreateWorld => {
                        self.state.creation_folder = None;
                        self.state.clear_creation_packs();
                        Screen::Worlds
                    }
                    Screen::RecoverWorld => {
                        self.recovery_world = None;
                        self.recovery_return_screen
                    }
                    Screen::Mouse => Screen::Controls,
                    Screen::Font => Screen::Language,
                    Screen::Packs
                    | Screen::Language
                    | Screen::Video
                    | Screen::Accessibility
                    | Screen::Sound
                    | Screen::Controls => Screen::Options,
                    #[cfg(debug_assertions)]
                    Screen::WorldSettings => Screen::Worlds,
                    screen => screen,
                }
            }
            ButtonId::Demo => {
                if let Err(error) = self.begin_launch(LaunchRequest::Demo) {
                    self.state.error = Some(format!("{error:#}"));
                }
            }
            ButtonId::PlayWorld => {
                if let Err(error) = self.begin_launch(LaunchRequest::World { play: true }) {
                    self.state.error = Some(format!("{error:#}"));
                }
            }
            ButtonId::RecoverWorld => {
                if let Err(error) = self.begin_recovery() {
                    self.state.error = Some(format!("{error:#}"));
                }
            }
            #[cfg(debug_assertions)]
            ButtonId::PreviewWorld => {
                if let Err(error) = self.begin_launch(LaunchRequest::World { play: false }) {
                    self.state.error = Some(format!("{error:#}"));
                }
            }
            ButtonId::ChooseMinecraft
            | ButtonId::BrowseWorld
            | ButtonId::AddPackFile
            | ButtonId::AddPackFolder => self.open_dialog(id),
            ButtonId::RemovePack => {
                self.state.remove_selected_pack();
            }
            ButtonId::PackUp | ButtonId::PackDown => {
                self.state.move_selected_pack(id == ButtonId::PackUp);
            }
            #[cfg(debug_assertions)]
            ButtonId::Dimension | ButtonId::ChunkX | ButtonId::ChunkZ | ButtonId::Radius => {
                self.focused = Some(id)
            }
            ButtonId::Multiplayer | ButtonId::Realms | ButtonId::Unavailable => {}
        }
        #[cfg(debug_assertions)]
        let keep_focus = matches!(
            id,
            ButtonId::Dimension
                | ButtonId::ChunkX
                | ButtonId::ChunkZ
                | ButtonId::Radius
                | ButtonId::CreationName
                | ButtonId::CreationSeed
                | ButtonId::Language
                | ButtonId::LanguageSearch
                | ButtonId::Packs
                | ButtonId::PackSearch
                | ButtonId::CreationGameRules
                | ButtonId::CreationDataPacks
                | ButtonId::GameRuleSearch
                | ButtonId::GameRule(_)
        );
        #[cfg(not(debug_assertions))]
        let keep_focus = matches!(
            id,
            ButtonId::CreationName
                | ButtonId::CreationSeed
                | ButtonId::Language
                | ButtonId::LanguageSearch
                | ButtonId::Packs
                | ButtonId::PackSearch
                | ButtonId::CreationGameRules
                | ButtonId::CreationDataPacks
                | ButtonId::GameRuleSearch
                | ButtonId::GameRule(_)
        );
        if !keep_focus
            && id.accessibility_control().is_none()
            && !matches!(
                id,
                ButtonId::ToggleSneak
                    | ButtonId::ToggleSprint
                    | ButtonId::ToggleAttack
                    | ButtonId::ToggleUse
                    | ButtonId::SprintWindow
                    | ButtonId::VideoFps
                    | ButtonId::VideoBlur
                    | ButtonId::VideoDistance
                    | ButtonId::VideoSimulationDistance
                    | ButtonId::VideoBlend
                    | ButtonId::VideoWeather
                    | ButtonId::VideoBrightness
                    | ButtonId::VideoVsync
                    | ButtonId::VideoFullscreen
                    | ButtonId::VideoGuiScale
                    | ButtonId::VideoInactivity
                    | ButtonId::VideoAttackIndicator
                    | ButtonId::OptionsFov
                    | ButtonId::ViewBobbing
            )
        {
            self.focused = None;
        }
        if returning_to_language {
            self.focused = Some(ButtonId::LanguageSearch);
        }
        if let Some(window) = &self.window {
            window.set_ime_allowed(
                (self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch))
                    || (self.state.screen == Screen::Packs
                        && self.focused == Some(ButtonId::PackSearch))
                    || self.state.screen == Screen::CreateWorld
                        && matches!(
                            self.focused,
                            Some(ButtonId::CreationName | ButtonId::CreationSeed)
                        )
                    || self.state.screen == Screen::GameRules
                        && (self.focused == Some(ButtonId::GameRuleSearch)
                            || matches!(self.focused, Some(ButtonId::GameRule(index)) if self.game_rules_ui.as_ref().is_some_and(|ui| ui.is_integer(index)))),
            );
        }
        self.invalidate();
    }

    // Windows file dialogs have their own modal message loop. Running one inside a
    // winit callback can leave its event loop stuck when the dialog closes.
    fn open_dialog(&mut self, id: ButtonId) {
        if self.dialog.is_some() {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.dialog = Some(receiver);
        let pack_kind = self.state.pack_kind;
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_parent(window.as_ref());
            let path = match id {
                ButtonId::ChooseMinecraft => dialog
                    .set_title("Select the Minecraft game folder")
                    .pick_folder(),
                ButtonId::BrowseWorld => dialog
                    .set_title("Select a copied Minecraft world folder")
                    .pick_folder(),
                ButtonId::AddPackFile => dialog
                    .set_title(if pack_kind == PackKind::CreationData {
                        "Select a data pack"
                    } else {
                        "Select a resource pack"
                    })
                    .add_filter("Pack", &["zip"])
                    .pick_file(),
                ButtonId::AddPackFolder => dialog
                    .set_title(if pack_kind == PackKind::CreationData {
                        "Select a data pack folder"
                    } else {
                        "Select a resource pack folder"
                    })
                    .pick_folder(),
                _ => None,
            };
            let _ = sender.send((id, path));
        });
    }

    fn receive_dialog(&mut self) {
        let result = match self.dialog.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(result)) => Some(result),
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.state.error = Some("Could not open the file chooser.".into());
                self.dialog = None;
                self.invalidate();
                None
            }
            _ => None,
        };
        let Some((id, path)) = result else { return };
        self.dialog = None;
        self.invalidate();
        if let Some(path) = path {
            match id {
                ButtonId::ChooseMinecraft => {
                    self.state
                        .begin_asset_load(path, Vec::new(), AssetLoadKind::ChooseDirectory);
                }
                ButtonId::BrowseWorld => self.state.browse_world(path),
                ButtonId::AddPackFile | ButtonId::AddPackFolder => self.state.add_pack(path),
                _ => {}
            }
        }
    }

    #[cfg(debug_assertions)]
    fn field(&mut self) -> Option<&mut String> {
        match self.focused? {
            ButtonId::Dimension => Some(&mut self.state.dimension),
            ButtonId::ChunkX => Some(&mut self.state.chunk_x),
            ButtonId::ChunkZ => Some(&mut self.state.chunk_z),
            ButtonId::Radius => Some(&mut self.state.radius),
            _ => None,
        }
    }

    #[cfg(not(debug_assertions))]
    fn field(&mut self) -> Option<&mut String> {
        None
    }

    fn creation_field(&mut self) -> Option<&mut crate::chat_input::ChatInput> {
        match (self.state.screen, self.focused?) {
            (Screen::CreateWorld, ButtonId::CreationName) => Some(&mut self.state.creation.name),
            (Screen::CreateWorld, ButtonId::CreationSeed) => Some(&mut self.state.creation.seed),
            (Screen::Packs, ButtonId::PackSearch) => Some(&mut self.state.pack_search),
            (Screen::GameRules, ButtonId::GameRuleSearch) => {
                Some(&mut self.game_rules_ui.as_mut()?.search)
            }
            (Screen::GameRules, ButtonId::GameRule(index)) => {
                self.game_rules_ui.as_mut()?.input_mut(index)
            }
            _ => None,
        }
    }

    fn redraw(&mut self) -> Result<()> {
        let (width, height) = self.size;
        if width == 0 || height == 0 {
            return Ok(());
        }
        let caret = self.update_caret(Instant::now());
        if let Some(software) = &self.software {
            if self.software_scene.as_ref().is_none_or(|scene| {
                !scene.matches(
                    self.state.screen,
                    self.size,
                    self.scale,
                    self.state.video.menu_blur,
                    &self.state.assets,
                )
            }) {
                self.software_generation = self.software_generation.wrapping_add(1);
                self.software_scene = Some(SoftwareScene {
                    screen: self.state.screen,
                    size: self.size,
                    scale: self.scale,
                    blur: self.state.video.menu_blur,
                    assets: self.state.assets.as_ref().map(Arc::downgrade),
                });
            }
            if let Some(image) = software.take()?
                && image.size == self.size
                && image.generation == self.software_generation
            {
                let surface = self.surface.as_mut().context("Menu surface unavailable")?;
                surface
                    .resize(
                        NonZeroU32::new(width).unwrap(),
                        NonZeroU32::new(height).unwrap(),
                    )
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                let mut buffer = surface.buffer_mut().map_err(|e| anyhow::anyhow!("{e}"))?;
                for (dest, source) in buffer.iter_mut().zip(&image.pixels) {
                    *dest = source & 0x00ff_ffff;
                }
                buffer.present().map_err(|e| anyhow::anyhow!("{e}"))?;
                if let Some(directory) = self.screenshot_requests.pop_front()
                    && let Some(writer) = &self.screenshots
                {
                    let sender = writer.sender();
                    if let Err(error) = sender.submit_software(&directory, image.size, image.pixels)
                    {
                        sender.report_error(error);
                    }
                    if !self.screenshot_requests.is_empty() {
                        self.software_frame_due = true;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                }
                #[cfg(test)]
                {
                    let count = self.software_presented.map_or(0, |(_, _, count)| count) + 1;
                    self.software_presented = Some((image.size, image.generation, count));
                }
            }
            // Completion requests a redraw only to present its image. Do not
            // start another animation frame until the frame pacer requests one.
            if !self.overlay_dirty && !self.software_frame_due {
                return Ok(());
            }
        }
        let requested_at = Instant::now();
        let speed = self.state.video.panorama_speed.value();
        let seconds = self.panorama.sample(requested_at, speed);
        let blurred = self.state.screen != Screen::Title && self.state.assets.is_some();
        let screenshots = if self.gpu.is_some() {
            self.screenshot_requests
                .drain(..)
                .filter_map(|directory| {
                    self.screenshots
                        .as_ref()
                        .map(|writer| crate::screenshot::ScreenshotRequest {
                            directory,
                            sender: writer.sender(),
                        })
                })
                .collect()
        } else {
            Vec::new()
        };
        if !self.overlay_dirty
            && let Some(gpu) = &mut self.gpu
        {
            return gpu.submit(MenuFrame {
                seconds,
                speed: speed as f32,
                requested_at,
                blurred,
                blur_radius: self.state.video.menu_blur,
                vsync: self.state.video.vsync,
                size: winit::dpi::PhysicalSize::new(width, height),
                gui_scale: self.scale,
                overlay: None,
                screenshots,
            });
        }
        if !self.overlay_dirty && self.software.is_some() {
            self.submit_software(seconds, blurred)?;
            return Ok(());
        }
        let (lw, lh) = self.logical_size();
        let mut canvas = Canvas::new(lw as u32, lh as u32);
        let assets = self.state.assets.as_deref();
        if let Some(a) = assets {
            if self.state.screen != Screen::Title {
                canvas.tiled(&a.background);
            }
        } else {
            canvas.fill(
                Rect {
                    x: 0,
                    y: 0,
                    w: lw,
                    h: lh,
                },
                [32, 32, 32, 255],
            );
        }

        match self.state.screen {
            Screen::RecoverWorld => {
                let title = assets.map_or("Restore interrupted save?", |a| {
                    a.translate(
                        "minecraft_native.recovery.title",
                        "Restore interrupted save?",
                    )
                });
                let message = assets.map_or("An interrupted save needs to be restored.", |a| {
                    a.translate(
                        "minecraft_native.recovery.message",
                        "An interrupted save needs to be restored.",
                    )
                });
                let backup = assets.map_or("The original backup will be kept.", |a| {
                    a.translate(
                        "minecraft_native.recovery.backup",
                        "The original backup will be kept.",
                    )
                });
                canvas.text_centered(assets, lw / 2, lh / 2 - 36, title, [255, 255, 255]);
                canvas.text_centered(assets, lw / 2, lh / 2 - 18, message, [255, 255, 255]);
                canvas.text_centered(assets, lw / 2, lh / 2 - 6, backup, [255, 255, 255]);
            }
            Screen::RecoveringWorld => {
                let message = assets.map_or("Restoring world...", |a| {
                    a.translate("minecraft_native.recovery.working", "Restoring world...")
                });
                canvas.text_centered(assets, lw / 2, lh / 2 - 10, message, [255, 255, 255]);
            }
            Screen::Launching => {
                let message = assets.map_or("Joining world...", |a| {
                    a.translate("connect.joining", "Joining world...")
                });
                canvas.text_centered(assets, lw / 2, lh / 2 - 10, message, [255, 255, 255]);
            }
            Screen::Loading => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    lh / 2 - 20,
                    "Loading Minecraft resources...",
                    [255, 255, 255],
                );
            }
            Screen::Title => {
                if let Some(a) = assets {
                    canvas.image(
                        &a.logo,
                        Rect {
                            x: lw / 2 - 128,
                            y: 20,
                            w: 256,
                            h: 64,
                        },
                    );
                    canvas.image(
                        &a.edition,
                        Rect {
                            x: lw / 2 - 64,
                            y: 64,
                            w: 128,
                            h: 16,
                        },
                    );
                    canvas.text(
                        assets,
                        2,
                        lh - 10,
                        concat!("Minecraft 26.3 (Re-Craft ", env!("CARGO_PKG_VERSION"), ")"),
                        [255, 255, 255],
                    );
                }
            }
            Screen::Missing => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    lh / 2 - 50,
                    "Minecraft 26.3 was not found",
                    [255, 255, 255],
                );
                canvas.text_centered(
                    assets,
                    lw / 2,
                    lh / 2 - 36,
                    "Choose your Minecraft game folder",
                    [255, 255, 255],
                );
            }
            Screen::Language => {
                if let (Some(assets), Some(ui)) = (assets, &self.language_ui) {
                    ui.draw(
                        &mut canvas,
                        assets,
                        self.focused == Some(ButtonId::LanguageSearch),
                        caret
                            .is_some_and(|(id, visible)| id == ButtonId::LanguageSearch && visible),
                    );
                }
            }
            Screen::Font => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    15,
                    assets.map_or("Font Settings", |a| {
                        a.translate("options.font.title", "Font Settings")
                    }),
                    [255, 255, 255],
                );
            }
            Screen::Worlds => {
                let title = assets.map_or("Select World", |a| {
                    a.translate("selectWorld.title", "Select World")
                });
                canvas.text_centered(assets, lw / 2, 15, title, [255, 255, 255]);
                let list = Rect {
                    x: lw / 2 - 154,
                    y: 32,
                    w: 308,
                    h: (lh - 112).max(0),
                };
                canvas.fill(list, [0, 0, 0, 160]);
                if self.state.world_load.is_some() {
                    canvas.text_centered(
                        assets,
                        lw / 2,
                        list.y + 12,
                        "Loading worlds...",
                        [255, 255, 255],
                    );
                }
                let visible = (list.h / 36).max(0) as usize;
                for (row, (i, world)) in self
                    .state
                    .worlds
                    .iter()
                    .enumerate()
                    .skip(self.state.world_scroll)
                    .take(visible)
                    .enumerate()
                {
                    let rect = Rect {
                        x: list.x + 2,
                        y: list.y + row as i32 * 36,
                        w: list.w - 4,
                        h: 34,
                    };
                    if self.state.selected_world == Some(i) {
                        canvas.fill(rect, [120, 120, 120, 255]);
                        canvas.fill(
                            Rect {
                                x: rect.x + 1,
                                y: rect.y + 1,
                                w: rect.w - 2,
                                h: rect.h - 2,
                            },
                            [0, 0, 0, 255],
                        );
                    }
                    if let Some(icon) = &world.icon {
                        canvas.image(
                            icon,
                            Rect {
                                x: rect.x + 2,
                                y: rect.y + 1,
                                w: 32,
                                h: 32,
                            },
                        );
                    } else {
                        canvas.fill(
                            Rect {
                                x: rect.x + 2,
                                y: rect.y + 1,
                                w: 32,
                                h: 32,
                            },
                            [48, 48, 48, 255],
                        );
                    }
                    canvas.text(
                        assets,
                        rect.x + 39,
                        rect.y + 5,
                        &clip_text(&canvas, assets, &world.name, rect.w - 45),
                        [255, 255, 255],
                    );
                    let version = match world.data_version {
                        Some(5023) => "Minecraft 26.3".to_owned(),
                        Some(version) => format!("Data version: {version}"),
                        None => "Unable to read world data".to_owned(),
                    };
                    canvas.text(assets, rect.x + 39, rect.y + 17, &version, [160, 160, 160]);
                }
                if self.state.worlds.is_empty() && self.state.world_load.is_none() {
                    canvas.text_centered(
                        assets,
                        lw / 2,
                        45,
                        "No saved worlds found",
                        [180, 180, 180],
                    );
                }
                canvas.text_centered(
                    assets,
                    lw / 2,
                    lh - 88,
                    assets.map_or("Experimental: changes are not saved", |a| {
                        a.translate(
                            "minecraft_native.unsaved.world_warning",
                            "Experimental: changes are not saved",
                        )
                    }),
                    [255, 220, 140],
                );
            }
            Screen::CreateWorld => {
                let top = ((lh - 32) / 2 - 70).max(40);
                match self.state.creation_tab {
                    CreationTab::Game => canvas.text(
                        assets,
                        lw / 2 - 104,
                        top,
                        assets.map_or("World Name", |a| {
                            a.translate("selectWorld.enterName", "World Name")
                        }),
                        [255, 255, 255],
                    ),
                    CreationTab::World => canvas.text(
                        assets,
                        lw / 2 - 154,
                        top + 30,
                        assets.map_or("Seed for the world generator", |a| {
                            a.translate("selectWorld.enterSeed", "Seed for the world generator")
                        }),
                        [255, 255, 255],
                    ),
                    CreationTab::More => {}
                }
                canvas.text_centered(
                    assets,
                    lw / 2,
                    lh - 42,
                    "World creation is not available yet",
                    [180, 180, 180],
                );
            }
            Screen::GameRules => {
                if let (Some(assets), Some(ui)) = (assets, &self.game_rules_ui) {
                    ui.draw(
                        &mut canvas,
                        assets,
                        self.focused == Some(ButtonId::GameRuleSearch),
                        match self.focused {
                            Some(ButtonId::GameRule(index)) => Some(index),
                            _ => None,
                        },
                        caret.is_some_and(|(_, visible)| visible),
                    );
                }
            }
            Screen::Options => canvas.text_centered(
                assets,
                lw / 2,
                15,
                assets.map_or("Options", |a| a.translate("options.title", "Options")),
                [255, 255, 255],
            ),
            Screen::Sound => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    12,
                    assets.map_or("Music & Sound Options", |a| {
                        a.translate("options.sounds.title", "Music & Sound Options")
                    }),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    let focused = match self.focused {
                        Some(ButtonId::SoundSlider(category)) => Some(category),
                        _ => None,
                    };
                    self.sound_ui
                        .draw(&mut canvas, assets, self.state.sound, self.cursor, focused);
                }
            }
            Screen::Controls => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    12,
                    assets.map_or("Controls", |a| a.translate("controls.title", "Controls")),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    mouse_ui::draw_controls_placeholders(&mut canvas, assets);
                    self.sprint_window_ui.draw(
                        &mut canvas,
                        assets,
                        self.state.video,
                        self.cursor,
                        self.focused == Some(ButtonId::SprintWindow),
                    );
                }
            }
            Screen::Mouse => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    12,
                    assets.map_or("Mouse Settings", |a| {
                        a.translate("options.mouse_settings.title", "Mouse Settings")
                    }),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    self.mouse_ui.draw(
                        &mut canvas,
                        assets,
                        self.state.video,
                        self.cursor,
                        self.focused.and_then(ButtonId::mouse_control),
                    );
                }
            }
            Screen::Video => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    12,
                    assets.map_or("Video Settings", |a| {
                        a.translate("options.videoTitle", "Video Settings")
                    }),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    let focused = match self.focused {
                        Some(ButtonId::VideoFps) => Some(VideoControl::Framerate),
                        Some(ButtonId::VideoVsync) => Some(VideoControl::Vsync),
                        Some(ButtonId::VideoFullscreen) => Some(VideoControl::Fullscreen),
                        Some(ButtonId::VideoBrightness) => Some(VideoControl::Brightness),
                        Some(ButtonId::VideoGuiScale) => Some(VideoControl::GuiScale),
                        Some(ButtonId::VideoInactivity) => Some(VideoControl::Inactivity),
                        Some(ButtonId::VideoAttackIndicator) => Some(VideoControl::AttackIndicator),
                        Some(ButtonId::VideoBlur) => Some(VideoControl::MenuBlur),
                        Some(ButtonId::VideoDistance) => Some(VideoControl::RenderDistance),
                        Some(ButtonId::VideoSimulationDistance) => {
                            Some(VideoControl::SimulationDistance)
                        }
                        Some(ButtonId::VideoBlend) => Some(VideoControl::BiomeBlend),
                        Some(ButtonId::VideoWeather) => Some(VideoControl::WeatherRadius),
                        _ => None,
                    };
                    self.video_ui
                        .draw(&mut canvas, assets, self.state.video, self.cursor, focused);
                }
            }
            Screen::Accessibility => {
                canvas.text_centered(
                    assets,
                    lw / 2,
                    12,
                    assets.map_or("Accessibility Settings", |a| {
                        a.translate("options.accessibility.title", "Accessibility Settings")
                    }),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    self.accessibility_ui.draw(
                        &mut canvas,
                        assets,
                        self.state.video,
                        self.cursor,
                        self.focused.and_then(ButtonId::accessibility_control),
                    );
                }
            }
            Screen::Packs => {
                let (title_key, title) = match self.state.pack_kind {
                    PackKind::Resource => ("resourcePack.title", "Select Resource Packs"),
                    PackKind::CreationData => ("dataPack.title", "Select Data Packs"),
                };
                canvas.text_centered(
                    assets,
                    lw / 2,
                    4,
                    assets.map_or(title, |a| a.translate(title_key, title)),
                    [255, 255, 255],
                );
                if let Some(assets) = assets {
                    self.state.pack_search.draw_field(
                        &mut canvas,
                        assets,
                        Rect {
                            x: lw / 2 - 100,
                            y: 30,
                            w: 200,
                            h: 15,
                        },
                        self.focused == Some(ButtonId::PackSearch),
                        caret.is_some_and(|(id, visible)| id == ButtonId::PackSearch && visible),
                        assets.translate("gui.packSelection.search", "Search..."),
                    );
                }
                let left = Rect {
                    x: lw / 2 - 215,
                    y: 66,
                    w: 200,
                    h: (lh - 148).max(0),
                };
                let right = Rect {
                    x: lw / 2 + 15,
                    y: 66,
                    w: 200,
                    h: (lh - 148).max(0),
                };
                canvas.text_centered(
                    assets,
                    left.x + left.w / 2,
                    53,
                    assets.map_or("Available", |a| {
                        a.translate("pack.available.title", "Available")
                    }),
                    [255, 255, 255],
                );
                canvas.text_centered(
                    assets,
                    right.x + right.w / 2,
                    53,
                    assets.map_or("Selected", |a| {
                        a.translate("pack.selected.title", "Selected")
                    }),
                    [255, 255, 255],
                );
                canvas.fill(left, [0, 0, 0, 130]);
                canvas.fill(right, [0, 0, 0, 130]);
                let visible = (left.h / 36).max(0) as usize;
                for (row, index) in self
                    .state
                    .available_pack_rows
                    .iter()
                    .skip(self.state.available_pack_scroll)
                    .take(visible)
                    .enumerate()
                {
                    let path = &self.state.available_packs[*index];
                    let rect = pack_row_rect(lw, row, true);
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let description = self.state.pack_description(path);
                    draw_pack_row(
                        &mut canvas,
                        assets,
                        rect,
                        &name,
                        description,
                        self.state
                            .pack_icons
                            .as_ref()
                            .and_then(|icons| icons.get(path)),
                        false,
                        matches!(self.pack_focus.as_ref(), Some(PackFocus::Available(focused)) if focused == path),
                        self.cursor,
                        PackControls::Available,
                    );
                }
                let packs = self.state.selected_packs();
                for (row, index) in self
                    .state
                    .selected_pack_rows
                    .iter()
                    .skip(self.state.selected_pack_scroll)
                    .take(visible)
                    .enumerate()
                {
                    let rect = pack_row_rect(lw, row, false);
                    let Some(index) = *index else {
                        let (name_key, description_key, fallback) = match self.state.pack_kind {
                            PackKind::Resource => (
                                "resourcePack.vanilla.name",
                                "resourcePack.vanilla.description",
                                "The default look and feel of Minecraft",
                            ),
                            PackKind::CreationData => (
                                "dataPack.vanilla.name",
                                "dataPack.vanilla.description",
                                "The default data for Minecraft",
                            ),
                        };
                        let name = assets.map_or("Default", |a| a.translate(name_key, "Default"));
                        let description = [crate::text_component::Span {
                            text: assets
                                .map_or(fallback, |a| a.translate(description_key, fallback))
                                .to_owned(),
                            style: crate::text_component::Style {
                                color: Some([128, 128, 128]),
                                ..Default::default()
                            },
                        }];
                        draw_pack_row(
                            &mut canvas,
                            assets,
                            rect,
                            name,
                            Some(&description),
                            assets.map(|assets| &assets.vanilla_pack),
                            false,
                            self.pack_focus == Some(PackFocus::Default),
                            self.cursor,
                            PackControls::Fixed,
                        );
                        continue;
                    };
                    let name = packs[index]
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    let description = self.state.pack_description(&packs[index]);
                    draw_pack_row(
                        &mut canvas,
                        assets,
                        rect,
                        &name,
                        description,
                        self.state
                            .pack_icons
                            .as_ref()
                            .and_then(|icons| icons.get(&packs[index])),
                        self.state.selected_pack == Some(index),
                        matches!(self.pack_focus.as_ref(), Some(PackFocus::Selected(focused)) if focused == &packs[index]),
                        self.cursor,
                        PackControls::Selected {
                            can_move_up: index + 1 < packs.len(),
                            can_move_down: index > 0,
                        },
                    );
                }
            }
            #[cfg(debug_assertions)]
            Screen::WorldSettings => {
                canvas.text_centered(assets, lw / 2, 15, "World Settings", [255, 255, 255])
            }
        }
        for button in self.buttons() {
            if matches!(
                button.id,
                ButtonId::LanguageSearch | ButtonId::GameRuleSearch | ButtonId::PackSearch
            ) || matches!(button.id, ButtonId::GameRule(index) if self.game_rules_ui.as_ref().is_some_and(|ui| ui.is_integer(index)))
            {
                continue;
            }
            if matches!(button.id, ButtonId::CreationName | ButtonId::CreationSeed) {
                let focused = self.focused == Some(button.id);
                if let Some(assets) = assets {
                    let (editor, hint) = if button.id == ButtonId::CreationSeed {
                        (
                            &self.state.creation.seed,
                            assets
                                .translate("selectWorld.seedInfo", "Leave blank for a random seed"),
                        )
                    } else {
                        (&self.state.creation.name, "")
                    };
                    editor.draw_field(
                        &mut canvas,
                        assets,
                        button.rect,
                        focused,
                        caret.is_some_and(|(id, visible)| id == button.id && visible),
                        hint,
                    );
                }
                continue;
            }
            if matches!(button.id, ButtonId::SoundSlider(_))
                || button.id == ButtonId::SprintWindow
                || button.id.mouse_control().is_some()
                || button.id.accessibility_control().is_some()
                || matches!(
                    button.id,
                    ButtonId::VideoFps
                        | ButtonId::VideoVsync
                        | ButtonId::VideoFullscreen
                        | ButtonId::VideoBrightness
                        | ButtonId::VideoGuiScale
                        | ButtonId::VideoInactivity
                        | ButtonId::VideoAttackIndicator
                        | ButtonId::VideoBlur
                        | ButtonId::VideoDistance
                        | ButtonId::VideoSimulationDistance
                        | ButtonId::VideoBlend
                        | ButtonId::VideoWeather
                        | ButtonId::ViewBobbing
                )
            {
                continue;
            }
            if button.id == ButtonId::OptionsFov {
                self.fov_ui.draw(
                    &mut canvas,
                    assets,
                    self.state.video.fov,
                    self.cursor,
                    self.focused == Some(ButtonId::OptionsFov),
                );
                continue;
            }
            let selected_tab = self.state.screen == Screen::CreateWorld
                && matches!(
                    (self.state.creation_tab, button.id),
                    (CreationTab::Game, ButtonId::CreationGameTab)
                        | (CreationTab::World, ButtonId::CreationWorldTab)
                        | (CreationTab::More, ButtonId::CreationMoreTab)
                );
            let highlighted = button.active
                && (button.rect.contains(self.cursor.0, self.cursor.1)
                    || self.focused == Some(button.id)
                    || selected_tab);
            canvas.button(
                assets,
                button.rect,
                button.active,
                highlighted,
                &button.label,
            );
        }
        if self.state.screen == Screen::GameRules
            && let (Some(assets), Some(ui)) = (assets, &self.game_rules_ui)
        {
            ui.draw_tooltip(&mut canvas, assets, self.cursor);
        }
        if self.state.screen == Screen::CreateWorld
            && self.state.creation_tab == CreationTab::Game
            && let (Some(assets), Some(worker)) = (assets, &self.state.creation_folder)
            && let Some(Ok(folder)) = worker.result_for(self.state.creation.name.value())
            && self.buttons().iter().any(|button| {
                button.id == ButtonId::CreationName
                    && button.rect.contains(self.cursor.0, self.cursor.1)
            })
        {
            use crate::text_component::{Part, Span, Style};
            let template = assets.translate("selectWorld.targetFolder", "Save folder: %s");
            let parts = crate::text_component::format_parts(template)
                .unwrap_or_else(|| vec![Part::Text(template.to_owned())]);
            let spans = parts
                .into_iter()
                .filter_map(|part| match part {
                    Part::Text(text) => Some(Span {
                        text,
                        style: Style::default(),
                    }),
                    Part::Argument(0) => Some(Span {
                        text: folder.clone(),
                        style: Style {
                            italic: true,
                            ..Style::default()
                        },
                    }),
                    Part::Argument(_) => None,
                })
                .collect();
            crate::tooltip::draw_item(&mut canvas, assets, self.cursor, &[spans]);
        }
        if self.state.asset_load.is_some() && self.state.screen != Screen::Loading {
            canvas.text_centered(assets, lw / 2, 4, "Loading resources...", [255, 255, 255]);
        }
        if self.state.creation_pack_load.is_some() {
            canvas.text_centered(
                assets,
                lw / 2,
                lh - 96,
                assets.map_or("Validating selected data packs...", |assets| {
                    assets.translate(
                        "dataPack.validation.working",
                        "Validating selected data packs...",
                    )
                }),
                [255, 255, 255],
            );
        }
        if let Some(error) = &self.state.error {
            let message = clip_text(&canvas, assets, error, lw - 12);
            canvas.fill(
                Rect {
                    x: 0,
                    y: lh - 12,
                    w: lw,
                    h: 12,
                },
                [0, 0, 0, 210],
            );
            canvas.text_centered(assets, lw / 2, lh - 10, &message, [255, 130, 130]);
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.submit(MenuFrame {
                seconds,
                speed: speed as f32,
                requested_at,
                blurred,
                blur_radius: self.state.video.menu_blur,
                vsync: self.state.video.vsync,
                size: winit::dpi::PhysicalSize::new(width, height),
                gui_scale: self.scale,
                overlay: Some(MenuOverlay {
                    assets: self.state.assets.clone(),
                    canvas,
                }),
                screenshots,
            })?;
            self.overlay_dirty = false;
            self.caret_rendered = caret;
            return Ok(());
        }
        self.software_overlay = Some(Arc::new(canvas));
        self.submit_software(seconds, blurred)?;
        self.overlay_dirty = false;
        self.caret_rendered = caret;
        Ok(())
    }

    fn submit_software(&mut self, seconds: f32, blurred: bool) -> Result<()> {
        self.software
            .as_ref()
            .context("Software menu renderer unavailable")?
            .submit(SoftwareFrame {
                size: self.size,
                scale: self.scale,
                generation: self.software_generation,
                seconds,
                cache_background: self.state.video.panorama_speed.value() == 0.0,
                blurred,
                blur_radius: self.state.video.menu_blur,
                assets: self.state.assets.clone(),
                overlay: self
                    .software_overlay
                    .as_ref()
                    .context("Menu overlay unavailable")?
                    .clone(),
            })?;
        self.software_frame_due = false;
        Ok(())
    }
}

impl ApplicationHandler for Menu<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attributes = Window::default_attributes()
            .with_title("Minecraft 26.3")
            .with_fullscreen(crate::fullscreen_mode(self.state.video.fullscreen))
            .with_inner_size(winit::dpi::LogicalSize::new(1280, 720))
            .with_min_inner_size(winit::dpi::LogicalSize::new(320, 240));
        let result = (|| -> Result<_> {
            let window = Arc::new(event_loop.create_window(attributes)?);
            let screenshots = self
                .state
                .menu_screenshots
                .clone()
                .or_else(|| crate::screenshot::MenuScreenshots::new().ok().map(Rc::new));
            if let Some(screenshots) = &screenshots {
                screenshots.set_window(&window);
            }
            let gpu = match MenuGpuWorker::new(Arc::clone(&window), self.state.video.vsync) {
                Ok(renderer) => Some(renderer),
                Err(error) => {
                    eprintln!("Menu GPU unavailable; using software drawing: {error:#}");
                    None
                }
            };
            let surface = if gpu.is_none() {
                let context =
                    softbuffer::Context::new(window.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
                Some(
                    softbuffer::Surface::new(&context, window.clone())
                        .map_err(|e| anyhow::anyhow!("{e}"))?,
                )
            } else {
                None
            };
            Ok((window, surface, gpu, screenshots))
        })();
        match result {
            Ok((window, surface, gpu, screenshots)) => {
                let size = window.inner_size();
                self.size = (size.width, size.height);
                self.update_gui_scale();
                self.refresh_interval = monitor_frame_interval(&window);
                if gpu.is_none() {
                    match MenuSoftwareWorker::new(window.clone()) {
                        Ok(software) => self.software = Some(software),
                        Err(error) => {
                            self.fail(event_loop, error);
                            return;
                        }
                    }
                }
                self.window = Some(window);
                self.surface = surface;
                self.gpu = gpu;
                self.state.menu_screenshots = screenshots.clone();
                self.screenshots = screenshots;
            }
            Err(error) => self.fail(event_loop, error),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if self.window.as_ref().is_none_or(|w| w.id() != window_id) {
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
            if self
                .inactivity
                .input(now, self.state.video.inactivity_fps_limit)
            {
                self.next_frame = now;
            }
        }
        let rules_edit = (self.state.screen == Screen::GameRules
            && matches!(
                &event,
                WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)
            ))
        .then_some(self.focused)
        .flatten();
        let mut request_redraw = !matches!(event, WindowEvent::RedrawRequested);
        let mut hover_only = false;
        match event {
            WindowEvent::CloseRequested => {
                if self.state.video_dirty {
                    self.state.save_settings();
                }
                self.action = Some(Action::Quit);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.size = (size.width, size.height);
                self.update_gui_scale();
            }
            WindowEvent::Occluded(value) => self.occluded = value,
            WindowEvent::Moved(_) => {
                if let Some(window) = &self.window {
                    self.refresh_interval = monitor_frame_interval(window);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Both hit tests use the same layout. Rebuilding every label
                // twice for each high-frequency pointer event is unnecessary.
                let buttons = self.hover_buttons();
                let previous = self.hover_target(&buttons, self.cursor);
                let previous_cursor = self.cursor;
                self.cursor_raw = Some((position.x, position.y));
                self.cursor = gui_cursor(self.size, self.scale, (position.x, position.y));
                let (dragged, changed) = if self.state.screen == Screen::Language {
                    let (w, h) = self.logical_size();
                    (
                        self.language_ui
                            .as_mut()
                            .is_some_and(|ui| ui.drag_scrollbar(w, h, self.cursor.1)),
                        false,
                    )
                } else if self.state.screen == Screen::GameRules {
                    let (w, h) = self.logical_size();
                    (
                        self.game_rules_ui
                            .as_mut()
                            .is_some_and(|ui| ui.drag_scrollbar(w, h, self.cursor.1)),
                        false,
                    )
                } else if self.state.screen == Screen::Controls {
                    let (w, _) = self.logical_size();
                    self.sprint_window_ui
                        .pointer_move(w, self.cursor.0, &mut self.state.video)
                } else if self.state.screen == Screen::Mouse {
                    let (w, _) = self.logical_size();
                    self.mouse_ui
                        .pointer_move(w, self.cursor.0, &mut self.state.video)
                } else if self.state.screen == Screen::Video {
                    let (w, h) = self.logical_size();
                    self.video_ui
                        .pointer_move(w, h, self.cursor, &mut self.state.video)
                } else if self.state.screen == Screen::Accessibility {
                    let (w, h) = self.logical_size();
                    self.accessibility_ui.pointer_move_with_settings(
                        w,
                        h,
                        self.cursor,
                        &mut self.state.video,
                    )
                } else if self.state.screen == Screen::Sound {
                    let (w, h) = self.logical_size();
                    self.sound_ui
                        .pointer_move(w, h, self.cursor, &mut self.state.sound)
                } else if self.state.screen == Screen::Options {
                    let (w, _) = self.logical_size();
                    self.fov_ui
                        .pointer_move(w, self.cursor.0, &mut self.state.video)
                } else {
                    (false, false)
                };
                self.state.video_dirty |= changed;
                if changed
                    && self.state.screen == Screen::Sound
                    && let Some(audio) = &self.state.audio
                {
                    audio.set_gain(self.state.sound.ui_gain());
                }
                let edit_dragged = if let Some(assets) = self.state.assets.clone() {
                    let rect = buttons
                        .iter()
                        .find(|button| {
                            Some(button.id) == self.focused
                                && matches!(
                                    button.id,
                                    ButtonId::CreationName
                                        | ButtonId::CreationSeed
                                        | ButtonId::GameRuleSearch
                                        | ButtonId::PackSearch
                                        | ButtonId::GameRule(_)
                                )
                        })
                        .map(|button| button.rect);
                    if let Some(rect) = rect {
                        let x = self.cursor.0 - rect.x;
                        self.creation_field()
                            .is_some_and(|field| field.drag(&assets, rect.w, x))
                    } else {
                        false
                    }
                } else {
                    false
                };
                let current = self.hover_target(&buttons, self.cursor);
                let tooltip_moved = self.state.screen == Screen::GameRules
                    && previous_cursor != self.cursor
                    && (previous.1.is_some() || current.1.is_some());
                request_redraw = dragged || edit_dragged || tooltip_moved || previous != current;
                hover_only = !dragged && !edit_dragged;
            }
            WindowEvent::CursorLeft { .. } => {
                let buttons = self.hover_buttons();
                let previous = self.hover_target(&buttons, self.cursor);
                self.cursor = (-1, -1);
                self.cursor_raw = None;
                request_redraw = previous != self.hover_target(&buttons, self.cursor);
                hover_only = true;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                // Returning to a window can deliver a click without another
                // CursorMoved event at the same screen coordinate.
                if (self.cursor.0 < 0 || self.cursor.1 < 0)
                    && let Some(window) = &self.window
                    && let Some((cursor, raw)) =
                        current_window_cursor(window, self.size, self.scale)
                {
                    self.cursor = cursor;
                    self.cursor_raw = Some(raw);
                }
                let (w, h) = self.logical_size();
                let scrollbar = self.state.screen == Screen::Language
                    && self.state.asset_load.is_none()
                    && self
                        .language_ui
                        .as_mut()
                        .is_some_and(|ui| ui.start_scrollbar(w, h, self.cursor))
                    || self.state.screen == Screen::GameRules
                        && self.state.asset_load.is_none()
                        && self
                            .game_rules_ui
                            .as_mut()
                            .is_some_and(|ui| ui.start_scrollbar(w, h, self.cursor))
                    || self.state.screen == Screen::Video
                        && self.state.asset_load.is_none()
                        && self.video_ui.start_scrollbar(w, h, self.cursor)
                    || self.state.screen == Screen::Accessibility
                        && self.state.asset_load.is_none()
                        && self.accessibility_ui.start_scrollbar(w, h, self.cursor)
                    || self.state.screen == Screen::Sound
                        && self.state.asset_load.is_none()
                        && self.sound_ui.start_scrollbar(w, h, self.cursor);
                if scrollbar {
                    self.focused = None;
                } else if let Some(button) = self
                    .buttons()
                    .into_iter()
                    .find(|b| b.active && self.button_contains(b, self.cursor))
                {
                    if self.state.screen == Screen::Packs {
                        self.pack_focus = None;
                    }
                    self.slider_mouse_pressed = matches!(button.id, ButtonId::SoundSlider(_))
                        || matches!(
                            button.id,
                            ButtonId::SprintWindow
                                | ButtonId::VideoFps
                                | ButtonId::MouseSensitivity
                                | ButtonId::MouseWheelSensitivity
                                | ButtonId::VideoBlur
                                | ButtonId::VideoDistance
                                | ButtonId::VideoSimulationDistance
                                | ButtonId::VideoBlend
                                | ButtonId::VideoWeather
                                | ButtonId::VideoBrightness
                                | ButtonId::OptionsFov
                                | ButtonId::FovEffectScale
                                | ButtonId::DamageTilt
                                | ButtonId::GlintSpeed
                                | ButtonId::GlintStrength
                                | ButtonId::PanoramaSpeed
                                | ButtonId::MenuBlur
                        );
                    let edit_button = matches!(
                        button.id,
                        ButtonId::LanguageSearch | ButtonId::GameRuleSearch | ButtonId::PackSearch
                    ) || matches!(button.id, ButtonId::GameRule(index) if self.game_rules_ui.as_ref().is_some_and(|ui| ui.is_integer(index)));
                    if !self.slider_mouse_pressed && !edit_button {
                        self.play_button_sound();
                    }
                    if matches!(button.id, ButtonId::SoundSlider(_))
                        || matches!(
                            button.id,
                            ButtonId::ToggleSneak
                                | ButtonId::ToggleSprint
                                | ButtonId::ToggleAttack
                                | ButtonId::ToggleUse
                                | ButtonId::SprintWindow
                                | ButtonId::VideoFps
                                | ButtonId::VideoBlur
                                | ButtonId::VideoDistance
                                | ButtonId::VideoSimulationDistance
                                | ButtonId::VideoBlend
                                | ButtonId::VideoWeather
                                | ButtonId::VideoBrightness
                                | ButtonId::VideoVsync
                                | ButtonId::VideoFullscreen
                                | ButtonId::VideoGuiScale
                                | ButtonId::VideoInactivity
                                | ButtonId::VideoAttackIndicator
                                | ButtonId::OptionsFov
                                | ButtonId::ViewBobbing
                                | ButtonId::FovEffectScale
                                | ButtonId::DamageTilt
                                | ButtonId::GlintSpeed
                                | ButtonId::GlintStrength
                                | ButtonId::PanoramaSpeed
                                | ButtonId::MenuBlur
                        )
                    {
                        self.focused = Some(button.id);
                    }
                    self.do_button(button.id, event_loop);
                    if button.id == ButtonId::LanguageSearch
                        && let (Some(assets), Some(ui)) =
                            (self.state.assets.as_deref(), &mut self.language_ui)
                    {
                        ui.search.click(
                            assets,
                            button.rect.w,
                            self.cursor.0 - button.rect.x,
                            self.modifiers.shift_key(),
                        );
                    }
                    if matches!(
                        button.id,
                        ButtonId::CreationName
                            | ButtonId::CreationSeed
                            | ButtonId::GameRuleSearch
                            | ButtonId::PackSearch
                            | ButtonId::GameRule(_)
                    ) && let Some(assets) = self.state.assets.clone()
                    {
                        let x = self.cursor.0 - button.rect.x;
                        let shift = self.modifiers.shift_key();
                        if let Some(field) = self.creation_field() {
                            field.start_drag(&assets, button.rect.w, x, shift);
                        }
                    }
                } else if self.state.asset_load.is_none() {
                    let (w, h) = self.logical_size();
                    if self.state.screen == Screen::Language {
                        if let Some(ui) = &mut self.language_ui
                            && ui.click(w, h, self.cursor)
                        {
                            self.focused = None;
                            if let Some(window) = &self.window {
                                window.set_ime_allowed(false);
                            }
                            let code = ui.selected().unwrap_or_default().to_owned();
                            let now = Instant::now();
                            let double =
                                self.last_language_click.as_ref().is_some_and(|(old, at)| {
                                    old == &code
                                        && now.saturating_duration_since(*at)
                                            < Duration::from_millis(250)
                                });
                            self.last_language_click = Some((code, now));
                            if double {
                                self.do_button(ButtonId::Done, event_loop);
                            }
                        }
                    } else if self.state.screen == Screen::Worlds
                        && self.state.world_load.is_none()
                        && self.cursor.0 >= w / 2 - 154
                        && self.cursor.0 < w / 2 + 154
                        && self.cursor.1 >= 32
                        && self.cursor.1 < h - 80
                    {
                        let index = self.state.world_scroll + ((self.cursor.1 - 32) / 36) as usize;
                        if index < self.state.worlds.len() {
                            self.state.selected_world = Some(index);
                            self.focused = None;
                            let now = Instant::now();
                            let double_click = self.last_world_click.is_some_and(|(old, at)| {
                                old == index
                                    && now.saturating_duration_since(at)
                                        < Duration::from_millis(350)
                            });
                            self.last_world_click = Some((index, now));
                            if double_click {
                                self.do_button(ButtonId::PlayWorld, event_loop);
                            }
                        }
                    } else if self.state.screen == Screen::Packs {
                        if !self.click_pack_row(self.cursor) {
                            self.state.pack_search.set_preedit(String::new());
                            self.state.pack_search.end_drag();
                            self.focused = None;
                            self.pack_focus = None;
                            if let Some(window) = &self.window {
                                window.set_ime_allowed(false);
                            }
                        }
                    } else {
                        if let Some(field) = self.creation_field() {
                            field.set_preedit(String::new());
                            field.end_drag();
                        }
                        self.focused = None;
                        if matches!(self.state.screen, Screen::CreateWorld | Screen::GameRules)
                            && let Some(window) = &self.window
                        {
                            window.set_ime_allowed(false);
                        }
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(ui) = &mut self.language_ui {
                    ui.release();
                }
                if let Some(ui) = &mut self.game_rules_ui {
                    ui.release();
                }
                if let Some(field) = self.creation_field() {
                    field.end_drag();
                }
                if self.slider_mouse_pressed {
                    self.play_button_sound();
                    self.slider_mouse_pressed = false;
                }
                self.video_ui.release(self.state.video);
                self.accessibility_ui.release();
                self.fov_ui.release(self.state.video);
                self.sound_ui.release();
                self.mouse_ui.release();
                self.sprint_window_ui.release();
            }
            WindowEvent::Focused(false) => {
                if let Some(field) = self.creation_field() {
                    field.end_drag();
                    field.set_preedit(String::new());
                }
                self.slider_mouse_pressed = false;
                self.video_ui.release(self.state.video);
                self.accessibility_ui.release();
                self.fov_ui.release(self.state.video);
                self.sound_ui.release();
                self.mouse_ui.release();
                self.sprint_window_ui.release();
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::GameRules && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (_, h) = self.logical_size();
                if let Some(ui) = &mut self.game_rules_ui {
                    ui.scroll_by(amount, h);
                }
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::CreateWorld
                    && self.state.creation_tab == CreationTab::World
                    && self.buttons().iter().any(|button| {
                        button.id == ButtonId::CreationPreset
                            && button.active
                            && button.rect.contains(self.cursor.0, self.cursor.1)
                    }) =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                if amount.is_finite() && amount != 0.0 {
                    if let Some(presets) = self.state.creation_presets().cloned() {
                        self.state.creation.cycle_preset(
                            &presets,
                            self.modifiers.alt_key(),
                            amount > 0.0,
                        );
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Language && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (_, h) = self.logical_size();
                if let Some(ui) = &mut self.language_ui {
                    ui.scroll_by(amount, h);
                }
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Sound && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (_, h) = self.logical_size();
                self.sound_ui.scroll_by(amount, h);
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Accessibility
                    && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (_, h) = self.logical_size();
                self.accessibility_ui.scroll_by(amount, h);
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Video && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (_, h) = self.logical_size();
                self.video_ui.scroll_by(amount, h);
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Worlds && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let steps = take_scroll_steps(&mut self.state.world_scroll_remainder, amount);
                if steps > 0 {
                    self.state.world_scroll =
                        self.state.world_scroll.saturating_sub(steps as usize);
                } else if steps < 0 {
                    self.state.world_scroll = self
                        .state
                        .world_scroll
                        .saturating_add(steps.unsigned_abs() as usize)
                        .min(self.state.worlds.len().saturating_sub(1));
                }
            }
            WindowEvent::MouseWheel { delta, .. }
                if self.state.screen == Screen::Packs && self.state.asset_load.is_none() =>
            {
                let amount =
                    crate::mouse_scroll::scaled_delta(crate::scroll_lines(delta), self.state.video);
                let (w, h) = self.logical_size();
                let available = self.cursor.0 < w / 2;
                let visible = ((h - 148) / 36).max(1) as usize;
                let steps = if available {
                    take_scroll_steps(&mut self.state.available_pack_scroll_remainder, amount)
                } else {
                    take_scroll_steps(&mut self.state.selected_pack_scroll_remainder, amount)
                };
                let (scroll, max) = if available {
                    (
                        &mut self.state.available_pack_scroll,
                        self.state.available_pack_rows.len().saturating_sub(visible),
                    )
                } else {
                    let max = self.state.selected_pack_rows.len().saturating_sub(visible);
                    (&mut self.state.selected_pack_scroll, max)
                };
                if steps > 0 {
                    *scroll = scroll.saturating_sub(steps as usize);
                } else if steps < 0 {
                    *scroll = scroll
                        .saturating_add(steps.unsigned_abs() as usize)
                        .min(max);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _))
                if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch) =>
            {
                if let Some(ui) = &mut self.language_ui {
                    ui.search.set_preedit(text);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text))
                if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch) =>
            {
                let (_, h) = self.logical_size();
                if let Some(ui) = &mut self.language_ui {
                    ui.search.insert_limited(&text, 32);
                    ui.search.set_preedit(String::new());
                    ui.changed_search(h);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _))
                if matches!(
                    self.state.screen,
                    Screen::CreateWorld | Screen::GameRules | Screen::Packs
                ) && self.creation_field().is_some() =>
            {
                if let Some(field) = self.creation_field() {
                    field.set_preedit(text);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text))
                if matches!(
                    self.state.screen,
                    Screen::CreateWorld | Screen::GameRules | Screen::Packs
                ) && self.creation_field().is_some() =>
            {
                if let Some(field) = self.creation_field() {
                    field.insert_limited(&text, 32);
                    field.set_preedit(String::new());
                }
            }
            WindowEvent::Ime(winit::event::Ime::Disabled) => {
                if let Some(ui) = &mut self.language_ui {
                    ui.search.set_preedit(String::new());
                }
                if let Some(field) = self.creation_field() {
                    field.set_preedit(String::new());
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if crate::screenshot_shortcut(event.physical_key, event.state, event.repeat) =>
            {
                self.request_screenshot();
            }
            WindowEvent::KeyboardInput { event, .. }
                if crate::fullscreen_shortcut(event.physical_key, event.state, event.repeat) =>
            {
                self.toggle_fullscreen();
                self.state.save_settings();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && self.state.asset_load.is_none() =>
            {
                let code = match event.physical_key {
                    PhysicalKey::Code(code) => Some(code),
                    _ => None,
                };
                if matches!(self.state.screen, Screen::GameRules | Screen::Packs)
                    && self.creation_field().is_some_and(|field| field.composing())
                {
                    // IME composition is handled by the preedit and commit events.
                } else if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch)
                    && self
                        .language_ui
                        .as_ref()
                        .is_some_and(|ui| ui.search.composing())
                {
                    // IME composition is handled by the preedit and commit events.
                } else if self.state.screen == Screen::Language && code == Some(KeyCode::Escape) {
                    self.cancel_language();
                } else if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch)
                    && self.modifiers.control_key()
                    && matches!(code, Some(KeyCode::KeyC | KeyCode::KeyX | KeyCode::KeyV))
                {
                    use crate::clipboard::Clipboard;
                    let (_, h) = self.logical_size();
                    if let Some(ui) = &mut self.language_ui {
                        let previous = ui.search.value().to_owned();
                        let mut clipboard =
                            crate::clipboard::SystemClipboard::new(self.window.as_deref());
                        if code == Some(KeyCode::KeyV) {
                            if let Ok(text) = clipboard.read() {
                                ui.search.insert_limited(&text, 32);
                            }
                        } else if clipboard.write(ui.search.selected_text()).is_ok()
                            && code == Some(KeyCode::KeyX)
                        {
                            ui.search.delete_selection();
                        }
                        if ui.search.value() != previous {
                            ui.changed_search(h);
                        }
                    }
                } else if self.state.screen == Screen::Language
                    && matches!(code, Some(KeyCode::ArrowUp | KeyCode::ArrowDown))
                {
                    let (_, h) = self.logical_size();
                    if let Some(ui) = &mut self.language_ui {
                        ui.move_selection(code == Some(KeyCode::ArrowDown), h);
                    }
                    self.focused = None;
                    if let Some(window) = &self.window {
                        window.set_ime_allowed(false);
                    }
                } else if self.state.screen == Screen::Language
                    && self.focused.is_none()
                    && matches!(code, Some(KeyCode::Enter | KeyCode::NumpadEnter))
                {
                    self.do_button(ButtonId::Done, event_loop);
                } else if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch)
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight | KeyCode::Home | KeyCode::End | KeyCode::Backspace | KeyCode::Delete) | Some(KeyCode::KeyA) if self.modifiers.control_key() || code != Some(KeyCode::KeyA))
                {
                    let (_, h) = self.logical_size();
                    if let Some(ui) = &mut self.language_ui {
                        let previous = ui.search.value().to_owned();
                        ui.search.key(
                            code.unwrap(),
                            self.modifiers.control_key(),
                            self.modifiers.shift_key(),
                        );
                        if ui.search.value() != previous {
                            ui.changed_search(h);
                        }
                    }
                } else if self.state.screen == Screen::Language
                    && self.focused == Some(ButtonId::LanguageSearch)
                    && !self.modifiers.control_key()
                    && !matches!(
                        code,
                        Some(
                            KeyCode::Escape | KeyCode::Tab | KeyCode::Enter | KeyCode::NumpadEnter
                        )
                    )
                    && event
                        .text
                        .as_ref()
                        .is_some_and(|text| crate::chat_input::ChatInput::accepts_text(text))
                {
                    let (_, h) = self.logical_size();
                    if let (Some(ui), Some(text)) = (&mut self.language_ui, event.text.as_ref()) {
                        ui.search.insert_limited(text, 32);
                        ui.changed_search(h);
                    }
                } else if matches!(
                    self.state.screen,
                    Screen::CreateWorld | Screen::GameRules | Screen::Packs
                ) && self.creation_field().is_some()
                    && self.modifiers.control_key()
                    && matches!(code, Some(KeyCode::KeyC | KeyCode::KeyX | KeyCode::KeyV))
                {
                    use crate::clipboard::Clipboard;
                    let copy = code != Some(KeyCode::KeyV);
                    let selected = if copy {
                        self.creation_field().unwrap().selected_text().to_owned()
                    } else {
                        String::new()
                    };
                    let mut clipboard =
                        crate::clipboard::SystemClipboard::new(self.window.as_deref());
                    if copy {
                        if clipboard.write(&selected).is_ok() && code == Some(KeyCode::KeyX) {
                            self.creation_field().unwrap().delete_selection();
                        }
                    } else if let Ok(text) = clipboard.read() {
                        self.creation_field().unwrap().insert_limited(&text, 32);
                    }
                } else if self.state.screen == Screen::GameRules && code == Some(KeyCode::Escape) {
                    self.cancel_game_rules();
                } else if self.state.screen == Screen::Packs
                    && self.state.pack_kind == PackKind::CreationData
                    && code == Some(KeyCode::Escape)
                {
                    self.state.cancel_creation_pack_selection();
                    self.pack_focus = None;
                    self.focused = None;
                    if let Some(window) = &self.window {
                        window.set_ime_allowed(false);
                    }
                } else if code == Some(KeyCode::Escape) {
                    if self.field().is_some() {
                        self.focused = None;
                    } else if self.state.screen != Screen::Title
                        && self.state.screen != Screen::Missing
                    {
                        self.do_button(ButtonId::Done, event_loop);
                    }
                } else if self.pack_key(code, self.modifiers.shift_key()) {
                } else if matches!(
                    self.state.screen,
                    Screen::CreateWorld | Screen::GameRules | Screen::Packs
                ) && self.creation_field().is_some()
                    && (matches!(
                        code,
                        Some(
                            KeyCode::ArrowLeft
                                | KeyCode::ArrowRight
                                | KeyCode::Home
                                | KeyCode::End
                                | KeyCode::Backspace
                                | KeyCode::Delete
                        )
                    ) || code == Some(KeyCode::KeyA) && self.modifiers.control_key())
                {
                    let control = self.modifiers.control_key();
                    let shift = self.modifiers.shift_key();
                    self.creation_field()
                        .unwrap()
                        .key(code.unwrap(), control, shift);
                } else if self.state.screen == Screen::Worlds
                    && self.state.world_load.is_none()
                    && self.focused.is_none()
                    && matches!(code, Some(KeyCode::ArrowUp | KeyCode::ArrowDown))
                    && !self.state.worlds.is_empty()
                {
                    let last = self.state.worlds.len() - 1;
                    let next = match self.state.selected_world {
                        None => 0,
                        Some(current) if code == Some(KeyCode::ArrowUp) => {
                            current.saturating_sub(1)
                        }
                        Some(current) => (current + 1).min(last),
                    };
                    self.state.selected_world = Some(next);
                    let visible = ((self.logical_size().1 - 112) / 36).max(1) as usize;
                    if next < self.state.world_scroll {
                        self.state.world_scroll = next;
                    }
                    if next >= self.state.world_scroll + visible {
                        self.state.world_scroll = next + 1 - visible;
                    }
                } else if self.state.screen == Screen::Controls
                    && self.focused == Some(ButtonId::SprintWindow)
                    && self.sprint_window_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self
                        .sprint_window_ui
                        .arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video);
                } else if self.state.screen == Screen::Mouse
                    && self
                        .focused
                        .and_then(ButtonId::mouse_control)
                        .is_some_and(|control| {
                            matches!(
                                control,
                                MouseControl::Sensitivity | MouseControl::WheelSensitivity
                            )
                        })
                    && self.mouse_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self.mouse_ui.arrow(
                        self.focused.and_then(ButtonId::mouse_control).unwrap(),
                        code == Some(KeyCode::ArrowRight),
                        &mut self.state.video,
                    );
                } else if self.state.screen == Screen::Sound
                    && self.sound_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                    && let Some(ButtonId::SoundSlider(category)) = self.focused
                {
                    let changed = self.sound_ui.arrow(
                        category,
                        code == Some(KeyCode::ArrowRight),
                        &mut self.state.sound,
                    );
                    self.state.video_dirty |= changed;
                    if changed && let Some(audio) = &self.state.audio {
                        audio.set_gain(self.state.sound.ui_gain());
                    }
                } else if self.state.screen == Screen::Options
                    && self.focused == Some(ButtonId::OptionsFov)
                    && self.fov_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self
                        .fov_ui
                        .arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video);
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoBrightness)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self
                        .video_ui
                        .brightness_arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video);
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoWeather)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self
                        .video_ui
                        .weather_arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video);
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoBlend)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.video_ui.blend_arrow(code == Some(KeyCode::ArrowRight));
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoSimulationDistance)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.video_ui
                        .simulation_distance_arrow(code == Some(KeyCode::ArrowRight));
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoDistance)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.video_ui
                        .distance_arrow(code == Some(KeyCode::ArrowRight));
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoBlur)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    self.state.video_dirty |= self
                        .video_ui
                        .blur_arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video);
                } else if self.state.screen == Screen::Video
                    && self.focused == Some(ButtonId::VideoFps)
                    && self.video_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                {
                    if self
                        .video_ui
                        .arrow(code == Some(KeyCode::ArrowRight), &mut self.state.video)
                    {
                        self.state.video_dirty = true;
                    }
                } else if self.state.screen == Screen::Accessibility
                    && self.accessibility_ui.keyboard_adjust
                    && matches!(code, Some(KeyCode::ArrowLeft | KeyCode::ArrowRight))
                    && let Some(control) = self.focused.and_then(ButtonId::accessibility_control)
                {
                    self.state.video_dirty |= self.accessibility_ui.arrow(
                        control,
                        code == Some(KeyCode::ArrowRight),
                        &mut self.state.video,
                    );
                } else if code == Some(KeyCode::Tab) && self.pack_tab(self.modifiers.shift_key()) {
                } else if code == Some(KeyCode::Tab) {
                    if let Some(field) = self.creation_field() {
                        field.set_preedit(String::new());
                        field.end_drag();
                    }
                    let buttons: Vec<_> = if self.state.screen == Screen::GameRules {
                        self.game_rules_ui.as_ref().map_or_else(Vec::new, |ui| {
                            std::iter::once(ButtonId::GameRuleSearch)
                                .chain(ui.rule_indices().map(ButtonId::GameRule))
                                .chain(ui.result().is_some().then_some(ButtonId::GameRuleDone))
                                .chain(std::iter::once(ButtonId::GameRuleCancel))
                                .collect()
                        })
                    } else {
                        self.buttons()
                            .into_iter()
                            .filter(|b| b.active)
                            .map(|b| b.id)
                            .collect()
                    };
                    if !buttons.is_empty() {
                        let next = self
                            .focused
                            .and_then(|id| buttons.iter().position(|b| *b == id))
                            .map_or_else(
                                || {
                                    if self.modifiers.shift_key() {
                                        buttons.len() - 1
                                    } else {
                                        0
                                    }
                                },
                                |i| {
                                    if self.modifiers.shift_key() {
                                        (i + buttons.len() - 1) % buttons.len()
                                    } else {
                                        (i + 1) % buttons.len()
                                    }
                                },
                            );
                        self.focused = Some(buttons[next]);
                        if let Some(ButtonId::GameRule(index)) = self.focused {
                            let (_, h) = self.logical_size();
                            if let Some(ui) = &mut self.game_rules_ui {
                                ui.ensure_visible(index, h);
                            }
                        }
                        if let Some(window) = &self.window {
                            window.set_ime_allowed(
                                (self.state.screen == Screen::Language
                            && self.focused == Some(ButtonId::LanguageSearch))
                            || (self.state.screen == Screen::Packs
                                && self.focused == Some(ButtonId::PackSearch))
                                    || self.state.screen == Screen::CreateWorld
                                        && matches!(
                                            self.focused,
                                            Some(ButtonId::CreationName | ButtonId::CreationSeed)
                                        )
                                    || self.state.screen == Screen::GameRules
                                        && (self.focused == Some(ButtonId::GameRuleSearch)
                                            || matches!(self.focused, Some(ButtonId::GameRule(index)) if self.game_rules_ui.as_ref().is_some_and(|ui| ui.is_integer(index)))),
                            );
                        }
                        if self.state.screen == Screen::Video
                            && matches!(
                                self.focused,
                                Some(
                                    ButtonId::VideoBlur
                                        | ButtonId::VideoBrightness
                                        | ButtonId::VideoDistance
                                        | ButtonId::VideoSimulationDistance
                                        | ButtonId::VideoBlend
                                        | ButtonId::VideoWeather
                                        | ButtonId::VideoAttackIndicator
                                )
                            )
                        {
                            let (_, h) = self.logical_size();
                            self.video_ui.ensure_control_visible(
                                h,
                                if self.focused == Some(ButtonId::VideoBlur) {
                                    VideoControl::MenuBlur
                                } else if self.focused == Some(ButtonId::VideoBrightness) {
                                    VideoControl::Brightness
                                } else if self.focused == Some(ButtonId::VideoBlend) {
                                    VideoControl::BiomeBlend
                                } else if self.focused == Some(ButtonId::VideoWeather) {
                                    VideoControl::WeatherRadius
                                } else if self.focused == Some(ButtonId::VideoAttackIndicator) {
                                    VideoControl::AttackIndicator
                                } else if self.focused == Some(ButtonId::VideoSimulationDistance) {
                                    VideoControl::SimulationDistance
                                } else {
                                    VideoControl::RenderDistance
                                },
                            );
                        }
                        if self.state.screen == Screen::Accessibility
                            && let Some(control) =
                                self.focused.and_then(ButtonId::accessibility_control)
                        {
                            let (_, h) = self.logical_size();
                            self.accessibility_ui.ensure_control_visible(h, control);
                        }
                        if self.state.screen == Screen::Sound
                            && let Some(ButtonId::SoundSlider(category)) = self.focused
                        {
                            let (_, h) = self.logical_size();
                            self.sound_ui.ensure_visible(h, category);
                        }
                        self.video_ui.keyboard_adjust = matches!(
                            self.focused,
                            Some(
                                ButtonId::VideoFps
                                    | ButtonId::VideoBrightness
                                    | ButtonId::VideoBlur
                                    | ButtonId::VideoDistance
                                    | ButtonId::VideoSimulationDistance
                                    | ButtonId::VideoBlend
                                    | ButtonId::VideoWeather
                            )
                        );
                        self.fov_ui.keyboard_adjust = self.focused == Some(ButtonId::OptionsFov);
                        self.sprint_window_ui.keyboard_adjust =
                            self.focused == Some(ButtonId::SprintWindow);
                        self.mouse_ui.keyboard_adjust = self.focused.is_some_and(|id| {
                            matches!(
                                id.mouse_control(),
                                Some(MouseControl::Sensitivity | MouseControl::WheelSensitivity)
                            )
                        });
                        self.accessibility_ui.keyboard_adjust = matches!(
                            self.focused,
                            Some(
                                ButtonId::GlintSpeed
                                    | ButtonId::FovEffectScale
                                    | ButtonId::DamageTilt
                                    | ButtonId::GlintStrength
                                    | ButtonId::PanoramaSpeed
                                    | ButtonId::MenuBlur
                            )
                        );
                        self.sound_ui.keyboard_adjust =
                            matches!(self.focused, Some(ButtonId::SoundSlider(_)));
                    }
                } else if code == Some(KeyCode::Backspace) {
                    if let Some(field) = self.field() {
                        field.pop();
                    }
                } else if code == Some(KeyCode::Space)
                    && matches!(
                        self.state.screen,
                        Screen::CreateWorld | Screen::GameRules | Screen::Packs
                    )
                    && self.creation_field().is_some()
                {
                    if let Some(field) = self.creation_field() {
                        field.insert_limited(" ", 32);
                    }
                } else if matches!(
                    code,
                    Some(KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space)
                ) {
                    if let Some(id) = self.focused
                        && self.buttons().iter().any(|b| b.id == id && b.active)
                    {
                        if id == ButtonId::SprintWindow {
                            self.sprint_window_ui.keyboard_adjust =
                                !self.sprint_window_ui.keyboard_adjust;
                        } else if matches!(
                            id,
                            ButtonId::MouseSensitivity | ButtonId::MouseWheelSensitivity
                        ) {
                            self.mouse_ui.keyboard_adjust = !self.mouse_ui.keyboard_adjust;
                        } else if matches!(id, ButtonId::SoundSlider(_)) {
                            self.sound_ui.keyboard_adjust = !self.sound_ui.keyboard_adjust;
                        } else if id == ButtonId::OptionsFov {
                            self.fov_ui.keyboard_adjust = !self.fov_ui.keyboard_adjust;
                        } else if matches!(
                            id,
                            ButtonId::VideoFps
                                | ButtonId::VideoBrightness
                                | ButtonId::VideoBlur
                                | ButtonId::VideoDistance
                                | ButtonId::VideoSimulationDistance
                                | ButtonId::VideoBlend
                                | ButtonId::VideoWeather
                        ) {
                            self.video_ui.keyboard_adjust = !self.video_ui.keyboard_adjust;
                        } else if matches!(
                            id,
                            ButtonId::GlintSpeed
                                | ButtonId::FovEffectScale
                                | ButtonId::DamageTilt
                                | ButtonId::GlintStrength
                                | ButtonId::PanoramaSpeed
                                | ButtonId::MenuBlur
                        ) {
                            self.accessibility_ui.keyboard_adjust =
                                !self.accessibility_ui.keyboard_adjust;
                        } else {
                            self.play_button_sound();
                            self.do_button(id, event_loop);
                        }
                    } else if self.state.screen == Screen::Worlds
                        && self.state.world_load.is_none()
                        && self.state.chosen_world().is_some()
                    {
                        self.do_button(ButtonId::PlayWorld, event_loop);
                    }
                } else if let Some(text) = event.text {
                    if let Some(field) = self.creation_field() {
                        field.insert_limited(&text, 32);
                    } else if let Some(field) = self.field() {
                        for c in text.chars().filter(|c| !c.is_control()) {
                            if field.len() < 100 {
                                field.push(c);
                            }
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                #[cfg(any(debug_assertions, test))]
                let frame_start = Instant::now();
                let result = self.redraw();
                #[cfg(any(debug_assertions, test))]
                if self.state.assets.is_some()
                    && !self.occluded
                    && self.size.0 > 0
                    && self.size.1 > 0
                    && let Some(timings) = &mut self.frame_timings
                {
                    timings.record(
                        self.state.screen,
                        frame_start,
                        frame_start.elapsed(),
                        self.refresh_interval,
                        self.size,
                        self.gpu.is_some(),
                    );
                }
                if let Err(error) = result {
                    if self.gpu.is_some() {
                        match self.use_software_renderer() {
                            Ok(()) => {
                                self.state.error = Some(format!(
                                    "Graphics device unavailable; using software rendering: {error:#}"
                                ));
                                self.invalidate();
                            }
                            Err(fallback) => self.fail(
                                event_loop,
                                fallback.context(format!("Menu GPU failed: {error:#}")),
                            ),
                        }
                    } else {
                        self.fail(event_loop, error);
                    }
                }
            }
            _ => {}
        }
        if self.state.screen == Screen::GameRules {
            let (_, h) = self.logical_size();
            if let Some(ui) = &mut self.game_rules_ui {
                match rules_edit {
                    Some(ButtonId::GameRuleSearch) => ui.changed_search(h),
                    Some(ButtonId::GameRule(index)) if ui.is_integer(index) => {
                        ui.changed_integer(index)
                    }
                    _ => {}
                }
            }
        }
        if self.state.screen == Screen::Packs
            && self.state.pack_filter_query != self.state.pack_search.value()
        {
            self.state.rebuild_pack_rows();
            self.pack_focus = None;
            request_redraw = true;
        }
        if self.state.screen == Screen::Packs {
            self.clamp_pack_scrolls();
        }
        if request_redraw {
            if hover_only {
                self.invalidate_overlay();
            } else {
                self.invalidate();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.screen == Screen::Video {
            self.state.video_dirty |=
                self.video_ui
                    .apply_pending_distance(&mut self.state.video, Instant::now(), false);
        }
        // An already requested close must win over a concurrently completed load.
        if self.action.is_some() {
            return;
        }
        if let Some(screenshots) = &self.screenshots {
            screenshots.collect();
        }
        if let (Some(gpu), Some(window)) = (&self.gpu, &self.window) {
            gpu.service_surfaces(window);
        }
        if let Some(error) = self.gpu.as_ref().and_then(MenuGpuWorker::take_error) {
            match self.use_software_renderer() {
                Ok(()) => {
                    self.state.error = Some(format!(
                        "Graphics device unavailable; using software rendering: {error:#}"
                    ));
                    self.invalidate();
                }
                Err(fallback) => {
                    self.fail(
                        event_loop,
                        fallback.context(format!("Menu GPU failed: {error:#}")),
                    );
                    return;
                }
            }
        }
        self.receive_dialog();
        let scan_packs = self.state.screen == Screen::Packs
            && self.state.pack_kind == PackKind::Resource
            && self.state.asset_load.is_none()
            && !self.occluded;
        let now = Instant::now();
        if scan_packs && now >= self.next_pack_scan && self.state.pack_load.is_none() {
            self.state.refresh_packs();
            self.next_pack_scan = now + Duration::from_secs(1);
        }
        let old_unicode = self.state.video.force_unicode_font;
        let icons_changed = self
            .state
            .pack_icons
            .as_mut()
            .is_some_and(crate::pack_icon::PackIcons::poll);
        if icons_changed
            && !crate::pack_search::PackQuery::new(self.state.pack_search.value()).is_blank()
        {
            self.state.rebuild_pack_rows();
        }
        if self.state.poll_asset_load()
            | self.state.poll_world_load()
            | self.state.poll_pack_load()
            | self.state.poll_creation_pack_load(self.modifiers.alt_key())
            | icons_changed
        {
            if self.state.screen == Screen::Packs {
                self.clamp_pack_scrolls();
            }
            if old_unicode != self.state.video.force_unicode_font {
                self.update_gui_scale();
            }
            self.invalidate();
        }
        if self.state.screen == Screen::CreateWorld
            && let Some(worker) = &mut self.state.creation_folder
        {
            worker.request(self.state.creation.name.value());
            if worker.poll() {
                self.invalidate();
            }
        }
        self.poll_launch(event_loop);
        self.poll_recovery();
        if self.action.is_some() {
            return;
        }
        self.update_caret(Instant::now());
        if self.animation_active() {
            let now = Instant::now();
            let fps = self.inactivity.limit(
                now,
                self.state.video.inactivity_fps_limit,
                self.state.video.max_fps,
                true,
                false,
            );
            let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
            if now >= self.next_frame {
                self.next_frame =
                    crate::frame_pacer::advance_frame_deadline(self.next_frame, now, interval);
                if let Some(window) = &self.window {
                    self.software_frame_due = true;
                    window.request_redraw();
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
        } else if self.dialog.is_some()
            || self.state.asset_load.is_some()
            || self.state.world_load.is_some()
            || self.state.pack_load.is_some()
            || self.state.creation_pack_load.is_some()
            || self
                .state
                .pack_icons
                .as_ref()
                .is_some_and(crate::pack_icon::PackIcons::pending)
            || self
                .state
                .creation_folder
                .as_ref()
                .is_some_and(|worker| worker.pending())
            || self.pending_launch.is_some()
            || self.pending_recovery.is_some()
        {
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(50),
            ));
        } else if scan_packs {
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_pack_scan));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

impl Drop for Menu<'_> {
    fn drop(&mut self) {
        self.state.panorama_seconds = self.panorama.seconds;
        if let Some(screenshots) = &self.screenshots {
            for _ in self.screenshot_requests.drain(..) {
                screenshots
                    .sender()
                    .report_error(anyhow::anyhow!("menu closed before taking screenshot"));
            }
        }
        // A detached renderer can retain the window until a stalled driver
        // returns; hide it before entering another screen or quitting.
        if let Some(window) = &self.window {
            window.set_visible(false);
        }
    }
}

// Java 26.3's FramerateLimitTracker caps a screen outside a world at 60 FPS.
#[cfg(any(debug_assertions, test))]
pub(crate) const MENU_FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);

#[cfg(test)]
fn expand_canvas(canvas: &Canvas, destination: &mut [u32], width: u32, scale: u32) {
    let source_width = canvas.width as usize;
    let source_height = canvas.height as usize;
    for (y, row) in destination.chunks_mut(width as usize).enumerate() {
        let source_y = (y / scale as usize).min(source_height - 1);
        let source = &canvas.pixels[source_y * source_width..(source_y + 1) * source_width];
        for (x, pixels) in row.chunks_mut(scale as usize).enumerate() {
            pixels.fill(source[x.min(source_width - 1)] & 0x00ff_ffff);
        }
    }
}

#[cfg(test)]
pub(crate) fn gui_scale(width: u32, height: u32) -> u32 {
    gui_scale_for(width, height, 0)
}

pub(crate) fn gui_scale_for(width: u32, height: u32, requested: u32) -> u32 {
    let mut scale = 1;
    while scale != requested && width / (scale + 1) >= 320 && height / (scale + 1) >= 240 {
        scale += 1;
    }
    scale
}

pub(crate) fn gui_scale_for_font(width: u32, height: u32, requested: u32, unicode: bool) -> u32 {
    let scale = gui_scale_for(width, height, requested);
    if unicode && scale % 2 != 0 {
        scale + 1
    } else {
        scale
    }
}

pub(crate) fn next_gui_scale(width: u32, height: u32, current: u32) -> u32 {
    if current >= gui_scale_for(width, height, 0) {
        0
    } else {
        current + 1
    }
}

pub(crate) fn gui_size(size: (u32, u32), scale: u32) -> (u32, u32) {
    debug_assert!(scale > 0);
    (size.0.div_ceil(scale).max(1), size.1.div_ceil(scale).max(1))
}

pub(crate) fn gui_cursor(size: (u32, u32), scale: u32, cursor: (f64, f64)) -> (i32, i32) {
    if size.0 == 0 || size.1 == 0 || scale == 0 {
        return (-1, -1);
    }
    let logical = gui_size(size, scale);
    (
        (cursor.0 * f64::from(logical.0) / f64::from(size.0)) as i32,
        (cursor.1 * f64::from(logical.1) / f64::from(size.1)) as i32,
    )
}

fn logical_cursor(
    screen: (i32, i32),
    origin: (i32, i32),
    size: (u32, u32),
    scale: u32,
) -> Option<(i32, i32)> {
    let x = i64::from(screen.0) - i64::from(origin.0);
    let y = i64::from(screen.1) - i64::from(origin.1);
    if scale == 0 || x < 0 || y < 0 || x >= i64::from(size.0) || y >= i64::from(size.1) {
        return None;
    }
    Some(gui_cursor(size, scale, (x as f64, y as f64)))
}

#[cfg(windows)]
fn current_window_cursor(
    window: &Window,
    size: (u32, u32),
    scale: u32,
) -> Option<((i32, i32), (f64, f64))> {
    use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return None;
    }
    let origin = window.inner_position().ok()?;
    let logical = logical_cursor((point.x, point.y), (origin.x, origin.y), size, scale)?;
    Some((
        logical,
        (
            f64::from(point.x) - f64::from(origin.x),
            f64::from(point.y) - f64::from(origin.y),
        ),
    ))
}

#[cfg(not(windows))]
fn current_window_cursor(
    _window: &Window,
    _size: (u32, u32),
    _scale: u32,
) -> Option<((i32, i32), (f64, f64))> {
    None
}

fn monitor_frame_interval(window: &Window) -> Duration {
    let refresh = window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|rate| (1000..=1_000_000).contains(rate))
        .unwrap_or(60_000);
    Duration::from_nanos(1_000_000_000_000 / u64::from(refresh))
}

fn clip_text(canvas: &Canvas, assets: Option<&MenuAssets>, text: &str, width: i32) -> String {
    if canvas.text_width(assets, text) <= width {
        return text.to_owned();
    }
    let mut result = String::new();
    for ch in text.chars() {
        let mut next = result.clone();
        next.push(ch);
        if canvas.text_width(assets, &format!("{next}...")) > width {
            break;
        }
        result = next;
    }
    result.push_str("...");
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackIconAction {
    Select,
    Unselect,
    MoveUp,
    MoveDown,
}

#[derive(Clone, Copy)]
enum PackControls {
    Available,
    Selected {
        can_move_up: bool,
        can_move_down: bool,
    },
    Fixed,
}

fn pack_row_rect(width: i32, row: usize, available: bool) -> Rect {
    Rect {
        x: width / 2 + if available { -213 } else { 17 },
        y: 66 + row as i32 * 36,
        w: 196,
        h: 34,
    }
}

fn pack_icon_rect(row: Rect) -> Rect {
    Rect {
        x: row.x + 1,
        y: row.y + 1,
        w: 32,
        h: 32,
    }
}

fn pack_icon_action(
    controls: PackControls,
    icon: Rect,
    cursor: (i32, i32),
) -> Option<PackIconAction> {
    if !icon.contains(cursor.0, cursor.1) {
        return None;
    }
    let x = cursor.0 - icon.x;
    let y = cursor.1 - icon.y;
    match controls {
        PackControls::Available => Some(PackIconAction::Select),
        PackControls::Selected { .. } if x < 16 => Some(PackIconAction::Unselect),
        PackControls::Selected {
            can_move_up: true, ..
        } if y < 16 => Some(PackIconAction::MoveUp),
        PackControls::Selected {
            can_move_down: true,
            ..
        } if y >= 16 => Some(PackIconAction::MoveDown),
        PackControls::Selected { .. } | PackControls::Fixed => None,
    }
}

fn draw_pack_row(
    canvas: &mut Canvas,
    assets: Option<&MenuAssets>,
    rect: Rect,
    name: &str,
    description: Option<&[crate::text_component::Span]>,
    pack_icon: Option<&image::RgbaImage>,
    selected: bool,
    focused: bool,
    cursor: (i32, i32),
    controls: PackControls,
) {
    let hovered = rect.contains(cursor.0, cursor.1);
    if selected || focused || hovered {
        canvas.fill(rect, [100, 100, 100, 255]);
    }
    if let Some(assets) = assets {
        let icon = pack_icon_rect(rect);
        canvas.image(pack_icon.unwrap_or(&assets.unknown_pack), icon);
        if (hovered || focused) && !matches!(controls, PackControls::Fixed) {
            canvas.fill(icon, [144, 144, 144, 160]);
            let action = pack_icon_action(controls, icon, cursor);
            match controls {
                PackControls::Available => canvas.image(
                    if action == Some(PackIconAction::Select) {
                        &assets.select_pack_highlighted
                    } else {
                        &assets.select_pack
                    },
                    icon,
                ),
                PackControls::Selected {
                    can_move_up,
                    can_move_down,
                } => {
                    canvas.image(
                        if action == Some(PackIconAction::Unselect) {
                            &assets.unselect_pack_highlighted
                        } else {
                            &assets.unselect_pack
                        },
                        icon,
                    );
                    if can_move_up {
                        canvas.image(
                            if action == Some(PackIconAction::MoveUp) {
                                &assets.move_pack_up_highlighted
                            } else {
                                &assets.move_pack_up
                            },
                            icon,
                        );
                    }
                    if can_move_down {
                        canvas.image(
                            if action == Some(PackIconAction::MoveDown) {
                                &assets.move_pack_down_highlighted
                            } else {
                                &assets.move_pack_down
                            },
                            icon,
                        );
                    }
                }
                PackControls::Fixed => {}
            }
        }
    }
    canvas.text(
        assets,
        rect.x + 35,
        rect.y + 2,
        &clip_text(canvas, assets, name, rect.w - 38),
        [255, 255, 255],
    );
    if let Some(description) = description {
        for (line, spans) in pack_description_lines(canvas, assets, description, rect.w - 38)
            .into_iter()
            .enumerate()
        {
            canvas.component_shadow_alpha(
                assets,
                rect.x + 35,
                rect.y + 13 + line as i32 * 9,
                &spans,
                255,
            );
        }
    }
}

/// Preserve component styling while fitting at most two description lines.
fn pack_description_lines(
    canvas: &Canvas,
    assets: Option<&MenuAssets>,
    spans: &[crate::text_component::Span],
    max_width: i32,
) -> Vec<Vec<crate::text_component::Span>> {
    use crate::text_component::{Span, Style};
    use std::collections::VecDeque;

    fn convert(chars: &[(char, Style)]) -> Vec<Span> {
        let mut result: Vec<Span> = Vec::new();
        for &(ch, style) in chars {
            if let Some(last) = result.last_mut().filter(|last| last.style == style) {
                last.text.push(ch);
            } else {
                result.push(Span {
                    text: ch.to_string(),
                    style,
                });
            }
        }
        result
    }
    let mut lines = Vec::new();
    let mut current: Vec<(char, Style)> = Vec::new();
    let mut remaining = VecDeque::new();
    let mut input = spans
        .iter()
        .flat_map(|span| span.text.chars().map(move |ch| (ch, span.style)));
    let mut width = 0;
    let mut had_nonzero_width = false;
    let mut last_space = None;
    let mut ended_with_newline = false;
    let max_width = i64::from(max_width.max(1));
    while let Some((ch, style)) = remaining.pop_front().or_else(|| input.next()) {
        ended_with_newline = false;
        if ch == '\n' {
            lines.push(convert(&current));
            if lines.len() == 2 {
                return lines;
            }
            current.clear();
            width = 0;
            had_nonzero_width = false;
            last_space = None;
            ended_with_newline = true;
            continue;
        }
        if ch == ' ' {
            last_space = Some(current.len());
        }
        let mut encoded = [0; 4];
        let glyph_width = i64::from(
            canvas.text_width(assets, ch.encode_utf8(&mut encoded)) + i32::from(style.bold),
        );
        if had_nonzero_width && width + glyph_width > max_width {
            if let Some(index) = last_space {
                if index < current.len() {
                    remaining.push_front((ch, style));
                    let tail = current.split_off(index + 1);
                    current.pop();
                    for item in tail.into_iter().rev() {
                        remaining.push_front(item);
                    }
                }
            } else {
                remaining.push_front((ch, style));
            }
            lines.push(convert(&current));
            if lines.len() == 2 {
                return lines;
            }
            current.clear();
            width = 0;
            had_nonzero_width = false;
            last_space = None;
            continue;
        }
        current.push((ch, style));
        width += glyph_width;
        had_nonzero_width |= glyph_width != 0;
    }
    if !current.is_empty() || ended_with_newline {
        lines.push(convert(&current));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_caret_invalidates_overlay_only_when_visibility_or_focus_changes() {
        let mut state = State::new(PathBuf::new(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::CreateWorld;
        let mut menu = Menu::new(&mut state);
        menu.focused = Some(ButtonId::CreationName);
        let start = Instant::now();

        let initial = menu.update_caret(start);
        assert_eq!(initial, Some((ButtonId::CreationName, true)));
        assert!(menu.overlay_dirty);
        menu.caret_rendered = initial;
        menu.overlay_dirty = false;
        assert_eq!(
            menu.update_caret(start + Duration::from_millis(299)),
            initial
        );
        assert!(!menu.overlay_dirty);

        let hidden = menu.update_caret(start + Duration::from_millis(300));
        assert_eq!(hidden, Some((ButtonId::CreationName, false)));
        assert!(menu.overlay_dirty);
        menu.caret_rendered = hidden;
        menu.overlay_dirty = false;
        assert_eq!(
            menu.update_caret(start + Duration::from_millis(599)),
            hidden
        );
        assert!(!menu.overlay_dirty);
        assert_eq!(
            menu.update_caret(start + Duration::from_millis(600)),
            initial
        );
        assert!(menu.overlay_dirty);

        menu.state.creation_tab = CreationTab::World;
        menu.focused = Some(ButtonId::CreationSeed);
        let seed = menu.update_caret(start + Duration::from_millis(750));
        assert_eq!(seed, Some((ButtonId::CreationSeed, true)));
        menu.caret_rendered = seed;
        menu.overlay_dirty = false;
        menu.state.creation.seed.set_preedit("한".into());
        assert_eq!(
            menu.update_caret(start + Duration::from_millis(751)),
            Some((ButtonId::CreationSeed, false))
        );
        assert!(menu.overlay_dirty);
        menu.caret_rendered = Some((ButtonId::CreationSeed, false));
        menu.overlay_dirty = false;
        menu.focused = None;
        assert_eq!(menu.update_caret(start + Duration::from_millis(752)), None);
        assert!(menu.overlay_dirty);
    }

    #[test]
    fn software_scene_identity_does_not_keep_assets_alive() {
        let original = Arc::new(42);
        let identity = Arc::downgrade(&original);
        let replacement = Arc::new(42);
        assert!(same_asset_identity(Some(&identity), Some(&original)));
        assert!(!same_asset_identity(Some(&identity), Some(&replacement)));
        assert!(same_asset_identity::<i32>(None, None));
        assert!(!same_asset_identity(Some(&identity), None));
        drop(original);
        assert!(identity.upgrade().is_none());
        assert!(!same_asset_identity(Some(&identity), Some(&replacement)));
    }

    #[test]
    fn abandoned_background_results_are_dropped_off_the_menu_thread() {
        struct DropProbe(mpsc::Sender<std::thread::ThreadId>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        let menu_thread = std::thread::current().id();
        let (dropped, observe) = mpsc::channel();
        let (sender, receiver) = mpsc::channel();
        let pending = BackgroundResult::new(receiver);
        sender
            .send(DropProbe(dropped.clone()))
            .unwrap_or_else(|_| panic!("receiver closed"));
        drop(pending);
        assert_ne!(
            observe.recv_timeout(Duration::from_secs(5)).unwrap(),
            menu_thread
        );

        let (sender, receiver) = mpsc::channel();
        let pending = BackgroundResult::new(receiver);
        drop(pending);
        std::thread::spawn(move || {
            let _ = sender.send(DropProbe(dropped));
        })
        .join()
        .unwrap();
        assert_ne!(
            observe.recv_timeout(Duration::from_secs(5)).unwrap(),
            menu_thread
        );
    }

    #[test]
    fn received_background_result_stays_owned_by_caller() {
        let (sender, receiver) = mpsc::channel();
        let pending = BackgroundResult::new(receiver);
        assert!(matches!(pending.try_recv(), Err(mpsc::TryRecvError::Empty)));
        sender.send(42).unwrap();
        assert_eq!(pending.try_recv().unwrap(), 42);
        drop(pending);
    }

    #[test]
    fn create_world_tabs_expose_settings_but_keep_creation_unavailable() {
        let mut state = State::new(PathBuf::new(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::CreateWorld;
        let mut menu = Menu::new(&mut state);
        menu.size = (800, 600);
        let game = menu.buttons();
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationName && b.active)
        );
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationConfirm && !b.active)
        );
        menu.state.creation.mode = crate::world_creation::GameMode::Hardcore;
        let game = menu.buttons();
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationDifficulty && !b.active)
        );
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationCommands && !b.active)
        );
        menu.state.creation_tab = CreationTab::World;
        let world = menu.buttons();
        assert!(
            world
                .iter()
                .any(|b| b.id == ButtonId::CreationSeed && b.active)
        );
        assert!(
            world
                .iter()
                .any(|b| b.id == ButtonId::CreationBonusChest && !b.active)
        );
        assert!(!world.iter().any(|b| b.id == ButtonId::CreationName));
        menu.state.creation_tab = CreationTab::More;
        assert!(
            menu.buttons()
                .iter()
                .any(|b| b.id == ButtonId::CreationGameRules && b.active)
        );
        assert!(
            menu.buttons()
                .iter()
                .any(|b| b.id == ButtonId::CreationDataPacks && b.active)
        );
        assert!(
            !menu
                .buttons()
                .iter()
                .any(|b| b.id == ButtonId::CreationSeed)
        );
        menu.state.creation.preset =
            native_resources::packs::ResourceId::parse("minecraft:debug_all_block_states").unwrap();
        menu.state.creation_tab = CreationTab::Game;
        let game = menu.buttons();
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationMode && !b.active)
        );
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationDifficulty && b.active)
        );
        assert!(
            game.iter()
                .any(|b| b.id == ButtonId::CreationCommands && !b.active)
        );
        menu.state.creation_tab = CreationTab::World;
        let world = menu.buttons();
        assert!(
            world
                .iter()
                .any(|b| b.id == ButtonId::CreationStructures && !b.active)
        );
        assert!(
            world
                .iter()
                .any(|b| b.id == ButtonId::CreationBonusChest && !b.active)
        );
    }

    #[test]
    fn game_rule_editor_commits_valid_changes_and_cancel_discards_them() {
        use native_persistence::game_rules::{RULES, RuleValue};
        let mut state = State::new(PathBuf::new(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::CreateWorld;
        state.creation_tab = CreationTab::More;
        let mut menu = Menu::new(&mut state);
        menu.size = (800, 600);
        menu.open_game_rules();
        assert_eq!(menu.state.screen, Screen::GameRules);
        assert_eq!(menu.focused, Some(ButtonId::GameRuleSearch));
        assert!(
            menu.buttons()
                .iter()
                .any(|b| b.id == ButtonId::GameRuleDone && b.active)
        );
        let keep = RULES
            .iter()
            .position(|rule| rule.name == "keep_inventory")
            .unwrap();
        menu.game_rules_ui.as_mut().unwrap().toggle(keep);
        assert_eq!(
            menu.state.creation.game_rules.value("keep_inventory"),
            Some(RuleValue::Boolean(false))
        );
        menu.cancel_game_rules();
        assert_eq!(
            menu.state.creation.game_rules.value("keep_inventory"),
            Some(RuleValue::Boolean(false))
        );
        menu.open_game_rules();
        menu.game_rules_ui.as_mut().unwrap().toggle(keep);
        let snow = RULES
            .iter()
            .position(|rule| rule.name == "max_snow_accumulation_height")
            .unwrap();
        let ui = menu.game_rules_ui.as_mut().unwrap();
        let input = ui.input_mut(snow).unwrap();
        input.key(KeyCode::KeyA, true, false);
        input.insert("9");
        ui.changed_integer(snow);
        assert!(
            !menu
                .buttons()
                .iter()
                .find(|b| b.id == ButtonId::GameRuleDone)
                .unwrap()
                .active
        );
        assert!(!menu.accept_game_rules());
        let ui = menu.game_rules_ui.as_mut().unwrap();
        let input = ui.input_mut(snow).unwrap();
        input.key(KeyCode::KeyA, true, false);
        input.insert("8");
        ui.changed_integer(snow);
        assert!(menu.accept_game_rules());
        assert_eq!(menu.state.screen, Screen::CreateWorld);
        assert_eq!(
            menu.state.creation.game_rules.value("keep_inventory"),
            Some(RuleValue::Boolean(true))
        );
        let frozen = menu.state.creation.freeze(PathBuf::new(), None);
        assert_eq!(
            frozen
                .level
                .game_rules
                .value("max_snow_accumulation_height"),
            Some(RuleValue::Integer(8))
        );
        assert!(frozen.validate().is_ok());
    }

    #[test]
    #[ignore = "requires installed Minecraft Java Edition 26.3 assets"]
    fn world_type_control_uses_installed_preset_labels_and_choices() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let presets = assets.world_presets.as_ref().unwrap().clone();
        let mut state = State::new(PathBuf::new(), Vec::new());
        state.asset_load = None;
        state.assets = Some(Arc::clone(&assets));
        state.screen = Screen::CreateWorld;
        state.creation_tab = CreationTab::World;
        state.creation.align_preset_index(&presets, false);
        let mut menu = Menu::new(&mut state);
        menu.size = (800, 600);
        for id in [
            "flat",
            "large_biomes",
            "amplified",
            "single_biome_surface",
            "normal",
        ] {
            menu.state.creation.cycle_preset(&presets, false, false);
            let buttons = menu.buttons();
            let button = buttons
                .iter()
                .find(|button| button.id == ButtonId::CreationPreset)
                .unwrap();
            assert!(button.active);
            let key = format!("generator.minecraft.{id}");
            assert!(
                button.label.contains(assets.translate(&key, id)),
                "{}",
                button.label
            );
            assert_eq!(menu.state.creation.preset.path, id);
        }
        menu.state.creation.cycle_preset(&presets, true, true);
        assert!(menu.state.creation.is_debug());
        assert!(
            menu.buttons()
                .iter()
                .any(|button| button.id == ButtonId::CreationStructures && !button.active)
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires the local Minecraft 26.3 assets and a Windows GPU window"]
    fn screenshots_capture_gpu_title_and_software_options() {
        if !crate::window_test::isolated(
            "menu::tests::screenshots_capture_gpu_title_and_software_options",
        ) {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Harness<'a> {
            menu: Menu<'a>,
            start: Instant,
            stage: u8,
            files: Vec<PathBuf>,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.about_to_wait(event_loop);
                assert!(self.menu.error.is_none(), "{:?}", self.menu.error);
                assert!(
                    self.start.elapsed() < Duration::from_secs(45),
                    "menu screenshot timed out, stage {}",
                    self.stage
                );
                if self.stage == 0
                    && self
                        .menu
                        .gpu
                        .as_ref()
                        .is_some_and(|gpu| gpu.completed_frames() > 0)
                {
                    self.menu.request_screenshot();
                    self.menu.invalidate();
                    self.stage = 1;
                }
                let directory = self.menu.state.minecraft_dir.join("screenshots");
                let mut files = std::fs::read_dir(directory)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| image::open(path).is_ok())
                    .collect::<Vec<_>>();
                files.sort();
                if self.stage == 1 && !files.is_empty() {
                    self.files = files;
                    self.menu.use_software_renderer().unwrap();
                    self.menu.state.screen = Screen::Options;
                    self.menu.request_screenshot();
                    self.menu.invalidate();
                    self.stage = 2;
                } else if self.stage == 2 && files.len() >= 2 {
                    assert!(self.menu.software_presented.is_some());
                    self.files = files;
                    event_loop.exit();
                }
                if self.stage != 2 || self.files.len() < 2 {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(20),
                    ));
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let mut state = State::new(game.clone(), Vec::new());
        state.asset_load = None;
        state.minecraft_dir = temporary.path().to_owned();
        state.assets = Some(Arc::new(MenuAssets::load(&game, &[]).unwrap()));
        state.screen = Screen::Title;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            start: Instant::now(),
            stage: 0,
            files: Vec::new(),
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert_eq!(harness.files.len(), 2);
        let size = harness.menu.window.as_ref().unwrap().inner_size();
        for path in &harness.files {
            let image = image::open(path).unwrap().to_rgba8();
            assert_eq!(image.dimensions(), (size.width, size.height));
            assert!(image.pixels().all(|pixel| pixel[3] == 255));
            assert!(image.pixels().any(|pixel| pixel != image.get_pixel(0, 0)));
        }
        let captures = harness.menu.screenshots.as_ref().unwrap().clone();
        let assets = harness.menu.state.assets.as_ref().unwrap().clone();
        drop(harness);
        let mut game_ui = crate::game_ui::GameUi::new(assets);
        let deadline = Instant::now() + Duration::from_secs(10);
        while game_ui.last_system_message().is_none() {
            crate::deliver_menu_screenshots(Some(&mut game_ui), Some(&captures), 0);
            assert!(
                Instant::now() < deadline,
                "menu capture result was lost on transition"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(game_ui.last_system_message(), Some(native_session::SystemMessageKind::ScreenshotSaved(path)) if path.is_file())
        );
    }

    #[test]
    fn fallback_cursor_uses_client_coordinates_and_gui_scale() {
        assert_eq!(
            logical_cursor((-1270, 110), (-1280, 100), (1280, 720), 3),
            Some((3, 3))
        );
        assert_eq!(
            logical_cursor((-1, 819), (-1280, 100), (1280, 720), 3),
            Some((426, 239))
        );
        assert_eq!(
            logical_cursor((-1281, 100), (-1280, 100), (1280, 720), 3),
            None
        );
        assert_eq!(logical_cursor((0, 100), (-1280, 100), (1280, 720), 3), None);
        assert_eq!(
            logical_cursor((-1280, 100), (-1280, 100), (1280, 720), 0),
            None
        );
    }

    #[test]
    fn locked_world_errors_are_distinguished_from_other_io_failures() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = State::new(temp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        let menu = Menu::new(&mut state);
        let locked =
            anyhow::Error::new(native_persistence::save::WorldInUse).context("OS lock failure");
        assert_eq!(menu.world_error_text(&locked), "World is already in use.");
        assert!(
            menu.world_error_text(&anyhow::anyhow!("permission denied"))
                .contains("permission denied")
        );
    }

    #[cfg(windows)]
    #[test]
    fn failed_recovery_returns_to_confirmation_without_altering_pending_record() {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/recovery-menu-tests");
        std::fs::create_dir_all(&parent).unwrap();
        let world = tempfile::Builder::new()
            .prefix("world-")
            .tempdir_in(parent)
            .unwrap();
        let marker = world.path().join(".minecraft-native-pending");
        std::fs::write(&marker, b"transaction-missing").unwrap();
        let mut state = State::new(world.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::RecoverWorld;
        let mut menu = Menu::new(&mut state);
        menu.size = (1280, 720);
        menu.scale = gui_scale(1280, 720);
        menu.recovery_world = Some(world.path().to_path_buf());
        let buttons = menu.buttons();
        assert_eq!(
            buttons.iter().map(|b| b.id).collect::<Vec<_>>(),
            vec![ButtonId::RecoverWorld, ButtonId::Done]
        );
        assert!(buttons.iter().all(|b| b.active));
        menu.begin_recovery().unwrap();
        assert_eq!(menu.state.screen, Screen::RecoveringWorld);
        assert!(menu.buttons().is_empty());
        let deadline = Instant::now() + Duration::from_secs(3);
        while menu.pending_recovery.is_some() && Instant::now() < deadline {
            menu.poll_recovery();
            std::thread::yield_now();
        }
        assert!(
            menu.pending_recovery.is_none(),
            "background recovery timed out"
        );
        assert_eq!(menu.state.screen, Screen::RecoverWorld);
        assert!(menu.state.error.is_some());
        assert_eq!(menu.focused, Some(ButtonId::Done));
        assert_eq!(std::fs::read(marker).unwrap(), b"transaction-missing");
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 assets and a Windows GPU window"]
    fn options_render_while_blur_pipelines_are_compiling() {
        if !crate::window_test::isolated(
            "menu::tests::options_render_while_blur_pipelines_are_compiling",
        ) {
            return;
        }
        use crate::menu_renderer::{
            TEST_BLURRED_FRAMES, TEST_HOLD_BLUR_PIPELINES, TEST_PENDING_BLUR_FRAMES,
        };
        use std::sync::atomic::Ordering;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Gate;
        impl Drop for Gate {
            fn drop(&mut self) {
                TEST_HOLD_BLUR_PIPELINES.store(false, Ordering::Relaxed);
            }
        }
        struct Harness<'a> {
            menu: Menu<'a>,
            started: Instant,
            first_fallback: Option<Duration>,
            first_blur: Option<Duration>,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.started = Instant::now();
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.about_to_wait(event_loop);
                if TEST_PENDING_BLUR_FRAMES.load(Ordering::Relaxed) >= 3
                    && self.first_fallback.is_none()
                {
                    self.first_fallback = Some(self.started.elapsed());
                    TEST_HOLD_BLUR_PIPELINES.store(false, Ordering::Relaxed);
                }
                if TEST_BLURRED_FRAMES.load(Ordering::Relaxed) > 0 {
                    self.first_blur = Some(self.started.elapsed());
                    event_loop.exit();
                } else if self.started.elapsed() > Duration::from_secs(8) {
                    event_loop.exit();
                }
            }
        }
        let _gate = Gate;
        TEST_PENDING_BLUR_FRAMES.store(0, Ordering::Relaxed);
        TEST_BLURRED_FRAMES.store(0, Ordering::Relaxed);
        TEST_HOLD_BLUR_PIPELINES.store(true, Ordering::Relaxed);
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let mut state = State::new(game, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Options;
        state.video.menu_blur = 5;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            started: Instant::now(),
            first_fallback: None,
            first_blur: None,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.first_fallback.is_some(),
            "no frame was presented while blur was pending"
        );
        assert!(
            harness.first_blur.is_some(),
            "blur did not appear after compilation"
        );
        println!(
            "Options first three fallback frames: {:?}; first blurred frame: {:?}; CPU observations, not display scanout",
            harness.first_fallback, harness.first_blur
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "performance measurement requiring Minecraft 26.3 assets and a Windows GPU window"]
    fn measure_title_window_pacing() {
        if !crate::window_test::isolated("menu::tests::measure_title_window_pacing") {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Harness<'a> {
            menu: Menu<'a>,
            start: Instant,
            last: Option<Instant>,
            intervals: Vec<Duration>,
            first_rendered: Option<Duration>,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                if std::env::var_os("NATIVE_MENU_TEST_1080").is_some()
                    && let Some(window) = &self.menu.window
                {
                    let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(1920, 1080));
                }
                self.start = Instant::now();
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                if matches!(event, WindowEvent::RedrawRequested) {
                    let now = Instant::now();
                    if self.start.elapsed() >= Duration::from_secs(1)
                        && let Some(last) = self.last
                    {
                        self.intervals.push(now - last);
                    }
                    self.last = Some(now);
                }
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.about_to_wait(event_loop);
                if self.first_rendered.is_none()
                    && self
                        .menu
                        .gpu
                        .as_ref()
                        .is_some_and(|gpu| gpu.completed_frames() > 0)
                {
                    self.first_rendered = Some(self.start.elapsed());
                }
                let duration = if std::env::var_os("NATIVE_MENU_TEST_LONG").is_some() {
                    Duration::from_secs(14)
                } else {
                    Duration::from_secs(7)
                };
                if self.start.elapsed() >= duration {
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let mut state = State::new(game, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        if std::env::var_os("NATIVE_MENU_TEST_NO_VSYNC").is_some() {
            state.video.vsync = false;
        }
        state.screen = if std::env::var_os("NATIVE_MENU_TEST_OPTIONS").is_some() {
            Screen::Options
        } else {
            Screen::Title
        };
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            start: Instant::now(),
            last: None,
            intervals: Vec::new(),
            first_rendered: None,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        harness.intervals.sort_unstable();
        assert!(
            harness.intervals.len() > 100,
            "insufficient title frames: {}",
            harness.intervals.len()
        );
        if let Some(gpu) = &harness.menu.gpu {
            assert!(
                gpu.completed_frames() > 100,
                "GPU did not present enough frames"
            );
            assert!(
                harness.first_rendered.is_some(),
                "first GPU frame was not observed"
            );
        }
        let n = harness.intervals.len();
        println!(
            "Menu CPU redraw intervals: screen={:?}, gpu={}, completed={}, first-render-observed={:?}, vsync={}, refresh={:?}, count={n}, median={:?}, p95={:?}, p99={:?}, max={:?}; assets were preloaded and intervals exclude display scanout",
            harness.menu.state.screen,
            harness.menu.gpu.is_some(),
            harness
                .menu
                .gpu
                .as_ref()
                .map_or(0, MenuGpuWorker::completed_frames),
            harness.first_rendered,
            harness.menu.state.video.vsync,
            harness.menu.refresh_interval,
            harness.intervals[n / 2],
            harness.intervals[n * 95 / 100],
            harness.intervals[n * 99 / 100],
            harness.intervals[n - 1]
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows desktop; briefly opens a test window"]
    fn world_preparation_keeps_the_loading_window_responsive_and_reports_failure() {
        if !crate::window_test::isolated(
            "menu::tests::world_preparation_keeps_the_loading_window_responsive_and_reports_failure",
        ) {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Harness<'a> {
            menu: Menu<'a>,
            release: Option<mpsc::Sender<()>>,
            start: Instant,
            loading_cycles: usize,
            loading_redraws: usize,
            recovered: bool,
        }

        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.start = Instant::now();
            }

            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                if matches!(event, WindowEvent::RedrawRequested)
                    && self.menu.state.screen == Screen::Launching
                {
                    self.loading_redraws += 1;
                }
                self.menu.window_event(event_loop, id, event);
            }

            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                let elapsed = self.start.elapsed();
                if self.menu.state.screen == Screen::Launching && self.release.is_some() {
                    self.loading_cycles += 1;
                }
                if elapsed >= Duration::from_millis(300)
                    && let Some(release) = self.release.take()
                {
                    let _ = release.send(());
                }
                self.menu.about_to_wait(event_loop);
                if self.menu.state.screen == Screen::Worlds
                    && self.menu.state.error.as_deref() == Some("synthetic world load failure")
                {
                    self.recovered = true;
                    event_loop.exit();
                } else if elapsed >= Duration::from_secs(5) {
                    event_loop.exit();
                } else {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(15),
                    ));
                }
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let mut state = State::new(directory.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::Launching;
        let (release, gate) = mpsc::channel();
        let result = spawn_launch(move || {
            gate.recv_timeout(Duration::from_secs(3))
                .context("test gate timed out")?;
            Err(anyhow::anyhow!("synthetic world load failure"))
        })
        .unwrap();
        let mut menu = Menu::new(&mut state);
        menu.pending_launch = Some(PendingLaunch {
            result: BackgroundResult::new(result),
            return_screen: Screen::Worlds,
            world: None,
        });
        let mut harness = Harness {
            menu,
            release: Some(release),
            start: Instant::now(),
            loading_cycles: 0,
            loading_redraws: 0,
            recovered: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.recovered,
            "load failure should return to the world list"
        );
        assert!(
            harness.loading_cycles > 5,
            "event loop stopped during world loading"
        );
        assert!(harness.loading_redraws > 0, "loading window did not redraw");
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows desktop; briefly opens a test window"]
    fn gpu_initialization_failure_switches_to_software_without_blocking_the_window() {
        if !crate::window_test::isolated(
            "menu::tests::gpu_initialization_failure_switches_to_software_without_blocking_the_window",
        ) {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;
        struct Harness<'a> {
            menu: Menu<'a>,
            start: Instant,
            recovered: bool,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.start = Instant::now();
                let window = self.menu.window.as_ref().unwrap().clone();
                self.menu.gpu = Some(
                    MenuGpuWorker::new_with_initialization(window, true, || {
                        Err(anyhow::anyhow!("synthetic GPU initialization failure"))
                    })
                    .unwrap(),
                );
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.about_to_wait(event_loop);
                if self.menu.gpu.is_none()
                    && self.menu.surface.is_some()
                    && self
                        .menu
                        .state
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("synthetic GPU initialization failure"))
                {
                    self.recovered = true;
                    event_loop.exit();
                } else if self.start.elapsed() > Duration::from_secs(5) {
                    event_loop.exit();
                } else {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(15),
                    ));
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let mut state = State::new(directory.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::Missing;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            start: Instant::now(),
            recovered: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.recovered,
            "menu did not recover from GPU initialization failure: {:?}",
            harness.menu.state.error
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires installed 26.3 assets and a Windows desktop"]
    fn software_menu_presents_after_screen_change_and_resize() {
        if !crate::window_test::isolated(
            "menu::tests::software_menu_presents_after_screen_change_and_resize",
        ) {
            return;
        }
        use winit::{
            dpi::{PhysicalPosition, PhysicalSize},
            event::DeviceId,
            platform::windows::EventLoopBuilderExtWindows,
        };

        struct Harness<'a> {
            menu: Menu<'a>,
            start: Instant,
            resized: bool,
            presented: bool,
            pointer_started: Option<(Instant, usize)>,
            pointer_progress: bool,
            cycles: usize,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.menu.use_software_renderer().unwrap();
                self.menu.invalidate();
                self.start = Instant::now();
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.about_to_wait(event_loop);
                self.cycles += 1;
                if !self.resized && self.menu.software_presented.is_some() {
                    self.resized = true;
                    self.menu.state.screen = Screen::Options;
                    self.menu.invalidate();
                    let _ = self
                        .menu
                        .window
                        .as_ref()
                        .unwrap()
                        .request_inner_size(PhysicalSize::new(901, 601));
                }
                if self.resized
                    && self
                        .menu
                        .software_presented
                        .is_some_and(|(size, generation, count)| {
                            size == (901, 601)
                                && generation == self.menu.software_generation
                                && count >= 2
                        })
                {
                    self.presented = true;
                    if self.pointer_started.is_none() {
                        self.pointer_started =
                            Some((Instant::now(), self.menu.software_presented.unwrap().2));
                    }
                }
                if let Some((started, initial_frames)) = self.pointer_started {
                    let window = self.menu.window.as_ref().unwrap().id();
                    self.menu.window_event(
                        event_loop,
                        window,
                        WindowEvent::CursorMoved {
                            device_id: DeviceId::dummy(),
                            position: PhysicalPosition::new(
                                (self.cycles % 200) as f64 + 200.0,
                                300.0,
                            ),
                        },
                    );
                    if started.elapsed() >= Duration::from_millis(1200) {
                        self.pointer_progress =
                            self.menu.software_presented.unwrap().2 > initial_frames;
                        event_loop.exit();
                        return;
                    }
                }
                if self.start.elapsed() > Duration::from_secs(15) {
                    event_loop.exit();
                } else {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(
                        Instant::now() + Duration::from_millis(10),
                    ));
                }
            }
        }
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&directory, &[]).unwrap());
        let mut state = State::new(directory, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Title;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            start: Instant::now(),
            resized: false,
            presented: false,
            pointer_started: None,
            pointer_progress: false,
            cycles: 0,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(
            harness.presented,
            "software frame was not presented after resize; last={:?}",
            harness.menu.software_presented
        );
        assert!(
            harness.cycles > 5,
            "window loop did not continue while drawing"
        );
        assert!(
            harness.pointer_progress,
            "software frames stopped while pointer events continued"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 assets and a Windows GPU window"]
    fn demo_prepares_in_the_menu_then_opens_a_playable_window() {
        if !crate::window_test::isolated(
            "menu::tests::demo_prepares_in_the_menu_then_opens_a_playable_window",
        ) {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Harness<'a> {
            menu: Menu<'a>,
            started: Instant,
            loading_cycles: usize,
            timed_out: bool,
        }

        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.started = Instant::now();
                self.menu.begin_launch(LaunchRequest::Demo).unwrap();
                assert_eq!(self.menu.state.screen, Screen::Launching);
            }

            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }

            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                if self.menu.state.screen == Screen::Launching {
                    self.loading_cycles += 1;
                }
                self.menu.about_to_wait(event_loop);
                if self.started.elapsed() > Duration::from_secs(30) {
                    self.timed_out = true;
                    event_loop.exit();
                }
            }
        }

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let mut state = State::new(game, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Worlds;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            started: Instant::now(),
            loading_cycles: 0,
            timed_out: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        let mut event_loop = builder.build().unwrap();
        event_loop.run_app_on_demand(&mut harness).unwrap();
        assert!(!harness.timed_out, "demo preparation timed out");
        assert!(
            harness.loading_cycles > 0,
            "the loading event loop never ran"
        );
        let action = harness
            .menu
            .action
            .take()
            .expect("demo preparation must succeed");
        drop(harness);
        match action {
            Action::Launch {
                prepared,
                return_screen: Screen::Worlds,
            } => match *prepared {
                PreparedLaunch::Demo {
                    atlas,
                    content,
                    assets,
                    video,
                } => {
                    crate::run_demo(
                        &mut event_loop,
                        atlas,
                        true,
                        assets,
                        content,
                        video,
                        None,
                        false,
                        None,
                    )
                    .unwrap();
                }
                PreparedLaunch::World(_) => panic!("expected the demo"),
            },
            _ => panic!("unexpected menu action"),
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 assets and a Windows GPU window"]
    fn selected_world_prepares_in_menu_without_modifying_files() {
        if !crate::window_test::isolated(
            "menu::tests::selected_world_prepares_in_menu_without_modifying_files",
        ) {
            return;
        }
        use flate2::{
            Compression,
            write::{GzEncoder, ZlibEncoder},
        };
        use native_persistence::nbt::{self, NamedTag, TagType};
        use native_session::GameSession;
        use std::io::Write;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let uuid = "00000000-0000-0000-0000-000000000000";
        let level = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![(
                "Data".into(),
                Tag::Compound(vec![
                    ("DataVersion".into(), Tag::Int(5023)),
                    ("singleplayer_uuid".into(), Tag::IntArray(vec![0, 0, 0, 0])),
                ]),
            )]),
        };
        let player = NamedTag {
            name: "".into(),
            value: Tag::Compound(vec![
                ("DataVersion".into(), Tag::Int(5023)),
                (
                    "Dimension".into(),
                    Tag::String("minecraft:overworld".into()),
                ),
                (
                    "Pos".into(),
                    Tag::List {
                        element_type: TagType::Double,
                        values: vec![Tag::Double(8.5), Tag::Double(-47.0), Tag::Double(8.5)],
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
        let gzip = |tag: &NamedTag| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(tag).unwrap()).unwrap();
            encoder.finish().unwrap()
        };
        let level_bytes = gzip(&level);
        let player_bytes = gzip(&player);
        let player_path = root.join("players/data").join(format!("{uuid}.dat"));
        std::fs::create_dir_all(player_path.parent().unwrap()).unwrap();
        std::fs::write(root.join("level.dat"), &level_bytes).unwrap();
        std::fs::write(&player_path, &player_bytes).unwrap();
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
                            ("Y".into(), Tag::Byte(-4)),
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
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&nbt::write(&chunk).unwrap()).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut region = vec![0u8; 3 * 4096];
        region[..4].copy_from_slice(&((2u32 << 8) | 1).to_be_bytes());
        region[8192..8196].copy_from_slice(&((compressed.len() + 1) as u32).to_be_bytes());
        region[8196] = 2;
        region[8197..8197 + compressed.len()].copy_from_slice(&compressed);
        let region_path = anvil::overworld_region_path(root, 0, 0);
        std::fs::create_dir_all(region_path.parent().unwrap()).unwrap();
        std::fs::write(&region_path, &region).unwrap();

        struct Harness<'a> {
            menu: Menu<'a>,
            started: Instant,
            loading_cycles: usize,
            timed_out: bool,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.started = Instant::now();
                self.menu
                    .begin_launch(LaunchRequest::World { play: true })
                    .unwrap();
                assert_eq!(self.menu.state.screen, Screen::Launching);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                if self.menu.state.screen == Screen::Launching {
                    self.loading_cycles += 1;
                }
                self.menu.about_to_wait(event_loop);
                if self.menu.state.error.is_some() && self.menu.pending_launch.is_none() {
                    event_loop.exit();
                }
                if self.started.elapsed() > Duration::from_secs(30) {
                    self.timed_out = true;
                    event_loop.exit();
                }
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let mut state = State::new(game, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Worlds;
        state.worlds.push(WorldEntry {
            path: root.to_path_buf(),
            name: "Test".into(),
            data_version: Some(5023),
            last_played: None,
            icon: None,
        });
        state.selected_world = Some(0);
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            started: Instant::now(),
            loading_cycles: 0,
            timed_out: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        let mut event_loop = builder.build().unwrap();
        event_loop.run_app_on_demand(&mut harness).unwrap();
        assert!(!harness.timed_out, "world preparation timed out");
        assert!(harness.loading_cycles > 0);
        assert!(
            harness.menu.state.error.is_none(),
            "{:?}",
            harness.menu.state.error
        );
        let action = harness
            .menu
            .action
            .take()
            .expect("world preparation must succeed");
        drop(harness);
        match action {
            Action::Launch {
                prepared,
                return_screen: Screen::Worlds,
            } => match *prepared {
                PreparedLaunch::World(world) => match world {
                    crate::PreparedWorld::Play(world) => {
                        assert!(world.session.snapshot().world.loaded().is_some())
                    }
                    #[cfg(debug_assertions)]
                    crate::PreparedWorld::Preview { .. } => panic!("expected world play"),
                },
                PreparedLaunch::Demo { .. } => panic!("expected a saved world"),
            },
            _ => panic!("unexpected menu action"),
        }
        assert_eq!(std::fs::read(root.join("level.dat")).unwrap(), level_bytes);
        assert_eq!(std::fs::read(&player_path).unwrap(), player_bytes);
        assert_eq!(std::fs::read(&region_path).unwrap(), region);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 assets and a Windows GPU window"]
    fn video_options_mouse_flow_saves_and_reloads_settings() {
        if !crate::window_test::isolated(
            "menu::tests::video_options_mouse_flow_saves_and_reloads_settings",
        ) {
            return;
        }
        use winit::{
            dpi::PhysicalPosition,
            event::{DeviceId, ElementState, MouseButton, WindowEvent},
            platform::windows::EventLoopBuilderExtWindows,
        };

        struct Harness<'a> {
            menu: Menu<'a>,
            ran: bool,
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                if self.ran || self.menu.window.is_none() {
                    return;
                }
                self.ran = true;
                fn click(
                    menu: &mut Menu<'_>,
                    event_loop: &ActiveEventLoop,
                    id: ButtonId,
                    right_edge: bool,
                ) {
                    let button = menu
                        .buttons()
                        .into_iter()
                        .find(|button| button.id == id && button.active)
                        .unwrap();
                    let x = if right_edge {
                        button.rect.x + button.rect.w - 2
                    } else {
                        button.rect.x + button.rect.w / 2
                    };
                    let y = button.rect.y + button.rect.h / 2;
                    let window = menu.window.as_ref().unwrap().id();
                    // DeviceId::dummy is specifically intended for synthetic unit-test events.
                    let device_id = DeviceId::dummy();
                    menu.window_event(
                        event_loop,
                        window,
                        WindowEvent::CursorMoved {
                            device_id,
                            position: PhysicalPosition::new(
                                f64::from(x * menu.scale as i32),
                                f64::from(y * menu.scale as i32),
                            ),
                        },
                    );
                    for state in [ElementState::Pressed, ElementState::Released] {
                        menu.window_event(
                            event_loop,
                            window,
                            WindowEvent::MouseInput {
                                device_id,
                                state,
                                button: MouseButton::Left,
                            },
                        );
                    }
                }
                click(&mut self.menu, event_loop, ButtonId::Options, false);
                click(&mut self.menu, event_loop, ButtonId::OptionsFov, true);
                assert_eq!(self.menu.state.video.fov, 110);
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                assert_eq!(self.menu.state.screen, Screen::Title);
                let path = self.menu.state.settings_path.as_ref().unwrap();
                let saved: Settings =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert_eq!(saved.video.fov, 110);
                click(&mut self.menu, event_loop, ButtonId::Options, false);
                click(&mut self.menu, event_loop, ButtonId::Controls, false);
                assert_eq!(self.menu.state.screen, Screen::Controls);
                self.menu.redraw().unwrap();
                click(&mut self.menu, event_loop, ButtonId::ToggleSneak, false);
                click(&mut self.menu, event_loop, ButtonId::ToggleSprint, false);
                click(&mut self.menu, event_loop, ButtonId::ToggleAttack, false);
                click(&mut self.menu, event_loop, ButtonId::ToggleUse, false);
                assert!(
                    self.menu.state.video.toggle_sneak
                        && self.menu.state.video.toggle_sprint
                        && self.menu.state.video.toggle_attack
                        && self.menu.state.video.toggle_use
                );
                click(&mut self.menu, event_loop, ButtonId::SprintWindow, true);
                assert_eq!(self.menu.state.video.sprint_window, 10);
                assert_eq!(self.menu.focused, Some(ButtonId::SprintWindow));
                assert!(self.menu.sprint_window_ui.keyboard_adjust);
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                let saved: Settings = serde_json::from_slice(
                    &std::fs::read(self.menu.state.settings_path.as_ref().unwrap()).unwrap(),
                )
                .unwrap();
                assert_eq!(saved.video.sprint_window, 10);
                assert!(
                    saved.video.toggle_sneak
                        && saved.video.toggle_sprint
                        && saved.video.toggle_attack
                        && saved.video.toggle_use
                );
                click(&mut self.menu, event_loop, ButtonId::VideoSettings, false);
                assert_eq!(self.menu.state.screen, Screen::Video);
                self.menu.redraw().unwrap();
                click(&mut self.menu, event_loop, ButtonId::VideoVsync, false);
                click(&mut self.menu, event_loop, ButtonId::VideoFullscreen, false);
                assert!(self.menu.state.video.fullscreen);
                assert!(self.menu.window.as_ref().unwrap().fullscreen().is_some());
                click(&mut self.menu, event_loop, ButtonId::VideoFullscreen, false);
                assert!(!self.menu.state.video.fullscreen);
                assert!(self.menu.window.as_ref().unwrap().fullscreen().is_none());
                let max_scale = gui_scale(self.menu.size.0, self.menu.size.1);
                for expected in (1..=max_scale).chain(std::iter::once(0)) {
                    click(&mut self.menu, event_loop, ButtonId::VideoGuiScale, false);
                    assert_eq!(self.menu.state.video.gui_scale, expected);
                    assert_eq!(
                        self.menu.scale,
                        if expected == 0 { max_scale } else { expected }
                    );
                }
                click(&mut self.menu, event_loop, ButtonId::VideoInactivity, false);
                let (_, video_height) = self.menu.logical_size();
                self.menu
                    .video_ui
                    .ensure_control_visible(video_height, VideoControl::AttackIndicator);
                for expected in [
                    menu_settings::AttackIndicator::Hotbar,
                    menu_settings::AttackIndicator::Off,
                    menu_settings::AttackIndicator::Crosshair,
                    menu_settings::AttackIndicator::Hotbar,
                ] {
                    click(
                        &mut self.menu,
                        event_loop,
                        ButtonId::VideoAttackIndicator,
                        false,
                    );
                    assert_eq!(self.menu.state.video.attack_indicator, expected);
                }
                self.menu
                    .video_ui
                    .ensure_control_visible(video_height, VideoControl::Framerate);
                click(&mut self.menu, event_loop, ButtonId::VideoFps, true);
                assert_eq!(
                    self.menu.state.video,
                    VideoSettings {
                        vsync: false,
                        max_fps: 260,
                        fov: 110,
                        sprint_window: 10,
                        toggle_sneak: true,
                        toggle_sprint: true,
                        toggle_attack: true,
                        toggle_use: true,
                        view_bobbing: true,
                        inactivity_fps_limit: menu_settings::InactivityFpsLimit::Minimized,
                        attack_indicator: menu_settings::AttackIndicator::Hotbar,
                        ..VideoSettings::default()
                    }
                );
                let (_, height) = self.menu.logical_size();
                self.menu
                    .video_ui
                    .ensure_control_visible(height, VideoControl::RenderDistance);
                click(&mut self.menu, event_loop, ButtonId::VideoBlend, true);
                assert_eq!(self.menu.state.video.biome_blend, 2);
                click(&mut self.menu, event_loop, ButtonId::VideoDistance, true);
                assert_eq!(self.menu.state.video.render_distance, 12);
                self.menu
                    .video_ui
                    .ensure_control_visible(height, VideoControl::SimulationDistance);
                click(
                    &mut self.menu,
                    event_loop,
                    ButtonId::VideoSimulationDistance,
                    true,
                );
                assert_eq!(self.menu.state.video.simulation_distance, 12);
                self.menu
                    .video_ui
                    .ensure_control_visible(height, VideoControl::MenuBlur);
                click(&mut self.menu, event_loop, ButtonId::VideoBlur, true);
                assert_eq!(self.menu.state.video.menu_blur, 10);
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                assert_eq!(self.menu.state.screen, Screen::Options);
                assert_eq!(self.menu.state.video.render_distance, 32);
                assert_eq!(self.menu.state.video.simulation_distance, 32);
                assert_eq!(self.menu.state.video.biome_blend, 7);
                assert!(!self.menu.state.video_dirty);
                let path = self.menu.state.settings_path.as_ref().unwrap();
                let loaded: Settings =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert_eq!(loaded.video, self.menu.state.video);
                click(&mut self.menu, event_loop, ButtonId::Accessibility, false);
                assert_eq!(self.menu.state.screen, Screen::Accessibility);
                self.menu.redraw().unwrap();
                click(&mut self.menu, event_loop, ButtonId::ViewBobbing, false);
                assert!(!self.menu.state.video.view_bobbing);
                let (_, height) = self.menu.logical_size();
                self.menu
                    .accessibility_ui
                    .ensure_control_visible(height, AccessibilityControl::FovEffectScale);
                click(&mut self.menu, event_loop, ButtonId::FovEffectScale, false);
                assert_eq!(self.menu.state.video.fov_effect_scale.value(), 0.5);
                self.menu
                    .accessibility_ui
                    .ensure_control_visible(height, AccessibilityControl::MenuBlur);
                click(&mut self.menu, event_loop, ButtonId::MenuBlur, false);
                assert_eq!(self.menu.state.video.menu_blur, 5);
                self.menu
                    .accessibility_ui
                    .ensure_control_visible(height, AccessibilityControl::GlintSpeed);
                click(&mut self.menu, event_loop, ButtonId::GlintSpeed, true);
                click(&mut self.menu, event_loop, ButtonId::GlintStrength, false);
                assert_eq!(self.menu.state.video.glint_speed.value(), 1.0);
                assert_eq!(self.menu.state.video.glint_strength.value(), 0.5);
                self.menu
                    .accessibility_ui
                    .ensure_control_visible(height, AccessibilityControl::PanoramaSpeed);
                click(&mut self.menu, event_loop, ButtonId::PanoramaSpeed, false);
                assert_eq!(self.menu.state.video.panorama_speed.value(), 0.5);
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                assert_eq!(self.menu.state.screen, Screen::Options);
                let path = self.menu.state.settings_path.as_ref().unwrap();
                let saved: Settings =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert!(!saved.video.view_bobbing);
                assert_eq!(saved.video.fov_effect_scale.value(), 0.5);
                assert_eq!(saved.video.glint_speed.value(), 1.0);
                assert_eq!(saved.video.glint_strength.value(), 0.5);
                assert_eq!(saved.video.panorama_speed.value(), 0.5);
                assert_eq!(saved.video.menu_blur, 5);
                click(&mut self.menu, event_loop, ButtonId::SoundSettings, false);
                assert_eq!(self.menu.state.screen, Screen::Sound);
                self.menu.redraw().unwrap();
                click(
                    &mut self.menu,
                    event_loop,
                    ButtonId::SoundSlider(SoundCategory::Master),
                    false,
                );
                assert_eq!(self.menu.state.sound.get(SoundCategory::Master), 0.5);
                let (_, height) = self.menu.logical_size();
                self.menu.sound_ui.ensure_visible(height, SoundCategory::Ui);
                click(
                    &mut self.menu,
                    event_loop,
                    ButtonId::SoundSlider(SoundCategory::Ui),
                    false,
                );
                assert_eq!(self.menu.state.sound.get(SoundCategory::Ui), 0.5);
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                assert_eq!(self.menu.state.screen, Screen::Options);
                let saved: Settings = serde_json::from_slice(
                    &std::fs::read(self.menu.state.settings_path.as_ref().unwrap()).unwrap(),
                )
                .unwrap();
                assert_eq!(saved.sound.ui_gain(), 0.25);
                click(&mut self.menu, event_loop, ButtonId::Controls, false);
                assert_eq!(self.menu.state.screen, Screen::Controls);
                click(&mut self.menu, event_loop, ButtonId::MouseSettings, false);
                assert_eq!(self.menu.state.screen, Screen::Mouse);
                self.menu.redraw().unwrap();
                click(&mut self.menu, event_loop, ButtonId::MouseSensitivity, true);
                click(
                    &mut self.menu,
                    event_loop,
                    ButtonId::MouseWheelSensitivity,
                    true,
                );
                click(
                    &mut self.menu,
                    event_loop,
                    ButtonId::MouseDiscreteScroll,
                    false,
                );
                click(&mut self.menu, event_loop, ButtonId::MouseInvertX, false);
                click(&mut self.menu, event_loop, ButtonId::MouseInvertY, false);
                assert_eq!(self.menu.state.video.mouse_sensitivity.value(), 1.0);
                assert_eq!(self.menu.state.video.mouse_wheel_sensitivity.value(), 10.0);
                assert!(self.menu.state.video.discrete_mouse_scroll);
                assert!(
                    self.menu.state.video.invert_mouse_x && self.menu.state.video.invert_mouse_y
                );
                click(&mut self.menu, event_loop, ButtonId::Done, false);
                assert_eq!(self.menu.state.screen, Screen::Controls);
                let saved: Settings = serde_json::from_slice(
                    &std::fs::read(self.menu.state.settings_path.as_ref().unwrap()).unwrap(),
                )
                .unwrap();
                assert_eq!(saved.video.mouse_sensitivity.value(), 1.0);
                assert_eq!(saved.video.mouse_wheel_sensitivity.value(), 10.0);
                assert!(saved.video.discrete_mouse_scroll);
                assert!(saved.video.invert_mouse_x && saved.video.invert_mouse_y);
                event_loop.exit();
            }
        }

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let temporary_appdata = tempfile::tempdir().unwrap();
        let mut state = State::new(game, Vec::new());
        state.settings_path = Some(
            temporary_appdata
                .path()
                .join("MinecraftNative/options.json"),
        );
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Title;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            ran: false,
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        assert!(harness.ran);
    }

    #[test]
    fn minecraft_gui_scale_keeps_the_minimum_logical_size() {
        assert_eq!(gui_scale(1280, 720), 3);
        assert_eq!(gui_scale(320, 240), 1);
        assert_eq!(gui_scale(1920, 1080), 4);
        assert_eq!(gui_scale_for(1920, 1080, 1), 1);
        assert_eq!(gui_scale_for(1920, 1080, 3), 3);
        assert_eq!(gui_scale_for(1920, 1080, 20), 4);
        assert_eq!(gui_scale_for_font(1280, 720, 0, true), 4);
        assert_eq!(gui_scale_for_font(320, 240, 0, true), 2);
        assert_eq!(gui_scale_for_font(1920, 1080, 2, true), 2);
        assert_eq!(
            (0..=4)
                .map(|value| next_gui_scale(1920, 1080, value))
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 0]
        );
        assert_eq!(next_gui_scale(320, 240, 200), 0);
    }

    #[test]
    #[ignore = "requires Minecraft Java 26.3 and Java 25 JDK"]
    fn selected_gui_scales_match_java_window_calculation() {
        use std::{ffi::OsString, process::Command};
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("GuiScaleOracle.java");
        std::fs::write(
            &source,
            r#"
import java.lang.reflect.*;
import com.mojang.blaze3d.platform.Window;
import net.minecraft.client.MouseHandler;
public class GuiScaleOracle {
  public static void main(String[] args) throws Exception {
    var f=sun.misc.Unsafe.class.getDeclaredField("theUnsafe"); f.setAccessible(true);
    var u=(sun.misc.Unsafe)f.get(null); var window=(Window)u.allocateInstance(Window.class);
    var w=Window.class.getDeclaredField("framebufferWidth"); w.setAccessible(true);
    var h=Window.class.getDeclaredField("framebufferHeight"); h.setAccessible(true);
    var sw=Window.class.getDeclaredField("width"); sw.setAccessible(true);
    var sh=Window.class.getDeclaredField("height"); sh.setAccessible(true);
    for(int width:new int[]{1,319,320,639,640,853,1279,1280,1920,2560,3840})
      for(int height:new int[]{1,239,240,479,480,719,720,1080,1440,2160})
        for(int requested:new int[]{0,1,2,3,4,5,6,8,100}) {
          w.setInt(window,width); h.setInt(window,height); sw.setInt(window,width); sh.setInt(window,height);
          int scale=window.calculateScale(requested,false); window.setGuiScale(scale);
          System.out.printf("%d,%d,%d,%d,%d%n",scale,window.getGuiScaledWidth(),window.getGuiScaledHeight(),
             (int)MouseHandler.getScaledXPos(window,width-0.25),(int)MouseHandler.getScaledYPos(window,height*0.47));
        }
  }
}
"#,
        )
        .unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for lib in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let cp: OsString = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
                .join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let run = |cmd: &mut Command| {
            let output = cmd.output().unwrap();
            assert!(
                output.status.success(),
                "Java GUI-scale oracle failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg(source));
        let output = run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg("GuiScaleOracle"));
        let mut lines = output.lines();
        for width in [1, 319, 320, 639, 640, 853, 1279, 1280, 1920, 2560, 3840] {
            for height in [1, 239, 240, 479, 480, 719, 720, 1080, 1440, 2160] {
                for requested in [0, 1, 2, 3, 4, 5, 6, 8, 100] {
                    let expected: Vec<u32> = lines
                        .next()
                        .unwrap()
                        .split(',')
                        .map(|value| value.parse().unwrap())
                        .collect();
                    let scale = gui_scale_for(width, height, requested);
                    assert_eq!(scale, expected[0], "{width}x{height} requested {requested}");
                    let size = gui_size((width, height), scale);
                    assert_eq!(size, (expected[1], expected[2]));
                    let cursor = gui_cursor(
                        (width, height),
                        scale,
                        (f64::from(width) - 0.25, f64::from(height) * 0.47),
                    );
                    assert_eq!(cursor, (expected[3] as i32, expected[4] as i32));
                }
            }
        }
        assert!(lines.next().is_none());
    }

    #[test]
    fn menu_frame_deadlines_do_not_drift_or_replay_missed_frames() {
        use crate::frame_pacer::advance_frame_deadline;
        let start = Instant::now();
        let interval = Duration::from_millis(16);
        assert_eq!(
            advance_frame_deadline(start, start + Duration::from_millis(3), interval),
            start + interval
        );
        assert_eq!(
            advance_frame_deadline(start, start + Duration::from_millis(50), interval),
            start + Duration::from_millis(64)
        );
        assert_eq!(
            advance_frame_deadline(start, start + Duration::from_millis(63), interval),
            start + Duration::from_millis(79)
        );
        let mut deadline = start;
        let mut frames = 0;
        for millis in 0..1_000 {
            let now = start + Duration::from_millis(millis);
            if now >= deadline {
                deadline = advance_frame_deadline(deadline, now, MENU_FRAME_INTERVAL);
                frames += 1;
            }
        }
        assert_eq!(frames, 60);
    }

    #[test]
    fn panorama_speed_changes_preserve_angle_and_freeze() {
        let start = Instant::now();
        let mut clock = PanoramaClock::new(start, 1.0);
        assert_eq!(clock.sample(start + Duration::from_secs(2), 0.5), 2.0);
        assert_eq!(clock.sample(start + Duration::from_secs(4), 0.0), 3.0);
        assert_eq!(clock.sample(start + Duration::from_secs(20), 1.0), 3.0);
        assert_eq!(clock.sample(start + Duration::from_secs(21), 1.0), 4.0);
    }

    #[test]
    fn panorama_keeps_frame_precision_after_long_sessions_and_angle_wrap() {
        let start = Instant::now();
        let interval = Duration::from_nanos(8_333_333);
        for initial in [0.0, 89.99, 262_144.0, 1_048_576.0] {
            let mut clock = PanoramaClock::new(start, 1.0);
            clock.seconds = initial;
            let mut previous = clock.sample(start, 1.0);
            for frame in 1..=600 {
                let current = clock.sample(start + interval * frame, 1.0);
                // One revolution is 180 seconds at two degrees per second.
                let step =
                    (f64::from(current) - f64::from(previous) + 90.0).rem_euclid(180.0) - 90.0;
                assert!(
                    (step - interval.as_secs_f64()).abs() < 0.000_02,
                    "initial={initial}, frame={frame}, step={step}"
                );
                previous = current;
            }
        }
    }

    #[test]
    #[ignore = "requires Minecraft Java 26.3 and Java 25 JDK"]
    fn panorama_angle_wrap_matches_installed_java() {
        use std::{ffi::OsString, process::Command};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        assert_eq!(manifest["id"], "26.3");
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath: OsString = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let source = temp.path().join("PanoramaSpinOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/PanoramaSpinOracle.java"),
        )
        .unwrap();
        let run = |command: &mut Command| {
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "Java panorama oracle failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        run(Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&classpath)
            .arg(source));
        let output = run(Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(classpath)
            .arg("PanoramaSpinOracle"));
        let mut count = 0;
        for row in output.lines().filter(|line| line.starts_with("S ")) {
            let fields: Vec<_> = row.split_whitespace().collect();
            assert_eq!(fields.len(), 5, "{row}");
            let initial: f32 = fields[1].parse().unwrap();
            let millis: u64 = fields[2].parse().unwrap();
            let speed: f64 = fields[3].parse().unwrap();
            let expected: f64 = fields[4].parse().unwrap();
            let start = Instant::now();
            let mut clock = PanoramaClock::new(start, speed);
            clock.seconds = f64::from(initial);
            let seconds = clock.sample(start + Duration::from_millis(millis), speed);
            let actual = -2.0 * f64::from(seconds);
            let difference = (actual - expected + 180.0).rem_euclid(360.0) - 180.0;
            assert!(difference.abs() < 0.000_05, "{row}, actual={actual}");
            count += 1;
        }
        assert_eq!(count, 84);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft 26.3 assets and a Windows GPU window"]
    fn inactivity_paces_window_frames_and_input_restores_them() {
        if !crate::window_test::isolated(
            "menu::tests::inactivity_paces_window_frames_and_input_restores_them",
        ) {
            return;
        }
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Harness<'a> {
            menu: Menu<'a>,
            phase: usize,
            phase_started: Instant,
            last: Option<Instant>,
            intervals: [Vec<Duration>; 4],
        }
        impl ApplicationHandler for Harness<'_> {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                self.menu.resumed(event_loop);
                self.phase_started = Instant::now();
            }
            fn window_event(
                &mut self,
                event_loop: &ActiveEventLoop,
                id: WindowId,
                event: WindowEvent,
            ) {
                if matches!(event, WindowEvent::RedrawRequested) {
                    let now = Instant::now();
                    if now.duration_since(self.phase_started) > Duration::from_millis(300)
                        && let Some(last) = self.last
                    {
                        self.intervals[self.phase].push(now.duration_since(last));
                    }
                    self.last = Some(now);
                }
                self.menu.window_event(event_loop, id, event);
            }
            fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
                let now = Instant::now();
                if now.duration_since(self.phase_started) >= Duration::from_secs(2) {
                    self.phase += 1;
                    if self.phase == 4 {
                        event_loop.exit();
                        return;
                    }
                    self.phase_started = now;
                    self.last = None;
                    if self.phase == 3 {
                        let id = self.menu.window.as_ref().unwrap().id();
                        self.menu.window_event(
                            event_loop,
                            id,
                            WindowEvent::CursorMoved {
                                device_id: winit::event::DeviceId::dummy(),
                                position: winit::dpi::PhysicalPosition::new(40.0, 40.0),
                            },
                        );
                    } else {
                        let age = if self.phase == 1 { 61 } else { 601 };
                        self.menu.inactivity = crate::frame_pacer::InactivityTracker::new(
                            now - Duration::from_secs(age),
                        );
                        self.menu.next_frame = now;
                    }
                }
                self.menu.about_to_wait(event_loop);
            }
        }
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&game, &[]).unwrap());
        let mut state = State::new(game, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        state.screen = Screen::Title;
        state.video.inactivity_fps_limit = menu_settings::InactivityFpsLimit::Afk;
        state.video.max_fps = 120;
        let mut harness = Harness {
            menu: Menu::new(&mut state),
            phase: 0,
            phase_started: Instant::now(),
            last: None,
            intervals: std::array::from_fn(|_| Vec::new()),
        };
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        builder.build().unwrap().run_app(&mut harness).unwrap();
        let mut medians = Vec::new();
        for (phase, samples) in harness.intervals.iter_mut().enumerate() {
            samples.sort_unstable();
            assert!(
                samples.len() >= [35, 20, 8, 35][phase],
                "phase {phase}: {} samples",
                samples.len()
            );
            medians.push(samples[samples.len() / 2]);
        }
        assert!((Duration::from_millis(12)..Duration::from_millis(28)).contains(&medians[0]));
        assert!((Duration::from_millis(25)..Duration::from_millis(50)).contains(&medians[1]));
        assert!((Duration::from_millis(80)..Duration::from_millis(130)).contains(&medians[2]));
        assert!((Duration::from_millis(12)..Duration::from_millis(28)).contains(&medians[3]));
        println!(
            "CPU redraw medians for active, AFK, long AFK, resumed: {medians:?}; excludes display scanout"
        );
    }

    #[test]
    fn software_menu_discards_frames_from_a_previous_gui_scale() {
        let scene = SoftwareScene {
            screen: Screen::Video,
            size: (1280, 720),
            scale: 3,
            blur: 5,
            assets: None,
        };
        assert!(scene.matches(Screen::Video, (1280, 720), 3, 5, &None));
        assert!(!scene.matches(Screen::Video, (1280, 720), 2, 5, &None));
    }

    #[test]
    fn software_canvas_expansion_handles_partial_last_pixels() {
        for (width, height, scale) in [(10_u32, 8_u32, 3_u32), (15, 11, 4), (7, 7, 1)] {
            let mut canvas = Canvas::new(width / scale, height / scale);
            for (i, pixel) in canvas.pixels.iter_mut().enumerate() {
                *pixel = 0xff00_0000 | ((i as u32 * 1771) & 0x00ff_ffff);
            }
            let mut output = vec![0; (width * height) as usize];
            expand_canvas(&canvas, &mut output, width, scale);
            for y in 0..height {
                for x in 0..width {
                    let sx = (x / scale).min(canvas.width as u32 - 1);
                    let sy = (y / scale).min(canvas.height as u32 - 1);
                    let expected =
                        canvas.pixels[(sy * canvas.width as u32 + sx) as usize] & 0x00ff_ffff;
                    assert_eq!(output[(y * width + x) as usize], expected);
                }
            }
        }
    }

    #[test]
    fn video_fullscreen_button_follows_the_visible_video_controls() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::Video;
        let mut menu = Menu::new(&mut state);
        menu.size = (1280, 720);
        menu.scale = gui_scale(1280, 720);
        let buttons = menu.buttons();
        let first: Vec<_> = buttons.iter().take(5).map(|button| button.id).collect();
        assert_eq!(
            first,
            [
                ButtonId::VideoFps,
                ButtonId::VideoVsync,
                ButtonId::VideoInactivity,
                ButtonId::VideoGuiScale,
                ButtonId::VideoFullscreen
            ]
        );
        let fullscreen = buttons
            .iter()
            .find(|button| button.id == ButtonId::VideoFullscreen)
            .unwrap();
        assert!(
            fullscreen.active
                && menu.button_contains(fullscreen, (fullscreen.rect.x + 1, fullscreen.rect.y + 1))
        );
        let brightness = buttons
            .iter()
            .find(|button| button.id == ButtonId::VideoBrightness)
            .unwrap();
        assert!(
            brightness.active
                && menu.button_contains(brightness, (brightness.rect.x + 1, brightness.rect.y + 1))
        );
    }

    #[test]
    fn invalid_installation_offers_a_location_choice() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(state.screen, Screen::Missing);
        assert!(state.error.is_some());
        assert!(
            Menu::new(&mut state)
                .buttons()
                .iter()
                .any(|b| b.id == ButtonId::ChooseMinecraft && b.active)
        );
    }

    #[test]
    fn failed_pack_load_does_not_commit_the_proposed_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        let old_pack = tmp.path().join("old.zip");
        let proposed = tmp.path().join("new.zip");
        state.packs = vec![old_pack.clone()];
        state.selected_pack = Some(0);
        let (sender, result) = mpsc::channel();
        state.asset_load = Some(PendingAssetLoad {
            directory: tmp.path().to_path_buf(),
            packs: vec![proposed],
            kind: AssetLoadKind::ChangePacks(None),
            result: BackgroundResult::new(result),
        });
        sender.send(Err(anyhow::anyhow!("invalid pack"))).unwrap();
        assert!(state.poll_asset_load());
        assert_eq!(state.packs, vec![old_pack]);
        assert_eq!(state.selected_pack, Some(0));
        assert!(state.error.unwrap().contains("invalid pack"));
    }

    #[test]
    fn pack_selection_is_staged_until_done_and_survives_failed_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        let a = tmp.path().join("a.zip");
        let b = tmp.path().join("b.zip");
        let c = tmp.path().join("c.zip");
        state.packs = vec![a.clone(), b.clone()];
        state.begin_pack_selection();
        state.pack_load = None;
        state.available_packs = vec![c.clone()];

        state.add_pack(c.clone());
        state.selected_pack = Some(0);
        state.move_selected_pack(true);
        state.remove_selected_pack();
        assert_eq!(state.available_packs, vec![a.clone()]);
        state.add_pack(a.clone());
        assert_eq!(state.selected_packs(), &[b.clone(), c.clone(), a.clone()]);
        assert_eq!(state.packs, vec![a.clone(), b.clone()]);
        assert!(state.asset_load.is_none());

        state.finish_pack_selection();
        assert_eq!(state.packs, vec![a.clone(), b.clone()]);
        assert_eq!(
            state.asset_load.as_ref().unwrap().packs,
            vec![b.clone(), c.clone(), a.clone()]
        );
        let (sender, result) = mpsc::channel();
        state.asset_load = Some(PendingAssetLoad {
            directory: tmp.path().to_path_buf(),
            packs: vec![b.clone(), c.clone(), a.clone()],
            kind: AssetLoadKind::ChangePacks(None),
            result: BackgroundResult::new(result),
        });
        state.screen = Screen::Options;
        sender.send(Err(anyhow::anyhow!("invalid pack"))).unwrap();
        assert!(state.poll_asset_load());
        assert_eq!(state.screen, Screen::Packs);
        assert_eq!(state.packs, vec![a.clone(), b.clone()]);
        assert_eq!(state.selected_packs(), &[b, c, a]);
        assert!(state.error.unwrap().contains("invalid pack"));
    }

    #[test]
    fn creation_pack_draft_is_separate_from_resource_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let resource = tmp.path().join("resource.zip");
        let first = tmp.path().join("first.zip");
        let second = tmp.path().join("second.zip");
        let mut state = State::new(tmp.path().to_path_buf(), vec![resource.clone()]);
        state.asset_load = None;
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        state.add_pack(first.clone());
        state.add_pack(second.clone());
        state.selected_pack = Some(0);
        state.move_selected_pack(true);
        assert_eq!(state.selected_packs(), &[second.clone(), first.clone()]);
        state.remove_selected_pack();
        assert_eq!(state.selected_packs(), &[second]);
        assert_eq!(state.available_packs, [first]);
        assert_eq!(state.packs, [resource]);
        assert!(state.creation_packs.is_none());
    }

    #[test]
    fn frozen_creation_retains_selected_snapshot_after_the_screen_is_closed() {
        use native_resources::{
            datapack_snapshot::DataPackSnapshot, datapacks::DataPackSettings, packs::ResourceId,
            world_presets::WorldPresets,
        };

        let temp = tempfile::tempdir().unwrap();
        let pack = temp.path().join("chosen");
        std::fs::create_dir(&pack).unwrap();
        std::fs::write(pack.join("pack.mcmeta"), b"metadata").unwrap();
        let disabled = temp.path().join("disabled.zip");
        std::fs::write(&disabled, b"disabled pack").unwrap();
        let snapshot = Arc::new(DataPackSnapshot::capture_paths(&[pack, disabled]).unwrap());
        let copied = snapshot.pack_path(std::ffi::OsStr::new("chosen")).unwrap();
        let copied_disabled = snapshot
            .pack_path(std::ffi::OsStr::new("disabled.zip"))
            .unwrap();
        let weak = Arc::downgrade(&snapshot);
        let normal = ResourceId::parse("minecraft:normal").unwrap();
        let selection = DataPackSettings {
            enabled: vec!["vanilla".into(), "file/chosen".into()],
            disabled: vec!["file/disabled.zip".into()],
            enabled_features: vec!["minecraft:vanilla".into()],
        };
        let mut state = State::new(temp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::CreateWorld;
        state.creation.seed = crate::chat_input::ChatInput::field("42");
        state.creation_packs = Some(crate::creation_packs::CreationPacks {
            snapshot,
            selection: selection.clone(),
            selected: vec![copied.clone()],
            available: vec![copied_disabled],
            presets: WorldPresets {
                registered: [normal.clone()].into_iter().collect(),
                normal: vec![normal.clone()],
                alternate: vec![normal],
            },
        });
        let frozen = state.freeze_initial_world().unwrap();
        assert_eq!(frozen.generation.seed, 42);
        assert_eq!(frozen.level.packs, Some(selection.clone()));
        match frozen.generation.data_packs.as_ref().unwrap() {
            (crate::fresh_generation::DataPackSource::Snapshot(snapshot), actual) => {
                assert!(Arc::ptr_eq(snapshot, &weak.upgrade().unwrap()));
                assert_eq!(actual, &selection);
            }
            _ => panic!("create-screen snapshot was not retained"),
        }
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        assert!(state.freeze_initial_world().is_err());
        state.cancel_creation_pack_selection();
        state.clear_creation_packs();
        assert!(copied.is_dir());
        assert!(weak.upgrade().is_some());
        drop(frozen);
        let deadline = Instant::now() + Duration::from_secs(5);
        while (weak.upgrade().is_some() || copied.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(weak.upgrade().is_none());
        assert!(!copied.exists());
    }

    #[test]
    fn failed_or_cancelled_creation_pack_load_preserves_the_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        let pack = tmp.path().join("data.zip");
        state.add_pack(pack.clone());
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        state.creation_pack_load = Some(PendingCreationPacks {
            result: BackgroundResult::new(receiver),
            cancelled: Arc::clone(&cancelled),
        });
        {
            let mut menu = Menu::new(&mut state);
            menu.size = (800, 600);
            assert!(
                menu.buttons()
                    .iter()
                    .all(|button| { button.active == (button.id == ButtonId::Done) })
            );
            assert!(!menu.click_pack_row((187, 70)));
        }
        sender.send(Err(anyhow::anyhow!("bad metadata"))).unwrap();
        assert!(state.poll_creation_pack_load(false));
        assert_eq!(state.screen, Screen::Packs);
        assert_eq!(state.selected_packs(), &[pack]);
        assert!(state.error.as_deref().unwrap().contains("bad metadata"));
        assert!(cancelled.load(Ordering::Acquire));

        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        state.creation_pack_load = Some(PendingCreationPacks {
            result: BackgroundResult::new(receiver),
            cancelled: Arc::clone(&cancelled),
        });
        state.creation_pack_load = None;
        assert!(cancelled.load(Ordering::Acquire));
        assert_eq!(state.selected_packs(), &[tmp.path().join("data.zip")]);
        drop(sender);
        state.cancel_creation_pack_selection();
        assert_eq!(state.screen, Screen::CreateWorld);
        assert!(state.pack_draft.is_none());
    }

    #[test]
    fn completed_creation_pack_load_rebinds_the_preset_before_freezing() {
        use native_resources::{
            datapack_snapshot::DataPackSnapshot, datapacks::DataPackSettings, packs::ResourceId,
            world_presets::WorldPresets,
        };

        let temp = tempfile::tempdir().unwrap();
        let pack = temp.path().join("disabled");
        std::fs::create_dir(&pack).unwrap();
        std::fs::write(pack.join("pack.mcmeta"), b"metadata").unwrap();
        let snapshot = Arc::new(DataPackSnapshot::capture_paths(&[pack]).unwrap());
        let available = snapshot
            .pack_path(std::ffi::OsStr::new("disabled"))
            .unwrap();
        let normal = ResourceId::parse("minecraft:normal").unwrap();
        let flat = ResourceId::parse("minecraft:flat").unwrap();
        let packs = crate::creation_packs::CreationPacks {
            snapshot,
            selection: DataPackSettings {
                enabled: vec!["vanilla".into()],
                disabled: vec!["file/disabled".into()],
                enabled_features: vec!["minecraft:vanilla".into()],
            },
            selected: Vec::new(),
            available: vec![available],
            presets: WorldPresets {
                registered: [normal.clone(), flat.clone()].into_iter().collect(),
                normal: vec![flat.clone(), normal.clone()],
                alternate: vec![normal.clone(), flat.clone()],
            },
        };
        let mut state = State::new(temp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.screen = Screen::Packs;
        state.pack_draft = Some(Vec::new());
        state.creation.preset = ResourceId::parse("example:removed").unwrap();
        let (sender, receiver) = mpsc::channel();
        state.creation_pack_load = Some(PendingCreationPacks {
            result: BackgroundResult::new(receiver),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        sender.send(Ok(packs)).unwrap();

        assert!(state.poll_creation_pack_load(true));
        assert_eq!(state.screen, Screen::CreateWorld);
        assert_eq!(state.creation.preset, flat);
        let frozen = state.freeze_initial_world().unwrap();
        assert_eq!(frozen.generation.preset, "minecraft:flat");
        assert_eq!(frozen.level.packs.unwrap().disabled, ["file/disabled"]);
        let presets = state.creation_presets().unwrap().clone();
        state.creation.cycle_preset(&presets, true, false);
        assert_eq!(state.creation.preset, normal);
    }

    #[test]
    #[ignore = "requires the user's Minecraft Java Edition 26.3 installation"]
    fn creation_pack_screen_preserves_failed_selection_and_rebinds_removed_preset() {
        use native_resources::packs::{ResourceId, ResourceProvider, ResourceStack};

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let pack = tmp.path().join("custom");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"description":"custom","min_format":121,"max_format":121}}"#,
        )
        .unwrap();
        let tags = pack.join("data/minecraft/tags/worldgen/world_preset");
        let presets = pack.join("data/example/worldgen/world_preset");
        std::fs::create_dir_all(&tags).unwrap();
        std::fs::create_dir_all(&presets).unwrap();
        std::fs::write(
            tags.join("normal.json"),
            br#"{"values":["example:custom"]}"#,
        )
        .unwrap();
        let vanilla_preset = ResourceStack::open(&game)
            .unwrap()
            .read_data("data/minecraft/worldgen/world_preset/normal.json")
            .unwrap()
            .unwrap();
        std::fs::write(presets.join("custom.json"), vanilla_preset).unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.minecraft_dir = game;
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        state.add_pack(pack.clone());
        state.begin_creation_pack_load().unwrap();
        let wait = |state: &mut State| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while state.creation_pack_load.is_some() && Instant::now() < deadline {
                state.poll_creation_pack_load(false);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(
                state.creation_pack_load.is_none(),
                "data pack loading timed out"
            );
        };
        wait(&mut state);
        assert_eq!(state.screen, Screen::CreateWorld);
        assert!(state.error.is_none(), "{:?}", state.error);
        let presets = state.creation_presets().unwrap().clone();
        let custom = ResourceId::parse("example:custom").unwrap();
        for _ in 0..presets.normal.len() {
            if state.creation.preset == custom {
                break;
            }
            state.creation.cycle_preset(&presets, false, false);
        }
        assert_eq!(state.creation.preset, custom);
        let previous = Arc::clone(&state.creation_packs.as_ref().unwrap().snapshot);
        std::fs::remove_dir_all(pack).unwrap();
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        assert!(state.selected_packs()[0].is_dir());
        let invalid = tmp.path().join("invalid");
        std::fs::create_dir(&invalid).unwrap();
        state.add_pack(invalid);
        state.begin_creation_pack_load().unwrap();
        wait(&mut state);
        assert_eq!(state.screen, Screen::Packs);
        assert!(state.error.is_some());
        assert_eq!(state.selected_packs().len(), 2);
        assert!(Arc::ptr_eq(
            &previous,
            &state.creation_packs.as_ref().unwrap().snapshot
        ));
        assert_eq!(state.creation.preset, custom);

        state.cancel_creation_pack_selection();
        state.error = None;
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        state.selected_pack = Some(0);
        state.remove_selected_pack();
        state.begin_creation_pack_load().unwrap();
        wait(&mut state);
        assert_eq!(state.screen, Screen::CreateWorld);
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(
            state.creation.preset,
            ResourceId::parse("minecraft:normal").unwrap()
        );
        let frozen = state.freeze_initial_world().unwrap();
        assert_eq!(frozen.generation.preset, "minecraft:normal");
        assert_eq!(frozen.level.packs.unwrap().disabled, ["file/custom"]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Minecraft Java Edition 26.3 and Java 25 JDK"]
    fn selected_creation_packs_reach_the_staged_world_and_java() -> Result<()> {
        use crate::generation_pipeline::{InitialWorldOptions, InitialWorldResult};
        use crate::generation_staging::StagedWorld;
        use native_persistence::world::{DimensionId, SavedWorldBorder, WorldReader};
        use native_resources::packs::ResourceId;
        use serde_json::{Value, json};
        use std::process::Command;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        std::fs::create_dir_all(&root)?;
        let temp = tempfile::Builder::new()
            .prefix("creation-packs-")
            .tempdir_in(root)?;
        let active = temp.path().join("active");
        let disabled = temp.path().join("disabled");
        let write = |root: &Path, path: &str, bytes: &[u8]| -> Result<()> {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().context("pack path has no parent")?)?;
            std::fs::write(path, bytes)?;
            Ok(())
        };
        let metadata = br#"{"pack":{"description":"test","min_format":121,"max_format":121}}"#;
        write(&active, "pack.mcmeta", metadata)?;
        write(&disabled, "pack.mcmeta", metadata)?;
        write(
            &active,
            "data/example/marker/value.json",
            br#"{"value":"captured"}"#,
        )?;
        write(
            &disabled,
            "data/example/marker/disabled.json",
            br#"{"value":"disabled"}"#,
        )?;
        write(
            &active,
            "data/minecraft/tags/worldgen/world_preset/normal.json",
            br#"{"values":["example:compact"]}"#,
        )?;
        let generator = json!({
            "type":"minecraft:noise",
            "biome_source":{"type":"minecraft:fixed","biome":"example:flat"},
            "settings":{
                "noise":{"min_y":0,"height":16},
                "legacy_random_source":false,
                "sea_level":8,
                "default_block":"minecraft:stone",
                "default_fluid":"minecraft:water",
                "disable_mob_generation":true,
                "spawn_target":[],
                "material_rule":{"type":"minecraft:block","result_state":"minecraft:dirt"},
                "noise_router":{
                    "final_density":{"type":"minecraft:gradient","axis":"y", "from_coordinate":0,"to_coordinate":16,"from_value":1,"to_value":-1},
                    "temperature":0,"vegetation":0,"continents":0,"erosion":0,
                    "depth":0,"ridges":0,"chunk_surface_level":8
                }
            }
        });
        let preset = json!({"dimensions":{"minecraft:overworld":{
            "type":"example:compact","generator":generator
        }}});
        write(
            &active,
            "data/example/worldgen/world_preset/compact.json",
            &serde_json::to_vec(&preset)?,
        )?;
        write(
            &active,
            "data/example/dimension_type/compact.json",
            br#"{"min_y":0,"height":16,"has_skylight":true,"has_ceiling":false,"ambient_light":0.0,"default_clock":"example:clock","timelines":["example:clock"]}"#,
        )?;
        write(&active, "data/example/world_clock/clock.json", b"{}")?;
        write(
            &active,
            "data/example/timeline/clock.json",
            br#"{"clock":"example:clock","period_ticks":20,"tracks":{}}"#,
        )?;
        write(
            &active,
            "data/example/worldgen/biome/flat.json",
            br#"{"has_precipitation":true,"temperature":0.8,"downfall":0.4,"carvers":[],"features":[]}"#,
        )?;

        let mut state = State::new(temp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.minecraft_dir = game.clone();
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        state.add_pack(active.clone());
        state.add_pack(disabled.clone());
        state.remove_selected_pack();
        state.begin_creation_pack_load()?;
        let deadline = Instant::now() + Duration::from_secs(45);
        while state.creation_pack_load.is_some() && Instant::now() < deadline {
            state.poll_creation_pack_load(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        anyhow::ensure!(
            state.creation_pack_load.is_none(),
            "pack selection timed out"
        );
        anyhow::ensure!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.screen, Screen::CreateWorld);
        let presets = state
            .creation_presets()
            .context("world presets missing")?
            .clone();
        let custom = ResourceId::parse("example:compact")?;
        assert!(presets.normal.contains(&custom));
        for _ in 0..presets.normal.len() {
            if state.creation.preset == custom {
                break;
            }
            state.creation.cycle_preset(&presets, false, false);
        }
        assert_eq!(state.creation.preset, custom);
        state.creation.seed = crate::chat_input::ChatInput::field("42");
        state.creation.generate_structures = false;
        state.creation.game_rules.spawn_mobs = false;
        state.creation.game_rules.random_tick_speed = 0;
        state.creation.game_rules.respawn_radius = 0;
        let snapshot = Arc::downgrade(&state.creation_packs.as_ref().unwrap().snapshot);
        let mut pipeline = state.start_initial_world(InitialWorldOptions {
            staging_parent: temp.path().to_path_buf(),
            border: SavedWorldBorder::default(),
            player_random_seed: 1234,
            ceiling_spawn_height: None,
            mesh_revision: 1,
            biome_blend: 0,
            last_played_ms: 123,
            region_timestamp: 1,
        })?;
        state.clear_creation_packs();
        drop(state);
        write(
            &active,
            "data/example/marker/value.json",
            br#"{"value":"changed"}"#,
        )?;
        assert!(snapshot.upgrade().is_some());
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut next_report = Instant::now() + Duration::from_secs(30);
        let result = loop {
            if let Some(result) = pipeline.poll() {
                break result;
            }
            let now = Instant::now();
            if now >= next_report {
                eprintln!("creation pack pipeline: {:?}", pipeline.progress());
                next_report = now + Duration::from_secs(30);
            }
            anyhow::ensure!(now < deadline, "initial world staging timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        let (generation, world) = match result {
            InitialWorldResult::Ready {
                generation, world, ..
            } => (generation, world),
            InitialWorldResult::Failed { error, .. } => return Err(error),
            InitialWorldResult::Cancelled { .. } => anyhow::bail!("generation was cancelled"),
        };
        let retained = generation
            .pack_snapshot
            .as_ref()
            .context("snapshot missing")?;
        assert!(Arc::ptr_eq(retained, &snapshot.upgrade().unwrap()));
        let StagedWorld::Regular(staged) = &world else {
            anyhow::bail!("unexpected structured stage");
        };
        let world_path = staged.path();
        assert_eq!(
            std::fs::read(world_path.join("datapacks/active/data/example/marker/value.json"))?,
            br#"{"value":"captured"}"#
        );
        assert!(world_path.join("datapacks/disabled/pack.mcmeta").is_file());
        let reader = WorldReader::open(world_path, DimensionId::parse("overworld")?)?;
        let settings = reader.data_pack_settings()?;
        assert_eq!(settings.enabled, ["vanilla", "file/active"]);
        assert_eq!(settings.disabled, ["file/disabled"]);
        drop(reader);

        let version = game.join("versions/26.3");
        let manifest: Value = serde_json::from_slice(&std::fs::read(version.join("26.3.json"))?)?;
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"]
            .as_array()
            .context("libraries missing")?
        {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths)?;
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon"))
            .join("bin");
        let source = temp.path().join("CreationPackStageOracle.java");
        std::fs::write(
            &source,
            include_str!("../tests/java/CreationPackStageOracle.java"),
        )?;
        let compiled = Command::new(java.join("javac.exe"))
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-cp")
            .arg(&classpath)
            .arg(&source)
            .output()?;
        anyhow::ensure!(
            compiled.status.success(),
            "Java compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let checked = Command::new(java.join("java.exe"))
            .arg("-cp")
            .arg(&classpath)
            .arg("CreationPackStageOracle")
            .arg(world_path)
            .output()?;
        anyhow::ensure!(
            checked.status.success(),
            "Java pack read failed: {}",
            String::from_utf8_lossy(&checked.stderr)
        );
        assert!(String::from_utf8_lossy(&checked.stdout).contains("CREATION_PACK_STAGE_OK"));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires the user's Minecraft Java Edition 26.3 installation"]
    fn cancelled_initial_world_releases_its_selected_snapshot() -> Result<()> {
        use crate::generation_pipeline::{InitialWorldOptions, InitialWorldResult};
        use native_persistence::world::SavedWorldBorder;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/region-test-temp");
        std::fs::create_dir_all(&root)?;
        let temp = tempfile::Builder::new()
            .prefix("cancel-creation-packs-")
            .tempdir_in(root)?;
        let pack = temp.path().join("active");
        std::fs::create_dir(&pack)?;
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"description":"test","min_format":121,"max_format":121}}"#,
        )?;
        let mut state = State::new(temp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.minecraft_dir = game;
        state.begin_creation_pack_selection();
        state.screen = Screen::Packs;
        state.add_pack(pack.clone());
        state.begin_creation_pack_load()?;
        let deadline = Instant::now() + Duration::from_secs(45);
        while state.creation_pack_load.is_some() && Instant::now() < deadline {
            state.poll_creation_pack_load(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        anyhow::ensure!(
            state.creation_pack_load.is_none(),
            "pack selection timed out"
        );
        anyhow::ensure!(state.error.is_none(), "{:?}", state.error);
        state.creation.seed = crate::chat_input::ChatInput::field("42");
        state.creation.generate_structures = false;
        state.creation.game_rules.spawn_mobs = false;
        let selected = &state.creation_packs.as_ref().unwrap().snapshot;
        let weak = Arc::downgrade(selected);
        let copied = selected.pack_path(std::ffi::OsStr::new("active")).unwrap();
        let mut pipeline = state.start_initial_world(InitialWorldOptions {
            staging_parent: temp.path().to_path_buf(),
            border: SavedWorldBorder::default(),
            player_random_seed: 1234,
            ceiling_spawn_height: None,
            mesh_revision: 1,
            biome_blend: 0,
            last_played_ms: 123,
            region_timestamp: 1,
        })?;
        state.clear_creation_packs();
        drop(state);
        assert!(weak.upgrade().is_some());
        let started = Instant::now();
        pipeline.cancel();
        assert!(started.elapsed() < Duration::from_secs(1));
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(result) = pipeline.poll() {
                match result {
                    InitialWorldResult::Cancelled { generation } => drop(generation),
                    InitialWorldResult::Failed { error, .. } => return Err(error),
                    InitialWorldResult::Ready { .. } => {
                        anyhow::bail!("cancelled world became ready")
                    }
                }
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "cancelled generation did not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(pipeline);
        let deadline = Instant::now() + Duration::from_secs(5);
        while (weak.upgrade().is_some() || copied.exists()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(weak.upgrade().is_none());
        assert!(!copied.exists());
        assert!(pack.join("pack.mcmeta").is_file());
        Ok(())
    }

    #[test]
    fn unchanged_pack_selection_does_not_reload_resources() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.packs = vec![tmp.path().join("a.zip")];
        state.begin_pack_selection();
        state.add_pack(tmp.path().join("b.zip"));
        state.remove_selected_pack();
        state.finish_pack_selection();
        assert!(state.pack_draft.is_none());
        assert!(state.asset_load.is_none());
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn staged_pack_selection_reloads_and_persists_on_close() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let pack = tmp.path().join("pack");
        std::fs::create_dir(&pack).unwrap();
        std::fs::write(
            pack.join("pack.mcmeta"),
            r#"{"pack":{"description":"test","min_format":[97,1],"max_format":[97,1]}}"#,
        )
        .unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([7, 8, 9, 255]))
            .save(pack.join("pack.png"))
            .unwrap();
        let mut state = State::new(game, Vec::new());
        state.settings_path = Some(tmp.path().join("settings.json"));
        let (audio, _probe) = crate::audio::Audio::test_channel();
        state.audio = Some(audio);
        let wait = |state: &mut State| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while state.asset_load.is_some() && Instant::now() < deadline {
                state.poll_asset_load();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(state.asset_load.is_none(), "resource loading timed out");
            assert!(state.error.is_none(), "{:?}", state.error);
        };
        wait(&mut state);
        let previous = Arc::clone(state.assets.as_ref().unwrap());
        state.begin_pack_selection();
        state.add_pack(pack.clone());
        assert!(state.asset_load.is_none());
        assert!(Arc::ptr_eq(state.assets.as_ref().unwrap(), &previous));
        assert!(state.packs.is_empty());
        state.finish_pack_selection();
        assert!(state.asset_load.is_some());
        wait(&mut state);
        assert_eq!(state.packs, vec![pack.clone()]);
        assert!(state.pack_draft.is_none());
        assert!(!Arc::ptr_eq(state.assets.as_ref().unwrap(), &previous));
        assert_eq!(
            state.assets.as_ref().unwrap().vanilla_pack,
            previous.vanilla_pack
        );
        let saved: Settings =
            serde_json::from_slice(&std::fs::read(state.settings_path.unwrap()).unwrap()).unwrap();
        assert_eq!(saved.resource_packs, vec![pack]);
    }

    #[test]
    fn pack_scan_keeps_changes_made_while_it_was_running() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        let selected = tmp.path().join("selected.zip");
        let added = tmp.path().join("added.zip");
        let other = tmp.path().join("other.zip");
        state.packs = vec![selected.clone()];
        state.pack_draft = Some(state.packs.clone());
        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().to_path_buf(),
            selected_at_start: state.selected_packs().to_vec(),
            result,
        });
        state.selected_pack = Some(0);
        state.remove_selected_pack();
        state.add_pack(added.clone());
        sender
            .send(Ok(PackScan {
                paths: vec![selected.clone(), added, other.clone()],
                ..PackScan::default()
            }))
            .unwrap();
        assert!(state.poll_pack_load());
        assert_eq!(state.available_packs, vec![selected, other]);
    }

    #[test]
    fn pack_scan_loads_list_and_newly_selected_icons_in_background() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("resourcepacks").join("listed");
        let external = tmp.path().join("external");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir(&external).unwrap();
        std::fs::write(folder.join("pack.mcmeta"), "{}").unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([11, 22, 33, 255]))
            .save(folder.join("pack.png"))
            .unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([44, 55, 66, 255]))
            .save(external.join("pack.png"))
            .unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.begin_pack_selection();
        state.add_pack(external.clone());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            state.poll_pack_load();
            if let Some(icons) = &mut state.pack_icons {
                icons.poll();
                if state.pack_load.is_none() && !icons.pending() {
                    break;
                }
            }
            std::thread::yield_now();
        }
        assert!(state.pack_load.is_none());
        let icons = state.pack_icons.as_ref().unwrap();
        assert!(!icons.pending());
        assert_eq!(
            icons.get(&folder).unwrap().get_pixel(0, 0).0,
            [11, 22, 33, 255]
        );
        assert_eq!(
            icons.get(&external).unwrap().get_pixel(0, 0).0,
            [44, 55, 66, 255]
        );
        assert!(state.asset_load.is_none());
    }

    #[test]
    fn pack_icon_clicks_select_remove_and_reorder_the_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        let a = tmp.path().join("a.zip");
        let b = tmp.path().join("b.zip");
        let c = tmp.path().join("c.zip");
        let d = tmp.path().join("d.zip");
        state.packs = vec![a.clone(), b.clone(), c.clone()];
        state.pack_draft = Some(state.packs.clone());
        state.available_packs = vec![d.clone()];
        state.screen = Screen::Packs;
        let mut menu = Menu::new(&mut state);
        menu.size = (320, 280);
        menu.scale = 1;

        let available = pack_row_rect(320, 0, true);
        let available_icon = pack_icon_rect(available);
        assert!(menu.click_pack_row((available.x + 40, available.y + 4)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone()]
        );
        assert!(menu.click_pack_row((available_icon.x, available_icon.y)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone(), d.clone()]
        );

        let top = pack_icon_rect(pack_row_rect(320, 0, false));
        assert!(menu.click_pack_row((top.x + 16, top.y)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone(), d.clone()]
        );
        assert!(menu.click_pack_row((top.x + 16, top.y + 16)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), d.clone(), c.clone()]
        );
        let second = pack_icon_rect(pack_row_rect(320, 1, false));
        assert!(menu.click_pack_row((second.x + 16, second.y)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone(), d.clone()]
        );
        assert!(menu.click_pack_row((top.x, top.y)));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone()]
        );
        assert_eq!(menu.state.available_packs, vec![d]);

        menu.state.selected_pack_scroll = 1;
        let fixed = pack_icon_rect(pack_row_rect(320, 2, false));
        assert!(menu.click_pack_row((fixed.x, fixed.y)));
        assert!(menu.state.selected_pack.is_none());
        assert_eq!(menu.state.packs, vec![a, b, c]);
        assert!(!menu.click_pack_row((fixed.x, fixed.y + 33)));
    }

    #[test]
    fn pack_description_uses_metadata_and_retains_component_styles() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("pack.mcmeta"),
            br#"{"pack":{"description":{"text":"First ","extra":[{"text":"red","color":"red","bold":true}]}}}"#,
        )
        .unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.assets = None;
        state.pack_icons = Some(crate::pack_icon::PackIcons::start(None).unwrap());
        let icons = state.pack_icons.as_mut().unwrap();
        icons.request(tmp.path());
        let deadline = Instant::now() + Duration::from_secs(10);
        while icons.pending() && Instant::now() < deadline {
            icons.poll();
            std::thread::yield_now();
        }
        assert!(!icons.pending());
        let description = state.pack_description(tmp.path()).unwrap();
        assert_eq!(description.len(), 2);
        assert_eq!(description[0].text, "First ");
        assert_eq!(description[0].style.color, Some([128, 128, 128]));
        assert_eq!(description[1].text, "red");
        assert_eq!(description[1].style.color, Some([255, 85, 85]));
        assert!(description[1].style.bold);
    }

    #[test]
    fn pack_description_wraps_at_words_and_keeps_two_styled_lines() {
        use crate::text_component::{Span, Style};
        let canvas = Canvas::new(300, 100);
        let gray = Style {
            color: Some([128, 128, 128]),
            ..Default::default()
        };
        let red = Style {
            color: Some([255, 85, 85]),
            bold: true,
            ..Default::default()
        };
        let spans = [
            Span {
                text: "one ".into(),
                style: gray,
            },
            Span {
                text: "two three".into(),
                style: red,
            },
        ];
        let width = canvas.text_width(None, "one ") + canvas.bold_text_width(None, "two");
        let lines = pack_description_lines(&canvas, None, &spans, width);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            vec![
                spans[0].clone(),
                Span {
                    text: "two".into(),
                    style: red
                }
            ]
        );
        assert_eq!(
            lines[1],
            vec![Span {
                text: "three".into(),
                style: red
            }]
        );
        let multiline = [Span {
            text: "one\ntwo\nthree".into(),
            style: gray,
        }];
        let lines = pack_description_lines(&canvas, None, &multiline, 100);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][0].text, "one");
        assert_eq!(lines[1][0].text, "two");

        let spaces = [Span {
            text: "  hello   world ".into(),
            style: gray,
        }];
        let lines = pack_description_lines(&canvas, None, &spaces, 46);
        assert_eq!(lines[0][0].text, "  hello  ");
        assert_eq!(lines[1][0].text, "world ");

        let trailing_newline = [Span {
            text: "one\n".into(),
            style: gray,
        }];
        let lines = pack_description_lines(&canvas, None, &trailing_newline, 100);
        assert_eq!(lines[0][0].text, "one");
        assert!(lines[1].is_empty());
    }

    #[test]
    fn pack_search_keeps_unfiltered_order_when_selecting_and_reordering() {
        let tmp = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["first", "second", "third", "fourth"]
            .iter()
            .map(|name| tmp.path().join(name))
            .collect();
        for (index, path) in paths.iter().enumerate() {
            std::fs::create_dir(path).unwrap();
            let description = if index == 1 || index == 3 {
                "Blue Stone"
            } else {
                "Grass"
            };
            std::fs::write(
                path.join("pack.mcmeta"),
                format!("{{\"pack\":{{\"description\":\"{description}\"}}}}"),
            )
            .unwrap();
        }
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.packs = vec![paths[0].clone(), paths[3].clone()];
        state.pack_draft = Some(state.packs.clone());
        state.available_packs = vec![paths[1].clone(), paths[2].clone()];
        state.pack_icons = Some(crate::pack_icon::PackIcons::start(None).unwrap());
        state.request_pack_icons();
        state.pack_search.insert("stone");
        state.rebuild_pack_rows();
        assert!(state.available_pack_rows.is_empty());
        assert!(state.selected_pack_rows.is_empty());
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.pack_icons.as_ref().unwrap().pending() && Instant::now() < deadline {
            state.pack_icons.as_mut().unwrap().poll();
            std::thread::yield_now();
        }
        assert!(!state.pack_icons.as_ref().unwrap().pending());
        state.screen = Screen::Packs;
        let mut menu = Menu::new(&mut state);
        menu.size = (640, 360);
        menu.scale = 1;
        menu.state.available_pack_scroll = 9;
        menu.state.selected_pack_scroll = 9;
        menu.clamp_pack_scrolls();
        assert_eq!(menu.state.available_pack_scroll, 0);
        assert_eq!(menu.state.selected_pack_scroll, 0);
        assert_eq!(menu.state.available_pack_rows, [0]);
        assert_eq!(menu.state.selected_pack_rows, [Some(1)]);
        let icon = pack_icon_rect(pack_row_rect(640, 0, true));
        assert!(menu.click_pack_row((icon.x + 1, icon.y + 1)));
        assert_eq!(
            menu.state.selected_packs(),
            &[paths[0].clone(), paths[3].clone(), paths[1].clone()]
        );
        assert_eq!(menu.state.selected_pack_rows, [Some(2), Some(1)]);
        assert!(menu.pack_key(Some(KeyCode::ArrowDown), true));
        assert_eq!(
            menu.state.selected_packs(),
            &[paths[0].clone(), paths[1].clone(), paths[3].clone()]
        );
        assert_eq!(menu.pack_focus, Some(PackFocus::Selected(paths[1].clone())));
        menu.state.pack_search.key(KeyCode::KeyA, true, false);
        menu.state.pack_search.insert("vanilla");
        menu.state.rebuild_pack_rows();
        assert!(menu.state.available_pack_rows.is_empty());
        assert_eq!(menu.state.selected_pack_rows, [None]);
        assert!(menu.click_pack_row((pack_row_rect(640, 0, false).x + 40, 70)));
        assert_eq!(menu.pack_focus, Some(PackFocus::Default));
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn pack_description_wrapping_matches_java_string_splitter() {
        use crate::text_component::{Span, Style};
        use std::process::Command;

        let gray = Style {
            color: Some([128, 128, 128]),
            ..Default::default()
        };
        let red = Style {
            color: Some([255, 85, 85]),
            bold: true,
            ..Default::default()
        };
        let span = |text: &str, style| Span {
            text: text.into(),
            style,
        };
        let samples = [
            vec![span("", gray)],
            vec![span(" ", gray)],
            vec![span("\n", gray)],
            vec![span("\n\n", gray)],
            vec![span("   ", gray)],
            vec![span("one two three", gray)],
            vec![span("  hello   world ", gray)],
            vec![span("123456789", gray)],
            vec![span("alpha\nbeta\ngamma", gray)],
            vec![span("first\tsecond", gray)],
            vec![span("abc-def ghi", gray)],
            vec![span("one two ", gray)],
            vec![span("one\r\ntwo", gray)],
            vec![span("한글 😀Z\u{a0}next", gray)],
            vec![span("one ", gray), span("two three", red)],
            vec![span("  a", red), span("\t bb\n ", gray), span("red", red)],
            vec![
                span("", gray),
                span("first ", red),
                span("", gray),
                span("last", gray),
            ],
        ];
        let widths = [-1, 0, 1, 4, 6, 12, 18, 30, 46, 80, 200];
        let cases: Vec<_> = samples
            .iter()
            .flat_map(|sample| {
                widths.into_iter().map(move |width| {
                    serde_json::json!({
                        "width": width,
                        "spans": sample.iter().map(|span| {
                            let color = span.style.color.unwrap();
                            serde_json::json!({
                                "text": span.text,
                                "bold": span.style.bold,
                                "color": (u32::from(color[0]) << 16)
                                    | (u32::from(color[1]) << 8)
                                    | u32::from(color[2]),
                            })
                        }).collect::<Vec<_>>(),
                    })
                })
            })
            .collect();
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let source = temp.path().join("PackDescriptionWrapOracle.java");
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/PackDescriptionWrapOracle.java"),
        )
        .unwrap();
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("PackDescriptionWrapOracle")
                .arg(&input)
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
        let expected: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(expected.len(), cases.len());
        let canvas = Canvas::new(300, 100);
        for (index, expected_lines) in expected.iter().enumerate() {
            let sample = &samples[index / widths.len()];
            let width = widths[index % widths.len()];
            let actual = pack_description_lines(&canvas, None, sample, width);
            let actual: Vec<Vec<_>> = actual
                .iter()
                .map(|line| {
                    line.iter()
                        .flat_map(|span| {
                            let color = span.style.color.unwrap();
                            let color = (u32::from(color[0]) << 16)
                                | (u32::from(color[1]) << 8)
                                | u32::from(color[2]);
                            span.text
                                .chars()
                                .map(move |ch| (ch, span.style.bold, color))
                        })
                        .collect()
                })
                .collect();
            let expected: Vec<Vec<_>> = expected_lines
                .as_array()
                .unwrap()
                .iter()
                .map(|line| {
                    line.as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|span| {
                            let bold = span["bold"].as_bool().unwrap();
                            let color = span["color"].as_u64().unwrap() as u32;
                            span["text"]
                                .as_str()
                                .unwrap()
                                .chars()
                                .map(move |ch| (ch, bold, color))
                        })
                        .collect()
                })
                .collect();
            assert_eq!(actual, expected, "sample={sample:?}, width={width}");
        }
    }

    #[test]
    fn pack_keyboard_selects_reorders_and_keeps_focus_on_the_same_pack() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        let a = tmp.path().join("a.zip");
        let b = tmp.path().join("b.zip");
        let c = tmp.path().join("c.zip");
        let d = tmp.path().join("d.zip");
        let e = tmp.path().join("e.zip");
        let f = tmp.path().join("f.zip");
        state.packs = vec![a.clone(), b.clone(), c.clone()];
        state.pack_draft = Some(state.packs.clone());
        state.available_packs = vec![d.clone(), e.clone(), f.clone()];
        state.screen = Screen::Packs;
        let mut menu = Menu::new(&mut state);
        menu.size = (320, 240);
        menu.scale = 1;
        menu.focused = Some(ButtonId::PackSearch);

        assert!(menu.pack_tab(false));
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(d.clone())));
        assert!(menu.pack_tab(false));
        assert_eq!(menu.pack_focus, Some(PackFocus::Selected(c.clone())));
        assert!(menu.pack_tab(true));
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(d.clone())));

        let row = pack_row_rect(320, 0, true);
        assert!(menu.click_pack_row((row.x + 40, row.y + 4)));
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(d.clone())));
        assert!(menu.pack_key(Some(KeyCode::ArrowDown), false));
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(e.clone())));
        assert!(menu.pack_key(Some(KeyCode::ArrowDown), true));
        assert_eq!(
            menu.state.available_packs,
            vec![d.clone(), f.clone(), e.clone()]
        );
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(e.clone())));

        assert!(menu.pack_key(Some(KeyCode::Space), false));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone(), e.clone()]
        );
        assert_eq!(menu.pack_focus, Some(PackFocus::Selected(e.clone())));
        assert!(menu.pack_key(Some(KeyCode::ArrowDown), true));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), e.clone(), c.clone()]
        );
        assert_eq!(menu.pack_focus, Some(PackFocus::Selected(e.clone())));
        assert!(menu.pack_key(Some(KeyCode::Enter), false));
        assert_eq!(
            menu.state.selected_packs(),
            &[a.clone(), b.clone(), c.clone()]
        );
        assert_eq!(menu.state.available_packs, vec![e.clone(), d, f]);
        assert_eq!(menu.pack_focus, Some(PackFocus::Available(e)));
        assert_eq!(menu.state.packs, vec![a, b, c]);
    }

    #[test]
    fn pack_keyboard_navigation_scrolls_and_preserves_the_fixed_default() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.packs = (0..5)
            .map(|index| tmp.path().join(index.to_string()))
            .collect();
        state.pack_draft = Some(state.packs.clone());
        state.screen = Screen::Packs;
        let mut menu = Menu::new(&mut state);
        menu.size = (320, 280);
        menu.scale = 1;
        menu.focused = Some(ButtonId::PackSearch);

        assert!(menu.pack_tab(false));
        assert_eq!(
            menu.pack_focus,
            Some(PackFocus::Selected(menu.state.packs[4].clone()))
        );
        for _ in 0..5 {
            assert!(menu.pack_key(Some(KeyCode::ArrowDown), false));
        }
        assert_eq!(menu.pack_focus, Some(PackFocus::Default));
        assert_eq!(menu.state.selected_pack_scroll, 3);
        assert!(menu.pack_key(Some(KeyCode::Enter), false));
        assert!(menu.pack_key(Some(KeyCode::ArrowUp), true));
        assert_eq!(menu.state.selected_packs(), menu.state.packs);
        assert_eq!(menu.pack_focus, Some(PackFocus::Default));
        assert!(menu.pack_key(Some(KeyCode::ArrowUp), false));
        assert_eq!(
            menu.pack_focus,
            Some(PackFocus::Selected(menu.state.packs[0].clone()))
        );
        for _ in 0..4 {
            menu.pack_key(Some(KeyCode::ArrowUp), false);
        }
        assert_eq!(menu.state.selected_pack_scroll, 0);

        assert!(menu.pack_tab(false));
        assert_eq!(menu.focused, Some(ButtonId::AddPackFile));
        assert_eq!(menu.pack_focus, None);
        assert!(menu.pack_tab(true));
        assert!(matches!(menu.pack_focus, Some(PackFocus::Selected(_))));
    }

    #[test]
    fn pack_icon_hover_changes_when_the_pointer_crosses_a_control() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.packs = vec![tmp.path().join("a"), tmp.path().join("b")];
        state.pack_draft = Some(state.packs.clone());
        state.screen = Screen::Packs;
        let mut menu = Menu::new(&mut state);
        menu.size = (320, 240);
        menu.scale = 1;
        let icon = pack_icon_rect(pack_row_rect(320, 0, false));
        let buttons = menu.buttons();
        let remove = menu.hover_target(&buttons, (icon.x + 2, icon.y + 2));
        let down = menu.hover_target(&buttons, (icon.x + 18, icon.y + 20));
        let text = menu.hover_target(&buttons, (icon.x + 40, icon.y + 2));
        assert_eq!(remove.1.unwrap().2, Some(PackIconAction::Unselect));
        assert_eq!(down.1.unwrap().2, Some(PackIconAction::MoveDown));
        assert_eq!(text.1.unwrap().2, None);
        assert_ne!(remove, down);
        assert_ne!(down, text);
    }

    #[test]
    #[ignore = "requires locally installed Minecraft 26.3 assets"]
    fn pack_icon_controls_use_the_installed_hover_sprites() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let assets = MenuAssets::load(&game, &[]).unwrap();
        let mut stack = native_resources::packs::ResourceStack::open(&game).unwrap();
        let vanilla_icon = image::load_from_memory_with_format(
            &stack.vanilla_pack_icon().unwrap().unwrap(),
            image::ImageFormat::Png,
        )
        .unwrap()
        .to_rgba8();
        assert_eq!(assets.vanilla_pack, vanilla_icon);
        let custom = image::RgbaImage::from_pixel(32, 32, image::Rgba([7, 8, 9, 255]));
        let mut custom_canvas = Canvas::new(148, 34);
        draw_pack_row(
            &mut custom_canvas,
            Some(&assets),
            Rect {
                x: 0,
                y: 0,
                w: 148,
                h: 34,
            },
            "test",
            None,
            Some(&custom),
            false,
            false,
            (-1, -1),
            PackControls::Available,
        );
        assert_eq!(custom_canvas.pixels[2 * 148 + 2], 0xff070809);
        let rect = Rect {
            x: 0,
            y: 0,
            w: 148,
            h: 34,
        };
        let render = |cursor| {
            let mut canvas = Canvas::new(148, 34);
            draw_pack_row(
                &mut canvas,
                Some(&assets),
                rect,
                "test",
                None,
                None,
                false,
                false,
                cursor,
                PackControls::Selected {
                    can_move_up: true,
                    can_move_down: true,
                },
            );
            canvas.pixels
        };
        let unselect = render((2, 2));
        let up = render((20, 2));
        let down = render((20, 20));
        let no_control = render((40, 2));
        assert_ne!(unselect, up);
        assert_ne!(up, down);
        assert_ne!(down, no_control);
        let unfocused = render((-1, -1));
        let mut focused = Canvas::new(148, 34);
        draw_pack_row(
            &mut focused,
            Some(&assets),
            rect,
            "test",
            None,
            None,
            false,
            true,
            (-1, -1),
            PackControls::Selected {
                can_move_up: true,
                can_move_down: true,
            },
        );
        assert_ne!(focused.pixels, unfocused);
    }

    #[test]
    #[ignore = "requires Minecraft Java 26.3 and Java 25 JDK"]
    fn pack_icon_hit_regions_match_java() {
        use std::process::Command;

        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let _verified = native_resources::packs::ResourceStack::open(&game).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("PackHitOracle.java");
        std::fs::write(
            &source,
            r#"
import net.minecraft.client.gui.components.SelectableEntry;
public class PackHitOracle implements SelectableEntry {
  public static void main(String[] args) {
    var entry = new PackHitOracle();
    for (int x = -1; x <= 32; x++) for (int y = -1; y <= 32; y++) {
      int mask = (entry.mouseOverIcon(x, y, 32) ? 1 : 0)
          | (entry.mouseOverLeftHalf(x, y, 32) ? 2 : 0)
          | (entry.mouseOverTopRightQuarter(x, y, 32) ? 4 : 0)
          | (entry.mouseOverBottomRightQuarter(x, y, 32) ? 8 : 0);
      System.out.println(mask);
    }
  }
}
"#,
        )
        .unwrap();
        let cp = std::env::join_paths([game.join("versions/26.3/26.3.jar"), temp.path().into()])
            .unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            })
            .join("bin");
        let compile = Command::new(java.join("javac.exe"))
            .arg("-classpath")
            .arg(&cp)
            .arg(source)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let output = Command::new(java.join("java.exe"))
            .arg("-classpath")
            .arg(cp)
            .arg("PackHitOracle")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();
        let icon = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        for x in -1..=32 {
            for y in -1..=32 {
                let mask: u8 = lines.next().unwrap().parse().unwrap();
                assert_eq!(
                    pack_icon_action(PackControls::Available, icon, (x, y)),
                    (mask & 1 != 0).then_some(PackIconAction::Select)
                );
                for can_move_up in [false, true] {
                    for can_move_down in [false, true] {
                        let expected = if mask & 2 != 0 {
                            Some(PackIconAction::Unselect)
                        } else if mask & 4 != 0 && can_move_up {
                            Some(PackIconAction::MoveUp)
                        } else if mask & 8 != 0 && can_move_down {
                            Some(PackIconAction::MoveDown)
                        } else {
                            None
                        };
                        assert_eq!(
                            pack_icon_action(
                                PackControls::Selected {
                                    can_move_up,
                                    can_move_down
                                },
                                icon,
                                (x, y)
                            ),
                            expected,
                            "x={x}, y={y}, up={can_move_up}, down={can_move_down}"
                        );
                    }
                }
            }
        }
        assert!(lines.next().is_none());
    }

    #[test]
    fn failed_language_load_keeps_previous_language() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.language = Some("en_us".into());
        let (sender, result) = mpsc::channel();
        state.asset_load = Some(PendingAssetLoad {
            directory: tmp.path().to_path_buf(),
            packs: Vec::new(),
            kind: AssetLoadKind::ChangeLanguage("ko_kr".into()),
            result: BackgroundResult::new(result),
        });
        sender.send(Err(anyhow::anyhow!("failed reload"))).unwrap();
        assert!(state.poll_asset_load());
        assert_eq!(state.language.as_deref(), Some("en_us"));
        assert!(state.error.unwrap().contains("failed reload"));
    }

    #[test]
    fn escape_from_language_screen_does_not_start_a_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.language = Some("en_us".into());
        state.screen = Screen::Language;
        let mut menu = Menu::new(&mut state);
        menu.cancel_language();
        assert_eq!(menu.state.screen, Screen::Options);
        assert_eq!(menu.state.language.as_deref(), Some("en_us"));
        assert!(menu.state.asset_load.is_none());
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn language_reload_saves_and_applies_without_changing_minecraft_options() {
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let options = std::fs::read(game.join("options.txt")).ok();
        let temp = tempfile::tempdir().unwrap();
        let mut state = State::new_with_language(game.clone(), Vec::new(), Some("en_us".into()));
        state.settings_path = Some(temp.path().join("options.json"));
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state.assets.as_ref().unwrap().locale, "en_us");
        let mut ui = crate::language_ui::LanguageUi::new(state.assets.as_ref().unwrap(), 240);
        ui.search.insert("한국");
        ui.changed_search(240);
        assert!(ui.click(320, 240, (160, 40)));
        assert_eq!(ui.selected(), Some("ko_kr"));
        let mut canvas = Canvas::new(320, 240);
        ui.draw(&mut canvas, state.assets.as_ref().unwrap(), true, true);
        assert!(canvas.pixels.iter().any(|pixel| *pixel != 0));
        state.begin_asset_load(
            game.clone(),
            Vec::new(),
            AssetLoadKind::ChangeLanguage("ko_kr".into()),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.asset_load.is_none());
        assert_eq!(state.assets.as_ref().unwrap().locale, "ko_kr");
        let font = crate::menu_assets::FontOptions {
            uniform: true,
            japanese: true,
        };
        state.begin_asset_load(game.clone(), Vec::new(), AssetLoadKind::ChangeFont(font));
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.asset_load.is_none());
        assert_eq!(state.assets.as_ref().unwrap().font_options, font);
        assert_eq!(state.assets.as_ref().unwrap().locale, "ko_kr");
        let loaded: Settings =
            serde_json::from_slice(&std::fs::read(state.settings_path.as_ref().unwrap()).unwrap())
                .unwrap();
        assert_eq!(loaded.language.as_deref(), Some("ko_kr"));
        assert!(loaded.video.force_unicode_font && loaded.video.japanese_glyph_variants);
        let old_assets = state.assets.as_ref().unwrap().clone();
        std::fs::write(state.settings_path.as_ref().unwrap(), b"{broken").unwrap();
        state.begin_asset_load(
            game.clone(),
            Vec::new(),
            AssetLoadKind::ChangeFont(crate::menu_assets::FontOptions {
                uniform: false,
                japanese: false,
            }),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.video.force_unicode_font && state.video.japanese_glyph_variants);
        assert!(Arc::ptr_eq(state.assets.as_ref().unwrap(), &old_assets));
        assert_eq!(
            std::fs::read(state.settings_path.as_ref().unwrap()).unwrap(),
            b"{broken"
        );
        assert!(state.error.is_some());
        assert_eq!(std::fs::read(game.join("options.txt")).ok(), options);
    }

    #[test]
    fn stale_world_list_is_discarded_after_installation_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        let (sender, result) = mpsc::channel();
        state.world_load = Some(PendingWorldLoad {
            directory: tmp.path().join("old-installation"),
            result,
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        sender
            .send(LoadedWorlds::List(vec![WorldEntry {
                path: tmp.path().join("stale-world"),
                name: "Stale".into(),
                data_version: None,
                last_played: None,
                icon: None,
            }]))
            .unwrap();
        assert!(state.poll_world_load());
        assert!(state.worlds.is_empty());
    }

    #[test]
    fn abandoned_world_scan_stops_before_reading_more_worlds() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        let (finished_tx, finished_rx) = mpsc::sync_channel(1);
        let (result_tx, result) = mpsc::channel();
        let pending = PendingWorldLoad {
            directory: PathBuf::from("old"),
            result,
            cancelled,
        };
        std::thread::spawn(move || {
            let mut reads = 0;
            let result = collect_world_entries(
                [PathBuf::from("first"), PathBuf::from("second")],
                &worker_cancelled,
                |path| {
                    reads += 1;
                    entered_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    Some(WorldEntry {
                        path,
                        name: "World".into(),
                        data_version: None,
                        last_played: None,
                        icon: None,
                    })
                },
            );
            let was_cancelled = result.is_none();
            if let Some(worlds) = result {
                let _ = result_tx.send(LoadedWorlds::List(worlds));
            }
            finished_tx.send((was_cancelled, reads)).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(pending);
        resume_tx.send(()).unwrap();
        assert_eq!(
            finished_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            (true, 1)
        );
    }

    #[test]
    fn stale_pack_list_is_discarded_after_installation_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().join("old"),
            selected_at_start: Vec::new(),
            result,
        });
        sender
            .send(Ok(PackScan {
                paths: vec![tmp.path().join("old-pack.zip")],
                ..PackScan::default()
            }))
            .unwrap();
        assert!(state.poll_pack_load());
        assert!(state.available_packs.is_empty());
    }

    #[test]
    fn background_pack_scan_uses_current_selection_when_results_arrive() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("resourcepacks");
        std::fs::create_dir_all(folder.join("folder")).unwrap();
        std::fs::write(folder.join("folder/pack.mcmeta"), "{}").unwrap();
        std::fs::write(folder.join("a.zip"), "").unwrap();
        std::fs::write(folder.join("ignored.txt"), "").unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.refresh_packs();
        state.packs.push(folder.join("a.zip"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.pack_load.is_some() && Instant::now() < deadline {
            state.poll_pack_load();
            std::thread::yield_now();
        }
        assert!(state.pack_load.is_none());
        assert_eq!(state.available_packs, vec![folder.join("folder")]);
    }

    #[test]
    fn repeated_pack_scans_add_and_remove_files_without_resetting_the_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("resourcepacks");
        std::fs::create_dir(&folder).unwrap();
        let selected = folder.join("selected.zip");
        let removed = folder.join("removed.zip");
        let added = folder.join("added.zip");
        let external = tmp.path().join("external.zip");
        for path in [&selected, &removed, &external] {
            std::fs::write(path, b"pack").unwrap();
        }
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.pack_draft = Some(vec![selected.clone(), external.clone()]);
        state.selected_pack = Some(1);
        let wait = |state: &mut State| {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut changed = false;
            while state.pack_load.is_some() && Instant::now() < deadline {
                changed |= state.poll_pack_load();
                std::thread::yield_now();
            }
            assert!(state.pack_load.is_none(), "pack scan timed out");
            changed
        };
        state.refresh_packs();
        assert!(wait(&mut state));
        assert_eq!(state.available_packs, [removed.clone()]);

        std::fs::remove_file(&removed).unwrap();
        std::fs::remove_file(&selected).unwrap();
        std::fs::write(&added, b"new pack").unwrap();
        state.refresh_packs();
        assert!(wait(&mut state));
        assert_eq!(state.available_packs, [added]);
        assert_eq!(state.selected_packs(), &[external]);
        assert_eq!(state.selected_pack, Some(0));

        state.refresh_packs();
        assert!(!wait(&mut state), "unchanged scan must not redraw the menu");
    }

    #[test]
    fn pack_scan_detects_selected_archive_and_folder_metadata_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("resourcepacks");
        std::fs::create_dir(&folder).unwrap();
        let archive = folder.join("selected.zip");
        let unpacked = folder.join("unpacked");
        std::fs::write(&archive, b"one").unwrap();
        std::fs::create_dir(&unpacked).unwrap();
        std::fs::write(unpacked.join("pack.mcmeta"), b"one").unwrap();
        let initial = scan_resource_packs(tmp.path()).unwrap();
        std::fs::write(unpacked.join("pack.mcmeta"), b"a longer description").unwrap();
        let modified = scan_resource_packs(tmp.path()).unwrap();
        assert_ne!(initial.stamps[&unpacked], modified.stamps[&unpacked]);

        let mut state = State::new(tmp.path().to_path_buf(), vec![archive.clone()]);
        state.asset_load = None;
        state.pack_draft = Some(vec![archive.clone()]);
        let wait = |state: &mut State| {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut changed = false;
            while state.pack_load.is_some() && Instant::now() < deadline {
                changed |= state.poll_pack_load();
                std::thread::yield_now();
            }
            assert!(state.pack_load.is_none(), "pack scan timed out");
            changed
        };
        state.refresh_packs();
        wait(&mut state);
        assert!(!state.pack_contents_changed);

        std::fs::write(&archive, b"a different archive").unwrap();
        state.refresh_packs();
        assert!(wait(&mut state));
        assert!(state.pack_contents_changed);
        state.finish_pack_selection();
        assert!(state.asset_load.as_ref().is_some_and(|load| {
            matches!(load.kind, AssetLoadKind::ChangePacks(_)) && load.packs == [archive]
        }));
    }

    #[test]
    fn pack_scan_refreshes_a_changed_description() {
        let tmp = tempfile::tempdir().unwrap();
        let pack = tmp.path().join("resourcepacks").join("folder");
        std::fs::create_dir_all(&pack).unwrap();
        let metadata = pack.join("pack.mcmeta");
        std::fs::write(&metadata, br#"{"pack":{"description":"First"}}"#).unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.asset_load = None;
        state.begin_pack_selection();
        let wait_scan = |state: &mut State| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while state.pack_load.is_some() && Instant::now() < deadline {
                state.poll_pack_load();
                std::thread::yield_now();
            }
            assert!(state.pack_load.is_none(), "pack scan timed out");
        };
        let wait_description = |state: &mut State, expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let icons = state.pack_icons.as_mut().unwrap();
                icons.poll();
                if icons
                    .description(&pack)
                    .is_some_and(|spans| spans.first().is_some_and(|span| span.text == expected))
                {
                    break;
                }
                assert!(Instant::now() < deadline, "description did not update");
                std::thread::yield_now();
            }
        };
        wait_scan(&mut state);
        wait_description(&mut state, "First");
        std::fs::write(
            &metadata,
            br#"{"pack":{"description":"Second description"}}"#,
        )
        .unwrap();
        state.refresh_packs();
        wait_scan(&mut state);
        wait_description(&mut state, "Second description");
    }

    #[test]
    fn pack_scan_waits_for_an_active_pack_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.pack_draft = Some(Vec::new());
        state.begin_asset_load(
            tmp.path().to_path_buf(),
            Vec::new(),
            AssetLoadKind::ChangePacks(None),
        );
        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().to_path_buf(),
            selected_at_start: Vec::new(),
            result,
        });
        let available = tmp.path().join("resourcepacks").join("added.zip");
        sender
            .send(Ok(PackScan {
                paths: vec![available.clone()],
                ..PackScan::default()
            }))
            .unwrap();
        assert!(!state.poll_pack_load());
        assert!(state.pack_load.is_some());
        state.asset_load = None;
        assert!(state.poll_pack_load());
        assert_eq!(state.available_packs, [available]);
    }

    #[test]
    fn pack_scan_reports_directory_errors() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("resourcepacks"), b"not a directory").unwrap();
        assert!(scan_resource_packs(tmp.path()).is_err());
    }

    #[test]
    fn failed_or_stale_pack_scans_do_not_discard_in_progress_choices() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("resourcepacks");
        let selected = local.join("selected.zip");
        let added = local.join("added.zip");
        let available = local.join("available.zip");
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.pack_draft = Some(vec![selected.clone()]);
        state.available_packs = vec![available.clone()];
        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().to_path_buf(),
            selected_at_start: vec![selected.clone()],
            result,
        });
        state.add_pack(added.clone());
        sender
            .send(Ok(PackScan {
                paths: vec![available.clone()],
                ..PackScan::default()
            }))
            .unwrap();
        assert!(state.poll_pack_load());
        assert_eq!(state.selected_packs(), &[selected.clone(), added.clone()]);
        assert_eq!(state.available_packs, [available.clone()]);

        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().to_path_buf(),
            selected_at_start: vec![selected.clone(), added.clone()],
            result,
        });
        state.selected_pack = Some(1);
        state.remove_selected_pack();
        sender
            .send(Ok(PackScan {
                paths: vec![available.clone()],
                ..PackScan::default()
            }))
            .unwrap();
        assert!(state.poll_pack_load());
        assert_eq!(state.selected_packs(), &[selected.clone()]);
        assert_eq!(state.available_packs, [added.clone(), available.clone()]);

        let (sender, result) = mpsc::channel();
        state.pack_load = Some(PendingPackLoad {
            directory: tmp.path().to_path_buf(),
            selected_at_start: vec![selected.clone()],
            result,
        });
        sender
            .send(Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "cannot scan",
            )))
            .unwrap();
        assert!(state.poll_pack_load());
        assert_eq!(state.selected_packs(), &[selected]);
        assert_eq!(state.available_packs, [added, available]);
        assert!(state.error.as_deref().unwrap().contains("cannot scan"));
    }

    #[test]
    fn background_world_list_is_sorted_by_last_played() {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::nbt::{self, NamedTag, Tag};
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        for (folder, name, timestamp) in [("one", "Older", 10), ("two", "Newer", 20)] {
            let path = tmp.path().join("saves").join(folder);
            std::fs::create_dir_all(&path).unwrap();
            let level = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![(
                    "Data".into(),
                    Tag::Compound(vec![
                        ("DataVersion".into(), Tag::Int(5023)),
                        ("LevelName".into(), Tag::String(name.into())),
                        ("LastPlayed".into(), Tag::Long(timestamp)),
                    ]),
                )]),
            };
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(&level).unwrap()).unwrap();
            std::fs::write(path.join("level.dat"), encoder.finish().unwrap()).unwrap();
        }
        let mut state = State::new(tmp.path().to_path_buf(), Vec::new());
        state.refresh_worlds();
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.world_load.is_some() && Instant::now() < deadline {
            state.poll_world_load();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.world_load.is_none());
        assert_eq!(
            state
                .worlds
                .iter()
                .map(|world| world.name.as_str())
                .collect::<Vec<_>>(),
            ["Newer", "Older"]
        );
    }

    #[test]
    #[ignore = "requires the locally installed Minecraft 26.3 assets"]
    fn invalid_saved_pack_loads_default_resources_in_background() {
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let mut state = State::new(directory, vec![tmp.path().join("missing.zip")]);
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.asset_load.is_some() && Instant::now() < deadline {
            state.poll_asset_load();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.asset_load.is_none());
        assert!(state.assets.is_some());
        assert_eq!(state.screen, Screen::Title);
        assert!(state.packs.is_empty());
        assert!(
            state
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("saved resource packs")
        );
    }

    #[test]
    fn launch_options_reach_menu_asset_loading() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("old");
        let new = temp.path().join("new");
        let pack = temp.path().join("pack.zip");
        let settings = Settings {
            minecraft_dir: Some(old.clone()),
            resource_packs: vec![temp.path().join("old.zip")],
            ..Default::default()
        };
        let options = crate::launch_options::LaunchOptions {
            minecraft_dir: Some(new.clone()),
            resource_packs: Some(vec![pack.clone()]),
        };
        let state = State::from_settings(settings, options);
        let pending = state.asset_load.as_ref().unwrap();
        assert_eq!(pending.directory, new);
        assert_eq!(pending.packs, [pack]);
        assert!(matches!(state.screen, Screen::Loading));
    }

    #[test]
    fn world_list_sorts_equal_dates_by_folder_and_missing_dates_as_zero() {
        let mut worlds: Vec<_> = [
            ("lower", "A display name", Some(50)),
            ("Upper", "Z display name", Some(50)),
            ("negative", "negative", Some(-1)),
            ("missing", "missing", None),
            ("zero", "zero", Some(0)),
            ("😀", "emoji", Some(50)),
            ("\u{e000}", "private-use", Some(50)),
        ]
        .into_iter()
        .map(|(folder, name, last_played)| WorldEntry {
            path: PathBuf::from(folder),
            name: name.into(),
            data_version: None,
            last_played,
            icon: None,
        })
        .collect();
        worlds.sort_by(WorldEntry::compare);
        assert_eq!(
            worlds
                .iter()
                .map(|world| world.path.to_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "Upper", "lower", "😀", "\u{e000}", "missing", "zero", "negative"
            ]
        );
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn world_list_order_matches_java_level_summary() {
        use std::process::Command;
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME").or_else(|| std::env::var_os("JAVA_HOME")).map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon")).join("bin");
        let source = temp.path().join("WorldListOrderOracle.java");
        let output = temp.path().join("order.json");
        std::fs::write(
            &source,
            include_str!("../tests/java/WorldListOrderOracle.java"),
        )
        .unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("WorldListOrderOracle")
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
        let ids = [
            "Zebra", "apple", "Apple", "\u{e000}", "😀", "한글", "old", "no-date", "zero", "future",
        ];
        let times = [
            Some(50),
            Some(50),
            Some(50),
            Some(50),
            Some(50),
            Some(50),
            Some(-10),
            None,
            Some(0),
            Some(100),
        ];
        let worlds: Vec<_> = ids
            .into_iter()
            .zip(times)
            .enumerate()
            .map(|(i, (id, last_played))| WorldEntry {
                path: PathBuf::from(id),
                name: format!("display {}", 10 - i),
                data_version: Some(5023),
                last_played,
                icon: None,
            })
            .collect();
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(rows.len(), 100);
        for row in rows {
            let a = &worlds[row["left"].as_u64().unwrap() as usize];
            let b = &worlds[row["right"].as_u64().unwrap() as usize];
            assert_eq!(
                a.compare(b) as i32,
                row["order"].as_i64().unwrap() as i32,
                "{} {}",
                a.path.display(),
                b.path.display()
            );
        }
    }

    #[test]
    fn world_list_uses_the_saved_name_and_last_played_time() {
        use flate2::{Compression, write::GzEncoder};
        use native_persistence::nbt::{self, NamedTag, Tag};
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        for (saved, expected) in [
            (Tag::Long(123456), Some(123456)),
            (Tag::Int(-42), Some(-42)),
            (Tag::Double(4.9), Some(4)),
            (Tag::String("invalid".into()), None),
        ] {
            let level = NamedTag {
                name: "".into(),
                value: Tag::Compound(vec![(
                    "Data".into(),
                    Tag::Compound(vec![
                        ("DataVersion".into(), Tag::Int(5023)),
                        ("LevelName".into(), Tag::String("한글 월드".into())),
                        ("LastPlayed".into(), saved),
                    ]),
                )]),
            };
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&nbt::write(&level).unwrap()).unwrap();
            std::fs::write(temp.path().join("level.dat"), encoder.finish().unwrap()).unwrap();
            let world = WorldEntry::read(temp.path().to_path_buf());
            assert_eq!(world.name, "한글 월드");
            assert_eq!(world.data_version, Some(5023));
            assert_eq!(world.last_played, expected);
        }
    }

    #[test]
    fn pack_selection_requires_valid_metadata() {
        let temp = tempfile::tempdir().unwrap();
        assert!(crate::pack_metadata::validate(temp.path()).is_err());
        std::fs::write(
            temp.path().join("pack.mcmeta"),
            br#"{"pack":{"description":"Test","pack_format":1}}"#,
        )
        .unwrap();
        assert!(crate::pack_metadata::validate(temp.path()).is_ok());
    }

    #[test]
    fn hover_layout_cache_matches_current_buttons_and_invalidates() {
        let mut state = State::new(PathBuf::new(), Vec::new());
        state.asset_load = None;
        for screen in [
            Screen::Title,
            Screen::Options,
            Screen::Video,
            Screen::Sound,
            Screen::Packs,
        ] {
            state.screen = screen;
            let mut menu = Menu::new(&mut state);
            menu.size = (1280, 720);
            menu.scale = gui_scale(1280, 720);
            let cached = menu.hover_buttons();
            assert!(Rc::ptr_eq(&cached, &menu.hover_buttons()));
            menu.invalidate_overlay();
            assert!(Rc::ptr_eq(&cached, &menu.hover_buttons()));
            let fresh = menu.buttons();
            for y in (0..240).step_by(7) {
                for x in (0..427).step_by(11) {
                    assert_eq!(
                        menu.hover_target(&cached, (x, y)),
                        menu.hover_target(&fresh, (x, y)),
                        "{screen:?} at {x},{y}"
                    );
                }
            }
            menu.size = (800, 600);
            menu.update_gui_scale();
            menu.invalidate();
            let resized = menu.hover_buttons();
            assert!(!Rc::ptr_eq(&cached, &resized));
            let fresh = menu.buttons();
            for y in (0..300).step_by(11) {
                for x in (0..400).step_by(13) {
                    assert_eq!(
                        menu.hover_target(&resized, (x, y)),
                        menu.hover_target(&fresh, (x, y)),
                        "resized {screen:?} at {x},{y}"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "performance measurement using the locally installed Minecraft 26.3 assets"]
    fn measure_menu_hover_layout_reuse() {
        use std::hint::black_box;
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let assets = Arc::new(MenuAssets::load(&directory, &[]).unwrap());
        let mut state = State::new(directory, Vec::new());
        state.asset_load = None;
        state.assets = Some(assets);
        for screen in [
            Screen::Title,
            Screen::Options,
            Screen::Video,
            Screen::Sound,
            Screen::Packs,
        ] {
            state.screen = screen;
            let mut menu = Menu::new(&mut state);
            menu.size = (1920, 1080);
            menu.scale = gui_scale(1920, 1080);
            let positions: Vec<_> = (0..5000)
                .map(|i| ((i * 17 % 640) as i32, (i * 11 % 360) as i32))
                .collect();
            let start = Instant::now();
            let mut old_changes = 0;
            for pair in positions.windows(2) {
                let old = menu.hover_target(&menu.buttons(), black_box(pair[0]));
                let new = menu.hover_target(&menu.buttons(), black_box(pair[1]));
                old_changes += usize::from(old != new);
            }
            let old_time = start.elapsed();
            let start = Instant::now();
            let mut new_changes = 0;
            for pair in positions.windows(2) {
                let buttons = menu.buttons();
                let old = menu.hover_target(&buttons, black_box(pair[0]));
                let new = menu.hover_target(&buttons, black_box(pair[1]));
                new_changes += usize::from(old != new);
            }
            let new_time = start.elapsed();
            assert_eq!(old_changes, new_changes, "{screen:?}");
            let start = Instant::now();
            let mut cached_changes = 0;
            for pair in positions.windows(2) {
                let buttons = menu.hover_buttons();
                let old = menu.hover_target(&buttons, black_box(pair[0]));
                let new = menu.hover_target(&buttons, black_box(pair[1]));
                if old != new {
                    cached_changes += 1;
                    menu.invalidate_overlay();
                }
            }
            let cached_time = start.elapsed();
            assert_eq!(old_changes, cached_changes, "{screen:?}");
            println!(
                "Menu hover hit tests: screen={screen:?} events={} separate-layouts={old_time:?} shared-layout={new_time:?} cached-layout={cached_time:?}",
                positions.len() - 1
            );
        }
    }

    #[test]
    #[ignore = "performance measurement using the locally installed Minecraft 26.3 assets"]
    fn measure_menu_frame_cost() {
        use std::{hint::black_box, time::Instant};
        let directory = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minecraft_dir().unwrap());
        let started = Instant::now();
        let assets = MenuAssets::load(&directory, &[]).unwrap();
        let load = started.elapsed();
        let (width, height) = (1280_u32, 720_u32);
        let scale = gui_scale(width, height);
        let (lw, lh) = (width / scale, height / scale);
        let mut destination = vec![0_u32; (width * height) as usize];
        let mut panorama_times = Vec::new();
        let mut scale_times = Vec::new();
        let mut blur_times = Vec::new();
        for frame in 0..80 {
            let mut canvas = Canvas::new(lw, lh);
            let now = Instant::now();
            canvas.panorama(
                &assets.panorama,
                &assets.panorama_overlay,
                frame as f32 / 60.0,
            );
            panorama_times.push(now.elapsed());
            let now = Instant::now();
            expand_canvas(&canvas, &mut destination, width, scale);
            black_box(&destination);
            scale_times.push(now.elapsed());
            let now = Instant::now();
            canvas.blur();
            blur_times.push(now.elapsed());
        }
        let report = |values: &mut Vec<std::time::Duration>| {
            values.sort_unstable();
            (values[values.len() / 2], values[values.len() * 95 / 100])
        };
        println!(
            "asset load: {load:?}; panorama median/p95: {:?}; upscale median/p95: {:?}; blur median/p95: {:?}",
            report(&mut panorama_times),
            report(&mut scale_times),
            report(&mut blur_times)
        );
    }
}
