//! The welcome / setup page: music folder, mpv and the optional download tools.
use super::settings::{card, divider, row};
use super::{Skratch, View};
use crate::{state::SettingsPage, style};
use eframe::egui::{self, Color32, CornerRadius, RichText};
use skratch::tools::{self, Found, Msg, Status, Step};
use std::sync::mpsc;

const BAD: Color32 = Color32::from_rgb(230, 100, 90);

pub struct Setup {
    downloads: bool,
}

impl Setup {
    pub fn new(downloads: bool) -> Self {
        Self { downloads }
    }
}

/// The one install or update that may run at a time, for the welcome page and the Tools page.
#[derive(Default)]
pub struct ToolJob {
    job: Option<mpsc::Receiver<Msg>>,
    /// Close the welcome page once the job ends without errors.
    then_close: bool,
    log: String,
    errors: Vec<String>,
    /// What the last job got done, kept on the Tools page until the next one starts.
    done: Vec<String>,
    /// A look at what is installed and what GitHub has, running in the background.
    check: Option<mpsc::Receiver<tools::Versions>>,
    /// The last look, until Skratch is closed.
    versions: Option<tools::Versions>,
}

fn step_name(step: Step) -> &'static str {
    match step {
        Step::Mpv => "mpv",
        Step::YtDlp | Step::UpdateYtDlp => "yt-dlp",
        Step::Ffmpeg => "ffmpeg",
        Step::SpotDl => "spotDL",
    }
}

fn missing_downloads(tools: &Status) -> Vec<Step> {
    let mut steps = Vec::new();
    if tools.yt_dlp.is_none() {
        steps.push(Step::YtDlp);
    }
    if !tools.ffmpeg {
        steps.push(Step::Ffmpeg);
    }
    steps
}

/// The sentence about versions after a check: what is installed, and whether there is a newer one.
fn version_note(found: Option<&Found>, ours: bool) -> String {
    let Some(found) = found else {
        return String::new();
    };
    let (Some(installed), Some(latest)) = (&found.installed, &found.latest) else {
        return match (&found.installed, &found.latest) {
            (Some(installed), None) => {
                format!(" Version {installed}; could not reach GitHub to compare it.")
            }
            (None, Some(latest)) => format!(" The newest version is {latest}."),
            _ => String::new(),
        };
    };
    if found.update_available() {
        let how = if ours {
            ""
        } else {
            " Yours came with your system, so update it there."
        };
        format!(" Version {installed}; {latest} is out.{how}")
    } else {
        format!(" Version {installed}, the newest.")
    }
}

fn ticked(ui: &mut egui::Ui, text: &str) {
    ui.add_enabled_ui(false, |ui| style::checkbox(ui, &mut true, text));
}

fn row_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(12.0);
    ui.separator();
    ui.label(
        RichText::new(text)
            .size(16.0)
            .strong()
            .color(style::cream()),
    );
    ui.add_space(2.0);
}

impl Skratch {
    pub(super) fn open_setup(&mut self, downloads: bool) {
        self.refresh_tools();
        self.setup = Some(Setup::new(downloads));
    }

    pub(super) fn refresh_tools(&mut self) {
        self.tools = tools::detect(&self.data_dir);
        if let Some(program) = self.tools.yt_dlp.clone() {
            self.downloader
                .set_tools(program, self.tools.ffmpeg_dir.clone());
        }
        self.downloader.set_spotdl(
            self.tools
                .spotdl
                .clone()
                .filter(|_| self.tools.ffmpeg)
                .map(|program| (program, tools::ffmpeg_tool("ffmpeg"))),
        );
    }

    fn close_setup(&mut self) {
        self.setup = None;
        self.state.setup_done = true;
        self.save();
    }

    fn start_job(&mut self, steps: Vec<Step>, then_close: bool) {
        let (tx, rx) = mpsc::channel();
        let job = &mut self.tool_job;
        job.job = Some(rx);
        job.then_close = then_close;
        job.log = "Starting...".into();
        job.errors.clear();
        job.done.clear();
        tools::run(self.data_dir.clone(), steps, tx, self.wake.clone());
    }

