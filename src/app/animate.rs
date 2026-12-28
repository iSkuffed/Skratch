//! Animated covers on the app's side: the "Animate Cover" window, where areas of a cover are
//! selected and given effects, and the playback that draws them over the cover on Now Playing.
//! The recipe itself is `skratch::motion`, and `motion_gl` draws it.
use super::{
    Skratch,
    export::Export,
    motion_gl::Renderer,
    moving::{Choice, choices},
    popout,
};
use crate::{artwork, style};
use eframe::egui::{
    self, Color32, CursorIcon, Key, Modifiers, PointerButton, Pos2, Rect, RichText, Sense, Shape,
    Stroke, Vec2, pos2, vec2,
};
use skratch::{
    model::Track,
    motion::{
        self, Combine, Effect, Filter, Filters, Kind, MASK_SIDE, Motion, Palette, SettingUnit,
    },
    moving::{Moving, Square},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, SystemTime},
};

/// Animated covers are drawn at most this often a second.
const FPS: f64 = 30.0;
/// Seconds an animated cover takes to fade in over the still one.
const FADE: f64 = 0.4;
/// The most pixels a side an animated cover is drawn at.
const MAX_SIDE: u32 = 1080;
/// How long, in seconds, the last animated cover is kept ready once another song plays.
const KEEP: f64 = 60.0;
/// How many steps can be undone.
const HISTORY: usize = 64;
/// How far the preview zooms in.
const MAX_ZOOM: f32 = 16.0;
/// The width of the window's effect column.
const RIGHT: f32 = 310.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Wand,
    Color,
    Brush,
    Eraser,
    Lasso,
    Rectangle,
    Ellipse,
    Entire,
}

impl Tool {
    const ALL: [Self; 8] = [
        Self::Wand,
        Self::Color,
        Self::Brush,
        Self::Eraser,
        Self::Lasso,
        Self::Rectangle,
        Self::Ellipse,
        Self::Entire,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Wand => "Wand",
            Self::Color => "Color",
            Self::Brush => "Brush",
            Self::Eraser => "Eraser",
            Self::Lasso => "Lasso",
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Entire => "Entire Image",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Wand => "Click to select the touching pixels of a similar color",
            Self::Color => "Click to select a similar color everywhere",
            Self::Brush => "Paint the area. Hold Alt to erase",
            Self::Eraser => "Paint over what should not be selected",
            Self::Lasso => "Draw around the area",
            Self::Rectangle => "Drag out a rectangle",
            Self::Ellipse => "Drag out an ellipse",
            Self::Entire => "Select the whole cover",
        }
    }

    /// The tool's picture, in a square of 16 around `c`.
    fn icon(self, p: &egui::Painter, c: Pos2, color: Color32) {
        let stroke = Stroke::new(1.4_f32, color);
        let at = |(x, y): (f32, f32)| c + vec2(x, y);
        let line = |points: &[(f32, f32)]| {
            p.add(Shape::line(
                points.iter().copied().map(at).collect(),
                stroke,
            ));
        };
        let closed = |points: &[(f32, f32)]| {
            p.add(Shape::closed_line(
                points.iter().copied().map(at).collect(),
                stroke,
            ));
        };
        // points around an oval, from one part of a turn to another
        let oval = |(x, y): (f32, f32), (rx, ry): (f32, f32), from: f32, to: f32| {
            (0..=24)
                .map(|i| {
                    let turn = std::f32::consts::TAU * egui::lerp(from..=to, i as f32 / 24.0);
                    (x + rx * turn.cos(), y + ry * turn.sin())
                })
                .collect::<Vec<_>>()
        };
        let dashed = |points: Vec<(f32, f32)>| {
            let points: Vec<_> = points.into_iter().map(at).collect();
            p.extend(Shape::dashed_line(&points, stroke, 2.8, 2.0));
        };
        match self {
            Self::Wand => {
                line(&[(-6.5, 6.5), (0.8, -0.8)]);
                for (x, y, r) in [(4.2, -4.2, 2.7), (-3.5, -4.0, 1.6), (5.2, 3.2, 1.6)] {
                    line(&[(x - r, y), (x + r, y)]);
                    line(&[(x, y - r), (x, y + r)]);
                }
            }
            Self::Color => {
                // a drop: most of a circle, closed by its tip
                let mut drop = oval((0.0, 2.2), (4.6, 4.6), -0.07, 0.57);
                drop.push((0.0, -7.0));
                closed(&drop);
                line(&oval((0.0, 2.2), (2.2, 2.2), 0.05, 0.25));
            }
            Self::Brush => {
                line(&[(6.5, -6.5), (-0.5, 0.5)]);
                let tip = [(-0.5, 0.5), (1.0, 3.5), (-1.5, 6.0), (-6.5, 6.5)];
                let back = [(-5.0, 4.5), (-4.5, 1.5), (-2.5, -0.2)];
                closed(&[&tip[..], &back[..]].concat());
            }
            Self::Eraser => {
                closed(&[
                    (-6.5, 2.0),
                    (1.5, -6.0),
                    (6.5, -1.0),
                    (-1.0, 6.5),
                    (-2.0, 6.5),
                ]);
                line(&[(-2.5, -2.0), (2.5, 3.0)]);
                line(&[(-1.0, 6.5), (6.5, 6.5)]);
            }
            Self::Lasso => {
                closed(&oval((0.5, -2.0), (6.5, 4.4), 0.0, 1.0));
                line(&[(-3.5, 1.4), (-5.0, 3.2), (-3.2, 4.6), (-4.4, 7.0)]);
            }
            Self::Rectangle => dashed(vec![
                (-6.5, -5.0),
                (6.5, -5.0),
                (6.5, 5.0),
                (-6.5, 5.0),
                (-6.5, -5.0),
            ]),
            Self::Ellipse => dashed(oval((0.0, 0.0), (6.8, 5.4), 0.0, 1.0)),
            Self::Entire => {
                closed(&[(-6.5, -6.0), (6.5, -6.0), (6.5, 6.0), (-6.5, 6.0)]);
                line(&[
                    (-6.5, 3.5),
                    (-2.5, -0.5),
                    (0.5, 2.5),
                    (2.5, 0.5),
                    (6.5, 4.0),
                ]);
                p.circle_filled(at((2.8, -2.6)), 1.3, color);
            }
        }
    }

    fn paints(self) -> bool {
        matches!(self, Self::Brush | Self::Eraser)
    }
}

/// What undo goes back to.
#[derive(Clone)]
struct Step {
    motion: Motion,
    selection: Option<u32>,
    effect: usize,
}

/// A tool at work, from the press to the release.
struct Gesture {
    mode: Combine,
    points: Vec<[f32; 2]>,
    /// The brush's: the area painted, what was in it before, and the stroke so far.
    paint: Option<(u32, Arc<Vec<u8>>, Vec<u8>)>,
}

/// The last Wand or Color click, so that the tolerance can redo it.
struct Click {
    mask: u32,
    point: [usize; 2],
    connected: bool,
    base: Arc<Vec<u8>>,
    mode: Combine,
}

