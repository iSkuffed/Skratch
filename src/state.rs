use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use skratch::queue::Queue;
use std::{
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

/// What the right-hand side of the Now Playing page shows.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NowPanel {
    #[default]
    Details,
    Lyrics,
    UpNext,
    Library,
    Visualizer,
    /// The picture of a track that has one; the tab is only there for those.
    Video,
}

impl NowPanel {
    pub const ALL: [Self; 6] = [
        Self::Details,
        Self::Lyrics,
        Self::Visualizer,
        Self::Video,
        Self::UpNext,
        Self::Library,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Details => "Details",
            Self::Lyrics => "Lyrics",
            Self::UpNext => "Up next",
            Self::Library => "Library",
            Self::Visualizer => "Visualizer",
            Self::Video => "Video",
        }
    }

    /// Lyrics and Visualizer are one page, the visualizer with the lyrics over it; the two tabs
    /// only differ in which options they bring out.
    pub fn is_stage(self) -> bool {
        matches!(self, Self::Lyrics | Self::Visualizer)
    }

    /// Tabs that slide quick options out to their right: the two stage tabs, and the lists
    /// (which bring out the selection controls).
    pub fn has_flyout(self) -> bool {
        !matches!(self, Self::Details | Self::Video)
    }
}

/// Playing the picture of videos.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    /// A track that has a picture opens on the Video tab when it starts.
    pub auto_open: bool,
    /// A glow in the picture's colours round the Video tab's box.
    pub ambient: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            auto_open: true,
            ambient: true,
        }
    }
}

/// How the spectrum is drawn.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VizStyle {
    /// Classic equalizer columns with falling peak caps and a reflection.
    #[default]
    Bars,
    /// Bars growing both ways from a centre line.
    Mirror,
    /// Bars radiating from a circle.
    Ring,
}

impl VizStyle {
    pub const ALL: [Self; 3] = [Self::Bars, Self::Mirror, Self::Ring];

    pub fn title(self) -> &'static str {
        match self {
            Self::Bars => "Bars",
            Self::Mirror => "Mirror",
            Self::Ring => "Ring",
        }
    }
}

/// Where the lyrics go in the full-screen visualizer; the visuals keep to the rest of the screen.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricSide {
    #[default]
    Top,
    Left,
    Right,
}

impl LyricSide {
    pub const ALL: [Self; 3] = [Self::Top, Self::Left, Self::Right];

    pub fn title(self) -> &'static str {
        match self {
            Self::Top => "Top",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

/// The visualizer; the page panel and the full-screen view share these.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visualizer {
    pub style: VizStyle,
    /// Lyrics stay readable over the visualizer.
    pub lyrics: bool,
    pub lyric_side: LyricSide,
    /// The visualizer is on; false is the "Off" choice, which shows nothing in its place.
    pub shown: bool,
    /// The spinning record sits in the middle of the full-screen view.
    pub record: bool,
    /// Up next and Library show the visualizer, darkened, behind their lists.
    pub behind_lists: bool,
    /// Bright caps that hang above the bars and fall.
    pub peak_caps: bool,
    /// A faded copy of the bars below them.
    pub reflection: bool,
}

impl Default for Visualizer {
    fn default() -> Self {
        Self {
            style: VizStyle::Bars,
            lyrics: true,
            lyric_side: LyricSide::Top,
            shown: true,
            behind_lists: true,
            record: true,
            peak_caps: true,
            reflection: true,
        }
    }
}

/// How the interface is dressed; every part can be switched off.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// The panels take a little of the cover's colour.
    pub mood: bool,
    /// Shadows under covers and a light edge on the player bar.
    pub depth: bool,
    /// A faint film grain over everything, which also hides banding in dark gradients.
    pub grain: bool,
    /// The bundled typefaces instead of egui's defaults.
    pub fonts: bool,
    /// The window buttons sit on the right even in a theme that puts them on the left.
    pub buttons_right: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            mood: true,
            depth: true,
            grain: true,
            fonts: true,
            buttons_right: false,
        }
    }
}

