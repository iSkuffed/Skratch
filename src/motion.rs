//! Animated covers: a still cover with effects drawn over it while it plays. What is kept is the
//! recipe (`Motion`), never a picture of the result, so the cover itself is not changed and every
//! effect can be changed or taken away later.
use anyhow::{Context, Result, ensure};
use image::{
    ColorType, ImageDecoder, ImageEncoder, Limits,
    codecs::png::{PngDecoder, PngEncoder},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    ops::RangeInclusive,
    path::Path,
    sync::{Arc, LazyLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Masks are this many pixels wide and high, whatever the size of the cover.
pub const MASK_SIDE: usize = 1024;
/// The ending of a recipe's file in the `moving` folder.
pub const ENDING: &str = ".motion";
pub const MAX_MASKS: usize = 16;
pub const MAX_EFFECTS: usize = 32;
pub const FEATHER_RANGE: RangeInclusive<f32> = 0.0..=128.0;
pub const BEAT_RANGE: RangeInclusive<f32> = 0.0..=1.0;

/// The effects on a cover, drawn in order, and the masks they share.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Motion {
    pub masks: Vec<Mask>,
    pub effects: Vec<Effect>,
    /// One past the last assigned id, even when that mask has been removed.
    pub next_mask_id: u64,
}

/// A part of the cover, chosen with the selection tools.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mask {
    /// Effects name their mask by this. Never reused within a recipe.
    pub id: u32,
    pub name: String,
    /// How far the edge is softened, in mask pixels. Applied to a copy, so it can be undone.
    pub feather: f32,
    pub inverted: bool,
    /// What was selected, before feathering and inverting: 0 is out, 255 is in. Rows from the
    /// top, `MASK_SIDE` squared. Saved as a PNG beside the recipe's JSON.
    #[serde(skip)]
    pub drawn: Arc<Vec<u8>>,
    /// `drawn` feathered and inverted: what effects use. Made again only when one of the three
    /// changes, and never in place, so a holder can tell by `Arc::ptr_eq` that it is stale. It is
    /// `drawn` itself when there is nothing to do.
    #[serde(skip)]
    pub shaped: Arc<Vec<u8>>,
    /// The colour it was made from, for a mask that `Filters` made to keep to one.
    #[serde(skip)]
    pub color: Option<[u8; 3]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    /// Off keeps the effect and its settings, undrawn.
    pub on: bool,
    /// The mask's id. `None` is the entire image.
    pub mask: Option<u32>,
    /// Keeps the effect to some of the colours inside its mask.
    #[serde(default)]
    pub filter: Option<Filter>,
    /// How strongly the effect swells with the music's beat, 0 (not at all) to 1.
    #[serde(default)]
    pub beat: f32,
    pub kind: Kind,
}

/// One colour of the cover, and those near it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub color: [u8; 3],
    /// How far from the colour still counts, 0 to 1, where 1 is every colour.
    pub tolerance: f32,
    /// The effect goes everywhere but on the colour.
    pub exclude: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            color: [255; 3],
            tolerance: 0.3,
            exclude: false,
        }
    }
}

/// Lengths are shares of the cover's side and speeds are cover sides per second, unless noted.
/// Directions are in degrees: 0 is right, 90 is down. Colours are sRGB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Bloom(Bloom),
    Glow(Glow),
    Particles(Particles),
    Rain(Rain),
    Snow(Snow),
    Embers(Embers),
    Dust(Dust),
    Fog(Fog),
    Sway(Sway),
}

/// The bright parts of the picture inside the mask spill light around them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bloom {
    pub intensity: f32,
    pub radius: f32,
    /// How bright a pixel has to be to give off light, 0 to 1.
    pub threshold: f32,
    pub color: [u8; 3],
    /// How far the light rises and falls, 0 (steady) to 1.
    pub pulse: f32,
    /// Seconds from one swell to the next.
    pub period: f32,
}

/// The mask itself shines, whatever the picture is like there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Glow {
    pub color: [u8; 3],
    pub softness: f32,
    /// How far past the mask's edge it reaches.
    pub spread: f32,
    pub intensity: f32,
    /// Swells per second.
    pub speed: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Particles {
    /// 0 to 1, as for every density here; the renderer turns it into a number of particles.
    pub density: f32,
    pub size: f32,
    /// How much sizes differ, 0 to 1.
    pub variation: f32,
    pub direction: f32,
    pub speed: f32,
    pub turbulence: f32,
    pub opacity: f32,
    pub color: [u8; 3],
    /// Seconds.
    pub lifetime: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rain {
    pub density: f32,
    /// Degrees away from straight down; positive leans to the right.
    pub angle: f32,
    pub speed: f32,
    /// Length of a streak, which is also its motion blur.
    pub streak: f32,
    /// How much nearer and farther drops differ in size, speed and brightness, 0 to 1.
    pub depth: f32,
    pub opacity: f32,
    pub color: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snow {
    pub density: f32,
    pub size: f32,
    /// Sideways speed; negative blows to the left.
    pub wind: f32,
    pub speed: f32,
    /// How far flakes wander from side to side, 0 to 1.
    pub drift: f32,
    pub opacity: f32,
    pub color: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Embers {
    pub density: f32,
    pub size: f32,
    pub speed: f32,
    pub turbulence: f32,
    pub brightness: f32,
    /// How much each ember's brightness wavers, 0 to 1.
    pub flicker: f32,
    pub color: [u8; 3],
    /// Seconds until one has faded.
    pub lifetime: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dust {
    pub density: f32,
    pub size: f32,
    pub speed: f32,
    pub opacity: f32,
    pub color: [u8; 3],
}

/// Smoke and fog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fog {
    pub density: f32,
    pub direction: f32,
    pub speed: f32,
    /// Size of the clouds.
    pub scale: f32,
    /// How much it churns as it moves, 0 to 1.
    pub turbulence: f32,
    pub opacity: f32,
    pub color: [u8; 3],
}

/// The picture inside the mask is gently bent to and fro, as water, hair or flames move.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sway {
    /// How far a pixel moves at most.
    pub amount: f32,
    /// Length of a wave.
    pub scale: f32,
    /// Waves per second.
    pub speed: f32,
    pub direction: f32,
}

impl Default for Bloom {
    fn default() -> Self {
        Self {
            intensity: 0.8,
            radius: 0.08,
            threshold: 0.4,
            color: [255, 240, 215],
            pulse: 0.35,
            period: 5.0,
        }
    }
}

impl Default for Glow {
    fn default() -> Self {
        Self {
            color: [255, 200, 130],
            softness: 0.5,
            spread: 0.05,
            intensity: 0.5,
            speed: 0.2,
        }
    }
}

impl Default for Particles {
    fn default() -> Self {
        Self {
            density: 0.3,
            size: 0.008,
            variation: 0.6,
            direction: 270.0,
            speed: 0.04,
            turbulence: 0.4,
            opacity: 0.6,
            color: [255, 255, 255],
            lifetime: 7.0,
        }
    }
}

impl Default for Rain {
    fn default() -> Self {
        Self {
            density: 0.35,
            angle: 8.0,
            speed: 1.1,
            streak: 0.06,
            depth: 0.6,
            opacity: 0.35,
            color: [205, 220, 240],
        }
    }
}

impl Default for Snow {
    fn default() -> Self {
        Self {
            density: 0.35,
            size: 0.009,
            wind: 0.02,
            speed: 0.08,
            drift: 0.5,
            opacity: 0.8,
            color: [255, 255, 255],
        }
    }
}

impl Default for Embers {
    fn default() -> Self {
        Self {
            density: 0.3,
            size: 0.006,
            speed: 0.12,
            turbulence: 0.5,
            brightness: 0.9,
            flicker: 0.5,
            color: [255, 140, 50],
            lifetime: 5.0,
        }
    }
}

impl Default for Dust {
    fn default() -> Self {
        Self {
            density: 0.3,
            size: 0.004,
            speed: 0.015,
            opacity: 0.4,
            color: [255, 245, 225],
        }
    }
}

impl Default for Fog {
    fn default() -> Self {
        Self {
            density: 0.5,
            direction: 0.0,
            speed: 0.03,
            scale: 0.5,
            turbulence: 0.5,
            opacity: 0.3,
            color: [225, 230, 240],
        }
    }
}

impl Default for Sway {
    fn default() -> Self {
        Self {
            amount: 0.006,
            scale: 0.25,
            speed: 0.25,
            direction: 0.0,
        }
    }
}

/// How a selection is combined with the existing mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combine {
    Replace,
    Add,
    Subtract,
}

/// Combine coverage without accumulating beyond full coverage.
pub fn combine(mask: &mut [u8], selection: &[u8], mode: Combine) {
    for (a, &b) in mask.iter_mut().zip(selection) {
        *a = match mode {
            Combine::Replace => b,
            Combine::Add => (*a).max(b),
            Combine::Subtract => a.saturating_sub(b),
        };
    }
}

/// Select the entire image.
pub fn everything() -> Vec<u8> {
    vec![255; MASK_SIDE * MASK_SIDE]
}

/// Select a rectangle in mask-pixel coordinates.
pub fn rectangle(a: [f32; 2], b: [f32; 2]) -> Vec<u8> {
    let mut out = vec![0; MASK_SIDE * MASK_SIDE];
    for y in 0..MASK_SIDE {
        for x in 0..MASK_SIDE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            if px >= a[0].min(b[0])
                && px < a[0].max(b[0])
                && py >= a[1].min(b[1])
                && py < a[1].max(b[1])
            {
                out[y * MASK_SIDE + x] = 255;
            }
        }
    }
    out
}

