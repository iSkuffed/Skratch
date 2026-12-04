use crate::style;
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureId};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::SystemTime,
};

type Loaded = (PathBuf, Option<(ColorImage, Color32, ColorImage)>);

/// Pixels a side of the big cover on Now playing; the lists use small copies.
const LARGE: u32 = 1024;

/// The middle square of `image`, at most `side` pixels a side. Covers are shown in squares,
/// and a 16:9 YouTube thumbnail would be squashed.
fn square(image: &image::DynamicImage, side: u32) -> image::DynamicImage {
    let (w, h) = (image.width(), image.height());
    let s = w.min(h);
    image
        .crop_imm((w - s) / 2, (h - s) / 2, s, s)
        .thumbnail(side, side)
}

fn colour_image(image: &image::DynamicImage) -> ColorImage {
    let image = image.to_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    )
}

/// Decodes a cover from memory, refusing absurd sizes.
fn decode(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

pub struct Artwork {
    requests: SyncSender<PathBuf>,
    results: Receiver<Loaded>,
    pending: HashSet<PathBuf>,
    textures: HashMap<PathBuf, Option<TextureHandle>>,
    accents: HashMap<PathBuf, Color32>,
    glows: HashMap<PathBuf, TextureHandle>,
    order: VecDeque<PathBuf>,
    /// File modification time when each cover was requested, to spot covers that changed on disk.
    stamps: HashMap<PathBuf, Option<SystemTime>>,
    /// Covers asked for since the last `drain`, i.e. roughly what one frame shows.
    touched: usize,
    /// The one full-size cover kept, by its small copy's path; `None` when it has none.
    large: Option<(PathBuf, Option<TextureHandle>)>,
    large_job: Option<(PathBuf, Receiver<Option<ColorImage>>)>,
}

/// Textures kept at least; a big window shows more than this, so it also grows with the screen.
const KEEP: usize = 128;

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|meta| meta.modified()).ok()
}

