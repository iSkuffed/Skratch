//! Moving covers on the app's side: the window that makes one (a link or a file, then the square
//! to show and the songs to use it for) and the loop that plays one in place of the cover on
//! Now Playing. The pieces themselves are cut by `skratch::moving`.
use super::{Skratch, group_key, popout};
use crate::style;
use eframe::egui::{self, CursorIcon, Rect, RichText, Sense, Vec2, pos2, vec2};
use skratch::{
    model::Track,
    moving::{self as engine, AlbumMoving, Clip, MAX_LEN, MIN_LEN, Moving, Source, Square},
    suggest::placeholder_album,
    video::{self, MAX_FPS, Stream},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

/// The widest the video is shown in the window, and the tallest.
/// The side of the live preview.
const PREVIEW: f32 = 170.0;
/// Seconds a moving cover takes to fade in over the still one.
const FADE: f64 = 0.4;
/// The most pixels a side of the loop is decoded at.
const MAX_SIDE: u32 = 1080;

/// What the worker threads tell the window.
enum Msg {
    /// How much of a download is done, from 0 to 1.
    Progress(f32),
    Status(&'static str),
    Opened(Result<Source, String>),
    /// The name of the file that was cut.
    Saved(Result<String, String>),
    /// The file dialog was closed without choosing anything.
    Nothing,
}

/// A way to choose the songs the cover is for.
pub(super) struct Choice {
    pub(super) label: String,
    pub(super) ids: Vec<i64>,
    /// The album itself, with the songs it gets later.
    album: Option<(String, String)>,
}

/// Where the window is up to when a video has been found.
struct Pick {
    source: Arc<Source>,
    clip: Clip,
    /// The piece Skratch found, to go back to.
    found: Clip,
    square: Square,
    /// This is the song's saved piece, so there is nothing to cut again.
    reused: bool,
    /// The video playing in the window: its frames, the time it started, and what it was started
    /// with (where it starts and the size it is decoded at).
    stream: Option<Stream>,
    texture: Option<egui::TextureHandle>,
    t0: f64,
    started: Option<(f64, (u32, u32))>,
    /// The start and size wanted, and when they last changed: dragging a slider does not start
    /// a new decoder for every step.
    wanted: (f64, (u32, u32)),
    changed: f64,
    /// What a drag started on, and the square's rectangle then.
    drag: Option<(Grab, Rect)>,
}

struct Window {
    /// What the cover is for, in words.
    what: String,
    choices: Vec<Choice>,
    chosen: usize,
    link: String,
    status: String,
    progress: Option<f32>,
    working: bool,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<Msg>>,
    /// The first song's saved cover, until another video is looked for.
    reuse: Option<Moving>,
    pick: Option<Pick>,
    /// The first frame is to be the still cover too.
    first_frame: bool,
    /// Asking whether the video may take an animated cover's place, and the answer yes.
    asking: bool,
    replace: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Window {
    /// Stops what is running and gets ready for new work: the sender for its answers, and the
    /// flag that stops it.
    fn begin(&mut self, status: &str) -> (Sender<Msg>, Arc<AtomicBool>) {
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.working = true;
        self.progress = None;
        self.reuse = None;
        self.status = status.to_owned();
        (tx, self.cancel.clone())
    }

    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.rx = None;
        self.working = false;
        self.status = "Stopped.".into();
    }
}

/// What the window asks of the app, once a frame.
enum Act {
    None,
    Load,
    Choose,
    Stop,
    Save,
    Remove,
    Another,
}

/// What the window needs to know of the app while it draws.
struct Env {
    accent: egui::Color32,
    yt_dlp: bool,
    last: Option<Square>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// What a grab of the square does: moves it, or pulls one corner (-1 for the left or top side,
/// 1 for the right or bottom).
#[derive(Clone, Copy, PartialEq)]
enum Grab {
    Move,
    Corner(f32, f32),
}

/// The square's rectangle after it was grabbed and the pointer moved by `by`, inside the
/// picture `pic`. A corner moves with the pointer while the opposite one stays; the square stays
/// square, as big as the picture has room for.
fn dragged(pic: Rect, from: Rect, grab: Grab, by: Vec2) -> Rect {
    let within = |v: f32, low: f32, high: f32| v.min(high).max(low);
    match grab {
        Grab::Move => Rect::from_min_size(
            pos2(
                within(from.left() + by.x, pic.left(), pic.right() - from.width()),
                within(from.top() + by.y, pic.top(), pic.bottom() - from.height()),
            ),
            from.size(),
        ),
        Grab::Corner(sx, sy) => {
            let edge = |s: f32, low: f32, high: f32| if s < 0.0 { low } else { high };
            let held = pos2(
                edge(sx, from.left(), from.right()),
                edge(sy, from.top(), from.bottom()),
            ) + by;
            let anchor = pos2(
                edge(sx, from.right(), from.left()),
                edge(sy, from.bottom(), from.top()),
            );
            let room = (if sx < 0.0 {
                anchor.x - pic.left()
            } else {
                pic.right() - anchor.x
            })
            .min(if sy < 0.0 {
                anchor.y - pic.top()
            } else {
                pic.bottom() - anchor.y
            });
            let least = Square::MIN_SIDE * pic.size().min_elem();
            let side = ((held.x - anchor.x) * sx)
                .max((held.y - anchor.y) * sy)
                .min(room)
                .max(least);
            Rect::from_two_pos(anchor, anchor + vec2(sx * side, sy * side))
        }
    }
}

impl Pick {
    fn new(source: Source, square: Option<Square>, reused: bool) -> Self {
        let clip = if reused {
            Clip {
                start: 0.0,
                len: source.duration,
                exact: true,
            }
        } else {
            source.clip
        };
        Self {
            square: square.map_or_else(|| Square::middle(&source.info), |s| s.inside(&source.info)),
            found: clip,
            clip,
            reused,
            source: Arc::new(source),
            stream: None,
            texture: None,
            t0: 0.0,
            started: None,
            wanted: (0.0, (0, 0)),
            changed: 0.0,
            drag: None,
        }
    }

    /// The square as a rectangle of the picture shown in `pic`.
    fn rect(&self, pic: Rect) -> Rect {
        let [x, y, w, h] = self.square.part(&self.source.info);
        Rect::from_min_size(
            pic.min + vec2(x * pic.width(), y * pic.height()),
            vec2(w * pic.width(), h * pic.height()),
        )
    }

    /// Plays the piece over and over: the whole picture, muted, from where it starts, and again
    /// once its length has passed (the last frame stays up meanwhile).
    fn play(&mut self, ctx: &egui::Context, size: (u32, u32), wake: &Arc<dyn Fn() + Send + Sync>) {
        let wall = ctx.input(|i| i.time);
        let want = (self.clip.start, size);
        if self.wanted != want {
            self.wanted = want;
            self.changed = wall;
        }
        let settled = wall - self.changed > 0.12 || self.started.is_none();
        let over = wall - self.t0 >= self.clip.len;
        if (self.started != Some(want) && settled) || (over && self.started.is_some()) {
            self.stream = Stream::start(
                &self.source.file,
                &self.source.info,
                self.clip.start,
                size,
                wake.clone(),
            )
            .ok();
            self.started = Some(want);
            self.t0 = wall;
        }
        if self.started != Some(want) {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        let now = self.clip.start + (wall - self.t0).max(0.0);
        if let Some(frame) = self.stream.as_mut().and_then(|s| s.frame_at(now)) {
            let image = egui::ColorImage::from_rgba_unmultiplied(frame.size, &frame.rgba);
            match &mut self.texture {
                Some(texture) => super::video::update_texture(texture, image),
                none => {
                    *none =
                        Some(ctx.load_texture("moving-pick", image, egui::TextureOptions::LINEAR))
                }
            }
        }
        let fps = self.source.info.fps.clamp(1.0, MAX_FPS);
        ctx.request_repaint_after(Duration::from_secs_f32(1.0 / fps));
    }

    /// The video with the square on it, which can be dragged and pulled by its corners.
    fn board(&mut self, ui: &mut egui::Ui, size: Vec2, env: &Env) {
        let ctx = ui.ctx().clone();
        let ppp = ctx.pixels_per_point();
        let (pic, _) = ui.allocate_exact_size(size, Sense::hover());
        let decode = video::fit(
            &self.source.info,
            ((size.x * ppp) as u32, (size.y * ppp) as u32),
        );
        self.play(&ctx, decode, &env.wake);
        // the body first, the corners after it, so a corner wins where they meet
        let square = self.rect(pic);
        let mut grabs = vec![(Grab::Move, square, CursorIcon::Move)];
        for (sx, sy, cursor) in [
            (-1.0, -1.0, CursorIcon::ResizeNwSe),
            (1.0, -1.0, CursorIcon::ResizeNeSw),
            (-1.0, 1.0, CursorIcon::ResizeNeSw),
            (1.0, 1.0, CursorIcon::ResizeNwSe),
        ] {
            let at = pos2(
                if sx < 0.0 {
                    square.left()
                } else {
                    square.right()
                },
                if sy < 0.0 {
                    square.top()
                } else {
                    square.bottom()
                },
            );
            let hit = Rect::from_center_size(at, vec2(20.0, 20.0));
            grabs.push((Grab::Corner(sx, sy), hit, cursor));
        }
        for (i, (grab, hit, cursor)) in grabs.into_iter().enumerate() {
            let response = ui.interact(hit, ui.id().with(("moving-grab", i)), Sense::drag());
            if response.hovered() || response.dragged() {
                ctx.set_cursor_icon(cursor);
            }
            if response.drag_started() {
                self.drag = Some((grab, square));
            }
            if let Some((held, from)) = self.drag
                && held == grab
                && response.dragged()
                && let Some(by) = response.total_drag_delta()
            {
                let to = dragged(pic, from, grab, by);
                self.square = Square {
                    x: (to.left() - pic.left()) / pic.width(),
                    y: (to.top() - pic.top()) / pic.height(),
                    side: to.width() / pic.size().min_elem(),
                }
                .inside(&self.source.info);
            }
            if response.drag_stopped() {
                self.drag = None;
            }
        }
        let square = self.rect(pic);
        let painter = ui.painter().with_clip_rect(pic);
        painter.rect_filled(pic, 4.0, style::raised());
        match &self.texture {
            Some(texture) => {
                painter.image(
                    texture.id(),
                    pic,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            None => {
                painter.text(
                    pic.center(),
                    egui::Align2::CENTER_CENTER,
                    "Loading the picture...",
                    egui::FontId::proportional(style::size::BODY),
                    style::cream_dim(),
                );
            }
        }
        // everything outside the square is darkened
        let shade = egui::Color32::from_black_alpha(165);
        for dark in [
            Rect::from_min_max(pic.min, pos2(pic.right(), square.top())),
            Rect::from_min_max(pos2(pic.left(), square.bottom()), pic.max),
            Rect::from_min_max(
                pos2(pic.left(), square.top()),
                pos2(square.left(), square.bottom()),
            ),
            Rect::from_min_max(
                pos2(square.right(), square.top()),
                pos2(pic.right(), square.bottom()),
            ),
        ] {
            painter.rect_filled(dark, 0.0, shade);
        }
        painter.rect_stroke(
            square,
            0.0,
            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
            egui::StrokeKind::Inside,
        );
        for corner in [
            square.left_top(),
            square.right_top(),
            square.left_bottom(),
            square.right_bottom(),
        ] {
            let knob = Rect::from_center_size(corner, vec2(10.0, 10.0));
            painter.rect_filled(knob, 2.0, env.accent);
            painter.rect_stroke(
                knob,
                2.0,
                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// The square as the cover will look, rounded like the one on Now Playing.
    fn preview(&self, ui: &mut egui::Ui, rect: Rect) {
        let round = 10.0;
        match &self.texture {
            Some(texture) => {
                let [x, y, w, h] = self.square.part(&self.source.info);
                egui::Image::new((texture.id(), rect.size()))
                    .uv(Rect::from_min_size(pos2(x, y), vec2(w, h)))
                    .corner_radius(round)
                    .paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, round, style::raised());
            }
        }
        ui.painter().rect_stroke(
            rect,
            round,
            egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(30)),
            egui::StrokeKind::Inside,
        );
    }
}

/// The album a song is on, for its moving cover: the name, and the artist without the guests, so
/// that a song "Ana, Bo" with no album artist is still on Ana's album. `None` for a placeholder.
fn album_key(t: &Track) -> Option<(String, String)> {
    if t.id <= 0 || placeholder_album(&t.album) {
        return None;
    }
    let (album, artist) = group_key(false, t);
    let end = [",", ";", " & ", " x ", " feat", " ft. ", " ft "]
        .iter()
        .filter_map(|mark| artist.find(mark))
        .filter(|at| *at > 0)
        .min()
        .unwrap_or(artist.len());
    Some((album.trim().to_owned(), artist[..end].trim().to_owned()))
}

/// The songs of every album.
fn albums(tracks: &[Track]) -> HashMap<(String, String), Vec<i64>> {
    let mut albums: HashMap<_, Vec<i64>> = HashMap::new();
    for t in tracks {
        if let Some(key) = album_key(t) {
            albums.entry(key).or_default().push(t.id);
        }
    }
    albums
}

/// Album covers for a save from before albums had their own: the cover most of an album's songs
/// share was given to it as a whole. A song with another one keeps that.
fn guess_albums(tracks: &[Track], songs: &BTreeMap<i64, Moving>) -> Vec<AlbumMoving> {
    let mut found: Vec<AlbumMoving> = albums(tracks)
        .into_iter()
        .filter_map(|(key, ids)| {
            let covers: Vec<_> = ids.iter().filter_map(|id| songs.get(id)).collect();
            let count = |cover| covers.iter().filter(|c| **c == cover).count();
            let cover = covers.iter().copied().max_by_key(|c| count(*c))?;
            (count(cover) > 1).then(|| AlbumMoving {
                key,
                cover: cover.clone(),
                ids,
            })
        })
        .collect();
    found.sort_by(|a, b| a.key.cmp(&b.key));
    found
}

/// Brings the album covers up to date with the library: an album that was renamed is followed to
/// its new name by its songs, and one that is gone is dropped.
fn follow_albums(covers: &mut Vec<AlbumMoving>, tracks: &[Track]) {
    let albums = albums(tracks);
    let mut taken: HashSet<_> = covers.iter().map(|c| c.key.clone()).collect();
    covers.retain_mut(|cover| {
        if !albums.contains_key(&cover.key) {
            let songs = |ids: &[i64]| ids.iter().filter(|id| cover.ids.contains(id)).count();
            let now = albums
                .iter()
                .filter(|(key, ids)| !taken.contains(key) && songs(ids) > 0)
                .max_by_key(|(key, ids)| (songs(ids), *key));
            let Some((key, _)) = now else {
                return false;
            };
            cover.key = key.clone();
            taken.insert(key.clone());
        }
        cover.ids = albums[&cover.key].clone();
        true
    });
}

/// Gives the songs or the album of `choice` the cover, or takes theirs away.
fn assign<'a>(
    songs: &mut BTreeMap<i64, Moving>,
    albums: &mut Vec<AlbumMoving>,
    choice: &Choice,
    cover: Option<Moving>,
    track: impl Fn(i64) -> Option<&'a Track>,
) {
    if let Some(key) = &choice.album {
        songs.retain(|id, _| !choice.ids.contains(id));
        albums.retain(|a| a.key != *key);
        if let Some(cover) = cover {
            albums.push(AlbumMoving {
                key: key.clone(),
                cover,
                ids: choice.ids.clone(),
            });
        }
        return;
    }
    for &id in &choice.ids {
        songs.remove(&id);
        let own = cover.clone().or_else(|| {
            // still on an album that has one, so it has to be left out of it
            let key = track(id).and_then(album_key)?;
            let album = albums.iter().find(|a| a.key == key)?;
            Some(Moving {
                file: String::new(),
                ..album.cover.clone()
            })
        });
        if let Some(own) = own {
            songs.insert(id, own);
        }
    }
}

/// The ways to choose the songs the cover is for: the songs picked, and the whole album the first
/// of them is on. Never empty.
pub(super) fn choices(picked: &[i64], tracks: &[Track]) -> Vec<Choice> {
    let mut list = vec![Choice {
        label: match picked.len() {
            1 => "This song".to_owned(),
            n => format!("The {n} selected songs"),
        },
        ids: picked.to_vec(),
        album: None,
    }];
    let first = tracks.iter().find(|t| Some(&t.id) == picked.first());
    if let Some(key) = first.and_then(album_key) {
        let ids: Vec<i64> = tracks
            .iter()
            .filter(|t| album_key(t).as_ref() == Some(&key))
            .map(|t| t.id)
            .collect();
        list.push(Choice {
            label: match ids.len() {
                1 => "The whole album (this song, and any added later)".to_owned(),
                n => format!("The whole album ({n} songs, and any added later)"),
            },
            ids,
            album: Some(key),
        });
    }
    list
}

impl Window {
    /// The first step: a link or a file.
    fn link_ui(&mut self, ui: &mut egui::Ui, env: &Env) -> Act {
        let mut act = Act::None;
        ui.label(format!(
            "Pick a short video to be the cover of {}.",
            self.what
        ));
        if !env.yt_dlp {
            ui.label(
                RichText::new("Links need yt-dlp, which is set up in Settings under Tools & downloads. A file works without it.")
                    .small()
                    .weak(),
            );
        }
        let can = !self.working && env.yt_dlp && !self.link.trim().is_empty();
        ui.horizontal(|ui| {
            let field = ui.add_enabled(
                !self.working,
                egui::TextEdit::singleline(&mut self.link)
                    .hint_text("Paste a link to a video")
                    .desired_width(340.0),
            );
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(can, egui::Button::new("Load")).clicked() || (enter && can) {
                act = Act::Load;
            }
        });
        if ui
            .add_enabled(!self.working, egui::Button::new("Choose File..."))
            .clicked()
        {
            act = Act::Choose;
        }
        if let Act::Stop = self.status_ui(ui, env) {
            act = Act::Stop;
        }
        act
    }

    /// What is going on, with a way to stop it, or what went wrong.
    fn status_ui(&mut self, ui: &mut egui::Ui, env: &Env) -> Act {
        if self.working {
            ui.horizontal(|ui| {
                match self.progress.filter(|p| *p < 1.0) {
                    Some(p) => {
                        ui.add(
                            egui::ProgressBar::new(p)
                                .desired_width(260.0)
                                .text(&self.status),
                        );
                    }
                    None => {
                        ui.spinner();
                        ui.label(RichText::new(&self.status).color(style::cream_dim()));
                    }
                }
                if ui.button("Stop").clicked() {
                    return Act::Stop;
                }
                Act::None
            })
            .inner
        } else {
            if !self.status.is_empty() {
                ui.label(RichText::new(&self.status).color(env.accent));
            }
            Act::None
        }
    }

    /// The second step: the square, the piece, and the songs.
    fn pick_ui(&mut self, ui: &mut egui::Ui, env: &Env) -> Act {
        let mut act = Act::None;
        let busy = self.working;
        popout::footer(ui, "moving-footer", |ui| {
            if let Act::Stop = self.status_ui(ui, env) {
                act = Act::Stop;
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new("Save")).clicked() {
                    act = Act::Save;
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Use Another Video..."))
                    .clicked()
                {
                    act = Act::Another;
                }
                if self.pick.as_ref().is_some_and(|p| p.reused)
                    && ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(
                                RichText::new("Remove Moving Cover").color(style::danger()),
                            ),
                        )
                        .on_hover_text("Takes the moving cover away from the songs chosen above")
                        .clicked()
                {
                    act = Act::Remove;
                }
            });
        });
        let Some(pick) = self.pick.as_mut() else {
            return act;
        };
        let info = pick.source.info;
        // the video grows with the window, and leaves room for the preview and the settings
        let room = (ui.available_size() - vec2(PREVIEW + 30.0, 230.0)).max(vec2(280.0, 160.0));
        let scale = (room.x / info.width as f32).min(room.y / info.height as f32);
        let size = vec2(info.width as f32 * scale, info.height as f32 * scale);
        ui.label(format!(
            "Choose the square of the picture that is the cover of {}.",
            self.what
        ));
        ui.add_enabled_ui(!busy, |ui| {
            style::scroll().show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    pick.board(ui, size, env);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("How it will look").small().weak());
                        let (rect, _) =
                            ui.allocate_exact_size(vec2(PREVIEW, PREVIEW), Sense::hover());
                        pick.preview(ui, rect);
                        ui.add_space(6.0);
                        if ui.button("Middle").clicked() {
                            pick.square = Square::middle(&info);
                        }
                        if let Some(last) = env.last
                            && ui.button("Same As Last Time").clicked()
                        {
                            pick.square = last.inside(&info);
                        }
                    });
                });
                if !pick.reused {
                    ui.spacing_mut().slider_width = (ui.available_width() - 160.0).max(200.0);
                    let (found, duration) = (pick.found, pick.source.duration);
                    let clip = &mut pick.clip;
                    ui.add(
                        egui::Slider::new(&mut clip.start, 0.0..=(duration - clip.len).max(0.0))
                            .text("Start")
                            .suffix(" s")
                            .custom_formatter(|seconds, _| format!("{seconds:.1}")),
                    );
                    let before = clip.len;
                    ui.add(
                        egui::Slider::new(
                            &mut clip.len,
                            MIN_LEN..=duration.clamp(MIN_LEN, MAX_LEN),
                        )
                        .text("Length")
                        .suffix(" s")
                        .custom_formatter(|seconds, _| format!("{seconds:.1}")),
                    );
                    if clip.len != before {
                        clip.exact &= clip.len == found.len;
                        clip.start = clip.start.min((duration - clip.len).max(0.0));
                    }
                    if pick.source.still {
                        ui.label("This video is only a still picture, so the cover will not move.");
                    }
                    if clip.exact {
                        ui.label(format!(
                            "This video repeats every {:.1} seconds, so the join won't show.",
                            clip.len
                        ));
                    } else if !pick.source.still {
                        ui.label("The end fades into the start.");
                    }
                    if *clip != found && ui.button("Use The Found Piece").clicked() {
                        *clip = found;
                    }
                }
                if self.choices.len() > 1 {
                    ui.add_space(4.0);
                    ui.label("Use it for");
                    for (i, choice) in self.choices.iter().enumerate() {
                        ui.radio_value(&mut self.chosen, i, &choice.label);
                    }
                }
                ui.add_space(4.0);
                style::checkbox(
                    ui,
                    &mut self.first_frame,
                    "Use its first frame as the still cover too",
                )
                .on_hover_text(
                    "In lists, on album pages and everywhere else. Your own cover is not changed: untick this to get it back.",
                );
            });
        });
        act
    }
}

