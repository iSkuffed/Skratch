//! The mini player: the window shrinks to a cover, the song, the transport buttons and a seek
//! bar, and goes back to the size it had when the button is pressed again.
use super::{Action, Skratch, shown, time};
use crate::style::{self, Icon};
use eframe::egui::{
    self, Align, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Vec2, ViewportCommand, vec2,
};

/// What the window is while it is the mini player.
const SIZE: Vec2 = vec2(380.0, 150.0);
/// The smallest the full window may be (the same as in `main.rs`), and the size it falls back
/// to when the window was maximised, so there is nothing else to go back to.
const FULL_MIN: Vec2 = vec2(900.0, 600.0);
const FULL: Vec2 = vec2(1360.0, 860.0);
const COVER: f32 = 96.0;
const MARGIN: f32 = 14.0;

#[derive(Default)]
pub struct Mini {
    pub on: bool,
    /// The full window's size, to go back to.
    restore: Vec2,
    /// The window was asked to stay on top, and must be let go again.
    top: bool,
}

/// Wayland has no way for an app to ask for "always on top" (winit ignores it there), but KWin
/// lets a script do it. On KDE Wayland this runs a one-line KWin script for our own window;
/// anywhere else it does nothing. Failure is silent, the window is simply not kept on top.
fn keep_above(on: bool) {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let kde_wayland = !env("WAYLAND_DISPLAY").is_empty()
        && env("WINIT_UNIX_BACKEND") != "x11"
        && env("XDG_CURRENT_DESKTOP").contains("KDE");
    if !kde_wayland {
        return;
    }
    std::thread::spawn(move || {
        let name = format!("skratch-above-{}", std::process::id());
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into);
        let file = dir.join(format!("{name}.js"));
        if std::fs::write(&file, above_script(std::process::id(), on)).is_err() {
            return;
        }
        let call = |path: &str, method: &str, args: &[String]| {
            let out = std::process::Command::new("dbus-send")
                .args(["--session", "--print-reply=literal", "--reply-timeout=3000"])
                .args(["--dest=org.kde.KWin", path, method])
                .args(args)
                .stderr(std::process::Stdio::null())
                .output();
            out.ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        };
        let scripting = "org.kde.kwin.Scripting";
        let id = call(
            "/Scripting",
            &format!("{scripting}.loadScript"),
            &[
                format!("string:{}", file.display()),
                format!("string:{name}"),
            ],
        )
        .and_then(|reply| reply.trim_start_matches("int32").trim().parse::<i32>().ok());
        if let Some(id) = id {
            call(
                &format!("/Scripting/Script{id}"),
                "org.kde.kwin.Script.run",
                &[],
            );
            // run() hands the script to KWin's event loop, which does it before this next call
            call(
                "/Scripting",
                &format!("{scripting}.unloadScript"),
                &[format!("string:{name}")],
            );
        }
        let _ = std::fs::remove_file(file);
    });
}

/// The KWin script that sets "keep above" on the main window of the process `pid`. Its pop-outs
/// are titled "... - Skratch".
fn above_script(pid: u32, on: bool) -> String {
    format!(
        "for (const w of workspace.windowList()) if (w.pid === {pid} && !w.caption.includes(\" - Skratch\")) w.keepAbove = {on};\n"
    )
}

