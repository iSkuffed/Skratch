//! Every setting, in one list, and the Settings page. The list says where each setting shows:
//! the page (every setting, sorted into categories, with what each one does written beneath
//! it), the Now Playing drawer (short forms with the hint on hover), and the full-screen
//! visualizer's menu.
use super::{Skratch, keys};
use crate::{
    service::Command,
    state::{LyricSide, RhymeShow, SavedState, SettingsPage},
    style,
};
use eframe::egui::{self, Align, Frame, Layout, Margin, RichText};
use std::path::PathBuf;

/// Width of the category list on the left.
const NAV: f32 = 180.0;
/// The cards stop growing past this, so lines of text stay readable on a wide window.
const CARD_WIDTH: f32 = 660.0;
/// Room kept on the right of each row for its control.
const CONTROL: f32 = 150.0;
/// Space between the two columns of cards.
const GAP: f32 = 24.0;
/// The narrowest a column may be before the second goes under the first.
const COLUMN_MIN: f32 = 380.0;
/// The widest a column grows when there are two.
const COLUMN_MAX: f32 = 720.0;

/// Where a setting shows; a setting's `places` is a set of these.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Place {
    /// The Settings page: a row with the hint written out.
    Page = 2,
    /// The drawer on Now Playing.
    Drawer = 4,
    /// The full-screen visualizer's menu.
    Full = 8,
}

const PAGE: u8 = Place::Page as u8;
const DRAWER: u8 = Place::Drawer as u8;
const FULL: u8 = Place::Full as u8;

/// Settings that belong together: a card on the page and a section in the drawer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Lists,
    Shortcuts,
    Updates,
    Lyrics,
    Pictures,
    Suggestions,
    Playback,
    ListenBrainz,
    Theme,
    Look,
    Effects,
    Visualizer,
    LyricDisplay,
}

impl Group {
    /// In the order the page shows them.
    const ALL: [Self; 13] = [
        Self::Lists,
        Self::Shortcuts,
        Self::Updates,
        Self::Lyrics,
        Self::Pictures,
        Self::Suggestions,
        Self::Playback,
        Self::ListenBrainz,
        Self::Theme,
        Self::Look,
        Self::Effects,
        Self::Visualizer,
        Self::LyricDisplay,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Lists => "Library lists",
            Self::Shortcuts => "Shortcuts",
            Self::Updates => "Updates",
            // the finding and the showing of lyrics are on different pages, so both can say it
            Self::Lyrics | Self::LyricDisplay => "Lyrics",
            Self::Pictures => "Pictures",
            Self::Suggestions => "Suggested fixes",
            Self::Playback => "Playback",
            Self::ListenBrainz => "ListenBrainz",
            Self::Theme => "Theme",
            Self::Look => "Look",
            Self::Effects => "Effects",
            Self::Visualizer => "Visualizer",
        }
    }
}

pub(super) enum Kind {
    /// Yes or no. Reads and writes the saved field, flipping the ones stored as "off".
    Switch {
        get: fn(&SavedState) -> bool,
        set: fn(&mut SavedState, bool),
    },
    /// A choice that is not yes or no: draws only its widgets, and each place puts the label
    /// and hint round them.
    Control {
        draw: fn(&mut Skratch, &mut egui::Ui),
        fit: Fit,
    },
}

/// How a control's widgets sit next to its label.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Fit {
    /// One small widget, beside the label everywhere.
    Beside,
    /// A row of choices: beside the label in the drawer, under the hint on the page.
    Row,
    /// Widgets one under another, under the label everywhere.
    Stack,
}

/// One setting. This list is the only place a setting's name, hint and field are written.
pub(super) struct Setting {
    label: &'static str,
    /// `{looked_up}` stands for how many songs have had fixes looked up so far, `{loudness}` for
    /// what the chosen loudness mode does.
    hint: &'static str,
    group: Group,
    places: u8,
    /// Greyed out unless this holds.
    enabled: fn(&SavedState) -> bool,
    kind: Kind,
}

const fn switch(
    label: &'static str,
    hint: &'static str,
    group: Group,
    places: u8,
    get: fn(&SavedState) -> bool,
    set: fn(&mut SavedState, bool),
) -> Setting {
    Setting {
        label,
        hint,
        group,
        places,
        enabled: |_| true,
        kind: Kind::Switch { get, set },
    }
}

const fn control(
    label: &'static str,
    hint: &'static str,
    group: Group,
    places: u8,
    draw: fn(&mut Skratch, &mut egui::Ui),
    fit: Fit,
) -> Setting {
    Setting {
        label,
        hint,
        group,
        places,
        enabled: |_| true,
        kind: Kind::Control { draw, fit },
    }
}