/// The recipe being edited and the state of the tools. Nothing here draws.
struct Work {
    motion: Motion,
    /// The area the tools change, and that a new effect takes. `None` is nothing selected.
    selection: Option<u32>,
    /// The effect whose settings show.
    effect: usize,
    tool: Tool,
    mode: Combine,
    tolerance: f32,
    size: f32,
    hardness: f32,
    opacity: f32,
    /// The cover's colors, for the color tools.
    palette: Palette,
    gesture: Option<Gesture>,
    click: Option<Click>,
    /// The state as of the last step kept, and the steps before and after it.
    now: Step,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Work {
    fn new(motion: Motion) -> Self {
        let selection = motion
            .effects
            .first()
            .and_then(|e| e.mask)
            .filter(|id| motion.mask(*id).is_some());
        let now = Step {
            motion: motion.clone(),
            selection,
            effect: 0,
        };
        Self {
            motion,
            selection,
            effect: 0,
            tool: Tool::Wand,
            mode: Combine::Replace,
            tolerance: 0.3,
            size: 96.0,
            hardness: 0.7,
            opacity: 1.0,
            palette: Palette::default(),
            gesture: None,
            click: None,
            now,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn step(&self) -> Step {
        Step {
            motion: self.motion.clone(),
            selection: self.selection,
            effect: self.effect,
        }
    }

    /// Keeps what changed as one step. Called whenever no drag is under way, so a drag is one.
    fn commit(&mut self) {
        if self.now.motion == self.motion {
            (self.now.selection, self.now.effect) = (self.selection, self.effect);
            return;
        }
        let now = self.step();
        self.undo.push(std::mem::replace(&mut self.now, now));
        if self.undo.len() > HISTORY {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// One step back, or forward again.
    fn travel(&mut self, back: bool) {
        self.commit();
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some(step) = from.pop() else {
            return;
        };
        to.push(self.now.clone());
        self.motion = step.motion.clone();
        self.selection = step.selection;
        self.effect = step.effect;
        self.now = step;
        self.gesture = None;
        self.click = None;
    }

    fn set_selection(&mut self, selection: Option<u32>) {
        self.selection = selection.filter(|id| self.motion.mask(*id).is_some());
        self.click = None;
    }

    fn choose_effect(&mut self, index: usize) {
        self.effect = index;
        let mask = self.motion.effects.get(index).and_then(|e| e.mask);
        self.set_selection(mask);
    }

    /// The area a tool changes: the selection, or a new one. Taking away from nothing makes none.
    fn target(&mut self, mode: Combine) -> Option<u32> {
        if let Some(id) = self.selection.filter(|id| self.motion.mask(*id).is_some()) {
            return Some(id);
        }
        if mode == Combine::Subtract || self.motion.masks.len() >= motion::MAX_MASKS {
            return None;
        }
        let number = (1..)
            .find(|n| {
                let name = format!("Area {n}");
                self.motion.masks.iter().all(|m| m.name != name)
            })
            .unwrap_or(1);
        let id = self.motion.try_new_mask(format!("Area {number}"))?.id;
        self.selection = Some(id);
        Some(id)
    }

    fn drawn(&self, id: u32) -> Arc<Vec<u8>> {
        self.motion
            .mask(id)
            .map_or_else(Default::default, |m| m.drawn.clone())
    }

    /// Makes the area `base` with `picked` put in or taken out. In an inverted area that is done
    /// to what shows as selected, not to what is kept.
    fn put(&mut self, id: u32, base: &[u8], picked: &[u8], mode: Combine) {
        let Some(mask) = self.motion.mask_mut(id) else {
            return;
        };
        let flip = |v: &mut Vec<u8>| v.iter_mut().for_each(|v| *v = 255 - *v);
        let mut drawn = base.to_vec();
        drawn.resize(MASK_SIDE * MASK_SIDE, 0);
        if mask.inverted {
            flip(&mut drawn);
        }
        motion::combine(&mut drawn, picked, mode);
        if mask.inverted {
            flip(&mut drawn);
        }
        mask.drawn = Arc::new(drawn);
        mask.reshape();
    }

    /// How a gesture started with these keys held combines.
    fn mode_with(&self, keys: Modifiers) -> Combine {
        if self.tool == Tool::Eraser || keys.alt {
            Combine::Subtract
        } else if keys.shift || self.tool == Tool::Brush {
            Combine::Add
        } else {
            self.mode
        }
    }

    /// A press on the cover, `at` in mask pixels.
    fn press(&mut self, at: [f32; 2], keys: Modifiers) {
        let mode = self.mode_with(keys);
        self.click = None;
        self.gesture = None;
        match self.tool {
            Tool::Wand | Tool::Color => {
                let Some(mask) = self.target(mode) else {
                    return;
                };
                let click = Click {
                    mask,
                    point: pixel(at),
                    connected: self.tool == Tool::Wand,
                    base: self.drawn(mask),
                    mode,
                };
                self.click = Some(click);
                self.retolerate();
            }
            Tool::Brush | Tool::Eraser => {
                let Some(id) = self.target(mode) else {
                    return;
                };
                let base = self.drawn(id);
                let stroke = motion::brush(&[at], self.size, self.hardness, self.opacity);
                self.put(id, &base, &stroke, mode);
                self.gesture = Some(Gesture {
                    mode,
                    points: vec![at],
                    paint: Some((id, base, stroke)),
                });
            }
            Tool::Lasso | Tool::Rectangle | Tool::Ellipse => {
                self.gesture = Some(Gesture {
                    mode,
                    points: vec![at],
                    paint: None,
                });
            }
            Tool::Entire => self.entire(mode),
        }
    }

    fn drag(&mut self, at: [f32; 2]) {
        let Some(mut gesture) = self.gesture.take() else {
            return;
        };
        let apart = gesture
            .points
            .last()
            .map_or(f32::MAX, |p| (p[0] - at[0]).hypot(p[1] - at[1]));
        match self.tool {
            Tool::Rectangle | Tool::Ellipse => {
                gesture.points.truncate(1);
                gesture.points.push(at);
            }
            _ if apart < 1.5 => {}
            _ => {
                if let Some((id, base, stroke)) = &mut gesture.paint {
                    let from = *gesture.points.last().unwrap_or(&at);
                    let more = motion::brush(&[from, at], self.size, self.hardness, self.opacity);
                    motion::combine(stroke, &more, Combine::Add);
                    self.put(*id, base, stroke, gesture.mode);
                }
                gesture.points.push(at);
            }
        }
        self.gesture = Some(gesture);
    }

    fn release(&mut self) {
        let Some(gesture) = self.gesture.take() else {
            return;
        };
        if gesture.paint.is_some() {
            return;
        }
        let points = &gesture.points;
        let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
            return;
        };
        let tiny = (first[0] - last[0]).abs() < 2.0 || (first[1] - last[1]).abs() < 2.0;
        let picked = match self.tool {
            Tool::Rectangle if !tiny => motion::rectangle(first, last),
            Tool::Ellipse if !tiny => motion::ellipse(first, last),
            Tool::Lasso if points.len() > 2 => motion::lasso(points),
            _ => return,
        };
        if let Some(id) = self.target(gesture.mode) {
            let base = self.drawn(id);
            self.put(id, &base, &picked, gesture.mode);
        }
    }

    fn entire(&mut self, mode: Combine) {
        self.click = None;
        if let Some(id) = self.target(mode) {
            let base = self.drawn(id);
            self.put(id, &base, &motion::everything(), mode);
        }
    }

    /// Does the last Wand or Color click again, with the tolerance as it is now.
    fn retolerate(&mut self) {
        let Some(click) = self.click.take() else {
            return;
        };
        let picked = self
            .palette
            .select(click.point, self.tolerance, click.connected);
        self.put(click.mask, &click.base, &picked, click.mode);
        self.click = Some(click);
    }

    /// The eyedropper: the shown effect's filter takes the color at a point.
    fn pick(&mut self, at: [f32; 2]) {
        let color = self.palette.at(pixel(at));
        let effect = self.motion.effects.get_mut(self.effect);
        if let (Some(color), Some(filter)) = (color, effect.and_then(|e| e.filter.as_mut())) {
            filter.color = color;
        }
    }

    /// Adds effects on the selection, or on the entire image without one, and shows the first.
    fn add(&mut self, effects: Vec<Effect>) {
        let mask = self.selection.filter(|id| self.motion.mask(*id).is_some());
        let first = self.motion.effects.len();
        for mut effect in effects {
            if self.motion.effects.len() < motion::MAX_EFFECTS {
                effect.mask = mask;
                self.motion.effects.push(effect);
            }
        }
        if self.motion.effects.len() > first {
            self.effect = first;
        }
    }

    fn remove(&mut self, index: usize) {
        if index >= self.motion.effects.len() {
            return;
        }
        self.motion.effects.remove(index);
        if self.effect > index || self.effect >= self.motion.effects.len() {
            self.effect = self.effect.saturating_sub(1);
        }
    }

    fn move_effect(&mut self, index: usize, up: bool) {
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        let Some(other) = other.filter(|o| *o < self.motion.effects.len()) else {
            return;
        };
        self.motion.effects.swap(index, other);
        if self.effect == index {
            self.effect = other;
        } else if self.effect == other {
            self.effect = index;
        }
    }

    /// The recipe as it is saved: without areas that hold nothing and that no effect uses.
    fn finished(&self) -> Motion {
        let mut motion = self.motion.clone();
        let effects = &motion.effects;
        motion.masks.retain(|m| {
            effects.iter().any(|e| e.mask == Some(m.id)) || m.shaped.iter().any(|v| *v > 0)
        });
        motion
    }
}

/// The mask pixel at a point.
fn pixel(at: [f32; 2]) -> [usize; 2] {
    at.map(|v| (v.max(0.0) as usize).min(MASK_SIDE - 1))
}

/// The part of the cover the preview shows.
#[derive(Clone, Copy)]
struct View {
    zoom: f32,
    /// What is in the top left corner, in shares of the cover.
    corner: Vec2,
}

impl View {
    const WHOLE: Self = Self {
        zoom: 1.0,
        corner: Vec2::ZERO,
    };

    /// Zooms around a point of the preview, which stays where it is. Points and lengths here are
    /// in shares of the preview.
    fn zoom(&mut self, at: Vec2, factor: f32) {
        let zoom = (self.zoom * factor).clamp(1.0, MAX_ZOOM);
        self.corner += at / self.zoom - at / zoom;
        self.zoom = zoom;
        self.drag(Vec2::ZERO);
    }

    fn drag(&mut self, by: Vec2) {
        let last = 1.0 - 1.0 / self.zoom;
        self.corner = (self.corner - by / self.zoom).clamp(Vec2::ZERO, Vec2::splat(last));
    }

    /// Where the entire cover is, most of it outside the preview when zoomed in.
    fn cover(&self, preview: Rect) -> Rect {
        let size = preview.size() * self.zoom;
        Rect::from_min_size(preview.min - self.corner * size, size)
    }
}

/// The selection as a picture to lay over the cover: a tint, and round it a line in black and
/// white dashes, which shows on any cover. The line is `line` pixels thick.
fn overlay(shaped: &[u8], line: usize) -> egui::ColorImage {
    let n = MASK_SIDE;
    let inside =
        |x: usize, y: usize| x < n && y < n && shaped.get(y * n + x).is_some_and(|v| *v > 127);
    let pixels = (0..n * n)
        .map(|i| {
            let (x, y) = (i % n, i / n);
            let edge = inside(x, y)
                && !(inside(x.wrapping_sub(line), y)
                    && inside(x + line, y)
                    && inside(x, y.wrapping_sub(line))
                    && inside(x, y + line));
            if edge {
                if ((x + y) / (3 * line + 1)).is_multiple_of(2) {
                    Color32::WHITE
                } else {
                    Color32::BLACK
                }
            } else {
                let cover = shaped.get(i).copied().unwrap_or(0);
                Color32::from_rgba_unmultiplied(0, 170, 255, (u16::from(cover) * 100 / 255) as u8)
            }
        })
        .collect();
    egui::ColorImage::new([n, n], pixels)
}

/// A song's own cover, decoded and squared, and its colors.
type Loaded = Option<(egui::ColorImage, Palette)>;

fn load_cover(art: PathBuf, track: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Receiver<Loaded> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let loaded = artwork::full_square(&art, &track).map(|cover| {
            let bytes = cover.pixels.iter().flat_map(|p| p.to_array()).collect();
            let [w, h] = cover.size.map(|v| v as u32);
            let side = MASK_SIDE as u32;
            let small = image::RgbaImage::from_raw(w, h, bytes).map(|full| {
                image::imageops::resize(&full, side, side, image::imageops::FilterType::Triangle)
                    .into_raw()
            });
            (cover, Palette::new(small.unwrap_or_default()))
        });
        let _ = tx.send(loaded);
        wake();
    });
    rx
}

enum Ask {
    Discard,
    Replace,
    /// A video is being made.
    Stop,
}

enum Act {
    None,
    Save,
    Remove,
    Close,
}

struct Editor {
    work: Work,
    /// What the cover is for, in words.
    what: String,
    choices: Vec<Choice>,
    chosen: usize,
    /// The recipe as opened, to tell whether there is anything to lose.
    saved: Motion,
    /// It was opened on a saved recipe, which can be removed.
    existing: bool,
    rx: Option<Receiver<Loaded>>,
    cover: Option<Arc<egui::ColorImage>>,
    still: Option<egui::TextureHandle>,
    /// The selection's picture, and the area it was made from and its line.
    overlay: Option<(Arc<Vec<u8>>, usize, egui::TextureHandle)>,
    show_selection: bool,
    view: View,
    /// The eyedropper is in hand, and whether it is pressed.
    picking: Option<bool>,
    /// The recipe as last drawn, with its filters made into masks.
    filters: Filters,
    shown: Motion,
    compare: bool,
    ask: Option<Ask>,
    export: Export,
    /// The preview's own time, which runs while the window is open, music or not.
    clock: f64,
    at: f64,
    /// When it was last drawn, and the side in pixels it is wanted at.
    drawn: Option<f64>,
    side: u32,
}

/// The playing song's animated cover on Now Playing.
#[derive(Default)]
struct Play {
    /// The recipe's file and the cover it is drawn on, and that cover's file time.
    key: Option<(String, PathBuf)>,
    stamp: Option<SystemTime>,
    motion: Option<Motion>,
    rx: Option<Receiver<Loaded>>,
    cover: Option<Arc<egui::ColorImage>>,
    /// What Now Playing asked for in the last frame: the key, the song's file and the side.
    want: Option<((String, PathBuf), PathBuf, u32)>,
    /// The animation's own time: it only runs while music plays, so it stops on pause.
    clock: f64,
    at: f64,
    /// When it was last drawn and at what side, and when it was first.
    drawn: Option<(f64, u32)>,
    shown: f64,
}

#[derive(Default)]
pub struct Anim {
    editor: Option<Box<Editor>>,
    play: Play,
    /// One renderer for Now Playing and one for the window's preview.
    live: Option<Renderer>,
    preview: Option<Renderer>,
    /// The renderer could not start: still covers, and no further tries.
    failed: bool,
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

impl Anim {
    /// The library was listed again: a cover that changed on disk is read again.
    pub(super) fn refresh(&mut self) {
        let play = &mut self.play;
        if play
            .key
            .as_ref()
            .is_some_and(|k| modified(&k.1) != play.stamp)
        {
            play.key = None;
        }
    }

    pub(super) fn destroy(&mut self) {
        // a video being made has a renderer too
        self.editor = None;
        free(&mut self.live);
        free(&mut self.preview);
    }
}

impl Play {
    fn cover_file(&self) -> Option<&Path> {
        self.key.as_ref().map(|key| key.1.as_path())
    }
}

/// Deletes the renderer in `slot` and all it keeps on the graphics card.
fn free(slot: &mut Option<Renderer>) {
    if let Some(mut renderer) = slot.take() {
        renderer.destroy();
    }
}

/// The renderer in `slot`, made on first use. The first failure is the last try.
fn start<'a>(
    slot: &'a mut Option<Renderer>,
    failed: &mut bool,
    error: &mut Option<String>,
    frame: &mut eframe::Frame,
) -> Option<&'a mut Renderer> {
    if slot.is_none() && !*failed {
        match Renderer::new(frame) {
            Ok(renderer) => *slot = Some(renderer),
            Err(e) => {
                *failed = true;
                *error = Some(format!("Animated covers can't play here: {e}"));
            }
        }
    }
    slot.as_mut()
}

/// How long to sleep for the next picture, `since` seconds after the last one. egui wakes a
/// frame early, so that is added.
fn until_next(ctx: &egui::Context, since: f64) -> Duration {
    let early = ctx.input(|i| i.predicted_dt);
    Duration::from_secs_f32((1.0 / FPS - since).max(0.0) as f32 + early)
}

/// Whether the last picture is old enough for another.
fn due(since: f64) -> bool {
    since >= 1.0 / FPS - 0.004
}

/// The cover a recipe is assigned as.
fn recipe(file: String) -> Moving {
    Moving {
        file,
        square: Square {
            x: 0.0,
            y: 0.0,
            side: 1.0,
        },
        first_frame: false,
    }
}

/// A question over everything else. `Some(true)` is the first button.
pub(super) fn ask(ctx: &egui::Context, text: &str, yes: &str, no: &str) -> Option<bool> {
    let modal = egui::Modal::new(egui::Id::new("cover-question"))
        .frame(egui::Frame::popup(&ctx.style()).inner_margin(18.0))
        .show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(text);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(yes).clicked() {
                    Some(true)
                } else {
                    ui.button(no).clicked().then_some(false)
                }
            })
            .inner
        });
    modal.inner.or(modal.should_close().then_some(false))
}

