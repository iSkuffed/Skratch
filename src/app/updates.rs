//! Skratch's own updates: the check on start and from Settings, and the small notice that offers
//! a newer version (the work itself is in `skratch::update`).
use super::Skratch;
use crate::style;
use eframe::egui::{self, Frame, RichText, text::LayoutJob};
use skratch::update::{self, Msg, Release};
use std::sync::mpsc::{self, Receiver, Sender};

/// This version, and what each version brought: `## <version>` headings, newest first. The release
/// workflow puts the newest part on the release's page, which is where an older Skratch reads it.
const VERSION: &str = env!("CARGO_PKG_VERSION");
const NEWS: &str = include_str!("../../NEWS.md");

/// The parts of `news` about versions after `seen`, or only the newest part when `seen` is not
/// known or has nothing after it.
fn news_since(news: &str, seen: &str) -> String {
    let parts: Vec<&str> = news.split("## ").filter(|p| !p.trim().is_empty()).collect();
    let after = parts
        .iter()
        .take_while(|part| update::newer(part.lines().next().unwrap_or("").trim(), seen))
        .count();
    let text: Vec<String> = parts[..after.max(1).min(parts.len())]
        .iter()
        .map(|part| format!("## {part}"))
        .collect();
    text.concat()
}

/// Draws the little Markdown the news is written in: headings, points and **bold**.
fn markdown(ui: &mut egui::Ui, text: &str) {
    let body = egui::FontId::proportional(style::size::BODY);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("**Full Changelog**") {
            continue;
        }
        if line.starts_with('#') {
            let title = line.trim_start_matches('#').trim();
            ui.add_space(6.0);
            ui.label(RichText::new(title).size(style::size::NAME).strong());
            continue;
        }
        let point = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        let mut job = LayoutJob::default();
        for (i, piece) in point.unwrap_or(line).split("**").enumerate() {
            let color = match i % 2 {
                0 => style::cream_dim(),
                _ => style::cream(),
            };
            let format = egui::TextFormat::simple(body.clone(), color);
            job.append(&piece.replace('`', ""), 0.0, format);
        }
        ui.horizontal_top(|ui| {
            if point.is_some() {
                ui.label(RichText::new("•").size(style::size::BODY));
            }
            ui.add(egui::Label::new(job).wrap());
        });
        ui.add_space(3.0);
    }
}

pub(super) struct Updates {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub(super) checking: bool,
    installing: bool,
    installed: bool,
    /// What the last check or install came to, for Settings and the notice.
    pub(super) status: String,
    available: Option<Release>,
    /// The notice was put away; the next check brings it back.
    dismissed: bool,
    /// This is the first start of a new version, and the version before it (if known).
    fresh: Option<String>,
    /// The text of the What's New window, while it is open.
    news: Option<String>,
}

impl Updates {
    pub(super) fn show_news(&mut self) {
        self.news = Some(news_since(NEWS, VERSION));
    }
}

impl Default for Updates {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            checking: false,
            installing: false,
            installed: false,
            status: String::new(),
            available: None,
            dismissed: false,
            fresh: None,
            news: None,
        }
    }
}

impl Skratch {
    pub(super) fn check_for_updates(&mut self) {
        let updates = &mut self.updates;
        if updates.checking || updates.installing || updates.installed {
            return;
        }
        updates.checking = true;
        updates.dismissed = false;
        updates.status = "Checking...".into();
        update::check(updates.tx.clone(), self.wake.clone());
    }

    /// On start: whether this version is new to the user. A first start ever is not an update.
    pub(super) fn start_news(&mut self) {
        let seen = std::mem::take(&mut self.state.news_seen);
        let updated = self.state.setup_done && (seen.is_empty() || update::newer(VERSION, &seen));
        if updated && !self.state.news_off {
            // kept as it was until the card is answered, so closing Skratch does not lose it
            self.state.news_seen.clone_from(&seen);
            self.updates.fresh = Some(seen);
        } else {
            self.state.news_seen = VERSION.into();
        }
    }

    /// The What's New window, while it is open.
    pub(super) fn news_window(&mut self, ctx: &egui::Context) {
        let Some(text) = &self.updates.news else {
            return;
        };
        let mut open = true;
        let area = ctx.content_rect();
        egui::Window::new("What's New")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_pos(area.center() - egui::vec2(230.0, 220.0))
            .show(ctx, |ui| {
                ui.set_width(460.0_f32.min(area.width() - 60.0));
                style::scroll()
                    .max_height((area.height() - 220.0).clamp(120.0, 460.0))
                    .show(ui, |ui| markdown(ui, text));
            });
        if !open {
            self.updates.news = None;
        }
    }