    /// Shows the Tools page of Settings, where everything Skratch can fetch is in one place.
    pub(super) fn open_tools(&mut self) {
        self.refresh_tools();
        self.state.settings_page = SettingsPage::Tools;
        if self.view != View::Settings {
            self.show_view(View::Settings);
        }
        self.save();
    }

    fn start_check(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.tool_job.check = Some(rx);
        let (status, wake) = (self.tools.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(tools::check_versions(&status));
            wake();
        });
    }

    pub(super) fn poll_setup(&mut self) {
        if let Some(rx) = self.tool_job.check.as_ref() {
            match rx.try_recv() {
                Ok(found) => {
                    self.tool_job.versions = Some(found);
                    self.tool_job.check = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.tool_job.check = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let setup = &mut self.tool_job;
        let Some(rx) = setup.job.as_ref() else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(Msg::Log(line)) => setup.log = line,
                Ok(Msg::Done(step)) => {
                    let name = step_name(step);
                    setup.done.push(match step {
                        Step::UpdateYtDlp => format!("{name} is now the newest version."),
                        Step::SpotDl if self.tools.spotdl_managed => {
                            format!("{name} is now the newest version.")
                        }
                        _ => format!("{name} is installed."),
                    });
                }
                Ok(Msg::Failed(step, error)) => {
                    setup.errors.push(format!("{}: {error}", step_name(step)))
                }
                Ok(Msg::Finished) | Err(mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if !finished {
            return;
        }
        setup.job = None;
        let close = setup.then_close && setup.errors.is_empty() && self.setup.is_some();
        self.refresh_tools();
        if self.tool_job.versions.is_some() {
            self.start_check(); // an update changes what is installed
        }
        if close {
            self.close_setup();
        }
    }

    pub(super) fn setup_window(&mut self, ctx: &egui::Context) {
        if self.setup.is_none() {
            return;
        }
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("setup-dim"),
        ))
        .rect_filled(
            ctx.content_rect(),
            CornerRadius::same(style::theme().shape.card_radius),
            Color32::from_black_alpha(170),
        );
        egui::Window::new("setup")
            .order(egui::Order::Foreground)
            .frame(egui::Frame::window(&ctx.style()).inner_margin(egui::Margin::same(22)))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .fixed_size([540.0, 0.0])
            .show(ctx, |ui| self.setup_contents(ui));
    }

    fn setup_contents(&mut self, ui: &mut egui::Ui) {
        let busy = self.tool_job.job.is_some();
        ui.add_space(4.0);
        ui.label(
            RichText::new("Welcome to Skratch")
                .size(26.0)
                .strong()
                .color(style::cream()),
        );
        ui.label(
            RichText::new(
                "Let's get everything ready. Anything already on your computer is ticked.",
            )
            .weak(),
        );

        row_title(ui, "Music folder");
        if let Some(first) = self.sources.first() {
            let name = first
                .file_name()
                .unwrap_or(first.as_os_str())
                .to_string_lossy();
            let more = self.sources.len() - 1;
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            ticked(ui, &format!("Using {name}{more}"));
        } else {
            ui.label("Where your music lives. Skratch never moves or copies it.");
            if ui
                .add_enabled(
                    self.folder_rx.is_none(),
                    egui::Button::new("Choose folder..."),
                )
                .clicked()
            {
                self.pick_folder();
            }
        }

        row_title(ui, "mpv (plays your music)");
        if self.tools.mpv {
            ticked(ui, "Already installed");
        } else {
            ui.label("Skratch plays audio through mpv, and it isn't installed yet.");
            let line = tools::mpv_shell_line();
            ui.horizontal(|ui| {
                let can = tools::can_install_mpv() && !busy;
                if ui
                    .add_enabled(can, egui::Button::new("Install mpv"))
                    .on_hover_text(if cfg!(windows) {
                        "Downloads mpv into Skratch's own folder. Nothing else on your PC changes."
                    } else {
                        "Your system asks for your password. Skratch never sees it."
                    })
                    .clicked()
                {
                    self.start_job(vec![Step::Mpv], false);
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Check again"))
                    .clicked()
                {
                    self.refresh_tools();
                }
            });
            match line {
                Some(line) => {
                    ui.label(
                        RichText::new("Or run this in a terminal, then press Check again:")
                            .small()
                            .weak(),
                    );
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&line).monospace());
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(line.clone());
                        }
                    });
                }
                None if cfg!(windows) => {}
                None => {
                    ui.label(
                        RichText::new("Install mpv with your distribution's package manager, then press Check again.")
                            .small()
                            .weak(),
                    );
                }
            }
        }

        row_title(ui, "Downloads (optional)");
        let steps = missing_downloads(&self.tools);
        if steps.is_empty() {
            ticked(ui, "Already installed");
            if self.tools.yt_dlp_managed
                && ui
                    .add_enabled(!busy, egui::Button::new("Update yt-dlp"))
                    .on_hover_text("Sites change often; an old yt-dlp stops working.")
                    .clicked()
            {
                self.start_job(vec![Step::UpdateYtDlp], false);
            }
        } else if let Some(setup) = self.setup.as_mut() {
            ui.add_enabled_ui(!busy, |ui| {
                style::checkbox(ui, &mut setup.downloads, "Let me download music from links")
            });
            ui.label(RichText::new("Fetches what is missing:").small().weak());
            if steps.contains(&Step::YtDlp) {
                ui.label(RichText::new("   yt-dlp, grabs the audio. About 40 MB.").small());
            }
            if steps.contains(&Step::Ffmpeg) {
                ui.label(
                    RichText::new("   ffmpeg, converts audio, adds tags and cover art, and shows the picture of video files. About 70 MB to download, 220 MB once unpacked.")
                        .small(),
                );
            }
            ui.label(
                RichText::new("From the official releases, checked against their checksums, and kept in Skratch's own folder. Nothing is installed system-wide. You can also do this later from the Downloads tab.")
                    .small()
                    .weak(),
            );
        }

        row_title(ui, "Spotify links (optional)");
        if self.tools.spotdl.is_some() {
            ticked(ui, "Already installed");
            if self.tools.spotdl_managed
                && ui
                    .add_enabled(!busy, egui::Button::new("Update spotDL"))
                    .on_hover_text("Spotify and YouTube change often; an old spotDL stops working.")
                    .clicked()
            {
                self.start_job(vec![Step::SpotDl], false);
            }
        } else {
            ui.label(
                RichText::new("spotDL lets you paste a Spotify song, album or playlist link. It cannot copy Spotify's own audio, so it finds each song on YouTube and saves that with Spotify's title, artist and cover. About 80 MB, from the official release, checked against its checksum. Needs the downloads above (ffmpeg).")
                    .small()
                    .weak(),
            );
            if ui
                .add_enabled(!busy, egui::Button::new("Get spotDL"))
                .clicked()
            {
                self.start_job(vec![Step::SpotDl], false);
            }
        }

        let Some(setup) = self.setup.as_ref() else {
            return;
        };
        let (log, errors) = (self.tool_job.log.clone(), self.tool_job.errors.clone());
        let install = setup.downloads && !steps.is_empty();
        ui.add_space(10.0);
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(log);
            });
        }
        for error in &errors {
            ui.colored_label(BAD, error);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let label = if install {
                "Install and get started"
            } else {
                "Get started"
            };
            if ui
                .add_enabled(!busy, egui::Button::new(RichText::new(label).strong()))
                .clicked()
            {
                if install {
                    self.start_job(steps, true);
                } else {
                    self.close_setup();
                }
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Skip for now"))
                .clicked()
            {
                self.close_setup();
            }
        });
    }

    /// Settings > Tools & downloads: everything Skratch can fetch, with what is installed.
    pub(super) fn tools_settings(&mut self, ui: &mut egui::Ui) {
        let busy = self.tool_job.job.is_some();
        let tools = self.tools.clone();
        let mut job: Option<Vec<Step>> = None;
        let mut check = false;
        let mut look = false;
        let versions = self.tool_job.versions.clone();
        let checking = self.tool_job.check.is_some();
        card(ui, "Tools", |ui| {
            let state = |on: bool| if on { "Installed. " } else { "Not installed. " };
            let mut mpv = format!(
                "{}Plays your music; Skratch cannot play anything without it.",
                state(tools.mpv)
            );
            if !tools.mpv {
                match tools::mpv_shell_line() {
                    Some(line) => mpv.push_str(&format!(
                        " Or run \"{line}\" in a terminal, then press Check again."
                    )),
                    None if !cfg!(windows) => mpv.push_str(
                        " Install it with your distribution's package manager, then press Check again.",
                    ),
                    None => {}
                }
            }
            row(ui, true, "mpv", &mpv, |ui| {
                if tools.mpv {
                    return;
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Check again"))
                    .clicked()
                {
                    check = true;
                }
                if ui
                    .add_enabled(
                        tools::can_install_mpv() && !busy,
                        egui::Button::new("Install mpv"),
                    )
                    .on_hover_text(if cfg!(windows) {
                        "Downloads mpv into Skratch's own folder. Nothing else on your PC changes."
                    } else {
                        "Your system asks for your password. Skratch never sees it."
                    })
                    .clicked()
                {
                    job = Some(vec![Step::Mpv]);
                }
            });
            divider(ui);
            let have = tools.yt_dlp.is_some();
            let found = versions.as_ref().map(|v| v.yt_dlp.clone());
            row(
                ui,
                true,
                "yt-dlp",
                &format!(
                    "{}Grabs the audio and video from links. About 40 MB.{}",
                    state(have),
                    version_note(found.as_ref(), tools.yt_dlp_managed)
                ),
                |ui| {
                    let (text, step) =
                        match (have, found.as_ref().is_some_and(Found::update_available)) {
                            (false, _) => ("Get yt-dlp", Step::YtDlp),
                            (true, true) if tools.yt_dlp_managed => ("Update", Step::UpdateYtDlp),
                            _ => return, // one from your system is left to your system
                        };
                    if ui.add_enabled(!busy, egui::Button::new(text)).clicked() {
                        job = Some(vec![step]);
                    }
                },
            );
            divider(ui);
            row(
                ui,
                true,
                "ffmpeg",
                &format!(
                    "{}Converts audio, adds tags and cover art, and shows the picture of video files. About 70 MB to download, 220 MB once unpacked.",
                    state(tools.ffmpeg)
                ),
                |ui| {
                    if !tools.ffmpeg
                        && ui
                            .add_enabled(!busy, egui::Button::new("Get ffmpeg"))
                            .clicked()
                    {
                        job = Some(vec![Step::Ffmpeg]);
                    }
                },
            );
            divider(ui);
            let have = tools.spotdl.is_some();
            let found = versions.as_ref().map(|v| v.spotdl.clone());
            row(
                ui,
                true,
                "spotDL",
                &format!(
                    "{}Lets you paste a Spotify song, album or playlist link. It cannot copy Spotify's own audio, so it finds each song on YouTube and saves that with Spotify's title, artist and cover. About 80 MB; needs ffmpeg.{}",
                    state(have),
                    version_note(found.as_ref(), tools.spotdl_managed)
                ),
                |ui| {
                    let (text, step) =
                        match (have, found.as_ref().is_some_and(Found::update_available)) {
                            (false, _) => ("Get spotDL", Step::SpotDl),
                            (true, true) if tools.spotdl_managed => ("Update", Step::SpotDl),
                            _ => return,
                        };
                    if ui.add_enabled(!busy, egui::Button::new(text)).clicked() {
                        job = Some(vec![step]);
                    }
                },
            );
            divider(ui);
            row(
                ui,
                true,
                "Check for updates",
                "Looks up the newest yt-dlp and spotDL on GitHub and compares them with yours. Nothing goes online until you press this.",
                |ui| {
                    if ui
                        .add_enabled(
                            !busy && !checking,
                            egui::Button::new(if checking { "Checking..." } else { "Check now" }),
                        )
                        .clicked()
                    {
                        look = true;
                    }
                },
            );
            ui.add_space(4.0);
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(&self.tool_job.log);
                });
            }
            if !busy {
                for line in &self.tool_job.done {
                    ui.label(RichText::new(line).color(style::accent()));
                }
            }
            for error in &self.tool_job.errors {
                ui.colored_label(BAD, error);
            }
            ui.add_space(8.0);
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new("Downloaded from the official releases, checked against their checksums, and kept in Skratch's own folder. Nothing is installed system-wide.")
                .small()
                .color(style::cream_dim()),
        );
        if check {
            self.refresh_tools();
        }
        if look {
            self.start_check();
        }
        if let Some(steps) = job {
            self.start_job(steps, false);
        }
    }
}