fn slider<'a>(
    value: &'a mut f32,
    range: std::ops::RangeInclusive<f32>,
    unit: SettingUnit,
    log: bool,
) -> egui::Slider<'a> {
    // shares under a tenth keep a decimal, or a small size reads as 1% from end to end
    let fine = *range.end() <= 0.1;
    let slider = egui::Slider::new(value, range).logarithmic(log);
    match unit {
        SettingUnit::Percent => slider
            .custom_formatter(move |v, _| {
                if fine {
                    format!("{:.1}%", v * 100.0)
                } else {
                    format!("{:.0}%", v * 100.0)
                }
            })
            .custom_parser(|s| {
                let number = s.trim().trim_end_matches('%').trim().parse::<f64>();
                number.ok().map(|v| v / 100.0)
            }),
        SettingUnit::Degrees => slider.suffix("°").fixed_decimals(0),
        SettingUnit::Seconds => slider.suffix(" s").fixed_decimals(1),
        SettingUnit::Plain => slider.fixed_decimals(2),
    }
}

impl Editor {
    /// The cover once it is read, as a texture too.
    fn receive(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.rx else {
            return;
        };
        match rx.try_recv() {
            Ok(loaded) => {
                if let Some((cover, palette)) = loaded {
                    let options = egui::TextureOptions {
                        mipmap_mode: Some(egui::TextureFilter::Linear),
                        ..egui::TextureOptions::LINEAR
                    };
                    self.still = Some(ctx.load_texture("animate-still", cover.clone(), options));
                    self.cover = Some(Arc::new(cover));
                    self.work.palette = palette;
                }
                self.rx = None;
            }
            Err(TryRecvError::Disconnected) => self.rx = None,
            Err(TryRecvError::Empty) => {}
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        // redo first: Ctrl+Z alone would take Ctrl+Shift+Z too
        let redo = Modifiers::COMMAND | Modifiers::SHIFT;
        if ctx.input_mut(|i| i.consume_key(redo, Key::Z)) {
            self.work.travel(false);
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            self.work.travel(true);
        }
        if self.picking.is_some() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.picking = None;
        }
    }

