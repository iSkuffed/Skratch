//! Right-to-left text, ready to draw. egui lays glyphs out left to right one at a time, so
//! Arabic and Hebrew are put into visual order here first, and Arabic letters into their joined
//! forms (Unicode presentation forms). Only for drawing: search, editing and storage keep the
//! text as it was. Scripts that need real shaping, such as Devanagari or Thai, are not helped.
use ar_reshaper::ArabicReshaper;
use std::{borrow::Cow, sync::LazyLock};
use unicode_bidi::{Direction, Level, ParagraphBidiInfo};

static RESHAPER: LazyLock<ArabicReshaper> = LazyLock::new(ArabicReshaper::default);

/// Hebrew, Arabic, Syriac, Thaana, NKo and the rest of the right-to-left blocks.
fn rtl_char(c: char) -> bool {
    matches!(c,
        '\u{0590}'..='\u{08FF}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}')
}

/// Whether `text` has any right-to-left letters. Plain ASCII is ruled out at once.
pub fn has_rtl(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(rtl_char)
}

/// Whether the line reads right to left: its first letter with a direction is RTL.
pub fn starts_rtl(text: &str) -> bool {
    has_rtl(text) && unicode_bidi::get_base_direction(text) == Direction::Rtl
}

/// `text` as it should be drawn, line by line. Borrowed and untouched unless it has RTL letters.
pub fn rtl_display(text: &str) -> Cow<'_, str> {
    if !has_rtl(text) {
        return Cow::Borrowed(text);
    }
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| visual(&RESHAPER.reshape(line), None))
        .collect();
    Cow::Owned(lines.join("\n"))
}

/// `text` wrapped to rows no wider than `width`, top row first, each ready to draw. Wrapping
/// comes before reordering, so a long right-to-left line starts on the top row. `measure`
/// gives the width of a piece of text.
pub fn rows(text: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let shaped = RESHAPER.reshape(text);
    let level = if starts_rtl(text) {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let mut ranges = Vec::new();
    let (mut start, mut end, mut used) = (0, 0, 0.0);
    for word in shaped.split_inclusive(char::is_whitespace) {
        let w = measure(word);
        if end > start && used + w > width {
            ranges.push(start..end);
            start = end;
            used = 0.0;
        }
        used += w;
        end += word.len();
    }
    ranges.push(start..end);
    ranges
        .into_iter()
        .map(|r| visual(shaped[r].trim_end(), Some(level)))
        .collect()
}

/// One line in visual order, brackets in RTL runs mirrored.
fn visual(line: &str, level: Option<Level>) -> String {
    if line.is_empty() {
        return String::new();
    }
    let info = ParagraphBidiInfo::new(line, level);
    let levels = info.reordered_levels_per_char(0..line.len());
    let chars: Vec<char> = line.chars().collect();
    ParagraphBidiInfo::reorder_visual(&levels)
        .into_iter()
        .map(|i| match chars[i] {
            c if !levels[i].is_rtl() => c,
            '(' => ')',
            ')' => '(',
            '[' => ']',
            ']' => '[',
            '{' => '}',
            '}' => '{',
            '<' => '>',
            '>' => '<',
            '«' => '»',
            '»' => '«',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_is_left_alone() {
        assert!(matches!(
            rtl_display("Lamma Bada"),
            Cow::Borrowed("Lamma Bada")
        ));
        assert!(matches!(rtl_display("Café Ünïcode"), Cow::Borrowed(_)));
    }

    #[test]
    fn arabic_is_joined_and_reversed() {
        // seen (initial), lam-alef (final ligature), meem (isolated), drawn right to left
        assert_eq!(rtl_display("سلام"), "\u{FEE1}\u{FEFC}\u{FEB3}");
    }

    #[test]
    fn latin_inside_arabic_keeps_its_order() {
        let mixed = rtl_display("Lamma Bada لما بدا");
        assert!(mixed.starts_with("Lamma Bada "), "{mixed}");
        assert!(!mixed.contains('ل'), "the Arabic is reshaped: {mixed}");
        assert!(rtl_display("يا Lamma Bada").contains("Lamma Bada"));
    }

    #[test]
    fn hebrew_is_reversed_not_reshaped() {
        assert_eq!(rtl_display("שלום"), "םולש");
        assert_eq!(rtl_display("(שלום)"), "(םולש)");
    }

    #[test]
    fn wrapped_rows_read_from_the_top() {
        let rows = rows("سلام عليكم", 5.0, |s| s.chars().count() as f32);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], "\u{FEE1}\u{FEFC}\u{FEB3}");
    }
}