impl Setting {
    /// Greyed out unless `enabled` holds.
    const fn only_if(mut self, enabled: fn(&SavedState) -> bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Every setting, in the order they are shown.
static SETTINGS: &[Setting] = &[
    switch(
        "Double-click to play",
        "Off: a single click starts a track.",
        Group::Lists,
        PAGE,
        |s| s.double_click,
        |s, on| s.double_click = on,
    ),
    switch(
        "Smart playlists",
        "Recently Added, Most Played, Top Rated and Never Played are listed under Playlists. Skratch keeps them up to date; you cannot change their songs.",
        Group::Lists,
        PAGE,
        |s| !s.smart_off,
        |s, on| s.smart_off = !on,
    ),
    switch(
        "Keyboard shortcuts",
        "The keys listed below. Off: none of them does anything, and Skratch leaves those keys alone.",
        Group::Shortcuts,
        PAGE,
        |s| !s.shortcuts_off,
        |s, on| s.shortcuts_off = !on,
    ),
    switch(
        "Check for updates on start",
        "Each start, GitHub is asked whether a newer Skratch is out; if one is, a small notice offers it. Nothing is installed until you press Install, and only once its signature checks out.",
        Group::Updates,
        // a package's own updates replace this, so packaged builds leave it out
        if skratch::update::PACKAGED.is_some() { 0 } else { PAGE },
        |s| !s.update_check_off,
        |s, on| s.update_check_off = !on,
    ),
    switch(
        "Show what's new after an update",
        "The first start of a new version shows a small card in the corner; it lists the new features when you ask for them.",
        Group::Updates,
        PAGE,
        |s| !s.news_off,
        |s, on| s.news_off = !on,
    ),
    switch(
        "Look up lyrics online",
        "Missing lyrics are fetched from lrclib.net, which is sent the artist, title, album and length.",
        Group::Lyrics,
        PAGE,
        |s| s.lyrics_online,
        |s, on| s.lyrics_online = on,
    ),
    switch(
        "Also try NetEase Cloud Music",
        "When lrclib.net has nothing or is down, music.163.com is asked with the artist, title and length.",
        Group::Lyrics,
        PAGE,
        |s| !s.lyrics_no_fallback,
        |s, on| s.lyrics_no_fallback = !on,
    )
    .only_if(|s| s.lyrics_online),
    switch(
        "Also try Genius (plain text)",
        "Last, when the others have nothing: genius.com is asked with the artist and title and its song page is read for the words. Plain lyrics only, no timing. Genius's terms do not allow automated use, so this is off until you switch it on.",
        Group::Lyrics,
        PAGE,
        |s| s.lyrics_genius,
        |s, on| s.lyrics_genius = on,
    )
    .only_if(|s| s.lyrics_online),
    switch(
        "Save lyrics into song files",
        "Once a song has been played through, and when you look lyrics up for many songs, the lyrics Skratch holds for it are also written into the audio file's own tags. This changes your files, so it is off until you switch it on.",
        Group::Lyrics,
        PAGE,
        |s| s.lyrics_embed,
        |s, on| s.lyrics_embed = on,
    ),
    switch(
        "Also look for covers on Genius",
        "Cover searches (the Find cover online window and suggested covers) also ask genius.com for album covers, with the artist and album. Genius's terms do not allow automated use, so this is off until you switch it on. Covers from it are labelled Genius.",
        Group::Pictures,
        PAGE,
        |s| s.cover_genius,
        |s, on| s.cover_genius = on,
    ),
    switch(
        "Artist photos on the Artists page",
        "Each artist's name is sent to Deezer, which answers with a picture; the pictures are kept in Skratch's own data and never touch your music folders. Off until you switch it on.",
        Group::Pictures,
        PAGE,
        |s| s.artist_photos,
        |s, on| s.artist_photos = on,
    ),
    switch(
        "Suggest fixes for songs",
        "Songs missing an album, year, track number or cover are looked up on MusicBrainz, iTunes and the Cover Art Archive, which are sent the artist, title and length. A card on Now Playing offers what turns up; nothing changes until you press Apply, and then the tags and cover are written into the song's file.",
        Group::Suggestions,
        PAGE,
        |s| !s.suggest_off,
        |s, on| s.suggest_off = !on,
    ),
    switch(
        "Also check other songs in the background",
        "One song at a time, the one lined up next first, so the card is ready when it starts. {looked_up} looked up so far this time.",
        Group::Suggestions,
        PAGE,
        |s| !s.suggest_sweep_off,
        |s, on| s.suggest_sweep_off = !on,
    )
    .only_if(|s| !s.suggest_off),
    switch(
        "Gapless playback",
        "The next song is lined up ahead of time so albums play without a pause between tracks.",
        Group::Playback,
        PAGE,
        |s| !s.gapless_off,
        |s, on| s.gapless_off = !on,
    ),
    control(
        "Dropped songs",
        "What happens to songs dropped on the window or opened with Skratch: play now, or go to the end of the queue.",
        Group::Playback,
        PAGE,
        Skratch::drop_picker,
        Fit::Beside,
    ),
    control(
        "Fade between songs",
        "Each song fades out at its end and the next fades in. It dips and returns rather than overlapping two songs.",
        Group::Playback,
        PAGE,
        Skratch::fade_picker,
        Fit::Beside,
    ),
    control(
        "Even out loudness",
        "{loudness}",
        Group::Playback,
        PAGE,
        Skratch::loudness_picker,
        Fit::Beside,
    ),
    control(
        "Play through",
        "Where the sound goes. A device that is not connected falls back to the system default, and Skratch says so.",
        Group::Playback,
        PAGE,
        Skratch::output_picker,
        Fit::Stack,
    ),
    switch(
        "Keep the mini player on top",
        "The mini player stays above other windows. This works on X11, Windows and KDE; other Wayland desktops do not allow it.",
        Group::Playback,
        PAGE,
        |s| s.mini_on_top,
        |s, on| s.mini_on_top = on,
    ),
    switch(
        "Send listens to ListenBrainz",
        "Each song you start shows as playing now, and each song that counts as played (half of it, or four minutes) is sent as a listen, with its artist, title, album and length. Songs opened from outside the library are never sent.",
        Group::ListenBrainz,
        PAGE,
        |s| s.listenbrainz,
        |s, on| s.listenbrainz = on,
    ),
    control(
        "ListenBrainz token",
        "Your user token. It is kept in Skratch's settings file and only ever sent to ListenBrainz.",
        Group::ListenBrainz,
        PAGE,
        |app, ui| {
            ui.add(
                egui::TextEdit::singleline(&mut app.state.listenbrainz_token)
                    .password(true)
                    .desired_width(300.0)
                    .hint_text("Paste the token here"),
            );
            ui.hyperlink_to("Get a token at listenbrainz.org/settings", "https://listenbrainz.org/settings/");
        },
        Fit::Stack,
    )
    .only_if(|s| s.listenbrainz),
    control(
        "Theme",
        "How Skratch looks. Theme files put in the themes folder join the list.",
        Group::Theme,
        PAGE,
        Skratch::theme_picker,
        Fit::Stack,
    ),
    switch(
        "Tint with the cover",
        "Panels and the page background take a little of the playing cover's colour.",
        Group::Look,
        PAGE,
        |s| s.look.mood,
        |s, on| s.look.mood = on,
    ),
    switch(
        "Shadows and edges",
        "Soft shadows under covers and a light edge on the player bar.",
        Group::Look,
        PAGE,
        |s| s.look.depth,
        |s, on| s.look.depth = on,
    ),
    switch(
        "Film grain",
        "A faint noise over everything; it hides banding in dark gradients.",
        Group::Look,
        PAGE,
        |s| s.look.grain,
        |s, on| s.look.grain = on,
    ),
    switch(
        "Theme fonts",
        "The theme's typefaces (DM Sans and DM Serif in Skratch Classic). Off: egui's default typeface.",
        Group::Look,
        PAGE,
        |s| s.look.fonts,
        |s, on| s.look.fonts = on,
    ),
    switch(
        "Window buttons on the right",
        "Close, maximise and minimise sit at the right end of the title bar, even in themes that put them on the left.",
        Group::Look,
        PAGE,
        |s| s.look.buttons_right,
        |s, on| s.look.buttons_right = on,
    ),
    switch(
        "Animations",
        "Master switch for everything below.",
        Group::Effects,
        PAGE,
        |s| s.effects.animations,
        |s, on| s.effects.animations = on,
    ),
    switch(
        "Moving tonearm",
        "It drops with a bounce, creeps inward as the song plays and lifts while you seek.",
        Group::Effects,
        PAGE,
        |s| s.effects.needle,
        |s, on| s.effects.needle = on,
    )
    .only_if(|s| s.effects.animations),
    switch(
        "Scratch the record",
        "Dragging the seek bar turns the record.",
        Group::Effects,
        PAGE,
        |s| s.effects.scratch,
        |s, on| s.effects.scratch = on,
    )
    .only_if(|s| s.effects.animations),
    switch(
        "Lively seek bar",
        "Playhead glow, bars that follow the bass, and the time under the pointer.",
        Group::Effects,
        PAGE,
        |s| s.effects.seek_life,
        |s, on| s.effects.seek_life = on,
    )
    .only_if(|s| s.effects.animations),
    switch(
        "Transitions",
        "Pages and the Now Playing views fade in, cards rise in, covers crossfade and play/pause morphs.",
        Group::Effects,
        PAGE,
        |s| s.effects.transitions,
        |s, on| s.effects.transitions = on,
    )
    .only_if(|s| s.effects.animations),
    switch(
        "Halo around the record",
        "A soft glow in the song's colour around the record or cover on Now Playing, swelling with the bass.",
        Group::Effects,
        PAGE | DRAWER,
        |s| s.effects.halo,
        |s, on| s.effects.halo = on,
    ),
    switch(
        "Ambient light behind videos",
        super::video::AMBIENT_HINT,
        Group::Effects,
        PAGE | DRAWER,
        |s| s.video.ambient,
        |s, on| s.video.ambient = on,
    ),
    switch(
        "Moving Covers",
        "Songs that have a moving or animated cover show it on Now Playing and in the mini player instead of the still cover. Off, they only show the still one.",
        Group::Effects,
        PAGE | DRAWER,
        |s| !s.moving_off,
        |s, on| s.moving_off = !on,
    ),
    switch(
        "Moving Background",
        "When the song has a moving cover, the whole video also plays behind Now Playing and the lyrics, blurred, and the app takes its colour from it.",
        Group::Effects,
        PAGE | DRAWER,
        |s| !s.moving_back_off,
        |s, on| s.moving_back_off = !on,
    ),
    control(
        "Style",
        "How the sound is drawn. Off shows nothing in its place.",
        Group::Visualizer,
        PAGE | DRAWER | FULL,
        Skratch::viz_style_picker,
        Fit::Row,
    ),
    switch(
        "Show behind Up next and Library",
        "Those lists have the visualizer, darkened, behind them.",
        Group::Visualizer,
        PAGE | DRAWER,
        |s| s.visualizer.behind_lists,
        |s, on| s.visualizer.behind_lists = on,
    ),
    switch(
        "Spinning record",
        "The record turns in the middle of the full-screen visualizer.",
        Group::Visualizer,
        PAGE | FULL,
        |s| s.visualizer.record,
        |s, on| s.visualizer.record = on,
    ),
    switch(
        "Falling peak caps",
        "Bright caps hang above the bars and drop slowly back down.",
        Group::Visualizer,
        PAGE | DRAWER | FULL,
        |s| s.visualizer.peak_caps,
        |s, on| s.visualizer.peak_caps = on,
    ),
    switch(
        "Reflection (bars)",
        "A faded copy of the bars beneath them.",
        Group::Visualizer,
        PAGE | DRAWER | FULL,
        |s| s.visualizer.reflection,
        |s, on| s.visualizer.reflection = on,
    ),
    switch(
        "Lyrics",
        "Show the lyrics over the visualizer, on its tab and full screen.",
        Group::LyricDisplay,
        PAGE | DRAWER | FULL,
        |s| s.visualizer.lyrics,
        |s, on| s.visualizer.lyrics = on,
    ),
    control(
        "Lyrics at",
        "Which side of the full-screen visualizer the lyrics sit on.",
        Group::LyricDisplay,
        PAGE | FULL,
        |app, ui| {
            let cfg = &mut app.state.visualizer;
            for side in LyricSide::ALL {
                ui.selectable_value(&mut cfg.lyric_side, side, side.title());
            }
        },
        Fit::Row,
    )
    .only_if(|s| s.visualizer.lyrics),
    switch(
        "Fade lines away from the current one",
        "Lines shrink and fade the further they are from the one being sung.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.fade,
        |s, on| s.lyric_style.fade = on,
    ),
    switch(
        "Smaller, dimmer (ad-libs)",
        "Words in (brackets) are drawn smaller and dimmer than the rest of the line.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.ad_libs,
        |s, on| s.lyric_style.ad_libs = on,
    ),
    switch(
        "Show text effects ({wave|...})",
        "Draw the effects written into the lyrics, such as {wave|these words}.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.effects,
        |s, on| s.lyric_style.effects = on,
    ),
    switch(
        "Effects only on the line being sung",
        "The other lines stay plain, like a lyric video.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.effects_live_only,
        |s, on| s.lyric_style.effects_live_only = on,
    ),
    switch(
        "Animate effects",
        "Rainbow, wave and shake move; off holds them still.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.animate,
        |s, on| s.lyric_style.animate = on,
    ),
    switch(
        "Fill the sung line as it goes",
        "The line being sung fills with the accent colour as the song reaches each word.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.sweep,
        |s, on| s.lyric_style.sweep = on,
    ),
    switch(
        "Soft shadow behind the lyrics",
        "A faint dark halo behind the text, so it reads over bright covers and moving bars.",
        Group::LyricDisplay,
        PAGE | DRAWER | FULL,
        |s| s.lyric_style.shadow,
        |s, on| s.lyric_style.shadow = on,
    ),
    switch(
        "Say where the lyrics came from",
        "A small line under the lyrics names where they were found, such as LRCLIB.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.source,
        |s, on| s.lyric_style.source = on,
    ),
    switch(
        "Logo scratches when a line says \"scratch\"",
        "The Skratch logo scrubs like a record when the line being sung says scratch.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |s| s.lyric_style.logo_scratch,
        |s, on| s.lyric_style.logo_scratch = on,
    ),
    control(
        "Rhymes",
        "Rhyming words are coloured alike: on every line, only on the one being sung, or nowhere.",
        Group::LyricDisplay,
        PAGE | DRAWER,
        |app, ui| {
            let style = &mut app.state.lyric_style;
            for (shown, name) in [
                (RhymeShow::Off, "Off"),
                (RhymeShow::Current, "Current line"),
                (RhymeShow::All, "All lines"),
            ] {
                ui.selectable_value(&mut style.rhymes, shown, name);
            }
        },
        Fit::Row,
    ),
];

/// The settings of `group` that show in `place`, in order.
pub(super) fn shown(place: Place, group: Group) -> impl Iterator<Item = &'static Setting> {
    SETTINGS
        .iter()
        .filter(move |s| s.group == group && s.places & place as u8 != 0)
}

/// The groups with something to show in `place`, in order.
pub(super) fn groups(place: Place) -> impl Iterator<Item = Group> {
    Group::ALL
        .into_iter()
        // Updates always says which version this is, even with its switch left out
        .filter(move |&group| {
            (group == Group::Updates && matches!(place, Place::Page))
                || shown(place, group).next().is_some()
        })
}

impl Skratch {
    fn hint(&self, setting: &Setting) -> String {
        setting
            .hint
            .replace("{looked_up}", &self.suggest.looked_up.to_string())
            .replace("{loudness}", self.state.loudness.hint())
    }

