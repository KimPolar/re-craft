//! Load pack-list icons away from the menu thread.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::mpsc,
};

use image::{ImageFormat, ImageReader, RgbaImage, imageops::FilterType};

const MAX_ICON_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RESULTS_PER_POLL: usize = 64;

pub(crate) struct PackIcons {
    requests: mpsc::Sender<PathBuf>,
    results: mpsc::Receiver<(PathBuf, Option<RgbaImage>)>,
    pending: HashSet<PathBuf>,
    icons: HashMap<PathBuf, Option<RgbaImage>>,
}

impl PackIcons {
    pub fn start() -> std::io::Result<Self> {
        let (requests, incoming) = mpsc::channel::<PathBuf>();
        let (outgoing, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("resource-pack-icons".into())
            .spawn(move || {
                while let Ok(path) = incoming.recv() {
                    let icon = read_icon(&path);
                    if outgoing.send((path, icon)).is_err() {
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
                Ok((path, icon)) => {
                    self.pending.remove(&path);
                    changed |= icon.is_some();
                    self.icons.insert(path, icon);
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
        self.icons.get(path).and_then(Option::as_ref)
    }
}

fn read_icon(path: &Path) -> Option<RgbaImage> {
    let mut bytes = Vec::new();
    if path.is_dir() {
        File::open(path.join("pack.png"))
            .ok()?
            .take(MAX_ICON_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
    } else {
        let mut archive = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
        archive
            .by_name("pack.png")
            .ok()?
            .take(MAX_ICON_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
    }
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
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
        let archive = temp.path().join("pack.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("pack.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&png([40, 50, 60, 255])).unwrap();
        zip.finish().unwrap();
        let missing = temp.path().join("missing");
        std::fs::create_dir(&missing).unwrap();
        let mut icons = PackIcons::start().unwrap();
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
        assert_eq!(icons.icons.len(), 3);
        icons.request(&missing);
        assert!(!icons.pending());
    }

    #[test]
    fn corrupt_png_uses_the_fallback() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("pack.png"), b"not a png").unwrap();
        assert!(read_icon(temp.path()).is_none());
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
                .send((path.clone(), Some(RgbaImage::new(32, 32))))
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