    fn tools(&mut self, ui: &mut egui::Ui, width: f32) {
        let gap = ui.spacing().item_spacing.x;
        let each = vec2((width - 3.0 * gap) / 4.0, 26.0);
        for row in Tool::ALL.chunks(4) {
            ui.horizontal(|ui| {
                for &tool in row {
                    let chosen = self.work.tool == tool;
                    let button = |ui: &mut egui::Ui| {
                        let icon = egui::Id::new("tool-icon");
                        let picture = egui::Atom::custom(icon, vec2(16.0, 16.0));
                        let drawn =
                            egui::Button::selectable(chosen, (picture, tool.name())).atom_ui(ui);
                        if let Some(rect) = drawn.rect(icon) {
                            let look = ui.style().interact_selectable(&drawn.response, chosen);
                            tool.icon(ui.painter(), rect.center(), look.text_color());
                        }
                        drawn.response
                    };
                    if ui
                        .add_sized(each, button)
                        .on_hover_text(tool.hint())
                        .clicked()
                    {
                        self.work.tool = tool;
                        self.work.gesture = None;
                        self.work.click = None;
                        self.picking = None;
                        if tool == Tool::Entire {
                            let mode = self.work.mode_with(ui.input(|i| i.modifiers));
                            self.work.entire(mode);
                        }
                    }
                }
            });
        }
    }

    /// The cover with its effects, where the tools are used.
    fn canvas(&mut self, ui: &mut egui::Ui, width: f32, side: f32, live: Option<egui::TextureId>) {
        let ctx = ui.ctx().clone();
        let (outer, _) = ui.allocate_exact_size(vec2(width, side), Sense::hover());
        let rect = Rect::from_center_size(outer.center(), vec2(side, side));
        let response = ui.interact(rect, ui.id().with("canvas"), Sense::click_and_drag());
        let whole = (side * ctx.pixels_per_point()).ceil() as u32;
        self.side = if self.view.zoom > 1.0 {
            whole.max(MAX_SIDE)
        } else {
            whole
        };
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, style::raised());
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let Some(still) = self.still.as_ref().map(egui::TextureHandle::id) else {
            let text = if self.rx.is_some() {
                "Loading the cover..."
            } else {
                "This song's cover could not be read."
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(style::size::BODY),
                style::cream_dim(),
            );
            return;
        };
        if response.contains_pointer()
            && let Some(at) = ui.input(|i| i.pointer.hover_pos())
        {
            let (factor, scroll) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            self.view.zoom((at - rect.min) / side, factor);
            self.view.drag(scroll / side);
        }
        if response.dragged_by(PointerButton::Middle) {
            self.view.drag(response.drag_delta() / side);
        }
        let cover = self.view.cover(rect);
        let scale = cover.width() / MASK_SIDE as f32;
        let to_mask = |p: Pos2| {
            let n = MASK_SIDE as f32;
            // what is dragged past the preview's edge stops at what can be seen
            let at = (rect.clamp(p) - cover.min) / scale;
            [at.x, at.y].map(|v| v.clamp(0.0, n))
        };
        let to_screen = |p: [f32; 2]| cover.min + vec2(p[0], p[1]) * scale;

        // not left to egui's click and drag: a brush has to paint as soon as it is pressed
        let (pressed, down, pointer) = ui.input(|i| {
            let p = &i.pointer;
            (p.primary_pressed(), p.primary_down(), p.interact_pos())
        });
        if pressed
            && (response.is_pointer_button_down_on() || response.clicked())
            && let Some(at) = response.interact_pointer_pos().or(pointer)
        {
            if self.picking.is_some() {
                self.picking = Some(true);
            } else {
                let keys = ui.input(|i| i.modifiers);
                self.work.press(to_mask(at), keys);
            }
            // a press on the cover should show what it selected
            self.show_selection = true;
        }
        if let Some(at) = pointer {
            if self.picking == Some(true) {
                self.work.pick(to_mask(at));
            }
            self.work.drag(to_mask(at));
        }
        if !down {
            self.work.release();
            if self.picking == Some(true) {
                self.picking = None;
            }
        }

        let shown = live.filter(|_| !self.compare).unwrap_or(still);
        painter.image(shown, cover, uv, Color32::WHITE);

        // an effect kept to a color shows where that is, unless another area is being selected
        let work = &self.work;
        let filtered = work
            .motion
            .effects
            .get(work.effect)
            .filter(|e| e.filter.is_some() && e.mask == work.selection)
            .and_then(|_| self.shown.effects.get(work.effect)?.mask)
            .and_then(|id| self.shown.mask(id));
        let area = filtered
            .or_else(|| work.motion.mask(work.selection?))
            .filter(|_| self.show_selection && !self.compare);
        if let Some(mask) = area {
            // as thick on the screen at any zoom
            let line = (6.0 / self.view.zoom).round().max(1.0) as usize;
            let stale = !matches!(&self.overlay, Some((from, had, _))
                if Arc::ptr_eq(from, &mask.shaped) && *had == line);
            if stale {
                let picture = overlay(&mask.shaped, line);
                let texture =
                    ctx.load_texture("animate-selection", picture, egui::TextureOptions::LINEAR);
                self.overlay = Some((mask.shaped.clone(), line, texture));
            }
            if let Some((_, _, texture)) = &self.overlay {
                painter.image(texture.id(), cover, uv, Color32::WHITE);
            }
        }

