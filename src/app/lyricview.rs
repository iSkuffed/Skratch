//! Draws one lyric line: effects, dimmed ad-libs and rhyme colours, wrapped to the panel.
use eframe::egui::{
    self, Color32, FontId, Pos2, Response, Sense, TextFormat, Vec2, ecolor::Hsva, text::LayoutJob,
};
use skratch::{
    lyricfx::{self, ITALIC, LOUD, MOVING, PreparedLine, RAINBOW, SHAKE, WAVE},
    rhyme,
};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

/// What every line shares for one frame.
pub struct Look<'a> {
    pub style: &'a crate::state::LyricStyle,
    pub time: f64,
    /// The song reads right to left: lines with RTL letters all sit against the right edge.
    pub rtl: bool,
    pub fonts: FontEpoch,
}

/// One colour per rhyme group.
pub fn rhyme_color(group: usize) -> Color32 {
    Hsva::new(
        (group % rhyme::GROUPS) as f32 / rhyme::GROUPS as f32 + 0.02,
        0.55,
        0.98,
        1.0,
    )
    .into()
}

/// Rhyme marks for every line of a song, found verse by verse (blank lines divide verses).
pub fn rhyme_marks(lines: &[Arc<PreparedLine>]) -> Vec<Vec<Option<usize>>> {
    let mut marks = vec![Vec::new(); lines.len()];
    let mut start = 0;
    while start < lines.len() {
        if lines[start].plain.trim().is_empty() {
            start += 1;
            continue;
        }
        let end = lines[start..]
            .iter()
            .position(|l| l.plain.trim().is_empty())
            .map_or(lines.len(), |n| start + n);
        let verse: Vec<&str> = lines[start..end]
            .iter()
            .map(|line| line.plain.as_str())
            .collect();
        for (offset, found) in rhyme::mark_verse(&verse).into_iter().enumerate() {
            if !found.is_empty() {
                marks[start + offset] = verse[offset]
                    .char_indices()
                    .map(|(byte, _)| {
                        found
                            .iter()
                            .rfind(|mark| (mark.start..mark.end).contains(&byte))
                            .map(|mark| mark.group)
                    })
                    .collect();
            }
        }
        start = end;
    }
    marks
}

/// egui drops its galley cache when it replaces the font atlas or the fonts. An empty job
/// lets us recognize the same cache across frames without holding on to stale texture positions.
#[derive(Clone)]
pub struct FontEpoch {
    sentinel: Arc<egui::Galley>,
    dpi: f32,
    theme: u64,
}

impl FontEpoch {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            sentinel: ctx.fonts_mut(|fonts| fonts.layout_job(LayoutJob::default())),
            dpi: ctx.pixels_per_point(),
            theme: crate::theme::generation(),
        }
    }
}

impl PartialEq for FontEpoch {
    fn eq(&self, other: &Self) -> bool {
        self.dpi == other.dpi
            && self.theme == other.theme
            && Arc::ptr_eq(&self.sentinel, &other.sentinel)
    }
}

#[derive(Clone)]
struct RtlRows {
    fonts: FontEpoch,
    font: FontId,
    text: Arc<str>,
    wrap: f32,
    rows: Arc<[String]>,
}

pub fn rtl_rows(
    ctx: &egui::Context,
    id: egui::Id,
    fonts: &FontEpoch,
    font: FontId,
    text: &str,
    wrap: f32,
    measure: impl FnMut(&str) -> f32,
) -> Arc<[String]> {
    if let Some(saved) = ctx.data(|d| d.get_temp::<RtlRows>(id))
        && saved.fonts == *fonts
        && saved.font == font
        && saved.text.as_ref() == text
        && saved.wrap == wrap
    {
        return saved.rows;
    }
    let rows = Arc::from(skratch::rtl::rows(text, wrap, measure));
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            RtlRows {
                fonts: fonts.clone(),
                font,
                text: text.into(),
                wrap,
                rows: Arc::clone(&rows),
            },
        )
    });
    rows
}

