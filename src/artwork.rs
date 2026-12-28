use crate::style;
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureId};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::SystemTime,
};

type Loaded = (PathBuf, Option<(ColorImage, Color32, ColorImage)>);

struct CachedCover {
    texture: Option<TextureHandle>,
    accent: Option<Color32>,
    glow: Option<TextureHandle>,
    used_at: u64,
}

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

/// The full-size cover behind the small copy at `thumbnail`, square, for the big views. It reads
/// files and decodes them, so it is for worker threads.
pub fn full_square(thumbnail: &Path, track: &Path) -> Option<ColorImage> {
    skratch::library::full_cover(thumbnail, track)
        .and_then(|bytes| decode(&bytes))
        .map(|image| colour_image(&square(&image, LARGE)))
}

pub struct Artwork {
    requests: SyncSender<PathBuf>,
    results: Receiver<Loaded>,
    pending: HashSet<PathBuf>,
    covers: HashMap<PathBuf, CachedCover>,
    /// Oldest first. A cover's last use identifies its place without searching by path.
    order: BTreeMap<u64, PathBuf>,
    used_at: u64,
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
                        let accent = style::dominant(image.pixels.iter().copied());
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
            covers: HashMap::new(),
            order: BTreeMap::new(),
            used_at: 0,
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
        if let Some(cover) = self.covers.remove(path) {
            self.order.remove(&cover.used_at);
        }
        self.stamps.remove(path);
    }

    pub fn drain(&mut self, ctx: &egui::Context) {
        let shown = self.touched.max(KEEP / 2);
        self.touched = 0;
        while let Ok((path, image)) = self.results.try_recv() {
            self.pending.remove(&path);
            let (texture, accent, glow) = match image {
                Some((image, accent, glow)) => {
                    let glow = ctx.load_texture(
                        format!("glow:{}", path.display()),
                        glow,
                        egui::TextureOptions::LINEAR,
                    );
                    let texture = ctx.load_texture(
                        path.to_string_lossy(),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    (Some(texture), Some(accent), Some(glow))
                }
                None => (None, None, None),
            };
            self.used_at += 1;
            self.covers.insert(
                path.clone(),
                CachedCover {
                    texture,
                    accent,
                    glow,
                    used_at: self.used_at,
                },
            );
            self.order.insert(self.used_at, path);
            // never evict what the last frame showed, or a full page of covers would reload forever
            let limit = KEEP.max(shown * 2);
            while self.order.len() > limit {
                let (_, old) = self.order.pop_first().expect("cache exceeds its limit");
                self.covers.remove(&old);
                self.stamps.remove(&old);
            }
        }
    }

    /// The decoded cover, or `None` while it loads or when the file is not an image.
    pub fn texture(&mut self, path: &Path) -> Option<TextureId> {
        self.touched += 1;
        if let Some(cover) = self.covers.get_mut(path) {
            // Most recently used goes last, so eviction never takes what is on screen.
            if cover.used_at != self.used_at {
                let path = self
                    .order
                    .remove(&cover.used_at)
                    .expect("cached cover has an order");
                self.used_at += 1;
                cover.used_at = self.used_at;
                self.order.insert(cover.used_at, path);
            }
            return cover.texture.as_ref().map(TextureHandle::id);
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
                let image = full_square(&thumb, &track);
                let _ = tx.send(image);
                ctx.request_repaint();
            });
            self.large_job = Some((thumbnail.to_path_buf(), rx));
        }
        self.texture(thumbnail)
    }

    /// The blurred backdrop for a cover that has already been loaded.
    pub fn glow(&self, path: &Path) -> Option<TextureId> {
        self.covers.get(path)?.glow.as_ref().map(TextureHandle::id)
    }

    /// True until the cover has been decoded (or found undecodable).
    pub fn loading(&self, path: &Path) -> bool {
        !self.covers.contains_key(path)
    }

    pub fn accent(&self, path: &Path) -> Option<Color32> {
        self.covers.get(path)?.accent
    }

    /// Paints the cover into `rect`, or a generated sleeve keyed by `seed` when there is none.
    pub fn paint(&mut self, ui: &egui::Ui, rect: egui::Rect, path: Option<&Path>, seed: &str) {
        self.paint_with_seed(ui, rect, path, || seed);
    }

    pub fn paint_with_seed<S: AsRef<str>>(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        path: Option<&Path>,
        seed: impl FnOnce() -> S,
    ) {
        match path.and_then(|path| self.texture(path)) {
            Some(id) => {
                egui::Image::new((id, rect.size()))
                    .corner_radius(6.0)
                    .paint_at(ui, rect);
            }
            None => style::sleeve(ui.painter(), rect, seed().as_ref()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artwork_evicts_in_access_order_including_failed_loads() {
        let ctx = egui::Context::default();
        let mut art = Artwork::new(ctx.clone());
        let paths: Vec<_> = (0..KEEP + 2)
            .map(|i| PathBuf::from(format!("{i}.png")))
            .collect();
        let (loaded, results) = mpsc::sync_channel(paths.len());
        art.results = results;
        for path in &paths[..KEEP] {
            loaded.send((path.clone(), None)).unwrap();
        }
        art.drain(&ctx);

        art.texture(&paths[1]);
        art.texture(&paths[0]);
        art.texture(&paths[0]); // a repeated hit does not create another entry
        for path in &paths[KEEP..] {
            loaded.send((path.clone(), None)).unwrap();
        }
        art.drain(&ctx);
        assert!(!art.loading(&paths[0]));
        assert!(!art.loading(&paths[1]));
        assert!(art.loading(&paths[2]));
        assert!(art.loading(&paths[3]));
        assert_eq!(art.order.len(), KEEP);

        art.forget(&paths[1]);
        assert!(art.loading(&paths[1]));
        assert_eq!(art.order.len(), KEEP - 1);
    }

    #[test]
    fn the_sleeve_seed_is_built_only_for_a_fallback() {
        let ctx = egui::Context::default();
        let mut art = Artwork::new(ctx.clone());
        let path = PathBuf::from("cover.png");
        let color = Color32::WHITE;
        let (loaded, results) = mpsc::sync_channel(1);
        art.results = results;
        loaded
            .send((
                path.clone(),
                Some((
                    ColorImage::filled([1, 1], color),
                    color,
                    ColorImage::filled([1, 1], color),
                )),
            ))
            .unwrap();
        art.drain(&ctx);

        let mut fallback = false;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();
                art.paint_with_seed(ui, rect, Some(&path), || -> &str {
                    panic!("cover is loaded")
                });
                art.paint_with_seed(ui, rect, None, || {
                    fallback = true;
                    "sleeve"
                });
            });
        });
        assert!(fallback);
    }
}