/// Select an ellipse in its bounding rectangle.
pub fn ellipse(a: [f32; 2], b: [f32; 2]) -> Vec<u8> {
    let mut out = vec![0; MASK_SIDE * MASK_SIDE];
    let rx = (a[0] - b[0]).abs() / 2.0;
    let ry = (a[1] - b[1]).abs() / 2.0;
    if rx == 0.0 || ry == 0.0 {
        return out;
    }
    for y in 0..MASK_SIDE {
        for x in 0..MASK_SIDE {
            let dx = (x as f32 + 0.5 - (a[0] + b[0]) / 2.0) / rx;
            let dy = (y as f32 + 0.5 - (a[1] + b[1]) / 2.0) / ry;
            if dx * dx + dy * dy <= 1.0 {
                out[y * MASK_SIDE + x] = 255;
            }
        }
    }
    out
}

/// Fill a polygon, sampling its edges at four positions per pixel.
pub fn lasso(points: &[[f32; 2]]) -> Vec<u8> {
    let mut out = vec![0; MASK_SIDE * MASK_SIDE];
    if points.len() < 3 || points.iter().flatten().any(|v| !v.is_finite()) {
        return out;
    }
    let mut crossings = Vec::with_capacity(points.len());
    let sample = |x: f32| ((x * 2.0 - 0.5).ceil() as usize).min(MASK_SIDE * 2);
    for (y, row) in out.chunks_exact_mut(MASK_SIDE).enumerate() {
        for offset in [0.25, 0.75] {
            let py = y as f32 + offset;
            crossings.clear();
            for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
                if (a[1] > py) != (b[1] > py) {
                    crossings.push(a[0] + (b[0] - a[0]) * ((py - a[1]) / (b[1] - a[1])));
                }
            }
            crossings.sort_unstable_by(f32::total_cmp);
            for span in crossings.chunks_exact(2) {
                for x in sample(span[0])..sample(span[1]) {
                    row[x / 2] += 1;
                }
            }
        }
    }
    for count in &mut out {
        *count = (u16::from(*count) * 255 / 4) as u8;
    }
    out
}

/// Coverage of one brush stroke. Repeated overlaps do not increase its opacity.
pub fn brush(points: &[[f32; 2]], size: f32, hardness: f32, opacity: f32) -> Vec<u8> {
    let mut out = vec![0; MASK_SIDE * MASK_SIDE];
    if points.is_empty() || !size.is_finite() || size <= 0.0 {
        return out;
    }
    let radius = size / 2.0;
    let hard = bounded(hardness, 1.0, 0.0..=1.0);
    let opacity = bounded(opacity, 0.0, 0.0..=1.0);
    for i in 0..points.len() {
        let a = points[i.saturating_sub(1)];
        let b = points[i];
        let minx = ((a[0].min(b[0]) - radius).floor() as i32).clamp(0, MASK_SIDE as i32);
        let maxx = ((a[0].max(b[0]) + radius).ceil() as i32).clamp(0, MASK_SIDE as i32);
        let miny = ((a[1].min(b[1]) - radius).floor() as i32).clamp(0, MASK_SIDE as i32);
        let maxy = ((a[1].max(b[1]) + radius).ceil() as i32).clamp(0, MASK_SIDE as i32);
        let vx = b[0] - a[0];
        let vy = b[1] - a[1];
        let len = vx * vx + vy * vy;
        for y in miny..maxy {
            for x in minx..maxx {
                let dx = x as f32 + 0.5 - a[0];
                let dy = y as f32 + 0.5 - a[1];
                let t = if len > 0.0 {
                    (dx * vx + dy * vy) / len
                } else {
                    0.0
                }
                .clamp(0.0, 1.0);
                let d = ((dx - t * vx).powi(2) + (dy - t * vy).powi(2)).sqrt() / radius;
                let v = if d <= hard {
                    1.0
                } else if hard < 1.0 {
                    (1.0 - d) / (1.0 - hard)
                } else {
                    0.0
                };
                let index = y as usize * MASK_SIDE + x as usize;
                out[index] = out[index].max((v.clamp(0.0, 1.0) * opacity * 255.0).round() as u8);
            }
        }
    }
    out
}

impl Motion {
    /// Whether any effect is drawn; without one the picture never changes.
    pub fn is_live(&self) -> bool {
        self.effects.iter().any(|e| e.on)
    }
}

impl Mask {
    /// Rebuild the effect coverage from the drawn coverage.
    pub fn reshape(&mut self) {
        let n = MASK_SIDE;
        let radius = bounded(self.feather, 0.0, FEATHER_RANGE) as usize;
        if radius == 0 && !self.inverted && self.drawn.len() == n * n {
            // the two are the same, and undo keeps many of them
            self.shaped = Arc::clone(&self.drawn);
            return;
        }
        let mut src = vec![0u8; n * n];
        let len = src.len().min(self.drawn.len());
        src[..len].copy_from_slice(&self.drawn[..len]);
        if radius > 0 {
            let mut temp = vec![0; n * n];
            blur_rows(&src, &mut temp, radius);
            blur_rows(&temp, &mut src, radius);
        }
        if self.inverted {
            for v in &mut src {
                *v = 255 - *v;
            }
        }
        self.shaped = Arc::new(src);
    }
}

// Write columns so the same sliding window can blur the other axis next.
fn blur_rows(src: &[u8], dst: &mut [u8], radius: usize) {
    let n = MASK_SIDE;
    for (y, row) in src.chunks_exact(n).enumerate() {
        let mut sum: u32 = row[..radius].iter().map(|v| u32::from(*v)).sum();
        for x in 0..n {
            let end = (x + radius + 1).min(n);
            let start = x.saturating_sub(radius);
            if x + radius < n {
                sum += u32::from(row[end - 1]);
            }
            if start > 0 {
                sum -= u32::from(row[start - 1]);
            }
            dst[x * n + y] = (sum / (end - start) as u32) as u8;
        }
    }
}

impl Motion {
    /// Add a mask with a fresh id.
    pub fn new_mask(&mut self, name: String) -> &mut Mask {
        self.try_new_mask(name).expect("no mask ids left")
    }

