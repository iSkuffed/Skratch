//! The Settings page: every setting in one place, sorted into categories, with what each one
//! does written beneath it instead of hidden in a hover. The sidebar keeps its own short form
//! of the same toggles.
use super::{Skratch, listen::FADE_HINT};
use crate::{
    service::Command,
    state::{SavedState, SettingsPage},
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
/// Space between the two columns of cards on Appearance.
const GAP: f32 = 24.0;
/// The narrowest the second column on Appearance may be before it goes under the first.
const SIDE_MIN: f32 = 340.0;

/// A yes/no setting, shared by the sidebar (a checkbox with the hint on hover) and the
/// Settings page (a row with the hint written out and a switch).
pub(super) struct Toggle {
    label: &'static str,
    /// `{looked_up}` stands for how many songs have had fixes looked up so far.
    hint: &'static str,
    /// Reads and writes the saved field, flipping the ones stored as "off".
    get: fn(&SavedState) -> bool,
    set: fn(&mut SavedState, bool),
    /// Greyed out unless this holds.
    enabled: fn(&SavedState) -> bool,
}

const DOUBLE_CLICK: Toggle = Toggle {
    label: "Double-click to play",
    hint: "Off: a single click starts a track.",
    get: |s| s.double_click,
    set: |s, on| s.double_click = on,
    enabled: |_| true,
};
const LYRICS_ONLINE: Toggle = Toggle {
    label: "Look up lyrics online",
    hint: "Missing lyrics are fetched from lrclib.net, which is sent the artist, title, album and length.",
    get: |s| s.lyrics_online,
    set: |s, on| s.lyrics_online = on,
    enabled: |_| true,
};
const NETEASE: Toggle = Toggle {
    label: "Also try NetEase Cloud Music",
    hint: "When lrclib.net has nothing or is down, music.163.com is asked with the artist, title and length.",
    get: |s| !s.lyrics_no_fallback,
    set: |s, on| s.lyrics_no_fallback = !on,
    enabled: |s| s.lyrics_online,
};
const GENIUS_LYRICS: Toggle = Toggle {
    label: "Also try Genius (plain text)",
    hint: "Last, when the others have nothing: genius.com is asked with the artist and title and its song page is read for the words. Plain lyrics only, no timing. Genius's terms do not allow automated use, so this is off until you switch it on.",
    get: |s| s.lyrics_genius,
    set: |s, on| s.lyrics_genius = on,
    enabled: |s| s.lyrics_online,
};
const GENIUS_COVERS: Toggle = Toggle {
    label: "Also look for covers on Genius",
    hint: "Cover searches (the Find cover online window and suggested covers) also ask genius.com for album covers, with the artist and album. Genius's terms do not allow automated use, so this is off until you switch it on. Covers from it are labelled Genius.",
    get: |s| s.cover_genius,
    set: |s, on| s.cover_genius = on,
    enabled: |_| true,
};
const ARTIST_PHOTOS: Toggle = Toggle {
    label: "Artist photos on the Artists page",
    hint: "Each artist's name is sent to Deezer, which answers with a picture; the pictures are kept in Skratch's own data and never touch your music folders. Off until you switch it on.",
    get: |s| s.artist_photos,
    set: |s, on| s.artist_photos = on,
    enabled: |_| true,
};
const LYRICS_EMBED: Toggle = Toggle {
    label: "Save lyrics into song files",
    hint: "Once a song has been played through, and when you look lyrics up for many songs, the lyrics Skratch holds for it are also written into the audio file's own tags. This changes your files, so it is off until you switch it on.",
    get: |s| s.lyrics_embed,
    set: |s, on| s.lyrics_embed = on,
    enabled: |_| true,
};
const SUGGEST: Toggle = Toggle {
    label: "Suggest fixes for songs",
    hint: "Songs missing an album, year, track number or cover are looked up on MusicBrainz, iTunes and the Cover Art Archive, which are sent the artist, title and length. A card on Now playing offers what turns up; nothing changes until you press Apply, and then the tags and cover are written into the song's file.",
    get: |s| !s.suggest_off,
    set: |s, on| s.suggest_off = !on,
    enabled: |_| true,
};
const SWEEP: Toggle = Toggle {
    label: "Also check other songs in the background",
    hint: "One song at a time, the one lined up next first, so the card is ready when it starts. {looked_up} looked up so far this time.",
    get: |s| !s.suggest_sweep_off,
    set: |s, on| s.suggest_sweep_off = !on,
    enabled: |s| !s.suggest_off,
};
pub(super) const GAPLESS: Toggle = Toggle {
    label: "Gapless playback",
    hint: "The next song is lined up ahead of time so albums play without a pause between tracks.",
    get: |s| !s.gapless_off,
    set: |s, on| s.gapless_off = !on,
    enabled: |_| true,
};

const UPDATE_CHECK: Toggle = Toggle {
    label: "Check for updates on start",
    hint: "Each start, GitHub is asked whether a newer Skratch is out; if one is, a small notice offers it. Nothing is installed until you press Install, and only once its signature checks out.",
    get: |s| !s.update_check_off,
    set: |s, on| s.update_check_off = !on,
    enabled: |_| true,
};

/// The toggles at the top of the sidebar's SETTINGS section, in its order.
pub(super) const SIDEBAR: [&Toggle; 9] = [
    &DOUBLE_CLICK,
    &LYRICS_ONLINE,
    &NETEASE,
    &GENIUS_LYRICS,
    &GENIUS_COVERS,
    &ARTIST_PHOTOS,
    &LYRICS_EMBED,
    &SUGGEST,
    &SWEEP,
];

pub(super) const EFFECTS: [Toggle; 6] = [
    Toggle {
        label: "Animations",
        hint: "Master switch for everything below.",
        get: |s| s.effects.animations,
        set: |s, on| s.effects.animations = on,
        enabled: |_| true,
    },
    Toggle {
        label: "Moving tonearm",
        hint: "It drops with a bounce, creeps inward as the song plays and lifts while you seek.",
        get: |s| s.effects.needle,
        set: |s, on| s.effects.needle = on,
        enabled: |s| s.effects.animations,
    },
    Toggle {
        label: "Scratch the record",
        hint: "Dragging the seek bar turns the record.",
        get: |s| s.effects.scratch,
        set: |s, on| s.effects.scratch = on,
        enabled: |s| s.effects.animations,
    },
    Toggle {
        label: "Lively seek bar",
        hint: "Playhead glow, bars that follow the bass, and the time under the pointer.",
        get: |s| s.effects.seek_life,
        set: |s, on| s.effects.seek_life = on,
        enabled: |s| s.effects.animations,
    },
    Toggle {
        label: "Transitions",
        hint: "Pages and the Now playing views fade in, cards rise in, covers crossfade and play/pause morphs.",
        get: |s| s.effects.transitions,
        set: |s, on| s.effects.transitions = on,
        enabled: |s| s.effects.animations,
    },
    Toggle {
        label: "Halo around the record",
        hint: "A soft glow in the song's colour around the record or cover on Now playing, swelling with the bass.",
        get: |s| s.effects.halo,
        set: |s, on| s.effects.halo = on,
        enabled: |_| true,
    },
];

pub(super) const LOOK: [Toggle; 4] = [
    Toggle {
        label: "Tint with the cover",
        hint: "Panels and the page background take a little of the playing cover's colour.",
        get: |s| s.look.mood,
        set: |s, on| s.look.mood = on,
        enabled: |_| true,
    },
    Toggle {
        label: "Shadows and edges",
        hint: "Soft shadows under covers and a light edge on the player bar.",
        get: |s| s.look.depth,
        set: |s, on| s.look.depth = on,
        enabled: |_| true,
    },
    Toggle {
        label: "Film grain",
        hint: "A faint noise over everything; it hides banding in dark gradients.",
        get: |s| s.look.grain,
        set: |s, on| s.look.grain = on,
        enabled: |_| true,
    },
    Toggle {
        label: "Theme fonts",
        hint: "The theme's typefaces (DM Sans and DM Serif in Skratch Classic). Off: egui's default typeface.",
        get: |s| s.look.fonts,
        set: |s, on| s.look.fonts = on,
        enabled: |_| true,
    },
];

impl Skratch {
    fn hint(&self, toggle: &Toggle) -> String {
        toggle
            .hint
            .replace("{looked_up}", &self.suggest.looked_up.to_string())
    }

    /// The sidebar's form of a toggle: a checkbox with its explanation on hover.
    pub(super) fn check(&mut self, ui: &mut egui::Ui, toggle: &Toggle) {
        let hint = self.hint(toggle);
        let mut on = (toggle.get)(&self.state);
        ui.add_enabled_ui((toggle.enabled)(&self.state), |ui| {
            style::checkbox(ui, &mut on, toggle.label)
        })
        .inner
        .on_hover_text(hint);
        (toggle.set)(&mut self.state, on);
    }

    /// The page's form: a row with the explanation written out and a switch.
    fn switch_row(&mut self, ui: &mut egui::Ui, toggle: &Toggle) {
        let hint = self.hint(toggle);
        let mut on = (toggle.get)(&self.state);
        row(
            ui,
            (toggle.enabled)(&self.state),
            toggle.label,
            &hint,
            |ui| {
                style::switch(ui, &mut on);
            },
        );
        (toggle.set)(&mut self.state, on);
    }

    /// A card of toggles, with a thin line between them.
    fn switch_card<'a>(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        toggles: impl IntoIterator<Item = &'a Toggle>,
    ) {
        card(ui, title, |ui| {
            for (i, toggle) in toggles.into_iter().enumerate() {
                if i > 0 {
                    divider(ui);
                }
                self.switch_row(ui, toggle);
            }
        });
    }

    pub(super) fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.heading("Settings");
        ui.label(
            RichText::new("The sidebar keeps the everyday ones at hand; everything is here.")
                .color(style::cream_dim()),
        );
        ui.add_space(16.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(NAV, ui.available_height()),
                Layout::top_down_justified(Align::Min),
                |ui| {
                    ui.set_width(NAV);
                    ui.spacing_mut().button_padding = egui::vec2(10.0, 6.0);
                    for page in SettingsPage::ALL {
                        let open = self.state.settings_page == page;
                        let label = RichText::new(page.title()).size(15.0).color(if open {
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
                        // Appearance may take two columns (see `settings_page`)
                        let most = if self.state.settings_page == SettingsPage::Appearance {
                            2.0 * CARD_WIDTH + GAP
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

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        match self.state.settings_page {
            SettingsPage::General => {
                card(ui, "Library lists", |ui| self.switch_row(ui, &DOUBLE_CLICK));
                card(ui, "Setup", |ui| {
                    row(
                        ui,
                        true,
                        "Run setup again",
                        "Opens the welcome page: music folder, mpv for playback, and yt-dlp and ffmpeg for downloads.",
                        |ui| {
                            if ui.button("Run setup...").clicked() {
                                self.open_setup(false);
                            }
                        },
                    );
                });
                card(ui, "Updates", |ui| {
                    self.switch_row(ui, &UPDATE_CHECK);
                    divider(ui);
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
                });
            }
            SettingsPage::Lyrics => {
                self.switch_card(
                    ui,
                    "Lyrics",
                    [&LYRICS_ONLINE, &NETEASE, &GENIUS_LYRICS, &LYRICS_EMBED],
                );
                self.switch_card(ui, "Pictures", [&GENIUS_COVERS, &ARTIST_PHOTOS]);
            }
            SettingsPage::Suggestions => {
                self.switch_card(ui, "Tags and covers", [&SUGGEST, &SWEEP]);
            }
            SettingsPage::Playback => {
                card(ui, "Between songs", |ui| {
                    self.switch_row(ui, &GAPLESS);
                    divider(ui);
                    row(ui, true, "Fade between songs", FADE_HINT, |ui| {
                        self.fade_picker(ui)
                    });
                    divider(ui);
                    let hint = self.state.loudness.hint();
                    row(ui, true, "Even out loudness", hint, |ui| {
                        self.loudness_picker(ui)
                    });
                });
            }
            SettingsPage::Appearance => {
                // the theme's own settings take a second column when there is room for one
                let width = ui.available_width();
                let side = (width - CARD_WIDTH - GAP).min(CARD_WIDTH);
                if side >= SIDE_MIN {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        ui.vertical(|ui| {
                            ui.set_width(CARD_WIDTH);
                            self.appearance_cards(ui);
                        });
                        ui.vertical(|ui| {
                            ui.set_width(side);
                            self.theme_options_card(ui);
                        });
                    });
                } else {
                    ui.set_max_width(width.min(CARD_WIDTH));
                    self.appearance_cards(ui);
                    self.theme_options_card(ui);
                }
            }
            SettingsPage::Library => self.library_settings(ui),
            SettingsPage::About => {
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
                });
            }
        }
    }

    fn appearance_cards(&mut self, ui: &mut egui::Ui) {
        card(ui, "Theme", |ui| self.theme_picker(ui));
        self.switch_card(ui, "Look", &LOOK);
        self.switch_card(ui, "Effects", &EFFECTS);
    }

    /// The settings the theme in use offers; each theme keeps its own.
    fn theme_options_card(&mut self, ui: &mut egui::Ui) {
        let title = format!("{} settings", style::theme().name);
        card(ui, &title, |ui| {
            row(
                ui,
                true,
                "Now playing shows",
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

    /// Music folders and the library, as in the sidebar but with the whole paths shown.
    fn library_settings(&mut self, ui: &mut egui::Ui) {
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
            row(
                ui,
                !self.busy,
                &tracks,
                "Folders update automatically; a refresh reads them all again.",
                |ui| {
                    if ui.button("Refresh library").clicked() {
                        self.command(Command::Refresh);
                    }
                },
            );
        });
    }
}

/// A titled, rounded card like the ones on the Downloads page.
fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(11.0)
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
fn row(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    hint: &str,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_space(10.0);
        ui.horizontal_top(|ui| {
            let text = (ui.available_width() - CONTROL).max(160.0);
            ui.vertical(|ui| {
                ui.set_width(text);
                ui.label(RichText::new(label).size(14.5).color(style::cream()));
                ui.add_space(1.0);
                ui.label(RichText::new(hint).size(12.5).color(style::cream_dim()));
            });
            ui.with_layout(Layout::right_to_left(Align::Min), control);
        });
        ui.add_space(10.0);
    });
}

fn divider(ui: &mut egui::Ui) {
    let x = ui.max_rect().x_range();
    let y = ui.cursor().top();
    ui.painter().hline(
        x,
        y,
        egui::Stroke::new(1.0_f32, style::edge().gamma_multiply(0.6)),
    );
    ui.add_space(1.0);
}
