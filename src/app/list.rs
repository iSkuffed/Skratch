//! The one song list. All Tracks, an album or artist, a playlist, the Play Queue and Now
//! playing's Up next and Library all draw their songs here, so they search, filter, count, play
//! and select the same way, and a song's right-click menu is the same wherever it is.
//!
//! What a list shows is kept in `Lists` and only worked out again when something it depends on
//! changes (the library, the search, the filter, the order, the songs it is made of), never
//! once per frame, so a library of 20,000 songs stays as smooth as one of 20.
use super::{
    Action, SEARCH_ID, Skratch, View, display, keys, listen, matches_query, open, playing, time,
};
use crate::{
    service::Command,
    state::{NowPanel, Playlist, Show, Sort, Source},
    style,
};
use eframe::egui::{self, Color32, RichText};
use skratch::{model::Track, playlist::Smart, rtl::rtl_display};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

/// How tall a row is, not counting the space between rows.
const ROW: f32 = 40.0;

/// How close to the top or bottom of a list a dragged row makes it scroll, and how fast (in rows
/// of height per second) at the very edge.
const EDGE: f32 = 36.0;
const EDGE_SPEED: f32 = 900.0;

/// Which list.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Kind {
    /// Every song, in the library's order, narrowed by the search and the filter.
    Library,
    /// The songs of the album or artist `Skratch::groups[n]`.
    Group(usize),
    Playlist(usize),
    /// The play queue, in its own order.
    Queue,
    /// What Now Playing's Library tab lists while an album, artist or playlist is playing: the
    /// songs of that, in that order.
    Scoped,
    /// A smart playlist: its songs in its own order, narrowed by the search.
    Smart(Smart),
}

/// Where a row is, for what is done with it.
#[derive(Clone, Copy)]
pub(super) struct Row {
    pub kind: Kind,
    /// Its place in the list as shown.
    pub at: usize,
    /// Its place in the queue or playlist the list is made of.
    pub pos: Option<usize>,
}

/// What "Remove From ..." takes songs out of.
pub(super) enum Removal {
    Playlist(usize),
    /// The queue: the entry at this place, or every entry of the songs asked about.
    Queue(Option<usize>),
}

/// What the song menu needs to know about where it was opened.
pub(super) struct Menu {
    /// What Play does.
    pub play: Action,
    pub remove: Option<Removal>,
}

/// What a list was made from, to tell when it has to be made again.
#[derive(Default)]
struct Stamp {
    /// `Lists::epoch`: the library's songs or its search, filter and order changed.
    epoch: u64,
    /// The playlist's or queue's songs.
    src: Vec<i64>,
    query: String,
    show: Show,
    sort: Option<Sort>,
    desc: bool,
}

impl Stamp {
    fn matches(
        &self,
        epoch: u64,
        src: &[i64],
        query: &str,
        show: Show,
        sort: Option<Sort>,
        desc: bool,
    ) -> bool {
        self.epoch == epoch
            && self.show == show
            && self.sort == sort
            && self.desc == desc
            && self.query == query
            && self.src == src
    }
}

#[derive(Default)]
struct Entry {
    stamp: Stamp,
    /// The songs, in the order shown.
    ids: Arc<[i64]>,
    /// Each one's place in its queue or playlist (empty for the other lists).
    pos: Vec<usize>,
}

/// A row being dragged.
struct Drag {
    kind: Kind,
    at: usize,
}

#[derive(Default)]
pub(super) struct Lists {
    epoch: u64,
    map: HashMap<Kind, Entry>,
    missing_covers: Option<usize>,
    drag: Option<Drag>,
    /// Where the list scrolls to next frame, while a row is dragged near its edge.
    edge: Option<f32>,
}

impl Lists {
    /// The library changed (or its search, filter or order did): every list is made again.
    pub(super) fn clear(&mut self) {
        self.epoch += 1;
        self.map.clear();
        self.missing_covers = None;
    }

    pub(super) fn missing_cover_count(&mut self, tracks: &[Track], filtered: &[usize]) -> usize {
        *self
            .missing_covers
            .get_or_insert_with(|| missing_cover_ids(tracks, filtered).count())
    }
}

pub(super) fn missing_cover_ids<'a>(
    tracks: &'a [Track],
    filtered: &'a [usize],
) -> impl Iterator<Item = i64> + 'a {
    filtered
        .iter()
        .map(|i| &tracks[*i])
        .filter(|t| t.artwork.is_none())
        .map(|t| t.id)
}

fn selection_span(ids: &[i64], anchor: i64, id: i64) -> Option<&[i64]> {
    let from = ids.iter().position(|v| *v == anchor)?;
    let to = ids.iter().position(|v| *v == id)?;
    Some(&ids[from.min(to)..=from.max(to)])
}

/// Where a row dragged from `from` ends up when dropped in the gap before row `slot`, or `None`
/// when that leaves it where it is.
fn drop_target(from: usize, slot: usize) -> Option<usize> {
    if slot == from || slot == from + 1 {
        None
    } else {
        Some(if slot > from { slot - 1 } else { slot })
    }
}

/// The gap before which a pointer at `y` would drop a row: 0 above the first row, `n` below the
/// last.
fn slot_at(y: f32, top: f32, offset: f32, stride: f32, n: usize) -> usize {
    (((y - top + offset) / stride).round().max(0.0) as usize).min(n)
}

impl Skratch {
    /// The songs a list is made from, when it is made from a queue or a playlist.
    fn list_source(&self, kind: Kind) -> &[i64] {
        match (kind, &self.state.source) {
            (Kind::Playlist(p), _) => self
                .state
                .playlists
                .get(p)
                .map_or(&[][..], |l| l.ids.as_slice()),
            (Kind::Queue, _) => &self.state.queue.ids,
            (Kind::Scoped, Source::Tracks(ids)) => ids,
            _ => &[],
        }
    }

