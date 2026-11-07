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

/// The most pixels across or down that are decoded, however big the window is.
const MAX_SIDE: (u32, u32) = (1920, 1080);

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
}

impl VideoView {
    /// Stops decoding and forgets the picture.
    fn stop(&mut self) {
        self.stream = None;
        self.texture = None;
        self.mismatch_since = None;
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
            let image = egui::ColorImage::from_rgba_unmultiplied(frame.size, &frame.rgba);
            match &mut view.texture {
                Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                none => {
                    *none = Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR))
                }
            }
        }
        if let Some(stream) = &view.stream {
            let wait = if self.playing || view.texture.is_none() {
                1.0 / stream.fps.max(1.0)
            } else {
                0.25
            };
            ctx.request_repaint_after(Duration::from_secs_f32(wait));
        }
    }

    /// The frame, as large as fits `rect`, on black.
    fn video_paint(&self, ui: &egui::Ui, rect: Rect, rounding: f32) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, rounding, Color32::BLACK);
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
                FontId::proportional(14.0),
                style::CREAM_DIM,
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
        self.video_paint(ui, rect, 10.0);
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
                    ui.checkbox(
                        &mut self.state.video.auto_open,
                        "Open videos here when they start",
                    );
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
            self.video_paint(ui, rect, 0.0);
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let (Some(track), Some(Some(info)), false) = (track, known, leave) else {
            self.leave_video(&ctx);
            return;
        };
        self.video_pump(&ctx, &track, &info, rect);
        self.video_paint(ui, rect, 0.0);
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
                        egui::RichText::new(format!(
                            "{}  -  {}",
                            track.title,
                            super::display(&track.artist, "Unknown artist")
                        ))
                        .color(style::CREAM_DIM),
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
        painter.rect_filled(track, 2.0, style::RAISED);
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
                style::CREAM,
            );
            if response.clicked() || response.drag_stopped() {
                self.perform(Action::Seek(f64::from(target) * self.duration));
            }
        }
    }
}
