use crate::{
    artwork::Artwork,
    service::{self, Command, Event},
    state::{NowPanel, Playlist, SavedState, Show, Sort, Source},
    style::{self, Icon},
};
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText};
use skratch::{
    analysis::Reactive,
    download::{DownloadEvent, DownloadFormat, DownloadRequest, Downloader},
    lyrics,
    media::{DesktopControls, MediaCommand},
    model::{MetadataEdit, Track},
    online::{self, Candidate},
    player::{EQ_BANDS, Player, PlayerEvent},
    queue::Repeat,
    rtl::rtl_display,
    tagparse::{self, Parsed},
    tools,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

mod fetch;
mod listen;
mod lyricview;
mod open;
mod photos;
mod playing;
mod settings;
mod setup;
mod shell;
mod suggest;
mod themes;
mod tidyrow;
mod updates;
mod video;
mod visualizer;

pub use shell::Shell;

const SEARCH_ID: &str = "library-search";

/// Whether the track's title, artist, album, genre or file path contains `query` (lowercase).
fn matches_query(track: &Track, query: &str) -> bool {
    query.is_empty()
        || [
            &track.title,
            &track.artist,
            &track.album,
            &track.album_artist,
            &track.genre,
        ]
        .iter()
        .any(|s| s.to_lowercase().contains(query))
        || track.path.to_string_lossy().to_lowercase().contains(query)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Tracks,
    Albums,
    Artists,
    Queue,
    Playing,
    Downloads,
    Tidy,
    Settings,
    Playlist(usize),
}
impl View {
    fn icon(self) -> &'static str {
        match self {
            Self::Tracks => "🎵",
            Self::Albums => "💿",
            Self::Artists => "👤",
            Self::Queue => "☰",
            Self::Playing => "▶",
            Self::Downloads => "⬇",
            Self::Tidy => "🔧",
            Self::Settings => "⚙",
            Self::Playlist(_) => "♫",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Tracks => "All tracks",
            Self::Queue => "Play queue",
            Self::Playing => "Now playing",
            Self::Downloads => "Downloads",
            Self::Tidy => "Tidy up",
            Self::Settings => "Settings",
            Self::Playlist(_) => "Playlist",
        }
    }
}
/// One selected track in the filename-pattern preview: id, filename stem, and the parsed result.
type FillRow = (i64, String, Option<(Parsed, MetadataEdit)>);

struct Group {
    name: String,
    subtitle: String,
    indices: Vec<usize>,
}
struct Editor {
    id: i64,
    edit: MetadataEdit,
    year: String,
    track: String,
    disc: String,
    error: String,
    saving: bool,
}

/// Messages from the cover-search worker threads.
enum CoverMsg {
    Found(Result<Vec<Candidate>, String>),
    Thumb(usize, Option<egui::ColorImage>),
    Full(Result<Vec<u8>, String>),
    /// The file dialog was closed without choosing anything.
    Cancelled,
}
struct Found {
    candidate: Candidate,
    texture: Option<egui::TextureHandle>,
    failed: bool,
}
/// One album (or single) to find a cover for.
struct CoverItem {
    ids: Vec<i64>,
    artist: String,
    query: String,
}
struct CoverSearch {
    /// Albums still waiting after the current one, and how many there were in total.
    rest: VecDeque<CoverItem>,
    total: usize,
    ids: Vec<i64>,
    artist: String,
    query: String,
    found: Vec<Found>,
    chosen: Option<usize>,
    status: String,
    working: bool,
    rx: Option<mpsc::Receiver<CoverMsg>>,
}
impl CoverSearch {
    /// Switches to `item` and searches for it right away.
    fn begin(&mut self, item: CoverItem, wake: Arc<dyn Fn() + Send + Sync>) {
        self.rx = Some(spawn_cover_search(
            item.artist.clone(),
            item.query.clone(),
            wake,
        ));
        self.ids = item.ids;
        self.artist = item.artist;
        self.query = item.query;
        self.found.clear();
        self.chosen = None;
        self.working = true;
        self.status = "Searching...".into();
    }
}

enum Action {
    FindCover(Vec<i64>),
    StartVisible(usize),
    /// Play this track from the whole library, in sort order.
    StartLibrary(i64),
    /// Play this track from what the queue came from (the Now playing library panel).
    StartScoped(i64),
    /// Play the open playlist from this row.
    StartPlaylist(usize),
    Select(usize),
    Edit(i64),
    Pause,
    Next,
    Previous,
    Stop,
    Seek(f64),
    Volume(f64),
    Eq([f32; 10]),
}

/// What a playlist download has put in the folder so far.
struct DownloadList {
    /// The tracks become a playlist in Skratch when it ends.
    make: bool,
    paths: Vec<PathBuf>,
    /// The item being fetched and the size of the list.
    item: Option<(u32, u32)>,
    last_rescan: Option<Instant>,
    /// Set when the run is over: the playlist's name, its items in order (as file names without
    /// the extension) and when. The playlist is made once the library lists the files.
    done: Option<(String, Vec<String>, Instant)>,
}

pub struct Skratch {
    service: service::Service,
    tracks: Vec<Track>,
    by_id: HashMap<i64, usize>,
    sources: Vec<PathBuf>,
    state: SavedState,
    state_path: PathBuf,
    player: Option<Player>,
    desktop: Option<DesktopControls>,
    wake: Arc<dyn Fn() + Send + Sync>,
    playing: bool,
    loaded: bool,
    /// What the last "Add to app menu" press did, if it failed.
    menu_note: String,
    pending_seek: Option<f64>,
    /// Player events set aside while a new song was loading, handled before newer ones.
    replay: VecDeque<PlayerEvent>,
    duration: f64,
    view: View,
    /// The page Settings was opened from.
    before_settings: View,
    search: String,
    filtered: Vec<usize>,
    /// The ids of `filtered`, made when it is, as the track list needs them every frame.
    filtered_ids: Vec<i64>,
    groups: Vec<Group>,
    selected_group: Option<usize>,
    art: Artwork,
    busy: bool,
    busy_since: Option<std::time::Instant>,
    messages: Vec<String>,
    /// The message on show and when it appeared (egui time), so it can go away by itself.
    message_shown: Option<(String, f64)>,
    editor: Option<Editor>,
    source_text: String,
    folder_rx: Option<mpsc::Receiver<Option<PathBuf>>>,
    action: Option<Action>,
    last_save: Instant,
    /// What the last save wrote, so an unchanged state is not written again.
    saved: u64,
    last_desktop: Instant,
    downloader: Downloader,
    data_dir: PathBuf,
    tools: tools::Status,
    setup: Option<setup::Setup>,
    tool_job: setup::ToolJob,
    download_url: String,
    download_status: String,
    download_log: std::collections::VecDeque<String>,
    /// The playlist download in progress, or finished and waiting for the library to list it.
    download_list: Option<DownloadList>,
    select_mode: bool,
    /// The ticked songs belong to a dialog opened from a menu (select mode itself is off): they
    /// are let go once it closes.
    dialog_picks: bool,
    selected: HashSet<i64>,
    /// The row last clicked, where a shift-click range starts.
    anchor: Option<i64>,
    /// The track ids in the list being shown this frame, in order.
    visible: Vec<i64>,
    /// The songs the Now playing list showed last frame, for its Select all.
    list_ids: Vec<i64>,
    /// A cover image being chosen for every selected track.
    pick_rx: Option<mpsc::Receiver<Result<Option<Vec<u8>>, String>>>,
    fill_open: bool,
    cover: Option<CoverSearch>,
    fetch: Option<fetch::TagFetch>,
    logo: eframe::egui::TextureHandle,
    accent: Color32,
    accent_applied: Color32,
    /// The page colour last given to egui, which follows the accent when `look.mood` is on.
    panel_applied: Color32,
    /// The body-font switch and theme fonts last installed.
    fonts_applied: (bool, crate::theme::Fonts),
    /// `theme::generation()` when the style was last set.
    theme_applied: u64,
    themes: themes::Themes,
    backdrop: themes::Backdrop,
    /// A place kept just above the backdrop, under the panels, for the record's glow in
    /// themes that show it through their glass. Filled in by the Now playing page.
    halo_slot: Option<egui::layers::ShapeIdx>,
    /// The halo drawn this frame and last frame, as its centre and (radius, colour) discs. The
    /// glass panels are drawn before the page, so they frost last frame's.
    halo_now: Option<(egui::Pos2, Vec<(f32, Color32)>)>,
    halo_last: Option<(egui::Pos2, Vec<(f32, Color32)>)>,
    /// The visualizer's bars this frame and last, for glass drawn over them.
    bars_now: Option<egui::Mesh>,
    bars_last: Option<egui::Mesh>,
    /// The Video tab's box, when its ambient glow lies under the panels' glass.
    ambient_now: Option<egui::Rect>,
    ambient_last: Option<egui::Rect>,
    /// A place under the Now playing page's content, for what glows behind it.
    page_slot: Option<egui::layers::ShapeIdx>,
    grain: egui::TextureHandle,
    spin: f32,
    spin_speed: f32,
    arm: f32,
    arm_velocity: f32,
    /// The seek bar is being dragged: the arm lifts and the record follows the pointer.
    scrubbing: bool,
    /// The smoothed bass level of what is playing, 0 to 1.
    beat: f32,
    /// The view and group last drawn, and when it appeared, for the page fade-in.
    shown: (View, Option<usize>),
    shown_at: f64,
    /// `page_fade` for this frame.
    fade: f32,
    /// The cover being shown, the one before it, and when it changed, for the crossfade.
    shown_art: Option<PathBuf>,
    prev_art: Option<PathBuf>,
    art_changed_at: f64,
    reactive: Reactive,
    viz: visualizer::Viz,
    video: video::VideoView,
    videos: skratch::video::Catalog,
    lyrics: lyrics::Lookup,
    /// The lyric line that was being sung when the logo last checked it, and when it started
    /// scratching (egui time) after a line that says "scratch".
    photos: photos::Photos,
    scratch_line: Option<usize>,
    scratch_at: Option<f64>,
    /// The track the Now playing list was last scrolled to, so it follows track changes.
    listed: Option<i64>,
    /// Until this time (egui seconds) a track change counts as caused by a click in that list.
    list_hold: f64,
    /// The Now playing view last drawn and when it appeared, for the animation between views.
    panel_shown: Option<NowPanel>,
    panel_shown_at: f64,
    /// How far that animation has got this frame.
    reveal: playing::Reveal,
    drawer: playing::Drawer,
    /// When the last frame began. The watcher thread steps in when frames stop coming (a
    /// minimised window gets none on Wayland), so playback and the media keys keep working.
    frame_at: Instant,
    listen: listen::Listen,
    suggest: suggest::Suggest,
    /// Files taken out of Skratch (kept on the disk, skipped by scans).
    excluded: Vec<PathBuf>,
    updates: updates::Updates,
    /// Songs from outside the library (drops, the command line, a second launch).
    open: open::Open,
}