/// Which lines get their rhymes coloured.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RhymeShow {
    Off,
    /// Only the line being sung.
    Current,
    #[default]
    All,
}

/// How the lyrics panel looks; every part can be switched off.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricStyle {
    /// Lines shrink and fade the further they are from the one being sung.
    pub fade: bool,
    /// Ad-libs in (brackets) are drawn smaller and dimmer.
    pub ad_libs: bool,
    /// Draw the `{effect|words}` formatting written in the lyrics.
    pub effects: bool,
    /// ...but only on the line being sung, like a lyric video.
    pub effects_live_only: bool,
    /// Let effects move (rainbow, wave, shake); off holds them still.
    pub animate: bool,
    pub rhymes: RhymeShow,
    /// The line being sung fills with the accent colour as it goes.
    pub sweep: bool,
    /// A faint dark halo behind the text, so it reads over bright covers and moving bars.
    pub shadow: bool,
    /// A small "from LRCLIB" line under the lyrics, saying where they came from.
    pub source: bool,
    /// The logo scrubs like a record when the line being sung says "scratch" or "Skratch".
    pub logo_scratch: bool,
}

impl Default for LyricStyle {
    fn default() -> Self {
        Self {
            fade: true,
            ad_libs: true,
            effects: true,
            effects_live_only: true,
            animate: true,
            rhymes: RhymeShow::All,
            sweep: true,
            shadow: true,
            source: true,
            logo_scratch: true,
        }
    }
}

/// Motion in the interface; every part can be switched off, and `animations` is the master switch.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub animations: bool,
    /// The tonearm drops with a bounce, creeps inward as the song plays and lifts while seeking.
    pub needle: bool,
    /// Dragging the seek bar turns the record under the pointer.
    pub scratch: bool,
    /// Playhead glow, bars that follow the bass, and a scrub line on hover.
    pub seek_life: bool,
    /// Pages and the Now Playing views fade in, cards stagger in, covers crossfade and
    /// play/pause morphs.
    pub transitions: bool,
    /// A soft glow in the song's colour around the record or cover that swells with the bass.
    pub halo: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            animations: true,
            needle: true,
            scratch: true,
            seek_life: true,
            transitions: true,
            halo: true,
        }
    }
}

impl Effects {
    pub fn needle(&self) -> bool {
        self.animations && self.needle
    }

    pub fn scratch(&self) -> bool {
        self.animations && self.scratch
    }

    pub fn seek_life(&self) -> bool {
        self.animations && self.seek_life
    }

    pub fn transitions(&self) -> bool {
        self.animations && self.transitions
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Playlist {
    pub name: String,
    pub ids: Vec<i64>,
}

/// Where the queue came from, so searching the library while playing keeps to it.
#[derive(Clone, Default, Serialize, Deserialize)]
pub enum Source {
    /// Every track, in the library's sort order.
    #[default]
    Library,
    /// An album, artist or playlist: just these tracks, in this order.
    Tracks(Vec<i64>),
}

/// Which tracks the library lists show.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Show {
    #[default]
    All,
    /// Never played through.
    Unplayed,
    /// Played at least once.
    Played,
    /// Given at least one star.
    Rated,
}

impl Show {
    pub const ALL: [Self; 4] = [Self::All, Self::Unplayed, Self::Played, Self::Rated];

    pub fn title(self) -> &'static str {
        match self {
            Self::All => "All songs",
            Self::Unplayed => "Not played yet",
            Self::Played => "Played",
            Self::Rated => "Rated",
        }
    }

    pub fn keeps(self, track: &skratch::model::Track) -> bool {
        match self {
            Self::All => true,
            Self::Unplayed => track.plays == 0,
            Self::Played => track.plays > 0,
            Self::Rated => track.rating > 0,
        }
    }
}

/// How the library lists are ordered.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    #[default]
    Album,
    Artist,
    Title,
    Year,
    Filename,
    /// Most recently played first (with `descending` on).
    Recent,
    Plays,
    Rating,
}