impl Artwork {
    pub fn new(ctx: egui::Context) -> Self {
        let (requests, rx) = mpsc::sync_channel::<PathBuf>(32);
        let (tx, results) = mpsc::sync_channel(32);
        std::thread::spawn(move || {
            while let Ok(path) = rx.recv() {
                let image = image::ImageReader::open(&path)
                    .ok()
                    .and_then(|reader| reader.decode().ok())
                    .map(|image| {
                        let image = square(&image, 256);
                        // The bar is about ten times wider than tall, so a horizontal strip
                        // from the lower middle of the cover fits it without stretching, and
                        // shrunk to a few pixels it becomes a soft glow under linear filtering.
                        let (w, h) = (image.width(), image.height());
                        let glow = image
                            .crop_imm(0, h * 6 / 10, w, (h / 10).max(1))
                            .resize_exact(48, 5, image::imageops::FilterType::Triangle)
                            .to_rgba8();
                        let glow = ColorImage::from_rgba_unmultiplied([48, 5], glow.as_raw());
                        let image = colour_image(&image);
                        let accent = style::dominant(&image);
                        (image, accent, glow)
                    });
                if tx.send((path, image)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self {
            requests,
            results,
            pending: HashSet::new(),
            textures: HashMap::new(),
            accents: HashMap::new(),
            glows: HashMap::new(),
            order: VecDeque::new(),
            stamps: HashMap::new(),
            touched: 0,
            large: None,
            large_job: None,
        }
    }

    /// Drops only the covers whose file changed, so a rescan does not blank the ones on screen.
    pub fn invalidate_changed(&mut self) {
        let changed: Vec<PathBuf> = self
            .stamps
            .iter()
            .filter(|(path, stamp)| modified(path) != **stamp)
            .map(|(path, _)| path.clone())
            .collect();
        for path in changed {
            self.forget(&path);
        }
    }

    fn forget(&mut self, path: &Path) {
        if self.large.as_ref().is_some_and(|(p, _)| p == path) {
            self.large = None;
        }
        self.textures.remove(path);
        self.accents.remove(path);
        self.glows.remove(path);
        self.stamps.remove(path);
        self.order.retain(|p| p != path);
    }

    pub fn drain(&mut self, ctx: &egui::Context) {
        let shown = self.touched.max(KEEP / 2);
        self.touched = 0;
        while let Ok((path, image)) = self.results.try_recv() {
            self.pending.remove(&path);
            let texture = image.map(|(image, accent, glow)| {
                self.accents.insert(path.clone(), accent);
                let name = format!("glow:{}", path.display());
                self.glows.insert(
                    path.clone(),
                    ctx.load_texture(name, glow, egui::TextureOptions::LINEAR),
                );
                ctx.load_texture(path.to_string_lossy(), image, egui::TextureOptions::LINEAR)
            });
            self.textures.insert(path.clone(), texture);
            self.order.push_back(path);
            // never evict what the last frame showed, or a full page of covers would reload forever
            let limit = KEEP.max(shown * 2);
            while self.order.len() > limit {
                if let Some(old) = self.order.pop_front() {
                    self.textures.remove(&old);
                    self.glows.remove(&old);
                    self.accents.remove(&old);
                    self.stamps.remove(&old);
                }
            }
        }
    }

    /// The decoded cover, or `None` while it loads or when the file is not an image.
    pub fn texture(&mut self, path: &Path) -> Option<TextureId> {
        self.touched += 1;
        if let Some(texture) = self.textures.get(path) {
            // Most recently used goes last, so eviction never takes what is on screen.
            if self.order.back().map(PathBuf::as_path) != Some(path)
                && let Some(at) = self.order.iter().position(|p| p == path)
            {
                let path = self.order.remove(at).expect("position is in range");
                self.order.push_back(path);
            }
            return texture.as_ref().map(TextureHandle::id);
        }
        if !self.pending.contains(path) && self.requests.try_send(path.to_path_buf()).is_ok() {
            self.pending.insert(path.to_path_buf());
            self.stamps.insert(path.to_path_buf(), modified(path));
        }
        None
    }

    /// The cover at `thumbnail` at full size, for the big view; the small copy stands in while
    /// it loads and when the song has no bigger picture. Only one is kept.
    pub fn large(
        &mut self,
        ctx: &egui::Context,
        thumbnail: &Path,
        track: &Path,
    ) -> Option<TextureId> {
        if let Some((path, rx)) = &self.large_job
            && path == thumbnail
        {
            let image = match rx.try_recv() {
                Ok(image) => image,
                Err(TryRecvError::Empty) => return self.texture(thumbnail),
                Err(TryRecvError::Disconnected) => None,
            };
            let options = egui::TextureOptions {
                // shown well below 1024 pixels, so mipmaps keep it from shimmering
                mipmap_mode: Some(egui::TextureFilter::Linear),
                ..egui::TextureOptions::LINEAR
            };
            let name = format!("large:{}", thumbnail.display());
            let texture = image.map(|image| ctx.load_texture(name, image, options));
            self.large = Some((thumbnail.to_path_buf(), texture));
            self.large_job = None;
        }
        match &self.large {
            Some((path, texture)) if path == thumbnail => {
                return match texture {
                    Some(texture) => Some(texture.id()),
                    None => self.texture(thumbnail),
                };
            }
            _ => {}
        }
        if self.large_job.as_ref().is_none_or(|(p, _)| p != thumbnail) {
            let (tx, rx) = mpsc::channel();
            let (thumb, track, ctx) = (thumbnail.to_path_buf(), track.to_path_buf(), ctx.clone());
            std::thread::spawn(move || {
                let image = skratch::library::full_cover(&thumb, &track)
                    .and_then(|bytes| decode(&bytes))
                    .map(|image| colour_image(&square(&image, LARGE)));
                let _ = tx.send(image);
                ctx.request_repaint();
            });
            self.large_job = Some((thumbnail.to_path_buf(), rx));
        }
        self.texture(thumbnail)
    }

    /// The blurred backdrop for a cover that has already been loaded.
    pub fn glow(&self, path: &Path) -> Option<TextureId> {
        self.glows.get(path).map(TextureHandle::id)
    }

    /// True until the cover has been decoded (or found undecodable).
    pub fn loading(&self, path: &Path) -> bool {
        !self.textures.contains_key(path)
    }

    pub fn accent(&self, path: &Path) -> Option<Color32> {
        self.accents.get(path).copied()
    }

    /// Paints the cover into `rect`, or a generated sleeve keyed by `seed` when there is none.
    pub fn paint(&mut self, ui: &egui::Ui, rect: egui::Rect, path: Option<&Path>, seed: &str) {
        match path.and_then(|path| self.texture(path)) {
            Some(id) => {
                egui::Image::new((id, rect.size()))
                    .corner_radius(6.0)
                    .paint_at(ui, rect);
            }
            None => style::sleeve(ui.painter(), rect, seed),
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        path: Option<&Path>,
        size: f32,
        seed: &str,
    ) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
        self.paint(ui, rect, path, seed);
        response
    }
}