/// The loop on Now Playing: ffmpeg decoding the square of the song's piece over and over.
#[derive(Default)]
struct Play {
    /// The song it runs for.
    track: Option<i64>,
    stream: Option<Stream>,
    /// What the stream was started for: file, square and the side it is decoded at.
    started: Option<(PathBuf, Square, u32)>,
    /// What ffmpeg could not decode, so it is not started again every frame.
    failed: Option<(PathBuf, Square, u32)>,
    texture: Option<egui::TextureHandle>,
    /// The loop's own time: it only runs while music plays, so it stops on pause.
    clock: f64,
    /// When (egui time) the clock was last moved on, and when the first frame arrived.
    at: f64,
    shown: f64,
    /// It was drawn this frame.
    seen: bool,
}

impl Play {
    /// Stops decoding and forgets the picture.
    fn stop(&mut self) {
        self.track = None;
        self.stream = None;
        self.started = None;
        self.texture = None;
    }
}

#[derive(Default)]
pub struct Covers {
    window: Option<Window>,
    play: Play,
    pub(super) back: Back,
    frames: Frames,
}

/// A first frame's name, and whether it was made.
type Made = (String, bool);

/// The first frames that serve as still covers, made off the UI thread.
#[derive(Default)]
struct Frames {
    /// Names being made, and those that could not be, which are not tried again.
    asked: HashSet<String>,
    failed: HashSet<String>,
    /// Where the workers report: the name, and whether it was made.
    channel: Option<(Sender<Made>, Receiver<Made>)>,
}

