//! Themes: everything about the look that a user may change, read from TOML files. The built-in
//! ones live in `themes/` and are compiled in; users drop their own `*.toml` next to them in the
//! data folder. Every key has a default equal to Skratch Classic, so a theme file only needs the
//! keys it changes. `themes/classic.toml` lists them all with comments and is the format's manual.
use eframe::egui::Color32;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// The theme everyone starts with.
pub const DEFAULT: &str = "classic";

/// The themes compiled into Skratch, by key (the file name without `.toml`).
pub const BUILT_IN: [(&str, &str); 2] = [
    ("classic", include_str!("../themes/classic.toml")),
    ("liquid-glass", include_str!("../themes/liquid-glass.toml")),
];

/// A colour written as `"#rrggbb"` or `"#rrggbbaa"`; the alpha makes a surface see-through.
#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct Hex(pub Color32);

impl TryFrom<String> for Hex {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        let bad = || format!("\"{text}\" is not a colour like \"#f1e7d6\" or \"#f1e7d680\"");
        let digits = text.strip_prefix('#').ok_or_else(bad)?;
        let byte = |i: usize| {
            digits
                .get(i..i + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        };
        match (digits.len(), byte(0), byte(2), byte(4)) {
            (6, Some(r), Some(g), Some(b)) => Ok(Hex(Color32::from_rgb(r, g, b))),
            (8, Some(r), Some(g), Some(b)) => {
                let a = byte(6).ok_or_else(bad)?;
                Ok(Hex(Color32::from_rgba_unmultiplied(r, g, b, a)))
            }
            _ => Err(bad()),
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Hex {
    Hex(Color32::from_rgb(r, g, b))
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub name: String,
    pub author: String,
    pub description: String,
    pub base: Base,
    pub colors: Colors,
    pub shape: Shape,
    pub layout: Layout,
    pub glass: Glass,
    pub backdrop: Backdrop,
    pub effects: Effects,
    pub fonts: Fonts,
    pub turntable: Turntable,
    pub lyrics: Lyrics,
    pub visualizer: Visualizer,
    pub options: Options,
    /// The folder the theme file is in, for its relative font and image paths.
    #[serde(skip)]
    pub dir: Option<PathBuf>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "Skratch Classic".into(),
            author: "Skratch".into(),
            description: String::new(),
            base: Base::Dark,
            colors: Colors::default(),
            shape: Shape::default(),
            layout: Layout::default(),
            glass: Glass::default(),
            backdrop: Backdrop::default(),
            effects: Effects::default(),
            fonts: Fonts::default(),
            turntable: Turntable::default(),
            lyrics: Lyrics::default(),
            visualizer: Visualizer::default(),
            options: Options::default(),
            dir: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    Dark,
    Light,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub background: Hex,
    pub title_bar: Hex,
    pub sidebar: Hex,
    pub panel: Hex,
    pub player_bar: Hex,
    pub popup: Hex,
    pub field: Hex,
    pub raised: Hex,
    pub raised_hover: Hex,
    pub edge: Hex,
    pub separator: Hex,
    pub text: Hex,
    pub label: Hex,
    pub text_dim: Hex,
    pub text_hover: Hex,
    pub accent: Hex,
    pub follow_cover: bool,
    pub close_hover: Hex,
    pub danger: Hex,
}

impl Default for Colors {
    fn default() -> Self {
        Self {
            background: rgb(14, 12, 11),
            title_bar: rgb(19, 16, 15),
            sidebar: rgb(17, 14, 13),
            panel: rgb(25, 21, 19),
            player_bar: rgb(21, 18, 17),
            popup: rgb(25, 21, 19),
            field: rgb(14, 12, 11),
            raised: rgb(42, 36, 32),
            raised_hover: rgb(60, 51, 45),
            edge: rgb(60, 51, 46),
            separator: rgb(46, 39, 35),
            text: rgb(241, 231, 214),
            label: rgb(222, 212, 196),
            text_dim: rgb(150, 139, 126),
            text_hover: rgb(255, 255, 255),
            accent: rgb(240, 150, 78),
            follow_cover: true,
            close_hover: rgb(190, 66, 56),
            danger: rgb(235, 100, 90),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shape {
    pub window_radius: u8,
    pub card_radius: u8,
    pub widget_radius: u8,
    pub popup_radius: u8,
    pub menu_radius: u8,
    pub panel_radius: u8,
    pub player_radius: u8,
    pub item_spacing: [f32; 2],
    pub button_padding: [f32; 2],
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            window_radius: 12,
            card_radius: 12,
            widget_radius: 7,
            popup_radius: 10,
            menu_radius: 6,
            panel_radius: 18,
            player_radius: 18,
            item_spacing: [8.0, 7.0],
            button_padding: [4.0, 1.0],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    Plain,
    TrafficLights,
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStyle {
    Tick,
    Switch,
}

/// Which of the theme's colours something takes.
#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tint {
    Accent,
    Text,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    pub floating_panels: bool,
    pub panel_gap: f32,
    pub sidebar: Side,
    pub window_buttons: Side,
    pub window_button_style: ButtonStyle,
    pub checkbox_style: CheckStyle,
    pub logo_tint: Tint,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            floating_panels: false,
            panel_gap: 10.0,
            sidebar: Side::Left,
            window_buttons: Side::Right,
            window_button_style: ButtonStyle::Plain,
            checkbox_style: CheckStyle::Tick,
            logo_tint: Tint::Accent,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Glass {
    pub enabled: bool,
    pub highlight: f32,
    pub rim: f32,
    pub shadow: f32,
    /// How soft (in points) whatever lies under the glass looks through it; 0 is clear glass.
    pub frost: f32,
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            enabled: false,
            highlight: 0.10,
            rim: 0.14,
            shadow: 0.5,
            frost: 0.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropKind {
    Solid,
    Gradient,
    Cover,
    Image,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backdrop {
    pub kind: BackdropKind,
    pub gradient: Vec<Hex>,
    pub image: String,
    pub blur: f32,
    pub saturation: f32,
    pub dim: f32,
}

impl Default for Backdrop {
    fn default() -> Self {
        Self {
            kind: BackdropKind::Solid,
            gradient: Vec::new(),
            image: String::new(),
            blur: 4.0,
            saturation: 1.3,
            dim: 0.45,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Effects {
    pub grain: f32,
    pub mood: f32,
    pub wash: f32,
    pub shadows: f32,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            grain: 0.027,
            mood: 1.0,
            wash: 0.10,
            shadows: 1.0,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fonts {
    pub body: String,
    pub display: String,
    pub heading_size: f32,
}

impl Default for Fonts {
    fn default() -> Self {
        Self {
            body: "dm-sans".into(),
            display: "dm-serif".into(),
            heading_size: 26.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArmStyle {
    Classic,
    Metal,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Turntable {
    pub record: Hex,
    pub arm: Hex,
    pub arm_style: ArmStyle,
    pub halo_under_panels: bool,
    pub halo_reach: f32,
}

impl Default for Turntable {
    fn default() -> Self {
        Self {
            record: rgb(9, 8, 7),
            arm: rgb(120, 109, 98),
            arm_style: ArmStyle::Classic,
            halo_under_panels: false,
            halo_reach: 1.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Face {
    Body,
    Display,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lyrics {
    pub current: Tint,
    pub current_face: Face,
    pub others: f32,
    pub edge_fade: f32,
}

impl Default for Lyrics {
    fn default() -> Self {
        Self {
            current: Tint::Accent,
            current_face: Face::Body,
            others: 1.0,
            edge_fade: 0.0,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Visualizer {
    pub color: Tint,
    pub opacity: f32,
}

impl Default for Visualizer {
    fn default() -> Self {
        Self {
            color: Tint::Accent,
            opacity: 1.0,
        }
    }
}

/// What the Now playing page shows on its left.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Art {
    /// The turntable: a spinning record and its tonearm.
    #[default]
    Record,
    /// The cover, large, as a rounded square.
    Cover,
}

impl Art {
    pub const ALL: [Self; 2] = [Self::Record, Self::Cover];

    pub fn label(self) -> &'static str {
        match self {
            Self::Record => "Record",
            Self::Cover => "Cover",
        }
    }
}

/// The theme's own settings, which the user can change under Appearance; these are the
/// defaults, and each theme remembers what the user picked for it.
#[derive(Clone, PartialEq, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub now_playing_art: Art,
}

impl Theme {
    /// A path from the theme file, taken relative to the theme's folder.
    pub fn path(&self, path: &str) -> PathBuf {
        match &self.dir {
            Some(dir) => dir.join(path),
            None => PathBuf::from(path),
        }
    }
}

/// Reads a theme, or says what is wrong with it and on which line.
pub fn parse(text: &str) -> Result<Theme, String> {
    toml::from_str(text).map_err(|e: toml::de::Error| {
        let line = e
            .span()
            .map(|span| text[..span.start.min(text.len())].lines().count().max(1));
        let message = e.message().trim();
        match line {
            Some(line) => format!("line {line}: {message}"),
            None => message.to_string(),
        }
    })
}

/// Reads a theme file; relative paths in it are taken from its folder.
pub fn load(path: &Path) -> Result<Theme, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut theme = parse(&text)?;
    theme.dir = path.parent().map(Path::to_path_buf);
    Ok(theme)
}

static CURRENT: LazyLock<RwLock<Arc<Theme>>> = LazyLock::new(Default::default);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The theme in use. Cheap: one uncontended read lock and a reference count.
pub fn current() -> Arc<Theme> {
    CURRENT.read().map(|t| t.clone()).unwrap_or_default()
}

/// Puts `theme` in use from the next frame on.
pub fn set(theme: Theme) {
    if let Ok(mut slot) = CURRENT.write() {
        *slot = Arc::new(theme);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Goes up by one every time the theme changes, so the app can tell when to restyle.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_themes_parse_and_classic_is_the_default() {
        for (key, text) in BUILT_IN {
            parse(text).unwrap_or_else(|e| panic!("{key}: {e}"));
        }
        // classic.toml documents every key, so it must spell out exactly the defaults
        let mut classic = parse(BUILT_IN[0].1).unwrap();
        classic.description.clear();
        assert_eq!(classic, Theme::default());
    }

    #[test]
    fn a_partial_theme_keeps_the_defaults_and_errors_name_the_line() {
        let theme = parse("name = \"Mint\"\n[colors]\naccent = \"#33cc99\"\n").unwrap();
        assert_eq!(theme.name, "Mint");
        assert_eq!(theme.colors.accent.0, Color32::from_rgb(0x33, 0xcc, 0x99));
        assert_eq!(theme.colors.text, Colors::default().text);
        // a theme file from before `danger` existed still loads, with the classic red
        assert_eq!(theme.colors.danger, Colors::default().danger);
        assert_eq!(theme.shape, Shape::default());
        let see_through = parse("[colors]\npanel = \"#10203080\"").unwrap();
        assert_eq!(see_through.colors.panel.0.a(), 0x80);

        let error = parse("name = \"x\"\n\n[colors]\naccent = \"orange\"\n").unwrap_err();
        assert!(error.starts_with("line 4:"), "{error}");
        assert!(
            parse("[colours]\n").is_err(),
            "misspelt sections are reported"
        );
    }
}
