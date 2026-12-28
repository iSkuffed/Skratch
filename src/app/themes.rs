//! Themes on the fly: the built-in and user themes, the picker under Look, reloading the chosen
//! theme's file when it changes on disk, and the backdrop a theme can put behind the panels.
use super::Skratch;
use crate::{
    style,
    theme::{self, BackdropKind},
};
use eframe::egui::{self, Color32, ColorImage, CornerRadius, Rect, TextureHandle, pos2};
use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, mpsc},
    time::{Duration, Instant, SystemTime},
};

/// One theme the picker offers.
#[derive(Clone)]
pub struct Entry {
    pub key: String,
    pub name: String,
    /// The user's file; `None` for a built-in theme.
    pub path: Option<PathBuf>,
    stamp: Option<SystemTime>,
}

#[derive(Default)]
pub struct Themes {
    pub list: Vec<Entry>,
    /// What is wrong with the chosen theme, shown under the picker until it is fixed.
    pub error: Option<String>,
    scanned: Option<Instant>,
    /// The chosen theme's file and its modification time when it was last read.
    loaded: Option<(PathBuf, Option<SystemTime>)>,
}

static BUILT_IN_ENTRIES: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    theme::BUILT_IN
        .iter()
        .map(|(key, text)| Entry {
            key: key.to_string(),
            name: theme::parse(text).map(|t| t.name).unwrap_or_default(),
            path: None,
            stamp: None,
        })
        .collect()
});

fn stamp(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|meta| meta.modified()).ok()
}

impl Themes {
    /// Whether the theme in use is a file of the user's, which may be edited at any time.
    pub(super) fn is_file(&self) -> bool {
        self.loaded.is_some()
    }

    /// Lists the built-in themes and the `*.toml` files in `dir`. A user file with a built-in
    /// theme's name takes its place. Files are only read again when they change.
    fn scan(&mut self, dir: &Path) {
        let old = std::mem::take(&mut self.list);
        let mut list = BUILT_IN_ENTRIES.clone();
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        files.sort();
        for path in files {
            let Some(key) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let stamp = stamp(&path);
            let before = old.iter().find(|e| e.path.as_ref() == Some(&path));
            let name = match before {
                Some(entry) if entry.stamp == stamp => entry.name.clone(),
                // a file with a mistake in it keeps the name it had
                _ => theme::load(&path)
                    .map(|t| t.name)
                    .ok()
                    .filter(|name| !name.is_empty())
                    .or_else(|| before.map(|e| e.name.clone()))
                    .unwrap_or_else(|| key.clone()),
            };
            list.retain(|e| e.key != key);
            list.push(Entry {
                key,
                name,
                path: Some(path),
                stamp,
            });
        }
        self.list = list;
        self.scanned = Some(Instant::now());
    }
}

/// The picture behind the panels, when the theme asks for one.
#[derive(Default)]
pub struct Backdrop {
    /// What the picture is made from: the file, the blur and the saturation.
    source: Option<Source<PathBuf>>,
    file: Option<PathBuf>,
    rx: Option<mpsc::Receiver<Option<ColorImage>>>,
    picture: Option<TextureHandle>,
    /// The picture before, fading out under the new one.
    previous: Option<TextureHandle>,
    since: f64,
    gradient: Option<(Vec<Color32>, TextureHandle)>,
    /// Where the backdrop was last painted: the window.
    rect: Option<Rect>,
}

#[derive(Clone, PartialEq)]
enum Source<P> {
    Movie(egui::TextureId),
    File {
        path: P,
        dir: Option<P>,
        blur: u32,
        saturation: u32,
    },
}

impl Source<PathBuf> {
    fn borrowed(&self) -> Source<&Path> {
        match self {
            Self::Movie(id) => Source::Movie(*id),
            Self::File {
                path,
                dir,
                blur,
                saturation,
            } => Source::File {
                path,
                dir: dir.as_deref(),
                blur: *blur,
                saturation: *saturation,
            },
        }
    }
}

