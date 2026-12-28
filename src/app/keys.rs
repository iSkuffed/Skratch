//! Every keyboard shortcut, in one list. `LIST` says what each key is called, which key it is,
//! where the Shortcuts page puts it and what it runs; the keys are handled, the Shortcuts page
//! drawn and the buttons' tooltips written from it, so they cannot disagree.
use super::{Action, SEARCH_ID, Skratch, View};
use crate::state::{NowPanel, SettingsPage};
use eframe::egui::{self, Key, Modifiers};
use skratch::queue::Repeat;

/// What the Shortcuts page groups the keys under, in its order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    Playback,
    Volume,
    Window,
    Pages,
}

impl Section {
    pub(super) const ALL: [Self; 4] = [Self::Playback, Self::Volume, Self::Window, Self::Pages];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Playback => "Playback",
            Self::Volume => "Volume",
            Self::Window => "Window",
            Self::Pages => "Pages",
        }
    }
}

/// What a key does.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Run {
    Search,
    Pause,
    /// Seconds to move, back or forward.
    Seek(f64),
    Previous,
    Next,
    /// Points to add to the volume, or take off.
    Volume(f64),
    Mute,
    Shuffle,
    Repeat,
    Mini,
    Page(View),
    Help,
}

impl Run {
    /// A held key repeats these, several times in a frame if the frame was slow.
    fn held(self) -> bool {
        matches!(self, Self::Seek(_) | Self::Volume(_))
    }

    /// Whether it still means something when the window shows only the mini player or a
    /// full-screen visualizer or video.
    fn on_top(self) -> bool {
        !matches!(self, Self::Mini | Self::Page(_) | Self::Help)
    }
}

pub(super) struct Shortcut {
    pub name: &'static str,
    mods: Modifiers,
    key: Key,
    pub section: Section,
    run: Run,
    /// Works while a text box has the keyboard (keys that are not letters, arrows or Space).
    typing: bool,
}

const fn key(
    name: &'static str,
    mods: Modifiers,
    key: Key,
    section: Section,
    run: Run,
    typing: bool,
) -> Shortcut {
    Shortcut {
        name,
        mods,
        key,
        section,
        run,
        typing,
    }
}

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;
use Section::{Pages, Playback, Volume, Window};

/// Every key. When two entries run the same thing, tooltips show the first.
pub(super) static LIST: &[Shortcut] = &[
    key(
        "Play Or Pause",
        NONE,
        Key::Space,
        Playback,
        Run::Pause,
        false,
    ),
    key(
        "Back 5 Seconds",
        NONE,
        Key::ArrowLeft,
        Playback,
        Run::Seek(-5.0),
        false,
    ),
    key(
        "Forward 5 Seconds",
        NONE,
        Key::ArrowRight,
        Playback,
        Run::Seek(5.0),
        false,
    ),
    key(
        "Previous Track",
        CTRL,
        Key::ArrowLeft,
        Playback,
        Run::Previous,
        false,
    ),
    key(
        "Next Track",
        CTRL,
        Key::ArrowRight,
        Playback,
        Run::Next,
        false,
    ),
    key("Shuffle", NONE, Key::S, Playback, Run::Shuffle, false),
    key("Repeat", NONE, Key::R, Playback, Run::Repeat, false),
    key(
        "Volume Up",
        CTRL,
        Key::ArrowUp,
        Volume,
        Run::Volume(5.0),
        false,
    ),
    key(
        "Volume Down",
        CTRL,
        Key::ArrowDown,
        Volume,
        Run::Volume(-5.0),
        false,
    ),
    key("Mute", NONE, Key::M, Volume, Run::Mute, false),
    key("Search", CTRL, Key::F, Window, Run::Search, true),
    key("Mini Player", CTRL, Key::M, Window, Run::Mini, true),
    key(
        "Settings",
        CTRL,
        Key::Comma,
        Window,
        Run::Page(View::Settings),
        true,
    ),
    key("Shortcuts", NONE, Key::F1, Window, Run::Help, true),
    key(
        "All Tracks",
        CTRL,
        Key::Num1,
        Pages,
        Run::Page(View::Tracks),
        true,
    ),
    key(
        "Albums",
        CTRL,
        Key::Num2,
        Pages,
        Run::Page(View::Albums),
        true,
    ),
    key(
        "Artists",
        CTRL,
        Key::Num3,
        Pages,
        Run::Page(View::Artists),
        true,
    ),
    key(
        "Play Queue",
        CTRL,
        Key::Num4,
        Pages,
        Run::Page(View::Queue),
        true,
    ),
    key(
        "Now Playing",
        CTRL,
        Key::Num5,
        Pages,
        Run::Page(View::Playing),
        true,
    ),
    key(
        "Downloads",
        CTRL,
        Key::Num6,
        Pages,
        Run::Page(View::Downloads),
        true,
    ),
    key(
        "Tidy Up",
        CTRL,
        Key::Num7,
        Pages,
        Run::Page(View::Tidy),
        true,
    ),
    key(
        "Settings",
        CTRL,
        Key::Num8,
        Pages,
        Run::Page(View::Settings),
        true,
    ),
];

/// Keys that are handled where they apply, listed on the Shortcuts page after the rest:
/// what it does and the key.
pub(super) const ELSEWHERE: &[(&str, &str)] = &[
    ("Select All (While Selecting)", "Ctrl+A"),
    ("Video Full Screen On Or Off", "F"),
    ("Leave Video Full Screen", "Esc"),
];

fn key_name(key: Key) -> &'static str {
    match key {
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::Comma => ",",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        other => other.name(),
    }
}