    /// The short form, for the drawer and the full-screen menu: a checkbox, or the label followed by
    /// the control, with the explanation on hover.
    pub(super) fn compact(&mut self, ui: &mut egui::Ui, setting: &Setting) {
        let hint = self.hint(setting);
        let enabled = (setting.enabled)(&self.state);
        match setting.kind {
            Kind::Switch { get, set } => {
                let mut on = get(&self.state);
                ui.add_enabled_ui(enabled, |ui| style::checkbox(ui, &mut on, setting.label))
                    .inner
                    .on_hover_text(hint);
                set(&mut self.state, on);
            }
            Kind::Control {
                draw,
                fit: Fit::Stack,
            } => {
                ui.add_enabled_ui(enabled, |ui| {
                    // the group's header already says it when the two are the same
                    if setting.label != setting.group.title() {
                        ui.label(setting.label).on_hover_text(&hint);
                    }
                    draw(self, ui);
                });
            }
            Kind::Control { draw, .. } => {
                ui.add_enabled_ui(enabled, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(setting.label);
                        draw(self, ui);
                    })
                    .response
                    .on_hover_text(hint);
                });
            }
        }
    }

    /// Every setting of `group` that shows in `place`, in their short form.
    pub(super) fn compact_group(&mut self, ui: &mut egui::Ui, place: Place, group: Group) {
        for setting in shown(place, group) {
            self.compact(ui, setting);
        }
    }

    /// The page's form: a row with the explanation written out and the control on the right,
    /// or under the explanation when it is more than one widget.
    fn page_row(&mut self, ui: &mut egui::Ui, setting: &Setting) {
        let hint = self.hint(setting);
        let enabled = (setting.enabled)(&self.state);
        match setting.kind {
            Kind::Switch { get, set } => {
                let mut on = get(&self.state);
                row(ui, enabled, setting.label, &hint, |ui| {
                    style::switch(ui, &mut on);
                });
                set(&mut self.state, on);
            }
            Kind::Control {
                draw,
                fit: Fit::Beside,
            } => {
                row(ui, enabled, setting.label, &hint, |ui| draw(self, ui));
            }
            Kind::Control { draw, fit } => {
                ui.add_enabled_ui(enabled, |ui| {
                    ui.add_space(10.0);
                    text(ui, setting.label, &hint);
                    ui.add_space(6.0);
                    if fit == Fit::Row {
                        ui.horizontal_wrapped(|ui| draw(self, ui));
                    } else {
                        draw(self, ui);
                    }
                    ui.add_space(10.0);
                });
            }
        }
    }

    /// A card for each of `list` that has something to show, with a thin line between its settings.
    fn group_cards(&mut self, ui: &mut egui::Ui, list: &[Group]) {
        for group in groups(Place::Page).filter(|g| list.contains(g)) {
            card(ui, group.title(), |ui| {
                let mut rows = 0;
                for setting in shown(Place::Page, group) {
                    if rows > 0 {
                        divider(ui);
                    }
                    rows += 1;
                    self.page_row(ui, setting);
                }
                // actions that sit with a group's settings
                if group == Group::Updates {
                    if rows > 0 {
                        divider(ui);
                    }
                    self.update_row(ui);
                }
            });
        }
    }

    pub(super) fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.heading("Settings");
        ui.add_space(8.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(NAV, ui.available_height()),
                Layout::top_down_justified(Align::Min),
                |ui| {
                    ui.set_width(NAV);
                    ui.spacing_mut().button_padding = egui::vec2(10.0, 6.0);
                    for page in SettingsPage::ALL {
                        let open = self.state.settings_page == page;
                        let label =
                            RichText::new(page.title())
                                .size(style::size::NAME)
                                .color(if open {
                                    style::cream()
                                } else {
                                    style::cream_dim()
                                });
                        if ui.selectable_label(open, label).clicked() {
                            self.state.settings_page = page;
                        }
                    }
                },
            );
            ui.add_space(24.0);
            style::scroll()
                .id_salt(("settings-page", self.state.settings_page))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // the scroll area takes on the row's left-to-right layout otherwise
                    ui.vertical(|ui| {
                        // a little air between the cards and the scrollbar
                        // some pages take two columns (see `settings_page`)
                        let most = if self.state.settings_page.columns() {
                            2.0 * COLUMN_MAX + GAP
                        } else {
                            CARD_WIDTH
                        };
                        ui.set_max_width((ui.available_width() - 12.0).min(most));
                        self.settings_page(ui);
                        ui.add_space(24.0);
                    });
                });
        });
    }

    /// Two columns of cards when the page is wide enough for both, else one after the other.
    fn columns(
        &mut self,
        ui: &mut egui::Ui,
        left: impl FnOnce(&mut Self, &mut egui::Ui),
        right: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        let width = ui.available_width();
        if width >= 2.0 * COLUMN_MIN + GAP {
            let column = ((width - GAP) / 2.0).min(COLUMN_MAX);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                ui.vertical(|ui| {
                    ui.set_width(column);
                    left(self, ui);
                });
                ui.vertical(|ui| {
                    ui.set_width(column);
                    right(self, ui);
                });
            });
        } else {
            ui.set_max_width(width.min(CARD_WIDTH));
            left(self, ui);
            right(self, ui);
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        match self.state.settings_page {
            SettingsPage::General => self.columns(
                ui,
                |this, ui| this.group_cards(ui, &[Group::Lists]),
                |this, ui| {
                    this.group_cards(ui, &[Group::Updates]);
                    this.setup_card(ui);
                },
            ),
            SettingsPage::Lyrics => self.columns(
                ui,
                |this, ui| this.group_cards(ui, &[Group::Lyrics]),
                |this, ui| this.group_cards(ui, &[Group::Pictures]),
            ),
            SettingsPage::Appearance => self.columns(
                ui,
                |this, ui| this.group_cards(ui, &[Group::Theme, Group::Look]),
                |this, ui| {
                    this.theme_options_card(ui);
                    this.group_cards(ui, &[Group::Effects]);
                },
            ),
            SettingsPage::NowPlaying => self.columns(
                ui,
                |this, ui| this.group_cards(ui, &[Group::Visualizer]),
                |this, ui| this.group_cards(ui, &[Group::LyricDisplay]),
            ),
            SettingsPage::Library => self.columns(
                ui,
                |this, ui| this.folders_card(ui),
                |this, ui| this.add_folder_cards(ui),
            ),
            SettingsPage::Shortcuts => self.columns(
                ui,
                |this, ui| {
                    this.group_cards(ui, &[Group::Shortcuts]);
                    this.keys_cards(ui, &keys::Section::ALL[..2]);
                },
                |this, ui| {
                    this.keys_cards(ui, &keys::Section::ALL[2..]);
                    this.other_keys_card(ui);
                },
            ),
            SettingsPage::Suggestions => self.group_cards(ui, &[Group::Suggestions]),
            SettingsPage::Playback => self.group_cards(ui, &[Group::Playback, Group::ListenBrainz]),
            SettingsPage::Tools => self.tools_settings(ui),
            SettingsPage::About => self.about_cards(ui),
        }
    }

    /// A card of keys for each of these sections, drawn from the list in `keys`.
    fn keys_cards(&mut self, ui: &mut egui::Ui, sections: &[keys::Section]) {
        let on = !self.state.shortcuts_off;
        for section in sections {
            card(ui, section.title(), |ui| {
                let mut first = true;
                for shortcut in keys::LIST.iter().filter(|s| s.section == *section) {
                    if !first {
                        divider(ui);
                    }
                    first = false;
                    key_row(ui, on, shortcut.name, &shortcut.text());
                }
            });
        }
    }

    /// Keys that are handled where they apply, not in the list.
    fn other_keys_card(&mut self, ui: &mut egui::Ui) {
        let on = !self.state.shortcuts_off;
        card(ui, "Elsewhere", |ui| {
            for (i, (name, keys)) in keys::ELSEWHERE.iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                key_row(ui, on, name, keys);
            }
        });
        ui.label(
            RichText::new("Letters, arrows and Space leave a text box alone while you type in it.")
                .size(style::size::SMALL)
                .color(style::cream_dim()),
        );
    }

    fn setup_card(&mut self, ui: &mut egui::Ui) {
        card(ui, "Setup", |ui| {
            row(
                ui,
                true,
                "Run setup again",
                "Opens the welcome page: music folder, mpv for playback, and the download tools. Each tool can also be fetched or updated on the Tools & downloads page.",
                |ui| {
                    if ui.button("Run setup...").clicked() {
                        self.open_setup(false);
                    }
                },
            );
            if let Some(appimage) = skratch::desktop::appimage() {
                divider(ui);
                self.menu_row(ui, &appimage);
            }
        });
    }

    fn about_cards(&mut self, ui: &mut egui::Ui) {
        card(ui, "Skratch", |ui| {
            row(
                ui,
                true,
                &format!("Version {}", env!("CARGO_PKG_VERSION")),
                "A music player for the files on your own computer.",
                |ui| {
                    ui.hyperlink_to("Home page", style::HOME_URL);
                },
            );
            divider(ui);
            let data = self.data_dir.display().to_string();
            row(ui, true, "Skratch's own data", &data, |ui| {
                if ui.button("Copy path").clicked() {
                    ui.ctx().copy_text(data.clone());
                }
            });
            divider(ui);
            let logs = skratch::crash::dir(&self.data_dir);
            let hint = match skratch::crash::count(&self.data_dir) {
                0 => "Nothing has gone wrong so far. If Skratch ever crashes, a report is saved here; attach it to a bug report.".to_owned(),
                1 => "1 report saved. Attach it to a bug report on GitHub.".to_owned(),
                n => format!("{n} reports saved. Attach the newest to a bug report on GitHub."),
            };
            row(ui, true, "Crash reports", &hint, |ui| {
                if ui.button("Open log folder").clicked() {
                    let _ = std::fs::create_dir_all(&logs);
                    style::open_external(logs.as_os_str());
                }
            });
        });
    }

    /// Linux AppImage only: puts Skratch in the desktop's app menu, or takes it out.
    fn menu_row(&mut self, ui: &mut egui::Ui, appimage: &std::path::Path) {
        let added = skratch::desktop::is_added();
        let hint = if !self.menu_note.is_empty() {
            self.menu_note.clone()
        } else if added {
            "Skratch is in your app menu. If you move the AppImage, the entry follows it the next time Skratch starts.".to_owned()
        } else {
            "Adds Skratch with its icon to your desktop's app menu, so you can start it like any other app.".to_owned()
        };
        row(ui, true, "App menu", &hint, |ui| {
            let press = ui.button(if added {
                "Remove from app menu"
            } else {
                "Add to app menu"
            });
            if press.clicked() {
                let result = if added {
                    skratch::desktop::remove()
                } else {
                    skratch::desktop::add(appimage)
                };
                self.menu_note = match result {
                    Ok(()) => String::new(),
                    Err(error) => format!("That did not work: {error:#}"),
                };
            }
        });
    }

    /// Looks for a new version now, saying what the last look found.
    fn update_row(&mut self, ui: &mut egui::Ui) {
        let hint = "The new features of this version.";
        row(ui, true, "What's New", hint, |ui| {
            if ui.button("Show").clicked() {
                self.updates.show_news();
            }
        });
        divider(ui);
        if let Some(packager) = skratch::update::PACKAGED {
            let hint = format!(
                "This is version {}, installed through {packager}, which also brings its updates.",
                env!("CARGO_PKG_VERSION")
            );
            row(ui, true, "Updates", &hint, |_| {});
            return;
        }
        let hint = if self.updates.status.is_empty() {
            format!("This is version {}.", env!("CARGO_PKG_VERSION"))
        } else {
            self.updates.status.clone()
        };
        row(ui, true, "Look for a new version", &hint, |ui| {
            let check = egui::Button::new("Check now");
            if ui.add_enabled(!self.updates.checking, check).clicked() {
                self.check_for_updates();
            }
        });
    }

    /// The settings the theme in use offers; each theme keeps its own.
    fn theme_options_card(&mut self, ui: &mut egui::Ui) {
        let title = format!("{} settings", style::theme().name);
        card(ui, &title, |ui| {
            row(
                ui,
                true,
                "Now Playing shows",
                "A spinning record with its tonearm, or the cover as a large square. Each theme remembers its own choice.",
                |ui| {
                    let mut art = self.now_playing_art();
                    egui::ComboBox::from_id_salt("now-playing-art")
                        .width(80.0)
                        .selected_text(art.label())
                        .show_ui(ui, |ui| {
                            for choice in crate::theme::Art::ALL {
                                ui.selectable_value(&mut art, choice, choice.label());
                            }
                        });
                    if art != self.now_playing_art() {
                        self.set_now_playing_art(art);
                    }
                },
            );
        });
    }

    /// The music folders, each with its whole path.
    fn folders_card(&mut self, ui: &mut egui::Ui) {
        card(ui, "Music folders", |ui| {
            let mut remove = None;
            for (i, path) in self.sources.iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                row(ui, true, &name, &path.display().to_string(), |ui| {
                    if ui
                        .button("Remove")
                        .on_hover_text("Remove source from library. Files are kept.")
                        .clicked()
                    {
                        remove = Some(path.clone());
                    }
                });
            }
            if self.sources.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("No folders yet.").color(style::cream_dim()));
                ui.add_space(8.0);
            }
            if let Some(path) = remove {
                self.command(Command::Remove(path));
            }
        });
    }

    fn add_folder_cards(&mut self, ui: &mut egui::Ui) {
        card(ui, "Add a folder", |ui| {
            row(
                ui,
                true,
                "Choose a folder",
                "Skratch reads it where it is and never moves or copies your files.",
                |ui| {
                    if ui
                        .add_enabled(
                            self.folder_rx.is_none(),
                            egui::Button::new("Choose folder..."),
                        )
                        .clicked()
                    {
                        self.pick_folder();
                    }
                },
            );
            divider(ui);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let add = ui.add_enabled(
                        !self.source_text.trim().is_empty(),
                        egui::Button::new("Add path"),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.source_text)
                            .hint_text("Or paste an absolute path")
                            .desired_width(f32::INFINITY),
                    );
                    if add.clicked() {
                        let path = PathBuf::from(self.source_text.trim());
                        self.command(Command::Add(path));
                        self.source_text.clear();
                    }
                });
            });
            ui.add_space(10.0);
        });
        card(ui, "Library", |ui| {
            let tracks = format!("{} tracks", self.tracks.len());
            // Quick background rescans would otherwise flash the spinner.
            let busy_delay = std::time::Duration::from_millis(300);
            let slow = self.busy_since.is_some_and(|t| t.elapsed() > busy_delay);
            if self.busy && !slow {
                ui.ctx().request_repaint_after(busy_delay);
            }
            let hint = if slow {
                "Updating library..."
            } else {
                "Folders update automatically; a refresh reads them all again."
            };
            row(ui, !slow, &tracks, hint, |ui| {
                if ui.button("Refresh library").clicked() {
                    self.command(Command::Refresh);
                }
                if slow {
                    ui.spinner();
                }
            });
        });
    }
}