impl Sort {
    pub const ALL: [Self; 8] = [
        Self::Album,
        Self::Artist,
        Self::Title,
        Self::Year,
        Self::Filename,
        Self::Recent,
        Self::Plays,
        Self::Rating,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Album => "Album / Track",
            Self::Artist => "Artist",
            Self::Title => "Title",
            Self::Year => "Year",
            Self::Filename => "Filename",
            Self::Recent => "Recently Played",
            Self::Plays => "Most Played",
            Self::Rating => "Top Rated",
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedState {
    pub source: Source,
    /// Equalizer gains in dB for the ten bands in `player::EQ_BANDS`.
    pub eq: [f32; 10],
    pub playlists: Vec<Playlist>,
    pub queue: Queue,
    pub position: f64,
    pub volume: f64,
    pub download_source: Option<std::path::PathBuf>,
    pub download_format: skratch::download::DownloadFormat,
    /// How sharp a downloaded video may be.
    pub download_quality: skratch::download::VideoQuality,
    /// A playlist link downloads every item, not just the first.
    pub download_playlist: bool,
    /// ...and the items also become a playlist in Skratch, named like the original.
    pub download_make_playlist: bool,
    /// ...and leaves out the items whose files are already in the library.
    pub download_skip_known: bool,
    /// Keeps a download's video title and channel as its tags; off, they are cleaned up into
    /// song and artist (stored inverted so that an old save gets the cleanup).
    pub download_keep_titles: bool,
    pub video: VideoSettings,
    /// Songs' moving covers, by track id (see `skratch::moving`).
    pub moving: std::collections::BTreeMap<i64, skratch::moving::Moving>,
    /// Albums' moving covers. `None` is a save from before there were any (see `guess_albums`).
    pub moving_albums: Option<Vec<skratch::moving::AlbumMoving>>,
    /// Moving covers are not shown (stored inverted so that an old save shows them).
    pub moving_off: bool,
    /// The background stays still when the cover moves (stored inverted, like `moving_off`).
    pub moving_back_off: bool,
    /// The newest version whose news was looked at or put away; empty in a save from before this.
    pub news_seen: String,
    /// "Show what's new after an update" is off.
    pub news_off: bool,
    /// The square saved last, offered again for the next song.
    pub moving_last: Option<skratch::moving::Square>,
    /// Tracks start on a single click unless this is set.
    pub double_click: bool,
    /// Songs opened from outside (a drop, "Open with") join the queue instead of playing.
    pub drop_queue: bool,
    /// Filename pattern for "Fix tags from filenames"; blank means the default.
    pub tag_pattern: String,
    /// "Also save into the audio file" in the online cover search; off unless chosen.
    pub embed_cover: bool,
    /// The first-run setup page has been shown (and dismissed) once.
    pub setup_done: bool,
    pub now_panel: NowPanel,
    /// Missing lyrics may be looked up on lrclib.net; off until the user allows it.
    pub lyrics_online: bool,
    /// Opts out of asking NetEase Cloud Music when lrclib.net has no lyrics (stored inverted
    /// so that an old save, which lacks it, gets the fallback).
    pub lyrics_no_fallback: bool,
    /// Also asks Genius (plain lyrics, taken from its web pages) when the other services have
    /// nothing. Off until the user switches it on.
    pub lyrics_genius: bool,
    /// Also asks Genius for album covers in cover searches. Off, like Genius lyrics, because
    /// Genius's terms do not allow automated use.
    pub cover_genius: bool,
    /// Shows photos of artists, fetched from Deezer, on the Artists page. Off: the names of the
    /// artists are sent to Deezer.
    pub artist_photos: bool,
    /// Writes lyrics into a song's own file once it has been played through, from what Skratch
    /// already holds for it. Off, because it changes the user's files.
    pub lyrics_embed: bool,
    /// Suggested tags and covers are on unless this is set (stored inverted so that an old
    /// save gets them).
    pub suggest_off: bool,
    /// ...and other songs are looked up in the background unless this is set.
    pub suggest_sweep_off: bool,
    /// How loudness is levelled between songs.
    pub loudness: skratch::player::Loudness,
    /// The audio device mpv plays to (`player::AudioDevice::name`); empty for the system default.
    pub output_device: String,
    /// Tells ListenBrainz what is played. Off until the user switches it on and gives a token.
    pub listenbrainz: bool,
    /// The user's ListenBrainz token. A secret: never log or show it.
    pub listenbrainz_token: String,
    /// The mini player stays above other windows (where the desktop allows it).
    pub mini_on_top: bool,
    /// Gapless playback is on unless this is set (stored inverted so an old save gets it).
    pub gapless_off: bool,
    /// Skratch asks GitHub for a newer version on start unless this is set (stored inverted so
    /// an old save gets the check).
    pub update_check_off: bool,
    /// The keyboard shortcuts work unless this is set (stored inverted so an old save has them).
    pub shortcuts_off: bool,
    /// Smart playlists show under Playlists unless this is set (stored inverted likewise).
    pub smart_off: bool,
    /// Seconds each song fades out and the next fades in; 0 for none.
    pub fade_secs: u8,
    /// Which tracks the library lists show.
    pub show: Show,
    /// The library lists' order, and whether it runs high to low.
    pub sort: Sort,
    pub descending: bool,
    /// A playlist's own order, kept apart from the library's; `None` is "Playlist Order", the
    /// order the songs were put in (and dragged to).
    pub playlist_sort: Option<Sort>,
    pub playlist_descending: bool,
    /// Which tracks a playlist shows.
    pub playlist_show: Show,
    pub lyric_style: LyricStyle,
    pub effects: Effects,
    pub visualizer: Visualizer,
    pub look: Look,
    /// The theme in use: its file name without `.toml`. Empty means Skratch Classic.
    pub theme: String,
    /// The category last open on the Settings page.
    pub settings_page: SettingsPage,
    /// What the user picked for each theme's own settings, by theme key; what is not here
    /// comes from the theme file.
    pub theme_options: std::collections::BTreeMap<String, ThemeOptions>,
}

/// One theme's settings as the user picked them (see `theme::Options`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOptions {
    pub now_playing_art: Option<crate::theme::Art>,
}

/// A category of the Settings page.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SettingsPage {
    #[default]
    General,
    Lyrics,
    Suggestions,
    Playback,
    Shortcuts,
    Appearance,
    NowPlaying,
    Library,
    Tools,
    About,
}