impl Skratch {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        data_dir: PathBuf,
        inbox: skratch::open::Inbox,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        style::apply(&cc.egui_ctx, style::accent(), style::panel());
        let state_path = data_dir.join("player.json");
        let mut messages = Vec::new();
        let state = match SavedState::load(&state_path) {
            Ok(state) => state,
            Err(e) => {
                let backup = state_path.with_extension(format!(
                    "invalid-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                ));
                match std::fs::rename(&state_path, &backup) {
                    Ok(()) => messages.push(format!(
                        "{e:#}. Saved a recovery copy at {}.",
                        backup.display()
                    )),
                    Err(copy_error) => messages.push(format!(
                        "{e:#}. Could not preserve invalid state: {copy_error}"
                    )),
                }
                SavedState {
                    volume: 70.0,
                    ..Default::default()
                }
            }
        };
        let mut state = state;
        let fonts_applied = (state.look.fonts, style::theme().fonts.clone());
        style::fonts(&cc.egui_ctx, fonts_applied.0);
        if state.tag_pattern.trim().is_empty() {
            state.tag_pattern = tagparse::DEFAULT_PATTERN.into();
        }
        let desktop = match DesktopControls::new(wake.clone(), window_handle(cc)) {
            Ok(controls) => Some(controls),
            Err(e) => {
                messages.push(format!("Desktop media controls unavailable: {e:#}"));
                None
            }
        };
        let setup = (!state.setup_done).then(|| setup::Setup::new(false));
        let suggest = suggest::Suggest::new(wake.clone(), &data_dir);
        let photos = photos::Photos::new(&data_dir, wake.clone());
        let open = open::Open::new(inbox, &data_dir, wake.clone());
        let mut app = Self {
            service: service::Service::start(data_dir.clone(), wake.clone()),
            tracks: Vec::new(),
            by_id: HashMap::new(),
            sources: Vec::new(),
            state,
            state_path,
            player: None,
            desktop,
            downloader: Downloader::new(wake.clone()),
            data_dir,
            tools: tools::Status::default(),
            setup,
            tool_job: setup::ToolJob::default(),
            download_url: String::new(),
            download_status: String::new(),
            download_log: std::collections::VecDeque::new(),
            download_list: None,
            wake: wake.clone(),
            playing: false,
            loaded: false,
            menu_note: String::new(),
            pending_seek: None,
            replay: VecDeque::new(),
            duration: 0.0,
            view: View::Tracks,
            before_settings: View::Tracks,
            search: String::new(),
            filtered: Vec::new(),
            filtered_ids: Vec::new(),
            groups: Vec::new(),
            selected_group: None,
            art: Artwork::new(cc.egui_ctx.clone()),
            busy: false,
            busy_since: None,
            messages,
            message_shown: None,
            editor: None,
            source_text: String::new(),
            folder_rx: None,
            action: None,
            last_save: Instant::now(),
            saved: 0,
            last_desktop: Instant::now(),
            select_mode: false,
            dialog_picks: false,
            selected: HashSet::new(),
            anchor: None,
            visible: Vec::new(),
            list_ids: Vec::new(),
            pick_rx: None,
            fill_open: false,
            cover: None,
            fetch: None,
            logo: style::load_logo(&cc.egui_ctx),
            accent: style::accent(),
            accent_applied: style::accent(),
            panel_applied: style::panel(),
            fonts_applied,
            theme_applied: crate::theme::generation(),
            themes: Default::default(),
            backdrop: Default::default(),
            halo_slot: None,
            halo_now: None,
            halo_last: None,
            bars_now: None,
            bars_last: None,
            ambient_now: None,
            ambient_last: None,
            page_slot: None,
            grain: style::grain_texture(&cc.egui_ctx),
            spin: 0.0,
            spin_speed: 0.0,
            arm: 0.0,
            arm_velocity: 0.0,
            scrubbing: false,
            beat: 0.0,
            shown: (View::Tracks, None),
            shown_at: -10.0,
            fade: 1.0,
            shown_art: None,
            prev_art: None,
            art_changed_at: -10.0,
            reactive: Reactive::default(),
            viz: Default::default(),
            video: Default::default(),
            videos: skratch::video::Catalog::new(wake.clone()),
            lyrics: lyrics::Lookup::default(),
            photos,
            scratch_line: None,
            scratch_at: None,
            listed: None,
            list_hold: 0.0,
            panel_shown: None,
            panel_shown_at: 0.0,
            reveal: playing::Reveal::DONE,
            drawer: Default::default(),
            frame_at: Instant::now(),
            listen: Default::default(),
            suggest,
            excluded: Vec::new(),
            updates: Default::default(),
            open,
        };
        app.refresh_tools();
        app.start_themes();
        if !app.state.update_check_off && skratch::update::PACKAGED.is_none() {
            app.check_for_updates();
        }
        app
    }

    /// `base` with a hint of the cover's colour, unless the mood tint is off.
    fn mood(&self, base: Color32, amount: f32) -> Color32 {
        if self.state.look.mood {
            style::tint(base, self.accent, amount * style::theme().effects.mood)
        } else {
            base
        }
    }

    fn current(&self) -> Option<&Track> {
        self.state.queue.current_id().and_then(|id| self.track(id))
    }

    fn message(&mut self, text: String) {
        if self.messages.last() != Some(&text) {
            self.messages.push(text);
        }
        if self.messages.len() > 12 {
            self.messages.remove(0);
        }
    }

    fn command(&mut self, command: Command) {
        // temporary tracks are not the library's: nothing about them goes to it
        let Some(command) = command.without_temporary() else {
            return;
        };
        if self.service.commands.send(command).is_err() {
            self.message("The library worker has stopped. Restart Skratch to retry.".into());
        }
    }

    /// Sorts track indices by the chosen column.
    fn sort_indices(&self, indices: &mut [usize]) {
        // the lowercase text to compare, made once per track instead of once per comparison
        let mut keyed: Vec<(usize, String, String)> = indices
            .iter()
            .map(|&i| {
                let t = &self.tracks[i];
                let (first, second) = match self.state.sort {
                    Sort::Album => (t.album.to_lowercase(), t.album_artist.to_lowercase()),
                    Sort::Artist => (t.artist.to_lowercase(), t.album.to_lowercase()),
                    Sort::Title => (t.title.to_lowercase(), String::new()),
                    Sort::Year => (t.album.to_lowercase(), String::new()),
                    Sort::Filename | Sort::Recent | Sort::Plays | Sort::Rating => {
                        (String::new(), String::new())
                    }
                };
                (i, first, second)
            })
            .collect();
        keyed.sort_by(|(a, a1, a2), (b, b1, b2)| {
            let a = &self.tracks[*a];
            let b = &self.tracks[*b];
            let cmp = match self.state.sort {
                Sort::Album | Sort::Artist => a1.cmp(b1).then_with(|| a2.cmp(b2)),
                Sort::Title => a1.cmp(b1),
                Sort::Year => a.year.cmp(&b.year).then_with(|| a1.cmp(b1)),
                Sort::Filename => a.path.cmp(&b.path),
                Sort::Recent => a.last_played.cmp(&b.last_played),
                Sort::Plays => a.plays.cmp(&b.plays),
                Sort::Rating => a.rating.cmp(&b.rating),
            }
            .then_with(|| a.disc_number.cmp(&b.disc_number))
            .then_with(|| a.track_number.cmp(&b.track_number))
            .then_with(|| a.path.cmp(&b.path));
            if self.state.descending {
                cmp.reverse()
            } else {
                cmp
            }
        });
        for (slot, (i, ..)) in indices.iter_mut().zip(keyed) {
            *slot = i;
        }
    }

    fn start_action(&self, id: i64, queue_index: Option<usize>, context_index: usize) -> Action {
        if let Some(q) = queue_index {
            Action::Select(q)
        } else if matches!(self.view, View::Playlist(_)) {
            Action::StartPlaylist(context_index)
        } else if self.view == View::Playing {
            Action::StartScoped(id)
        } else if self.selected_group.is_none() {
            Action::StartLibrary(id)
        } else {
            Action::StartVisible(context_index)
        }
    }

    /// Every track id, in the library's sort order, ignoring any search.
    fn library_ids(&self) -> Vec<i64> {
        let mut all: Vec<usize> = (0..self.tracks.len()).collect();
        self.sort_indices(&mut all);
        all.into_iter().map(|i| self.tracks[i].id).collect()
    }

    fn rebuild(&mut self) {
        let selected = self
            .selected_group
            .and_then(|i| self.groups.get(i))
            .map(|g| (g.name.clone(), g.subtitle.clone()));
        let query = self.search.to_lowercase();
        self.filtered = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| self.state.show.keeps(t) && matches_query(t, &query))
            .map(|(i, _)| i)
            .collect();
        let mut filtered = std::mem::take(&mut self.filtered);
        self.sort_indices(&mut filtered);
        self.filtered_ids = filtered.iter().map(|i| self.tracks[*i].id).collect();
        self.filtered = filtered;
        // Names that differ only in capitalisation are one group, shown as first spelled.
        let mut groups: BTreeMap<(String, String), Group> = BTreeMap::new();
        for i in &self.filtered {
            let t = &self.tracks[*i];
            let (name, subtitle) = if self.view == View::Artists {
                (display(&t.artist, "Unknown artist"), "")
            } else {
                (
                    display(&t.album, "Unknown album"),
                    display(
                        if t.album_artist.is_empty() {
                            &t.artist
                        } else {
                            &t.album_artist
                        },
                        "Unknown artist",
                    ),
                )
            };
            groups
                .entry((name.to_lowercase(), subtitle.to_lowercase()))
                .or_insert_with(|| Group {
                    name: name.to_owned(),
                    subtitle: subtitle.to_owned(),
                    indices: Vec::new(),
                })
                .indices
                .push(*i);
        }
        self.groups = groups.into_values().collect();
        // Group order follows the selected track sort, including year and descending order.
        let ranks: HashMap<usize, usize> = self
            .filtered
            .iter()
            .enumerate()
            .map(|(rank, index)| (*index, rank))
            .collect();
        self.groups.sort_by_key(|g| {
            g.indices
                .first()
                .and_then(|i| ranks.get(i))
                .copied()
                .unwrap_or(usize::MAX)
        });
        if self.state.sort == Sort::Plays {
            by_total_plays(&mut self.groups, &self.tracks, self.state.descending);
        }
        self.selected_group = selected.and_then(|key| {
            self.groups.iter().position(|g| {
                (g.name.to_lowercase(), g.subtitle.to_lowercase())
                    == (key.0.to_lowercase(), key.1.to_lowercase())
            })
        });
    }

    fn start_current(&mut self, position: f64) {
        let Some(track) = self.current().cloned() else {
            return;
        };
        if self.player.is_none() {
            match Player::start(self.wake.clone()) {
                Ok(player) => {
                    self.player = Some(player);
                    self.listen.new_player();
                }
                Err(e) => {
                    self.message(format!("Cannot start playback: {e:#}"));
                    return;
                }
            }
        }
        let player = self.player.as_mut().unwrap();
        // a fade-in starts silent, so there is no burst before the first update
        let gain = listen::fade_gain(self.state.fade_secs, position, track.duration);
        let result = player
            .set_volume(self.state.volume)
            .and_then(|_| player.set_eq(&self.state.eq))
            .and_then(|_| player.set_loudness(self.state.loudness))
            .and_then(|_| player.set_fade(gain))
            .and_then(|_| player.load(&track.path));
        match result {
            Ok(()) => {
                // an end-of-file from the song just replaced may still be queued; it is not
                // this song's, so it must not move the queue on
                while let Ok(event) = player.events.try_recv() {
                    if !matches!(event, PlayerEvent::Ended) {
                        self.replay.push_back(event);
                    }
                }
                self.listen.restart();
                self.listen.gain = gain;
                self.loaded = true;
                self.playing = true;
                self.duration = track.duration;
                self.state.position = position;
                self.pending_seek = (position > 0.0).then_some(position);
            }
            Err(e) => {
                let _ = player.stop();
                self.playing = false;
                self.loaded = false;
                self.message(format!("Cannot play {}: {e:#}", track.path.display()));
            }
        }
        self.last_desktop = Instant::now() - Duration::from_secs(2);
    }

    /// Starts the queue from `source` at track `id`, falling back to the library when the
    /// track is not part of it.
    fn start_from(&mut self, id: i64, source: Source) {
        let (source, ids) = match source {
            Source::Tracks(ids) if ids.contains(&id) => (Source::Tracks(ids.clone()), ids),
            _ => (Source::Library, self.library_ids()),
        };
        let index = ids.iter().position(|v| *v == id).unwrap_or(0);
        self.state.source = source;
        self.state.queue.start(ids, index);
        self.start_current(0.0);
    }

    fn perform(&mut self, action: Action) {
        let result = match action {
            Action::StartVisible(index) => {
                let indices = self
                    .selected_group
                    .and_then(|i| self.groups.get(i))
                    .map(|g| &g.indices)
                    .unwrap_or(&self.filtered);
                let ids: Vec<i64> = indices.iter().map(|i| self.tracks[*i].id).collect();
                self.state.source = Source::Tracks(ids.clone());
                self.state.queue.start(ids, index);
                self.start_current(0.0);
                Ok(())
            }
            Action::StartLibrary(id) => {
                self.start_from(id, Source::Library);
                Ok(())
            }
            Action::StartPlaylist(row) => {
                if let View::Playlist(p) = self.view {
                    let ids = self.playlist_ids(p);
                    self.state.source = Source::Tracks(ids.clone());
                    self.state.queue.start(ids, row);
                    self.start_current(0.0);
                }
                Ok(())
            }
            Action::StartScoped(id) => {
                self.start_from(id, self.state.source.clone());
                Ok(())
            }
            Action::FindCover(ids) => {
                self.open_cover(ids);
                Ok(())
            }
            Action::Select(index) => {
                self.state.queue.select(index);
                self.start_current(0.0);
                Ok(())
            }
            Action::Pause => {
                if !self.loaded {
                    self.start_current(self.state.position);
                    Ok(())
                } else if let Some(player) = self.player.as_mut() {
                    let result = player.set_paused(self.playing);
                    if result.is_ok() {
                        self.playing = !self.playing;
                    }
                    result
                } else {
                    Ok(())
                }
            }
            Action::Next => {
                if self.state.queue.advance(false).is_some() {
                    self.start_current(0.0);
                } else {
                    self.stop();
                }
                Ok(())
            }
            Action::Previous => {
                if self.state.position > 3.0 {
                    return self.perform(Action::Seek(0.0));
                }
                if self.state.queue.previous().is_some() {
                    self.start_current(0.0);
                }
                Ok(())
            }
            Action::Stop => {
                self.stop();
                Ok(())
            }
            Action::Seek(position) => {
                self.state.position = if self.duration > 0.0 {
                    position.max(0.0).min(self.duration)
                } else {
                    position.max(0.0)
                };
                if self.loaded {
                    self.player.as_mut().unwrap().seek(self.state.position)
                } else {
                    Ok(())
                }
            }
            Action::Volume(volume) => {
                self.state.volume = volume.clamp(0.0, 100.0);
                if let Some(player) = self.player.as_mut() {
                    player.set_volume(self.state.volume)
                } else {
                    Ok(())
                }
            }
            Action::Eq(gains) => {
                self.state.eq = gains;
                match self.player.as_mut() {
                    Some(player) => player.set_eq(&gains),
                    None => Ok(()),
                }
            }
            Action::Edit(id) => {
                if let Some(i) = self.by_id.get(&id) {
                    let edit = MetadataEdit::from(&self.tracks[*i]);
                    self.editor = Some(Editor {
                        id,
                        year: edit.year.map(|n| n.to_string()).unwrap_or_default(),
                        track: edit.track_number.map(|n| n.to_string()).unwrap_or_default(),
                        disc: edit.disc_number.map(|n| n.to_string()).unwrap_or_default(),
                        edit,
                        error: String::new(),
                        saving: false,
                    });
                }
                Ok(())
            }
        };
        if let Err(e) = result {
            self.message(format!("Playback command failed: {e:#}"));
        }
        self.last_desktop = Instant::now() - Duration::from_secs(2);
    }

    fn stop(&mut self) {
        if let Some(mut player) = self.player.take()
            && let Err(e) = player.stop()
        {
            self.message(format!("Cannot stop playback: {e:#}"));
        }
        self.playing = false;
        self.loaded = false;
        self.state.position = 0.0;
        self.pending_seek = None;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.drain_events();
        self.keep_playing(ctx);
        self.art.drain(ctx);
    }