impl Source<&Path> {
    fn owned(self) -> Source<PathBuf> {
        match self {
            Self::Movie(id) => Source::Movie(id),
            Self::File {
                path,
                dir,
                blur,
                saturation,
            } => Source::File {
                path: path.to_path_buf(),
                dir: dir.map(Path::to_path_buf),
                blur,
                saturation,
            },
        }
    }
}

fn same_stops(old: &[Color32], new: &[theme::Hex]) -> bool {
    old.iter().copied().eq(new.iter().map(|hex| hex.0))
}

/// `path`'s picture shrunk, blurred and made more colourful. Blurring a 64 px copy is quick
/// and, stretched over the window with linear filtering, looks like a much bigger blur.
fn blurred(path: &Path, blur: f32, saturation: f32) -> Option<ColorImage> {
    let image = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    // A soft wash needs no detail: shrink hard, blur, and let the linear texture filter stretch
    // it. `blur` is measured on a 64 px picture; fewer pixels than that show as streaks.
    let side = if blur > 0.5 { 64 } else { 1600 };
    let small = image.thumbnail(side, side).to_rgba8();
    Some(soften(small, blur, saturation))
}

/// Blurs a small picture (`blur` 0.5 and less leaves it sharp) and makes it more colourful.
pub(super) fn soften(mut small: image::RgbaImage, blur: f32, saturation: f32) -> ColorImage {
    if blur > 0.5 {
        small = image::imageops::blur(&small, blur);
    }
    for px in small.pixels_mut() {
        let [r, g, b, _] = px.0.map(f32::from);
        let grey = 0.299 * r + 0.587 * g + 0.114 * b;
        for (out, c) in px.0.iter_mut().zip([r, g, b]) {
            *out = (grey + (c - grey) * saturation).round().clamp(0.0, 255.0) as u8;
        }
        px.0[3] = 255;
    }
    ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        small.as_raw(),
    )
}

/// A tall strip running through `stops` from top to bottom, to stretch over the window.
fn gradient_image(stops: &[Color32]) -> ColorImage {
    const ROWS: usize = 64;
    let pixels = (0..ROWS)
        .map(|row| {
            let at = row as f32 / (ROWS - 1) as f32 * (stops.len() - 1) as f32;
            let (i, t) = (at.floor() as usize, at.fract());
            let next = stops[(i + 1).min(stops.len() - 1)];
            stops[i].lerp_to_gamma(next, t)
        })
        .collect();
    ColorImage::new([1, ROWS], pixels)
}

/// The part of a `size` picture that covers `rect` without stretching, in texture coordinates.
pub(super) fn cover_uv(size: egui::Vec2, rect: Rect) -> Rect {
    let scale = (rect.width() / size.x).max(rect.height() / size.y);
    let seen = rect.size() / scale / size;
    Rect::from_center_size(pos2(0.5, 0.5), seen)
}

impl Skratch {
    pub(super) fn themes_folder(&self) -> PathBuf {
        self.data_dir.join("themes")
    }

    /// What Now playing shows for the theme in use: the user's pick for it, else the theme's.
    pub(super) fn now_playing_art(&self) -> theme::Art {
        self.state
            .theme_options
            .get(self.theme_key())
            .and_then(|o| o.now_playing_art)
            .unwrap_or(style::theme().options.now_playing_art)
    }

    /// Sets what Now playing shows, for the theme in use only.
    pub(super) fn set_now_playing_art(&mut self, art: theme::Art) {
        let key = self.theme_key().to_string();
        self.state
            .theme_options
            .entry(key)
            .or_default()
            .now_playing_art = Some(art);
    }

    pub(super) fn theme_key(&self) -> &str {
        if self.state.theme.is_empty() {
            theme::DEFAULT
        } else {
            &self.state.theme
        }
    }

    /// Lists the themes and puts the saved one in use, at startup.
    pub(super) fn start_themes(&mut self) {
        let dir = self.themes_folder();
        self.themes.scan(&dir);
        self.load_theme();
    }