impl SettingsPage {
    pub const ALL: [Self; 10] = [
        Self::General,
        Self::Lyrics,
        Self::Suggestions,
        Self::Playback,
        Self::Shortcuts,
        Self::Appearance,
        Self::NowPlaying,
        Self::Library,
        Self::Tools,
        Self::About,
    ];

    /// Whether the page lays its cards out in two columns when the window is wide enough.
    pub fn columns(self) -> bool {
        matches!(
            self,
            Self::General
                | Self::Lyrics
                | Self::Shortcuts
                | Self::Appearance
                | Self::NowPlaying
                | Self::Library
        )
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Lyrics => "Lyrics & online",
            Self::Suggestions => "Suggestions",
            Self::Playback => "Playback",
            Self::Shortcuts => "Shortcuts",
            Self::Appearance => "Appearance",
            Self::NowPlaying => "Now Playing",
            Self::Library => "Library & folders",
            Self::Tools => "Tools & downloads",
            Self::About => "About",
        }
    }
}

impl SavedState {
    /// Which online lyric services may be asked, as set in the settings.
    pub fn lyric_sources(&self) -> skratch::lyrics::Online {
        skratch::lyrics::Online {
            allowed: self.lyrics_online,
            fallback: !self.lyrics_no_fallback,
            genius: self.lyrics_genius,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self {
                volume: 70.0,
                ..Self::default()
            });
        }
        let bytes = fs::read(path).context("Read player state")?;
        let mut state: Self = serde_json::from_slice(&bytes).context("Read saved player state")?;
        if !state.position.is_finite() || state.position < 0.0 {
            state.position = 0.0;
        }
        if !state.volume.is_finite() {
            state.volume = 70.0;
        }
        state.volume = state.volume.clamp(0.0, 100.0);
        Ok(state)
    }

    /// Saves unless nothing changed since the save `last` remembers. This runs every few seconds,
    /// and a long queue makes the file hundreds of KB, so an idle player writes nothing, and one
    /// that is only playing on (`playing`) writes where it is once in `POSITION_EVERY`.
    pub fn save_changed(&mut self, path: &Path, last: &mut Saved, playing: bool) -> Result<()> {
        let position = std::mem::take(&mut self.position);
        let bytes = serde_json::to_vec(self);
        self.position = position;
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&bytes?, &mut hasher);
        let rest = std::hash::Hasher::finish(&hasher);
        let fresh = |at: Instant| playing && at.elapsed() < POSITION_EVERY;
        if last
            .0
            .is_some_and(|(was, at, written)| was == rest && (at == position || fresh(written)))
        {
            return Ok(());
        }
        let bytes = serde_json::to_vec(self)?;
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("State directory")?)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(path).context("Save player state")?;
        last.0 = Some((rest, position, Instant::now()));
        Ok(())
    }
}

