//! Fill tags from a filename using a pattern like `{artist} - {title}`.
//!
//! Placeholders: `{artist}`, `{title}`, `{album}`, `{track}`. A featured-artist credit
//! (`ft.`, `feat.`, `featuring`, bare or in brackets) is detected on its own and appended
//! to the title as `(feat. X)`, so patterns never need to mention it.
use crate::model::MetadataEdit;

pub const DEFAULT_PATTERN: &str = "{artist} - {title}";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub track_number: Option<u32>,
}

impl Parsed {
    /// `base` with every field the pattern found replaced. The filename is never touched.
    pub fn apply(&self, base: &MetadataEdit) -> MetadataEdit {
        let mut edit = base.clone();
        if let Some(artist) = &self.artist {
            edit.artist = artist.clone();
        }
        if let Some(title) = &self.title {
            edit.title = title.clone();
        }
        if let Some(album) = &self.album {
            edit.album = album.clone();
        }
        if let Some(track) = self.track_number {
            edit.track_number = Some(track);
        }
        edit
    }
}

enum Token<'a> {
    Literal(&'a str),
    Field(&'a str),
}

fn tokens(pattern: &str) -> Option<Vec<Token<'_>>> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        match rest.find('{') {
            Some(0) => {
                let end = rest.find('}')?;
                out.push(Token::Field(&rest[1..end]));
                rest = &rest[end + 1..];
            }
            Some(start) => {
                out.push(Token::Literal(&rest[..start]));
                rest = &rest[start..];
            }
            None => {
                out.push(Token::Literal(rest));
                break;
            }
        }
    }
    // two fields in a row have no separator to split on
    let adjacent = out
        .windows(2)
        .any(|w| matches!(w, [Token::Field(_), Token::Field(_)]));
    (!adjacent && out.iter().any(|t| matches!(t, Token::Field(_)))).then_some(out)
}

/// Words that mark a bracketed tag as downloader clutter, e.g. `(Official Music Video)`.
const NOISE: [&str; 19] = [
    "official",
    "lyrics",
    "lyric",
    "audio",
    "video",
    "visualizer",
    "visualiser",
    "hd",
    "hq",
    "4k",
    "quality",
    "exclusive",
    "wshh",
    "worldstar",
    "worldstarhiphop",
    "premiere",
    "shot",
    "directed",
    "dir",
];

/// A YouTube video id such as `kQgCxZ4LbUQ`: 11 URL-safe characters with a digit or capitals.
fn is_video_id(text: &str) -> bool {
    text.len() == 11
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && (text.chars().any(|c| c.is_ascii_digit())
            || text.chars().filter(char::is_ascii_uppercase).count() >= 2)
}

/// Drops what downloaders leave in file names: a trailing `[video id]` and tags like
/// `(Official Video)` or `[Lyrics]`. Other brackets, such as `(Remix)`, stay.
pub fn strip_noise(stem: &str) -> String {
    let mut out = String::new();
    let mut rest = stem;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(len) = rest[open..].find(close) else {
            break;
        };
        let inner = &rest[open + 1..open + len];
        let after = &rest[open + len + 1..];
        let noise = (is_video_id(inner) && after.trim().is_empty())
            || inner
                .to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| NOISE.contains(&word));
        out.push_str(&rest[..open]);
        if !noise {
            out.push_str(&rest[open..open + len + 1]);
        }
        rest = after;
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Pulls a featured-artist credit out of `stem`, returning the stem without it.
fn split_feat(stem: &str) -> (String, Option<String>) {
    const MARKERS: [&str; 6] = ["ft.", "feat.", "featuring", "ft ", "feat ", "with "];
    let lower = stem.to_ascii_lowercase(); // same byte offsets as `stem`
    let mut best: Option<(usize, usize, bool)> = None; // (marker start, text start, bracketed)
    for marker in MARKERS {
        for (at, _) in lower.match_indices(marker) {
            let before = &stem[..at];
            let bracketed = before.ends_with('(') || before.ends_with('[');
            let boundary = bracketed || before.ends_with(' ');
            // "with" is only a credit inside brackets, never in plain titles
            if !boundary
                || (marker == "with " && !(bracketed && names_follow(&stem[at + marker.len()..])))
            {
                continue;
            }
            let start = if bracketed { at - 1 } else { at };
            if best.is_none_or(|(s, _, _)| start < s) {
                best = Some((start, at + marker.len(), bracketed));
            }
        }
    }
    let Some((start, text, bracketed)) = best else {
        return (stem.to_owned(), None);
    };
    let tail = &stem[text..];
    let end = if bracketed {
        tail.find([')', ']'])
    } else {
        tail.find(" - ")
    }
    .unwrap_or(tail.len());
    let feat = tail[..end]
        .trim()
        .trim_matches(['.', ','])
        .trim()
        .to_owned();
    let after = tail[end..].trim_start_matches([')', ']']);
    let cleaned = format!("{}{}", stem[..start].trim_end(), after);
    (
        cleaned.trim().to_owned(),
        (!feat.is_empty()).then_some(feat),
    )
}