struct Piece {
    galley: Arc<egui::Galley>,
    /// Coloured as a rhyme, so the sweep leaves its colour alone.
    rhymed: bool,
    at: Vec2,
    /// Effects and the char's position in the line, for the moving ones.
    fx: u8,
    index: usize,
    size: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct Look1 {
    size: f32,
    color: Color32,
    italic: bool,
    rhymed: bool,
}

/// The most a line is scaled up; lines wrap early enough for the scaled text to still fit.
pub const LIVE_SCALE: f32 = 1.25;

/// How one line is drawn.
pub struct Spec {
    pub size: f32,
    pub color: Color32,
    /// In the display face (the theme's heading type) instead of the body's.
    pub display: bool,
    /// Drawn this much bigger around the line's left edge (right edge for RTL lines). Scaling
    /// happens when painting, so the text is never laid out again and the list never moves
    /// while a line grows or shrinks.
    pub scale: f32,
    /// Opacity, applied when painting so that fading never needs the text laid out again.
    pub fade: f32,
    /// Draw the line's `{effect|words}` markup.
    pub effects: bool,
    /// How strongly rhyme colours show, 0 (plain text) to 1.
    pub rhyme: f32,
    /// How far through the line the singer is (0 to 1) and the colour of the part already sung.
    pub sweep: Option<(f32, Color32)>,
}

#[derive(Clone, PartialEq)]
struct AssemblyKey {
    fonts: FontEpoch,
    width: f32,
    pad: f32,
    size: f32,
    color: Color32,
    display: bool,
    effects: bool,
    adlibs: bool,
    auto_rhyme: bool,
    rhyme: f32,
    right: bool,
}

struct Assembly {
    pieces: Vec<Piece>,
    height: f32,
    any_moving: bool,
    weights: OnceLock<(Vec<f32>, f32)>,
}

#[derive(Clone)]
struct Assembled {
    line: Arc<PreparedLine>,
    key: AssemblyKey,
    layout: Arc<Assembly>,
}

#[derive(Clone)]
struct LineHeight(FontEpoch, f32);

pub fn clear_layouts(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        data.remove_by_type::<Assembled>();
        data.remove_by_type::<LineHeight>();
        data.remove_by_type::<RtlRows>();
    });
}

pub fn height_key(text: &str, width: f32, size: f32, display: bool) -> egui::Id {
    egui::Id::new(("lyric-height", text, width as i32, size as i32, display))
}

/// A distant line keeps its place in the scroll area even when there is nothing to paint.
pub fn reserve_hidden(ui: &mut egui::Ui, key: egui::Id, fonts: &FontEpoch) -> Option<Response> {
    let LineHeight(epoch, height) = ui.data(|d| d.get_temp::<LineHeight>(key))?;
    if epoch != *fonts {
        return None;
    }
    let rect = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), height));
    (!ui.clip_rect().expand(300.0).intersects(rect)).then(|| ui.allocate_rect(rect, Sense::click()))
}