/// How often the moving background changes, in seconds. It is a blur, so this looks smooth.
const BACK_EVERY: f64 = 0.05;

/// The moving background: the playing song's whole video, tiny and blurred, kept in memory.
#[derive(Default)]
pub(super) struct Back {
    /// The video it is made from, and the blur and saturation it got.
    key: Option<(PathBuf, [u32; 2])>,
    rx: Option<Receiver<Option<Loop>>>,
    /// Stops the thread that makes it.
    cancel: Arc<AtomicBool>,
    frames: Option<Loop>,
    pub(super) texture: Option<egui::TextureHandle>,
    /// When (egui time) the texture was made, and last changed.
    pub(super) since: f64,
    at: f64,
    clock: f64,
    /// 1 while it moves; 0 on the other pages, which show the whole loop's average picture.
    mix: f32,
    /// Now Playing was drawn since the last frame, so it should move.
    pub(super) seen: bool,
    /// The texture is behind `clock` and `mix`.
    dirty: bool,
    /// Nothing showed it the last time round.
    hidden: bool,
}

/// The pictures of a moving background, ready to show.
struct Loop {
    size: [usize; 2],
    frames: Vec<Vec<egui::Color32>>,
    average: Vec<egui::Color32>,
    /// Seconds from one picture to the next, and of the whole loop.
    step: f64,
    len: f64,
    /// The colour that stands for the whole video, so the app's colour does not flicker with it.
    accent: egui::Color32,
}

