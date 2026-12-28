//! "Export Video..." in the Animate Cover window: the song, or a part of it, as an MP4 with the
//! animated cover. The frames are drawn here, some at the start of every frame of the app, and
//! `skratch::export` writes them.
use super::motion_gl::Offscreen;
use crate::style;
use eframe::egui::{self, RichText, vec2};
use skratch::{
    analysis,
    export::{self, FPS, Job, Shape, Writer},
    model::Track,
    motion::Motion,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

/// How long a frame of the app may go on drawing the video's.
const TURN: Duration = Duration::from_millis(9);
/// The shortest part of a song.
const SHORTEST: f64 = 1.0;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Found out before the first frame: the encoder, and the bass at every frame.
type Prepared = Result<(&'static [&'static str], Vec<f32>), String>;

/// The recipe with its filters made into masks, and the cover it goes on.
pub(super) type Picture = (Motion, Arc<egui::ColorImage>);

enum Stage {
    Idle,
    /// The file is being chosen.
    Asking(Receiver<Option<PathBuf>>, Picture),
    Preparing(Receiver<Prepared>, PathBuf, Picture),
    Drawing(Box<Drawing>),
}

struct Drawing {
    writer: Writer,
    offscreen: Offscreen,
    picture: Picture,
    beats: Vec<f32>,
    at: usize,
    out: PathBuf,
}

pub(super) struct Export {
    track: Track,
    /// The settings are up.
    open: bool,
    shape: Shape,
    /// Only a part of the song: from where, and how long.
    part: bool,
    start: f64,
    len: f64,
    stage: Stage,
    /// What came of the last one, and the video if there is one.
    result: Option<(String, Option<PathBuf>)>,
}

/// Seconds as minutes, for a slider.
fn clock(ui: &mut egui::Ui, value: &mut f64, range: std::ops::RangeInclusive<f64>, label: &str) {
    ui.add(
        egui::Slider::new(value, range)
            .step_by(0.5)
            .custom_formatter(|v, _| {
                let half = if v.fract() >= 0.5 { ".5" } else { "" };
                format!("{}{half}", super::time(v))
            })
            .custom_parser(|text| {
                text.trim().split(':').try_fold(0.0, |sum, part| {
                    part.trim().parse::<f64>().ok().map(|v| sum * 60.0 + v)
                })
            })
            .text(label),
    );
}