    /// How a list is put in order. Only the library's lists and playlists have an order of
    /// their own to choose; the library's are ordered when the library is (`rebuild`).
    fn list_order(&self, kind: Kind) -> (Option<Sort>, bool) {
        match kind {
            Kind::Playlist(_) => (self.state.playlist_sort, self.state.playlist_descending),
            _ => (None, false),
        }
    }

    /// The filter on a list. The library's lists share one and playlists have their own; what
    /// is queued, and what a smart playlist picked, always shows whole.
    fn list_show(&self, kind: Kind) -> Show {
        match kind {
            Kind::Library | Kind::Group(_) => self.state.show,
            Kind::Playlist(_) => self.state.playlist_show,
            Kind::Queue | Kind::Scoped | Kind::Smart(_) => Show::All,
        }
    }

    /// Whether the search or the filter leaves out any songs.
    pub(super) fn narrowed(&self, kind: Kind) -> bool {
        self.search.split_whitespace().next().is_some() || self.list_show(kind) != Show::All
    }

    fn build(&self, kind: Kind, query: &str, sort: Option<Sort>, desc: bool) -> Entry {
        let src = self.list_source(kind);
        let (show, narrowed) = (self.list_show(kind), self.narrowed(kind));
        let keeps = |t: &Track| !narrowed || (show.keeps(t) && matches_query(t, query));
        let ids_of = |indices: &[usize]| -> Vec<i64> {
            indices.iter().map(|i| self.tracks[*i].id).collect()
        };
        let (ids, pos): (Vec<i64>, Vec<usize>) = match kind {
            Kind::Library => (ids_of(&self.filtered), Vec::new()),
            Kind::Group(g) => (
                self.groups
                    .get(g)
                    .map_or_else(Vec::new, |g| ids_of(&g.indices)),
                Vec::new(),
            ),
            Kind::Playlist(_) => {
                // (the track's row in the library, its place in the playlist)
                let mut rows: Vec<(usize, usize)> = src
                    .iter()
                    .enumerate()
                    .filter_map(|(p, id)| {
                        let i = *self.by_id.get(id)?;
                        keeps(&self.tracks[i]).then_some((i, p))
                    })
                    .collect();
                match sort {
                    Some(sort) => {
                        let mut order: Vec<usize> = rows.iter().map(|r| r.0).collect();
                        self.sort_indices_by(&mut order, sort, desc);
                        let place: HashMap<usize, usize> = rows.into_iter().collect();
                        rows = order.into_iter().map(|i| (i, place[&i])).collect();
                    }
                    None if desc => rows.reverse(),
                    None => {}
                }
                (
                    rows.iter().map(|(i, _)| self.tracks[*i].id).collect(),
                    rows.into_iter().map(|(_, p)| p).collect(),
                )
            }
            Kind::Queue => src
                .iter()
                .enumerate()
                .filter(|(_, id)| self.track(**id).is_some_and(keeps))
                .map(|(p, id)| (*id, p))
                .unzip(),
            // worked out from the songs, so it is made again when the library is
            Kind::Smart(smart) => (
                smart
                    .ids(&self.tracks)
                    .into_iter()
                    .filter(|id| self.by_id.get(id).is_some_and(|i| keeps(&self.tracks[*i])))
                    .collect(),
                Vec::new(),
            ),
            Kind::Scoped => (
                src.iter()
                    .copied()
                    .filter(|id| self.by_id.get(id).is_some_and(|i| keeps(&self.tracks[*i])))
                    .collect(),
                Vec::new(),
            ),
        };
        Entry {
            stamp: Stamp::default(),
            ids: ids.into(),
            pos,
        }
    }

    /// The list, made again first if what it depends on has changed.
    fn list(&mut self, kind: Kind) -> &Entry {
        let query = self.search.to_lowercase();
        let (sort, desc) = self.list_order(kind);
        let show = self.list_show(kind);
        let fresh = self.lists.map.get(&kind).is_some_and(|e| {
            e.stamp.matches(
                self.lists.epoch,
                self.list_source(kind),
                &query,
                show,
                sort,
                desc,
            )
        });
        if !fresh {
            let mut entry = self.build(kind, &query, sort, desc);
            entry.stamp = Stamp {
                epoch: self.lists.epoch,
                src: self.list_source(kind).to_vec(),
                query,
                show,
                sort,
                desc,
            };
            self.lists.map.insert(kind, entry);
        }
        &self.lists.map[&kind]
    }

    /// The songs of a list, in the order shown.
    pub(super) fn list_ids(&mut self, kind: Kind) -> Arc<[i64]> {
        Arc::clone(&self.list(kind).ids)
    }

    /// Plays a list from the row `at`, in the order shown. It is the whole library, and goes
    /// on following it, unless something is left out.
    pub(super) fn start_list(&mut self, kind: Kind, at: usize) {
        let ids = self.list(kind).ids.to_vec();
        if at >= ids.len() {
            return;
        }
        self.state.source = if kind == Kind::Library && !self.narrowed(kind) {
            Source::Library
        } else {
            Source::Tracks(ids.clone())
        };
        self.state.queue.start(ids, at);
        self.start_current(0.0);
    }