/// Whether the bracket text after "(with " names someone: "(with Lil Baby)" does, but
/// "(with instrumental by X)" or "(with lyrics)" does not.
fn names_follow(text: &str) -> bool {
    let inner = &text[..text.find([')', ']']).unwrap_or(text.len())];
    inner.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit())
        && !inner
            .split_whitespace()
            .any(|word| word.eq_ignore_ascii_case("by"))
}

/// Separators between artist and title in a video title: a hyphen, en or em dash with spaces.
const DASHES: [&str; 3] = [" - ", " \u{2013} ", " \u{2014} "];

/// Splits at the first dash separator.
fn split_dash(text: &str) -> Option<(&str, &str)> {
    let (at, len) = DASHES
        .iter()
        .filter_map(|dash| text.find(dash).map(|at| (at, dash.len())))
        .min()?;
    Some((text[..at].trim(), text[at + len..].trim()))
}

/// `Artist "Title" (rest)` with straight or curly quotes, a dash before the quote or not.
/// Returns the artist, the quoted title and what follows it. Only a bracket or nothing may
/// follow, so `Song "Nickname" Remix` is not split.
fn split_quoted(text: &str) -> Option<(&str, &str, &str)> {
    let open = text.find(['"', '\u{201c}'])?;
    let start = open + text[open..].chars().next()?.len_utf8();
    let len = text[start..].find(['"', '\u{201d}'])?;
    let close = start + len + text[start + len..].chars().next()?.len_utf8();
    let artist = text[..open]
        .trim()
        .trim_end_matches(['-', '\u{2013}', '\u{2014}'])
        .trim();
    let title = text[start..start + len].trim();
    let rest = text[close..].trim();
    let fits = rest.is_empty() || rest.starts_with(['(', '[']) || split_feat(rest).1.is_some();
    (fits && !artist.is_empty() && !title.is_empty()).then_some((artist, title, rest))
}

/// Words that start a version note rather than a title: in "Hey Jude - Remastered 2015" the
/// part before the dash is the song, not an artist.
const VERSIONS: [&str; 14] = [
    "remaster",
    "remastered",
    "live",
    "remix",
    "edit",
    "version",
    "mono",
    "stereo",
    "acoustic",
    "demo",
    "instrumental",
    "extended",
    "radio",
    "from",
];

/// Cleans a title that is a video's, like `Juice WRLD - Bad Energy (Official Audio)`, where
/// `artist` is the artist tag (often only the channel). Handles `Artist - Title`,
/// `Artist "Title"`, credits after a `|`, clutter in brackets and featured artists.
/// `artist` in the result is set when the title held an artist part (it may equal the tag);
/// `None` when there is nothing to change.
pub fn clean_video_title(title: &str, artist: &str) -> Option<Parsed> {
    let whole = title.split_whitespace().collect::<Vec<_>>().join(" ");
    // "| Shot By X" and other credits after a pipe
    let text = whole.split('|').next().unwrap_or_default().trim();
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b.trim());
    let (found, song, rest) = match split_quoted(text) {
        Some((found, song, rest)) if split_dash(found).is_none() => (Some(found), song, rest),
        _ => match split_dash(text) {
            // "Song - Artist" the other way round
            Some((song, found)) if same(found, artist) && !same(song, artist) => (None, song, ""),
            Some((found, song))
                if !song.is_empty()
                    && !found.chars().all(|c| c.is_ascii_digit())
                    && (same(found, artist)
                        || !song
                            .split_whitespace()
                            .next()
                            .is_some_and(|w| VERSIONS.contains(&w.to_lowercase().as_str()))) =>
            {
                (Some(found), song, "")
            }
            _ => (None, text, ""),
        },
    };
    // a featured artist may sit with the artist, in the title or after the quotes
    let (found, mut feat) = match found {
        Some(found) => {
            let (found, feat) = split_feat(&strip_noise(found));
            (Some(found), feat)
        }
        None => (None, None),
    };
    let (song, in_title) = split_feat(&strip_noise(song));
    feat = feat.or(in_title).or_else(|| split_feat(rest).1);
    let mut song = song
        .trim_matches(['"', '\u{201c}', '\u{201d}'])
        .trim()
        .to_owned();
    if song.is_empty() || found.as_deref().is_some_and(str::is_empty) {
        return None;
    }
    if let Some(feat) = feat {
        song.push_str(&format!(" (feat. {feat})"));
    }
    let changed = song != title.trim() || found.as_deref().is_some_and(|a| a != artist.trim());
    changed.then_some(Parsed {
        artist: found,
        title: Some(song),
        ..Parsed::default()
    })
}