impl Export {
    pub(super) fn new(track: Track) -> Self {
        Self {
            track,
            open: false,
            shape: Shape::default(),
            part: false,
            start: 0.0,
            len: 15.0,
            stage: Stage::Idle,
            result: None,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// A video is being made, which closing the window would stop.
    pub(super) fn running(&self) -> bool {
        matches!(self.stage, Stage::Preparing(..) | Stage::Drawing(_))
    }

    pub(super) fn stop(&mut self) {
        self.stage = Stage::Idle;
    }

    pub(super) fn song(&self) -> &Path {
        &self.track.path
    }

    /// From where, and how many frames.
    fn span(&self) -> (f64, u32) {
        let whole = self.track.duration.max(SHORTEST);
        let (start, len) = if self.part {
            let start = self.start.clamp(0.0, whole - SHORTEST);
            (start, self.len.clamp(SHORTEST, whole - start))
        } else {
            (0.0, whole)
        };
        (start, (len * f64::from(FPS)).round() as u32)
    }

    /// The button that opens the settings.
    pub(super) fn button(&mut self, ui: &mut egui::Ui, can: bool) {
        let idle = matches!(self.stage, Stage::Idle);
        let known = self.track.duration > 0.0;
        if ui
            .add_enabled(can && idle && known, egui::Button::new("Export Video..."))
            .on_hover_text("Makes an MP4 of this cover with the song")
            .on_disabled_hover_text(if !idle {
                "A video is being made"
            } else if known {
                "Add an effect first"
            } else {
                "The length of this song is not known"
            })
            .clicked()
        {
            self.open = true;
            self.result = None;
        }
    }

    /// The settings. `now` is where the song is, when it is the one playing.
    pub(super) fn settings(
        &mut self,
        ctx: &egui::Context,
        now: Option<f64>,
        wake: &Wake,
        picture: impl FnOnce() -> Option<Picture>,
    ) {
        if !self.open {
            return;
        }
        let whole = self.track.duration.max(SHORTEST);
        let modal = egui::Modal::new(egui::Id::new("export-video"))
            .frame(egui::Frame::popup(&ctx.style()).inner_margin(18.0))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(
                    RichText::new("Export Video")
                        .size(style::size::SUBHEAD)
                        .strong(),
                );
                ui.add_space(6.0);
                egui::Grid::new("export-grid")
                    .num_columns(2)
                    .spacing(vec2(14.0, 8.0))
                    .show(ui, |ui| {
                        ui.label("Shape");
                        ui.horizontal(|ui| {
                            for shape in Shape::ALL {
                                ui.selectable_value(&mut self.shape, shape, shape.name());
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        let (w, h) = self.shape.size();
                        let text = match self.shape {
                            Shape::Square => format!("{w} x {h}, only the cover"),
                            _ => format!("{w} x {h}, the cover over a blurred one"),
                        };
                        ui.label(RichText::new(text).color(style::cream_dim()));
                        ui.end_row();
                        ui.label("Length");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.part, false, "Whole Song");
                            ui.selectable_value(&mut self.part, true, "A Part");
                        });
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.spacing_mut().slider_width = 220.0;
                ui.add_enabled_ui(self.part, |ui| {
                    clock(ui, &mut self.start, 0.0..=whole - SHORTEST, "Start");
                    clock(
                        ui,
                        &mut self.len,
                        SHORTEST..=(whole - self.start).max(SHORTEST),
                        "Length",
                    );
                    if let Some(now) = now
                        && ui
                            .button("Start Where The Song Is Now")
                            .on_hover_text(super::time(now))
                            .clicked()
                    {
                        self.start = now.clamp(0.0, whole - SHORTEST);
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Export...").clicked() {
                        Some(true)
                    } else {
                        ui.button("Cancel").clicked().then_some(false)
                    }
                })
                .inner
            });
        let answer = modal.inner.or(modal.should_close().then_some(false));
        self.open = answer.is_none();
        if answer == Some(true) {
            match picture() {
                Some(picture) => self.stage = Stage::Asking(self.ask_file(wake.clone()), picture),
                None => self.result = Some(("The cover could not be read.".to_owned(), None)),
            }
        }
    }

    fn ask_file(&self, wake: Wake) -> Receiver<Option<PathBuf>> {
        let (tx, rx) = mpsc::channel();
        let track = &self.track;
        let name = match track.artist.trim() {
            "" => track.title.clone(),
            artist => format!("{artist} - {}", track.title),
        };
        let name = super::m3u::file_name(&name);
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Export video")
                .add_filter("MP4 video", &["mp4"])
                .set_file_name(format!("{name}.mp4"))
                .save_file();
            let _ = tx.send(file);
            wake();
        });
        rx
    }