    /// Takes in what the library worker, the downloader and the folder picker have sent. Also
    /// run by the watcher while the window is minimised, so snapshots never pile up unread.
    fn drain_events(&mut self) {
        // the library listed its files again
        let mut fresh = false;
        while let Ok(event) = self.service.events.try_recv() {
            match event {
                Event::Busy(value) => {
                    self.busy = value;
                    self.busy_since = value.then(std::time::Instant::now);
                }
                Event::Message(message) => self.message(message),
                Event::Excluded(list) => self.excluded = list,
                Event::Edited(id) => {
                    if self.editor.as_ref().is_some_and(|editor| editor.id == id) {
                        self.editor = None;
                    }
                }
                Event::EditFailed(id, error) => {
                    if let Some(editor) = self.editor.as_mut().filter(|editor| editor.id == id) {
                        editor.error = error;
                        editor.saving = false;
                    } else {
                        self.message(error);
                    }
                }
                Event::Snapshot(sources, tracks) => {
                    fresh = true;
                    self.sources = sources;
                    self.tracks = tracks;
                    self.art.invalidate_changed();
                    self.listen.tidy = None;
                    self.by_id = self
                        .tracks
                        .iter()
                        .enumerate()
                        .map(|(i, t)| (t.id, i))
                        .collect();
                    let temps = self.open.temps.len();
                    self.state.queue.retain(|id| {
                        self.by_id.contains_key(&id)
                            || open::temp_index(id).is_some_and(|i| i < temps)
                    });
                    if self.loaded && self.state.queue.current_id().is_none() {
                        self.stop();
                    }
                    self.rebuild();
                    self.open_early();
                }
            }
        }
        while let Ok(event) = self.downloader.events.try_recv() {
            match event {
                DownloadEvent::Log(line) => {
                    self.download_status = line.clone();
                    self.download_log.push_back(line);
                    while self.download_log.len() > 60 {
                        self.download_log.pop_front();
                    }
                }
                DownloadEvent::Finished(path) => {
                    self.download_status = format!("Saved {}", path.display());
                    self.command(Command::Rescan);
                }
                DownloadEvent::Item { index, total } => {
                    if let Some(list) = &mut self.download_list {
                        list.item = Some((index, total));
                    }
                }
                DownloadEvent::Track { path, .. } => {
                    if let Some(list) = &mut self.download_list {
                        list.paths.push(path);
                        // every few seconds, so the songs appear while the rest still come
                        let due = list
                            .last_rescan
                            .is_none_or(|at| at.elapsed() > Duration::from_secs(4));
                        if due {
                            list.last_rescan = Some(Instant::now());
                            self.command(Command::Rescan);
                        }
                    }
                }
                DownloadEvent::PlaylistDone {
                    saved,
                    total,
                    skipped,
                    title,
                    ids,
                } => {
                    let name = if title.is_empty() {
                        "the playlist".to_owned()
                    } else {
                        format!("\u{201c}{title}\u{201d}")
                    };
                    let songs = |n: usize| format!("{n} {}", if n == 1 { "song" } else { "songs" });
                    let missing = total.saturating_sub(saved + skipped);
                    let mut status = if saved == 0 && skipped > 0 {
                        format!(
                            "Nothing new in {name}: all {} are already in your library.",
                            songs(skipped)
                        )
                    } else {
                        format!("Saved {} from {name}.", songs(saved))
                    };
                    if saved > 0 && skipped > 0 {
                        status.push_str(&format!(" {skipped} were already in your library."));
                    }
                    if missing > 0 {
                        status.push_str(&format!(" {missing} could not be downloaded."));
                    }
                    self.download_status = status;
                    if saved > 0 {
                        self.command(Command::Rescan);
                    }
                    match self.download_list.as_mut() {
                        Some(list) if list.make => list.done = Some((title, ids, Instant::now())),
                        _ => self.download_list = None,
                    }
                }
                DownloadEvent::Failed(error) => {
                    self.download_status = format!("Download failed: {error}");
                    self.end_download_list();
                }
                DownloadEvent::Cancelled => {
                    self.download_status = "Download cancelled.".into();
                    self.end_download_list();
                }
            }
        }
        self.settle_download_list(fresh);
        if let Some(rx) = self.folder_rx.as_ref() {
            match rx.try_recv() {
                Ok(path) => {
                    self.folder_rx = None;
                    if let Some(path) = path {
                        self.command(Command::Add(path));
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.folder_rx = None,
                _ => {}
            }
        }
    }

    /// Handles what playback is waiting on: events from mpv (a track ending starts the next
    /// one), the desktop's media keys and widget, and the periodic save. Runs every frame, and
    /// also from the watcher thread when frames stop coming. Returns whether something changed
    /// that a window showing the app should redraw for.
    fn keep_playing(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        loop {
            let event = self
                .replay
                .pop_front()
                .or_else(|| self.player.as_ref().and_then(|p| p.events.try_recv().ok()));
            let Some(event) = event else {
                break;
            };
            changed |= !matches!(event, PlayerEvent::Position(_));
            match event {
                PlayerEvent::Started => {
                    if let Some(position) = self.pending_seek.take() {
                        self.perform(Action::Seek(position));
                    }
                }
                PlayerEvent::Position(position) => {
                    if self.loaded && self.pending_seek.is_none() && position.is_finite() {
                        self.state.position = position.max(0.0);
                        self.listen.pos_at = Instant::now();
                    }
                }
                PlayerEvent::Duration(duration) => {
                    if duration.is_finite() {
                        self.duration = duration.max(0.0);
                    }
                }
                PlayerEvent::Paused(paused) => {
                    if self.loaded {
                        self.playing = !paused;
                    }
                }
                PlayerEvent::Volume(volume) => self.state.volume = volume.clamp(0.0, 100.0),
                PlayerEvent::Ended if self.loaded => {
                    if self.listen.sleep == Some(listen::Sleep::EndOfSong) {
                        self.listen.sleep = None;
                        self.stop();
                    } else if self.lyrics.editing.is_some() {
                        // never move on from the song whose lyrics are open for editing
                        self.start_current(0.0);
                    } else if let Some(next) = self.state.queue.advance(true) {
                        // mpv has already moved on to a song lined up for it
                        if self.listen.preloaded == Some(next) {
                            self.adopt_preloaded();
                        } else {
                            self.start_current(0.0);
                        }
                    } else {
                        self.stop();
                    }
                }
                PlayerEvent::Ended => {}
                PlayerEvent::Error(error) => {
                    self.message(error);
                    self.playing = false;
                    self.loaded = false;
                    self.player = None;
                }
            }
        }
        loop {
            let event = self.desktop.as_ref().and_then(|d| d.events.try_recv().ok());
            let Some(event) = event else {
                break;
            };
            changed = true;
            match event {
                MediaCommand::Play if !self.playing => self.perform(Action::Pause),
                MediaCommand::Pause if self.playing => self.perform(Action::Pause),
                MediaCommand::Toggle => self.perform(Action::Pause),
                MediaCommand::Next => self.perform(Action::Next),
                MediaCommand::Previous => self.perform(Action::Previous),
                MediaCommand::Stop => self.perform(Action::Stop),
                MediaCommand::SeekBy(seconds) => {
                    self.perform(Action::Seek(self.state.position + seconds))
                }
                MediaCommand::SeekTo(seconds) => self.perform(Action::Seek(seconds)),
                MediaCommand::SetVolume(volume) => self.perform(Action::Volume(volume)),
                MediaCommand::Open(uri) => self.open_args(vec![uri]),
                MediaCommand::Raise => ctx.send_viewport_cmd(egui::ViewportCommand::Focus),
                MediaCommand::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            }
        }
        if self.last_desktop.elapsed() >= Duration::from_secs(1) {
            let track = if self.loaded {
                self.current().cloned()
            } else {
                None
            };
            if let Some(desktop) = self.desktop.as_mut()
                && let Err(e) = desktop.update(
                    track.as_ref(),
                    self.playing,
                    self.state.position,
                    self.state.volume,
                )
            {
                self.message(format!("Desktop controls: {e:#}"));
            }
            self.last_desktop = Instant::now();
        }
        if self.last_save.elapsed() >= Duration::from_secs(5) {
            self.save();
            self.last_save = Instant::now();
        }
        self.open_poll(ctx);
        self.playback_tick(ctx);
        self.suggest_tick(ctx);
        changed
    }

    fn save(&mut self) {
        if let Err(e) = self.save_kept() {
            self.message(format!("Cannot save playback state: {e:#}"));
        }
    }

    fn pick_folder(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.folder_rx = Some(rx);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let folder = rfd::FileDialog::new()
                .set_title("Add a music folder")
                .pick_folder();
            let _ = tx.send(folder);
            wake();
        });
    }