fn assemble(
    painter: &egui::Painter,
    id: egui::Id,
    line: &PreparedLine,
    marks: &[Option<usize>],
    key: &AssemblyKey,
    rainbow_phase: f32,
) -> Assembly {
    let (base, color, rhyme, width, pad, right) = (
        key.size, key.color, key.rhyme, key.width, key.pad, key.right,
    );
    let parsed = &line.parsed;
    let effect = |i| if key.effects { parsed.fx[i] } else { 0 };
    let char_look = |i: usize| -> Look1 {
        let fx = effect(i);
        let mut size = base;
        let mut color = color;
        if fx & LOUD != 0 {
            size *= 1.25;
        }
        let adlib = key.adlibs && line.adlibs[i];
        if adlib {
            size *= 0.82;
            color = color.gamma_multiply(0.7);
        }
        // a rhyme set by hand beats the dictionary's guess
        let set = match parsed.rhyme[i] {
            0 => marks.get(i).copied().flatten(),
            lyricfx::NO_RHYME => None,
            n => Some(usize::from(n) - 1),
        };
        let rhymed = set.is_some() && rhyme > 0.0;
        if let Some(g) = set
            && rhyme > 0.0
        {
            color = color.lerp_to_gamma(rhyme_color(g), rhyme);
        }
        if fx & RAINBOW != 0 {
            color = Hsva::new((i as f32 * 0.06 + rainbow_phase).fract(), 0.6, 1.0, 1.0).into();
        }
        Look1 {
            size,
            color,
            italic: fx & ITALIC != 0 || adlib,
            rhymed,
        }
    };

    let wrap = width / LIVE_SCALE;
    let font = |size| {
        if key.display {
            crate::style::display(size)
        } else {
            FontId::proportional(size)
        }
    };
    let layout = |text: String, look: Look1| {
        let mut job = LayoutJob::default();
        job.append(
            &text,
            0.0,
            TextFormat {
                font_id: font(look.size),
                color: look.color,
                italics: look.italic,
                ..TextFormat::default()
            },
        );
        painter.layout_job(job)
    };
    let mut pieces: Vec<Piece> = Vec::new();
    let (mut x, mut y, mut row_h) = (0.0_f32, 0.0_f32, 0.0_f32);
    let mut row_start = 0;
    let mut any_moving = false;
    if line.rtl {
        // drawn a row at a time in visual order, without effects or rhyme colours
        let look = Look1 {
            size: base,
            color,
            italic: false,
            rhymed: false,
        };
        let rows = rtl_rows(
            painter.ctx(),
            id.with("rtl"),
            &key.fonts,
            font(base),
            &line.plain,
            wrap,
            |s| layout(s.to_owned(), look).size().x,
        );
        for row in rows.iter() {
            let galley = layout(row.clone(), look);
            let size = galley.size();
            let x = if right { width - pad - size.x } else { 0.0 };
            pieces.push(Piece {
                rhymed: false,
                at: Vec2::new(x, y),
                fx: 0,
                index: 0,
                size: size.y,
                galley,
            });
            y += size.y;
        }
        row_start = pieces.len();
    }
    for word in line.words.iter().filter(|_| !line.rtl) {
        let looks: Vec<Look1> = word.clone().map(char_look).collect();
        let fxs: Vec<u8> = word.clone().map(effect).collect();
        let moving = fxs.iter().any(|fx| fx & (WAVE | SHAKE) != 0);
        any_moving |= fxs.iter().any(|fx| fx & MOVING != 0);
        let uniform = looks.windows(2).all(|w| w[0] == w[1]);
        let mut parts: Vec<(Arc<egui::Galley>, u8, usize, bool)> = Vec::new();
        if uniform && !moving {
            let text: String = parsed.chars[word.clone()].iter().collect();
            parts.push((layout(text, looks[0]), fxs[0], word.start, looks[0].rhymed));
        } else {
            // one glyph at a time, so each can have its own colour and movement
            for (n, i) in word.clone().enumerate() {
                parts.push((
                    layout(parsed.chars[i].to_string(), looks[n]),
                    fxs[n],
                    i,
                    looks[n].rhymed,
                ));
            }
        }
        let word_w: f32 = parts.iter().map(|(g, ..)| g.size().x).sum();
        let visible_w = word_w
            - parts
                .iter()
                .rev()
                .take_while(|(g, ..)| g.text().trim().is_empty())
                .map(|(g, ..)| g.size().x)
                .sum::<f32>();
        if x > 0.0 && x + visible_w > wrap {
            for piece in &mut pieces[row_start..] {
                piece.at.y += (row_h - piece.galley.size().y) / 2.0;
            }
            row_start = pieces.len();
            x = 0.0;
            y += row_h;
            row_h = 0.0;
        }
        for (galley, fx, index, rhymed) in parts {
            row_h = row_h.max(galley.size().y);
            let size = galley.size().y;
            let at = Vec2::new(x, y);
            x += galley.size().x;
            pieces.push(Piece {
                rhymed,
                at,
                fx,
                index,
                size,
                galley,
            });
        }
    }
    for piece in &mut pieces[row_start..] {
        piece.at.y += (row_h - piece.galley.size().y) / 2.0;
    }
    Assembly {
        pieces,
        height: (y + row_h).max(base * 1.3),
        any_moving,
        weights: OnceLock::new(),
    }
}