impl Loop {
    fn new(tiny: engine::Tiny, blur: f32, saturation: f32) -> Self {
        let (w, h) = tiny.size;
        let size = [w as usize, h as usize];
        let all = tiny.frames.iter().flat_map(|f| f.chunks_exact(4));
        let accent = style::dominant(all.map(|p| egui::Color32::from_rgb(p[0], p[1], p[2])));
        let frames = tiny.frames.into_iter().filter_map(|rgba| {
            let picture = image::RgbaImage::from_raw(w, h, rgba)?;
            let mut pixels = super::themes::soften(picture, blur, saturation).pixels;
            for px in &mut pixels {
                *px = calm(*px);
            }
            Some(pixels)
        });
        let frames: Vec<Vec<egui::Color32>> = frames.collect();
        let average = (0..size[0] * size[1])
            .map(|i| {
                let sum = |of: fn(&egui::Color32) -> u8| {
                    let sum: usize = frames.iter().map(|f| usize::from(of(&f[i]))).sum();
                    (sum / frames.len().max(1)) as u8
                };
                egui::Color32::from_rgb(sum(|p| p.r()), sum(|p| p.g()), sum(|p| p.b()))
            })
            .collect();
        Self {
            size,
            frames,
            average,
            step: tiny.step as f64 / f64::from(tiny.fps),
            len: tiny.total as f64 / f64::from(tiny.fps),
            accent,
        }
    }