    pub fn try_new_mask(&mut self, name: String) -> Option<&mut Mask> {
        self.update_mask_counter();
        let id = u32::try_from(self.next_mask_id).ok()?;
        self.next_mask_id += 1;
        let mut mask = Mask {
            id,
            name,
            drawn: Arc::new(vec![0; MASK_SIDE * MASK_SIDE]),
            ..Mask::default()
        };
        mask.reshape();
        self.masks.push(mask);
        self.masks.last_mut()
    }

    /// Disable effects that used a removed mask.
    pub fn remove_mask(&mut self, id: u32) {
        self.update_mask_counter();
        self.masks.retain(|m| m.id != id);
        for effect in &mut self.effects {
            if effect.mask == Some(id) {
                effect.on = false;
            }
        }
    }
    pub fn mask(&self, id: u32) -> Option<&Mask> {
        self.masks.iter().find(|m| m.id == id)
    }
    pub fn mask_mut(&mut self, id: u32) -> Option<&mut Mask> {
        self.masks.iter_mut().find(|m| m.id == id)
    }

    fn update_mask_counter(&mut self) {
        let highest = self
            .masks
            .iter()
            .map(|m| m.id)
            .chain(self.effects.iter().filter_map(|e| e.mask))
            .max();
        if let Some(id) = highest {
            self.next_mask_id = self.next_mask_id.max(u64::from(id) + 1);
        }
    }

    pub fn tidy_values(&mut self) {
        self.update_mask_counter();
        self.masks.truncate(MAX_MASKS);
        self.effects.truncate(MAX_EFFECTS);
        for mask in &mut self.masks {
            mask.feather = bounded(mask.feather, 0.0, FEATHER_RANGE);
            mask.reshape();
        }
        for effect in &mut self.effects {
            if let Some(id) = effect.mask
                && !self.masks.iter().any(|m| m.id == id)
            {
                effect.on = false;
            }
            effect.beat = bounded(effect.beat, 0.0, BEAT_RANGE);
            if let Some(filter) = &mut effect.filter {
                let tolerance = Filter::default().tolerance;
                filter.tolerance = bounded(filter.tolerance, tolerance, 0.0..=1.0);
            }
            effect.kind.tidy_values();
        }
    }
}

fn bounded(value: f32, default: f32, range: RangeInclusive<f32>) -> f32 {
    let value = if value.is_finite() { value } else { default };
    value.clamp(*range.start(), *range.end())
}

const JSON_NAME: &str = "motion.json";
const MAX_JSON: usize = 256 * 1024;
const MAX_PNG: usize = 1536 * 1024;
// Leave room to load and trim a recipe with more masks than the editor allows.
const MAX_ARCHIVED_MASKS: usize = 2 * MAX_MASKS;
const TAR_BLOCK: usize = 512;
const MAX_FILE: usize =
    MAX_JSON + MAX_ARCHIVED_MASKS * MAX_PNG + (2 * (MAX_ARCHIVED_MASKS + 1) + 2) * TAR_BLOCK;

fn append_entry(tar: &mut tar::Builder<impl Write>, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_mode(0o600);
    header.set_size(bytes.len() as u64);
    tar.append_data(&mut header, name, bytes)
}

/// Write a recipe and return its filename in the moving covers folder.
pub fn save(motion: &Motion, data_dir: &Path) -> Result<String> {
    let mut motion = motion.clone();
    motion.tidy_values();
    ensure!(
        motion.next_mask_id <= u64::from(u32::MAX) + 1,
        "invalid mask counter"
    );
    let json = serde_json::to_vec(&motion).context("encode the motion recipe")?;
    ensure!(json.len() <= MAX_JSON, "motion recipe is too large");

    let dir = crate::moving::folder(data_dir);
    fs::create_dir_all(&dir).context("make the folder for moving covers")?;
    let mut part =
        tempfile::NamedTempFile::new_in(&dir).context("create a temporary motion file")?;
    {
        let mut tar = tar::Builder::new(part.as_file_mut());
        append_entry(&mut tar, JSON_NAME, &json)?;
        let mut png = Vec::new();
        let side = MASK_SIDE as u32;
        for (index, mask) in motion.masks.iter().enumerate() {
            ensure!(
                !motion.masks[..index].iter().any(|m| m.id == mask.id),
                "duplicate mask id"
            );
            ensure!(
                mask.drawn.len() == MASK_SIDE * MASK_SIDE,
                "invalid mask size"
            );
            png.clear();
            PngEncoder::new(&mut png).write_image(&mask.drawn, side, side, ColorType::L8.into())?;
            ensure!(png.len() <= MAX_PNG, "mask PNG is too large");
            append_entry(&mut tar, &format!("{}.png", mask.id), &png)?;
        }
        tar.finish()?;
    }
    part.as_file().sync_all()?;
    let mut stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    loop {
        let name = format!("{stamp}{ENDING}");
        match part.persist_noclobber(dir.join(&name)) {
            Ok(_) => return Ok(name),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                part = err.file;
                stamp += 1;
            }
            Err(err) => return Err(err).context("keep the motion file"),
        }
    }
}

/// Read a recipe and rebuild its masks entirely in memory.
pub fn load(data_dir: &Path, file: &str) -> Result<Motion> {
    let stem = file
        .strip_suffix(ENDING)
        .context("invalid motion filename")?;
    ensure!(
        !stem.is_empty() && stem.len() <= 39 && stem.bytes().all(|b| b.is_ascii_digit()),
        "invalid motion filename"
    );
    let path = crate::moving::folder(data_dir).join(file);
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "motion file must be a regular file"
    );
    let input = File::open(path).context("open the motion file")?;
    ensure!(
        input.metadata()?.len() <= MAX_FILE as u64,
        "motion file is too large"
    );
    let mut bytes = Vec::new();
    input.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_FILE, "motion file is too large");

    let mut tar = tar::Archive::new(Cursor::new(&bytes));
    let mut json = None;
    let mut pngs = HashMap::new();
    let mut end = 0;
    for (index, entry) in tar.entries()?.raw(true).enumerate() {
        ensure!(
            index <= MAX_ARCHIVED_MASKS,
            "too many files in the motion archive"
        );
        let entry = entry?;
        ensure!(
            entry.header().entry_type().is_file(),
            "invalid motion archive entry type"
        );
        let path = entry.path_bytes();
        let name = std::str::from_utf8(&path)?;
        ensure!(
            !name.contains(['/', '\\']),
            "invalid motion archive entry name"
        );

        let limit = if name == JSON_NAME { MAX_JSON } else { MAX_PNG };
        ensure!(
            entry.size() <= limit as u64,
            "motion archive entry is too large"
        );
        let start = entry.raw_file_position() as usize;
        let size = entry.size() as usize;
        let body = bytes
            .get(start..start + size)
            .context("truncated motion archive entry")?;
        end = start + size.next_multiple_of(TAR_BLOCK);
        if name == JSON_NAME {
            ensure!(json.replace(body).is_none(), "duplicate motion recipe");
        } else {
            let stem = name
                .strip_suffix(".png")
                .context("unexpected motion archive entry")?;
            let id: u32 = stem.parse().context("invalid mask name")?;
            ensure!(stem == id.to_string(), "invalid mask name");
            ensure!(pngs.insert(id, body).is_none(), "duplicate mask PNG");
        }
    }
    let trailer = bytes.get(end..).context("truncated motion archive")?;
    ensure!(
        trailer.len() >= 2 * TAR_BLOCK && trailer.iter().all(|&b| b == 0),
        "invalid end of motion archive"
    );

    let mut motion: Motion = serde_json::from_slice(json.context("missing motion recipe")?)
        .context("decode the motion recipe")?;
    ensure!(
        motion.next_mask_id <= u64::from(u32::MAX) + 1,
        "invalid mask counter"
    );
    ensure!(
        motion.masks.len() <= MAX_ARCHIVED_MASKS,
        "too many masks in the motion recipe"
    );
    for mask in &mut motion.masks {
        let png = pngs
            .remove(&mask.id)
            .context("missing or duplicate mask id")?;
        let (drawn, scale) = decode_mask(png)?;
        mask.drawn = Arc::new(drawn);
        mask.feather *= scale as f32;
    }
    ensure!(pngs.is_empty(), "unexpected mask PNG");
    motion.tidy_values();
    Ok(motion)
}