fn sweep_weights(pieces: &[Piece]) -> (Vec<f32>, f32) {
    let weights: Vec<f32> = pieces
        .iter()
        .map(|p| {
            let text = p.galley.text();
            match text.chars().filter(|c| c.is_alphabetic()).count() {
                0 => 0.05,
                1 => 0.35,
                _ => lyricfx::syllables(text),
            }
        })
        .collect();
    let total = weights.iter().sum::<f32>().max(0.01);
    (weights, total)
}

/// Draws a prepared lyric line, wrapping at the width of the scroll area.
pub fn draw_line(
    ui: &mut egui::Ui,
    index: usize,
    height_id: egui::Id,
    line: &Arc<PreparedLine>,
    marks: &[Option<usize>],
    spec: &Spec,
    look: &Look,
) -> Response {
    let width = ui.available_width();
    let style = look.style;
    let animate = style.animate;
    let fade = spec.fade;
    let right = line.rtl && (look.rtl || line.starts_rtl);
    // kept clear of the scroll bar, which covers the column's right edge when it shows
    let pad = ui.spacing().scroll.bar_width;
    let key = AssemblyKey {
        fonts: look.fonts.clone(),
        width,
        pad,
        right,
        size: spec.size,
        color: spec.color,
        display: spec.display,
        effects: style.effects && spec.effects && !line.rtl,
        adlibs: style.ad_libs,
        auto_rhyme: !marks.is_empty(),
        // steps of a tenth, so fading colours don't make a new layout on every frame
        rhyme: (spec.rhyme.clamp(0.0, 1.0) * 10.0).round() / 10.0,
    };
    let id = ui.make_persistent_id(("lyric-assembly", index));
    let fresh = |phase| assemble(ui.painter(), id, line, marks, &key, phase);
    let moving_colour = animate && key.effects && line.parsed.fx.iter().any(|fx| fx & RAINBOW != 0);
    let assembly = if moving_colour {
        Arc::new(fresh(look.time as f32 * 0.5))
    } else if let Some(cached) = ui.data(|d| d.get_temp::<Assembled>(id))
        && Arc::ptr_eq(&cached.line, line)
        && cached.key == key
    {
        cached.layout
    } else {
        let layout = Arc::new(fresh(0.0));
        ui.data_mut(|d| {
            d.insert_temp(
                id,
                Assembled {
                    line: Arc::clone(line),
                    key,
                    layout: Arc::clone(&layout),
                },
            )
        });
        layout
    };
    let height = assembly.height;
    ui.data_mut(|d| d.insert_temp(height_id, LineHeight(look.fonts.clone(), height)));
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    // A scaled line, wave and halo can all extend above and below its layout rectangle.
    let margin = height * 0.4 + 4.0;
    let clip = ui.clip_rect();
    if rect.bottom() + margin < clip.top() || rect.top() - margin > clip.bottom() {
        return response;
    }
    let time = look.time as f32;
    let mut painter = ui.painter().clone();
    painter.multiply_opacity(fade);
    // lines dissolve towards the top and bottom of the view instead of being cut off there
    let ramp = crate::style::theme().lyrics.edge_fade;
    let view = ui.clip_rect();
    let edge = |y: f32| {
        if ramp <= 0.0 {
            1.0
        } else {
            ((y - view.top()).min(view.bottom() - y) / ramp).clamp(0.0, 1.0)
        }
    };
    // the sweep: each piece gets a share of the line in proportion to its syllables
    let weights = spec
        .sweep
        .filter(|(progress, _)| *progress > 0.0)
        .and_then(|_| {
            assembly.pieces.iter().any(|p| !p.rhymed).then(|| {
                assembly
                    .weights
                    .get_or_init(|| sweep_weights(&assembly.pieces))
            })
        });
    let total = weights.map_or(1.0, |(_, total)| *total);
    let mut before = 0.0;
    let grow = (spec.scale != 1.0).then(|| {
        let edge = if right {
            rect.right() - pad
        } else {
            rect.left()
        };
        let pivot = Pos2::new(edge, rect.center().y).to_vec2();
        egui::emath::TSTransform::new(pivot - spec.scale * pivot, spec.scale)
    });
    for (index, piece) in assembly.pieces.iter().enumerate() {
        let weight = weights.map_or(0.0, |(weights, _)| weights[index]);
        let mut at: Pos2 = rect.min + piece.at;
        if animate {
            if piece.fx & WAVE != 0 {
                at.y += (time * 3.0 + piece.index as f32 * 0.6).sin() * piece.size * 0.12;
            }
            if piece.fx & SHAKE != 0 {
                let tick = (look.time * 18.0) as u32;
                let n = (piece.index as u32).wrapping_mul(2654435761) ^ tick.wrapping_mul(40503);
                let jitter = |s: u32| (((n >> s) & 0xff) as f32 / 255.0 - 0.5) * piece.size * 0.12;
                at += Vec2::new(jitter(0), jitter(8));
            }
        }
        let mut painter = painter.clone();
        let centre_y = grow.map_or(at.y + piece.size / 2.0, |g| {
            (g * Pos2::new(at.x, at.y + piece.size / 2.0)).y
        });
        painter.multiply_opacity(edge(centre_y));
        if painter.opacity() <= 0.0 {
            before += weight;
            continue;
        }
        // a halo: four faint dark copies just behind the text, nothing for lines that are fading out
        if style.shadow && fade > 0.15 {
            let r = (piece.size * 0.05).clamp(1.0, 2.0);
            for (dx, dy) in [(-r, -r), (r, -r), (-r, r), (r, r)] {
                let mut halo = egui::epaint::TextShape::new(
                    at + Vec2::new(dx, dy),
                    piece.galley.clone(),
                    Color32::BLACK,
                );
                halo.override_text_color = Some(Color32::from_black_alpha(90));
                let mut halo = egui::Shape::Text(halo);
                if let Some(grow) = grow {
                    halo.transform(grow);
                }
                painter.add(halo);
            }
        }
        let mut shape = egui::Shape::galley(at, piece.galley.clone(), Color32::WHITE);
        if let Some(grow) = grow {
            shape.transform(grow);
        }
        painter.add(shape);
        // the sung part of this piece, drawn again in its own colour and clipped at the sweep
        if let Some((progress, sung)) = spec.sweep.filter(|_| weights.is_some() && !piece.rhymed) {
            let done = ((progress * total - before) / weight).clamp(0.0, 1.0);
            if done > 0.0 {
                let size = piece.galley.size();
                let mut clip = egui::Rect::from_min_size(at, Vec2::new(size.x * done, size.y));
                if right {
                    // right-to-left lines fill from their right end
                    clip = clip.translate(Vec2::new(size.x * (1.0 - done), 0.0));
                }
                let mut shape = egui::epaint::TextShape::new(at, piece.galley.clone(), sung);
                shape.override_text_color = Some(sung);
                let mut shape = egui::Shape::Text(shape);
                if let Some(grow) = grow {
                    shape.transform(grow);
                    clip = grow.mul_rect(clip);
                }
                painter
                    .with_clip_rect(clip.intersect(painter.clip_rect()))
                    .add(shape);
            }
        }
        before += weight;
    }
    if spec.sweep.is_some() && ui.is_rect_visible(rect) {
        ui.ctx().request_repaint();
    }
    if animate && assembly.any_moving && ui.is_rect_visible(rect) {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_rhyme_groups_match_the_verses_byte_ranges() {
        let lines = ["A {wave|night}", "A (light)", "", "A new day", "Find a way"];
        let prepared = lines.map(|line| Arc::new(PreparedLine::new(line)));
        let marks = rhyme_marks(&prepared);
        for verse in [0..2, 3..5] {
            let plain: Vec<&str> = prepared[verse.clone()]
                .iter()
                .map(|p| p.plain.as_str())
                .collect();
            for (i, fresh) in rhyme::mark_verse(&plain).iter().enumerate() {
                for (n, (byte, _)) in plain[i].char_indices().enumerate() {
                    let group = fresh
                        .iter()
                        .rfind(|m| (m.start..m.end).contains(&byte))
                        .map(|m| m.group);
                    assert_eq!(marks[verse.start + i].get(n).copied().flatten(), group);
                }
            }
        }
    }

    #[test]
    fn wrapped_rtl_rows_are_reused_and_match_fresh_wrapping() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let epoch = FontEpoch::new(ctx);
            let id = egui::Id::new("rtl-test");
            let text = "سلام عليكم";
            let font = FontId::proportional(18.0);
            let measure = |s: &str| s.chars().count() as f32;
            for width in [5.0, 20.0] {
                let rows = rtl_rows(ctx, id, &epoch, font.clone(), text, width, measure);
                assert_eq!(rows.as_ref(), skratch::rtl::rows(text, width, measure));
                let cached = rtl_rows(ctx, id, &epoch, font.clone(), text, width, |_| {
                    panic!("cache miss")
                });
                assert!(Arc::ptr_eq(&rows, &cached));
            }
        });
    }

    #[test]
    fn font_epoch_changes_when_egui_rebuilds_the_atlas() {
        let ctx = egui::Context::default();
        let mut old = None;
        for (max_side, unchanged) in [(2048, false), (2048, true), (1024, false)] {
            let input = egui::RawInput {
                max_texture_side: Some(max_side),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                let fonts = FontEpoch::new(ctx);
                assert_eq!(old.as_ref() == Some(&fonts), unchanged);
                old = Some(fonts);
            });
        }
    }

    #[test]
    fn cached_lyrics_and_sweep_paint_the_same_shapes_as_fresh_layout() {
        let ctx = egui::Context::default();
        let style = crate::state::LyricStyle::default();
        let text = "{wave|Light} (from the) {rhyme2|night}";
        let line = Arc::new(PreparedLine::new(text));
        let marks = rhyme_marks(&[Arc::clone(&line)]);
        let spec = Spec {
            size: 20.0,
            color: Color32::WHITE,
            display: false,
            scale: LIVE_SCALE,
            fade: 0.9,
            effects: true,
            rhyme: 1.0,
            sweep: Some((0.55, Color32::BLUE)),
        };
        let mut last_fonts = None;
        let mut render = |fresh: bool, dpi: f32| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(180.0, 280.0),
                )),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpi);
            ctx.run(input, |ctx| {
                let fonts = FontEpoch::new(ctx);
                if dpi != 1.0 && !fresh {
                    assert!(last_fonts.as_ref().is_some_and(|old| old != &fonts));
                }
                last_fonts = Some(fonts.clone());
                let look = Look {
                    style: &style,
                    time: 2.0,
                    rtl: false,
                    fonts,
                };
                egui::CentralPanel::default().show(ctx, |ui| {
                    let id = ui.make_persistent_id(("lyric-assembly", 0_usize));
                    let before = ui.data_mut(|d| {
                        if fresh {
                            d.remove::<Assembled>(id);
                        }
                        d.get_temp::<Assembled>(id)
                    });
                    let key = height_key(text, ui.available_width(), spec.size, spec.display);
                    draw_line(ui, 0, key, &line, &marks[0], &spec, &look);
                    let entry = ui.data(|d| d.get_temp::<Assembled>(id)).unwrap();
                    let weights = entry.layout.weights.get().unwrap();
                    assert_eq!(*weights, sweep_weights(&entry.layout.pieces));
                    if let Some(before) = before {
                        assert_eq!(Arc::ptr_eq(&before.layout, &entry.layout), dpi == 1.0);
                    }
                });
            })
            .shapes
        };
        let original = render(true, 1.0);
        assert_eq!(original, render(false, 1.0));
        assert_eq!(original, render(true, 1.0));
        let scaled = render(false, 1.5);
        assert_eq!(scaled, render(true, 1.5));
    }
}