    /// The picture `clock` seconds in, blended from the two nearest, and with the average
    /// picture as far as `moving` is below 1.
    fn at(&self, clock: f64, moving: f32) -> egui::ColorImage {
        let t = clock.rem_euclid(self.len.max(self.step));
        let i = ((t / self.step) as usize).min(self.frames.len() - 1);
        // the last picture may stand for less time than the others
        let from = i as f64 * self.step;
        let next = (from + self.step).min(self.len.max(from + 1e-3));
        let mix = ((t - from) / (next - from)).clamp(0.0, 1.0) as f32;
        let (a, b) = (&self.frames[i], &self.frames[(i + 1) % self.frames.len()]);
        let pixels = a
            .iter()
            .zip(b)
            .zip(&self.average)
            .map(|((a, b), still)| still.lerp_to_gamma(a.lerp_to_gamma(*b, mix), moving))
            .collect();
        egui::ColorImage::new(self.size, pixels)
    }
}

/// Takes the glare off a bright pixel, so a white picture does not wash out the text over it.
fn calm(px: egui::Color32) -> egui::Color32 {
    let [r, g, b, _] = px.to_array().map(f32::from);
    let light = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
    let [r, g, b] = [r, g, b].map(|c| (c * (1.0 - 0.45 * light * light)) as u8);
    egui::Color32::from_rgb(r, g, b)
}

impl Skratch {
    /// The song's own moving cover, or else its album's.
    pub(super) fn moving_of(&self, track: &Track) -> Option<&Moving> {
        match self.state.moving.get(&track.id) {
            Some(own) => Some(own).filter(|own| !own.file.is_empty()),
            None => {
                let albums = self.state.moving_albums.as_ref()?;
                if albums.is_empty() {
                    return None;
                }
                let key = album_key(track)?;
                albums.iter().find(|a| a.key == key).map(|a| &a.cover)
            }
        }
    }