impl Skratch {
    /// Switches between the full window and the mini player.
    pub(super) fn toggle_mini(&mut self, ctx: &egui::Context) {
        if self.mini.on {
            self.mini.on = false;
            if std::mem::take(&mut self.mini.top) {
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
                keep_above(false);
            }
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(FULL_MIN));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(self.mini.restore));
        } else {
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            // `content_rect` is the window's size; Wayland never reports the window's position
            self.mini.restore = if maximized {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
                FULL
            } else {
                ctx.content_rect().size()
            };
            self.mini.on = true;
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(SIZE));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(SIZE));
            if self.state.mini_on_top {
                self.mini.top = true;
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                keep_above(true);
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn mini_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let outline = ui.max_rect();
        let round = CornerRadius::same(style::theme().shape.window_radius);
        let drag = ui.interact(outline, ui.id().with("mini-drag"), Sense::click_and_drag());
        if drag.drag_started_by(egui::PointerButton::Primary) {
            style::hand_to_compositor(&ctx, ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            self.toggle_mini(&ctx);
        }
        let track = self.current().cloned();
        if let Some(track) = &track {
            self.reactive.track(&ctx, &track.path);
        }
        let accent = self.accent;
        let art = track
            .as_ref()
            .and_then(|t| t.cover())
            .and_then(|path| self.art.texture(path));

        let cover = Rect::from_min_size(outline.min + vec2(MARGIN, MARGIN), Vec2::splat(COVER));
        match art {
            Some(texture) => {
                egui::Image::new((texture, cover.size()))
                    .corner_radius(CornerRadius::same(8))
                    .paint_at(ui, cover);
            }
            None => style::sleeve(
                ui.painter(),
                cover,
                &track
                    .as_ref()
                    .map_or_else(String::new, |t| format!("{}{}", t.artist, t.album)),
            ),
        }
        // the song's moving or animated cover fades in over the still one
        let moving = track
            .as_ref()
            .and_then(|t| self.moving_cover(&ctx, t, COVER));
        if let Some((id, mix)) = moving {
            egui::Image::new((id, cover.size()))
                .corner_radius(CornerRadius::same(8))
                .tint(egui::Color32::WHITE.gamma_multiply(mix))
                .paint_at(ui, cover);
        }

        // the window's own two buttons, in the top corner
        let corner = Pos2::new(
            outline.right() - MARGIN - 11.0,
            outline.top() + MARGIN + 3.0,
        );
        let (back, close) = (corner - vec2(26.0, 0.0), corner);
        let hit = |at: Pos2, id: &str, tip: &str| {
            let response = ui
                .interact(
                    Rect::from_center_size(at, Vec2::splat(24.0)),
                    ui.id().with(id),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(tip);
            if response.hovered() {
                ui.painter().circle_filled(at, 12.0, style::raised());
            }
            response
        };
        let back_hit = hit(back, "mini-back", "Back To Full Window");
        style::mini_glyph(ui.painter(), back, style::cream());
        let close_hit = hit(close, "mini-close", "Close");
        let ink = egui::Stroke::new(1.5_f32, style::cream());
        for flip in [-1.0, 1.0] {
            ui.painter().line_segment(
                [
                    close + vec2(-4.5, -4.5 * flip),
                    close + vec2(4.5, 4.5 * flip),
                ],
                ink,
            );
        }
        if back_hit.clicked() {
            self.toggle_mini(&ctx);
        }
        if close_hit.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        // title, artist and the transport buttons beside the cover
        let left = cover.right() + 14.0;
        let text = Rect::from_min_max(
            Pos2::new(left, outline.top() + MARGIN),
            Pos2::new(back.x - 16.0, outline.top() + MARGIN + 44.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(text), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                egui::Label::new(
                    RichText::new(
                        track
                            .as_ref()
                            .map_or("Nothing playing".into(), |t| shown(&t.title, "Untitled")),
                    )
                    .size(style::size::NAME)
                    .strong()
                    .color(style::cream()),
                )
                .truncate(),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(
                        track
                            .as_ref()
                            .map_or("Skratch".into(), |t| shown(&t.artist, "Unknown artist")),
                    )
                    .size(style::size::SMALL)
                    .color(accent),
                )
                .truncate(),
            );
        });
        let buttons = Rect::from_min_size(
            Pos2::new(left, cover.bottom() - 42.0),
            vec2(outline.right() - MARGIN - left, 42.0),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(buttons)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if style::icon_button(ui, Icon::Prev, 32.0, None, true).clicked() {
                    self.action = Some(Action::Previous);
                }
                let icon = if self.playing {
                    Icon::Pause
                } else {
                    Icon::Play
                };
                if style::icon_button(ui, icon, 42.0, Some(accent), track.is_some()).clicked() {
                    self.action = Some(Action::Pause);
                }
                if style::icon_button(ui, Icon::Next, 32.0, None, true).clicked() {
                    self.action = Some(Action::Next);
                }
            },
        );

        // the seek bar across the bottom
        let seek = Rect::from_min_max(
            Pos2::new(outline.left() + MARGIN, cover.bottom() + 6.0),
            Pos2::new(outline.right() - MARGIN, outline.bottom() - 6.0),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(seek)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.label(time(self.state.position));
                let width = (ui.available_width() - 48.0).max(40.0);
                ui.allocate_ui(vec2(width, 30.0), |ui| {
                    let bar = style::groove_seek(
                        ui,
                        self.state.position,
                        self.duration,
                        self.reactive.peaks(),
                        accent,
                        self.state.effects.seek_life().then_some(self.beat),
                    );
                    if let Some(position) = bar.to {
                        self.action = Some(Action::Seek(position));
                    }
                });
                ui.label(time(self.duration));
            },
        );
        ui.painter().rect_stroke(
            outline,
            round,
            egui::Stroke::new(1.0_f32, style::edge()),
            egui::StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_kwin_script_names_our_process_and_not_a_window_class() {
        let script = super::above_script(42, true);
        assert!(script.contains("w.pid === 42") && script.contains("keepAbove = true"));
        assert!(
            !script.contains("resourceClass") && super::above_script(42, false).contains("= false")
        );
    }
}