/// Matches `stem` (a filename without extension) against `pattern`.
/// `None` when the pattern is invalid, the stem does not fit it, or a field comes out empty.
pub fn parse(pattern: &str, stem: &str) -> Option<Parsed> {
    let tokens = tokens(pattern)?;
    let (stem, feat) = split_feat(&strip_noise(stem));
    let mut rest = stem.as_str();
    let mut parsed = Parsed::default();
    let mut iter = tokens.iter().peekable();
    while let Some(token) = iter.next() {
        match token {
            Token::Literal(lit) => rest = rest.strip_prefix(lit)?,
            Token::Field(name) => {
                let value = match iter.peek() {
                    None => std::mem::take(&mut rest),
                    Some(Token::Literal(lit)) => {
                        let last = iter.clone().nth(1).is_none();
                        let at = if last {
                            rest.strip_suffix(lit).map(str::len)?
                        } else {
                            rest.find(lit)?
                        };
                        let value = &rest[..at];
                        rest = &rest[at..];
                        value
                    }
                    Some(Token::Field(_)) => return None,
                }
                .trim();
                if value.is_empty() {
                    return None;
                }
                match *name {
                    "artist" => parsed.artist = Some(value.to_owned()),
                    "title" => parsed.title = Some(value.to_owned()),
                    "album" => parsed.album = Some(value.to_owned()),
                    "track" => parsed.track_number = Some(value.parse().ok()?),
                    _ => return None,
                }
            }
        }
    }
    if !rest.is_empty() {
        return None;
    }
    if let (Some(title), Some(feat)) = (parsed.title.as_mut(), feat) {
        title.push_str(&format!(" (feat. {feat})"));
    }
    Some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pattern: &str, stem: &str) -> Option<(String, String)> {
        let parsed = parse(pattern, stem)?;
        Some((parsed.artist?, parsed.title?))
    }
    fn pair(a: &str, t: &str) -> Option<(String, String)> {
        Some((a.into(), t.into()))
    }

    #[test]
    fn artist_dash_title_with_feature() {
        assert_eq!(
            p("{artist} - {title}", "24kGoldn - Mood ft. Iann Dior"),
            pair("24kGoldn", "Mood (feat. Iann Dior)")
        );
    }

    #[test]
    fn title_dash_artist_with_feature_at_the_end() {
        assert_eq!(
            p("{title} - {artist}", "Mood - 24kGoldn feat. Iann Dior"),
            pair("24kGoldn", "Mood (feat. Iann Dior)")
        );
    }

    #[test]
    fn bracketed_feature_and_plain_names_survive() {
        assert_eq!(
            p(
                "{artist} - {title}",
                "Rod Wave - Heart (feat. Lil Baby) [Remix]"
            ),
            pair("Rod Wave", "Heart [Remix] (feat. Lil Baby)")
        );
        assert_eq!(
            p(
                "{artist} - {title}",
                "Bfb Da Packman x Sada Baby - Free Joe Exotic"
            ),
            pair("Bfb Da Packman x Sada Baby", "Free Joe Exotic")
        );
        // "ft" inside a word is not a credit
        assert_eq!(
            p("{artist} - {title}", "Drift - Soft"),
            pair("Drift", "Soft")
        );
    }

    #[test]
    fn downloader_clutter_is_dropped_but_real_brackets_stay() {
        assert_eq!(
            p("{artist} - {title}", "Juice Wrld - Darkness [kQgCxZ4LbUQ]"),
            pair("Juice Wrld", "Darkness")
        );
        assert_eq!(
            p(
                "{artist} - {title}",
                "Juice WRLD - Glo\u{2019}d Up (Official Music Video)"
            ),
            pair("Juice WRLD", "Glo\u{2019}d Up")
        );
        assert_eq!(
            p(
                "{artist} - {title}",
                "Juice WRLD -  Back On It (Studio Cut) [nqm4f3JFe8Y]"
            ),
            pair("Juice WRLD", "Back On It (Studio Cut)")
        );
        assert_eq!(
            p(
                "{artist} - {title}",
                "Rod Wave - Heart (Remix) [Official Audio]"
            ),
            pair("Rod Wave", "Heart (Remix)")
        );
        // not an id: wrong length, no digits or capitals
        assert_eq!(strip_noise("A - B [Interlude]"), "A - B [Interlude]");
    }

    #[test]
    fn track_numbers_and_misses() {
        let parsed = parse("{track}. {artist} - {title}", "07. Polo G - Deep Wounds").unwrap();
        assert_eq!(parsed.track_number, Some(7));
        assert_eq!(parsed.title.as_deref(), Some("Deep Wounds"));
        assert!(parse("{artist} - {title}", "NoSeparatorHere").is_none());
        assert!(parse("{artist}{title}", "A - B").is_none());
        assert!(parse("{artist} - {title}", " - Title").is_none());
    }

    fn clean(title: &str, artist: &str) -> Option<(Option<String>, String)> {
        let parsed = clean_video_title(title, artist)?;
        Some((parsed.artist, parsed.title?))
    }
    fn cleaned(artist: &str, title: &str) -> Option<(Option<String>, String)> {
        Some((Some(artist.into()), title.into()))
    }

    #[test]
    fn video_titles_become_artist_and_song() {
        assert_eq!(
            clean(
                "Rio Da Yung OG x CEO BILLY - \"PROPER ENGLISH\" (OFFICIAL MUSIC VIDEO) | Shot By  JerrickHD",
                "CEO BILLY"
            ),
            cleaned("Rio Da Yung OG x CEO BILLY", "PROPER ENGLISH")
        );
        assert_eq!(
            clean(
                "Lil Yachty - Strike (Holster) (Official Music Video)",
                "Lyrical Lemonade"
            ),
            cleaned("Lil Yachty", "Strike (Holster)")
        );
        assert_eq!(
            clean("Juice WRLD - Bad Energy (Official Audio)", "Juice WRLD"),
            cleaned("Juice WRLD", "Bad Energy")
        );
        assert_eq!(
            clean(
                "Lil Uzi Vert \"Buy It\" (WSHH Exclusive - Official Audio)",
                "WORLDSTARHIPHOP"
            ),
            cleaned("Lil Uzi Vert", "Buy It")
        );
        assert_eq!(
            clean(
                "Scrim - \u{201c}Fight Club [Phychosis]\u{201d} (A Man Rose From The Dead)",
                "HYPE"
            ),
            cleaned("Scrim", "Fight Club [Phychosis]")
        );
        assert_eq!(
            clean(
                "03 Greedo  - Run For Yo Life [The Wolf Of Grape Street]",
                "DatPiff"
            ),
            cleaned("03 Greedo", "Run For Yo Life [The Wolf Of Grape Street]")
        );
        assert_eq!(
            clean(
                "Juice WRLD - Scared Of Love (with instrumental by Ghost Loft) (Official Visualizer)",
                "Juice WRLD"
            ),
            cleaned(
                "Juice WRLD",
                "Scared Of Love (with instrumental by Ghost Loft)"
            )
        );
    }

    #[test]
    fn video_title_credits_dashes_and_features() {
        assert_eq!(
            clean("Polo G \u{2013} Martin & Gina (Dir. by Someone)", "Polo G"),
            cleaned("Polo G", "Martin & Gina")
        );
        // a producer credit in brackets stays; after a pipe it goes
        assert_eq!(
            clean("Polo G - Martin & Gina (Prod. by Someone)", "Polo G"),
            cleaned("Polo G", "Martin & Gina (Prod. by Someone)")
        );
        assert_eq!(
            clean(
                "Rod Wave ft. Lil Baby \u{2014} Heart | Prod. by X",
                "Rod Wave"
            ),
            cleaned("Rod Wave", "Heart (feat. Lil Baby)")
        );
        assert_eq!(
            clean("Rod Wave - Heart (with Lil Baby)", "Rod Wave"),
            cleaned("Rod Wave", "Heart (feat. Lil Baby)")
        );
        // the song the other way round, with the artist tag after the dash
        assert_eq!(
            clean("Bad Energy - Juice WRLD", "Juice WRLD"),
            Some((None, "Bad Energy".into()))
        );
        // only clutter: the artist is left alone
        assert_eq!(
            clean("Darkness (Official Video)", "Juice WRLD"),
            Some((None, "Darkness".into()))
        );
    }

    #[test]
    fn finished_titles_are_left_alone() {
        assert_eq!(clean("Bad Energy", "Juice WRLD"), None);
        assert_eq!(clean("Re-Up", "Some Artist"), None);
        assert_eq!(clean("Heart (feat. Lil Baby)", "Rod Wave"), None);
        assert_eq!(clean("Hey Jude - Remastered 2015", "The Beatles"), None);
        assert_eq!(clean("Song \"Nickname\" Remix", "Someone"), None);
        // a track number is not an artist
        assert_eq!(clean("01 - Invented Song", "The Band"), None);
    }

    #[test]
    fn accented_names_do_not_break_the_featured_split() {
        // lowercasing used to change byte lengths and cut a character in half
        let (title, feat) = split_feat("Ké ft. X");
        assert_eq!(title, "Ké");
        assert_eq!(feat.as_deref(), Some("X"));
    }
}