        // lines in white on black, which show on any cover
        let strokes = [
            Stroke::new(3.5_f32, Color32::from_black_alpha(200)),
            Stroke::new(1.5_f32, Color32::WHITE),
        ];
        if let Some(gesture) = self.work.gesture.as_ref().filter(|g| g.paint.is_none()) {
            let mut line: Vec<Pos2> = gesture.points.iter().map(|p| to_screen(*p)).collect();
            let ends = line.first().copied().zip(line.last().copied());
            match (self.work.tool, ends) {
                (Tool::Rectangle, Some((a, b))) => {
                    line = vec![a, pos2(b.x, a.y), b, pos2(a.x, b.y), a];
                }
                (Tool::Ellipse, Some((a, b))) => {
                    let (centre, radius) = (a + (b - a) / 2.0, (b - a) / 2.0);
                    line = (0..=64)
                        .map(|i| {
                            let (sin, cos) = (i as f32 / 64.0 * std::f32::consts::TAU).sin_cos();
                            centre + vec2(cos * radius.x, sin * radius.y)
                        })
                        .collect();
                }
                _ => {}
            }
            for stroke in strokes {
                painter.add(egui::Shape::line(line.clone(), stroke));
            }
        }
        if response.hovered() || response.dragged() {
            match response.hover_pos().or(response.interact_pointer_pos()) {
                // the color it would take, beside the pointer
                Some(at) if self.picking.is_some() => {
                    ctx.set_cursor_icon(CursorIcon::Crosshair);
                    if let Some([r, g, b]) = self.work.palette.at(pixel(to_mask(at))) {
                        let to = |edge: f32, by: f32| if edge > 40.0 { by } else { -by };
                        let spot =
                            at + vec2(to(rect.right() - at.x, 22.0), -to(at.y - rect.top(), 22.0));
                        painter.circle_filled(spot, 13.0, Color32::from_rgb(r, g, b));
                        for stroke in strokes {
                            painter.circle_stroke(spot, 13.0, stroke);
                        }
                    }
                }
                Some(at) if self.work.tool.paints() => {
                    ctx.set_cursor_icon(CursorIcon::None);
                    let radius = (self.work.size / 2.0 * scale).max(2.0);
                    for stroke in strokes {
                        painter.circle_stroke(at, radius, stroke);
                    }
                }
                _ => ctx.set_cursor_icon(CursorIcon::Crosshair),
            }
        }
    }

    /// The options of the tool in hand, and of the area it changes.
    fn options(&mut self, ui: &mut egui::Ui) {
        let work = &mut self.work;
        let area = work.selection.and_then(|id| work.motion.mask(id));
        let (name, has) = (area.map(|m| m.name.clone()), area.is_some());
        let full = !has && work.motion.masks.len() >= motion::MAX_MASKS;
        ui.horizontal(|ui| {
            let text = match &name {
                Some(name) => format!("Selection: {name}"),
                None if full => "No more areas: delete one first".to_owned(),
                None => "Nothing selected".to_owned(),
            };
            ui.add(egui::Label::new(RichText::new(text).color(style::cream_dim())).truncate());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(has, egui::Button::new("New Selection"))
                    .on_hover_text("Leave this area as it is and select another")
                    .clicked()
                {
                    work.set_selection(None);
                }
                let zoom = format!("{:.0}%", self.view.zoom * 100.0);
                let button = egui::Button::new(zoom).min_size(vec2(54.0, 0.0));
                if ui
                    .add(button)
                    .on_hover_text(
                        "Ctrl+scroll on the cover zooms to the mouse. Scroll or drag with the middle button to move. Press here to see the whole cover",
                    )
                    .clicked()
                {
                    self.view = View::WHOLE;
                }
            });
        });
        ui.spacing_mut().slider_width = 160.0;
        match work.tool {
            Tool::Wand | Tool::Color => {
                let changed = ui
                    .add(
                        slider(&mut work.tolerance, 0.0..=1.0, SettingUnit::Percent, false)
                            .text("Tolerance"),
                    )
                    .changed();
                if changed {
                    work.retolerate();
                }
            }
            Tool::Brush | Tool::Eraser => {
                ui.add(
                    egui::Slider::new(&mut work.size, 2.0..=400.0)
                        .logarithmic(true)
                        .fixed_decimals(0)
                        .text("Size"),
                );
                for (label, value) in [
                    ("Hardness", &mut work.hardness),
                    ("Opacity", &mut work.opacity),
                ] {
                    ui.add(slider(value, 0.0..=1.0, SettingUnit::Percent, false).text(label));
                }
            }
            Tool::Lasso | Tool::Rectangle | Tool::Ellipse | Tool::Entire => {}
        }
        if !work.tool.paints() {
            ui.horizontal(|ui| {
                for (mode, label, hint) in [
                    (Combine::Replace, "Replace", "The new pick is the selection"),
                    (Combine::Add, "Add", "Add to the selection (or hold Shift)"),
                    (
                        Combine::Subtract,
                        "Subtract",
                        "Take away from the selection (or hold Alt)",
                    ),
                ] {
                    ui.selectable_value(&mut work.mode, mode, label)
                        .on_hover_text(hint);
                }
            });
        }
        let show = &mut self.show_selection;
        let Some(mask) = work.selection.and_then(|id| work.motion.mask_mut(id)) else {
            style::checkbox(ui, show, "Show Selection");
            return;
        };
        let mut feather = mask.feather;
        let soften = ui.add(
            egui::Slider::new(&mut feather, motion::FEATHER_RANGE)
                .fixed_decimals(0)
                .text("Feather"),
        );
        if soften.changed() && feather != mask.feather {
            mask.feather = feather;
            mask.reshape();
        }
        ui.horizontal(|ui| {
            if style::checkbox(ui, &mut mask.inverted, "Invert").changed() {
                mask.reshape();
                work.click = None;
            }
            ui.add_space(8.0);
            style::checkbox(ui, show, "Show Selection");
        });
    }

    /// The effects, in the order they are drawn.
    fn effect_list(&mut self, ui: &mut egui::Ui) {
        let work = &mut self.work;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Effects").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("+ Add", |ui| {
                    for kind in Kind::all() {
                        if ui.button(kind.name()).clicked() {
                            work.add(vec![Effect {
                                on: true,
                                mask: None,
                                filter: None,
                                beat: 0.0,
                                kind,
                            }]);
                            ui.close();
                        }
                    }
                    ui.separator();
                    ui.menu_button("Presets", |ui| {
                        for (name, make) in motion::PRESETS {
                            if ui.button(name).clicked() {
                                work.add(make());
                                ui.close();
                            }
                        }
                    });
                });
            });
        });
        let (mut choose, mut remove, mut moved) = (None, None, None);
        let count = work.motion.effects.len();
        ui.allocate_ui(vec2(RIGHT, 140.0), |ui| {
            ui.set_min_size(vec2(RIGHT, 140.0));
            style::scroll()
                .id_salt("animate-effects")
                .max_height(140.0)
                .show(ui, |ui| {
                    if count == 0 {
                        ui.label(RichText::new("No effects yet").color(style::cream_dim()));
                    }
                    for (i, effect) in work.motion.effects.iter_mut().enumerate() {
                        let mut area = match effect.mask {
                            None => "Entire Image".to_owned(),
                            Some(id) => work
                                .motion
                                .masks
                                .iter()
                                .find(|m| m.id == id)
                                .map_or("Deleted Area".to_owned(), |m| m.name.clone()),
                        };
                        if effect.filter.is_some() {
                            area.push_str(", by color");
                        }
                        ui.push_id(i, |ui| {
                            ui.horizontal(|ui| {
                                style::checkbox(ui, &mut effect.on, "")
                                    .on_hover_text("Show this effect");
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").on_hover_text("Delete").clicked() {
                                            remove = Some(i);
                                        }
                                        if ui
                                            .add_enabled(
                                                i + 1 < count,
                                                egui::Button::new("⬇").small(),
                                            )
                                            .on_hover_text("Draw later, over the others")
                                            .clicked()
                                        {
                                            moved = Some((i, false));
                                        }
                                        if ui
                                            .add_enabled(i > 0, egui::Button::new("⬆").small())
                                            .on_hover_text("Draw earlier, under the others")
                                            .clicked()
                                        {
                                            moved = Some((i, true));
                                        }
                                        let text = format!("{}  ·  {area}", effect.kind.name());
                                        let row = egui::Button::selectable(work.effect == i, text)
                                            .truncate()
                                            .min_size(vec2(ui.available_width(), 0.0));
                                        if ui.add(row).clicked() {
                                            choose = Some(i);
                                        }
                                    },
                                );
                            });
                        });
                    }
                });
        });
        if choose.is_some() || moved.is_some() || remove.is_some() {
            self.picking = None;
        }
        if let Some(i) = choose {
            work.choose_effect(i);
        }
        if let Some((i, up)) = moved {
            work.move_effect(i, up);
        }
        if let Some(i) = remove {
            work.remove(i);
        }
    }

    /// The chosen effect's area and settings, or the presets to start from.
    fn effect_settings(&mut self, ui: &mut egui::Ui) {
        let work = &mut self.work;
        if work.motion.effects.is_empty() {
            ui.label("Start with a preset");
            let gap = ui.spacing().item_spacing.x;
            let each = vec2((RIGHT - gap) / 2.0, 30.0);
            for row in motion::PRESETS.chunks(2) {
                ui.horizontal(|ui| {
                    for (name, make) in row {
                        if ui.add_sized(each, egui::Button::new(*name)).clicked() {
                            work.add(make());
                        }
                    }
                });
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Or add one effect with + Add. Select part of the cover first to keep an effect inside it.",
                )
                .small()
                .weak(),
            );
            return;
        }
        let index = work.effect.min(work.motion.effects.len() - 1);
        work.effect = index;
        let current = work.motion.effects[index].mask;
        let mut area = current;
        ui.horizontal(|ui| {
            ui.label("Area");
            let name = |id: u32| {
                work.motion
                    .mask(id)
                    .map_or("Deleted Area", |m| m.name.as_str())
            };
            egui::ComboBox::from_id_salt("animate-area")
                .width(120.0)
                .truncate()
                .selected_text(current.map_or("Entire Image", name))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut area, None, "Entire Image");
                    for mask in &work.motion.masks {
                        ui.selectable_value(&mut area, Some(mask.id), &mask.name);
                    }
                });
            let other = work.selection.is_some() && work.selection != current;
            if ui
                .add_enabled(other, egui::Button::new("Use Selection").selected(other))
                .on_hover_text(
                    "This effect is in another area than the one selected. Press to move it here",
                )
                .clicked()
            {
                area = work.selection;
            }
        });
        if area != current {
            work.motion.effects[index].mask = area;
            work.set_selection(area);
        }
        let mut delete = None;
        ui.horizontal(|ui| {
            ui.label("Name");
            let mask = area.and_then(|id| work.motion.mask_mut(id));
            let has = mask.is_some();
            match mask {
                Some(mask) => {
                    ui.add(
                        egui::TextEdit::singleline(&mut mask.name)
                            .char_limit(32)
                            .desired_width(150.0),
                    );
                }
                None => {
                    ui.add_enabled(
                        false,
                        egui::TextEdit::singleline(&mut "Entire Image").desired_width(150.0),
                    );
                }
            }
            if ui
                .add_enabled(has, egui::Button::new("Delete Area"))
                .on_hover_text("Effects that use it are switched off")
                .clicked()
            {
                delete = area;
            }
        });
        if let Some(id) = delete {
            work.motion.remove_mask(id);
            work.set_selection(None);
        }
        let had = self.picking;
        self.filter_settings(ui, index);
        if had.is_none() && self.picking.is_some() {
            // the cover shows this effect's color, not some other area
            let area = self.work.motion.effects[index].mask;
            self.work.set_selection(area);
            self.show_selection = true;
        }
        let work = &mut self.work;
        ui.separator();
        let effect = &mut work.motion.effects[index];
        ui.spacing_mut().slider_width = 140.0;
        egui::Grid::new("animate-settings")
            .num_columns(2)
            .min_col_width(84.0)
            .show(ui, |ui| {
                if let Some(color) = effect.kind.color_mut() {
                    ui.label("Color");
                    ui.color_edit_button_srgb(color);
                    ui.end_row();
                }
                for (label, value, range, unit, log) in effect.kind.settings() {
                    ui.label(label);
                    ui.add(slider(value, range, unit, log));
                    ui.end_row();
                }
                ui.label("React to music");
                ui.add(slider(
                    &mut effect.beat,
                    motion::BEAT_RANGE,
                    SettingUnit::Percent,
                    false,
                ))
                .on_hover_text("How much the effect swells with the beat. 0% is not at all.");
                ui.end_row();
            });
    }

    /// Which colors of the cover an effect is kept to.
    fn filter_settings(&mut self, ui: &mut egui::Ui, index: usize) {
        let mut filter = self.work.motion.effects[index].filter;
        let before = filter.map(|f| f.exclude);
        let mut exclude = before;
        ui.horizontal(|ui| {
            ui.label("Colors");
            let name = |exclude| match exclude {
                None => "Every Color",
                Some(false) => "Only This Color",
                Some(true) => "All But This Color",
            };
            egui::ComboBox::from_id_salt("animate-filter")
                .width(140.0)
                .selected_text(name(before))
                .show_ui(ui, |ui| {
                    for choice in [None, Some(false), Some(true)] {
                        ui.selectable_value(&mut exclude, choice, name(choice));
                    }
                });
            if exclude != before {
                // until a color is picked, one the cover has
                let middle = self.work.palette.at([MASK_SIDE / 2; 2]);
                let old = filter.unwrap_or(Filter {
                    color: middle.unwrap_or_default(),
                    ..Filter::default()
                });
                filter = exclude.map(|exclude| Filter { exclude, ..old });
                self.picking = match (before, exclude) {
                    (None, Some(_)) => Some(false),
                    (_, None) => None,
                    _ => self.picking,
                };
            }
            let on = filter.is_some();
            let mut unused = [90; 3];
            ui.add_enabled_ui(on, |ui| {
                ui.color_edit_button_srgb(filter.as_mut().map_or(&mut unused, |f| &mut f.color));
            });
            let button = egui::Button::new("Pick").selected(self.picking.is_some());
            if ui
                .add_enabled(on, button)
                .on_hover_text("Then click the color on the cover")
                .clicked()
            {
                self.picking = match self.picking {
                    None => Some(false),
                    Some(_) => None,
                };
            }
        });
        let mut unused = Filter::default().tolerance;
        ui.spacing_mut().slider_width = 140.0;
        ui.add_enabled(
            filter.is_some(),
            slider(
                filter.as_mut().map_or(&mut unused, |f| &mut f.tolerance),
                0.0..=1.0,
                SettingUnit::Percent,
                false,
            )
            .text("Tolerance"),
        )
        .on_hover_text("How far from the color still counts");
        self.work.motion.effects[index].filter = filter;
    }

    /// The whole window.
    fn ui(&mut self, ui: &mut egui::Ui, live: Option<egui::TextureId>) -> Act {
        let mut act = Act::None;
        popout::footer(ui, "animate-footer", |ui| {
            self.export.row(ui);
            ui.horizontal(|ui| {
                if self.choices.len() > 1 {
                    ui.label("Use it for");
                    for (i, choice) in self.choices.iter().enumerate() {
                        ui.radio_value(&mut self.chosen, i, &choice.label);
                    }
                } else {
                    ui.label(format!("For {}", self.what));
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.work.undo.is_empty(), egui::Button::new("Undo"))
                    .on_hover_text("Ctrl+Z")
                    .clicked()
                {
                    self.work.travel(true);
                }
                if ui
                    .add_enabled(!self.work.redo.is_empty(), egui::Button::new("Redo"))
                    .on_hover_text("Ctrl+Shift+Z")
                    .clicked()
                {
                    self.work.travel(false);
                }
                self.compare = ui
                    .button("Hold To Compare")
                    .on_hover_text("Shows the cover as it was while held")
                    .is_pointer_button_down_on();
                let some = !self.work.motion.effects.is_empty();
                self.export.button(ui, some);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // these close the window
                    let busy = self.export.running();
                    if ui
                        .add_enabled(some && !busy, egui::Button::new("Save"))
                        .on_disabled_hover_text(if busy {
                            "A video is being made"
                        } else {
                            "Add an effect first"
                        })
                        .clicked()
                    {
                        act = Act::Save;
                    }
                    let remove = RichText::new("Remove Animated Cover").color(style::danger());
                    if self.existing
                        && ui
                            .add_enabled(!busy, egui::Button::new(remove))
                            .on_hover_text("Takes it away from the songs chosen above")
                            .clicked()
                    {
                        act = Act::Remove;
                    }
                });
            });
        });
        // the cover takes what the tools, their options and the effects leave
        let room = ui.available_size();
        let width = (room.x - RIGHT - 12.0).max(340.0);
        let high = room.y;
        let side = width.min(high - 232.0).max(200.0).floor();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.set_height(high);
                self.tools(ui, width);
                self.canvas(ui, width, side, live);
                style::scroll()
                    .id_salt("animate-options")
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.options(ui));
            });
            ui.add_space(12.0 - ui.spacing().item_spacing.x);
            ui.vertical(|ui| {
                ui.set_width(RIGHT);
                ui.set_height(high);
                self.effect_list(ui);
                ui.separator();
                style::scroll()
                    .id_salt("animate-effect")
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.effect_settings(ui));
            });
        });
        act
    }
}