/// A mask's coverage, and how many times it was enlarged: recipes from the first builds have masks
/// of half the size.
fn decode_mask(png: &[u8]) -> Result<(Vec<u8>, usize)> {
    let n = MASK_SIDE;
    let mut limits = Limits::default();
    limits.max_image_width = Some(n as u32);
    limits.max_image_height = Some(n as u32);
    limits.max_alloc = Some(8 * 1024 * 1024);
    let decoder = PngDecoder::with_limits(Cursor::new(png), limits).context("read the mask PNG")?;
    let (width, height) = decoder.dimensions();
    let scale = if width as usize == n { 1 } else { 2 };
    let side = n / scale;
    ensure!(
        width as usize == side && height as usize == side,
        "invalid mask PNG dimensions"
    );
    ensure!(
        decoder.color_type() == ColorType::L8,
        "mask PNG must be greyscale"
    );
    let mut drawn = vec![0; side * side];
    decoder
        .read_image(&mut drawn)
        .context("decode the mask PNG")?;
    if scale > 1 {
        drawn = (0..n * n)
            .map(|i| drawn[i / n / scale * side + i % n / scale])
            .collect();
    }
    Ok((drawn, scale))
}

/// How far apart two colours at this tolerance may be. The low end leaves room for small
/// differences while the high end crosses hues.
fn reach(tolerance: f32) -> f32 {
    let tolerance = bounded(tolerance, 0.0, 0.0..=1.0);
    if tolerance == 1.0 {
        f32::INFINITY
    } else {
        1.2 * tolerance * tolerance
    }
}

/// The square of how different two Oklab colours look.
fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    let [l, m, n] = std::array::from_fn(|i| a[i] - b[i]);
    l * l + m * m + n * n
}

/// A cover at the size of a mask, made ready for telling its colours apart.
#[derive(Default)]
pub struct Palette {
    rgba: Vec<u8>,
    /// Every pixel's colour in Oklab, evened out with its neighbours'.
    smooth: Vec<[f32; 3]>,
}

impl Palette {
    /// From a square RGBA picture at the size of a mask. Any other has no colours to pick.
    pub fn new(rgba: Vec<u8>) -> Self {
        if rgba.len() != MASK_SIDE * MASK_SIDE * 4 {
            return Self::default();
        }
        let smooth = smooth_colours(&rgba);
        Self { rgba, smooth }
    }

    /// The colour at a point, evened out with its neighbours'.
    pub fn at(&self, [x, y]: [usize; 2]) -> Option<[u8; 3]> {
        let last = MASK_SIDE - 1;
        if self.rgba.is_empty() || x > last || y > last {
            return None;
        }
        let near = |v: usize| [v.saturating_sub(1), v, (v + 1).min(last)];
        Some(std::array::from_fn(|c| {
            let sum: usize = near(y)
                .iter()
                .flat_map(|y| near(x).map(|x| (y * MASK_SIDE + x) * 4 + c))
                .map(|i| usize::from(self.rgba[i]))
                .sum();
            ((sum + 4) / 9) as u8
        }))
    }

    /// Selects what is near the colour at a point, everywhere or only where it is connected.
    pub fn select(&self, [x, y]: [usize; 2], tolerance: f32, connected: bool) -> Vec<u8> {
        let n = MASK_SIDE;
        if self.smooth.is_empty() || x >= n || y >= n {
            return vec![0; n * n];
        }
        let start = y * n + x;
        let target = self.smooth[start];
        let limit = reach(tolerance).powi(2);
        let inside = if connected { 1 } else { 255 };
        let mut out: Vec<u8> = self
            .smooth
            .iter()
            .map(|pixel| inside * u8::from(apart(*pixel, target) <= limit))
            .collect();
        if connected {
            keep_connected(&mut out, start);
        }
        out
    }

    /// Where a filter lets an effect through, with a soft edge. Without a cover that is nowhere.
    fn filtered(&self, filter: &Filter) -> Vec<u8> {
        if self.smooth.is_empty() {
            return vec![0; MASK_SIDE * MASK_SIDE];
        }
        let [r, g, b] = filter.color.map(|v| linear(f32::from(v) / 255.0));
        let target = oklab(r, g, b);
        let near = reach(filter.tolerance);
        let far = near * 1.25 + 0.005;
        let slope = 255.0 / (far - near);
        self.smooth
            .iter()
            .map(|pixel| {
                let away = apart(*pixel, target).sqrt();
                let inside = if away <= near {
                    255
                } else {
                    ((far - away) * slope).clamp(0.0, 255.0) as u8
                };
                if filter.exclude { 255 - inside } else { inside }
            })
            .collect()
    }
}

/// What a filter made of a mask (`None` is the entire image).
struct Made {
    filter: Filter,
    mask: Option<Arc<Vec<u8>>>,
    shaped: Arc<Vec<u8>>,
}

/// Turns the filters of a recipe into masks for drawing, and keeps those until they change.
#[derive(Default)]
pub struct Filters {
    made: Vec<Made>,
}

impl Filters {
    /// The recipe to draw: every filter is gone, and its effect has a mask of its own instead.
    /// The effects are in the same places.
    pub fn apply(&mut self, motion: &Motion, palette: &Palette) -> Motion {
        let mut drawn = motion.clone();
        let mut before = std::mem::take(&mut self.made);
        let mut id = u32::MAX;
        for effect in &mut drawn.effects {
            let Some(filter) = effect.filter.take() else {
                continue;
            };
            let mask = effect.mask.map(|id| motion.mask(id));
            if matches!(mask, Some(None)) {
                // its area was deleted, so it isn't drawn
                continue;
            }
            let mask = mask.flatten().map(|m| m.shaped.clone());
            let same = |made: &Made| {
                made.filter == filter
                    && match (&made.mask, &mask) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (a, b) => a.is_none() && b.is_none(),
                    }
            };
            let shaped = if let Some(made) = self.made.iter().find(|m| same(m)) {
                made.shaped.clone()
            } else {
                let made = if let Some(i) = before.iter().position(same) {
                    before.swap_remove(i)
                } else {
                    let mut shaped = palette.filtered(&filter);
                    if let Some(mask) = &mask {
                        for (a, b) in shaped.iter_mut().zip(mask.iter()) {
                            *a = (u16::from(*a) * u16::from(*b) / 255) as u8;
                        }
                    }
                    Made {
                        filter,
                        mask,
                        shaped: Arc::new(shaped),
                    }
                };
                self.made.push(made);
                self.made[self.made.len() - 1].shaped.clone()
            };
            while drawn.masks.iter().any(|m| m.id == id) {
                id -= 1;
            }
            effect.mask = Some(id);
            drawn.masks.push(Mask {
                id,
                shaped,
                color: (!filter.exclude).then_some(filter.color),
                ..Mask::default()
            });
        }
        drawn
    }
}

fn keep_connected(mask: &mut [u8], start: usize) {
    let n = MASK_SIDE;
    let mut stack = vec![start];
    while let Some(i) = stack.pop() {
        if mask[i] != 1 {
            continue;
        }
        let y = i / n;
        let mut left = i;
        let mut right = i + 1;
        while left > y * n && mask[left - 1] == 1 {
            left -= 1;
        }
        while right < (y + 1) * n && mask[right] == 1 {
            right += 1;
        }
        mask[left..right].fill(255);
        let width = right - left;

        // Queue one seed per adjoining run of matching pixels.
        for other_y in [y.checked_sub(1), (y + 1 < n).then_some(y + 1)]
            .into_iter()
            .flatten()
        {
            let first = other_y * n + left % n;
            let mut in_run = false;
            for (offset, &pixel) in mask[first..first + width].iter().enumerate() {
                if pixel == 1 && !in_run {
                    stack.push(first + offset);
                }
                in_run = pixel == 1;
            }
        }
    }
    for value in mask {
        *value = if *value == 255 { 255 } else { 0 };
    }
}