    /// At the start of every frame: goes on with the video.
    pub(super) fn step(&mut self, ctx: &egui::Context, frame: &eframe::Frame, wake: &Wake) {
        self.stage = match std::mem::replace(&mut self.stage, Stage::Idle) {
            Stage::Idle => return,
            Stage::Asking(rx, picture) => match rx.try_recv() {
                Err(TryRecvError::Empty) => Stage::Asking(rx, picture),
                Ok(Some(mut out)) => {
                    if out
                        .extension()
                        .is_none_or(|e| !e.eq_ignore_ascii_case("mp4"))
                    {
                        out.as_mut_os_string().push(".mp4");
                    }
                    Stage::Preparing(self.prepare(wake.clone()), out, picture)
                }
                _ => Stage::Idle,
            },
            Stage::Preparing(rx, out, picture) => match rx.try_recv() {
                Err(TryRecvError::Empty) => Stage::Preparing(rx, out, picture),
                Ok(Ok((encoder, beats))) => match Offscreen::new(frame) {
                    Ok(offscreen) => {
                        ctx.request_repaint();
                        let track = &self.track;
                        let job = Job {
                            song: track.path.clone(),
                            title: track.title.clone(),
                            artist: track.artist.clone(),
                            start: self.span().0,
                            frames: beats.len() as u32,
                            shape: self.shape,
                            out: out.clone(),
                        };
                        Stage::Drawing(Box::new(Drawing {
                            writer: Writer::start(job, encoder, wake.clone()),
                            offscreen,
                            picture,
                            beats,
                            at: 0,
                            out,
                        }))
                    }
                    Err(e) => self.failed(&e),
                },
                Ok(Err(e)) => self.failed(&e),
                Err(TryRecvError::Disconnected) => self.failed("it could not be started"),
            },
            Stage::Drawing(mut drawing) => match drawing.writer.done() {
                Some(Ok(())) => {
                    let name = drawing.out.file_name().unwrap_or_default();
                    let text = format!("Saved {}", name.to_string_lossy());
                    self.result = Some((text, Some(drawing.out.clone())));
                    Stage::Idle
                }
                Some(Err(e)) => self.failed(&format!("{e:#}")),
                None => {
                    drawing.turn(ctx, self.shape.cover());
                    Stage::Drawing(drawing)
                }
            },
        };
    }

    fn failed(&mut self, why: &str) -> Stage {
        self.result = Some((format!("Could not export the video: {why}"), None));
        Stage::Idle
    }

    fn prepare(&self, wake: Wake) -> Receiver<Prepared> {
        let (tx, rx) = mpsc::channel();
        let (path, (start, count)) = (self.track.path.clone(), self.span());
        std::thread::spawn(move || {
            let _ = tx.send(
                export::encoder()
                    .map(|encoder| {
                        // a song that can't be decoded here has no bass in the app either
                        let bass = analysis::analyse(&path).map(|a| a.bass);
                        let bass = bass.unwrap_or_default();
                        (encoder, analysis::beats(&bass, start, FPS, count))
                    })
                    .map_err(|e| format!("{e:#}")),
            );
            wake();
        });
        rx
    }

    /// A row on how it goes, or how it went.
    pub(super) fn row(&mut self, ui: &mut egui::Ui) {
        let share = match &self.stage {
            Stage::Idle => None,
            Stage::Asking(..) => return,
            Stage::Preparing(..) => Some(0.0),
            Stage::Drawing(d) => Some(d.at as f32 / d.beats.len().max(1) as f32),
        };
        if let Some(share) = share {
            ui.horizontal(|ui| {
                ui.label("Exporting");
                let width = (ui.available_width() - 70.0).max(80.0);
                ui.add(
                    egui::ProgressBar::new(share)
                        .desired_width(width)
                        .show_percentage(),
                );
                if ui.button("Stop").clicked() {
                    self.stop();
                }
            });
            return;
        }
        let Some((text, file)) = &self.result else {
            return;
        };
        ui.horizontal(|ui| {
            let folder = file.as_deref().and_then(Path::parent);
            if let Some(folder) = folder
                && ui.button("Open Folder").clicked()
            {
                style::open_external(folder.as_os_str());
            }
            let text = RichText::new(text);
            ui.add(
                egui::Label::new(if file.is_some() {
                    text
                } else {
                    text.color(style::danger())
                })
                .truncate(),
            );
        });
    }
}

impl Drawing {
    /// Draws as many frames as there is time and room for.
    fn turn(&mut self, ctx: &egui::Context, side: u32) {
        let from = Instant::now();
        while let Some(&beat) = self.beats.get(self.at) {
            let Some(mut buffer) = (from.elapsed() < TURN)
                .then(|| self.writer.buffer())
                .flatten()
            else {
                break;
            };
            let time = self.at as f64 / f64::from(FPS);
            let (motion, cover) = &self.picture;
            self.offscreen
                .render(cover, motion, side, time, beat, &mut buffer);
            self.writer.push(buffer);
            self.at += 1;
        }
        if self.at >= self.beats.len() {
            // the writer wakes the window when the file is finished
            self.writer.end();
        } else {
            ctx.request_repaint_after(Duration::from_millis(3));
        }
    }
}