    /// The card on the first start of a new version. The update notice goes first.
    fn news_notice(&mut self, ctx: &egui::Context) {
        let Some(seen) = &self.updates.fresh else {
            return;
        };
        let (mut show, mut close) = (false, false);
        corner_card(ctx, |ui| {
            let title = format!("Skratch is now {VERSION}");
            ui.label(RichText::new(title).strong().color(style::cream()));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                show = ui.button("What's New").clicked();
                close = ui.button("Close").clicked();
            });
        });
        if show {
            self.updates.news = Some(news_since(NEWS, seen));
        }
        if show || close {
            self.updates.fresh = None;
            self.state.news_seen = VERSION.into();
        }
    }

    pub(super) fn poll_updates(&mut self) {
        let updates = &mut self.updates;
        while let Ok(msg) = updates.rx.try_recv() {
            match msg {
                Msg::Available(release) => {
                    updates.checking = false;
                    updates.status = format!("Skratch {} is out.", release.version);
                    updates.available = Some(release);
                }
                Msg::UpToDate => {
                    updates.checking = false;
                    updates.status = format!(
                        "Skratch {} is the newest version.",
                        env!("CARGO_PKG_VERSION")
                    );
                }
                Msg::CheckFailed(error) => {
                    updates.checking = false;
                    updates.status = format!("Could not check: {error}");
                }
                Msg::Log(line) => updates.status = line,
                Msg::Installed => {
                    updates.installing = false;
                    updates.installed = true;
                    updates.status = "Installed. It starts when you close this one.".into();
                }
                Msg::Failed(error) => {
                    updates.installing = false;
                    updates.status = format!("The update failed: {error}");
                }
            }
        }
    }

    fn install_update(&mut self) {
        let updates = &mut self.updates;
        let (Some(release), Some(target)) = (updates.available.clone(), update::target()) else {
            return;
        };
        updates.installing = true;
        updates.status = "Starting the download...".into();
        update::install(release, target, updates.tx.clone(), self.wake.clone());
    }

    /// A small card in the bottom corner, above the player bar, while a newer version waits.
    pub(super) fn update_notice(&mut self, ctx: &egui::Context) {
        let updates = &self.updates;
        let Some(release) = updates.available.as_ref().filter(|_| !updates.dismissed) else {
            self.news_notice(ctx);
            return;
        };
        let title = if updates.installed {
            format!("Skratch {} is ready", release.version)
        } else {
            format!("Skratch {} is out", release.version)
        };
        let page = release.page.clone();
        let (installing, installed) = (updates.installing, updates.installed);
        // a check's own line says nothing the title does not
        let status = (installing || installed || updates.status.starts_with("The update failed"))
            .then(|| updates.status.clone());
        let news = (!release.notes.trim().is_empty())
            .then(|| format!("## {}\n{}", release.version, release.notes));
        let (mut install, mut later, mut restart, mut show) = (false, false, false, false);
        corner_card(ctx, |ui| {
            ui.label(RichText::new(title).strong().color(style::cream()));
            if let Some(status) = &status {
                ui.add(
                    egui::Label::new(
                        RichText::new(status)
                            .size(style::size::SMALL)
                            .color(style::cream_dim()),
                    )
                    .wrap(),
                );
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if installed {
                    restart = ui.button("Restart now").clicked();
                } else if update::target().is_some() {
                    install = ui
                        .add_enabled(!installing, egui::Button::new("Install"))
                        .clicked();
                } else {
                    // run from a build folder: nothing to swap, so point at the download
                    ui.hyperlink_to("Release page", &page);
                }
                show = news.is_some() && ui.button("What's New").clicked();
                later = ui.button("Later").clicked();
            });
        });
        if show {
            self.updates.news = news;
        }
        if install {
            self.install_update();
        }
        if later {
            self.updates.dismissed = true;
        }
        if restart {
            // `main` starts the new copy once this one has closed and saved
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// A small card in the bottom corner, above the player bar.
fn corner_card(ctx: &egui::Context, add: impl FnOnce(&mut egui::Ui)) {
    egui::Area::new(egui::Id::new("update-notice"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -156.0))
        .show(ctx, |ui| {
            Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(300.0);
                add(ui);
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_news_covers_every_version_since_the_last_one_seen() {
        let news = "## 0.6.0\n- c\n\n## 0.5.0\n- b\n\n## 0.4.0\n- a\n";
        assert_eq!(
            news_since(news, "0.4.0"),
            "## 0.6.0\n- c\n\n## 0.5.0\n- b\n\n"
        );
        // not known, or already the newest: the newest part alone
        assert_eq!(news_since(news, ""), "## 0.6.0\n- c\n\n");
        assert_eq!(news_since(news, "0.6.0"), "## 0.6.0\n- c\n\n");
    }

    #[test]
    fn this_version_has_its_news_written() {
        assert!(
            NEWS.starts_with(&format!("## {VERSION}\n")),
            "add it to NEWS.md"
        );
    }
}