    /// Switches the main area to another page, dropping the selection.
    fn show_view(&mut self, view: View) {
        // Settings a second time, from the gear or the sidebar, goes back to where it was opened
        let view = match (self.view, view) {
            (View::Settings, View::Settings) => self.before_settings,
            (from, View::Settings) => {
                self.before_settings = from;
                view
            }
            _ => view,
        };
        self.view = view;
        self.selected_group = None;
        self.selected.clear();
        self.rebuild();
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let theme = style::theme();
        let fill = self.mood(style::sidebar(), 0.05);
        let floating = theme.layout.floating_panels;
        let left = theme.layout.sidebar == crate::theme::Side::Left;
        // a floating sidebar is a card inset from the window's edge and from the player bar
        let gap = if floating {
            theme.layout.panel_gap
        } else {
            0.0
        };
        let radius = if floating {
            theme.shape.panel_radius
        } else {
            0
        };
        let card = if floating || theme.glass.enabled {
            style::glass_frame(fill, CornerRadius::same(radius))
        } else {
            Frame::side_top_panel(ui.style()).fill(fill)
        }
        .inner_margin(Margin::same(14));
        let g = gap as i8;
        let margin = Margin {
            left: if left { g } else { 0 },
            right: if left { 0 } else { g },
            top: 0,
            bottom: g,
        };
        let (frame, card) = style::panel_frames(card, margin, floating);
        let panel = if left {
            egui::SidePanel::left("library-sidebar")
        } else {
            egui::SidePanel::right("library-sidebar")
        };
        panel
            .default_width(215.0 + gap)
            .width_range(190.0 + gap..=300.0 + gap)
            .show_separator_line(!floating)
            .frame(frame)
            .show_inside(ui, |ui| {
                style::in_card(ui, card, |ui| {
                    let card = ui.max_rect().expand(14.0);
                    self.frost(ui, card, radius);
                    style::glass_shine(ui.painter(), card, f32::from(radius));
                    // a short window or screen would otherwise cut the lower entries off
                    style::scroll()
                        .id_salt("sidebar-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.sidebar_entries(ui));
                });
            });
    }

    fn sidebar_entries(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        section(ui, "BROWSE", false);
        for view in [
            View::Tracks,
            View::Albums,
            View::Artists,
            View::Queue,
            View::Playing,
            View::Downloads,
            View::Tidy,
            View::Settings,
        ] {
            if ui
                .selectable_label(
                    self.view == view,
                    RichText::new(format!("{}  {}", view.icon(), view.title())).size(16.0),
                )
                .clicked()
            {
                self.show_view(view);
            }
        }
        section(ui, "PLAYLISTS", true);
        let names: Vec<String> = self
            .state
            .playlists
            .iter()
            .map(|p| p.name.clone())
            .collect();
        for (i, name) in names.iter().enumerate() {
            let name = display(name, "Untitled playlist");
            if ui
                .selectable_label(
                    self.view == View::Playlist(i),
                    RichText::new(format!("{}  {name}", View::Playlist(i).icon())).size(16.0),
                )
                .clicked()
            {
                self.view = View::Playlist(i);
                self.selected_group = None;
                self.selected.clear();
                self.rebuild();
            }
        }
        if ui.small_button("+ New playlist").clicked() {
            self.state.playlists.push(Playlist {
                name: "New playlist".into(),
                ids: Vec::new(),
            });
            self.view = View::Playlist(self.state.playlists.len() - 1);
            self.selected.clear();
            self.rebuild();
        }
        section(ui, "MUSIC FOLDERS", true);
        let mut remove = None;
        style::scroll()
            .id_salt("sources")
            .max_height(180.0)
            .show(ui, |ui| {
                for path in &self.sources {
                    ui.horizontal(|ui| {
                        ui.label(
                            path.file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy(),
                        )
                        .on_hover_text(path.display().to_string());
                        if ui
                            .small_button("x")
                            .on_hover_text("Remove source from library. Files are kept.")
                            .clicked()
                        {
                            remove = Some(path.clone());
                        }
                    });
                }
            });
        if let Some(path) = remove {
            self.command(Command::Remove(path));
        }
        if ui
            .add_enabled(
                self.folder_rx.is_none(),
                egui::Button::new("+ Choose folder"),
            )
            .clicked()
        {
            self.pick_folder();
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.source_text)
                .hint_text("Or paste an absolute path")
                .desired_width(f32::INFINITY),
        );
        if ui
            .add_enabled(
                !self.source_text.trim().is_empty(),
                egui::Button::new("Add path"),
            )
            .clicked()
        {
            let path = PathBuf::from(self.source_text.trim());
            self.command(Command::Add(path));
            self.source_text.clear();
        }
        section(ui, "LIBRARY", true);
        ui.label(RichText::new(format!("{} tracks", self.tracks.len())).color(style::cream()));
        // Quick background rescans would otherwise flash the spinner and shift the layout.
        let busy_delay = std::time::Duration::from_millis(300);
        let slow = self.busy_since.is_some_and(|t| t.elapsed() > busy_delay);
        if self.busy && !slow {
            ui.ctx().request_repaint_after(busy_delay);
        }
        if slow {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Updating library...");
            });
        }
        if ui
            .add_enabled(!slow, egui::Button::new("Refresh library"))
            .clicked()
        {
            self.command(Command::Refresh);
        }
        ui.label(
            RichText::new("Folders update automatically.")
                .small()
                .weak(),
        );
        section(ui, "SETTINGS", true);
        for group in settings::groups(settings::Place::Sidebar) {
            ui.collapsing(group.title(), |ui| {
                self.compact_group(ui, settings::Place::Sidebar, group);
            });
        }
        if ui.button("Run setup again").clicked() {
            self.open_setup(false);
        }
    }

    /// Eases the record, tonearm and accent colour towards their targets for this frame.
    fn animate(&mut self, ctx: &egui::Context) {
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        let ease = |value: &mut f32, target: f32, rate: f32| {
            *value += (target - *value) * (1.0 - (-rate * dt).exp());
        };
        let effects = self.state.effects.clone();
        let playing = if self.playing { 1.0 } else { 0.0 };
        let scrubbing = self.scrubbing && effects.scratch();
        ease(&mut self.spin_speed, playing, 2.5);
        // 33 1/3 rpm, but not while the record is in the user's hand
        if !scrubbing {
            self.spin = (self.spin + self.spin_speed * 3.49 * dt) % std::f32::consts::TAU;
        }
        let lowered = if self.playing && !(self.scrubbing && effects.needle()) {
            1.0
        } else {
            0.0
        };
        if effects.needle() {
            // a spring: dropping onto the record overshoots a little and settles, lifting does not
            let (stiffness, damping) = if lowered > 0.5 {
                (140.0, 14.0)
            } else {
                (90.0, 19.0)
            };
            self.arm_velocity +=
                ((lowered - self.arm) * stiffness - self.arm_velocity * damping) * dt;
            self.arm += self.arm_velocity * dt;
        } else {
            self.arm_velocity = 0.0;
            ease(&mut self.arm, playing, 3.0);
        }
        self.scrubbing = false;
        let now = ctx.input(|i| i.time);
        let art_path = self.current().and_then(|t| t.artwork.clone());
        if art_path != self.shown_art {
            self.prev_art = self.shown_art.take();
            self.shown_art = art_path;
            self.art_changed_at = now;
        }
        if now - self.art_changed_at > 0.5 {
            self.prev_art = None;
        } else {
            ctx.request_repaint();
        }
        if let Some(path) = self.current().map(|t| t.path.clone()) {
            self.beat = self
                .reactive
                .level(ctx, &path, self.state.position, self.playing);
        } else {
            self.beat = 0.0;
        }
        let target = match self.current() {
            Some(t) => match t.artwork.as_deref() {
                // Hold the current colour while the cover loads instead of detouring via the seed hue.
                Some(path) if self.art.loading(path) => self.accent,
                path => path
                    .and_then(|path| self.art.accent(path))
                    .unwrap_or_else(|| style::seed_color(&format!("{}{}", t.artist, t.album))),
            },
            None => style::accent(),
        };
        let target = if style::theme().colors.follow_cover {
            target
        } else {
            style::accent()
        };
        self.accent = self.accent.lerp_to_gamma(target, 1.0 - (-6.0 * dt).exp());
        let close = |a: Color32, b: Color32| {
            a.r()
                .abs_diff(b.r())
                .max(a.g().abs_diff(b.g()))
                .max(a.b().abs_diff(b.b()))
                < 2
        };
        if close(self.accent, target) {
            self.accent = target;
        }
        let fonts = (self.state.look.fonts, style::theme().fonts.clone());
        if fonts != self.fonts_applied {
            self.fonts_applied = fonts;
            for error in style::fonts(ctx, self.fonts_applied.0) {
                self.message(format!("Theme font not used: {error}"));
            }
        }
        let panel = self.mood(style::panel(), 0.04);
        let generation = crate::theme::generation();
        if self.accent != self.accent_applied
            || panel != self.panel_applied
            || generation != self.theme_applied
        {
            style::apply(ctx, self.accent, panel);
            self.accent_applied = self.accent;
            self.panel_applied = panel;
            self.theme_applied = generation;
            ctx.request_repaint();
        }
        style::fit(ctx);
        if self.spin_speed > 0.005
            || (self.arm - lowered).abs() > 0.002
            || self.arm_velocity.abs() > 0.002
        {
            ctx.request_repaint();
        }
    }

    fn title_bar(&mut self, ui: &mut egui::Ui, radius: u8) {
        let scratch = self
            .scratch_at
            .map(|at| (ui.input(|i| i.time) - at) as f32 / style::SCRATCH_SECS);
        let now = self.current().map(now_line).unwrap_or_default();
        let frame = Frame::new()
            .fill(self.mood(style::title(), 0.05))
            .corner_radius(CornerRadius {
                nw: radius,
                ne: radius,
                sw: 0,
                se: 0,
            });
        let settings_open = self.view == View::Settings;
        let buttons_right = self.state.look.buttons_right;
        let gear = egui::TopBottomPanel::top("titlebar")
            .exact_height(44.0)
            .show_separator_line(!style::theme().layout.floating_panels)
            .frame(frame)
            .show_inside(ui, |ui| {
                style::title_bar(
                    ui,
                    &self.logo,
                    self.accent,
                    &now,
                    scratch,
                    settings_open,
                    buttons_right,
                )
            })
            .inner;
        if gear {
            self.show_view(View::Settings);
        }
    }

    /// How far the new cover has faded in (0 to 1), and the previous cover's texture and backdrop
    /// while it is still fading out.
    fn crossfade(
        &mut self,
        ctx: &egui::Context,
    ) -> (f32, Option<egui::TextureId>, Option<egui::TextureId>) {
        if !self.state.effects.transitions() || self.prev_art.is_none() {
            return (1.0, None, None);
        }
        let t = ((ctx.input(|i| i.time) - self.art_changed_at) / 0.4).clamp(0.0, 1.0) as f32;
        let eased = t * t * (3.0 - 2.0 * t);
        let old = self.prev_art.clone();
        let texture = old.as_deref().and_then(|path| self.art.texture(path));
        let glow = old.as_deref().and_then(|path| self.art.glow(path));
        (eased, texture, glow)
    }

    fn player_bar(&mut self, ui: &mut egui::Ui, radius: u8) {
        let track = self.current().cloned();
        if let Some(track) = &track {
            self.reactive.track(ui.ctx(), &track.path);
        }
        let accent = self.accent;
        let art = track
            .as_ref()
            .and_then(|t| t.artwork.as_deref())
            .and_then(|path| self.art.texture(path));
        let glow = track
            .as_ref()
            .and_then(|t| t.artwork.as_deref())
            .and_then(|path| self.art.glow(path));
        let label = track.as_ref().map_or(accent, |t| {
            style::seed_color(&format!("{}{}", t.artist, t.album))
        });
        let (art_mix, old_art, old_glow) = self.crossfade(ui.ctx());
        let progress = (self.state.position / self.duration.max(1.0)).clamp(0.0, 1.0) as f32;
        let theme = style::theme();
        let floating = theme.layout.floating_panels;
        // floating, the bar is a card of its own, inset from the window's edges
        let gap = if floating {
            theme.layout.panel_gap
        } else {
            0.0
        };
        let round = if floating {
            CornerRadius::same(theme.shape.player_radius)
        } else {
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: radius,
                se: radius,
            }
        };
        let fill = self.mood(style::bar(), 0.06);
        let card = if floating || theme.glass.enabled {
            style::glass_frame(fill, round)
        } else {
            Frame::new().fill(fill).corner_radius(round)
        }
        .inner_margin(Margin::symmetric(18, 10));
        let g = gap as i8;
        let margin = Margin {
            left: g,
            right: g,
            top: 0,
            bottom: g,
        };
        let (frame, card) = style::panel_frames(card, margin, floating);
        let panel = egui::TopBottomPanel::bottom("player")
            .exact_height(136.0 + gap)
            .show_separator_line(!floating)
            .frame(frame)
            .show_inside(ui, |ui| {
                style::in_card(ui, card, |ui| {
                    // the playing cover, shrunk and stretched over the whole bar
                    let bar = ui.max_rect().expand2(egui::vec2(18.0, 10.0));
                    self.frost(ui, bar, round.nw);
                    let mood = theme.effects.mood;
                    match glow {
                        Some(glow) => {
                            egui::Image::new((glow, bar.size()))
                                .tint(Color32::from_white_alpha((70.0 * mood * art_mix) as u8))
                                .corner_radius(round)
                                .paint_at(ui, bar);
                            if let Some(old) = old_glow {
                                egui::Image::new((old, bar.size()))
                                    .tint(Color32::from_white_alpha(
                                        (70.0 * mood * (1.0 - art_mix)) as u8,
                                    ))
                                    .corner_radius(round)
                                    .paint_at(ui, bar);
                            }
                        }
                        // no cover: wash the bar with the track's own colour instead
                        None if track.is_some() => {
                            ui.painter()
                                .rect_filled(bar, round, label.gamma_multiply(0.08 * mood));
                        }
                        None => {}
                    }
                    style::glass_shine(ui.painter(), bar, f32::from(round.nw));
                    ui.horizontal(|ui| {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(160.0, 112.0), egui::Sense::click());
                        let response = response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Open Now playing  (right-click for options)");
                        if response.clicked() {
                            self.view = View::Playing;
                            self.selected_group = None;
                            self.selected.clear();
                            self.rebuild();
                        }
                        if let Some(track) = &track {
                            egui::Popup::context_menu(&response)
                                .show(|ui| self.track_actions(ui, &[track.id], true));
                        }
                        let center = egui::pos2(rect.left() + 56.0, rect.center().y);
                        style::record_fading(
                            ui.painter(),
                            center,
                            52.0,
                            art,
                            old_art.map(|id| (id, 1.0 - art_mix)),
                            label,
                            self.spin,
                        );
                        style::tonearm(
                            ui.painter(),
                            egui::pos2(rect.left() + 148.0, rect.top() + 2.0),
                            self.arm,
                            progress,
                            accent,
                            1.0,
                        );
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(
                                                track
                                                    .as_ref()
                                                    .map(|t| rtl_display(&t.title))
                                                    .unwrap_or("Choose something to play".into()),
                                            )
                                            .size(19.0)
                                            .strong()
                                            .color(style::cream()),
                                        )
                                        .truncate(),
                                    );
                                    ui.label(
                                        RichText::new(
                                            track
                                                .as_ref()
                                                .map(|t| shown(&t.artist, "Unknown artist"))
                                                .unwrap_or("Skratch".into()),
                                        )
                                        .size(14.0)
                                        .color(accent),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().slider_width = 110.0;
                                        let mut volume = self.state.volume;
                                        // Three widgets, not one `Slider::text`: the slider puts
                                        // its value and text in a row of its own, which sat a few
                                        // pixels below the EQ and Sleep buttons.
                                        let slider = ui.add(
                                            egui::Slider::new(&mut volume, 0.0..=100.0)
                                                .show_value(false),
                                        );
                                        let value = ui.add(
                                            egui::DragValue::new(&mut volume)
                                                .range(0.0..=100.0)
                                                .max_decimals(0),
                                        );
                                        let label = ui.label("Volume");
                                        let slider = slider.labelled_by(label.id)
                                            | value.labelled_by(label.id)
                                            | label;
                                        // scroll wheel: about 2 points per notch
                                        let wheel = if slider.hovered() {
                                            ui.input(|i| i.raw_scroll_delta.y)
                                        } else {
                                            0.0
                                        };
                                        if wheel != 0.0 {
                                            volume = (volume + f64::from(wheel) / 40.0)
                                                .clamp(0.0, 100.0);
                                        }
                                        if slider.changed() || wheel != 0.0 {
                                            self.action = Some(Action::Volume(volume));
                                        }
                                        self.eq_button(ui);
                                        self.sleep_button(ui);
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            let layout = egui::Layout::left_to_right(egui::Align::Center);
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), 46.0),
                                layout,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let shuffle = self.state.queue.shuffle;
                                    if style::toggle_button(
                                        ui,
                                        style::Toggle::Shuffle,
                                        30.0,
                                        shuffle.then_some(accent),
                                    )
                                    .on_hover_text(if shuffle {
                                        "Shuffle: on"
                                    } else {
                                        "Shuffle: off"
                                    })
                                    .clicked()
                                    {
                                        self.state.queue.set_shuffle(!shuffle);
                                    }
                                    if style::icon_button(ui, Icon::Prev, 34.0, None, true)
                                        .clicked()
                                    {
                                        self.action = Some(Action::Previous);
                                    }
                                    let icon = if self.state.effects.transitions() {
                                        Icon::Morph(ui.ctx().animate_bool_with_time(
                                            egui::Id::new("play-morph"),
                                            self.playing,
                                            0.18,
                                        ))
                                    } else if self.playing {
                                        Icon::Pause
                                    } else {
                                        Icon::Play
                                    };
                                    if style::icon_button(
                                        ui,
                                        icon,
                                        46.0,
                                        Some(accent),
                                        track.is_some(),
                                    )
                                    .clicked()
                                    {
                                        self.action = Some(Action::Pause);
                                    }
                                    if style::icon_button(ui, Icon::Next, 34.0, None, true)
                                        .clicked()
                                    {
                                        self.action = Some(Action::Next);
                                    }
                                    let repeat = self.state.queue.repeat;
                                    let (toggle, hint) = match repeat {
                                        Repeat::Off => (style::Toggle::Repeat, "Repeat: off"),
                                        Repeat::All => (style::Toggle::Repeat, "Repeat: all"),
                                        Repeat::One => (style::Toggle::RepeatOne, "Repeat: one"),
                                    };
                                    if style::toggle_button(
                                        ui,
                                        toggle,
                                        30.0,
                                        (repeat != Repeat::Off).then_some(accent),
                                    )
                                    .on_hover_text(hint)
                                    .clicked()
                                    {
                                        self.state.queue.repeat = match repeat {
                                            Repeat::Off => Repeat::All,
                                            Repeat::All => Repeat::One,
                                            Repeat::One => Repeat::Off,
                                        };
                                    }
                                    ui.add_space(10.0);
                                    ui.label(time(self.state.position));
                                    ui.add_space(4.0);
                                    // reserve room for the duration label after the grooves
                                    let width = (ui.available_width() - 56.0).max(60.0);
                                    ui.allocate_ui(egui::vec2(width, 30.0), |ui| {
                                        let life =
                                            self.state.effects.seek_life().then_some(self.beat);
                                        let seek = style::groove_seek(
                                            ui,
                                            self.state.position,
                                            self.duration,
                                            self.reactive.peaks(),
                                            accent,
                                            life,
                                        );
                                        if let Some(position) = seek.to {
                                            self.action = Some(Action::Seek(position));
                                        }
                                        if seek.dragging {
                                            self.scrubbing = true;
                                            if self.state.effects.scratch() {
                                                // about one turn for every 90 points of drag
                                                self.spin += seek.drag_dx * 0.07;
                                            }
                                        }
                                    });
                                    ui.label(time(self.duration));
                                },
                            );
                        });
                    });
                })
            });
        if self.state.look.depth && !floating {
            // a light edge along the top of the bar, and a shadow cast upwards
            let top = panel.response.rect.top();
            let width = panel.response.rect.x_range();
            let p = ui.painter();
            for i in 0..4 {
                let rect = egui::Rect::from_x_y_ranges(
                    width,
                    top - 4.0 * (i + 1) as f32..=top - 4.0 * i as f32,
                );
                p.rect_filled(rect, 0.0, Color32::from_black_alpha(10));
            }
            p.hline(
                width,
                top + 0.5,
                egui::Stroke::new(1.0_f32, Color32::from_white_alpha(14)),
            );
        }
    }

    /// "Select" toggle plus the batch actions, shown above any track list. `ids` are the visible tracks.
    /// The "EQ" button in the player bar and the ten-band panel it opens.
    fn eq_button(&mut self, ui: &mut egui::Ui) {
        const PRESETS: [(&str, [f32; 10]); 5] = [
            ("Flat", [0.0; 10]),
            (
                "Bass boost",
                [6.0, 5.0, 4.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ),
            (
                "Treble boost",
                [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 4.0, 5.0, 6.0],
            ),
            (
                "Vocal",
                [-2.0, -2.0, -1.0, 1.0, 3.0, 3.0, 2.0, 0.0, -1.0, -2.0],
            ),
            ("Rock", [4.0, 3.0, 2.0, 0.0, -1.0, -1.0, 1.0, 3.0, 4.0, 4.0]),
        ];
        let mut eq = self.state.eq;
        let flat = eq.iter().all(|g| g.abs() < 0.05);
        let label = RichText::new("EQ").color(if flat { style::cream() } else { self.accent });
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        egui::containers::menu::MenuButton::new(label)
            .config(config)
            .ui(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Preset");
                    for (name, gains) in PRESETS {
                        if ui.selectable_label(eq == gains, name).clicked() {
                            eq = gains;
                        }
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 130.0;
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (i, hz) in EQ_BANDS.iter().enumerate() {
                        // a fixed-width column: `vertical_centered` would take the whole popup
                        ui.allocate_ui_with_layout(
                            egui::vec2(34.0, 190.0),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Slider::new(&mut eq[i], -12.0..=12.0)
                                        .vertical()
                                        .show_value(false),
                                );
                                let name = if *hz >= 1000 {
                                    format!("{}k", hz / 1000)
                                } else {
                                    hz.to_string()
                                };
                                ui.label(RichText::new(name).small().weak());
                                ui.label(RichText::new(format!("{:+.0}", eq[i])).small());
                            },
                        );
                    }
                });
            });
        if eq != self.state.eq {
            self.action = Some(Action::Eq(eq));
        }
    }

    /// A playlist download ended early: what already came stays, and is listed.
    fn end_download_list(&mut self) {
        if let Some(list) = self.download_list.take()
            && !list.paths.is_empty()
        {
            self.command(Command::Rescan);
            self.download_status
                .push_str(" Songs already saved stay in the library.");
        }
    }

    /// Makes the Skratch playlist of a finished playlist download once the library lists its
    /// files (or, if one never shows up, without it after a while). A playlist of the same name
    /// gets the new songs added instead of a second copy.
    fn settle_download_list(&mut self, fresh: bool) {
        let Some(list) = &self.download_list else {
            return;
        };
        let Some((title, order, since)) = list.done.clone() else {
            return;
        };
        let late = since.elapsed() > Duration::from_secs(20);
        if !fresh && !late {
            return;
        }
        // downloaded files are named after the item's id, so the id finds the song
        let stem =
            |path: &std::path::Path| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        let by_stem: HashMap<String, i64> = self
            .tracks
            .iter()
            .filter_map(|track| Some((stem(&track.path)?, track.id)))
            .collect();
        let waiting = list
            .paths
            .iter()
            .filter_map(|path| stem(path))
            .any(|id| !by_stem.contains_key(&id));
        if waiting && !late {
            return;
        }
        self.download_list = None;
        let ids: Vec<i64> = order
            .iter()
            .filter_map(|id| by_stem.get(id))
            .copied()
            .collect();
        if ids.is_empty() {
            return;
        }
        let name = if title.is_empty() {
            "Downloaded playlist".to_owned()
        } else {
            title
        };
        let at = self.state.playlists.iter().position(|p| p.name == name);
        let at = at.unwrap_or_else(|| {
            self.state.playlists.push(Playlist {
                name: name.clone(),
                ids: Vec::new(),
            });
            self.state.playlists.len() - 1
        });
        self.add_to_playlist(at, &ids);
        self.message(format!(
            "Playlist \u{201c}{name}\u{201d} has the {} songs from the link.",
            ids.len()
        ));
    }

    /// The playlist's tracks that are still in the library.
    fn playlist_ids(&self, p: usize) -> Vec<i64> {
        self.state.playlists.get(p).map_or_else(Vec::new, |list| {
            list.ids
                .iter()
                .copied()
                .filter(|id| self.by_id.contains_key(id))
                .collect()
        })
    }

    /// The selected tracks in the order they are listed.
    fn selected_ids(&self) -> Vec<i64> {
        if self.visible.is_empty() {
            self.tracks
                .iter()
                .map(|t| t.id)
                .filter(|id| self.selected.contains(id))
                .collect()
        } else {
            self.visible
                .iter()
                .copied()
                .filter(|id| self.selected.contains(id))
                .collect()
        }
    }

    fn add_to_playlist(&mut self, p: usize, ids: &[i64]) {
        if let Some(list) = self.state.playlists.get_mut(p) {
            for id in ids {
                // never a temporary track: playlists are saved
                if *id > 0 && !list.ids.contains(id) {
                    list.ids.push(*id);
                }
            }
        }
    }

    /// "Add to playlist" submenu contents: each playlist, or a new one.
    fn playlist_menu(&mut self, ui: &mut egui::Ui, ids: &[i64]) {
        for i in 0..self.state.playlists.len() {
            let name = display(&self.state.playlists[i].name, "Untitled playlist").to_owned();
            if ui.button(name).clicked() {
                self.add_to_playlist(i, ids);
                ui.close();
            }
        }
        if ui.button("+ New playlist").clicked() {
            self.state.playlists.push(Playlist {
                name: "New playlist".into(),
                ids: Vec::new(),
            });
            let last = self.state.playlists.len() - 1;
            self.add_to_playlist(last, ids);
            ui.close();
        }
    }

    fn playlist_ui(&mut self, ui: &mut egui::Ui, p: usize) {
        if p >= self.state.playlists.len() {
            self.view = View::Tracks;
            self.rebuild();
            return;
        }
        ui.add_space(10.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.state.playlists[p].name)
                .font(egui::TextStyle::Heading)
                .hint_text("Playlist name")
                .desired_width(360.0)
                .frame(false),
        );
        let ids = self.playlist_ids(p);
        ui.horizontal(|ui| {
            ui.label(format!("{} tracks", ids.len()));
            if ui
                .add_enabled(!ids.is_empty(), egui::Button::new("Play all"))
                .clicked()
            {
                self.action = Some(Action::StartPlaylist(0));
            }
            ui.menu_button("Delete playlist", |ui| {
                if ui.button("Yes, delete it").clicked() {
                    self.state.playlists.remove(p);
                    self.view = View::Tracks;
                    self.rebuild();
                    ui.close();
                }
            });
            if !self.selected.is_empty() && ui.button("Remove selected").clicked() {
                let gone = self.selected.clone();
                self.state.playlists[p].ids.retain(|id| !gone.contains(id));
                self.selected.clear();
            }
        });
        self.select_bar(ui, ids.clone());
        if ids.is_empty() {
            ui.add_space(20.0);
            ui.label("Empty. Right-click a track and choose Add to playlist, or select several tracks and use the Add to playlist button.");
            return;
        }
        let rows: Vec<usize> = ids
            .iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .collect();
        style::scroll()
            .id_salt(("playlist", p))
            .show_rows(ui, 40.0, rows.len(), |ui, range| {
                for r in range {
                    self.track_row(ui, rows[r], None, r);
                }
            });
    }

    /// Asks for an image file; `poll_pick` applies it to the selected tracks.
    fn pick_cover_file(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.pick_rx = Some(rx);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let chosen = rfd::FileDialog::new()
                .set_title("Choose a cover image")
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file();
            let _ = tx.send(chosen.map(|path| read_cover_file(&path)).transpose());
            wake();
        });
    }

    fn poll_pick(&mut self) {
        let Some(result) = self.pick_rx.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.pick_rx = None;
        match result {
            Ok(Some(bytes)) => {
                let ids = self
                    .tracks
                    .iter()
                    .map(|t| t.id)
                    .filter(|id| self.selected.contains(id))
                    .collect();
                self.command(Command::SetCover(ids, bytes, self.state.embed_cover));
                self.select_mode = false;
                self.selected.clear();
            }
            Ok(None) => {}
            Err(error) => self.message(format!("Could not use that cover: {error}")),
        }
    }

    /// What can be done with tracks, shared by the Select bar (`menu` false, as buttons) and the
    /// right-click menu (`menu` true), so both always offer the same things.
    /// An "Actions" button that opens the track menu for `ids`, for bars too narrow to lay the
    /// whole menu out in a row.
    pub(super) fn actions_button(&mut self, ui: &mut egui::Ui, ids: &[i64]) {
        let button = ui.button("Actions...");
        egui::Popup::menu(&button).show(|ui| self.track_actions(ui, ids, true));
    }

    fn track_actions(&mut self, ui: &mut egui::Ui, ids: &[i64], menu: bool) {
        // what these do is for the library's songs, not the temporary ones
        let ids: &[i64] = &ids.iter().copied().filter(|id| *id > 0).collect::<Vec<_>>();
        let some = !ids.is_empty();
        // the dialogs below work on the selection, so make it exactly these tracks
        let select = |this: &mut Self| {
            this.selected = ids.iter().copied().collect();
            // select mode is only ever turned on by the user
            this.dialog_picks = !this.select_mode;
        };
        let mut done = false;
        if ids.len() == 1
            && ui
                .add_enabled(some, egui::Button::new("Edit tags / filename"))
                .clicked()
        {
            self.action = Some(Action::Edit(ids[0]));
            done = true;
        }
        if ui
            .add_enabled(some, egui::Button::new("Add to queue"))
            .clicked()
        {
            for id in ids {
                self.state.queue.enqueue(*id);
            }
            done = true;
        }
        ui.add_enabled_ui(some, |ui| {
            ui.menu_button("Add to playlist", |ui| self.playlist_menu(ui, ids));
            ui.menu_button("Rate", |ui| self.rate_menu(ui, ids));
        });
        let free = some && !self.job_running();
        if ui
            .add_enabled(
                free && self.state.lyrics_online,
                egui::Button::new("Find lyrics"),
            )
            .on_hover_text("Look up lyrics for every one of these songs in the background, using the services ticked in the settings. Turn on \"Look up lyrics online\" first.")
            .clicked()
        {
            self.lyrics_job(ids, false);
            done = true;
        }
        if ui
            .add_enabled(free, egui::Button::new("Save lyrics into files"))
            .on_hover_text("Write the lyrics Skratch already holds for these songs into the audio files' own tags, so other players show them too.")
            .clicked()
        {
            self.lyrics_job(ids, true);
            done = true;
        }
        if ui
            .add_enabled(
                some && self.pick_rx.is_none(),
                egui::Button::new("Set cover from image..."),
            )
            .on_hover_text("Use one image as the cover of every selected track")
            .clicked()
        {
            select(self);
            self.pick_cover_file();
            done = true;
        }
        if ui
            .add_enabled(some, egui::Button::new("Fix tags from filenames..."))
            .clicked()
        {
            select(self);
            self.fill_open = true;
            done = true;
        }
        if ui
            .add_enabled(
                some && self.fetch.is_none(),
                egui::Button::new("Fetch metadata..."),
            )
            .clicked()
        {
            select(self);
            self.open_fetch();
            done = true;
        }
        if ui
            .add_enabled(some, egui::Button::new("Find cover online..."))
            .clicked()
        {
            self.action = Some(Action::FindCover(ids.to_vec()));
            done = true;
        }
        if menu {
            ui.separator();
        }
        if ui
            .add_enabled(some, egui::Button::new("Remove from library"))
            .on_hover_text("Take these songs out of Skratch and keep scans from finding them again. The files stay on the disk; Tidy up > Excluded brings them back.")
            .clicked()
        {
            self.command(Command::Exclude(ids.to_vec()));
            self.selected.clear();
            done = true;
        }
        let deleted = ui
            .add_enabled_ui(some, |ui| {
                ui.menu_button("Delete files...", |ui| {
                    ui.set_max_width(280.0);
                    let what = if ids.len() == 1 {
                        "the file".to_owned()
                    } else {
                        format!("{} files", ids.len())
                    };
                    ui.label(format!(
                    "This will delete {what} from the disk. This CAN NOT be undone. Are you sure?"
                ));
                    let mut yes = false;
                    ui.horizontal(|ui| {
                        let red = egui::Color32::from_rgb(235, 100, 90);
                        if ui.button(RichText::new("Yes, delete").color(red)).clicked() {
                            yes = true;
                            ui.close();
                        }
                        if ui.button("No").clicked() {
                            ui.close();
                        }
                    });
                    yes
                })
                .inner
                .unwrap_or(false)
            })
            .inner;
        if deleted {
            self.command(Command::Delete(ids.to_vec()));
            self.selected.clear();
            done = true;
        }
        if done && menu {
            ui.close();
        }
    }

    fn select_bar(&mut self, ui: &mut egui::Ui, ids: Vec<i64>) {
        self.visible = ids;
        let typing = ui.ctx().wants_keyboard_input();
        if !typing
            && self.select_mode
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
        {
            self.selected.extend(self.visible.iter().copied());
        }
        self.job_line(ui);
        ui.horizontal(|ui| {
            if ui.selectable_label(self.select_mode, "Select").clicked() {
                self.select_mode = !self.select_mode;
                if !self.select_mode {
                    self.selected.clear();
                }
            }
            if self.select_mode {
                if ui.button("Select all").clicked() {
                    self.selected.extend(self.visible.iter().copied());
                }
                if ui.button("Clear").clicked() {
                    self.selected.clear();
                }
                ui.label(format!("{} selected", self.selected.len()));
                let picked = self.selected_ids();
                self.actions_button(ui, &picked);
            }
        });
    }

    /// Previews a filename pattern on the selected tracks, then writes the tags on request.
    fn fill_window(&mut self, ctx: &egui::Context) {
        if !self.fill_open {
            return;
        }
        let pattern = self.state.tag_pattern.clone();
        let rows: Vec<FillRow> = self
            .tracks
            .iter()
            .filter(|t| self.selected.contains(&t.id))
            .map(|t| {
                let stem = t
                    .path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let result = tagparse::parse(&pattern, &stem).map(|p| {
                    let edit = p.apply(&MetadataEdit::from(t));
                    (p, edit)
                });
                (t.id, stem, result)
            })
            .collect();
        let matched = rows.iter().filter(|r| r.2.is_some()).count();
        let (mut open, mut apply) = (true, false);
        egui::Window::new("Fix tags from filenames")
            .open(&mut open)
            .default_pos(ctx.content_rect().center() - egui::vec2(340.0, 230.0))
            .collapsible(false)
            .default_width(680.0)
            .show(ctx, |ui| {
                ui.label("Filename pattern");
                ui.add(egui::TextEdit::singleline(&mut self.state.tag_pattern).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
                ui.horizontal(|ui| {
                    for preset in ["{artist} - {title}", "{title} - {artist}", "{track}. {artist} - {title}", "{artist} - {album} - {title}"] {
                        if ui.small_button(preset).clicked() {
                            self.state.tag_pattern = preset.into();
                        }
                    }
                });
                ui.label(RichText::new("Placeholders: {artist} {title} {album} {track}. A featured artist (ft. / feat. / featuring) is found automatically and added to the title as (feat. X).").small().weak());
                ui.separator();
                style::scroll().max_height(320.0).show_rows(ui, 20.0, rows.len(), |ui, range| {
                    for (_, stem, result) in &rows[range] {
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(egui::vec2(280.0, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| { ui.set_min_size(egui::vec2(280.0, 18.0)); ui.add(egui::Label::new(RichText::new(stem).weak()).truncate()); });
                            match result {
                                Some((parsed, _)) => {
                                    let mut text = format!(
                                        "{}  -  {}",
                                        parsed.artist.as_deref().unwrap_or("(keep artist)"),
                                        parsed.title.as_deref().unwrap_or("(keep title)")
                                    );
                                    if let Some(album) = &parsed.album { text.push_str(&format!("   [{album}]")); }
                                    if let Some(track) = parsed.track_number { text.push_str(&format!("   #{track}")); }
                                    ui.add(egui::Label::new(RichText::new(text).color(self.accent)).truncate());
                                }
                                None => { ui.label(RichText::new("no match, will be left alone").color(Color32::from_rgb(190, 110, 90))); }
                            }
                        });
                    }
                });
                ui.separator();
                ui.label(format!("{matched} of {} tracks match. Tags are written into the files themselves; filenames stay the same.", rows.len()));
                ui.horizontal(|ui| {
                    if ui.add_enabled(matched > 0, egui::Button::new(format!("Apply to {matched} tracks"))).clicked() {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        self.fill_open = false;
                    }
                });
            });
        if apply {
            let edits = rows
                .into_iter()
                .filter_map(|(id, _, r)| r.map(|(_, edit)| (id, edit)))
                .collect();
            self.command(Command::EditMany(edits));
            self.fill_open = false;
            self.select_mode = false;
            self.selected.clear();
        } else if !open {
            self.fill_open = false;
        }
    }

    fn track_row(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        queue_index: Option<usize>,
        context_index: usize,
    ) {
        const HEIGHT: f32 = 40.0;
        let track = open::row(&self.tracks, &self.open.temps, index);
        let id = track.id;
        let selected = self.state.queue.current_id() == Some(id);
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), HEIGHT),
            egui::Sense::click(),
        );
        let response = response.on_hover_text(track.path.display().to_string());
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 8.0, self.accent.gamma_multiply(0.22));
        } else if response.hovered() {
            painter.rect_filled(rect, 8.0, style::raised().gamma_multiply(0.7));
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
        let seed = format!("{}{}", track.artist, track.album);
        let art = egui::Rect::from_min_size(
            rect.left_center() + egui::vec2(6.0 + lead, -16.0),
            egui::vec2(32.0, 32.0),
        );
        self.art.paint(ui, art, track.artwork.as_deref(), &seed);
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
            egui::FontId::proportional(15.0),
            title_color,
        );
        let mut detail = format!(
            "{}  -  {}",
            shown(&track.artist, "Unknown artist"),
            shown(&track.album, "Unknown album")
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
            egui::FontId::proportional(12.0),
            hint,
        );
        painter.text(
            egui::pos2(rect.right() - 74.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            time(track.duration),
            egui::FontId::proportional(13.0),
            style::cream_dim(),
        );
        let edit = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 34.0, rect.center().y),
            egui::vec2(48.0, 26.0),
        );
        let edit_response = ui
            .interact(edit, ui.id().with(("edit", id)), egui::Sense::click())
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
                egui::FontId::proportional(13.0),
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
                .and_then(|anchor| {
                    let from = self.visible.iter().position(|v| *v == anchor)?;
                    let to = self.visible.iter().position(|v| *v == id)?;
                    Some(self.visible[from.min(to)..=from.max(to)].to_vec())
                });
            match range {
                Some(ids) => self.selected.extend(ids),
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
            self.action = Some(self.start_action(id, queue_index, context_index));
        }
        response.context_menu(|ui| {
            if ui.button("Play").clicked() {
                self.action = Some(self.start_action(id, queue_index, context_index));
                ui.close();
            }
            // on a selected row the menu acts on the whole selection, like the Select bar
            let targets = if self.selected.contains(&id) {
                self.selected_ids()
            } else {
                vec![id]
            };
            self.track_actions(ui, &targets, true);
            if let View::Playlist(p) = self.view
                && ui.button("Remove from playlist").clicked()
            {
                if let Some(list) = self.state.playlists.get_mut(p) {
                    list.ids.retain(|v| !targets.contains(v));
                }
                ui.close();
            }
        });
    }

    /// How far the page just switched to has faded in (0 to 1). Opacity is applied when painting,
    /// so nothing is laid out again while it runs.
    fn page_fade(&mut self, ctx: &egui::Context) -> f32 {
        let key = (self.view, self.selected_group);
        let now = ctx.input(|i| i.time);
        if key != self.shown {
            self.shown = key;
            self.shown_at = now;
        }
        if !self.state.effects.transitions() {
            return 1.0;
        }
        if now - self.shown_at < 0.7 {
            ctx.request_repaint();
        }
        let t = ((now - self.shown_at) / 0.16).clamp(0.0, 1.0) as f32;
        1.0 - (1.0 - t).powi(3)
    }

    fn library_ui(&mut self, ui: &mut egui::Ui) {
        let fade = self.page_fade(ui.ctx());
        self.fade = fade;
        let wash = (self.state.look.mood).then_some(self.accent);
        let enter = |ui: &mut egui::Ui| {
            if let Some(accent) = wash {
                style::wash(ui, accent);
            }
            ui.set_opacity(fade);
            ui.add_space(6.0 * (1.0 - fade));
        };
        if self.view == View::Playing {
            self.playing_ui(ui);
            return;
        }
        if self.view == View::Downloads {
            egui::CentralPanel::default().show_inside(ui, |ui| {
                enter(ui);
                self.download_ui(ui)
            });
            return;
        }
        if self.view == View::Tidy {
            egui::CentralPanel::default().show_inside(ui, |ui| {
                enter(ui);
                self.tidy_ui(ui)
            });
            return;
        }
        if self.view == View::Settings {
            egui::CentralPanel::default().show_inside(ui, |ui| {
                enter(ui);
                self.settings_ui(ui)
            });
            return;
        }
        if let View::Playlist(p) = self.view {
            egui::CentralPanel::default().show_inside(ui, |ui| {
                enter(ui);
                self.playlist_ui(ui, p)
            });
            return;
        }
        egui::CentralPanel::default().show_inside(ui, |ui| {
            enter(ui);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.heading(self.view.title());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.view == View::Queue { return; } // the queue is not searched
                    let search = ui.add(egui::TextEdit::singleline(&mut self.search).id(SEARCH_ID.into()).hint_text("Search your music  (Ctrl+F)").desired_width(280.0));
                    if search.changed() { self.rebuild(); }
                    // egui drops focus on Escape before the widget is shown, so it is `lost_focus` here
                    if search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.search.clear();
                        self.rebuild();
                    }
                });
            });
            let old = (self.state.sort, self.state.descending);
            ui.horizontal(|ui| {
                if self.view != View::Queue { // the queue is played in its own order, unfiltered
                    egui::ComboBox::from_id_salt("sort").selected_text(format!("Sort: {}", self.state.sort.title())).show_ui(ui, |ui| {
                        for sort in Sort::ALL { ui.selectable_value(&mut self.state.sort, sort, sort.title()); }
                    });
                    // newest, most played and best rated first; everything else from A
                    if old.0 != self.state.sort { self.state.descending = matches!(self.state.sort, Sort::Recent | Sort::Plays | Sort::Rating); }
                    let (arrow, tip) = if self.state.descending { ("⬇", "Descending. Click for ascending.") } else { ("⬆", "Ascending. Click for descending.") };
                    if ui.button(arrow).on_hover_text(tip).clicked() { self.state.descending = !self.state.descending; }
                    let shown = self.state.show;
                    egui::ComboBox::from_id_salt("show").selected_text(shown.title()).show_ui(ui, |ui| {
                        for show in Show::ALL { ui.selectable_value(&mut self.state.show, show, show.title()); }
                    });
                    if shown != self.state.show { self.rebuild(); }
                }
                ui.label(RichText::new(if self.state.double_click { "Double-click a track to play. Right-click for queue options." } else { "Click a track to play. Right-click for queue options." }).small().weak());
            });
            if old != (self.state.sort, self.state.descending) { self.rebuild(); }
            ui.separator();
            if self.tracks.is_empty() {
                ui.add_space(65.0); ui.heading("Start with a music folder");
                ui.label("Choose a folder in the sidebar. Skratch reads its music and album covers, then watches for changes.");
                ui.label("Your files stay where they are. MP4 files play their audio.");
                return;
            }
            if self.view == View::Queue {
                ui.horizontal(|ui| {
                    ui.label(format!("{} queued tracks", self.state.queue.ids.len()));
                    if ui.button("Clear queue").clicked() { self.stop(); self.state.queue.start(Vec::new(), 0); }
                });
                self.select_bar(ui, self.state.queue.ids.clone());
                let indices: Vec<(usize, usize)> = self.state.queue.ids.iter().enumerate().filter_map(|(q, id)| self.row_of(*id).map(|i| (q, i))).collect();
                style::scroll().id_salt("queue").show_rows(ui, 40.0, indices.len(), |ui, range| {
                    for r in range { let (q, i) = indices[r]; self.track_row(ui, i, Some(q), 0); }
                });
                return;
            }
            if matches!(self.view, View::Albums | View::Artists) {
                if let Some(group_index) = self.selected_group {
                    if ui.button("< Back").clicked() { self.selected_group = None; return; }
                    let group = &self.groups[group_index];
                    ui.heading(rtl_display(&group.name).as_ref()); ui.label(rtl_display(&group.subtitle).as_ref());
                    let count = group.indices.len();
                    let ids: Vec<i64> = self.groups[group_index].indices.iter().map(|i| self.tracks[*i].id).collect();
                    ui.horizontal(|ui| {
                        if ui.button("Play all").clicked() { self.action = Some(Action::StartVisible(0)); }
                        if ui.button("Find cover online...").clicked() { self.action = Some(Action::FindCover(ids.clone())); }
                    });
                    self.select_bar(ui, ids);
                    style::scroll().id_salt("group-tracks").show_rows(ui, 40.0, count, |ui, range| {
                        for r in range { let i = self.groups[group_index].indices[r]; self.track_row(ui, i, None, r); }
                    });
                } else {
                    let missing: Vec<i64> = self.filtered.iter().map(|i| &self.tracks[*i]).filter(|t| t.artwork.is_none()).map(|t| t.id).collect();
                    if self.view == View::Albums && !missing.is_empty() {
                        let label = format!("Find covers for the {} tracks without one...", missing.len());
                        if ui.button(label).clicked() { self.action = Some(Action::FindCover(missing)); }
                    }
                    let columns = ((ui.available_width() / 180.0) as usize).max(1);
                    let since = ui.input(|i| i.time) - self.shown_at;
                    let stagger = self.state.effects.transitions();
                    let depth = self.state.look.depth;
                    let rows = self.groups.len().div_ceil(columns);
                    style::scroll().id_salt("group-grid").show_rows(ui, 230.0, rows, |ui, range| {
                        // one wave over every card on screen, whatever the window size
                        let step = (0.45 / (range.len() * columns) as f64).min(0.03);
                        let first = range.start;
                        for row in range {
                            ui.horizontal(|ui| {
                                for col in 0..columns {
                                    let index = row * columns + col;
                                    let Some(group) = self.groups.get(index) else { break; };
                                    // copied out, so the card's right-click menu may use the whole app
                                    let (name, subtitle, count) = (group.name.clone(), group.subtitle.clone(), group.indices.len());
                                    let photo = (self.view == View::Artists && self.state.artist_photos)
                                        .then(|| self.photos.path(&name))
                                        .flatten();
                                    let art = photo.or_else(|| group.indices.first().and_then(|i| self.tracks[*i].artwork.clone()));
                                    let ids: Vec<i64> = group.indices.iter().map(|i| self.tracks[*i].id).collect();
                                    ui.allocate_ui_with_layout(egui::vec2(170.0, 222.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                        const SIZE: f32 = 145.0;
                                        ui.set_min_size(egui::vec2(170.0, 222.0));
                                        // the cards rise in one after another
                                        if stagger && since < 0.7 {
                                            let n = (row - first) * columns + col;
                                            let a = ((since - step * n as f64) / 0.22).clamp(0.0, 1.0) as f32;
                                            ui.multiply_opacity(a);
                                            ui.add_space(8.0 * (1.0 - a * a * (3.0 - 2.0 * a)));
                                        }
                                        let seed = format!("{name}{subtitle}");
                                        let origin = ui.cursor().min;
                                        let sleeve = egui::Rect::from_min_size(origin, egui::vec2(SIZE, SIZE));
                                        if depth {
                                            style::shadow(ui.painter(), sleeve, 6.0);
                                        }
                                        let peek = ui.ctx().animate_bool_with_time(ui.id().with(("peek", index)), ui.rect_contains_pointer(sleeve), 0.18);
                                        if peek > 0.01 {
                                            // the record slides out of the sleeve on hover
                                            let center = egui::pos2(origin.x + SIZE * 0.5 + 22.0 * peek, origin.y + SIZE * 0.5);
                                            style::record(ui.painter(), center, SIZE * 0.47, None, style::seed_color(&seed), 0.0);
                                        }
                                        let cover = self.art.show(ui, art.as_deref(), SIZE, &seed).on_hover_cursor(egui::CursorIcon::PointingHand);
                                        let title = ui.add(egui::Label::new(RichText::new(rtl_display(&name)).strong().size(14.5).color(style::cream())).truncate().sense(egui::Sense::click())).on_hover_text(rtl_display(&name).as_ref());
                                        if cover.clicked() || title.clicked() { self.selected_group = Some(index); }
                                        ui.add(egui::Label::new(RichText::new(rtl_display(&subtitle)).size(12.5).color(style::cream_dim())).truncate());
                                        ui.label(RichText::new(format!("{count} track{}", if count == 1 { "" } else { "s" })).small().weak());
                                        // right-click: what can be done with every song in it
                                        egui::Popup::context_menu(&cover).show(|ui| self.track_actions(ui, &ids, true));
                                    });
                                }
                            });
                        }
                    });
                }
            } else {
                ui.horizontal(|ui| {
                    ui.label(format!("{} matching tracks", self.filtered.len()));
                    if ui.add_enabled(!self.filtered.is_empty(), egui::Button::new("Play all")).clicked() { self.action = Some(Action::StartVisible(0)); }
                });
                self.select_bar(ui, self.filtered_ids.clone());
                style::scroll().id_salt("all-tracks").show_rows(ui, 40.0, self.filtered.len(), |ui, range| {
                    for r in range { let i = self.filtered[r]; self.track_row(ui, i, None, r); }
                });
            }
        });
    }

    fn download_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.heading("Downloads");
        ui.label(
            RichText::new("Saves the audio, or the whole video, of a link into your music folder, using yt-dlp (and spotDL for Spotify links).")
                .color(style::cream_dim()),
        );
        ui.add_space(14.0);
        let spotify = skratch::download::is_spotify_link(self.download_url.trim());
        let ready = if spotify {
            self.tools.spotdl.is_some() && self.tools.ffmpeg
        } else {
            self.tools.downloads_ready()
        };
        let accent = self.accent;
        let card = Frame::new()
            .fill(style::raised().gamma_multiply(0.8))
            .stroke(egui::Stroke::new(1.0_f32, style::edge()))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(16));
        // beside each other when the window is wide; the progress and the log then use the room
        // the form leaves empty
        let room = ui.available_width() - 12.0;
        if room >= 2.0 * 400.0 + 24.0 {
            let column = ((room - 24.0) / 2.0).min(720.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                ui.vertical(|ui| {
                    ui.set_width(column);
                    self.download_form(ui, card, spotify, ready, accent);
                });
                ui.vertical(|ui| {
                    ui.set_width(column);
                    self.download_progress(ui, card, true);
                });
            });
        } else {
            ui.scope(|ui| {
                ui.set_max_width(680.0);
                self.download_form(ui, card, spotify, ready, accent);
                self.download_progress(ui, card, false);
            });
        }
    }

    /// The link, the options and the button.
    fn download_form(
        &mut self,
        ui: &mut egui::Ui,
        card: Frame,
        spotify: bool,
        ready: bool,
        accent: Color32,
    ) {
        if !ready {
            card.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.colored_label(
                        accent,
                        if spotify {
                            "Spotify links need spotDL and ffmpeg."
                        } else {
                            "Downloading needs yt-dlp and ffmpeg."
                        },
                    );
                    if ui.button("Get the tools...").clicked() {
                        self.open_tools();
                    }
                });
            });
            ui.add_space(10.0);
        }
        card.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Link").strong());
            ui.add(
                egui::TextEdit::singleline(&mut self.download_url)
                    .hint_text("https://www.youtube.com/watch?v=...")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(2.0);
            ui.add_space(4.0);
            let dim = |text: &str| RichText::new(text).size(12.5).color(style::cream_dim());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(dim(
                    "Works with the sites yt-dlp supports: YouTube, SoundCloud, Bandcamp and many more (",
                ));
                ui.hyperlink_to(
                    RichText::new("full list").size(12.5),
                    "https://github.com/yt-dlp/yt-dlp/blob/master/supportedsites.md",
                );
                ui.label(dim(")."));
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(dim("Spotify links work too, through spotDL ("));
                if ui
                    .link(RichText::new("get it in Settings").size(12.5))
                    .clicked()
                {
                    self.open_tools();
                }
                ui.label(dim("): each song is found on YouTube and saved as MP3 with Spotify's tags and cover. Not Apple Music or other DRM-protected services, and not links straight to a file."));
            });
            ui.label(dim(if self.state.download_playlist {
                "A playlist link saves every item; each shows up in your library as it finishes."
            } else {
                "A playlist link saves only its first item."
            }));
            ui.add_space(12.0);
            if self
                .state
                .download_source
                .as_ref()
                .is_none_or(|path| !self.sources.contains(path))
            {
                self.state.download_source = self.sources.first().cloned();
            }
            egui::Grid::new("download-options")
                .num_columns(2)
                .spacing([14.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Save to");
                    egui::ComboBox::from_id_salt("download-folder")
                        .width(ui.available_width().min(480.0))
                        .selected_text(
                            self.state
                                .download_source
                                .as_ref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_else(|| "Add a music folder first".into()),
                        )
                        .show_ui(ui, |ui| {
                            for path in &self.sources {
                                ui.selectable_value(
                                    &mut self.state.download_source,
                                    Some(path.clone()),
                                    path.display().to_string(),
                                );
                            }
                        });
                    ui.end_row();
                    ui.label("Format");
                    // a Spotify link is always saved as MP3
                    let shown = if spotify { DownloadFormat::Mp3 } else { self.state.download_format };
                    ui.add_enabled_ui(!spotify, |ui| {
                    egui::ComboBox::from_id_salt("download-format")
                        .selected_text(match shown {
                            DownloadFormat::Mp3 => "Audio (MP3)",
                            DownloadFormat::Video => "Video (MP4)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.state.download_format,
                                DownloadFormat::Mp3,
                                "Audio (MP3)",
                            );
                            ui.selectable_value(
                                &mut self.state.download_format,
                                DownloadFormat::Video,
                                "Video (MP4)",
                            );
                        });
                    });
                    ui.end_row();
                    ui.label("Playlists");
                    style::checkbox(ui,
                        &mut self.state.download_playlist,
                        "Download the whole playlist when the link is one",
                    );
                    ui.end_row();
                    ui.label("");
                    ui.add_enabled_ui(self.state.download_playlist, |ui| {
                        style::checkbox(ui, &mut self.state.download_skip_known, "Skip songs I already have")
                    });
                    ui.end_row();
                    ui.label("");
                    ui.add_enabled_ui(self.state.download_playlist, |ui| {
                        style::checkbox(ui, &mut self.state.download_make_playlist, "Also make it a playlist in Skratch")
                    });
                    ui.end_row();
                    ui.label("Titles");
                    ui.horizontal(|ui| {
                        let mut clean = !self.state.download_keep_titles && !spotify;
                        if ui.add_enabled_ui(!spotify, |ui| style::checkbox(ui, &mut clean, "Clean up titles")).inner
                            .on_hover_text("Songs the site knows by name (YouTube Music) keep the site's own title and artist; the rest are worked out from the video title.")
                            .changed()
                        {
                            self.state.download_keep_titles = !clean;
                        }
                        ui.label(dim(if spotify {
                            "Spotify already has the right titles"
                        } else {
                            "\"Artist - Song (Official Video)\" by a channel becomes Song by Artist"
                        }));
                    });
                    ui.end_row();
                    if self.state.download_format == DownloadFormat::Video && !spotify {
                        ui.label("Video quality");
                        egui::ComboBox::from_id_salt("download-quality")
                            .selected_text(self.state.download_quality.title())
                            .show_ui(ui, |ui| {
                                for quality in skratch::download::VideoQuality::ALL {
                                    ui.selectable_value(
                                        &mut self.state.download_quality,
                                        quality,
                                        quality.title(),
                                    );
                                }
                            });
                        ui.end_row();
                    }
                });
            if self.state.download_playlist {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "\u{24d8}  Big playlists take a while, depending on your connection and how many songs there are. Skratch stays usable meanwhile, and every finished song is in your library straight away.",
                    )
                    .size(12.5)
                    .color(style::accent().gamma_multiply(0.85)),
                );
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(if spotify {
                    "Each song is found on YouTube and saved as MP3, with the title, artist, album and cover from Spotify. A song YouTube does not have is left out, and the status says how many."
                } else if self.state.download_format == DownloadFormat::Video {
                    "Video saves the picture and sound as one MP4, which plays on the Video tab of Now playing. Tags and the cover are included when the site has them."
                } else {
                    "MP3 at the best quality the site offers, which plays everywhere. Tags and the cover are included when the site has them."
                })
                    .size(12.5)
                    .color(style::cream_dim()),
            );
            ui.add_space(14.0);
            let running = self.downloader.is_running();
            ui.horizontal(|ui| {
                let can = !running
                    && ready
                    && self.state.download_source.is_some()
                    && !self.download_url.trim().is_empty();
                if ui
                    .add_enabled(can, egui::Button::new(if self.state.download_format == DownloadFormat::Video && !spotify { "Download video" } else { "Download audio" }))
                    .clicked()
                {
                    let request = DownloadRequest {
                        url: self.download_url.trim().to_owned(),
                        destination: self.state.download_source.clone().unwrap(),
                        format: if spotify { DownloadFormat::Mp3 } else { self.state.download_format },
                        quality: self.state.download_quality,
                        playlist: self.state.download_playlist,
                        clean_titles: !self.state.download_keep_titles,
                        // downloaded files are named after the item's id
                        skip: (self.state.download_playlist
                            && self.state.download_skip_known)
                            .then(|| {
                                self.tracks
                                    .iter()
                                    .filter_map(|t| {
                                        t.path.file_stem()?.to_str().map(str::to_owned)
                                    })
                                    .collect()
                            }),
                    };
                    self.download_log.clear();
                    match self.downloader.start(request) {
                        Ok(()) => {
                            self.download_status = "Starting download...".into();
                            let one_song = spotify
                                && skratch::download::is_spotify_track(self.download_url.trim());
                            self.download_list =
                                (self.state.download_playlist && !one_song).then(|| DownloadList {
                                    make: self.state.download_make_playlist,
                                    paths: Vec::new(),
                                    item: None,
                                    last_rescan: None,
                                    done: None,
                                });
                        }
                        Err(e) => {
                            self.download_status = format!("Cannot start download: {e:#}")
                        }
                    }
                }
                if ui
                    .add_enabled(running, egui::Button::new("Cancel"))
                    .clicked()
                {
                    self.downloader.cancel();
                    self.download_status = "Cancelling...".into();
                }
                if running {
                    ui.spinner();
                }
            });
        });
    }

    /// How the download is going, and the log. `wide`: the log is a card of its own instead of
    /// a section that folds away.
    fn download_progress(&mut self, ui: &mut egui::Ui, card: Frame, wide: bool) {
        if wide && self.download_status.is_empty() {
            card.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Progress").strong());
                ui.label(
                    RichText::new("Nothing is downloading. Paste a link and press the button; how it is going shows here.")
                        .size(12.5)
                        .color(style::cream_dim()),
                );
            });
        }
        if !self.download_status.is_empty() {
            ui.add_space(10.0);
            card.show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some((item, total)) = self
                    .download_list
                    .as_ref()
                    .filter(|_| self.downloader.is_running())
                    .and_then(|list| list.item)
                {
                    let saved = self.download_list.as_ref().map_or(0, |l| l.paths.len());
                    ui.label(
                        RichText::new(format!("Track {item} of {total} \u{b7} {saved} saved"))
                            .strong(),
                    );
                }
                ui.add(egui::Label::new(&self.download_status).wrap());
                ui.label(
                    RichText::new("Finished downloads appear in the library by themselves.")
                        .small()
                        .color(style::cream_dim()),
                );
            });
        }
        if wide {
            ui.add_space(10.0);
            card.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Download details").strong());
                ui.add_space(4.0);
                self.download_log_view(ui);
            });
        } else {
            ui.add_space(8.0);
            egui::CollapsingHeader::new("Download details")
                .show(ui, |ui| self.download_log_view(ui));
        }
    }

    fn download_log_view(&self, ui: &mut egui::Ui) {
        style::scroll()
            .id_salt("download-log")
            .max_height(420.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.download_log.is_empty() {
                    ui.label(
                        RichText::new("What yt-dlp and spotDL print while they work shows here.")
                            .size(12.5)
                            .color(style::cream_dim()),
                    );
                }
                for line in &self.download_log {
                    ui.label(egui::RichText::new(line).monospace().small());
                }
            });
    }

    /// Tracks of one album share a cover; tracks without an album each get their own.
    fn cover_items(&self, ids: &[i64]) -> VecDeque<CoverItem> {
        let mut items: VecDeque<CoverItem> = VecDeque::new();
        let mut keys: Vec<Option<(String, String)>> = Vec::new();
        for track in ids
            .iter()
            .filter_map(|id| self.by_id.get(id))
            .map(|i| &self.tracks[*i])
        {
            let artist = display(&track.album_artist, &track.artist);
            let real = !skratch::suggest::placeholder_album(&track.album);
            let key = real.then(|| (artist.to_lowercase(), track.album.to_lowercase()));
            if key.is_some()
                && let Some(at) = keys.iter().position(|k| *k == key)
            {
                items[at].ids.push(track.id);
                continue;
            }
            let query = if !real {
                track
                    .title
                    .split(['(', '['])
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            } else {
                track.album.clone()
            };
            keys.push(key);
            items.push_back(CoverItem {
                ids: vec![track.id],
                artist: artist.to_owned(),
                query,
            });
        }
        items
    }

    /// Opens the cover search for `ids`, one album at a time, and searches the first right away.
    fn open_cover(&mut self, ids: Vec<i64>) {
        let mut rest = self.cover_items(&ids);
        let Some(first) = rest.pop_front() else {
            return;
        };
        let mut cover = CoverSearch {
            total: rest.len() + 1,
            rest,
            ids: Vec::new(),
            artist: String::new(),
            query: String::new(),
            found: Vec::new(),
            chosen: None,
            status: String::new(),
            working: false,
            rx: None,
        };
        cover.begin(first, self.wake.clone());
        self.cover = Some(cover);
    }

    fn cover_window(&mut self, ctx: &egui::Context) {
        let wake = self.wake.clone();
        let Some(cover) = self.cover.as_mut() else {
            return;
        };
        let mut messages = Vec::new();
        while let Some(message) = cover.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            messages.push(message);
        }
        let mut downloaded = None;
        for message in messages {
            match message {
                CoverMsg::Found(Ok(list)) => {
                    cover.working = false;
                    cover.status = if list.is_empty() {
                        "Nothing found. Try fewer words.".into()
                    } else {
                        String::new()
                    };
                    cover.found = list
                        .into_iter()
                        .take(24)
                        .map(|candidate| Found {
                            candidate,
                            texture: None,
                            failed: false,
                        })
                        .collect();
                }
                CoverMsg::Found(Err(error)) => {
                    cover.working = false;
                    cover.status = format!("Search failed: {error}");
                }
                CoverMsg::Thumb(i, image) => {
                    if let Some(found) = cover.found.get_mut(i) {
                        match image {
                            Some(image) => {
                                found.texture = Some(ctx.load_texture(
                                    format!("cover-candidate-{i}"),
                                    image,
                                    egui::TextureOptions::LINEAR,
                                ))
                            }
                            None => found.failed = true,
                        }
                    }
                }
                CoverMsg::Full(Ok(bytes)) => downloaded = Some(bytes),
                CoverMsg::Full(Err(error)) => {
                    cover.working = false;
                    cover.status = format!("Could not use that cover: {error}");
                }
                CoverMsg::Cancelled => {
                    cover.working = false;
                    cover.status.clear();
                }
            }
        }
        let embed = &mut self.state.embed_cover;
        let accent = self.accent;
        let (mut open, mut search, mut apply, mut cancel, mut skip, mut pick) =
            (true, false, false, false, false, false);
        egui::Window::new("Find cover online")
            .open(&mut open)
            .default_pos(ctx.content_rect().center() - egui::vec2(350.0, 250.0))
            .collapsible(false)
            .default_width(700.0)
            .show(ctx, |ui| {
                let count = cover.ids.len();
                let step = if cover.total > 1 { format!("Cover {} of {}  -  ", cover.total - cover.rest.len(), cover.total) } else { String::new() };
                ui.label(RichText::new(format!("{step}{count} track{}. Double-click a cover to use it.", if count == 1 { "" } else { "s" })).small().weak());
                ui.horizontal(|ui| {
                    ui.label("Artist");
                    let a = ui.add(egui::TextEdit::singleline(&mut cover.artist).desired_width(190.0));
                    ui.label("Album or title");
                    let b = ui.add(egui::TextEdit::singleline(&mut cover.query).desired_width(250.0));
                    let enter = (a.lost_focus() || b.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.add_enabled(!cover.working, egui::Button::new("Search")).clicked() || enter) && !cover.working {
                        search = true;
                    }
                    if ui.add_enabled(!cover.working, egui::Button::new("Choose image file...")).clicked() {
                        pick = true;
                    }
                });
                if !cover.status.is_empty() {
                    ui.label(RichText::new(&cover.status).color(if cover.working { style::cream_dim() } else { accent }));
                }
                style::scroll().max_height(410.0).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                        for (i, found) in cover.found.iter().enumerate().filter(|(_, f)| !f.failed) {
                            let (rect, response) = ui.allocate_exact_size(egui::vec2(132.0, 190.0), egui::Sense::click());
                            let art = egui::Rect::from_min_size(rect.min + egui::vec2(2.0, 2.0), egui::vec2(128.0, 128.0));
                            match &found.texture {
                                Some(texture) => egui::Image::new((texture.id(), art.size())).corner_radius(6.0).paint_at(ui, art),
                                None => { ui.painter().rect_filled(art, 6.0, style::raised()); }
                            }
                            let painter = ui.painter();
                            if cover.chosen == Some(i) {
                                painter.rect_stroke(rect, 8.0, egui::Stroke::new(2.0_f32, accent), egui::StrokeKind::Inside);
                            } else if response.hovered() {
                                painter.rect_stroke(rect, 8.0, egui::Stroke::new(1.0_f32, style::cream_dim()), egui::StrokeKind::Inside);
                            }
                            let text = painter.with_clip_rect(egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 134.0), egui::vec2(132.0, 34.0)));
                            let label = painter.layout(found.candidate.label.clone(), egui::FontId::proportional(12.0), style::cream(), 124.0);
                            text.galley(rect.min + egui::vec2(4.0, 137.0), label, style::cream());
                            painter.text(rect.min + egui::vec2(4.0, 178.0), egui::Align2::LEFT_CENTER, &found.candidate.source, egui::FontId::proportional(11.0), style::cream_dim());
                            let response = response.on_hover_text(&found.candidate.label);
                            if response.clicked() {
                                cover.chosen = Some(i);
                            }
                            if response.double_clicked() && !cover.working {
                                apply = true;
                            }
                        }
                    });
                });
                ui.separator();
                style::checkbox(ui, embed, "Also save into the audio file");
                ui.label(RichText::new(if *embed {
                    "The cover is written into each audio file, so other players show it too. Files are rewritten safely through a temporary copy."
                } else {
                    "The cover stays in Skratch only. Your audio files are not touched, and it survives rescans."
                }).small().weak());
                ui.horizontal(|ui| {
                    let more = !cover.rest.is_empty();
                    if ui.add_enabled(cover.chosen.is_some() && !cover.working, egui::Button::new(if more { "Use this cover, next" } else { "Use this cover" })).clicked() {
                        apply = true;
                    }
                    if more && ui.button("Skip").clicked() {
                        skip = true;
                    }
                    if ui.button(if cover.total > 1 { "Close" } else { "Cancel" }).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }
        if search {
            cover.rx = Some(spawn_cover_search(
                cover.artist.clone(),
                cover.query.clone(),
                wake.clone(),
            ));
            cover.found.clear();
            cover.chosen = None;
            cover.working = true;
            cover.status = "Searching...".into();
        } else if pick {
            let (tx, rx) = mpsc::channel();
            let wake = wake.clone();
            std::thread::spawn(move || {
                let message = match rfd::FileDialog::new()
                    .set_title("Choose a cover image")
                    .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                    .pick_file()
                {
                    Some(path) => CoverMsg::Full(read_cover_file(&path)),
                    None => CoverMsg::Cancelled,
                };
                let _ = tx.send(message);
                wake();
            });
            cover.rx = Some(rx);
            cover.working = true;
            cover.status = "Waiting for you to choose a file...".into();
        } else if apply && let Some(found) = cover.chosen.and_then(|i| cover.found.get(i)) {
            let url = found.candidate.full.clone();
            let (tx, rx) = mpsc::channel();
            let wake = wake.clone();
            std::thread::spawn(move || {
                let _ = tx.send(CoverMsg::Full(
                    online::fetch_image(&url).map_err(|e| format!("{e:#}")),
                ));
                wake();
            });
            cover.rx = Some(rx);
            cover.working = true;
            cover.status = "Downloading cover...".into();
        }
        let send = downloaded.map(|bytes| Command::SetCover(cover.ids.clone(), bytes, *embed));
        let mut finished = !open;
        if send.is_some() || skip {
            match cover.rest.pop_front() {
                Some(item) => cover.begin(item, wake),
                None => finished = true,
            }
        }
        if finished {
            self.cover = None;
        }
        if let Some(command) = send {
            self.command(command);
        }
    }

    fn edit_window(&mut self, ctx: &egui::Context) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut find_cover = false;
        egui::Window::new("Edit tags and filename").open(&mut open).collapsible(false).resizable(false).default_width(560.0).min_width(520.0).show(ctx, |ui| {
            egui::Grid::new("tag-editor").spacing([12.0, 8.0]).show(ui, |ui| {
                for (label, value) in [
                    ("Title", &mut editor.edit.title), ("Artist", &mut editor.edit.artist),
                    ("Album", &mut editor.edit.album), ("Album artist", &mut editor.edit.album_artist),
                    ("Genre", &mut editor.edit.genre), ("Year", &mut editor.year),
                    ("Track number", &mut editor.track), ("Disc number", &mut editor.disc),
                    ("Filename", &mut editor.edit.filename),
                ] { ui.label(label); ui.add_sized([340.0, 22.0], egui::TextEdit::singleline(value)); ui.end_row(); }
            });
            if ui.button("Find cover online...").clicked() { find_cover = true; }
            ui.label("Save changes to the original file. The folder and file type stay the same.");
            if !editor.error.is_empty() { ui.colored_label(Color32::LIGHT_RED, &editor.error); }
            if ui.add_enabled(!editor.saving, egui::Button::new("Save changes")).clicked() {
                let parse = |text: &str| -> Result<Option<u32>, std::num::ParseIntError> { if text.trim().is_empty() { Ok(None) } else { text.trim().parse().map(Some) } };
                match (parse(&editor.year), parse(&editor.track), parse(&editor.disc)) {
                    (Ok(year), Ok(track), Ok(disc)) => { editor.edit.year = year; editor.edit.track_number = track; editor.edit.disc_number = disc; save = true; },
                    _ => editor.error = "Year, track number, and disc number must be whole positive numbers or blank.".into(),
                }
            }
        });
        if find_cover {
            let id = self.editor.as_ref().map(|editor| editor.id);
            self.open_cover(id.into_iter().collect());
        }
        if save {
            let editor = self.editor.as_mut().unwrap();
            editor.saving = true;
            editor.error.clear();
            let command = Command::Edit(editor.id, editor.edit.clone());
            self.command(command);
        } else if !open {
            self.editor = None;
        }
    }
}