    /// Puts the chosen theme in use. A theme that does not load leaves the look as it was and
    /// says why under the picker.
    pub(super) fn load_theme(&mut self) {
        let key = self.theme_key().to_string();
        let entry = self.themes.list.iter().find(|e| e.key == key);
        let path = entry.and_then(|e| e.path.clone());
        let loaded = match (&path, theme::BUILT_IN.iter().find(|(k, _)| *k == key)) {
            (Some(path), _) => theme::load(path).map_err(|e| {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                format!("{file}, {e}")
            }),
            (None, Some((_, text))) => theme::parse(text),
            (None, None) => Err(format!("there is no theme called \"{key}\"")),
        };
        self.themes.loaded = path.map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        });
        match loaded {
            Ok(theme) => {
                theme::set(theme);
                self.themes.error = None;
            }
            Err(error) => {
                self.message(format!("Theme not changed. {error}"));
                self.themes.error = Some(error);
            }
        }
    }

    /// Looks over the themes folder about once a second, and reloads the chosen theme when its
    /// file has been saved.
    pub(super) fn poll_themes(&mut self) {
        if self
            .themes
            .scanned
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        let dir = self.themes_folder();
        self.themes.scan(&dir);
        let key = self.theme_key();
        let Some(entry) = self.themes.list.iter().find(|e| e.key == key) else {
            return;
        };
        let current = entry.path.clone().map(|path| (path, entry.stamp));
        if current != self.themes.loaded {
            self.load_theme();
        }
    }

    /// The theme picker: a list of the built-in and user themes, and buttons to open the themes
    /// folder and to start a theme of one's own from the one in use.
    pub fn theme_picker(&mut self, ui: &mut egui::Ui) {
        if self.themes.list.is_empty() {
            self.poll_themes();
        }
        let key = self.theme_key().to_string();
        let shown = self
            .themes
            .list
            .iter()
            .find(|e| e.key == key)
            .map_or(key.clone(), |e| e.name.clone());
        let mut pick = None;
        egui::ComboBox::from_id_salt("theme-picker")
            .selected_text(shown)
            .width(ui.available_width().min(240.0))
            .show_ui(ui, |ui| {
                for entry in &self.themes.list {
                    let hover = match &entry.path {
                        Some(path) => path.display().to_string(),
                        None => "Built into Skratch".into(),
                    };
                    if ui
                        .selectable_label(entry.key == key, &entry.name)
                        .on_hover_text(hover)
                        .clicked()
                    {
                        pick = Some(entry.key.clone());
                    }
                }
            });
        if let Some(pick) = pick {
            self.state.theme = pick;
            self.load_theme();
        }
        if let Some(error) = &self.themes.error {
            ui.label(egui::RichText::new(error).small().color(style::danger()));
        }
        if ui
            .button("Open themes folder")
            .on_hover_text("Theme files (.toml) placed here show up in the list above.")
            .clicked()
        {
            let dir = self.themes_folder();
            match std::fs::create_dir_all(&dir) {
                Ok(()) => style::open_external(dir.as_os_str()),
                Err(e) => self.message(format!("Cannot make {}: {e}", dir.display())),
            }
        }
        if ui
            .button("Copy this theme to edit")
            .on_hover_text("Saves this theme into the themes folder under a new name and switches to it. Edit the file and Skratch restyles every time you save.")
            .clicked()
            && let Err(e) = self.copy_theme()
        {
            self.message(format!("Cannot copy the theme: {e}"));
        }
    }

    /// Writes the theme in use into the themes folder under a new name, and picks the copy.
    fn copy_theme(&mut self) -> Result<(), String> {
        let key = self.theme_key().to_string();
        let entry = self.themes.list.iter().find(|e| e.key == key);
        let text = match entry.and_then(|e| e.path.as_ref()) {
            Some(path) => std::fs::read_to_string(path).map_err(|e| e.to_string())?,
            None => theme::BUILT_IN
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, text)| text.to_string())
                .ok_or("it is not a theme Skratch knows")?,
        };
        let name = format!("{} (copy)", entry.map_or(key.as_str(), |e| e.name.as_str()));
        let dir = self.themes_folder();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let taken = |stem: &str| {
            dir.join(format!("{stem}.toml")).exists()
                || theme::BUILT_IN.iter().any(|(k, _)| *k == stem)
        };
        let base = format!("{key}-copy");
        let stem = (1..)
            .map(|n| match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            })
            .find(|stem| !taken(stem))
            .unwrap_or(base);
        let path = dir.join(format!("{stem}.toml"));
        std::fs::write(&path, renamed(&text, &name)).map_err(|e| e.to_string())?;
        self.themes.scan(&dir);
        self.state.theme = stem;
        self.load_theme();
        self.message(format!(
            "Copied to {}. Edit it and Skratch restyles every time you save.",
            path.display()
        ));
        Ok(())
    }

    /// Paints the theme's backdrop over `rect`, the whole window: a gradient, or a blurred
    /// cover or picture, dimmed. Nothing for a solid backdrop.
    pub(super) fn paint_backdrop(&mut self, ui: &egui::Ui, rect: Rect, radius: u8) {
        let theme = style::theme();
        let b = &theme.backdrop;
        if b.kind == BackdropKind::Solid {
            self.backdrop = Backdrop::default();
            return;
        }
        let now = ui.input(|i| i.time);
        // a moving cover's video takes the still cover's place, once it is ready
        let moving = (b.kind == BackdropKind::Cover && b.blur > 0.5)
            .then(|| self.moving.back.texture.clone())
            .flatten();
        let file = |path, dir| Source::File {
            path,
            dir,
            blur: b.blur.to_bits(),
            saturation: b.saturation.to_bits(),
        };
        let source = match b.kind {
            _ if moving.is_some() => moving.as_ref().map(|texture| Source::Movie(texture.id())),
            BackdropKind::Cover => self
                .current()
                .and_then(|t| t.cover())
                .map(|p| file(p, None)),
            BackdropKind::Image if !b.image.is_empty() => {
                let path = Path::new(&b.image);
                Some(file(
                    path,
                    (!path.is_absolute())
                        .then_some(theme.dir.as_deref())
                        .flatten(),
                ))
            }
            _ => None,
        };
        let change = (source != self.backdrop.source.as_ref().map(Source::borrowed))
            .then(|| source.map(Source::owned));
        let backdrop = &mut self.backdrop;
        if let Some(source) = change {
            let file = match &source {
                Some(Source::File { path, dir, .. }) => Some(
                    dir.as_ref()
                        .map_or_else(|| path.clone(), |dir| dir.join(path)),
                ),
                _ => None,
            };
            // A cover and an image theme can point at the same file.
            let settings = |source: &Option<Source<PathBuf>>| match source {
                Some(Source::File {
                    blur, saturation, ..
                }) => Some((*blur, *saturation)),
                _ => None,
            };
            let needs_picture = file.as_ref().map(|p| p.as_os_str())
                != backdrop.file.as_ref().map(|p| p.as_os_str())
                || settings(&source) != settings(&backdrop.source)
                || file.is_none();
            if needs_picture {
                // Each request owns its receiver. An older blur may finish after it is replaced.
                backdrop.rx = None;
                if let Some(path) = file.clone() {
                    let (tx, rx) = mpsc::channel();
                    let (blur, saturation, wake) = (b.blur, b.saturation, self.wake.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(blurred(&path, blur, saturation));
                        wake();
                    });
                    backdrop.rx = Some(rx);
                } else {
                    backdrop.previous = backdrop.picture.take();
                    backdrop.picture = moving;
                    backdrop.since = now;
                }
            }
            backdrop.source = source;
            backdrop.file = file;
        }
        if let Some(Ok(image)) = backdrop.rx.as_ref().map(|rx| rx.try_recv()) {
            backdrop.rx = None;
            backdrop.previous = backdrop.picture.take();
            backdrop.picture = image.map(|image| {
                ui.ctx()
                    .load_texture("backdrop", image, egui::TextureOptions::LINEAR)
            });
            backdrop.since = now;
        }
        backdrop.rect = Some(rect);
        let round = CornerRadius::same(radius);
        if !b.gradient.is_empty() {
            if backdrop
                .gradient
                .as_ref()
                .is_none_or(|(old, _)| !same_stops(old, &b.gradient))
            {
                let stops = b.gradient.iter().map(|hex| hex.0).collect::<Vec<_>>();
                let texture = ui.ctx().load_texture(
                    "backdrop-gradient",
                    gradient_image(&stops),
                    egui::TextureOptions::LINEAR,
                );
                backdrop.gradient = Some((stops, texture));
            }
            if let Some((_, texture)) = &backdrop.gradient {
                egui::Image::new((texture.id(), rect.size()))
                    .corner_radius(round)
                    .paint_at(ui, rect);
            }
        }
        let fade = ((now - backdrop.since) / 0.6).clamp(0.0, 1.0) as f32;
        if fade < 1.0 {
            ui.ctx().request_repaint();
        } else {
            backdrop.previous = None;
        }
        // the old picture stays solid under a new one, and fades out when nothing replaces it
        let under = if backdrop.picture.is_some() {
            1.0
        } else {
            1.0 - fade
        };
        let mut covered = 0.0_f32;
        for (texture, alpha) in [(&backdrop.previous, under), (&backdrop.picture, fade)] {
            let Some(texture) = texture else { continue };
            egui::Image::new((texture.id(), rect.size()))
                .uv(cover_uv(texture.size_vec2(), rect))
                .tint(Color32::WHITE.gamma_multiply(alpha))
                .corner_radius(round)
                .paint_at(ui, rect);
            covered = covered.max(alpha);
        }
        if covered > 0.0 {
            let dim = style::alpha(b.dim * covered);
            ui.painter()
                .rect_filled(rect, round, Color32::from_black_alpha(dim));
        }
    }

    /// A floating pane of the theme's glass over `card`: a soft shadow if `shadow`, the frosted
    /// backdrop, the panel tint, the shine along its top and a thin rim.
    pub(super) fn glass_card(&self, ui: &egui::Ui, card: Rect, round: u8, shadow: bool) {
        let glass = &style::theme().glass;
        if shadow {
            let shadow = egui::Shadow {
                offset: [0, 10],
                blur: 34,
                spread: 0,
                color: Color32::from_black_alpha(style::alpha(glass.shadow * 0.55)),
            };
            ui.painter().add(shadow.as_shape(card, round));
        }
        self.frost(ui, card, round);
        ui.painter().rect_filled(card, round, style::sidebar());
        style::glass_shine(ui.painter(), card, f32::from(round));
        let rim = egui::Stroke::new(1.0_f32, Color32::from_white_alpha(style::alpha(glass.rim)));
        ui.painter()
            .rect_stroke(card, round, rim, egui::StrokeKind::Inside);
    }

    /// Frosted glass over `card`: the backdrop is painted again inside it, hiding the halo's
    /// sharp rings under the glass, and the halo goes back on top softened.
    pub(super) fn frost(&self, ui: &egui::Ui, card: Rect, radius: impl Into<CornerRadius>) {
        let soft = style::theme().glass.frost;
        // always frosted, halo or not: switching it on only when the swelling halo came near
        // made the whole panel flash with the bass
        if soft <= 0.0 || !ui.is_rect_visible(card) {
            return;
        }
        let b = &self.backdrop;
        let window = b.rect.unwrap_or(card);
        let round = radius.into();
        // the part of the window's picture that lies under the card
        let under = |full: Rect| {
            let at = |p: egui::Pos2| {
                let f = (p - window.min) / window.size();
                full.min + f * full.size()
            };
            Rect::from_min_max(at(card.min), at(card.max))
        };
        let whole = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter().rect_filled(card, round, style::bg());
        if let Some((_, texture)) = &b.gradient {
            egui::Image::new((texture.id(), card.size()))
                .uv(under(whole))
                .corner_radius(round)
                .paint_at(ui, card);
        }
        if let Some(texture) = b.picture.as_ref().or(b.previous.as_ref()) {
            egui::Image::new((texture.id(), card.size()))
                .uv(under(cover_uv(texture.size_vec2(), window)))
                .corner_radius(round)
                .paint_at(ui, card);
            let dim = style::alpha(style::theme().backdrop.dim);
            ui.painter()
                .rect_filled(card, round, Color32::from_black_alpha(dim));
        }
        let painter = ui.painter().with_clip_rect(card);
        if let Some(glow) = self
            .ambient_last
            .and_then(|video| self.ambient_shape(video, card, round, super::video::AMBIENT_OUT))
        {
            painter.add(glow);
        }
        if let Some((centre, discs)) = &self.halo_last {
            for &(r, colour) in discs {
                style::soft_disc(&painter, *centre, r, soft, colour);
            }
        }
        // the visualizer's bars are quads, four vertices each; under glass they blur
        let reach = card.expand(soft);
        for quad in self
            .bars_last
            .iter()
            .flat_map(|m| m.vertices.chunks_exact(4))
        {
            let bar = Rect::from_points(&[quad[0].pos, quad[1].pos, quad[2].pos, quad[3].pos]);
            if bar.intersects(reach) {
                // epaint blurs no wider than a shape's narrowest side, so each bar is widened
                // first, and dimmed to carry the same light spread over more room
                let spread = bar.width() / (bar.width() + soft);
                let colour = quad[0].color.gamma_multiply(spread.max(0.3));
                painter.add(
                    egui::epaint::RectShape::filled(bar.expand(soft / 2.0), 0, colour)
                        .with_blur_width(soft),
                );
            }
        }
    }
}

