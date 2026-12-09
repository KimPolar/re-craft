//! Load pack-list icons and descriptions away from the menu thread.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use image::{ImageFormat, ImageReader, RgbaImage, imageops::FilterType};

const MAX_ICON_BYTES: u64 = 64 * 1024 * 1024;
const MAX_METADATA_BYTES: u64 = 1024 * 1024;
const MAX_RESULTS_PER_POLL: usize = 64;

#[derive(Default)]
struct PackDisplay {
    icon: Option<RgbaImage>,
    description: Option<Vec<crate::text_component::Span>>,
    search: Option<crate::pack_search::PackSearchText>,
}

pub(crate) struct PackIcons {
    requests: mpsc::Sender<PathBuf>,
    results: mpsc::Receiver<(PathBuf, PackDisplay)>,
    pending: HashSet<PathBuf>,
    icons: HashMap<PathBuf, PackDisplay>,
}

impl PackIcons {
    pub fn start(assets: Option<Arc<crate::menu_assets::MenuAssets>>) -> std::io::Result<Self> {
        let (requests, incoming) = mpsc::channel::<PathBuf>();
        let (outgoing, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("resource-pack-icons".into())
            .spawn(move || {
                while let Ok(path) = incoming.recv() {
                    let display = read_display(&path, assets.as_deref());
                    if outgoing.send((path, display)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests,
            results,
            pending: HashSet::new(),
            icons: HashMap::new(),
        })
    }

    pub fn request(&mut self, path: &Path) {
        if self.icons.contains_key(path) || !self.pending.insert(path.to_path_buf()) {
            return;
        }
        if self.requests.send(path.to_path_buf()).is_err() {
            self.pending.remove(path);
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        // Keep a large pack collection from monopolizing one menu update.
        for _ in 0..MAX_RESULTS_PER_POLL {
            match self.results.try_recv() {
                Ok((path, display)) => {
                    self.pending.remove(&path);
                    changed |= display.icon.is_some() || display.description.is_some();
                    self.icons.insert(path, display);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending.clear();
                    break;
                }
            }
        }
        changed
    }

    pub fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn get(&self, path: &Path) -> Option<&RgbaImage> {
        self.icons
            .get(path)
            .and_then(|display| display.icon.as_ref())
    }

    pub fn description(&self, path: &Path) -> Option<&[crate::text_component::Span]> {
        self.icons
            .get(path)
            .and_then(|display| display.description.as_deref())
    }

    pub fn search_text(&self, path: &Path) -> Option<&crate::pack_search::PackSearchText> {
        self.icons
            .get(path)
            .and_then(|display| display.search.as_ref())
    }
}

fn read_limited(reader: impl Read, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn read_display(path: &Path, assets: Option<&crate::menu_assets::MenuAssets>) -> PackDisplay {
    let (icon, metadata) = if path.is_dir() {
        (
            File::open(path.join("pack.png"))
                .ok()
                .and_then(|file| read_limited(file, MAX_ICON_BYTES)),
            File::open(path.join("pack.mcmeta"))
                .ok()
                .and_then(|file| read_limited(file, MAX_METADATA_BYTES)),
        )
    } else if let Ok(mut archive) =
        File::open(path).and_then(|file| zip::ZipArchive::new(file).map_err(std::io::Error::other))
    {
        let icon = archive
            .by_name("pack.png")
            .ok()
            .and_then(|file| read_limited(file, MAX_ICON_BYTES));
        let metadata = archive
            .by_name("pack.mcmeta")
            .ok()
            .and_then(|file| read_limited(file, MAX_METADATA_BYTES));
        (icon, metadata)
    } else {
        return PackDisplay::default();
    };
    let component = metadata
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|json| {
            crate::enchantment_tooltip::component(json.get("pack")?.get("description")?)
        });
    let translate = |key: &str, fallback: &str| {
        assets.map_or_else(
            || fallback.to_owned(),
            |assets| assets.translate(key, fallback).to_owned(),
        )
    };
    let text = component
        .as_ref()
        .and_then(|component| crate::text_component::resolve_plain(component, translate))
        .unwrap_or_default();
    let description = component.as_ref().and_then(|component| {
        let base = crate::text_component::Style {
            color: Some([128, 128, 128]),
            ..Default::default()
        };
        crate::text_component::resolve_with_style(component, base, translate)
    });
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let search = Some(crate::pack_search::PackSearchText::new(
        &format!("file/{title}"),
        &title,
        &text,
    ));
    PackDisplay {
        icon: icon.and_then(decode_icon),
        description,
        search,
    }
}

fn decode_icon(bytes: Vec<u8>) -> Option<RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.to_rgba8();
    Some(image::imageops::resize(&image, 32, 32, FilterType::Nearest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        time::{Duration, Instant},
    };

    fn png(color: [u8; 4]) -> Vec<u8> {
        let image = RgbaImage::from_pixel(4, 4, image::Rgba(color));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn folder_and_zip_icons_load_with_a_missing_icon_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("pack.png"), png([10, 20, 30, 255])).unwrap();
        std::fs::write(
            folder.join("pack.mcmeta"),
            br#"{"pack":{"description":{"text":"Folder pack"}}}"#,
        )
        .unwrap();
        let archive = temp.path().join("pack.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("pack.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&png([40, 50, 60, 255])).unwrap();
        zip.start_file("pack.mcmeta", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"pack":{"description":"Archive pack"}}"#)
            .unwrap();
        zip.finish().unwrap();
        let missing = temp.path().join("missing");
        std::fs::create_dir(&missing).unwrap();
        let mut icons = PackIcons::start(None).unwrap();
        for path in [&folder, &archive, &missing, &folder] {
            icons.request(path);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while icons.pending() && Instant::now() < deadline {
            icons.poll();
            std::thread::yield_now();
        }
        assert!(!icons.pending());
        assert_eq!(
            icons.get(&folder).unwrap().get_pixel(0, 0).0,
            [10, 20, 30, 255]
        );
        assert_eq!(
            icons.get(&archive).unwrap().get_pixel(31, 31).0,
            [40, 50, 60, 255]
        );
        assert!(icons.get(&missing).is_none());
        assert_eq!(icons.description(&folder).unwrap()[0].text, "Folder pack");
        assert_eq!(icons.description(&archive).unwrap()[0].text, "Archive pack");
        assert!(icons.description(&missing).is_none());
        assert_eq!(icons.icons.len(), 3);
        icons.request(&missing);
        assert!(!icons.pending());
    }

    #[test]
    fn corrupt_png_uses_the_fallback() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("pack.png"), b"not a png").unwrap();
        assert!(read_display(temp.path(), None).icon.is_none());
    }

    #[test]
    fn description_without_icon_notifies_the_menu() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("pack.mcmeta"),
            br#"{"pack":{"description":"Text only"}}"#,
        )
        .unwrap();
        let mut icons = PackIcons::start(None).unwrap();
        icons.request(temp.path());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut changed = false;
        while icons.pending() && Instant::now() < deadline {
            changed |= icons.poll();
            std::thread::yield_now();
        }
        assert!(!icons.pending());
        assert!(changed);
        assert!(icons.get(temp.path()).is_none());
        assert_eq!(icons.description(temp.path()).unwrap()[0].text, "Text only");
    }