    /// Every frame, before anything is drawn: makes the moving background when the song has a
    /// moving cover, and moves it on while Now Playing shows and music plays.
    pub(super) fn poll_back(&mut self, ctx: &egui::Context) {
        let theme = style::theme();
        let b = &theme.backdrop;
        // the theme's own blur where it puts a blurred cover behind everything. Half as much: the
        // video is seen at the window's width, and fully blurred its movement would not show
        let (blur, saturation) = match b.kind {
            crate::theme::BackdropKind::Cover => (b.blur, b.saturation),
            _ => (9.0, 1.4),
        };
        let blur = (blur * 0.5).max(1.0);
        let file = (!self.state.moving_off && !self.state.moving_back_off)
            .then(|| self.current().and_then(|t| self.moving_of(t)))
            .flatten()
            .filter(|m| !m.is_recipe())
            .map(|m| engine::folder(&self.data_dir).join(&m.file));
        let key = file.map(|file| (file, [blur.to_bits(), saturation.to_bits()]));
        let seen = std::mem::take(&mut self.moving.back.seen);
        if key != self.moving.back.key {
            let info = match &key {
                Some((file, _)) => self.videos.info(file),
                None => Some(None),
            };
            // `None` while the file is being looked at; the old picture stays until then
            if let Some(info) = info {
                self.moving.back.cancel.store(true, Ordering::Release);
                let mut back = Back {
                    key: key.clone(),
                    ..Default::default()
                };
                if let (Some((file, _)), Some(info)) = (key, info) {
                    let (tx, rx) = mpsc::channel();
                    let (cancel, wake) = (back.cancel.clone(), self.wake.clone());
                    std::thread::spawn(move || {
                        let tiny = engine::tiny(&file, &info, &cancel).ok();
                        let _ = tx.send(tiny.map(|tiny| Loop::new(tiny, blur, saturation)));
                        wake();
                    });
                    back.rx = Some(rx);
                }
                self.moving.back = back;
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        let now = ctx.input(|i| i.time);
        let cover = &self.moving.play;
        // in step with the moving cover, when that is on screen
        let clock = cover.texture.is_some().then_some(cover.clock);
        let hidden = self.mini.on || self.video.full || self.viz.full;
        let back = &mut self.moving.back;
        if let Some(Ok(frames)) = back.rx.as_ref().map(|rx| rx.try_recv()) {
            back.rx = None;
            back.texture = None;
            back.dirty = true;
            (back.since, back.at, back.clock) = (now, now, 0.0);
            back.frames = frames;
        }
        let Some(frames) = &back.frames else {
            return;
        };
        if hidden {
            back.hidden = true;
            return;
        }
        if back.hidden {
            back.mix = (back.mix - ((now - back.at).max(0.0) / 0.6) as f32).max(0.0);
            back.at = now;
            back.hidden = false;
            back.dirty = true;
        }
        if back.texture.is_none() {
            back.texture = Some(ctx.load_texture(
                "moving-back",
                frames.at(back.clock, back.mix),
                egui::TextureOptions::LINEAR,
            ));
            back.dirty = false;
        }
        let texture = back.texture.as_mut().unwrap();
        if back.dirty {
            super::video::update_texture(texture, frames.at(back.clock, back.mix));
            back.dirty = false;
        }
        let by = (now - back.at).min(0.2);
        let to = if seen { 1.0 } else { 0.0 };
        let runs = seen && self.playing && frames.frames.len() > 1;
        if !runs && back.mix == to {
            back.at = now;
        } else {
            if by >= BACK_EVERY * 0.9 {
                if runs {
                    back.clock = clock.unwrap_or(back.clock + by);
                }
                let step = (by / 0.6) as f32;
                back.mix += (to - back.mix).clamp(-step, step);
                back.at = now;
                super::video::update_texture(texture, frames.at(back.clock, back.mix));
            }
            ctx.request_repaint_after(Duration::from_secs_f64(BACK_EVERY));
        }
    }

    /// The colour of the playing song's moving cover, once it is known.
    pub(super) fn moving_accent(&self) -> Option<egui::Color32> {
        self.moving.back.frames.as_ref().map(|f| f.accent)
    }

    /// The song's moving cover as a texture, and how far it has faded in (0 to 1), once its
    /// first frame is there and the cover is drawn `points` wide. Songs without one, a missing
    /// or broken file, and the switch being off all give `None` without any work.
    pub(super) fn moving_cover(
        &mut self,
        ctx: &egui::Context,
        track: &Track,
        points: f32,
    ) -> Option<(egui::TextureId, f32)> {
        if self.state.moving_off {
            return None;
        }
        let entry = self.moving_of(track)?;
        if entry.is_recipe() {
            let file = entry.file.clone();
            return self.animated_cover(ctx, track, file, points);
        }
        let (square, file) = (
            entry.square,
            engine::folder(&self.data_dir).join(&entry.file),
        );
        self.moving.play.seen = true;
        // `None` while the file is being looked at, and for one that can't be played
        let info = match self.videos.info(&file) {
            Some(Some(info)) => info,
            Some(None) => return None,
            None => {
                ctx.request_repaint_after(Duration::from_millis(200));
                return None;
            }
        };
        let play = &mut self.moving.play;
        if play.track != Some(track.id) {
            play.stop();
            play.track = Some(track.id);
        }
        let square = square.inside(&info);
        let part = square.part(&info);
        let wanted = ((points * ctx.pixels_per_point()).ceil() as u32).div_ceil(128) * 128;
        let side = (wanted
            .min(MAX_SIDE)
            .min((part[2] * info.width as f32) as u32)
            & !1)
            .max(2);
        let key = (file.clone(), square, side);
        let wall = ctx.input(|i| i.time);
        if play.started.as_ref() != Some(&key) && play.failed.as_ref() != Some(&key) {
            play.stream =
                Stream::start_loop(&file, &info, part, (side, side), self.wake.clone()).ok();
            (play.clock, play.at) = (0.0, wall);
            match play.stream {
                Some(_) => play.started = Some(key),
                None => play.failed = Some(key),
            }
        }
        if self.playing {
            play.clock += (wall - play.at).clamp(0.0, 0.1);
        }
        play.at = wall;
        if let Some(stream) = play.stream.as_mut() {
            if let Some(frame) = stream.frame_at(play.clock) {
                let image = egui::ColorImage::from_rgba_unmultiplied(frame.size, &frame.rgba);
                match &mut play.texture {
                    Some(texture) => super::video::update_texture(texture, image),
                    none => {
                        *none = Some(ctx.load_texture(
                            "moving-cover",
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                        play.shown = wall;
                    }
                }
            }
            if stream.produced_nothing() {
                play.failed = play.started.take();
                play.stream = None;
                play.texture = None;
            } else if self.playing || play.texture.is_none() {
                ctx.request_repaint_after(Duration::from_secs_f32(1.0 / stream.fps.max(1.0)));
            }
        }
        let texture = play.texture.as_ref()?;
        let t = ((wall - play.shown) / FADE).clamp(0.0, 1.0) as f32;
        if t < 1.0 {
            ctx.request_repaint();
        }
        Some((texture.id(), t * t * (3.0 - 2.0 * t)))
    }

    /// Opens the window for these songs (the negative ids, which are temporary songs, are left
    /// out). A first song that already has a moving cover opens on its square.
    pub(super) fn open_moving(&mut self, ids: Vec<i64>) {
        let ids: Vec<i64> = ids.into_iter().filter(|id| *id > 0).collect();
        let Some(&first) = ids.first() else {
            return;
        };
        let what = match (ids.len(), self.track(first)) {
            (1, Some(track)) => format!("\"{}\"", track.title),
            (n, _) => format!("{n} songs"),
        };
        let mut win = Window {
            what,
            choices: choices(&ids, &self.tracks),
            chosen: 0,
            link: String::new(),
            status: String::new(),
            progress: None,
            working: false,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            reuse: None,
            pick: None,
            first_frame: false,
            asking: false,
            replace: false,
        };
        let saved = self.track(first).and_then(|t| self.moving_of(t));
        if let Some(saved) = saved.filter(|m| !m.is_recipe()).cloned() {
            // the album's cover is changed for the album, unless some songs were picked out
            if ids.len() == 1 && !self.state.moving.contains_key(&first) {
                win.chosen = win.choices.len() - 1;
            }
            let file = engine::folder(&self.data_dir).join(&saved.file);
            let (tx, cancel) = win.begin("Opening the moving cover...");
            let wake = self.wake.clone();
            std::thread::spawn(move || {
                let opened = engine::open(&file, &cancel).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::Opened(opened));
                wake();
            });
            win.first_frame = saved.first_frame;
            win.reuse = Some(saved);
        }
        self.moving.window = Some(win);
    }

    /// Gives these songs or this album the cover (or takes theirs away), and deletes the pieces
    /// nobody uses.
    pub(super) fn set_moving(&mut self, choice: &Choice, cover: Option<Moving>) {
        if let Some(cover) = cover.as_ref().filter(|c| !c.is_recipe()) {
            self.state.moving_last = Some(cover.square);
        }
        let albums = self.state.moving_albums.get_or_insert_default();
        assign(&mut self.state.moving, albums, choice, cover, |id| {
            self.by_id.get(&id).map(|i| &self.tracks[*i])
        });
        self.tidy_moving();
        self.apply_frames();
        self.save();
    }

    fn tidy_moving(&self) {
        let albums = self.state.moving_albums.iter().flatten();
        let covers = albums.map(|a| &a.cover).chain(self.state.moving.values());
        let frames: Vec<String> = covers.clone().filter_map(Moving::frame).collect();
        let used: HashSet<&str> = covers
            .map(|m| m.file.as_str())
            .chain(frames.iter().map(String::as_str))
            .collect();
        engine::tidy(&self.data_dir, &used);
    }

    /// Points every song whose moving cover keeps its first frame at that picture, and every
    /// other song back at its own cover. A frame that isn't there yet is made on a thread; the
    /// song shows what it did until then. This works with moving covers switched off too.
    fn apply_frames(&mut self) {
        let dir = engine::folder(&self.data_dir);
        let albums = self.state.moving_albums.iter().flatten();
        let any = albums
            .map(|a| &a.cover)
            .chain(self.state.moving.values())
            .any(|m| m.first_frame);
        let mut there: HashMap<String, bool> = HashMap::new();
        let mut make = Vec::new();
        let frames: Vec<Option<PathBuf>> = self
            .tracks
            .iter()
            .map(|track| {
                let cover = any.then(|| self.moving_of(track)).flatten()?;
                let name = cover.frame()?;
                let path = dir.join(&name);
                let made = *there.entry(name.clone()).or_insert_with(|| {
                    let made = path.is_file();
                    if !made {
                        make.push((name.clone(), cover.clone()));
                    }
                    made
                });
                if made {
                    Some(path)
                } else if self.moving.frames.failed.contains(&name) {
                    None
                } else {
                    track.frame.clone()
                }
            })
            .collect();
        for (track, frame) in self.tracks.iter_mut().zip(frames) {
            track.frame = frame;
        }
        make.retain(|(name, _)| !self.moving.frames.failed.contains(name));
        make.retain(|(name, _)| self.moving.frames.asked.insert(name.clone()));
        if !make.is_empty() {
            let (tx, _) = self.moving.frames.channel.get_or_insert_with(mpsc::channel);
            let (tx, data_dir, wake) = (tx.clone(), self.data_dir.clone(), self.wake.clone());
            std::thread::spawn(move || {
                for (name, cover) in make {
                    let made = engine::save_frame(&cover, &data_dir).is_ok();
                    let _ = tx.send((name, made));
                    wake();
                }
            });
        }
        // the desktop's media controls show the cover too
        self.last_desktop = Instant::now() - Duration::from_secs(2);
    }

    /// Takes in the frames the threads have finished.
    fn poll_frames(&mut self) {
        let mut done = false;
        while let Some((name, made)) = self
            .moving
            .frames
            .channel
            .as_ref()
            .and_then(|(_, rx)| rx.try_recv().ok())
        {
            self.moving.frames.asked.remove(&name);
            if !made {
                self.moving.frames.failed.insert(name);
                self.message("Could not take the first frame of a moving cover".to_owned());
            }
            done = true;
        }
        if done {
            // one that was replaced while it was being made is left over
            if !self.moving.window.as_ref().is_some_and(|w| w.working) {
                self.tidy_moving();
            }
            self.apply_frames();
        }
    }

    fn moving_count(&self) -> usize {
        self.state.moving.len() + self.state.moving_albums.iter().flatten().count()
    }

    /// Drops the covers of songs and albums that are no longer in the library, and their pieces.
    /// Run when the library is listed again; an empty list is not believed (the library may not
    /// be loaded or its drive not there).
    pub(super) fn forget_moving(&mut self) {
        if self.tracks.is_empty() {
            return;
        }
        let before = self.moving_count();
        let songs = &mut self.state.moving;
        songs.retain(|id, _| self.by_id.contains_key(id));
        let albums = self.state.moving_albums.get_or_insert_with(|| {
            let found = guess_albums(&self.tracks, songs);
            // the album has it now, so its songs don't need their own
            songs.retain(|id, own| !found.iter().any(|a| a.ids.contains(id) && a.cover == *own));
            found
        });
        if !albums.is_empty() {
            follow_albums(albums, &self.tracks);
        }
        // a piece that was just cut has no song yet
        let cutting = self.moving.window.as_ref().is_some_and(|w| w.working);
        if self.moving_count() != before && !cutting {
            self.tidy_moving();
        }
        self.apply_frames();
    }

    /// Every frame: stops the loop when Now Playing did not draw it, and runs the window.
    pub(super) fn moving_window(&mut self, ctx: &egui::Context) {
        if !std::mem::take(&mut self.moving.play.seen) {
            self.moving.play.stop();
        }
        self.poll_frames();
        let Some(mut win) = self.moving.window.take() else {
            return;
        };
        let mut messages = Vec::new();
        while let Some(message) = win.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            messages.push(message);
        }
        for message in messages {
            match message {
                Msg::Progress(p) => {
                    win.progress = Some(p);
                    win.status = if p < 1.0 {
                        format!("Downloading... {}%", (p * 100.0) as u32)
                    } else {
                        "Looking at the video...".into()
                    };
                }
                Msg::Status(text) => win.status = text.into(),
                Msg::Nothing => {
                    win.working = false;
                    win.status.clear();
                }
                Msg::Opened(Ok(source)) => {
                    win.working = false;
                    win.status.clear();
                    win.pick = Some(match win.reuse.as_ref() {
                        Some(saved) => Pick::new(source, Some(saved.square), true),
                        None => Pick::new(source, None, false),
                    });
                }
                Msg::Opened(Err(error)) => {
                    win.working = false;
                    win.reuse = None;
                    win.status = format!("Could not use that video: {error}");
                }
                Msg::Saved(Ok(file)) => {
                    let square = win.pick.as_ref().map(|p| p.square);
                    if let Some(square) = square {
                        let cover = Moving {
                            file,
                            square,
                            first_frame: win.first_frame,
                        };
                        self.set_moving(&win.choices[win.chosen], Some(cover));
                    }
                    return;
                }
                Msg::Saved(Err(error)) => {
                    win.working = false;
                    win.status = format!("Could not save it: {error}");
                }
            }
        }
        let env = Env {
            accent: self.accent,
            yt_dlp: self.tools.yt_dlp.is_some(),
            last: self.state.moving_last,
            wake: self.wake.clone(),
        };
        let mut act = Act::None;
        // the window grows when there is a video to show
        let (size, min) = if win.pick.is_some() {
            (vec2(860.0, 760.0), vec2(520.0, 480.0))
        } else {
            (vec2(520.0, 240.0), vec2(460.0, 220.0))
        };
        let right = self.state.look.buttons_right;
        let open = popout::show(ctx, "Moving Cover", size, min, right, |ui| {
            act = if win.pick.is_some() {
                win.pick_ui(ui, &env)
            } else {
                win.link_ui(ui, &env)
            };
            if win.asking {
                let text = "These songs have an animated cover. Saving this video replaces it.";
                if let Some(yes) = super::animate::ask(ui.ctx(), text, "Replace It", "Cancel") {
                    win.asking = false;
                    win.replace = yes;
                    if yes {
                        act = Act::Save;
                    }
                }
            }
        });
        if matches!(act, Act::Save)
            && !win.replace
            && self.has_moving(&win.choices[win.chosen].ids, true)
        {
            win.asking = true;
            act = Act::None;
            ctx.request_repaint();
        }
        let wake = self.wake.clone();
        match act {
            Act::None => {}
            Act::Stop => win.stop(),
            Act::Load => {
                let (tx, cancel) = win.begin("Downloading...");
                let (url, data_dir) = (win.link.clone(), self.data_dir.clone());
                if let Some(yt_dlp) = self.tools.yt_dlp.clone() {
                    std::thread::spawn(move || {
                        let progress = |p: f32| {
                            let _ = tx.send(Msg::Progress(p));
                            wake();
                        };
                        let opened = engine::fetch(&yt_dlp, &url, &data_dir, &cancel, &progress)
                            .map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::Opened(opened));
                        wake();
                    });
                }
            }
            Act::Choose => {
                let (tx, cancel) = win.begin("Waiting for you to choose a file...");
                std::thread::spawn(move || {
                    let file = rfd::FileDialog::new()
                        .set_title("Choose a video")
                        .add_filter("Videos and GIFs", &engine::FILES)
                        .pick_file();
                    let message = match file {
                        Some(file) => {
                            let _ = tx.send(Msg::Status("Looking at the video..."));
                            Msg::Opened(engine::open(&file, &cancel).map_err(|e| format!("{e:#}")))
                        }
                        None => Msg::Nothing,
                    };
                    let _ = tx.send(message);
                    wake();
                });
            }
            Act::Another => {
                win.pick = None;
                win.reuse = None;
                win.status.clear();
            }
            Act::Remove => {
                self.set_moving(&win.choices[win.chosen], None);
                return;
            }
            Act::Save => {
                let Some(pick) = win.pick.as_ref() else {
                    return;
                };
                match win.reuse.clone().filter(|_| pick.reused) {
                    // already cut: only the square and the songs change
                    Some(saved) => {
                        let cover = Moving {
                            square: pick.square,
                            first_frame: win.first_frame,
                            ..saved
                        };
                        self.set_moving(&win.choices[win.chosen], Some(cover));
                        return;
                    }
                    None => {
                        let (source, clip) = (pick.source.clone(), pick.clip);
                        let (tx, cancel) = win.begin("Cutting the video...");
                        let data_dir = self.data_dir.clone();
                        std::thread::spawn(move || {
                            let saved = engine::save(&source, clip, &data_dir, &cancel)
                                .map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Msg::Saved(saved));
                            wake();
                        });
                    }
                }
            }
        }
        if open {
            self.moving.window = Some(win);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_square_moves_and_grows_inside_the_picture() {
        let pic = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        let square = Rect::from_min_size(pos2(100.0, 50.0), vec2(100.0, 100.0));
        // moved far past the corner it stops against the edges, with its size
        let moved = dragged(pic, square, Grab::Move, vec2(1000.0, -1000.0));
        assert_eq!((moved.min, moved.size()), (pos2(300.0, 0.0), square.size()));
        // the bottom right corner pulled out follows the pointer's longer way; the top left stays
        let grown = dragged(pic, square, Grab::Corner(1.0, 1.0), vec2(30.0, 10.0));
        assert_eq!((grown.min, grown.size()), (square.min, vec2(130.0, 130.0)));
        // the top left corner pulled past the picture grows only as far as the picture allows
        let far = dragged(pic, square, Grab::Corner(-1.0, -1.0), vec2(-999.0, -999.0));
        assert_eq!((far.min, far.max), (pos2(50.0, 0.0), pos2(200.0, 150.0)));
        // pulled in past the opposite corner it keeps the smallest side
        let least = dragged(pic, square, Grab::Corner(1.0, 1.0), vec2(-500.0, -500.0));
        assert_eq!(least.size(), vec2(30.0, 30.0));
        assert_eq!(least.min, square.min);
    }

    fn song(id: i64, album: &str, artist: &str, album_artist: &str) -> Track {
        Track {
            id,
            album: album.into(),
            artist: artist.into(),
            album_artist: album_artist.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_album_is_offered_with_its_guests_and_without_other_artists() {
        let tracks = vec![
            song(1, "Dawn", "Ana", "Ana"),
            song(2, "dawn", "ana", ""),
            song(3, "Dawn", "Ana, Bo", ""),
            song(4, "Dawn", "Somebody Else", ""),
            song(5, "Single", "Ana", "Ana"),
            song(6, "Dawn", "Ana feat. Bo", ""),
        ];
        let ids = |list: Vec<Choice>| list.into_iter().map(|c| c.ids).collect::<Vec<_>>();
        assert_eq!(ids(choices(&[1], &tracks)), [vec![1], vec![1, 2, 3, 6]]);
        // alone on its album for now, and a placeholder album, which is none
        assert_eq!(ids(choices(&[4], &tracks)), [vec![4], vec![4]]);
        assert_eq!(ids(choices(&[5], &tracks)), [vec![5]]);
    }

    #[test]
    fn a_recipe_is_assigned_like_a_video() {
        let tracks = [
            song(1, "Dawn", "Ana", ""),
            song(2, "Dawn", "Ana", ""),
            song(3, "Dusk", "Ana", ""),
        ];
        let find = |id: i64| tracks.iter().find(|t: &&Track| t.id == id);
        let cover = Moving {
            file: "1.motion".into(),
            square: Square {
                x: 0.0,
                y: 0.0,
                side: 1.0,
            },
            first_frame: true,
        };
        assert!(cover.is_recipe() && cover.frame().is_none());
        let (mut songs, mut albums) = (BTreeMap::new(), Vec::new());
        let lists = choices(&[1], &tracks);
        assign(
            &mut songs,
            &mut albums,
            &lists[1],
            Some(cover.clone()),
            find,
        );
        assert_eq!((albums.len(), &albums[0].ids), (1, &vec![1, 2]));
        // one song taken off the album's is left out of it
        assign(&mut songs, &mut albums, &lists[0], None, find);
        assert_eq!(songs[&1].file, "");
        assign(
            &mut songs,
            &mut albums,
            &lists[0],
            Some(cover.clone()),
            find,
        );
        assert_eq!(songs[&1], cover);
        assign(&mut songs, &mut albums, &lists[1], None, find);
        assert!(songs.is_empty() && albums.is_empty());
    }

    #[test]
    fn the_background_blends_its_pictures_and_joins_its_end_to_its_start() {
        let grey = |v: u8| vec![egui::Color32::from_gray(v)];
        let back = Loop {
            size: [1, 1],
            frames: vec![grey(0), grey(100), grey(200)],
            average: grey(80),
            // the last picture stands for half a step only
            step: 1.0,
            len: 2.5,
            accent: egui::Color32::WHITE,
        };
        let at = |clock: f64| back.at(clock, 1.0).pixels[0].r();
        assert_eq!([at(0.0), at(0.5), at(1.0), at(2.0)], [0, 50, 100, 200]);
        assert_eq!([at(2.25), at(2.5), at(3.0)], [100, 0, 50]);
        assert_eq!(back.at(2.0, 0.0).pixels[0].r(), 80);
    }

    #[test]
    fn an_album_keeps_its_cover_when_songs_come_go_and_it_is_renamed() {
        let cover = |file: &str| Moving {
            file: file.into(),
            square: Square {
                x: 0.0,
                y: 0.0,
                side: 1.0,
            },
            first_frame: false,
        };
        let mut tracks = vec![
            song(1, "Dawn", "Ana", ""),
            song(2, "Dawn", "Ana", ""),
            song(3, "Dawn", "Ana, Bo", ""),
            song(4, "Dusk", "Ana", ""),
            song(5, "Dusk", "Ana", ""),
            song(7, "Dawn", "Ana", ""),
        ];
        // an old save: two songs of Dawn share a cover and one has another, the songs of Dusk
        // have different ones
        let old = BTreeMap::from([
            (1, cover("a")),
            (2, cover("a")),
            (4, cover("b")),
            (5, cover("c")),
            (7, cover("d")),
        ]);
        let mut albums = guess_albums(&tracks, &old);
        assert_eq!(albums.len(), 1);
        assert_eq!(
            (&albums[0].cover, &albums[0].ids),
            (&cover("a"), &vec![1, 2, 3, 7])
        );
        tracks.retain(|t| t.id != 7);
        // one song moved to another album does not take the cover along
        tracks[0].album = "Dusk".into();
        follow_albums(&mut albums, &tracks);
        assert_eq!(
            (albums[0].key.0.as_str(), &albums[0].ids),
            ("dawn", &vec![2, 3])
        );
        // the rest renamed: the cover follows, and a song added there is in it
        tracks[1].album = "Dawn (Deluxe)".into();
        tracks[2].album = "Dawn (Deluxe)".into();
        tracks.push(song(6, "Dawn (Deluxe)", "Ana", ""));
        follow_albums(&mut albums, &tracks);
        assert_eq!(albums[0].key.0, "dawn (deluxe)");
        assert_eq!(albums[0].ids, [2, 3, 6]);
        // all of it gone
        tracks.truncate(1);
        follow_albums(&mut albums, &tracks);
        assert!(albums.is_empty());
    }
}