    /// Plays exactly these songs, in this order.
    pub(super) fn start_ids(&mut self, ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }
        self.state.source = Source::Tracks(ids.clone());
        self.state.queue.start(ids, 0);
        self.start_current(0.0);
    }

    /// What a click on this row plays.
    fn play_row(&self, row: Row) -> Action {
        match (row.kind, row.pos) {
            (Kind::Queue, Some(q)) => Action::Select(q),
            _ => Action::StartRow(row.kind, row.at),
        }
    }

    /// Plays the song at row `at` and then the rest of the library, playlist or album it is in:
    /// a search is for finding the song, so playback does not stop where the matches do.
    pub(super) fn start_row(&mut self, kind: Kind, at: usize) {
        if !self.narrowed(kind) || matches!(kind, Kind::Group(_)) {
            return self.start_list(kind, at);
        }
        let Some(id) = self.list(kind).ids.get(at).copied() else {
            return;
        };
        if kind == Kind::Library {
            return self.start_from(id, Source::Library);
        }
        let (sort, desc) = self.list_order(kind);
        let search = std::mem::take(&mut self.search);
        let show = std::mem::replace(&mut self.state.playlist_show, Show::All);
        let ids = self.build(kind, "", sort, desc).ids;
        self.search = search;
        self.state.playlist_show = show;
        self.start_from(id, Source::Tracks(ids.to_vec()));
    }

    /// Rows of this list can be dragged to new places: the queue, and a playlist in its own
    /// order, as long as nothing is left out of it.
    fn can_reorder(&self, kind: Kind) -> bool {
        let own = match kind {
            Kind::Queue => true,
            Kind::Playlist(_) => {
                self.state.playlist_sort.is_none() && !self.state.playlist_descending
            }
            _ => false,
        };
        own && !self.select_mode && !self.narrowed(kind)
    }

    /// The search box.
    pub(super) fn search_box(&mut self, ui: &mut egui::Ui) {
        let hint = self.tip("Search your music", keys::Run::Search);
        let search = ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .id(SEARCH_ID.into())
                .hint_text(hint)
                .desired_width(280.0),
        );
        if search.changed() {
            self.rebuild();
        }
        // egui drops focus on Escape before the widget is shown, so it is `lost_focus` here
        if search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.search.clear();
            self.rebuild();
        }
    }

    /// The order and filter controls of a list. The queue, Up next and the smart playlists have
    /// neither: they are in the order they play in, and show whole. A playlist has its own order, which starts as the
    /// order its songs were put in.
    pub(super) fn sort_filter(&mut self, ui: &mut egui::Ui, kind: Kind, hint: bool) {
        ui.horizontal_wrapped(|ui| {
            match kind {
                Kind::Library | Kind::Group(_) => {
                    let old = (self.state.sort, self.state.descending);
                    egui::ComboBox::from_id_salt("sort")
                        .selected_text(format!("Sort: {}", self.state.sort.title()))
                        .show_ui(ui, |ui| {
                            for sort in Sort::ALL {
                                ui.selectable_value(&mut self.state.sort, sort, sort.title());
                            }
                        });
                    // newest, most played and best rated first; everything else from A
                    if old.0 != self.state.sort {
                        self.state.descending = newest_first(self.state.sort);
                    }
                    direction(ui, &mut self.state.descending, "");
                    if old != (self.state.sort, self.state.descending) {
                        self.rebuild();
                    }
                }
                Kind::Playlist(_) => {
                    let old = self.state.playlist_sort;
                    egui::ComboBox::from_id_salt("playlist-sort")
                        .selected_text(format!(
                            "Sort: {}",
                            old.map_or("Playlist Order", Sort::title)
                        ))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.state.playlist_sort,
                                None,
                                "Playlist Order",
                            );
                            for sort in Sort::ALL {
                                ui.selectable_value(
                                    &mut self.state.playlist_sort,
                                    Some(sort),
                                    sort.title(),
                                );
                            }
                        });
                    if old != self.state.playlist_sort {
                        self.state.playlist_descending =
                            self.state.playlist_sort.is_some_and(newest_first);
                    }
                    let own = self.state.playlist_sort.is_none();
                    direction(
                        ui,
                        &mut self.state.playlist_descending,
                        if own { " (the last added first)" } else { "" },
                    );
                }
                Kind::Queue | Kind::Scoped | Kind::Smart(_) => {}
            }
            let filter = match kind {
                Kind::Library | Kind::Group(_) => Some(&mut self.state.show),
                Kind::Playlist(_) => Some(&mut self.state.playlist_show),
                Kind::Queue | Kind::Scoped | Kind::Smart(_) => None,
            };
            if let Some(filter) = filter {
                let old = *filter;
                egui::ComboBox::from_id_salt("show")
                    .selected_text(old.title())
                    .show_ui(ui, |ui| {
                        for show in Show::ALL {
                            ui.selectable_value(filter, show, show.title());
                        }
                    });
                if old != *filter {
                    self.rebuild();
                }
            }
            if hint {
                let reorder = if self.can_reorder(kind) {
                    " Drag to reorder."
                } else {
                    ""
                };
                ui.label(
                    RichText::new(format!(
                        "{}{reorder} Right-click for more.",
                        if self.state.double_click {
                            "Double-click a track to play."
                        } else {
                            "Click a track to play."
                        }
                    ))
                    .small()
                    .weak(),
                );
            }
        });
    }

    /// A page of songs: the count, Play All, the Select bar and the rows.
    pub(super) fn song_list(&mut self, ui: &mut egui::Ui, kind: Kind) {
        let ids = self.list_ids(kind);
        let n = ids.len();
        ui.horizontal(|ui| {
            ui.label(format!("{n} track{}", if n == 1 { "" } else { "s" }));
            if kind != Kind::Queue
                && ui
                    .add_enabled(n > 0, egui::Button::new("Play All"))
                    .clicked()
            {
                self.action = Some(Action::StartList(kind, 0));
            }
            match kind {
                Kind::Queue => {
                    if ui.button("Clear Queue").clicked() {
                        self.stop();
                        self.state.queue.start(Vec::new(), 0);
                    }
                }
                Kind::Group(_) => {
                    if ui.button("Find Cover Online...").clicked() {
                        self.action = Some(Action::FindCover(ids.to_vec()));
                    }
                }
                Kind::Smart(smart) => {
                    if ui
                        .add_enabled(self.m3u.is_none(), egui::Button::new("Export..."))
                        .on_hover_text("Saves these songs as an M3U playlist file.")
                        .clicked()
                    {
                        self.export_m3u(smart.title(), smart.ids(&self.tracks));
                    }
                }
                Kind::Playlist(p) => {
                    if ui
                        .add_enabled(self.m3u.is_none(), egui::Button::new("Export..."))
                        .on_hover_text("Saves this playlist as an M3U file.")
                        .clicked()
                    {
                        let list = &self.state.playlists[p];
                        self.export_m3u(&list.name.clone(), list.ids.clone());
                    }
                    if listen::confirm_button(
                        ui,
                        "Delete Playlist",
                        "This deletes the playlist. Its songs stay in your library. Are you sure?",
                        "Yes, Delete It",
                    ) {
                        self.state.playlists.remove(p);
                        self.view = View::Tracks;
                        self.rebuild();
                    }
                }
                Kind::Library | Kind::Scoped => {}
            }
        });
        self.select_bar(ui, ids);
        if n == 0 {
            ui.add_space(20.0);
            let nothing = if !self.list_source(kind).is_empty() || self.narrowed(kind) {
                "Nothing matches."
            } else if matches!(kind, Kind::Playlist(_)) {
                "Empty. Right-click a track and choose Add To Playlist, or select several tracks and choose Actions, Add To Playlist."
            } else if kind == Kind::Queue {
                "The queue is empty."
            } else if matches!(kind, Kind::Smart(_)) {
                "Nothing here yet."
            } else {
                return;
            };
            ui.label(nothing);
            return;
        }
        let salt = match kind {
            Kind::Library | Kind::Scoped => "all-tracks".to_owned(),
            Kind::Group(_) => "group-tracks".to_owned(),
            Kind::Playlist(p) => format!("playlist-{p}"),
            Kind::Queue => "queue".to_owned(),
            Kind::Smart(smart) => format!("smart-{}", smart.title()),
        };
        self.list_rows(ui, kind, style::scroll().id_salt(salt), None);
    }

    /// The rows of a list in `area`, a scroll area already set up by the caller. `reveal` is
    /// Now Playing's animation between tabs.
    pub(super) fn list_rows(
        &mut self,
        ui: &mut egui::Ui,
        kind: Kind,
        mut area: egui::ScrollArea,
        reveal: Option<playing::Reveal>,
    ) {
        self.list(kind);
        let Some(entry) = self.lists.map.remove(&kind) else {
            return;
        };
        let ctx = ui.ctx().clone();
        let down = ctx.input(|i| i.pointer.primary_down());
        // a drag started on another page (and let go of there) is over
        if !down && self.lists.drag.as_ref().is_some_and(|d| d.kind != kind) {
            self.lists.drag = None;
        }
        if let Some(offset) = self.lists.edge.take() {
            area = area.vertical_scroll_offset(offset);
        }
        let n = entry.ids.len();
        let out = area.show_rows(ui, ROW, n, |ui, range| {
            for r in range {
                let row = Row {
                    kind,
                    at: r,
                    pos: entry.pos.get(r).copied(),
                };
                let id = entry.ids[r];
                match reveal {
                    Some(reveal) => reveal.show(ui, |ui| self.track_row(ui, id, row)),
                    None => self.track_row(ui, id, row),
                }
            }
        });
        if let Some(from) = self
            .lists
            .drag
            .as_ref()
            .filter(|d| d.kind == kind)
            .map(|d| d.at)
        {
            let (view, offset) = (out.inner_rect, out.state.offset.y);
            let gap = ui.spacing().item_spacing.y;
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            let slot = pointer.map(|p| slot_at(p.y, view.top(), offset, ROW + gap, n));
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.lists.drag = None;
            } else if down {
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                if let (Some(pointer), Some(slot)) = (pointer, slot) {
                    // the line shows where it would land, unless that is where it already is
                    if drop_target(from, slot).is_some() {
                        let y = (view.top() - offset + slot as f32 * (ROW + gap) - gap / 2.0)
                            .clamp(view.top() + 1.0, view.bottom() - 1.0);
                        let (left, right) = (view.left() + 6.0, view.right() - 6.0);
                        let painter = ui.painter_at(view);
                        let stroke = egui::Stroke::new(2.0_f32, self.accent);
                        painter.line_segment([egui::pos2(left, y), egui::pos2(right, y)], stroke);
                        painter.circle_filled(egui::pos2(left, y), 4.0, self.accent);
                    }
                    // near the top or bottom edge the list scrolls on by itself
                    let dt = ctx.input(|i| i.stable_dt).min(0.1);
                    let speed = if pointer.y < view.top() + EDGE {
                        -((view.top() + EDGE - pointer.y) / EDGE).min(1.5)
                    } else if pointer.y > view.bottom() - EDGE {
                        ((pointer.y - (view.bottom() - EDGE)) / EDGE).min(1.5)
                    } else {
                        0.0
                    };
                    if speed != 0.0 {
                        self.lists.edge = Some((offset + speed * EDGE_SPEED * dt).max(0.0));
                    }
                }
                ctx.request_repaint();
            } else {
                if let Some(to) = slot.and_then(|slot| drop_target(from, slot)) {
                    self.reorder(kind, &entry, from, to);
                }
                self.lists.drag = None;
            }
        }
        if entry.stamp.epoch == self.lists.epoch {
            self.lists.map.insert(kind, entry);
        }
    }

    /// Moves the song shown at row `from` to row `to` in the queue or the playlist.
    fn reorder(&mut self, kind: Kind, entry: &Entry, from: usize, to: usize) {
        let (Some(&from), Some(&to)) = (entry.pos.get(from), entry.pos.get(to)) else {
            return;
        };
        match kind {
            Kind::Queue => self.state.queue.move_to(from, to),
            Kind::Playlist(p) => {
                if let Some(list) = self.state.playlists.get_mut(p)
                    && from < list.ids.len()
                    && to < list.ids.len()
                {
                    let id = list.ids.remove(from);
                    list.ids.insert(to, id);
                }
            }
            _ => {}
        }
    }

    /// One row of a list.
    pub(super) fn track_row(&mut self, ui: &mut egui::Ui, id: i64, row: Row) {
        let Some(index) = self.row_of(id) else {
            return;
        };
        let track = open::row(&self.tracks, &self.open.temps, index);
        let selected = self.state.queue.current_id() == Some(id);
        let reorder = self.can_reorder(row.kind);
        let lifted = self
            .lists
            .drag
            .as_ref()
            .is_some_and(|d| d.kind == row.kind && d.at == row.at);
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), ROW),
            if reorder {
                egui::Sense::click_and_drag()
            } else {
                egui::Sense::click()
            },
        );
        if reorder && response.drag_started() {
            self.lists.drag = Some(Drag {
                kind: row.kind,
                at: row.at,
            });
        }
        let response = response.on_hover_ui(|ui| {
            // as `on_hover_text` does, without making the text for every row
            ui.set_max_width(ui.spacing().tooltip_width);
            ui.label(track.path.display().to_string());
        });
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 8.0, self.accent.gamma_multiply(0.22));
        } else if response.hovered() {
            painter.rect_filled(rect, 8.0, style::raised().gamma_multiply(0.7));
        }
        if lifted {
            painter.rect_filled(rect, 8.0, self.accent.gamma_multiply(0.14));
        }
        let picking = self.select_mode;
        let picked = self.selected.contains(&id);
        let lead = if picking { 30.0 } else { 0.0 };
        if picked {
            ui.painter()
                .rect_filled(rect, 8.0, self.accent.gamma_multiply(0.14));
        }
        if picking {
            let boxed = egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(18.0, 0.0),
                egui::vec2(16.0, 16.0),
            );
            let painter = ui.painter();
            if picked {
                painter.rect_filled(boxed, 4.0, self.accent);
                let (a, b, c) = (
                    boxed.left_center() + egui::vec2(3.5, 0.5),
                    boxed.center_bottom() + egui::vec2(-1.0, -3.5),
                    boxed.right_top() + egui::vec2(-3.0, 4.0),
                );
                painter.line_segment([a, b], egui::Stroke::new(2.0_f32, style::bg()));
                painter.line_segment([b, c], egui::Stroke::new(2.0_f32, style::bg()));
            } else {
                painter.rect_stroke(
                    boxed,
                    4.0,
                    egui::Stroke::new(1.5_f32, style::cream_dim()),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let art = egui::Rect::from_min_size(
            rect.left_center() + egui::vec2(6.0 + lead, -16.0),
            egui::vec2(32.0, 32.0),
        );
        self.art.paint_with_seed(ui, art, track.cover(), || {
            format!("{}{}", track.artist, track.album)
        });
        let painter = ui.painter();
        let text_left = art.right() + 12.0;
        let text = egui::Rect::from_min_max(
            egui::pos2(text_left, rect.top()),
            egui::pos2(rect.right() - 110.0, rect.bottom()),
        );
        let clip = painter.with_clip_rect(text);
        let (title_color, hint) = if selected {
            (self.accent, Color32::from_white_alpha(150))
        } else {
            (style::cream(), style::cream_dim())
        };
        clip.text(
            egui::pos2(text_left, rect.top() + 12.0),
            egui::Align2::LEFT_CENTER,
            rtl_display(&track.title),
            egui::FontId::proportional(style::size::NAME),
            title_color,
        );
        let mut detail = format!(
            "{}  -  {}",
            super::shown(&track.artist, "Unknown artist"),
            super::shown(&track.album, "Unknown album")
        );
        if track.rating > 0 {
            detail.push_str(&format!("  ·  {}", listen::stars(track.rating)));
        }
        if self.videos.has_video(&track.path) {
            detail.push_str("  ·  video");
        }
        if track.plays > 0 {
            detail.push_str(&format!(
                "  ·  {} play{}",
                track.plays,
                if track.plays == 1 { "" } else { "s" }
            ));
        }
        clip.text(
            egui::pos2(text_left, rect.top() + 29.0),
            egui::Align2::LEFT_CENTER,
            detail,
            egui::FontId::proportional(style::size::SMALL),
            hint,
        );
        painter.text(
            egui::pos2(rect.right() - 74.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            time(track.duration),
            egui::FontId::proportional(style::size::DETAIL),
            style::cream_dim(),
        );
        let edit = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 34.0, rect.center().y),
            egui::vec2(48.0, 26.0),
        );
        let edit_response = ui
            .interact(
                edit,
                ui.id().with(("edit", id, row.at)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.hovered() || edit_response.hovered() {
            let color = if edit_response.hovered() {
                self.accent
            } else {
                style::cream_dim()
            };
            ui.painter().text(
                edit.center(),
                egui::Align2::CENTER_CENTER,
                "Edit",
                egui::FontId::proportional(style::size::DETAIL),
                color,
            );
        }
        if edit_response.clicked() {
            self.action = Some(Action::Edit(id));
        }
        // In select mode a click toggles a track and Shift-click selects a range. Outside it,
        // select mode is only ever turned on by the user, so these clicks just play.
        let modifiers = ui.input(|i| i.modifiers);
        if response.clicked() && picking {
            let range = modifiers
                .shift
                .then_some(self.anchor)
                .flatten()
                .and_then(|anchor| selection_span(self.visible_list.as_deref()?, anchor, id));
            match range {
                Some(ids) => self.selected.extend(ids.iter().copied()),
                None => {
                    if !self.selected.remove(&id) {
                        self.selected.insert(id);
                    }
                    self.anchor = Some(id);
                }
            }
        }
        let activated = if picking {
            false
        } else if self.state.double_click {
            response.double_clicked()
        } else {
            response.clicked()
        };
        if activated {
            self.action = Some(self.play_row(row));
        }
        response.context_menu(|ui| {
            // on a selected row the menu acts on the whole selection, like the Select bar
            let targets = if self.selected.contains(&id) {
                self.selected_ids()
            } else {
                vec![id]
            };
            let one = targets.len() == 1;
            let menu = Menu {
                play: if one {
                    self.play_row(row)
                } else {
                    Action::StartIds(targets.clone())
                },
                remove: match row.kind {
                    Kind::Playlist(p) => Some(Removal::Playlist(p)),
                    Kind::Queue => Some(Removal::Queue(row.pos.filter(|_| one))),
                    _ => None,
                },
            };
            self.track_actions(ui, &targets, menu);
        });
    }

    /// Where a song menu opened from a button, with these songs picked, takes songs out of.
    pub(super) fn menu_for(&self, ids: &[i64]) -> Menu {
        let remove = match self.view {
            View::Playlist(p) => Some(Removal::Playlist(p)),
            View::Queue => Some(Removal::Queue(None)),
            View::Playing if self.state.now_panel == NowPanel::UpNext => Some(Removal::Queue(None)),
            _ => None,
        };
        Menu {
            play: Action::StartIds(ids.to_vec()),
            remove,
        }
    }

    /// The same names for the same things wherever songs are listed: the right-click menu of a
    /// row, of an album or artist card and of the player bar, and the Select bar's Actions.
    pub(super) fn track_actions(&mut self, ui: &mut egui::Ui, all: &[i64], menu: Menu) {
        // what most of these do is for the library's songs, not the temporary ones
        let ids: &[i64] = &all.iter().copied().filter(|id| *id > 0).collect::<Vec<_>>();
        let (any, some) = (!all.is_empty(), !ids.is_empty());
        // the dialogs below work on the selection, so make it exactly these tracks
        let select = |this: &mut Self| {
            this.selected = ids.iter().copied().collect();
            // select mode is only ever turned on by the user
            this.dialog_picks = !this.select_mode;
        };
        let mut done = false;
        if ui.add_enabled(any, egui::Button::new("Play")).clicked() {
            self.action = Some(menu.play);
            done = true;
        }
        if ui
            .add_enabled(any, egui::Button::new("Play Next"))
            .clicked()
        {
            self.state.queue.play_next(all);
            done = true;
        }
        if ui
            .add_enabled(any, egui::Button::new("Add To Queue"))
            .clicked()
        {
            for id in all {
                self.state.queue.enqueue(*id);
            }
            done = true;
        }
        ui.add_enabled_ui(some, |ui| {
            ui.menu_button("Add To Playlist", |ui| self.playlist_menu(ui, ids));
            ui.menu_button("Rate", |ui| self.rate_menu(ui, ids));
        });
        ui.separator();
        let (album, artist) = (self.same_group(ids, false), self.same_group(ids, true));
        if ui
            .add_enabled(album, egui::Button::new("Go To Album"))
            .clicked()
        {
            self.action = Some(Action::Go(ids[0], false));
            done = true;
        }
        if ui
            .add_enabled(artist, egui::Button::new("Go To Artist"))
            .clicked()
        {
            self.action = Some(Action::Go(ids[0], true));
            done = true;
        }
        if ui
            .add_enabled(any, egui::Button::new("Show In Folder"))
            .clicked()
        {
            let paths: Vec<PathBuf> = all
                .iter()
                .filter_map(|id| self.track(*id))
                .map(|t| t.path.clone())
                .collect();
            show_in_folder(&paths);
            done = true;
        }
        ui.separator();
        let free = some && !self.job_running();
        ui.add_enabled_ui(some, |ui| {
            ui.menu_button("Edit", |ui| {
                if ui
                    .add_enabled(ids.len() == 1, egui::Button::new("Tags And Filename"))
                    .clicked()
                {
                    self.action = Some(Action::Edit(ids[0]));
                    done = true;
                }
                if ui.button("Fix Tags From Filenames...").clicked() {
                    select(self);
                    self.fill_open = true;
                    done = true;
                }
                if ui
                    .add_enabled(self.fetch.is_none(), egui::Button::new("Fetch Metadata..."))
                    .clicked()
                {
                    select(self);
                    self.open_fetch();
                    done = true;
                }
                if ui
                    .add_enabled(self.pick_rx.is_none(), egui::Button::new("Set Cover From Image..."))
                    .on_hover_text("Use one image as the cover of every one of these songs")
                    .clicked()
                {
                    select(self);
                    self.pick_cover_file();
                    done = true;
                }
                if ui.button("Find Cover Online...").clicked() {
                    self.action = Some(Action::FindCover(ids.to_vec()));
                    done = true;
                }
                if ui
                    .button("Moving Cover...")
                    .on_hover_text("Use a short video loop as the cover of these songs on Now Playing")
                    .clicked()
                {
                    self.action = Some(Action::MovingCover(ids.to_vec()));
                    done = true;
                }
                if ui
                    .add_enabled(self.can_animate(ids), egui::Button::new("Animate Cover..."))
                    .on_hover_text("Draw snow, glow and other effects on the still cover while it plays")
                    .on_disabled_hover_text("This song has no cover to animate")
                    .clicked()
                {
                    self.action = Some(Action::AnimateCover(ids.to_vec()));
                    done = true;
                }
                if ui
                    .add_enabled(free && self.state.lyrics_online, egui::Button::new("Find Lyrics"))
                    .on_hover_text("Look up lyrics for every one of these songs in the background, using the services ticked in the settings. Turn on \"Look up lyrics online\" first.")
                    .clicked()
                {
                    self.lyrics_job(ids, false);
                    done = true;
                }
                if ui
                    .add_enabled(free, egui::Button::new("Save Lyrics Into Files"))
                    .on_hover_text("Write the lyrics Skratch already holds for these songs into the audio files' own tags, so other players show them too.")
                    .clicked()
                {
                    self.lyrics_job(ids, true);
                    done = true;
                }
            });
        });
        ui.separator();
        if let Some(removal) = menu.remove {
            let label = match removal {
                Removal::Playlist(_) => "Remove From Playlist",
                Removal::Queue(_) => "Remove From Queue",
            };
            if ui.add_enabled(any, egui::Button::new(label)).clicked() {
                self.remove_from(removal, all);
                done = true;
            }
        }
        if ui
            .add_enabled(some, egui::Button::new("Remove From Library"))
            .on_hover_text("Take these songs out of Skratch and keep scans from finding them again. The files stay on the disk; Tidy Up > Removed brings them back.")
            .clicked()
        {
            self.command(Command::Exclude(ids.to_vec()));
            self.selected.clear();
            done = true;
        }
        // A submenu, not `confirm_button`: a click on a button in a menu closes the menu, and
        // the popup of `confirm_button` with it.
        let mut trashed = false;
        ui.add_enabled_ui(some, |ui| {
            ui.menu_button("Move To Trash", |ui| {
                ui.set_max_width(280.0);
                let what = if ids.len() == 1 {
                    "the file".to_owned()
                } else {
                    format!("{} files", ids.len())
                };
                // a menu stretches its text to both edges
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(format!("This moves {what} to the trash. Are you sure?"))
                });
                ui.horizontal(|ui| {
                    let yes = RichText::new("Yes, Move To Trash").color(style::danger());
                    if ui.button(yes).clicked() {
                        trashed = true;
                        ui.close();
                    }
                    if ui.button("No").clicked() {
                        ui.close();
                    }
                });
            });
        });
        if trashed {
            self.command(Command::Delete(ids.to_vec()));
            self.selected.clear();
            done = true;
        }
        if done {
            ui.close();
        }
    }

    /// Whether these library songs are all on one album (or all by one artist).
    fn same_group(&self, ids: &[i64], artist: bool) -> bool {
        let mut keys = ids
            .iter()
            .filter_map(|id| self.by_id.get(id))
            .map(|i| super::group_key(artist, &self.tracks[*i]));
        let first = keys.next();
        first.is_some() && keys.all(|key| Some(&key) == first.as_ref())
    }

    /// Opens the Albums or Artists page at the album or artist of this song.
    pub(super) fn go_to(&mut self, id: i64, artist: bool) {
        let Some(key) = self
            .by_id
            .get(&id)
            .map(|i| super::group_key(artist, &self.tracks[*i]))
        else {
            return;
        };
        self.show_view(if artist { View::Artists } else { View::Albums });
        let find = |this: &Self| {
            this.groups
                .iter()
                .position(|g| (g.name.to_lowercase(), g.subtitle.to_lowercase()) == key)
        };
        let mut found = find(self);
        if found.is_none() && self.narrowed(Kind::Library) {
            // the search or filter leaves it out
            self.search.clear();
            self.state.show = Show::All;
            self.rebuild();
            found = find(self);
        }
        self.selected_group = found;
    }

    /// Takes songs out of a playlist or the queue.
    fn remove_from(&mut self, removal: Removal, ids: &[i64]) {
        let gone: HashSet<i64> = ids.iter().copied().collect();
        match removal {
            Removal::Playlist(p) => {
                if let Some(list) = self.state.playlists.get_mut(p) {
                    list.ids.retain(|id| !gone.contains(id));
                }
            }
            Removal::Queue(at) => {
                let mut at: Vec<usize> = at.map_or_else(
                    || {
                        let ids = &self.state.queue.ids;
                        (0..ids.len()).filter(|q| gone.contains(&ids[*q])).collect()
                    },
                    |q| vec![q],
                );
                // from the end, so each place is still where it was when its turn comes
                at.sort_unstable_by(|a, b| b.cmp(a));
                let mut playing = false;
                for q in at {
                    playing |= self.state.queue.remove(q);
                }
                if playing {
                    if self.state.queue.current_id().is_some() {
                        self.start_current(0.0);
                    } else {
                        self.stop();
                    }
                }
            }
        }
        self.selected.clear();
    }

    /// "Add To Playlist" submenu contents: each playlist, or a new one.
    pub(super) fn playlist_menu(&mut self, ui: &mut egui::Ui, ids: &[i64]) {
        for i in 0..self.state.playlists.len() {
            let name = display(&self.state.playlists[i].name, "Untitled Playlist").to_owned();
            if ui.button(name).clicked() {
                self.add_to_playlist(i, ids);
                ui.close();
            }
        }
        if ui.button("+ New Playlist").clicked() {
            self.state.playlists.push(Playlist {
                name: "New Playlist".into(),
                ids: Vec::new(),
            });
            let last = self.state.playlists.len() - 1;
            self.add_to_playlist(last, ids);
            ui.close();
        }
    }
}