impl Skratch {
    /// Whether any of these songs has a moving cover of this sort: a recipe, or a video.
    pub(super) fn has_moving(&self, ids: &[i64], recipe: bool) -> bool {
        ids.iter()
            .filter_map(|id| self.track(*id))
            .filter_map(|t| self.moving_of(t))
            .any(|m| m.is_recipe() == recipe)
    }

    /// Whether these songs can be animated: the first needs a cover to draw on.
    pub(super) fn can_animate(&self, ids: &[i64]) -> bool {
        ids.first()
            .filter(|id| **id > 0)
            .and_then(|id| self.track(*id))
            .is_some_and(|t| t.artwork.is_some())
    }

    /// Opens the window for these songs, on the first one's cover and its saved recipe.
    pub(super) fn open_animate(&mut self, ids: Vec<i64>) {
        if !self.can_animate(&ids) {
            return;
        }
        let ids: Vec<i64> = ids.into_iter().filter(|id| *id > 0).collect();
        let unsaved = self
            .anim
            .editor
            .as_ref()
            .is_some_and(|e| e.work.motion != e.saved);
        if unsaved {
            self.message("Save or close the open Animate Cover window first".to_owned());
            return;
        }
        let Some(track) = self.track(ids[0]).cloned() else {
            return;
        };
        let Some(art) = track.artwork.clone() else {
            return;
        };
        let what = match ids.len() {
            1 => format!("\"{}\"", track.title),
            n => format!("{n} songs"),
        };
        let choices = choices(&ids, &self.tracks);
        let saved = self.moving_of(&track).filter(|m| m.is_recipe()).cloned();
        // the album's cover is changed for the album, unless some songs were picked out
        let album = saved.is_some() && ids.len() == 1 && !self.state.moving.contains_key(&ids[0]);
        let chosen = if album { choices.len() - 1 } else { 0 };
        let mut existing = false;
        let motion = match saved.map(|m| motion::load(&self.data_dir, &m.file)) {
            Some(Ok(motion)) => {
                existing = true;
                motion
            }
            Some(Err(e)) => {
                self.message(format!("Could not read the animated cover: {e:#}"));
                Motion::default()
            }
            None => Motion::default(),
        };
        self.anim.editor = Some(Box::new(Editor {
            saved: motion.clone(),
            work: Work::new(motion),
            what,
            choices,
            chosen,
            existing,
            rx: Some(load_cover(art, track.path.clone(), self.wake.clone())),
            cover: None,
            still: None,
            overlay: None,
            show_selection: true,
            view: View::WHOLE,
            picking: None,
            filters: Filters::default(),
            shown: Motion::default(),
            compare: false,
            ask: None,
            export: Export::new(track),
            clock: 0.0,
            at: 0.0,
            drawn: None,
            side: 0,
        }));
    }