/// How often the position in a song that just plays on is written down.
const POSITION_EVERY: Duration = Duration::from_secs(30);

/// What was saved last: a hash of everything but the position, the position, and when.
#[derive(Default)]
pub struct Saved(Option<(u64, f64, Instant)>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_and_position_roundtrip_and_invalid_file_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("player.json");
        let mut state = SavedState::load(&path).unwrap();
        assert_eq!(state.volume, 70.0);
        state.queue.start(vec![1, 2, 3], 1);
        state.position = 42.5;
        state
            .save_changed(&path, &mut Saved::default(), false)
            .unwrap();
        let loaded = SavedState::load(&path).unwrap();
        assert_eq!(loaded.queue.current_id(), Some(2));
        assert_eq!(loaded.position, 42.5);
        fs::write(&path, b"invalid json").unwrap();
        assert!(SavedState::load(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid json");
    }

    #[test]
    fn the_sort_is_remembered_and_an_old_save_gets_the_default() {
        let mut state = SavedState::default();
        (state.sort, state.descending) = (Sort::Plays, true);
        let json = serde_json::to_string(&state).unwrap();
        let back: SavedState = serde_json::from_str(&json).unwrap();
        assert!(back.sort == Sort::Plays && back.descending);
        let old: SavedState = serde_json::from_str(r#"{"volume": 50.0}"#).unwrap();
        assert!(old.sort == Sort::Album && !old.descending);
        // a playlist's order is its own, and an old save keeps the songs as they were put in
        state.playlist_sort = Some(Sort::Title);
        let back: SavedState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert!(back.playlist_sort == Some(Sort::Title) && back.sort == Sort::Plays);
        assert!(old.playlist_sort.is_none() && !old.playlist_descending);
    }

    #[test]
    fn an_unchanged_state_is_not_written_again() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("player.json");
        let mut state = SavedState::load(&path).unwrap();
        let mut last = Saved::default();
        state.save_changed(&path, &mut last, true).unwrap();
        fs::write(&path, b"marker").unwrap();
        state.save_changed(&path, &mut last, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"marker");
        // playing on is not worth a write every time; stopping there is, and so is anything else
        state.position = 3.0;
        state.save_changed(&path, &mut last, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"marker");
        state.save_changed(&path, &mut last, false).unwrap();
        assert_eq!(SavedState::load(&path).unwrap().position, 3.0);
        state.position = 4.0;
        state.volume = 12.0;
        state.save_changed(&path, &mut last, true).unwrap();
        assert_eq!(SavedState::load(&path).unwrap().position, 4.0);
    }
}
