//! Video on the Now playing page: a Video tab for tracks that have a picture, and a full-screen
//! view. The sound is mpv's, as for every track; the picture is decoded by ffmpeg (see
//! `skratch::video`) and shown against mpv's clock, and only while it is on screen.
use super::{Action, Skratch, View, style, time};
use crate::state::NowPanel;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, pos2, vec2};
use skratch::{
    model::Track,
    video::{self, Stream, VideoInfo},
};
use std::{path::PathBuf, time::Duration};

/// Puts `image` in the place of the texture's picture, without new storage when the size is the same.
pub(super) fn update_texture(texture: &mut egui::TextureHandle, image: egui::ColorImage) {
    if texture.size() == image.size {
        texture.set_partial([0, 0], image, egui::TextureOptions::LINEAR);
    } else {
        texture.set(image, egui::TextureOptions::LINEAR);
    }
}

/// What the ambient light switch does, wherever it is.
pub(super) const AMBIENT_HINT: &str =
    "A soft glow in the video's colours fills the bars beside the picture and spills round it.";

/// The most pixels across or down that are decoded, however big the window is.
const MAX_SIDE: (u32, u32) = (1920, 1080);

/// Ambient light: the picture boiled down to this grid of colours, for a soft glow in them that
/// fills the bars beside the picture and spills out round its box.
const AMBIENT: (usize, usize) = (48, 27);
/// Cells of fading border round the grid: how far past the box the glow reaches.
const AMBIENT_EDGE: usize = 5;
/// Seconds the glow takes to follow the picture most of the way: slow, so a cut doesn't flash.
const AMBIENT_LAG: f64 = 0.6;
/// How strong the glow is round the box, and in the bars beside the picture.
pub(super) const AMBIENT_OUT: f32 = 0.75;
const AMBIENT_IN: f32 = 0.55;

/// The glow's colours, easing towards the newest frame's.
#[derive(Default)]
struct Ambient {
    target: Vec<[f32; 3]>,
    cells: Vec<[f32; 3]>,
    at: f64,
    texture: Option<egui::TextureHandle>,
    dirty: bool,
}

impl Ambient {
    /// Moves the colours on towards the target by the time since the last step, and uploads
    /// them while they still change.
    fn step(&mut self, ctx: &egui::Context, now: f64, visible: bool) {
        if self.target.is_empty() {
            return;
        }
        let first = self.cells.len() != self.target.len();
        let k = if first {
            1.0
        } else {
            1.0 - (-(now - self.at).max(0.0) / AMBIENT_LAG).exp() as f32
        };
        self.at = now;
        if first {
            self.cells = self.target.clone();
        }
        let mut moved = first;
        for (cell, target) in self.cells.iter_mut().zip(&self.target) {
            for (c, t) in cell.iter_mut().zip(target) {
                let next = *c + (t - *c) * k;
                moved |= (next - *c).abs() > 0.2;
                *c = next;
            }
        }
        self.dirty |= moved;
        if !visible || (!self.dirty && self.texture.is_some()) {
            return;
        }
        self.dirty = false;
        let image = ambient_image(&self.cells);
        match &mut self.texture {
            Some(texture) => update_texture(texture, image),
            none => *none = Some(ctx.load_texture("ambient", image, egui::TextureOptions::LINEAR)),
        }
    }
}

/// The average colour of each cell of the `AMBIENT` grid over a frame, from 16 points in each.
fn ambient_cells(size: [usize; 2], rgba: &[u8]) -> Vec<[f32; 3]> {
    let (gw, gh) = AMBIENT;
    (0..gw * gh)
        .map(|i| {
            let (cx, cy) = (i % gw, i / gw);
            let mut sum = [0.0_f32; 3];
            for s in 0..16 {
                let x = ((cx * 4 + s % 4) * 2 + 1) * size[0] / (gw * 8);
                let y = ((cy * 4 + s / 4) * 2 + 1) * size[1] / (gh * 8);
                let p = (y * size[0] + x) * 4;
                for (c, sum) in sum.iter_mut().enumerate() {
                    *sum += f32::from(rgba.get(p + c).copied().unwrap_or(0));
                }
            }
            sum.map(|s| s / 16.0)
        })
        .collect()
}