    /// The animated cover as a texture, and how far it has faded in, for a song whose moving
    /// cover is the recipe `file`, drawn `points` wide. It is drawn at the start of the next
    /// frame (see `poll_motion`); until then, and when it can't be, this is `None`.
    pub(super) fn animated_cover(
        &mut self,
        ctx: &egui::Context,
        track: &Track,
        file: String,
        points: f32,
    ) -> Option<(egui::TextureId, f32)> {
        if self.anim.failed {
            return None;
        }
        let key = (file, track.artwork.clone()?);
        let wanted = ((points * ctx.pixels_per_point()).ceil() as u32).div_ceil(128) * 128;
        let side = wanted.min(MAX_SIDE);
        let play = &mut self.anim.play;
        play.want = Some((key.clone(), track.path.clone(), side));
        if play.key.as_ref() != Some(&key) {
            ctx.request_repaint();
            return None;
        }
        let ready = play.motion.is_some() && play.cover.is_some();
        let Some((at, drawn)) = play.drawn else {
            // the thread reading the cover wakes the window; then it is drawn next frame
            if ready {
                ctx.request_repaint();
            }
            return None;
        };
        let now = ctx.input(|i| i.time);
        if drawn != side {
            ctx.request_repaint();
        } else if self.playing && play.motion.as_ref().is_some_and(Motion::is_live) {
            ctx.request_repaint_after(until_next(ctx, now - at));
        }
        let t = ((now - play.shown) / FADE).clamp(0.0, 1.0) as f32;
        if t < 1.0 {
            ctx.request_repaint();
        }
        let id = self.anim.live.as_ref()?.id();
        Some((id, t * t * (3.0 - 2.0 * t)))
    }

    /// At the start of every frame: draws the animated cover Now Playing asked for in the last
    /// one, and the window's preview.
    pub(super) fn poll_motion(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let now = ctx.input(|i| i.time);
        let mut error = None;
        if let Some((key, track, side)) = self.anim.play.want.take() {
            let play = &mut self.anim.play;
            if play.key.as_ref() != Some(&key) {
                play.motion = match motion::load(&self.data_dir, &key.0) {
                    Ok(motion) => Some(motion),
                    Err(e) => {
                        error = Some(format!("Could not read an animated cover: {e:#}"));
                        None
                    }
                };
                play.stamp = modified(&key.1);
                play.rx = Some(load_cover(key.1.clone(), track, self.wake.clone()));
                play.key = Some(key);
                play.cover = None;
                play.drawn = None;
                play.clock = 0.0;
            }
            if let Some(Ok(loaded)) = play.rx.as_ref().map(Receiver::try_recv) {
                play.cover = loaded.map(|(cover, palette)| {
                    if let Some(motion) = &mut play.motion {
                        *motion = Filters::default().apply(motion, &palette);
                    }
                    Arc::new(cover)
                });
                play.rx = None;
            }
            if self.playing {
                play.clock += (now - play.at).clamp(0.0, 0.1);
            }
            play.at = now;
            if let (Some(motion), Some(cover)) = (&play.motion, &play.cover) {
                let runs = self.playing && motion.is_live();
                let draw = play
                    .drawn
                    .is_none_or(|(at, drawn)| drawn != side || (runs && due(now - at)));
                if draw
                    && let Some(renderer) = start(
                        &mut self.anim.live,
                        &mut self.anim.failed,
                        &mut error,
                        frame,
                    )
                {
                    renderer.render(frame, cover, motion, side, play.clock, self.beat);
                    if play.drawn.is_none() {
                        play.shown = now;
                    }
                    play.drawn = Some((now, side));
                }
            }
        } else if self.anim.play.key.is_some()
            && now - self.anim.play.at > KEEP
            && self.current().and_then(|t| t.artwork.as_deref()) != self.anim.play.cover_file()
        {
            // another song has been on for a while
            self.anim.play = Play::default();
            free(&mut self.anim.live);
        }
        if self.anim.editor.is_none() {
            free(&mut self.anim.preview);
        }
        if let Some(editor) = self.anim.editor.as_mut() {
            editor.export.step(ctx, frame, &self.wake);
            editor.receive(ctx);
            editor.clock += (now - editor.at).clamp(0.0, 0.1);
            editor.at = now;
            if let Some(cover) = &editor.cover
                && editor.side > 0
                && !self.anim.failed
            {
                let since = editor.drawn.map_or(f64::MAX, |at| now - at);
                if due(since)
                    && let Some(renderer) = start(
                        &mut self.anim.preview,
                        &mut self.anim.failed,
                        &mut error,
                        frame,
                    )
                {
                    let work = &editor.work;
                    editor.shown = editor.filters.apply(&work.motion, &work.palette);
                    let motion = &editor.shown;
                    renderer.render(frame, cover, motion, editor.side, editor.clock, self.beat);
                    editor.drawn = Some(now);
                }
                let since = editor.drawn.map_or(0.0, |at| now - at);
                ctx.request_repaint_after(until_next(ctx, since));
            }
        }
        if let Some(error) = error {
            self.message(error);
        }
    }

    /// Every frame: runs the window.
    pub(super) fn animate_window(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.anim.editor.take() else {
            return;
        };
        let live = self
            .anim
            .preview
            .as_ref()
            .filter(|_| editor.drawn.is_some())
            .map(Renderer::id);
        let mut act = Act::None;
        let (mut replace, mut stopped) = (false, false);
        let (size, min) = (vec2(880.0, 890.0), vec2(700.0, 620.0));
        let right = self.state.look.buttons_right;
        let now = self
            .current()
            .filter(|t| t.path == *editor.export.song())
            .map(|_| self.state.position);
        let wake = self.wake.clone();
        let open = popout::show(ctx, "Animate Cover", size, min, right, |ui| {
            let ctx = ui.ctx().clone();
            if editor.ask.is_none() && !editor.export.is_open() {
                editor.keys(&ctx);
            }
            act = editor.ui(ui, live);
            let (work, cover, filters) = (&editor.work, &editor.cover, &mut editor.filters);
            editor.export.settings(&ctx, now, &wake, || {
                Some((filters.apply(&work.motion, &work.palette), cover.clone()?))
            });
            // one undo step per drag, and per name typed
            if !ctx.input(|i| i.pointer.any_down()) && !ctx.wants_keyboard_input() {
                editor.work.commit();
            }
            match editor.ask {
                Some(Ask::Discard) => match ask(
                    &ctx,
                    "Close without saving? The changes to this animated cover are lost.",
                    "Discard Changes",
                    "Keep Editing",
                ) {
                    Some(true) => act = Act::Close,
                    Some(false) => editor.ask = None,
                    None => {}
                },
                Some(Ask::Replace) => {
                    let text =
                        "These songs have a video as their moving cover. Saving replaces it.";
                    if let Some(yes) = ask(&ctx, text, "Replace It", "Cancel") {
                        editor.ask = None;
                        replace = yes;
                    }
                }
                Some(Ask::Stop) => {
                    let text = "A video is still being made. Stop it and close?";
                    match ask(&ctx, text, "Stop It", "Keep Going") {
                        Some(true) => {
                            editor.ask = None;
                            editor.export.stop();
                            stopped = true;
                        }
                        Some(false) => editor.ask = None,
                        None if !editor.export.running() => editor.ask = None,
                        None => {}
                    }
                }
                None => {}
            }
        });
        if !open || stopped {
            if editor.export.running() {
                editor.ask = Some(Ask::Stop);
                ctx.request_repaint();
            } else if editor.work.motion != editor.saved {
                editor.ask = Some(Ask::Discard);
                ctx.request_repaint();
            } else {
                act = Act::Close;
            }
        }
        if replace && self.save_animated(&editor) {
            return;
        }
        match act {
            Act::None => {}
            Act::Close => return,
            Act::Remove => {
                self.set_moving(&editor.choices[editor.chosen], None);
                return;
            }
            Act::Save => {
                if self.has_moving(&editor.choices[editor.chosen].ids, false) {
                    editor.ask = Some(Ask::Replace);
                    ctx.request_repaint();
                } else if self.save_animated(&editor) {
                    return;
                }
            }
        }
        self.anim.editor = Some(editor);
    }