/// An sRGB channel, 0 to 1, as linear light.
fn linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn smooth_colours(rgba: &[u8]) -> Vec<[f32; 3]> {
    let n = MASK_SIDE;
    let mut sums = vec![[0u16; 3]; n * n];
    // Average a 3 by 3 patch in sRGB, extending the edges by one pixel.
    for (row, dst) in rgba.chunks_exact(n * 4).zip(sums.chunks_exact_mut(n)) {
        for (x, sum) in dst.iter_mut().enumerate() {
            let left = x.saturating_sub(1) * 4;
            let middle = x * 4;
            let right = (x + 1).min(n - 1) * 4;
            for c in 0..3 {
                sum[c] = u16::from(row[left + c])
                    + u16::from(row[middle + c])
                    + u16::from(row[right + c]);
            }
        }
    }

    let linear: [f32; 9 * 255 + 1] = std::array::from_fn(|i| linear(i as f32 / (9.0 * 255.0)));
    let mut smooth = Vec::with_capacity(n * n);
    for y in 0..n {
        let top = y.saturating_sub(1) * n;
        let middle = y * n;
        let bottom = (y + 1).min(n - 1) * n;
        for x in 0..n {
            let [r, g, b] = std::array::from_fn(|c| {
                linear[usize::from(sums[top + x][c] + sums[middle + x][c] + sums[bottom + x][c])]
            });
            smooth.push(oklab(r, g, b));
        }
    }
    smooth
}

fn oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    const STEPS: usize = 4096;
    static ROOTS: LazyLock<[f32; STEPS + 1]> =
        LazyLock::new(|| std::array::from_fn(|i| (i as f32 / STEPS as f32).cbrt()));
    let roots = &*ROOTS;
    let root = |v: f32| {
        // Scale dark values up before looking them up to keep detail near black.
        let (scaled, scale) = if v < 1.0 / 64.0 {
            (v * 64.0, 0.25)
        } else {
            (v, 1.0)
        };
        let pos = scaled * STEPS as f32;
        let i = (pos as usize).min(STEPS - 1);
        if i < 16 {
            return v.cbrt();
        }
        (roots[i] + (roots[i + 1] - roots[i]) * (pos - i as f32)) * scale
    };
    let l = root(0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b);
    let m = root(0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b);
    let s = root(0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b);
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingUnit {
    Percent,
    Degrees,
    Seconds,
    Plain,
}

/// Label, value, inclusive range, display unit and whether the slider is logarithmic.
pub type Setting<'a> = (
    &'static str,
    &'a mut f32,
    RangeInclusive<f32>,
    SettingUnit,
    bool,
);

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bloom(_) => "Bloom",
            Self::Glow(_) => "Glow",
            Self::Particles(_) => "Particles",
            Self::Rain(_) => "Rain",
            Self::Snow(_) => "Snow",
            Self::Embers(_) => "Embers",
            Self::Dust(_) => "Dust",
            Self::Fog(_) => "Fog",
            Self::Sway(_) => "Sway",
        }
    }
    pub fn all() -> Vec<Self> {
        vec![
            Self::Bloom(Bloom::default()),
            Self::Glow(Glow::default()),
            Self::Particles(Particles::default()),
            Self::Rain(Rain::default()),
            Self::Snow(Snow::default()),
            Self::Embers(Embers::default()),
            Self::Dust(Dust::default()),
            Self::Fog(Fog::default()),
            Self::Sway(Sway::default()),
        ]
    }
    pub fn settings(&mut self) -> Vec<Setting<'_>> {
        use SettingUnit::{Degrees, Percent, Plain, Seconds};
        match self {
            Self::Bloom(v) => vec![
                ("Intensity", &mut v.intensity, 0.0..=1.0, Percent, false),
                ("Radius", &mut v.radius, 0.005..=0.15, Percent, true),
                ("Threshold", &mut v.threshold, 0.0..=1.0, Percent, false),
                ("Pulse", &mut v.pulse, 0.0..=1.0, Percent, false),
                ("Period", &mut v.period, 0.5..=20.0, Seconds, true),
            ],
            Self::Glow(v) => vec![
                ("Softness", &mut v.softness, 0.0..=1.0, Percent, false),
                ("Spread", &mut v.spread, 0.0..=0.15, Percent, false),
                ("Intensity", &mut v.intensity, 0.0..=1.0, Percent, false),
                ("Speed", &mut v.speed, 0.0..=1.5, Plain, false),
            ],
            Self::Particles(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Size", &mut v.size, 0.001..=0.03, Percent, true),
                ("Variation", &mut v.variation, 0.0..=1.0, Percent, false),
                ("Direction", &mut v.direction, 0.0..=360.0, Degrees, false),
                ("Speed", &mut v.speed, 0.0..=0.35, Percent, false),
                ("Turbulence", &mut v.turbulence, 0.0..=1.0, Percent, false),
                ("Opacity", &mut v.opacity, 0.0..=1.0, Percent, false),
                ("Lifetime", &mut v.lifetime, 0.5..=20.0, Seconds, true),
            ],
            Self::Rain(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Angle", &mut v.angle, -45.0..=45.0, Degrees, false),
                ("Speed", &mut v.speed, 0.2..=2.5, Percent, true),
                ("Streak", &mut v.streak, 0.005..=0.15, Percent, true),
                ("Depth", &mut v.depth, 0.0..=1.0, Percent, false),
                ("Opacity", &mut v.opacity, 0.0..=1.0, Percent, false),
            ],
            Self::Snow(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Size", &mut v.size, 0.001..=0.03, Percent, true),
                ("Wind", &mut v.wind, -0.15..=0.15, Percent, false),
                ("Speed", &mut v.speed, 0.01..=0.3, Percent, true),
                ("Drift", &mut v.drift, 0.0..=1.0, Percent, false),
                ("Opacity", &mut v.opacity, 0.0..=1.0, Percent, false),
            ],
            Self::Embers(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Size", &mut v.size, 0.001..=0.02, Percent, true),
                ("Speed", &mut v.speed, 0.01..=0.35, Percent, true),
                ("Turbulence", &mut v.turbulence, 0.0..=1.0, Percent, false),
                ("Brightness", &mut v.brightness, 0.0..=1.0, Percent, false),
                ("Flicker", &mut v.flicker, 0.0..=1.0, Percent, false),
                ("Lifetime", &mut v.lifetime, 0.5..=15.0, Seconds, true),
            ],
            Self::Dust(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Size", &mut v.size, 0.001..=0.015, Percent, true),
                ("Speed", &mut v.speed, 0.001..=0.1, Percent, true),
                ("Opacity", &mut v.opacity, 0.0..=1.0, Percent, false),
            ],
            Self::Fog(v) => vec![
                ("Density", &mut v.density, 0.0..=1.0, Percent, false),
                ("Direction", &mut v.direction, 0.0..=360.0, Degrees, false),
                ("Speed", &mut v.speed, 0.0..=0.18, Percent, false),
                ("Scale", &mut v.scale, 0.1..=1.0, Percent, true),
                ("Turbulence", &mut v.turbulence, 0.0..=1.0, Percent, false),
                ("Opacity", &mut v.opacity, 0.0..=1.0, Percent, false),
            ],
            Self::Sway(v) => vec![
                ("Amount", &mut v.amount, 0.0..=0.025, Percent, false),
                ("Scale", &mut v.scale, 0.04..=1.0, Percent, true),
                ("Speed", &mut v.speed, 0.03..=1.2, Plain, true),
                ("Direction", &mut v.direction, 0.0..=360.0, Degrees, false),
            ],
        }
    }

    fn tidy_values(&mut self) {
        let mut defaults = match self {
            Self::Bloom(_) => Self::Bloom(Bloom::default()),
            Self::Glow(_) => Self::Glow(Glow::default()),
            Self::Particles(_) => Self::Particles(Particles::default()),
            Self::Rain(_) => Self::Rain(Rain::default()),
            Self::Snow(_) => Self::Snow(Snow::default()),
            Self::Embers(_) => Self::Embers(Embers::default()),
            Self::Dust(_) => Self::Dust(Dust::default()),
            Self::Fog(_) => Self::Fog(Fog::default()),
            Self::Sway(_) => Self::Sway(Sway::default()),
        };
        for ((_, value, range, _, _), (_, default, _, _, _)) in
            self.settings().into_iter().zip(defaults.settings())
        {
            *value = bounded(*value, *default, range);
        }
    }

    pub fn color_mut(&mut self) -> Option<&mut [u8; 3]> {
        match self {
            Self::Bloom(v) => Some(&mut v.color),
            Self::Glow(v) => Some(&mut v.color),
            Self::Particles(v) => Some(&mut v.color),
            Self::Rain(v) => Some(&mut v.color),
            Self::Snow(v) => Some(&mut v.color),
            Self::Embers(v) => Some(&mut v.color),
            Self::Dust(v) => Some(&mut v.color),
            Self::Fog(v) => Some(&mut v.color),
            Self::Sway(_) => None,
        }
    }
}