/// The glow as a small picture: the grid with its edge colours carried out into a border that
/// fades to nothing, blurred. Drawn stretched over the box grown by the border.
fn ambient_image(cells: &[[f32; 3]]) -> egui::ColorImage {
    let ((gw, gh), e) = (AMBIENT, AMBIENT_EDGE);
    let (w, h) = (gw + 2 * e, gh + 2 * e);
    let mut px: Vec<[f32; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let (cx, cy) = (x.clamp(e, e + gw - 1), y.clamp(e, e + gh - 1));
            let out = (x.abs_diff(cx) as f32).hypot(y.abs_diff(cy) as f32);
            let fade = (1.0 - out / (e as f32 - 0.5)).max(0.0);
            let a = fade * fade;
            let [r, g, b] = cells[(cy - e) * gw + cx - e];
            [r * a, g * a, b * a, 255.0 * a]
        })
        .collect();
    // two passes of a five-wide box blur each way
    let mut row = Vec::with_capacity(w.max(h));
    for _ in 0..2 {
        for (step, len, lines, along) in [(1, w, h, w), (w, h, w, 1)] {
            for line in 0..lines {
                let start = line * along;
                row.clear();
                row.extend((0..len).map(|k| px[start + k * step]));
                for k in 0..len {
                    let (lo, hi) = (k.saturating_sub(2), (k + 2).min(len - 1));
                    let mut sum = [0.0; 4];
                    for p in &row[lo..=hi] {
                        for c in 0..4 {
                            sum[c] += p[c];
                        }
                    }
                    px[start + k * step] = sum.map(|s| s / (hi - lo + 1) as f32);
                }
            }
        }
    }
    let pixels = px
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (x, y) = (i % w, i / w);
            // the outermost ring stays clear: the texture's edge is stretched past it
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                return Color32::TRANSPARENT;
            }
            let [r, g, b, a] = p.map(|c| c.round().clamp(0.0, 255.0) as u8);
            Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a)
        })
        .collect();
    egui::ColorImage::new([w, h], pixels)
}

/// Where the glow for a box at `rect` is drawn: the box grown by the fading border.
pub(super) fn ambient_area(rect: Rect) -> Rect {
    let (gw, gh) = AMBIENT;
    let e = AMBIENT_EDGE as f32;
    rect.expand2(vec2(
        rect.width() * e / gw as f32,
        rect.height() * e / gh as f32,
    ))
}

#[derive(Default)]
pub struct VideoView {
    stream: Option<Stream>,
    texture: Option<egui::TextureHandle>,
    /// A file ffmpeg failed on, so it is not started again every frame.
    failed: Option<PathBuf>,
    error: String,
    /// The track whose video the Video tab was already opened for.
    opened_for: Option<i64>,
    /// When the box first stopped matching the decoded size.
    mismatch_since: Option<f64>,
    /// The full-screen view is open.
    pub full: bool,
    /// The window itself was made full screen by it.
    os_full: bool,
    moved_at: f64,
    ambient: Ambient,
}

impl VideoView {
    /// Stops decoding and forgets the picture.
    fn stop(&mut self) {
        self.stream = None;
        self.texture = None;
        self.mismatch_since = None;
        self.ambient.target.clear();
        self.ambient.cells.clear();
    }
}

impl Skratch {
    /// The playing track's picture, once it is known: `None` while still being found out.
    fn current_video(&self) -> Option<Option<VideoInfo>> {
        self.videos.info(&self.current()?.path)
    }

    /// Run once a frame: opens the tab for a video that starts, leaves it for a track with no
    /// picture, and stops decoding when the picture is not on screen.
    pub(super) fn video_housekeeping(&mut self, ctx: &egui::Context) {
        let id = self.current().map(|t| t.id);
        match self.current_video() {
            Some(Some(_)) => {
                if self.video.opened_for != id {
                    self.video.opened_for = id;
                    if self.state.video.auto_open {
                        self.state.now_panel = NowPanel::Video;
                    }
                }
            }
            Some(None) | None if id.is_none() || self.current_video().is_some() => {
                if self.state.now_panel == NowPanel::Video {
                    self.state.now_panel = NowPanel::Lyrics;
                }
                if self.video.full {
                    self.leave_video(ctx);
                }
            }
            _ => {}
        }
        let on_page = self.view == View::Playing && self.state.now_panel == NowPanel::Video;
        if !on_page && !self.video.full {
            self.video.stop();
        }
    }

