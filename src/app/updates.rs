//! Skratch's own updates: the check on start and from Settings, and the small notice that offers
//! a newer version (the work itself is in `skratch::update`).
use super::Skratch;
use crate::style;
use eframe::egui::{self, Frame, RichText};
use skratch::update::{self, Msg, Release};
use std::sync::mpsc::{self, Receiver, Sender};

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
        let (mut install, mut later, mut restart) = (false, false, false);
        egui::Area::new(egui::Id::new("update-notice"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -156.0))
            .show(ctx, |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(300.0);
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
                        later = ui.button("Later").clicked();
                    });
                });
            });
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