impl Shortcut {
    /// The key as the Shortcuts page and the tooltips write it: "Ctrl+Left".
    pub(super) fn text(&self) -> String {
        let ctrl = if self.mods.command {
            if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Ctrl+"
            }
        } else {
            ""
        };
        format!("{ctrl}{}", key_name(self.key))
    }
}

impl Shortcut {
    /// Takes this shortcut's key from the frame's input and returns how many times to run it.
    fn pressed(&self, ctx: &egui::Context) -> usize {
        let held = self.run.held();
        let repeated = !held
            && ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key, pressed: true, repeat: true, .. } if *key == self.key)
                })
            });
        let mut times = 0;
        // one call takes one key event, and a held key can bring several per frame
        while ctx.input_mut(|i| i.consume_key(self.mods, self.key)) {
            times += 1;
            if !held {
                break;
            }
        }
        if repeated { 0 } else { times }
    }
}

const PASSED_ON: &str = "keys_passed_on";

/// Runs in a pop-out after its content: the music's keys it left over work there too, from the
/// main window's next frame.
pub(super) fn pass_on(ctx: &egui::Context) {
    if !ctx.input(|i| i.focused) {
        return;
    }
    let typing = ctx.wants_keyboard_input();
    let mut runs = Vec::new();
    for shortcut in LIST {
        let run = shortcut.run;
        if run.on_top() && run != Run::Search && (!typing || shortcut.typing) {
            runs.extend(std::iter::repeat_n(run, shortcut.pressed(ctx)));
        }
    }
    if !runs.is_empty() {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(PASSED_ON), runs));
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

impl Skratch {
    /// Handles this frame's keys.
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        // keys are for Skratch's windows only; whatever else has focus (a game, say) keeps its own
        if self.state.shortcuts_off {
            return;
        }
        for run in ctx
            .data_mut(|d| d.remove_temp::<Vec<Run>>(egui::Id::new(PASSED_ON)))
            .unwrap_or_default()
        {
            if !matches!(run, Run::Seek(_)) || self.state.queue.current_id().is_some() {
                self.run_key(ctx, run);
            }
        }
        if !ctx.input(|i| i.focused) {
            return;
        }
        let typing = ctx.wants_keyboard_input();
        let covered = self.mini.on || self.viz.full || self.video.full;
        for shortcut in LIST {
            let run = shortcut.run;
            // arrow keys scrub only while something is loaded, and the page keys need a page
            // to show; the mini player's key brings the window back
            let usable = (!typing || shortcut.typing)
                && (!covered || run.on_top() || (run == Run::Mini && self.mini.on))
                && (!matches!(run, Run::Seek(_)) || self.state.queue.current_id().is_some());
            if !usable {
                continue;
            }
            for _ in 0..shortcut.pressed(ctx) {
                self.run_key(ctx, run);
            }
        }
    }

    fn run_key(&mut self, ctx: &egui::Context, run: Run) {
        match run {
            Run::Search => {
                if self.view == View::Playing {
                    // Up next and Library share one search box, so those two stay where they are
                    if !matches!(self.state.now_panel, NowPanel::UpNext | NowPanel::Library) {
                        self.state.now_panel = NowPanel::Library;
                        self.listed = None;
                    }
                } else if matches!(self.view, View::Downloads | View::Settings) {
                    self.view = View::Tracks;
                    self.selected_group = None;
                    self.rebuild();
                }
                ctx.memory_mut(|m| m.request_focus(egui::Id::new(SEARCH_ID)));
            }
            Run::Pause => self.perform(Action::Pause),
            Run::Seek(seconds) => self.perform(Action::Seek(self.state.position + seconds)),
            Run::Previous => self.perform(Action::Previous),
            Run::Next => self.perform(Action::Next),
            Run::Volume(step) => self.perform(Action::Volume(self.state.volume + step)),
            Run::Mute => {
                // the volume before it was muted, to come back to
                let volume = if self.state.volume > 0.0 {
                    self.unmuted = self.state.volume;
                    0.0
                } else {
                    self.unmuted
                };
                self.perform(Action::Volume(volume));
            }
            Run::Shuffle => {
                let on = !self.state.queue.shuffle;
                self.state.queue.set_shuffle(on);
            }
            Run::Repeat => self.cycle_repeat(),
            Run::Mini => self.toggle_mini(ctx),
            Run::Page(view) => self.show_view(view),
            Run::Help => {
                self.state.settings_page = SettingsPage::Shortcuts;
                if self.view != View::Settings {
                    self.show_view(View::Settings);
                }
            }
        }
    }

    /// Off, then every song, then the one song, then off.
    pub(super) fn cycle_repeat(&mut self) {
        self.state.queue.repeat = match self.state.queue.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
    }

    /// `text` and, if a key does the same, the key: "Shuffle: on  (S)".
    pub(super) fn tip(&self, text: &str, run: Run) -> String {
        match LIST.iter().find(|s| s.run == run) {
            Some(shortcut) if !self.state.shortcuts_off => {
                format!("{text}  ({})", shortcut.text())
            }
            _ => text.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_named_as_the_sidebar_names_them() {
        for s in LIST {
            if let Run::Page(view) = s.run {
                assert_eq!(s.name, view.title());
            }
        }
    }

    #[test]
    fn no_two_shortcuts_share_keys() {
        let mut seen = std::collections::HashSet::new();
        let others = ELSEWHERE.iter().map(|(_, keys)| (*keys).to_owned());
        for text in LIST.iter().map(Shortcut::text).chain(others) {
            assert!(seen.insert(text.clone()), "{text} is used twice");
        }
        // a key with no modifier would also answer to the same key with Shift or Alt held, so
        // two entries on one key must not differ only by those
        let mut keys = std::collections::HashSet::new();
        for s in LIST {
            assert!(
                keys.insert((s.mods.command, s.key)),
                "{} repeats a key",
                s.name
            );
        }
    }
}