/// Newest, most played and best rated first; everything else from A.
fn newest_first(sort: Sort) -> bool {
    matches!(sort, Sort::Recent | Sort::Plays | Sort::Rating)
}

/// The arrow button that turns an order round; true when it was clicked.
fn direction(ui: &mut egui::Ui, descending: &mut bool, note: &str) -> bool {
    let (arrow, tip) = if *descending {
        ("⬇", "Descending. Click for ascending.")
    } else {
        ("⬆", "Ascending. Click for descending.")
    };
    let clicked = ui
        .button(arrow)
        .on_hover_text(format!("{tip}{note}"))
        .clicked();
    if clicked {
        *descending = !*descending;
    }
    clicked
}

/// Shows these files in the file manager, with the files themselves highlighted where it can.
fn show_in_folder(paths: &[PathBuf]) {
    let Some(first) = paths.first() else {
        return;
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer takes one file, and answers 1 even when it worked
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", first.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        // the desktop's FileManager1 service (Nautilus, Dolphin, Nemo, Thunar...) opens the folder
        // with the files selected; with none running, the folder is opened by itself
        let uris: Vec<String> = paths
            .iter()
            .filter_map(|p| url::Url::from_file_path(p).ok())
            .map(|u| u.as_str().replace(',', "%2C"))
            .collect();
        let folder = first.parent().map(|p| p.to_path_buf());
        std::thread::spawn(move || {
            let shown = std::process::Command::new("dbus-send")
                .args([
                    "--session",
                    "--print-reply",
                    "--reply-timeout=3000",
                    "--dest=org.freedesktop.FileManager1",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                ])
                .arg(format!("array:string:{}", uris.join(",")))
                .arg("string:")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if let (false, Some(folder)) = (shown, folder) {
                style::open_external(folder.as_os_str());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_queue_ids_keep_their_order_and_duplicates_after_invalidation() {
        let mut lists = Lists::default();
        lists.map.insert(
            Kind::Queue,
            Entry {
                ids: Arc::from([7, 2, 7, 4]),
                pos: vec![0, 2, 3, 4],
                ..Entry::default()
            },
        );
        let entry = &lists.map[&Kind::Queue];
        let visible = Arc::clone(&entry.ids);
        let last_shown = Arc::clone(&entry.ids);
        assert!(Arc::ptr_eq(&visible, &last_shown));
        assert_eq!(entry.pos[2], 3);

        lists.clear();
        assert_eq!(&*last_shown, &[7, 2, 7, 4]);
        assert_eq!(selection_span(&visible, 4, 7), Some(&visible[..]));
        assert_eq!(selection_span(&visible, 7, 2), Some(&visible[..2]));
        let selected: HashSet<_> = visible.iter().copied().collect();
        assert_eq!(selected, HashSet::from([2, 4, 7]));
    }

    #[test]
    fn missing_cover_count_is_lazy_and_invalidated_with_the_filtered_list() {
        let mut tracks = [
            Track {
                id: 7,
                frame: Some("frame.png".into()),
                ..Track::default()
            },
            Track {
                id: 2,
                ..Track::default()
            },
            Track {
                id: 4,
                artwork: Some("cover.png".into()),
                ..Track::default()
            },
        ];
        let mut lists = Lists::default();
        assert_eq!(lists.missing_covers, None);
        assert_eq!(lists.missing_cover_count(&tracks, &[1, 2, 0]), 2);
        assert_eq!(
            missing_cover_ids(&tracks, &[1, 2, 0]).collect::<Vec<_>>(),
            [2, 7]
        );

        tracks[0].artwork = Some("cover.png".into());
        assert_eq!(lists.missing_cover_count(&tracks, &[1, 2, 0]), 2);
        lists.clear();
        assert_eq!(lists.missing_covers, None);
        assert_eq!(lists.missing_cover_count(&tracks, &[1, 2, 0]), 1);
        lists.clear();
        assert_eq!(lists.missing_cover_count(&tracks, &[2, 0]), 0);
    }

    #[test]
    fn a_dropped_row_lands_where_the_line_was() {
        // in the gaps next to itself a row stays put
        assert_eq!(drop_target(2, 2), None);
        assert_eq!(drop_target(2, 3), None);
        // below: the gap after row 4 is slot 5, and the row ends up at 4
        assert_eq!(drop_target(2, 5), Some(4));
        assert_eq!(drop_target(0, 1), None);
        assert_eq!(drop_target(0, 2), Some(1));
        // above
        assert_eq!(drop_target(4, 1), Some(1));
        assert_eq!(drop_target(4, 0), Some(0));
    }

    #[test]
    fn the_gap_follows_the_pointer_through_a_scrolled_list() {
        // rows 44 apart, the list's top at 100 and scrolled down by 50
        let slot = |y| slot_at(y, 100.0, 50.0, 44.0, 10);
        assert_eq!(slot(100.0), 1); // 50 into the list: nearer the top of row 1
        assert_eq!(slot(60.0), 0); // above the list
        assert_eq!(slot(1000.0), 10); // below the last row
        assert_eq!(slot(116.0), 2);
        assert_eq!(slot(115.0), 1);
    }

    #[test]
    fn a_list_is_made_again_only_when_what_it_is_made_of_changes() {
        let stamp = Stamp {
            epoch: 3,
            src: vec![1, 2, 3],
            query: "love".into(),
            show: Show::Played,
            sort: Some(Sort::Title),
            desc: false,
        };
        let same = |epoch, src: &[i64], query, show, sort, desc| {
            stamp.matches(epoch, src, query, show, sort, desc)
        };
        assert!(same(
            3,
            &[1, 2, 3],
            "love",
            Show::Played,
            Some(Sort::Title),
            false
        ));
        assert!(!same(
            4,
            &[1, 2, 3],
            "love",
            Show::Played,
            Some(Sort::Title),
            false
        ));
        assert!(!same(
            3,
            &[1, 3, 2],
            "love",
            Show::Played,
            Some(Sort::Title),
            false
        ));
        assert!(!same(
            3,
            &[1, 2, 3],
            "lov",
            Show::Played,
            Some(Sort::Title),
            false
        ));
        assert!(!same(
            3,
            &[1, 2, 3],
            "love",
            Show::All,
            Some(Sort::Title),
            false
        ));
        assert!(!same(3, &[1, 2, 3], "love", Show::Played, None, false));
        assert!(!same(
            3,
            &[1, 2, 3],
            "love",
            Show::Played,
            Some(Sort::Title),
            true
        ));
    }
}
