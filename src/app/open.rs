//! Songs opened from outside: dropped on the window, named on the command line, handed over by a
//! second launch, or asked for by the desktop. They all end in `open_args`.
//!
//! A song the library has plays as itself. Any other plays as a temporary track: its tags are
//! read, it gets a negative id (`-1` is the first), and it lives here, never in `Skratch::tracks`
//! or the database. A negative id found in a library-only place does nothing: the lookups by id
//! (`by_id`) miss it, `Command::without_temporary` strips it from what the library worker gets,
//! playlists skip it, and `save_kept` keeps it out of the saved queue.
use super::{Skratch, style};
use crate::state::Source;
use eframe::egui::{self, Align2, Color32, CornerRadius, RichText};
use skratch::{
    model::Track,
    open::{self, Inbox, Song},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

/// The songs that were read, and whether they only go on the queue.
type Loaded = (Vec<Song>, bool);

pub(super) struct Open {
    /// Holds the lock that makes this the copy that hands are handed over to.
    _inbox: Inbox,
    /// What other launches sent; only the copy that holds the lock has it.
    rx: Option<mpsc::Receiver<Vec<String>>>,
    /// The songs outside the library, so that id `-n` is `temps[n - 1]`.
    pub(super) temps: Vec<Track>,
    art_dir: PathBuf,
    /// Songs read on another thread (a folder takes a while).
    loaded: (mpsc::Sender<Loaded>, mpsc::Receiver<Loaded>),
    /// What was asked for before the library's songs were known. Opened then, a song the library
    /// has would play as a temporary one, so it waits here for the first list of them.
    early: Option<Vec<String>>,
    /// Folders waiting for "Add To Library / Play Songs / Cancel".
    folders: Vec<PathBuf>,
}

impl Open {
    pub(super) fn new(
        inbox: Inbox,
        data_dir: &Path,
        wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let rx = inbox.watch(wake);
        // what an earlier run left; only the copy that listens may clear it
        if rx.is_some() {
            let _ = std::fs::remove_dir_all(data_dir.join("open-art"));
        }
        Self {
            _inbox: inbox,
            rx,
            temps: Vec::new(),
            art_dir: data_dir
                .join("open-art")
                .join(std::process::id().to_string()),
            loaded: mpsc::channel(),
            early: Some(Vec::new()),
            folders: Vec::new(),
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.art_dir);
    }
}

/// The track a list row stands for: rows count the library's tracks, then the temporary ones.
pub(super) fn row<'a>(tracks: &'a [Track], temps: &'a [Track], index: usize) -> &'a Track {
    tracks
        .get(index)
        .unwrap_or_else(|| &temps[index - tracks.len()])
}

/// Where in `Open::temps` the track with this id is, if it is a temporary one.
pub(super) fn temp_index(id: i64) -> Option<usize> {
    usize::try_from(-(id + 1)).ok().filter(|_| id < 0)
}

impl Skratch {
    fn temp(&self, id: i64) -> Option<&Track> {
        self.open.temps.get(temp_index(id)?)
    }

    /// Any track by id: the library's or a temporary one.
    pub(super) fn track(&self, id: i64) -> Option<&Track> {
        match self.by_id.get(&id) {
            Some(i) => Some(&self.tracks[*i]),
            None => self.temp(id),
        }
    }

    /// The list row of the track with this id.
    pub(super) fn row_of(&self, id: i64) -> Option<usize> {
        self.by_id.get(&id).copied().or_else(|| {
            let index = temp_index(id).filter(|i| *i < self.open.temps.len())?;
            Some(self.tracks.len() + index)
        })
    }

    pub(super) fn row_track(&self, index: usize) -> &Track {
        row(&self.tracks, &self.open.temps, index)
    }

    /// The one way in: paths and `file://` links from a drop, the command line, a second launch
    /// or the desktop. Songs play (or join the queue), folders are asked about, and whatever
    /// cannot be opened is said so.
    pub(super) fn open_args(&mut self, args: Vec<String>) {
        if let Some(early) = &mut self.open.early {
            early.extend(args);
            return;
        }
        let plan = open::plan(&args);
        if !plan.problems.is_empty() {
            let shown = plan.problems.iter().take(3).cloned().collect::<Vec<_>>();
            let more = plan.problems.len().saturating_sub(3);
            self.message(format!(
                "Cannot open: {}{}.",
                shown.join(". "),
                if more > 0 {
                    format!(" (and {more} more)")
                } else {
                    String::new()
                }
            ));
        }
        self.open.folders.extend(plan.folders);
        self.open_songs(plan.songs, self.state.drop_queue);
    }

    /// The library's songs are known now: opens what came in before.
    pub(super) fn open_early(&mut self) {
        if let Some(args) = self.open.early.take().filter(|args| !args.is_empty()) {
            self.open_args(args);
        }
    }

    fn open_songs(&mut self, songs: Vec<PathBuf>, queue_only: bool) {
        if songs.is_empty() {
            return;
        }
        let known: HashMap<&Path, i64> = self
            .tracks
            .iter()
            .map(|t| (t.path.as_path(), t.id))
            .collect();
        let items = songs
            .into_iter()
            .map(|path| {
                // the library keeps real paths, and this one may go through a link
                let id = known.get(path.as_path()).copied().or_else(|| {
                    let real = std::fs::canonicalize(&path).ok()?;
                    known.get(real.as_path()).copied()
                });
                (path, id)
            })
            .collect();
        let (tx, dir, wake) = (
            self.open.loaded.0.clone(),
            self.open.art_dir.clone(),
            self.wake.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send((open::load(items, &dir), queue_only));
            wake();
        });
    }

    /// Takes in what other launches sent and the songs read since last time. Runs with the
    /// playback work, so it also happens while the window is minimised.
    pub(super) fn open_poll(&mut self, ctx: &egui::Context) {
        let sent: Vec<String> = self
            .open
            .rx
            .as_ref()
            .map(|rx| rx.try_iter().flatten().collect())
            .unwrap_or_default();
        if !sent.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.open_args(sent);
        }
        while let Ok((songs, queue_only)) = self.open.loaded.1.try_recv() {
            let ids: Vec<i64> = songs
                .into_iter()
                .map(|song| match song {
                    Song::Library(id) => id,
                    Song::Loose(mut track) => {
                        track.id = -(self.open.temps.len() as i64) - 1;
                        let id = track.id;
                        self.open.temps.push(*track);
                        id
                    }
                })
                .collect();
            if ids.is_empty() {
                continue;
            }
            if queue_only && !self.state.queue.ids.is_empty() {
                let count = ids.len();
                for id in ids {
                    self.state.queue.enqueue(id);
                }
                self.message(format!(
                    "Added {count} song{} to the queue.",
                    if count == 1 { "" } else { "s" }
                ));
            } else {
                self.state.source = Source::Library;
                self.state.queue.start(ids, 0);
                self.start_current(0.0);
            }
            self.last_desktop = Instant::now() - Duration::from_secs(2);
        }
    }

    /// Run once a frame: files dropped on the window, the overlay while some hover over it, and
    /// the question about a folder.
    pub(super) fn open_ui(&mut self, ctx: &egui::Context) {
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|file| match &file.path {
                    Some(path) => path.to_string_lossy().into_owned(),
                    None => file.name.clone(),
                })
                .collect()
        });
        if !dropped.is_empty() {
            self.open_args(dropped);
        }
        let radius = if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            0
        } else {
            style::theme().shape.window_radius
        };
        // the window is told that files are over it, but not which, nor where
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop-overlay"),
            ));
            let screen = ctx.content_rect();
            painter.rect_filled(
                screen,
                CornerRadius::same(radius),
                Color32::from_black_alpha(190),
            );
            let (big, small) = if self.state.drop_queue {
                (
                    "Drop to add to the queue",
                    "Songs go to the end of the queue. Folders ask first.",
                )
            } else {
                (
                    "Drop to play",
                    "Several songs play in order. Folders ask first.",
                )
            };
            let font = |size| egui::FontId::proportional(size);
            painter.text(
                screen.center() - egui::vec2(0.0, 14.0),
                Align2::CENTER_CENTER,
                big,
                font(34.0),
                style::cream(),
            );
            painter.text(
                screen.center() + egui::vec2(0.0, 22.0),
                Align2::CENTER_CENTER,
                small,
                font(15.0),
                style::cream_dim(),
            );
        }
        if self.open.folders.is_empty() {
            return;
        }
        let folders = &self.open.folders;
        let name = |p: &PathBuf| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        let question = match folders.as_slice() {
            [one] => format!("\u{201c}{}\u{201d} is a folder.", name(one)),
            many => format!("{} folders were opened.", many.len()),
        };
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("folder-dim"),
        ))
        .rect_filled(
            ctx.content_rect(),
            CornerRadius::same(radius),
            Color32::from_black_alpha(170),
        );
        let (mut add, mut play, mut cancel) = (false, false, false);
        egui::Window::new("folder-prompt")
            .order(egui::Order::Foreground)
            .frame(egui::Frame::window(&ctx.style()).inner_margin(egui::Margin::same(22)))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(question)
                        .size(20.0)
                        .strong()
                        .color(style::cream()),
                );
                ui.label(
                    RichText::new("Add it to your library, or just play the songs in it?").weak(),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    add = ui.button("Add To Library").clicked();
                    play = ui.button("Play Songs").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        let folders = std::mem::take(&mut self.open.folders);
        if add {
            let count = folders.len();
            for folder in folders {
                self.command(crate::service::Command::Add(folder));
            }
            self.message(format!(
                "Added {count} folder{} to the library.",
                if count == 1 { "" } else { "s" }
            ));
        } else if play {
            let songs: Vec<PathBuf> = folders.iter().flat_map(|f| open::songs_in(f)).collect();
            if songs.is_empty() {
                self.message("There are no songs Skratch can play in that folder.".into());
            }
            self.open_songs(songs, false);
        } else if !cancel {
            self.open.folders = folders;
        }
    }

    /// The "Dropped songs" setting.
    pub(super) fn drop_picker(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_id_salt("dropped")
            .width(110.0)
            .selected_text(if self.state.drop_queue {
                "Add To Queue"
            } else {
                "Play Now"
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.state.drop_queue, false, "Play Now");
                ui.selectable_value(&mut self.state.drop_queue, true, "Add To Queue");
            });
    }

    /// Writes the saved state without the temporary tracks: they are not kept in the queue, and
    /// a position inside one means nothing to the song that would be current after a restart.
    pub(super) fn save_kept(&mut self) -> anyhow::Result<()> {
        let state = &mut self.state;
        let live = state.queue.ids.iter().any(|id| *id < 0).then(|| {
            let kept = (state.queue.clone(), state.position);
            if state.queue.current_id().is_some_and(|id| id < 0) {
                state.position = 0.0;
            }
            state.queue.retain(|id| id > 0);
            kept
        });
        let result = state.save_changed(&self.state_path, &mut self.saved);
        if let Some((queue, position)) = live {
            state.queue = queue;
            state.position = position;
        }
        result
    }
}