    /// Keeps the stream matched to the box the picture is shown in and the audio's position,
    /// and puts the newest due frame into the texture.
    fn video_pump(&mut self, ctx: &egui::Context, track: &Track, info: &VideoInfo, rect: Rect) {
        let ppp = ctx.pixels_per_point();
        let max = (
            ((rect.width() * ppp) as u32).min(MAX_SIDE.0),
            ((rect.height() * ppp) as u32).min(MAX_SIDE.1),
        );
        let want = video::fit(info, max);
        // paused, the picture waits on the exact position instead of running on from it
        let clock = if self.playing {
            self.reactive.now()
        } else {
            self.state.position
        };
        let wall = ctx.input(|i| i.time);
        let view = &mut self.video;
        if view.stream.as_ref().is_some_and(|s| s.path != track.path) {
            view.stop();
        }
        let mut restart = view.stream.is_none() && view.failed.as_ref() != Some(&track.path);
        if let Some(stream) = &view.stream {
            let off = want.0 * 100 > stream.size.0 * 115 || want.0 * 100 < stream.size.0 * 60;
            // a window being dragged to a new size settles before the picture follows
            view.mismatch_since = off.then(|| view.mismatch_since.unwrap_or(wall));
            restart = stream.lost_sync(clock, self.playing)
                || view.mismatch_since.is_some_and(|since| wall - since > 0.4);
            if off {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        if restart {
            view.mismatch_since = None;
            view.stream = None;
            match Stream::start(&track.path, info, clock, want, self.wake.clone()) {
                Ok(stream) => {
                    view.error.clear();
                    view.stream = Some(stream);
                }
                Err(error) => {
                    view.error = format!("{error:#}");
                    view.failed = Some(track.path.clone());
                }
            }
        }
        // a file ffmpeg cannot decode ends at once with nothing: say so instead of waiting
        if view.texture.is_none() && view.stream.as_ref().is_some_and(Stream::produced_nothing) {
            view.error = "ffmpeg could not decode this video".to_owned();
            view.failed = Some(track.path.clone());
            view.stream = None;
        }
        if let Some(frame) = view.stream.as_mut().and_then(|s| s.frame_at(clock)) {
            if self.state.video.ambient {
                view.ambient.target = ambient_cells(frame.size, &frame.rgba);
            }
            let image = egui::ColorImage::from_rgba_unmultiplied(frame.size, &frame.rgba);
            match &mut view.texture {
                Some(texture) => update_texture(texture, image),
                none => {
                    *none = Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR))
                }
            }
        }
        if self.state.video.ambient {
            view.ambient.step(ctx, wall, !view.full);
        }
        if let Some(stream) = &view.stream {
            if self.playing || view.texture.is_none() {
                ctx.request_repaint_after(Duration::from_secs_f32(1.0 / stream.fps.max(1.0)));
            } else if stream.is_new() {
                // paused: a seek so soon after another is only noticed a little later
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    /// The ambient glow's texture, once there is one and it is wanted.
    fn ambient_texture(&self) -> Option<egui::TextureId> {
        let ambient = &self.video.ambient;
        (self.state.video.ambient && !ambient.cells.is_empty())
            .then(|| ambient.texture.as_ref().map(|t| t.id()))
            .flatten()
    }

    /// The ambient glow of a box at `rect`, as seen through `card` (glass over it, or the box
    /// itself for the bars beside the picture).
    pub(super) fn ambient_shape(
        &self,
        rect: Rect,
        card: Rect,
        radius: impl Into<egui::CornerRadius>,
        strength: f32,
    ) -> Option<egui::Shape> {
        let texture = self.ambient_texture()?;
        let area = ambient_area(rect);
        let at = |p: egui::Pos2| ((p - area.min) / area.size()).to_pos2();
        Some(
            egui::epaint::RectShape::filled(card, radius, Color32::WHITE.gamma_multiply(strength))
                .with_texture(texture, Rect::from_min_max(at(card.min), at(card.max)))
                .into(),
        )
    }

    /// The frame, as large as fits `rect`, on black, or on the ambient glow when `ambient`.
    fn video_paint(&self, ui: &egui::Ui, rect: Rect, rounding: f32, ambient: bool) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, rounding, Color32::BLACK);
        if let Some(glow) = self
            .ambient_shape(rect, rect, rounding, AMBIENT_IN)
            .filter(|_| ambient)
        {
            painter.add(glow);
        }
        if let Some(texture) = &self.video.texture {
            let size = texture.size_vec2();
            let fitted = Rect::from_center_size(
                rect.center(),
                size * (rect.width() / size.x).min(rect.height() / size.y),
            );
            painter.image(
                texture.id(),
                fitted,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            let text = if self.video.error.is_empty() {
                "Loading the picture...".to_owned()
            } else {
                format!("Cannot show the picture: {}", self.video.error)
            };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(style::size::BODY),
                style::cream_dim(),
            );
        }
    }

    /// The Video tab's content.
    pub(super) fn video_panel(&mut self, ui: &mut egui::Ui, track: &Track, area: Rect) {
        let ctx = ui.ctx().clone();
        let rect = area;
        let Some(Some(info)) = self.videos.info(&track.path) else {
            ui.label("Looking at the file...");
            return;
        };
        ui.multiply_opacity(self.reveal.uniform());
        self.video_pump(&ctx, track, &info, rect);
        // the glow round the box goes under the page, and under the panels' glass
        let under_glass = style::theme().turntable.halo_under_panels;
        let slot = if under_glass {
            self.halo_slot
        } else {
            self.page_slot
        };
        if let (Some(slot), Some(glow)) = (
            slot,
            self.ambient_shape(rect, ambient_area(rect), 0, AMBIENT_OUT),
        ) {
            let mut painter = ui.painter().clone();
            if under_glass {
                // `with_clip_rect` would only narrow the page's clip
                painter.set_clip_rect(ctx.content_rect());
                self.ambient_now = Some(rect);
            }
            painter.set(slot, glow);
        }
        self.video_paint(ui, rect, 10.0, true);
        let hover = ui.rect_contains_pointer(rect);
        let area_response = ui
            .interact(rect, ui.id().with("video-area"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if area_response.double_clicked() {
            // the first click of the double click paused or resumed; this puts that right
            self.perform(Action::Pause);
            self.enter_video(ctx.input(|i| i.time));
        } else if area_response.clicked() {
            self.perform(Action::Pause);
        }
        if !ctx.wants_keyboard_input()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F))
        {
            self.enter_video(ctx.input(|i| i.time));
        }
        if hover || !self.playing {
            let strip =
                Rect::from_min_max(pos2(rect.left(), rect.bottom() - 44.0), rect.right_bottom());
            ui.painter().with_clip_rect(rect).rect_filled(
                strip,
                egui::CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 10,
                    se: 10,
                },
                Color32::from_black_alpha(150),
            );
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(strip.shrink2(vec2(12.0, 8.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
                |ui| {
                    if ui
                        .button("Full screen")
                        .on_hover_text("Fill the screen with the video. Esc leaves.")
                        .clicked()
                    {
                        self.enter_video(ui.input(|i| i.time));
                    }
                    style::checkbox(
                        ui,
                        &mut self.state.video.auto_open,
                        "Open videos here when they start",
                    );
                    style::checkbox(ui, &mut self.state.video.ambient, "Ambient light")
                        .on_hover_text(AMBIENT_HINT);
                },
            );
        }
    }

    /// Fills the window with the video.
    pub(super) fn enter_video(&mut self, now: f64) {
        self.video.full = true;
        self.video.moved_at = now;
    }

    fn leave_video(&mut self, ctx: &egui::Context) {
        self.video.full = false;
        if self.video.os_full {
            self.video.os_full = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    /// The full-screen view: replaces the whole window until Esc or F. The window itself goes
    /// full screen too, and the controls come back when the pointer moves.
    pub(super) fn video_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let rect = ui.max_rect();
        let now = ctx.input(|i| i.time);
        if !self.video.os_full {
            self.video.os_full = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
        if ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down()) {
            self.video.moved_at = now;
        }
        let controls = now - self.video.moved_at < 2.5 || !self.playing;
        if controls {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        let leave = ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                | i.consume_key(egui::Modifiers::NONE, egui::Key::F)
        });
        let track = self.current().cloned();
        let known = track.as_ref().and_then(|t| self.videos.info(&t.path));
        if known.is_none() && track.is_some() && !leave {
            // the next track's picture is still being looked for: keep the screen as it is
            self.video_paint(ui, rect, 0.0, false);
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let (Some(track), Some(Some(info)), false) = (track, known, leave) else {
            self.leave_video(&ctx);
            return;
        };
        self.video_pump(&ctx, &track, &info, rect);
        self.video_paint(ui, rect, 0.0, false);
        let area = ui.interact(rect, ui.id().with("video-full"), Sense::click());
        if area.double_clicked() {
            self.perform(Action::Pause);
            self.leave_video(&ctx);
            return;
        } else if area.clicked() {
            self.perform(Action::Pause);
        }
        if !controls {
            return;
        }
        egui::Area::new(egui::Id::new("video-controls"))
            .fixed_pos(pos2(rect.center().x, rect.bottom() - 18.0))
            .pivot(Align2::CENTER_BOTTOM)
            .order(egui::Order::Foreground)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width((rect.width() - 80.0).clamp(280.0, 900.0));
                    ui.label(
                        egui::RichText::new(super::now_line(&track)).color(style::cream_dim()),
                    );
                    self.video_seek_bar(ui);
                    ui.horizontal(|ui| {
                        let label = if self.playing { "Pause" } else { "Play" };
                        if ui.button(label).clicked() {
                            self.perform(Action::Pause);
                        }
                        ui.label(format!(
                            "{} / {}",
                            time(self.state.position),
                            time(self.duration)
                        ));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Leave full screen (Esc)").clicked() {
                                self.leave_video(&ui.ctx().clone());
                            }
                        });
                    });
                });
            });
    }

    /// A bar to click or drag along to move through the video.
    fn video_seek_bar(&mut self, ui: &mut egui::Ui) {
        let (bar, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::click_and_drag());
        let track = Rect::from_center_size(bar.center(), vec2(bar.width(), 4.0));
        let fraction = (self.state.position / self.duration.max(1.0)).clamp(0.0, 1.0) as f32;
        let painter = ui.painter();
        painter.rect_filled(track, 2.0, style::raised());
        painter.rect_filled(
            track.with_max_x(track.left() + track.width() * fraction),
            2.0,
            self.accent,
        );
        let hover = response
            .hover_pos()
            .filter(|_| response.hovered() || response.dragged());
        if let Some(at) = hover {
            let target = ((at.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
            painter.circle_filled(
                pos2(at.x.clamp(bar.left(), bar.right()), bar.center().y),
                5.0,
                style::cream(),
            );
            if response.clicked() || response.drag_stopped() {
                self.perform(Action::Seek(f64::from(target) * self.duration));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_ambient_catches_up_without_uploading() {
        let ctx = egui::Context::default();
        let mut shown = Ambient::default();
        let mut hidden = Ambient::default();
        shown.target = vec![[120.0, 80.0, 40.0]; AMBIENT.0 * AMBIENT.1];
        hidden.target = shown.target.clone();
        shown.step(&ctx, 0.0, true);
        hidden.step(&ctx, 0.0, false);
        assert!(hidden.texture.is_none());
        shown.target.fill([10.0, 60.0, 200.0]);
        hidden.target = shown.target.clone();
        shown.step(&ctx, 0.5, true);
        hidden.step(&ctx, 0.5, false);
        hidden.step(&ctx, 0.5, true);
        assert_eq!(hidden.cells, shown.cells);
        assert!(hidden.texture.is_some());
    }

    #[test]
    fn texture_updates_are_partial_only_for_equal_sizes() {
        let ctx = egui::Context::default();
        ctx.begin_pass(egui::RawInput::default());
        let mut texture = ctx.load_texture(
            "test",
            egui::ColorImage::filled([2, 2], Color32::RED),
            egui::TextureOptions::LINEAR,
        );
        let _ = ctx.end_pass();
        ctx.begin_pass(egui::RawInput::default());
        update_texture(
            &mut texture,
            egui::ColorImage::filled([2, 2], Color32::BLUE),
        );
        let out = ctx.end_pass();
        assert_eq!(out.textures_delta.set[0].1.pos, Some([0, 0]));
        ctx.begin_pass(egui::RawInput::default());
        update_texture(
            &mut texture,
            egui::ColorImage::filled([3, 2], Color32::BLUE),
        );
        let out = ctx.end_pass();
        assert_eq!(out.textures_delta.set[0].1.pos, None);
    }
}