    /// Writes the recipe and gives it to the songs chosen. False when it could not be written.
    fn save_animated(&mut self, editor: &Editor) -> bool {
        match motion::save(&editor.work.finished(), &self.data_dir) {
            Ok(file) => {
                self.set_moving(&editor.choices[editor.chosen], Some(recipe(file)));
                true
            }
            Err(e) => {
                self.message(format!("Could not save the animated cover: {e:#}"));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snow() -> Vec<Effect> {
        motion::light_snow()
    }

    /// Red on the left half, blue on the right.
    fn work() -> Work {
        let mut work = Work::new(Motion::default());
        let pixels = (0..MASK_SIDE * MASK_SIDE)
            .flat_map(|i| {
                if i % MASK_SIDE < MASK_SIDE / 2 {
                    [220, 20, 20, 255]
                } else {
                    [20, 20, 220, 255]
                }
            })
            .collect();
        work.palette = Palette::new(pixels);
        work
    }

    /// How much of the pixel at (x, y) is selected.
    fn at(work: &Work, x: usize, y: usize) -> u8 {
        let id = work.selection.expect("a selection");
        work.motion.mask(id).unwrap().shaped[y * MASK_SIDE + x]
    }

    fn drag(work: &mut Work, from: [f32; 2], to: [f32; 2], keys: Modifiers) {
        work.press(from, keys);
        work.drag(to);
        work.release();
        work.commit();
    }

    #[test]
    fn undo_goes_back_a_step_and_redo_forward() {
        let mut work = work();
        work.add(snow());
        work.commit();
        work.tool = Tool::Rectangle;
        drag(&mut work, [10.0, 10.0], [100.0, 100.0], Modifiers::NONE);
        // nothing changed, so nothing is kept
        work.commit();
        assert_eq!(work.undo.len(), 2);
        work.travel(true);
        assert!(work.motion.masks.is_empty() && work.selection.is_none());
        assert_eq!(work.motion.effects.len(), 1);
        work.travel(true);
        assert!(work.motion.effects.is_empty() && work.undo.is_empty());
        work.travel(true);
        work.travel(false);
        work.travel(false);
        assert_eq!(at(&work, 50, 50), 255);
        // a change after going back drops what was ahead
        work.travel(true);
        work.remove(0);
        work.commit();
        assert!(work.redo.is_empty());
        for _ in 0..HISTORY + 10 {
            work.add(snow());
            work.remove(0);
            work.add(snow());
            work.commit();
            work.motion.effects[0].beat = 1.0 - work.motion.effects[0].beat;
            work.commit();
        }
        assert_eq!(work.undo.len(), HISTORY);
    }

    #[test]
    fn the_tools_change_the_selection() {
        let mut work = work();
        // taking away from nothing makes no area
        work.tool = Tool::Eraser;
        drag(&mut work, [50.0, 50.0], [60.0, 60.0], Modifiers::NONE);
        assert!(work.motion.masks.is_empty());
        work.tool = Tool::Brush;
        work.hardness = 1.0;
        work.size = 40.0;
        drag(&mut work, [100.0, 100.0], [200.0, 100.0], Modifiers::NONE);
        assert_eq!((at(&work, 150, 100), at(&work, 150, 160)), (255, 0));
        assert_eq!(work.motion.masks[0].name, "Area 1");
        work.tool = Tool::Eraser;
        drag(&mut work, [150.0, 100.0], [150.0, 100.0], Modifiers::NONE);
        assert_eq!((at(&work, 150, 100), at(&work, 110, 100)), (0, 255));
        // a rectangle replaces, adds with Shift and takes away with Alt
        work.tool = Tool::Rectangle;
        drag(&mut work, [0.0, 0.0], [50.0, 50.0], Modifiers::NONE);
        assert_eq!((at(&work, 10, 10), at(&work, 110, 100)), (255, 0));
        drag(&mut work, [300.0, 300.0], [350.0, 350.0], Modifiers::SHIFT);
        assert_eq!((at(&work, 10, 10), at(&work, 320, 320)), (255, 255));
        drag(&mut work, [0.0, 0.0], [20.0, 20.0], Modifiers::ALT);
        assert_eq!((at(&work, 10, 10), at(&work, 30, 30)), (0, 255));
        // a click that drags nothing out leaves it be
        drag(&mut work, [400.0, 400.0], [400.0, 400.0], Modifiers::NONE);
        assert_eq!(at(&work, 30, 30), 255);
        // inverted, adding still adds to what shows
        let id = work.selection.unwrap();
        let mask = work.motion.mask_mut(id).unwrap();
        mask.inverted = true;
        mask.reshape();
        assert_eq!(at(&work, 30, 30), 0);
        drag(&mut work, [20.0, 20.0], [40.0, 40.0], Modifiers::SHIFT);
        assert_eq!(at(&work, 30, 30), 255);
        work.set_selection(None);
        drag(&mut work, [0.0, 0.0], [20.0, 20.0], Modifiers::NONE);
        assert_eq!(work.motion.masks[1].name, "Area 2");
    }

    #[test]
    fn the_tolerance_redoes_the_last_click() {
        let mut work = work();
        work.tolerance = 0.2;
        work.press([10.0, 10.0], Modifiers::NONE);
        work.commit();
        assert_eq!((at(&work, 100, 100), at(&work, 900, 100)), (255, 0));
        work.tolerance = 1.0;
        work.retolerate();
        work.commit();
        assert_eq!(at(&work, 900, 100), 255);
        work.tolerance = 0.2;
        work.retolerate();
        assert_eq!(at(&work, 900, 100), 0);
        work.travel(true);
        work.travel(true);
        // the click is forgotten once undone, so the tolerance changes nothing
        work.retolerate();
        assert_eq!(at(&work, 900, 100), 0);
        work.tool = Tool::Entire;
        work.entire(Combine::Replace);
        assert_eq!(at(&work, 900, 100), 255);
    }

    #[test]
    fn a_new_effect_takes_the_selection_or_the_whole_image() {
        let mut work = work();
        work.add(snow());
        assert_eq!(work.motion.effects[0].mask, None);
        work.tool = Tool::Ellipse;
        drag(&mut work, [100.0, 100.0], [300.0, 300.0], Modifiers::NONE);
        let area = work.selection.unwrap();
        work.add(motion::dreamy());
        assert_eq!(work.effect, 1);
        assert!(
            work.motion.effects[1..]
                .iter()
                .all(|e| e.mask == Some(area))
        );
        // choosing an effect takes up its area
        work.choose_effect(0);
        assert_eq!(work.selection, None);
        work.choose_effect(1);
        assert_eq!(work.selection, Some(area));
        work.move_effect(1, true);
        assert_eq!((work.effect, work.motion.effects[1].mask), (0, None));
        work.remove(0);
        assert_eq!(work.effect, 0);
        // an empty area nothing uses is not saved; a used one is
        work.set_selection(None);
        work.tool = Tool::Brush;
        work.opacity = 0.0;
        drag(&mut work, [5.0, 5.0], [5.0, 5.0], Modifiers::NONE);
        assert_eq!(work.motion.masks.len(), 2);
        assert_eq!(work.finished().masks.len(), 1);
    }

    #[test]
    fn the_selection_is_outlined_in_black_and_white() {
        let shaped = motion::rectangle([100.0, 100.0], [200.0, 200.0]);
        let picture = overlay(&shaped, 3);
        let pixel = |x: usize, y: usize| picture.pixels[y * MASK_SIDE + x];
        let line: Vec<_> = (100..200).map(|x| pixel(x, 100)).collect();
        assert!(line.contains(&Color32::WHITE) && line.contains(&Color32::BLACK));
        assert!(pixel(150, 150).a() > 0 && pixel(150, 150).a() < 255);
        assert_eq!(pixel(50, 50), Color32::TRANSPARENT);
    }

    #[test]
    fn the_eyedropper_sets_the_shown_effects_color() {
        let mut work = work();
        work.pick([10.0, 10.0]);
        work.add(snow());
        work.pick([10.0, 10.0]);
        assert_eq!(work.motion.effects[0].filter, None);
        work.motion.effects[0].filter = Some(Filter::default());
        work.commit();
        work.pick([1024.0, 1024.0]);
        work.commit();
        let color = |work: &Work| work.motion.effects[0].filter.unwrap().color;
        assert_eq!(color(&work), [20, 20, 220]);
        work.travel(true);
        assert_eq!(color(&work), Filter::default().color);
    }

    #[test]
    fn zooming_keeps_the_spot_under_the_mouse() {
        let preview = Rect::from_min_size(pos2(20.0, 30.0), vec2(500.0, 500.0));
        let under = |view: &View, at: Vec2| {
            let cover = view.cover(preview);
            (preview.min + at * 500.0 - cover.min) / cover.width()
        };
        let mut view = View::WHOLE;
        let at = vec2(0.8, 0.25);
        for _ in 0..5 {
            let before = under(&view, at);
            view.zoom(at, 1.5);
            assert!((under(&view, at) - before).length() < 1e-4);
        }
        // dragging moves the cover with the mouse, and no further than its edge
        let before = under(&view, at);
        view.drag(vec2(0.1, 0.1));
        assert!((under(&view, at + vec2(0.1, 0.1)) - before).length() < 1e-4);
        view.drag(vec2(-99.0, 99.0));
        assert!(view.cover(preview).expand(0.01).contains_rect(preview));
        view.zoom(at, 1000.0);
        assert_eq!(view.zoom, MAX_ZOOM);
        view.zoom(at, 0.0001);
        assert!(view.zoom == 1.0 && view.corner == Vec2::ZERO);
    }
}