    #[test]
    fn search_keeps_legacy_codes_from_the_component_text() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("pack.mcmeta"),
            "{\"pack\":{\"description\":\"Before §aGreen\"}}",
        )
        .unwrap();
        let display = read_display(temp.path(), None);
        let search = display.search.unwrap();
        assert!(crate::pack_search::PackQuery::new("agreen").matches(&search));
        assert_eq!(
            display
                .description
                .unwrap()
                .iter()
                .map(|span| span.text.as_str())
                .collect::<String>(),
            "Before Green"
        );
    }

    #[test]
    fn oversized_metadata_does_not_hide_a_valid_icon() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("pack.png"), png([1, 2, 3, 255])).unwrap();
        std::fs::write(
            temp.path().join("pack.mcmeta"),
            vec![b' '; MAX_METADATA_BYTES as usize + 1],
        )
        .unwrap();
        let display = read_display(temp.path(), None);
        assert_eq!(display.icon.unwrap().get_pixel(0, 0).0, [1, 2, 3, 255]);
        assert!(display.description.is_none());
    }

    #[test]
    fn many_icon_results_are_drained_over_multiple_polls() {
        let (requests, _incoming) = mpsc::channel();
        let (outgoing, results) = mpsc::channel();
        let pending: HashSet<_> = (0..130)
            .map(|index| PathBuf::from(index.to_string()))
            .collect();
        for path in &pending {
            outgoing
                .send((
                    path.clone(),
                    PackDisplay {
                        icon: Some(RgbaImage::new(32, 32)),
                        description: None,
                        search: None,
                    },
                ))
                .unwrap();
        }
        let mut icons = PackIcons {
            requests,
            results,
            pending,
            icons: HashMap::new(),
        };
        assert!(icons.poll());
        assert_eq!(icons.icons.len(), 64);
        assert!(icons.pending());
        assert!(icons.poll());
        assert!(icons.poll());
        assert!(!icons.pending());
        assert_eq!(icons.icons.len(), 130);
    }
}