fn preset_effect(kind: Kind) -> Effect {
    Effect {
        on: true,
        mask: None,
        filter: None,
        beat: 0.0,
        kind,
    }
}
pub type Preset = (&'static str, fn() -> Vec<Effect>);
pub const PRESETS: [Preset; 8] = [
    ("Warm Pulse", warm_pulse),
    ("Light Snow", light_snow),
    ("Embers", embers),
    ("Drifting Dust", drifting_dust),
    ("Soft Rain", soft_rain),
    ("Low Fog", low_fog),
    ("Gentle Sway", gentle_sway),
    ("Dreamy", dreamy),
];

pub fn warm_pulse() -> Vec<Effect> {
    vec![preset_effect(Kind::Bloom(Bloom {
        intensity: 0.45,
        radius: 0.045,
        threshold: 0.58,
        pulse: 0.18,
        period: 6.0,
        ..Bloom::default()
    }))]
}
pub fn light_snow() -> Vec<Effect> {
    vec![preset_effect(Kind::Snow(Snow {
        density: 0.2,
        size: 0.006,
        wind: 0.01,
        speed: 0.065,
        opacity: 0.55,
        ..Snow::default()
    }))]
}
pub fn embers() -> Vec<Effect> {
    vec![preset_effect(Kind::Embers(Embers {
        density: 0.16,
        size: 0.0045,
        speed: 0.08,
        brightness: 0.66,
        flicker: 0.32,
        ..Embers::default()
    }))]
}
pub fn drifting_dust() -> Vec<Effect> {
    vec![preset_effect(Kind::Dust(Dust {
        density: 0.18,
        size: 0.003,
        opacity: 0.25,
        ..Dust::default()
    }))]
}
pub fn soft_rain() -> Vec<Effect> {
    vec![preset_effect(Kind::Rain(Rain {
        density: 0.22,
        speed: 0.8,
        streak: 0.04,
        opacity: 0.24,
        ..Rain::default()
    }))]
}
pub fn low_fog() -> Vec<Effect> {
    vec![preset_effect(Kind::Fog(Fog {
        density: 0.3,
        speed: 0.02,
        turbulence: 0.3,
        opacity: 0.18,
        ..Fog::default()
    }))]
}
pub fn gentle_sway() -> Vec<Effect> {
    vec![preset_effect(Kind::Sway(Sway {
        amount: 0.0035,
        speed: 0.17,
        ..Sway::default()
    }))]
}
pub fn dreamy() -> Vec<Effect> {
    vec![
        preset_effect(Kind::Bloom(Bloom {
            intensity: 0.28,
            threshold: 0.62,
            radius: 0.055,
            color: [245, 222, 255],
            pulse: 0.1,
            period: 8.0,
        })),
        preset_effect(Kind::Dust(Dust {
            density: 0.14,
            size: 0.0025,
            opacity: 0.18,
            ..Dust::default()
        })),
        preset_effect(Kind::Sway(Sway {
            amount: 0.002,
            speed: 0.12,
            ..Sway::default()
        })),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIXELS: usize = MASK_SIDE * MASK_SIDE;

    #[test]
    fn selection_shapes() {
        assert_eq!(everything(), vec![255; PIXELS]);
        let rect = rectangle([3.0, 3.0], [1.0, 1.0]);
        assert_eq!(rect.iter().filter(|&&v| v != 0).count(), 4);
        assert_eq!(rect[MASK_SIDE + 1], 255);
        let oval = ellipse([0.0, 0.0], [5.0, 5.0]);
        assert_eq!(oval[0], 0);
        assert_eq!(oval[2 * MASK_SIDE + 2], 255);
        assert_eq!(oval[5 * MASK_SIDE + 2], 0);
        let polygon = lasso(&[[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]]);
        assert_eq!(polygon[0], 255);
        assert_eq!(polygon[3], 63);
        assert_eq!(polygon[4], 0);
    }

    #[test]
    fn brush_overlap_and_falloff() {
        let a = [2.5, 4.5];
        let b = [8.5, 4.5];
        let stroke = brush(&[a, b], 6.0, 0.5, 0.4);
        assert_eq!(stroke, brush(&[a, b, a, b], 6.0, 0.5, 0.4));
        assert_eq!(stroke[4 * MASK_SIDE + 5], 102);
        assert_eq!(stroke[6 * MASK_SIDE + 5], 68);
        assert_eq!(stroke[7 * MASK_SIDE + 5], 0);
        assert_eq!(brush(&[a], 6.0, 1.0, 1.0)[4 * MASK_SIDE + 2], 255);
    }

    #[test]
    fn combines_and_reshapes() {
        let mut a = [50, 200];
        combine(&mut a, &[100, 100], Combine::Add);
        assert_eq!(a, [100, 200]);
        combine(&mut a, &[100, 100], Combine::Subtract);
        assert_eq!(a, [0, 100]);
        combine(&mut a, &[5, 6], Combine::Replace);
        assert_eq!(a, [5, 6]);

        let mut drawn = vec![0; PIXELS];
        drawn[2 * MASK_SIDE + 2] = 255;
        let mut mask = Mask {
            drawn: Arc::new(drawn),
            feather: 1.0,
            ..Mask::default()
        };
        mask.reshape();
        let before = Arc::clone(&mask.shaped);
        assert_eq!(mask.shaped[2 * MASK_SIDE + 1], 28);
        assert_eq!(mask.shaped[MASK_SIDE + 2], 28);
        assert_eq!(mask.shaped[2 * MASK_SIDE + 4], 0);
        mask.inverted = true;
        mask.reshape();
        assert!(!Arc::ptr_eq(&before, &mask.shaped));
        assert_eq!(mask.shaped[2 * MASK_SIDE + 2], 227);
        assert_eq!(mask.shaped[0], 255);
        assert_eq!(mask.drawn[2 * MASK_SIDE + 2], 255);
        (mask.feather, mask.inverted) = (0.0, false);
        mask.reshape();
        assert!(Arc::ptr_eq(&mask.drawn, &mask.shaped));
    }

    #[test]
    fn colour_tools_smooth_noise_and_differ_in_connectivity() {
        let mut rgba = vec![0; PIXELS * 4];
        for (i, pixel) in rgba.chunks_exact_mut(4).enumerate() {
            let x = i % MASK_SIDE;
            let colour = if (180..330).contains(&x) {
                [15, 140, 90]
            } else {
                [180, 65, 35]
            };
            let noise = u8::from((x + i / MASK_SIDE).is_multiple_of(2)) * 8;
            pixel.copy_from_slice(&[colour[0] + noise, colour[1], colour[2], 255]);
        }
        let start = [12, 12];
        let left = 12 * MASK_SIDE + 11;
        let middle = 12 * MASK_SIDE + 250;
        let right = 12 * MASK_SIDE + 400;
        let palette = Palette::new(rgba);
        let wand = palette.select(start, 0.06, true);
        let range = palette.select(start, 0.06, false);
        assert_eq!([wand[left], wand[middle], wand[right]], [255, 0, 0]);
        assert_eq!([range[left], range[middle], range[right]], [255, 0, 255]);
        assert_eq!(palette.select(start, 1.0, true), everything());
        for (actual, expected) in oklab(1.0, 0.0, 0.0).into_iter().zip([0.628, 0.225, 0.126]) {
            assert!((actual - expected).abs() < 0.001);
        }
    }

    #[test]
    fn colour_tools_reject_bad_input() {
        let none = Palette::new(vec![0; 16]);
        assert_eq!(none.select([0, 0], 1.0, true), vec![0; PIXELS]);
        assert_eq!(none.at([0, 0]), None);
        let palette = Palette::new(vec![0; PIXELS * 4]);
        assert_eq!(palette.select([MASK_SIDE, 0], 1.0, false), vec![0; PIXELS]);
        assert_eq!(palette.at([0, MASK_SIDE]), None);
    }

    #[test]
    fn a_filter_keeps_an_effect_to_a_colour_inside_its_mask() {
        // red, then blue, then a slightly darker red
        let rgba = (0..PIXELS)
            .flat_map(|i| match i % MASK_SIDE {
                0..300 => [220, 20, 20, 255],
                300..600 => [20, 20, 220, 255],
                _ => [200, 20, 20, 255],
            })
            .collect();
        let palette = Palette::new(rgba);
        let color = palette.at([100, 100]).unwrap();
        assert_eq!(color, [220, 20, 20]);
        let mut motion = Motion::default();
        let mask = motion.new_mask("Top".into());
        mask.drawn = Arc::new(rectangle([0.0, 0.0], [1024.0, 512.0]));
        mask.reshape();
        let id = mask.id;
        let filter = Filter {
            color,
            tolerance: 0.3,
            exclude: false,
        };
        for (mask, exclude) in [(None, false), (None, true), (Some(id), false)] {
            let mut effect = preset_effect(Kind::all().remove(0));
            effect.mask = mask;
            effect.filter = Some(Filter { exclude, ..filter });
            motion.effects.push(effect);
        }
        let mut filters = Filters::default();
        let shaped = |drawn: &Motion, i: usize| {
            let effect = &drawn.effects[i];
            assert_eq!(effect.filter, None);
            drawn.mask(effect.mask.unwrap()).unwrap().shaped.clone()
        };
        let spots = |shaped: &[u8]| {
            [(100, 100), (450, 100), (800, 100), (100, 800)]
                .map(|(x, y): (usize, usize)| shaped[y * MASK_SIDE + x])
        };
        let drawn = filters.apply(&motion, &palette);
        assert_eq!(spots(&shaped(&drawn, 0)), [255, 0, 255, 255]);
        assert_eq!(spots(&shaped(&drawn, 1)), [0, 255, 0, 0]);
        assert_eq!(spots(&shaped(&drawn, 2)), [255, 0, 255, 0]);

        // only what changed is made again
        motion.effects[1].filter.as_mut().unwrap().tolerance = 0.02;
        let again = filters.apply(&motion, &palette);
        assert!(Arc::ptr_eq(&shaped(&drawn, 0), &shaped(&again, 0)));
        assert!(Arc::ptr_eq(&shaped(&drawn, 2), &shaped(&again, 2)));
        assert_eq!(spots(&shaped(&again, 1)), [0, 255, 255, 0]);

        // an effect whose area is deleted stays undrawn
        motion.remove_mask(id);
        let drawn = filters.apply(&motion, &palette);
        assert!(drawn.mask(drawn.effects[2].mask.unwrap()).is_none());
    }

    #[test]
    fn recipes_of_the_first_builds_still_load() {
        let data = tempfile::tempdir().unwrap();
        let dir = crate::moving::folder(data.path());
        fs::create_dir(&dir).unwrap();
        let half = MASK_SIDE / 2;
        let mut drawn = vec![0; half * half];
        drawn[half + 2] = 255;
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&drawn, half as u32, half as u32, ColorType::L8.into())
            .unwrap();
        let recipe = br#"{"masks":[{"id":1,"feather":3.0}],
            "effects":[{"on":true,"mask":1,"kind":{"Snow":{}}}]}"#;
        fs::write(
            dir.join("1.motion"),
            archive(&[(JSON_NAME, recipe), ("1.png", &png)]),
        )
        .unwrap();
        let motion = load(data.path(), "1.motion").unwrap();
        assert_eq!(motion.effects[0].filter, None);
        assert_eq!(motion.masks[0].feather, 6.0);
        let drawn = &motion.masks[0].drawn;
        assert_eq!(drawn.iter().filter(|v| **v == 255).count(), 4);
        assert_eq!(drawn[2 * MASK_SIDE + 4], 255);
        assert_eq!(drawn[3 * MASK_SIDE + 5], 255);
    }

    #[test]
    fn wand_crosses_narrow_bridges_without_jumping_gaps() {
        let mut mask = vec![0; PIXELS];
        mask[..4].fill(1);
        mask[MASK_SIDE] = 1;
        mask[MASK_SIDE + 1] = 1;
        mask[MASK_SIDE + 3] = 1;
        mask[2 * MASK_SIDE..2 * MASK_SIDE + 5].fill(1);
        mask[3 * MASK_SIDE + 5] = 1;
        mask[MASK_SIDE - 1] = 1;
        keep_connected(&mut mask, MASK_SIDE + 1);
        assert_eq!(&mask[..5], &[255, 255, 255, 255, 0]);
        assert_eq!(mask[MASK_SIDE + 3], 255);
        assert_eq!(&mask[2 * MASK_SIDE..2 * MASK_SIDE + 5], &[255; 5]);
        assert_eq!(mask[3 * MASK_SIDE + 5], 0);
        assert_eq!(mask[MASK_SIDE - 1], 0);
    }

    #[test]
    fn mask_ids_survive_removal_and_stale_counters() {
        let mut motion: Motion = serde_json::from_str(r#"{"masks":[{"id":20}]}"#).unwrap();
        motion.remove_mask(20);
        let id = motion.new_mask("First".into()).id;
        assert_eq!(id, 21);
        let mut effect = warm_pulse().remove(0);
        effect.mask = Some(id);
        motion.effects.push(effect);
        motion.remove_mask(id);
        assert!(!motion.effects[0].on);
        assert_eq!(motion.effects[0].mask, Some(id));
        motion.effects.clear();
        assert_eq!(motion.new_mask("Second".into()).id, 22);
        motion.next_mask_id = 0;
        assert_eq!(motion.new_mask("Third".into()).id, 23);
        motion.next_mask_id = u64::from(u32::MAX);
        assert_eq!(motion.try_new_mask("Last".into()).unwrap().id, u32::MAX);
        assert!(motion.try_new_mask("Exhausted".into()).is_none());
    }

    #[test]
    fn tidy_uses_the_ui_ranges_and_defaults() {
        let mut motion = Motion {
            masks: (0..=MAX_MASKS)
                .map(|id| Mask {
                    id: id as u32,
                    feather: f32::INFINITY,
                    ..Mask::default()
                })
                .collect(),
            effects: Kind::all().into_iter().map(preset_effect).collect(),
            ..Motion::default()
        };
        let defaults = motion.effects.clone();
        for effect in &mut motion.effects {
            for (_, value, _, _, _) in effect.kind.settings() {
                *value = f32::NAN;
            }
            effect.beat = f32::NEG_INFINITY;
            effect.filter = Some(Filter {
                tolerance: f32::NAN,
                ..Filter::default()
            });
        }
        motion.tidy_values();
        for effect in &mut motion.effects {
            assert_eq!(effect.filter.take(), Some(Filter::default()));
        }
        assert_eq!(motion.effects, defaults);
        motion.masks[0].feather = f32::MAX;
        motion.masks[1].feather = -1.0;
        motion.effects.resize(MAX_EFFECTS + 1, defaults[0].clone());
        motion.effects[0].mask = Some(MAX_MASKS as u32);
        motion.effects[0].beat = 9.0;
        let (_, value, range, _, _) = motion.effects[0].kind.settings().remove(0);
        *value = 99.0;
        motion.tidy_values();
        assert_eq!(motion.effects.len(), MAX_EFFECTS);
        assert_eq!(motion.masks.len(), MAX_MASKS);
        assert_eq!(motion.next_mask_id, MAX_MASKS as u64 + 1);
        assert_eq!(motion.masks[0].feather, *FEATHER_RANGE.end());
        assert_eq!(motion.masks[1].feather, 0.0);
        assert!(!motion.effects[0].on);
        assert_eq!(motion.effects[0].mask, Some(MAX_MASKS as u32));
        assert_eq!(motion.effects[0].beat, *BEAT_RANGE.end());
        assert_eq!(*motion.effects[0].kind.settings()[0].1, *range.end());
    }

    #[test]
    fn presets_fit_the_editor_ranges() {
        for (name, make) in PRESETS {
            let mut motion = Motion {
                effects: make(),
                ..Motion::default()
            };
            let before = motion.clone();
            motion.tidy_values();
            assert!(!motion.effects.is_empty(), "{name}");
            assert_eq!(motion, before, "{name}");
        }
    }

    #[test]
    fn save_load_round_trip() {
        let data = tempfile::tempdir().unwrap();
        let mut motion = Motion::default();
        let mask = motion.new_mask("Lights".into());
        mask.drawn = Arc::new(rectangle([10.0, 10.0], [63.0, 128.0]));
        mask.feather = 3.0;
        mask.inverted = true;
        let id = mask.id;
        motion.effects = dreamy();
        motion.effects[0].mask = Some(id);
        motion.effects[0].filter = Some(Filter {
            color: [1, 2, 3],
            tolerance: 0.5,
            exclude: true,
        });
        let dropped = motion.new_mask("Removed".into()).id;
        motion.remove_mask(dropped);
        motion.tidy_values();

        let first = save(&motion, data.path()).unwrap();
        let second = save(&motion, data.path()).unwrap();
        assert_ne!(first, second);
        assert_eq!(load(data.path(), &first).unwrap(), motion);
        let mut loaded = load(data.path(), &second).unwrap();
        assert_eq!(loaded, motion);
        assert!(loaded.new_mask("New".into()).id > dropped);
    }

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, bytes) in entries {
            append_entry(&mut tar, name, bytes).unwrap();
        }
        tar.into_inner().unwrap()
    }

    #[test]
    fn damaged_archive_returns_errors() {
        let data = tempfile::tempdir().unwrap();
        let dir = crate::moving::folder(data.path());
        fs::create_dir(&dir).unwrap();
        let mut good = archive(&[(JSON_NAME, b"{}")]);
        good.pop();
        for bytes in [
            b"not a tar".to_vec(),
            good,
            archive(&[(JSON_NAME, b"{bad json}")]),
            archive(&[
                (JSON_NAME, br#"{"masks":[{"id":2}]}"#),
                ("2.png", b"not a PNG"),
            ]),
            archive(&[(JSON_NAME, br#"{"masks":[{"id":2}]}"#)]),
            archive(&[(JSON_NAME, b"{}"), (JSON_NAME, b"{}")]),
        ] {
            fs::write(dir.join("1.motion"), bytes).unwrap();
            assert!(load(data.path(), "1.motion").is_err());
        }
    }

    #[test]
    fn hostile_archive_returns_errors() {
        let data = tempfile::tempdir().unwrap();
        let dir = crate::moving::folder(data.path());
        fs::create_dir(&dir).unwrap();
        let name = "1.motion";
        let file = dir.join(name);
        let check = |bytes: &[u8]| {
            fs::write(&file, bytes).unwrap();
            load(data.path(), name).unwrap_err().to_string()
        };
        assert!(load(data.path(), "../1.motion").is_err());
        assert!(load(data.path(), r"..\1.motion").is_err());

        let mut traversal = archive(&[(JSON_NAME, b"{}"), ("abc", b"x")]);
        let offset = 2 * TAR_BLOCK;
        let mut header = tar::Header::new_ustar();
        header.as_mut_bytes()[..11].copy_from_slice(b"../evil.png");
        header.set_size(1);
        header.set_cksum();
        traversal[offset..offset + TAR_BLOCK].copy_from_slice(header.as_bytes());
        assert!(check(&traversal).contains("entry name"));
        assert!(!data.path().join("evil.png").exists());

        let mut wrong_size = Vec::new();
        PngEncoder::new(&mut wrong_size)
            .write_image(&[0], 1, 1, ColorType::L8.into())
            .unwrap();
        let recipe: &[u8] = br#"{"masks":[{"id":0}]}"#;
        assert!(
            check(&archive(&[(JSON_NAME, recipe), ("0.png", &wrong_size)])).contains("dimensions")
        );
        let large = vec![0; MAX_JSON + 1];
        assert!(check(&archive(&[(JSON_NAME, &large)])).contains("entry is too large"));
        let names: Vec<_> = (0..=MAX_ARCHIVED_MASKS)
            .map(|id| format!("{id}.png"))
            .collect();
        let mut entries = vec![(JSON_NAME, b"{}".as_slice())];
        entries.extend(names.iter().map(|name| (name.as_str(), b"".as_slice())));
        assert!(check(&archive(&entries)).contains("too many files"));
        File::create(&file)
            .unwrap()
            .set_len(MAX_FILE as u64 + 1)
            .unwrap();
        assert!(
            load(data.path(), name)
                .unwrap_err()
                .to_string()
                .contains("file is too large")
        );
    }

    #[test]
    #[ignore = "run in release with --ignored --nocapture"]
    fn selection_timings() {
        use std::{hint::black_box, time::Instant};

        let mut rgba = vec![0; PIXELS * 4];
        for (i, pixel) in rgba.chunks_exact_mut(4).enumerate() {
            let noise = ((i.wrapping_mul(1_103_515_245) >> 11) & 31) as u8;
            pixel.copy_from_slice(&[120 + noise, 82 + noise / 2, 60 + noise / 3, 255]);
        }
        let mut mask = Mask {
            drawn: Arc::new(rectangle([0.0, 0.0], [512.0, 512.0])),
            feather: *FEATHER_RANGE.end(),
            ..Mask::default()
        };
        fn time(name: &str, mut work: impl FnMut()) {
            work();
            let mut samples = std::array::from_fn::<_, 9, _>(|_| {
                let start = Instant::now();
                work();
                start.elapsed()
            });
            samples.sort_unstable();
            let ms = samples[4].as_secs_f64() * 1000.0;
            eprintln!("{name}: {ms:.2} ms median");
            assert!(ms < 15.0, "{name} took {ms:.2} ms");
        }
        let start = Instant::now();
        let palette = Palette::new(rgba);
        eprintln!("palette, once per cover: {:.2?}", start.elapsed());
        time("wand", || {
            black_box(palette.select([512, 512], 0.35, true));
        });
        time("colour range", || {
            black_box(palette.select([512, 512], 0.35, false));
        });
        time("filter", || {
            black_box(palette.filtered(&Filter::default()));
        });
        time("brush", || {
            black_box(brush(&[[500.0, 500.0], [520.0, 510.0]], 96.0, 0.7, 1.0));
        });
        time("reshape", || {
            mask.reshape();
            black_box(&mask.shaped);
        });
    }
}