/// A titled, rounded card like the ones on the Downloads page.
pub(super) fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(style::size::CAPTION)
            .strong()
            .color(style::cream_dim()),
    );
    ui.add_space(4.0);
    Frame::new()
        .fill(style::raised().gamma_multiply(0.8))
        .stroke(egui::Stroke::new(1.0_f32, style::edge()))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(Margin::symmetric(16, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(20.0);
}

/// One setting: its name with the explanation beneath, and the control on the right.
pub(super) fn row(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    hint: &str,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_space(10.0);
        ui.horizontal_top(|ui| {
            let width = (ui.available_width() - CONTROL).max(160.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                text(ui, label, hint);
            });
            ui.with_layout(Layout::right_to_left(Align::Min), control);
        });
        ui.add_space(10.0);
    });
}

/// A key's name on the left and the key itself, in a small box, on the right.
fn key_row(ui: &mut egui::Ui, enabled: bool, name: &str, keys: &str) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(name)
                    .size(style::size::NAME)
                    .color(style::cream()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                Frame::new()
                    .fill(style::bg().gamma_multiply(0.6))
                    .stroke(egui::Stroke::new(1.0_f32, style::edge()))
                    .corner_radius(egui::CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new(keys).size(style::size::SMALL).monospace());
                    });
            });
        });
        ui.add_space(5.0);
    });
}

/// A setting's name with its explanation beneath.
fn text(ui: &mut egui::Ui, label: &str, hint: &str) {
    ui.label(
        RichText::new(label)
            .size(style::size::NAME)
            .color(style::cream()),
    );
    ui.add_space(1.0);
    ui.label(
        RichText::new(hint)
            .size(style::size::SMALL)
            .color(style::cream_dim()),
    );
}

pub(super) fn divider(ui: &mut egui::Ui) {
    let x = ui.max_rect().x_range();
    let y = ui.cursor().top();
    ui.painter().hline(
        x,
        y,
        egui::Stroke::new(1.0_f32, style::edge().gamma_multiply(0.6)),
    );
    ui.add_space(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_has_a_hint_and_is_on_the_page() {
        for setting in SETTINGS {
            assert!(!setting.hint.is_empty(), "{} has no hint", setting.label);
            assert!(
                setting.places & PAGE != 0,
                "{} is not on the page",
                setting.label
            );
        }
        // nothing is left out of the groups the places walk through
        let listed: usize = Group::ALL
            .iter()
            .map(|&g| shown(Place::Page, g).count())
            .sum();
        assert_eq!(listed, SETTINGS.len());
    }
}
