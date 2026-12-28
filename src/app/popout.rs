//! The pop-outs: windows of the desktop's own, which can be dragged out of the main window, put
//! beside it or each other, and resized. They look like the main window, with the same buttons.
use super::keys;
use crate::style;
use eframe::egui::{
    self, CornerRadius, Frame, Margin, Ui, Vec2, ViewportBuilder, ViewportClass, ViewportId,
};

/// The title bar's height.
const BAR: f32 = 40.0;

/// Shows a pop-out for this frame and returns whether it is still open. `size` is what it opens
/// at; when a later frame gives another one, the window takes that.
pub(super) fn show(
    ctx: &egui::Context,
    title: &str,
    size: Vec2,
    min: Vec2,
    buttons_right: bool,
    mut add: impl FnMut(&mut Ui),
) -> bool {
    let builder = ViewportBuilder::default()
        .with_title(format!("{title} - Skratch"))
        .with_app_id(crate::APP_ID)
        .with_inner_size(size)
        .with_min_inner_size(min)
        .with_decorations(false)
        .with_transparent(true);
    ctx.show_viewport_immediate(ViewportId::from_hash_of(title), builder, |ctx, class| {
        let mut open = true;
        if class == ViewportClass::Embedded {
            // no windows of its own here (tests): a panel inside this one
            egui::Window::new(title)
                .open(&mut open)
                .collapsible(false)
                .default_size(size)
                .show(ctx, |ui| add(ui));
            return open;
        }
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let radius = if maximized {
            0
        } else {
            style::theme().shape.window_radius
        };
        let frame = Frame::new()
            .fill(ctx.style().visuals.window_fill)
            .corner_radius(CornerRadius::same(radius));
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            let outline = ui.max_rect();
            egui::TopBottomPanel::top("popout-bar")
                .exact_height(BAR)
                .show_separator_line(false)
                .frame(Frame::NONE)
                .show_inside(ui, |ui| style::popout_bar(ui, title, buttons_right));
            let inside = Frame::new().inner_margin(Margin {
                left: 16,
                right: 16,
                top: 4,
                bottom: 14,
            });
            egui::CentralPanel::default()
                .frame(inside)
                .show_inside(ui, |ui| add(ui));
            if !maximized {
                ui.painter().rect_stroke(
                    outline,
                    radius,
                    egui::Stroke::new(1.0_f32, style::edge()),
                    egui::StrokeKind::Inside,
                );
            }
        });
        if !maximized {
            style::resize_edges(ctx);
        }
        keys::pass_on(ctx);
        !ctx.input(|i| i.viewport().close_requested())
    })
}

/// The rows that stay at the bottom of a pop-out. Goes before the content, which gets the rest.
pub(super) fn footer(ui: &mut Ui, id: &'static str, add: impl FnOnce(&mut Ui)) {
    egui::TopBottomPanel::bottom(id)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE)
        .show_inside(ui, |ui| {
            ui.separator();
            add(ui);
        });
}