impl eframe::App for Skratch {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        style::release_after_grab(ctx, raw_input);
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        online::use_genius_covers(self.state.cover_genius);
        // Escape leaves select mode, wherever the songs are listed
        if self.select_mode
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.select_mode = false;
            self.selected.clear();
        }
        self.frame_at = Instant::now();
        self.poll(ctx);
        self.poll_themes();
        self.poll_setup();
        self.poll_pick();
        self.poll_updates();
        self.video_housekeeping(ctx);
        if self.dialog_picks && self.fetch.is_none() && !self.fill_open && self.pick_rx.is_none() {
            self.dialog_picks = false;
            if !self.select_mode {
                self.selected.clear();
            }
        }
        self.visible.clear();
        // keys are for this window only; whatever else has focus (a game, say) keeps its own
        let focused = ctx.input(|i| i.focused);
        if focused && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            if self.view == View::Playing {
                // Up next and Library share one search box, so those two stay where they are
                if !matches!(self.state.now_panel, NowPanel::UpNext | NowPanel::Library) {
                    self.state.now_panel = NowPanel::Library;
                    self.listed = None;
                }
            } else if matches!(self.view, View::Queue | View::Downloads | View::Settings) {
                self.view = View::Tracks;
                self.selected_group = None;
                self.rebuild();
            }
            ctx.memory_mut(|m| m.request_focus(egui::Id::new(SEARCH_ID)));
        }
        if focused
            && !ctx.wants_keyboard_input()
            && ctx.input(|input| input.key_pressed(egui::Key::Space))
        {
            self.perform(Action::Pause);
        }
        // arrow keys scrub, unless a text box is using them
        if focused && !ctx.wants_keyboard_input() && self.state.queue.current_id().is_some() {
            for (key, seconds) in [(egui::Key::ArrowLeft, -5.0), (egui::Key::ArrowRight, 5.0)] {
                // one call takes one key event, and a held key can bring several per frame
                while ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                    self.perform(Action::Seek(self.state.position + seconds));
                }
            }
        }
        self.animate(ctx);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let theme = style::theme();
        let radius = if maximized {
            0
        } else {
            theme.shape.window_radius
        };
        let root = Frame::new()
            .fill(self.mood(style::bg(), 0.04))
            .corner_radius(CornerRadius::same(radius));
        self.halo_slot = None;
        self.halo_last = self.halo_now.take();
        self.bars_last = self.bars_now.take();
        self.ambient_last = self.ambient_now.take();
        egui::CentralPanel::default().frame(root).show(ctx, |ui| {
            if self.viz.full {
                self.viz_screen(ui);
                return;
            }
            if self.video.full {
                self.video_screen(ui);
                return;
            }
            let outline = ui.max_rect();
            self.paint_backdrop(ui, outline, radius);
            self.halo_slot = Some(ui.painter().add(egui::Shape::Noop));
            self.scratch_logo(ui.ctx());
            self.title_bar(ui, radius);
            self.update_notice(&ui.ctx().clone());
            if let Some(text) = self.messages.last().cloned() {
                // floats over the page, so it never pushes the layout around
                let mut dismissed = false;
                let time = ui.input(|i| i.time);
                let since = match &self.message_shown {
                    Some((shown, at)) if *shown == text => *at,
                    _ => {
                        self.message_shown = Some((text.clone(), time));
                        time
                    }
                };
                let reply = egui::Area::new(egui::Id::new("messages"))
                    .order(egui::Order::Foreground)
                    .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 44.0))
                    .show(ui.ctx(), |ui| {
                        Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_max_width(520.0);
                            ui.horizontal(|ui| {
                                ui.colored_label(self.accent, &text);
                                if ui.small_button("Dismiss").clicked() {
                                    dismissed = true;
                                }
                            });
                        });
                    });
                // it goes away by itself, longer for a longer message, and stays while the pointer is on it
                let hold = (6.0 + text.chars().count() as f64 * 0.05).min(20.0);
                if reply.response.hovered() {
                    self.message_shown = Some((text, time));
                } else if time - since > hold {
                    self.messages.clear();
                } else {
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(hold - (time - since)));
                }
                if dismissed {
                    self.messages.pop();
                }
            } else {
                self.message_shown = None;
            }
            self.player_bar(ui, radius);
            self.sidebar(ui);
            self.library_ui(ui);
            if self.state.look.grain {
                // inside the rounded corners, which are see-through
                let inset = if maximized { 0.0 } else { 4.0 };
                style::grain(ui.painter(), outline.shrink(inset), &self.grain);
            }
            if !maximized {
                ui.painter().rect_stroke(
                    outline,
                    radius,
                    egui::Stroke::new(1.0_f32, style::edge()),
                    egui::StrokeKind::Inside,
                );
            }
        });
        self.edit_window(ctx);
        self.cover_window(ctx);
        self.fill_window(ctx);
        self.titles_window(ctx);
        self.fetch_window(ctx);
        self.setup_window(ctx);
        self.open_ui(ctx);
        style::resize_edges(ctx);
        if let Some(action) = self.action.take() {
            self.perform(action);
        }
        // Sleep between interaction/events, with a low-rate progress tick during playback.
        ctx.request_repaint_after(if self.playing {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        });
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.save();
    }
}