/// `text` with its `name = "..."` line (before the first section) saying `name` instead.
fn renamed(text: &str, name: &str) -> String {
    let quoted = format!(
        "name = \"{}\"",
        name.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let mut out = Vec::new();
    let (mut done, mut in_section) = (false, false);
    for line in text.lines() {
        in_section |= line.trim_start().starts_with('[');
        let key = line.split('=').next().unwrap_or("").trim();
        if !done && !in_section && key == "name" && line.contains('=') {
            out.push(quoted.clone());
            done = true;
        } else {
            out.push(line.to_string());
        }
    }
    if !done {
        out.insert(0, quoted);
    }
    out.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_builtin_names_match_parsing_the_themes() {
        for (entry, (key, toml)) in BUILT_IN_ENTRIES.iter().zip(theme::BUILT_IN.iter()) {
            assert_eq!(entry.key, *key);
            assert_eq!(entry.name, theme::parse(toml).unwrap().name);
        }
    }

    #[test]
    fn comparing_gradient_stops_matches_collecting_them() {
        let current = [theme::Hex(Color32::BLUE), theme::Hex(Color32::RED)];
        for old in [
            vec![],
            vec![Color32::BLUE],
            vec![Color32::BLUE, Color32::RED],
            vec![Color32::RED, Color32::BLUE],
        ] {
            assert_eq!(
                same_stops(&old, &current),
                old == current.iter().map(|hex| hex.0).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn borrowed_backdrop_inputs_match_their_owned_keys() {
        let cover = Source::File {
            path: Path::new("cover.png"),
            dir: Some(Path::new("art")),
            blur: 2.0f32.to_bits(),
            saturation: 0.8f32.to_bits(),
        };
        let other = Source::File {
            path: Path::new("other.png"),
            dir: Some(Path::new("art")),
            blur: 2.0f32.to_bits(),
            saturation: 0.8f32.to_bits(),
        };
        let movie = Source::Movie(egui::TextureId::Managed(7));
        for source in [&cover, &other, &movie] {
            let owned = source.clone().owned();
            assert!(&owned.borrowed() == source);
            assert!((owned.borrowed() == cover) == std::ptr::eq(source, &cover));
        }
    }

    #[test]
    fn a_copied_theme_gets_its_new_name_and_keeps_the_rest() {
        let copy = renamed(theme::BUILT_IN[1].1, "Glass \"mine\"");
        let parsed = theme::parse(&copy).unwrap();
        assert_eq!(parsed.name, "Glass \"mine\"");
        let original = theme::parse(theme::BUILT_IN[1].1).unwrap();
        assert_eq!(parsed.colors, original.colors);
        // a file without a name gets one at the top
        assert_eq!(theme::parse(&renamed("[colors]\n", "X")).unwrap().name, "X");
    }
}