/// Searches online sources, then streams thumbnails back one by one. Dropping the receiver stops it.
fn spawn_cover_search(
    artist: String,
    query: String,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> mpsc::Receiver<CoverMsg> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let send = |message| {
            let delivered = tx.send(message).is_ok();
            wake();
            delivered
        };
        let list = match online::search(&artist, &query) {
            Ok(list) => list,
            Err(error) => {
                send(CoverMsg::Found(Err(format!("{error:#}"))));
                return;
            }
        };
        let thumbs: Vec<String> = list.iter().take(24).map(|c| c.thumb.clone()).collect();
        if !send(CoverMsg::Found(Ok(list))) {
            return;
        }
        for (i, url) in thumbs.into_iter().enumerate() {
            let image = online::fetch_image(&url)
                .ok()
                .and_then(|bytes| image::load_from_memory(&bytes).ok())
                .map(|image| {
                    let image = image.thumbnail(200, 200).to_rgba8();
                    egui::ColorImage::from_rgba_unmultiplied(
                        [image.width() as usize, image.height() as usize],
                        image.as_raw(),
                    )
                });
            if !send(CoverMsg::Thumb(i, image)) {
                return;
            }
        }
    });
    rx
}

/// Reads a cover image the user picked, refusing anything unreasonably large.
fn read_cover_file(path: &std::path::Path) -> Result<Vec<u8>, String> {
    const MAX: u64 = 50 * 1024 * 1024;
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX {
        return Err("that file is over 50 MB".into());
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

/// A sidebar section heading: a divider line (except for the first) and a small caps label.
fn section(ui: &mut egui::Ui, title: &str, divider: bool) {
    if divider {
        ui.add_space(14.0);
        ui.separator();
    }
    ui.label(
        RichText::new(title)
            .size(11.0)
            .strong()
            .color(style::cream_dim()),
    );
    ui.add_space(2.0);
}
fn display<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}
/// Song text as drawn: `display`, with right-to-left scripts in visual order.
fn shown<'a>(text: &'a str, fallback: &'a str) -> std::borrow::Cow<'a, str> {
    rtl_display(display(text, fallback))
}
/// "Title  -  Artist", ready to draw.
fn now_line(track: &Track) -> String {
    format!(
        "{}  -  {}",
        rtl_display(&track.title),
        shown(&track.artist, "Unknown artist")
    )
}
pub(crate) fn time(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Orders albums or artists by all the plays of their songs, not their best song's; groups with
/// equal totals keep their order.
fn by_total_plays(groups: &mut [Group], tracks: &[Track], descending: bool) {
    let total = |g: &Group| {
        g.indices
            .iter()
            .map(|&i| u64::from(tracks[i].plays))
            .sum::<u64>()
    };
    groups.sort_by(|a, b| {
        if descending {
            total(b).cmp(&total(a))
        } else {
            total(a).cmp(&total(b))
        }
    });
}

/// The native window handle Windows needs for media keys and the volume overlay.
#[cfg(windows)]
fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut _),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_handle(_: &eframe::CreationContext<'_>) -> Option<*mut std::ffi::c_void> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_rank_by_total_plays_not_their_best_song() {
        let plays = [9, 0, 4, 4, 4];
        let tracks: Vec<Track> = plays
            .iter()
            .map(|&plays| Track {
                plays,
                ..Default::default()
            })
            .collect();
        let group = |name: &str, indices: Vec<usize>| Group {
            name: name.into(),
            subtitle: String::new(),
            indices,
        };
        let mut groups = vec![group("one hit", vec![0, 1]), group("steady", vec![2, 3, 4])];
        by_total_plays(&mut groups, &tracks, true);
        assert_eq!(groups[0].name, "steady"); // 12 plays beat 9
        by_total_plays(&mut groups, &tracks, false);
        assert_eq!(groups[0].name, "one hit");
    }
}
