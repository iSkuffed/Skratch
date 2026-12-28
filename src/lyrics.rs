//! Lyrics for the Now playing panel. Looked up in order: a `.lrc` file next to the track,
//! lyrics in the file's own tags, a local cache, and (only when the user allows it) LRCLIB,
//! then NetEase Cloud Music as a fallback when LRCLIB has nothing or is down, then (plain text
//! only, and only if switched on) Genius.
use crate::{model::Track, online, tagparse};
use anyhow::Context;
use anyhow::{Result, bail};
use eframe::egui;
use lofty::{
    file::TaggedFile,
    prelude::*,
    tag::{ItemKey, Tag, TagType},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, SystemTime},
};

/// How long "LRCLIB has nothing" is believed before asking again.
const MISS_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a lyric service that failed to answer is left alone, so a service that is down does
/// not make every track wait out its timeout. "Try again" and "Try another source" ignore it.
const OUTAGE: Duration = Duration::from_secs(5 * 60);

/// When each online service (LRCLIB, NetEase, Genius) last failed to answer, if it did.
struct Outages {
    failed: [Mutex<Option<Instant>>; 3],
    hold: Duration,
}

static OUTAGES: Outages = Outages::new(OUTAGE);

impl Outages {
    const fn new(hold: Duration) -> Self {
        Self {
            failed: [const { Mutex::new(None) }; 3],
            hold,
        }
    }

    /// Runs `fetch` unless this service failed less than `hold` ago, in which case it says so
    /// instead of waiting on it again.
    fn ask<T>(&self, origin: Origin, fetch: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut failed = self.failed[origin.service()]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(left) = failed.and_then(|at| self.hold.checked_sub(at.elapsed())) {
            bail!(
                "it failed a moment ago, so it was not asked again (next try in {} min)",
                left.as_secs().div_ceil(60)
            );
        }
        let answer = fetch();
        *failed = answer.is_err().then(Instant::now);
        answer
    }

    fn forget(&self) {
        for failed in &self.failed {
            *failed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Lyrics {
    /// `(seconds, text)`, sorted by time. Blank text is a pause between verses.
    Synced(Vec<(f64, String)>),
    Plain(String),
}

impl Lyrics {
    /// Lines with `[mm:ss.xx]` stamps become `Synced`; anything else is kept as plain text.
    pub fn from_text(text: &str) -> Option<Self> {
        let text = &printable(text);
        let synced = parse_lrc(text);
        if !synced.is_empty() {
            return Some(Self::Synced(synced));
        }
        let text = text.trim();
        (!text.is_empty()).then(|| Self::Plain(text.replace("\r\n", "\n")))
    }
}

/// The text with every unusual space turned into a plain one and invisible characters dropped.
/// Services such as NetEase use spaces (U+2005, U+205F) that the fonts have no glyph for, which
/// showed as boxes between words. Done on every read, so lyrics saved earlier are fixed too.
fn printable(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\r' => Some(c),
            c if c.is_whitespace() => Some(' '),
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' => None,
            '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}' => None,
            '\u{fe00}'..='\u{fe0f}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

impl Lyrics {
    /// The text form the editor shows and `from_text` reads back.
    pub fn to_text(&self) -> String {
        match self {
            Self::Plain(text) => text.clone(),
            Self::Synced(lines) => lines
                .iter()
                .map(|(t, text)| format!("[{:02}:{:05.2}]{text}\n", (*t / 60.0) as u32, t % 60.0))
                .collect(),
        }
    }
}

/// Puts a `[mm:ss.xx]` stamp at the start of the line holding char index `cursor` (replacing
/// any it already has) and returns the new text with the cursor moved to the next line.
pub fn stamp_line(text: &str, cursor: usize, seconds: f64) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let start = chars[..cursor]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let end = chars[cursor..]
        .iter()
        .position(|c| *c == '\n')
        .map_or(chars.len(), |i| cursor + i);
    let line: String = chars[start..end].iter().collect();
    let mut rest = line.trim_start();
    while let Some(tail) = rest.strip_prefix('[') {
        match tail.find(']') {
            Some(close) if stamp(&tail[..close]).is_some() => rest = tail[close + 1..].trim_start(),
            _ => break,
        }
    }
    let stamped = format!(
        "[{:02}:{:05.2}]{rest}",
        (seconds / 60.0) as u32,
        seconds % 60.0
    );
    let before: String = chars[..start].iter().collect();
    let after: String = chars[end..].iter().collect();
    let next = before.chars().count() + stamped.chars().count() + 1;
    let after = if after.is_empty() {
        "\n".to_string()
    } else {
        after
    };
    (format!("{before}{stamped}{after}"), next)
}

/// Reads an LRC file. A line may carry several stamps; tags like `[ar:Artist]` are skipped
/// and word-by-word `<mm:ss.xx>` stamps are dropped.
pub fn parse_lrc(text: &str) -> Vec<(f64, String)> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some(tail) = rest.strip_prefix('[') {
            let Some(end) = tail.find(']') else { break };
            if let Some(time) = stamp(&tail[..end]) {
                times.push(time);
            }
            rest = tail[end + 1..].trim_start();
        }
        let mut words = String::new();
        let mut skipping = false;
        for c in rest.chars() {
            match c {
                '<' => skipping = true,
                '>' if skipping => skipping = false,
                _ if !skipping => words.push(c),
                _ => {}
            }
        }
        let words = words.trim();
        lines.extend(times.into_iter().map(|t| (t, words.to_string())));
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    lines
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss:xx`; `None` for `ar:Artist` and the like.
fn stamp(text: &str) -> Option<f64> {
    let (minutes, seconds) = text.split_once(':')?;
    let minutes: f64 = minutes.trim().parse().ok()?;
    let seconds: f64 = seconds.trim().replacen(':', ".", 1).parse().ok()?;
    (minutes >= 0.0 && seconds >= 0.0).then_some(minutes * 60.0 + seconds)
}

/// The best LRCLIB search result for a track of `duration` seconds: it has to be about as
/// long as the file (the same song, not a live cut) and synced lyrics win over plain.
fn pick(results: &Value, duration: f64, skip: &[String]) -> Option<Lyrics> {
    let text = |item: &Value, key: &str| {
        item[key]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .and_then(Lyrics::from_text)
            .filter(|l| !is_rejected(skip, l))
    };
    let close = |item: &&Value| {
        duration <= 0.0
            || item["duration"]
                .as_f64()
                .is_none_or(|d| (d - duration).abs() <= 5.0)
    };
    let items: Vec<&Value> = results.as_array()?.iter().filter(close).collect();
    items
        .iter()
        .find_map(|item| text(item, "syncedLyrics"))
        .or_else(|| items.iter().find_map(|item| text(item, "plainLyrics")))
}

/// LRCLIB answers 503 to quick bursts, so a failed request is repeated once after a pause.
fn search(query: &[(&str, &str)]) -> Result<Value> {
    const URL: &str = "https://lrclib.net/api/search";
    online::get_json(URL, query).or_else(|_| {
        std::thread::sleep(Duration::from_secs(2));
        online::get_json(URL, query)
    })
}

fn lrclib(track: &Track, skip: &[String]) -> Result<Option<Lyrics>> {
    let title = tagparse::strip_noise(&track.title);
    let artist = track.artist.trim();
    if !artist.is_empty() {
        let found = search(&[("track_name", &title), ("artist_name", artist)])?;
        if let Some(lyrics) = pick(&found, track.duration, skip) {
            return Ok(Some(lyrics));
        }
    }
    let q = format!("{artist} {title}");
    let found = search(&[("q", q.trim())])?;
    Ok(pick(&found, track.duration, skip))
}

/// Whether a lyric line says scratch, scratching, Skratch... (for the logo's little show).
pub fn mentions_scratch(line: &str) -> bool {
    let line = line.to_lowercase();
    line.contains("scratch") || line.contains("skratch")
}

/// A song title reduced to what names the song: no filler, no (bracketed) parts, no
/// punctuation or case.
fn plain_title(title: &str) -> String {
    let mut depth = 0_u32;
    let core: String = tagparse::strip_noise(title)
        .chars()
        .filter(|c| match c {
            '(' | '[' | '（' | '【' => {
                depth += 1;
                false
            }
            ')' | ']' | '）' | '】' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    core
}

/// NetEase song ids worth fetching lyrics for. NetEase is strict because it answers
/// confidently with the wrong song (unreleased tracks, fan uploads, same-named songs): the
/// length has to be within three seconds (so a track with no length gets nothing), the title
/// has to be the same once brackets and filler are ignored, and the artist (when the track
/// has one) has to be among the song's.
fn netease_ids(results: &Value, duration: f64, artist: &str, title: &str) -> Vec<u64> {
    // "$NOT" and "Not", "A.J." and "AJ": names are compared as letters and digits only
    let letters = |name: &str| -> String {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let artist = letters(artist);
    let title = plain_title(title);
    let by_artist = |song: &Value| {
        artist.is_empty()
            || song["artists"].as_array().is_some_and(|names| {
                names.iter().filter_map(|a| a["name"].as_str()).any(|name| {
                    let name = letters(name);
                    name.chars().count() >= 2 && (artist.contains(&name) || name.contains(&artist))
                })
            })
    };
    let same_title = |song: &Value| {
        !title.is_empty()
            && song["name"]
                .as_str()
                .is_some_and(|name| plain_title(name) == title)
    };
    let close = |song: &Value| {
        duration > 0.0
            && song["duration"]
                .as_f64()
                .is_some_and(|ms| (ms / 1000.0 - duration).abs() <= 3.0)
    };
    results["result"]["songs"]
        .as_array()
        .map(|songs| {
            songs
                .iter()
                .filter(|song| close(song) && same_title(song) && by_artist(song))
                .filter_map(|song| song["id"].as_u64())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether lyrics NetEase gave can be this track's: timed (plain text cannot be checked), with
/// real content, and ending where the song does, not after it or far short of it.
fn netease_fits(lyrics: &Lyrics, duration: f64) -> bool {
    let Lyrics::Synced(lines) = lyrics else {
        return false;
    };
    let sung = lines
        .iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .count();
    let last = lines.last().map_or(0.0, |line| line.0);
    sung >= 6 && last <= duration + 2.0 && last >= duration * 0.3
}

/// NetEase puts credits (`作词 : ...`) in the first lines; they are not lyrics.
fn without_credits(lrc: &str) -> String {
    const CREDITS: [&str; 8] = [
        "作词", "作曲", "编曲", "制作", "混音", "母带", "录音", "监制",
    ];
    lrc.lines()
        .filter(|line| {
            let text = line.rsplit(']').next().unwrap_or(line).trim();
            !CREDITS.iter().any(|c| {
                text.strip_prefix(c)
                    .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// NetEase Cloud Music's public search and lyric endpoints. Unofficial and liable to change,
/// so callers treat a failure here as "this source did not answer", never as fatal.
/// `link` is set to the song's page when lyrics are found.
fn netease(track: &Track, skip: &[String], link: &mut Option<String>) -> Result<Option<Lyrics>> {
    let q = format!(
        "{} {}",
        track.artist.trim(),
        tagparse::strip_noise(&track.title)
    );
    let found = online::get_json(
        "https://music.163.com/api/search/get",
        &[("s", q.trim()), ("type", "1"), ("limit", "10")],
    )?;
    for id in netease_ids(&found, track.duration, &track.artist, &track.title)
        .into_iter()
        .take(3)
    {
        let id = id.to_string();
        let answer = online::get_json(
            "https://music.163.com/api/song/lyric",
            &[("id", &id), ("lv", "1"), ("kv", "1"), ("tv", "-1")],
        )?;
        if let Some(lyrics) = answer["lrc"]["lyric"]
            .as_str()
            .and_then(|lrc| Lyrics::from_text(&without_credits(lrc)))
            .filter(|l| netease_fits(l, track.duration) && !is_rejected(skip, l))
        {
            *link = Some(format!("https://music.163.com/#/song?id={id}"));
            return Ok(Some(lyrics));
        }
    }
    Ok(None)
}

/// Genius's plain lyrics for the track; `link` is set to the page they came from.
fn genius(track: &Track, skip: &[String], link: &mut Option<String>) -> Result<Option<Lyrics>> {
    let Some((text, page)) = crate::genius::lyrics(track.artist.trim(), &track.title)? else {
        return Ok(None);
    };
    let found = Lyrics::from_text(&text).filter(|l| !is_rejected(skip, l));
    if found.is_some() {
        *link = Some(page);
    }
    Ok(found)
}

fn embedded(path: &Path) -> Option<Lyrics> {
    let file = lofty::read_from_path(path).ok()?;
    let tag = file.primary_tag().or_else(|| file.first_tag())?;
    Lyrics::from_text(tag.get_string(&ItemKey::Lyrics)?)
}

/// Where a track's online result is remembered, independent of where the file lives.
fn cache_file(dir: &Path, track: &Track) -> PathBuf {
    let key = format!(
        "{}\0{}\0{}",
        track.artist.to_lowercase(),
        tagparse::strip_noise(&track.title).to_lowercase(),
        track.duration.round()
    );
    let hash = Sha256::digest(key.as_bytes());
    let name: String = hash.iter().take(12).map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{name}.json"))
}

/// The user's own lyrics for a track (typed, imported, or empty for "none"). They win over
/// everything else and live in the app's data, so no music file is touched.
fn user_file(dir: &Path, track: &Track) -> PathBuf {
    cache_file(dir, track).with_extension("user.txt")
}

/// Keeps `text` as this track's lyrics; empty text means "no lyrics, stop looking".
pub fn save(dir: &Path, track: &Track, text: &str) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(user_file(dir, track), text)
}

/// Drops the user's version and the remembered online answer, so the next lookup starts over.
pub fn restore(dir: &Path, track: &Track) {
    let _ = fs::remove_file(user_file(dir, track));
    let _ = fs::remove_file(cache_file(dir, track));
}

pub fn has_user_version(dir: &Path, track: &Track) -> bool {
    user_file(dir, track).exists()
}

/// Lyrics the user called wrong for a track, one short fingerprint per line.
fn rejected_file(dir: &Path, track: &Track) -> PathBuf {
    cache_file(dir, track).with_extension("rejected")
}

/// Of the words only, so the timed and the plain version of the same lyrics are one answer.
fn fingerprint(lyrics: &Lyrics) -> String {
    let words = match lyrics {
        Lyrics::Plain(text) => text.clone(),
        Lyrics::Synced(lines) => lines.iter().map(|(_, text)| text.as_str()).collect(),
    };
    let text: String = words.chars().filter(|c| !c.is_whitespace()).collect();
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn rejected(dir: &Path, track: &Track) -> Vec<String> {
    fs::read_to_string(rejected_file(dir, track))
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn is_rejected(skip: &[String], lyrics: &Lyrics) -> bool {
    !skip.is_empty() && skip.contains(&fingerprint(lyrics))
}

/// Remembers these lyrics as wrong for this track: no online lookup will offer them again
/// (typed, imported and `.lrc` lyrics are never refused). The remembered online answer goes too.
pub fn reject(dir: &Path, track: &Track, lyrics: &Lyrics) {
    let mut all = rejected(dir, track);
    let print = fingerprint(lyrics);
    if !all.contains(&print) {
        all.push(print);
        let _ = fs::create_dir_all(dir)
            .and_then(|()| fs::write(rejected_file(dir, track), all.join("\n")));
    }
    let _ = fs::remove_file(cache_file(dir, track));
}

pub fn has_rejected(dir: &Path, track: &Track) -> bool {
    !rejected(dir, track).is_empty()
}

/// Lets previously refused lyrics be offered again.
pub fn forget_rejected(dir: &Path, track: &Track) {
    let _ = fs::remove_file(rejected_file(dir, track));
}

/// Keeps an online answer (or the lack of one) so the next play needs no network.
fn remember(
    dir: &Path,
    track: &Track,
    lyrics: Option<&Lyrics>,
    origin: Origin,
    link: Option<&str>,
) {
    let (synced, plain) = match lyrics {
        Some(l @ Lyrics::Synced(_)) => (Some(l.to_text()), None),
        Some(Lyrics::Plain(text)) => (None, Some(text.clone())),
        None => (None, None),
    };
    // a failed cache write only costs a repeat lookup next time
    let _ = fs::create_dir_all(dir).and_then(|()| {
        fs::write(
            cache_file(dir, track),
            json!({"synced": synced, "plain": plain, "source": origin.key(), "link": link, "v": 2})
                .to_string(),
        )
    });
}

/// Which online lyric services may be asked.
#[derive(Clone, Copy, Default)]
pub struct Online {
    /// "Look up lyrics online": nothing is sent anywhere without it.
    pub allowed: bool,
    /// Also ask NetEase when LRCLIB has nothing, and when trying another source.
    pub fallback: bool,
    /// Also ask Genius, last, which only has plain lyrics.
    pub genius: bool,
}

/// What each online source said, for the details under a "no lyrics" message.
pub type Notes = Vec<(&'static str, String)>;

/// Where the lyrics on show came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Typed, imported, or kept from "Try another source" by the user.
    Yours,
    /// A `.lrc` file next to the track.
    Sidecar,
    /// The audio file's own tags.
    Tags,
    Lrclib,
    NetEase,
    Genius,
    /// An online answer remembered before Skratch noted which service gave it.
    Earlier,
}

impl Origin {
    /// For the small line under the lyrics: "from {label}".
    pub fn label(self) -> &'static str {
        match self {
            Self::Yours => "your own lyrics",
            Self::Sidecar => "the .lrc file beside the track",
            Self::Tags => "the file's tags",
            Self::Lrclib => "LRCLIB",
            Self::NetEase => "NetEase",
            Self::Genius => "Genius",
            Self::Earlier => "an earlier online lookup",
        }
    }

    /// The service's own page for this track (its search for the artist and title), which the
    /// "from ..." line links to. Lyrics that did not come from a website have none.
    pub fn page(self, artist: &str, title: &str) -> Option<String> {
        let q = format!("{} {}", artist.trim(), tagparse::strip_noise(title));
        let q: String = url::form_urlencoded::byte_serialize(q.trim().as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        match self {
            // LRCLIB's site is a search page of its own with no address for a query
            Self::Lrclib => Some("https://lrclib.net/".to_owned()),
            Self::NetEase => Some(format!("https://music.163.com/#/search/m/?s={q}&type=1")),
            Self::Genius => Some(format!("https://genius.com/search?q={q}")),
            _ => None,
        }
    }

    /// Which slot in the outage table this online service has.
    fn service(self) -> usize {
        match self {
            Self::NetEase => 1,
            Self::Genius => 2,
            _ => 0,
        }
    }

    /// How a remembered online answer names its service.
    fn key(self) -> &'static str {
        match self {
            Self::Lrclib => "lrclib",
            Self::NetEase => "netease",
            Self::Genius => "genius",
            _ => "",
        }
    }

    fn from_key(key: Option<&str>) -> Self {
        match key {
            Some("lrclib") => Self::Lrclib,
            Some("netease") => Self::NetEase,
            Some("genius") => Self::Genius,
            _ => Self::Earlier,
        }
    }
}

/// The outcome of a lookup: the lyrics, if any, where they came from, and what the sources
/// answered.
pub struct Answer {
    pub lyrics: Option<Lyrics>,
    pub origin: Option<Origin>,
    /// The service's page for these very lyrics, when it has one.
    pub link: Option<String>,
    pub notes: Notes,
}

fn note(source: &'static str, answer: &Result<Option<Lyrics>>, notes: &mut Notes) {
    let said = match answer {
        Ok(Some(Lyrics::Synced(_))) => "found timed lyrics".to_string(),
        Ok(Some(Lyrics::Plain(_))) => "found plain lyrics".to_string(),
        Ok(None) => "nothing matched this track".to_string(),
        Err(error) => format!("could not be reached ({error:#})"),
    };
    notes.push((source, said));
}

fn find(track: &Track, dir: &Path, online: Online) -> Answer {
    let local = |lyrics: Option<Lyrics>, origin| Answer {
        origin: lyrics.as_ref().map(|_| origin),
        lyrics,
        link: None,
        notes: Notes::new(),
    };
    if let Ok(text) = fs::read_to_string(user_file(dir, track)) {
        return local(Lyrics::from_text(&text), Origin::Yours);
    }
    if let Some(lyrics) = fs::read_to_string(track.path.with_extension("lrc"))
        .ok()
        .and_then(|text| Lyrics::from_text(&text))
    {
        return local(Some(lyrics), Origin::Sidecar);
    }
    if let Some(lyrics) = embedded(&track.path) {
        return local(Some(lyrics), Origin::Tags);
    }
    let cache = cache_file(dir, track);
    if let Ok(bytes) = fs::read(&cache)
        && let Ok(saved) = serde_json::from_slice::<Value>(&bytes)
        // NetEase answers saved before it was checked closely are asked for again
        && !(saved["source"].as_str() == Some("netease") && saved["v"].as_u64() != Some(2))
    {
        let text = |key: &str| saved[key].as_str().and_then(Lyrics::from_text);
        if let Some(lyrics) = text("synced").or_else(|| text("plain")) {
            let mut answer = local(Some(lyrics), Origin::from_key(saved["source"].as_str()));
            answer.link = saved["link"].as_str().map(str::to_owned);
            return answer;
        }
        let fresh = fs::metadata(&cache)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < MISS_TTL);
        if fresh {
            return Answer {
                lyrics: None,
                origin: None,
                link: None,
                notes: vec![(
                    "Earlier lookup",
                    "nothing was found; Skratch asks again after a week".into(),
                )],
            };
        }
    }
    if !online.allowed {
        return local(None, Origin::Earlier);
    }
    let mut notes = Notes::new();
    let skip = rejected(dir, track);
    let mut link = None;
    let primary = OUTAGES.ask(Origin::Lrclib, || lrclib(track, &skip));
    note("LRCLIB", &primary, &mut notes);
    // "nothing" is only remembered when every source we asked actually answered
    let mut complete = primary.is_ok();
    let mut lyrics = primary.ok().flatten();
    let mut origin = Origin::Lrclib;
    if lyrics.is_none() && online.fallback {
        let second = OUTAGES.ask(Origin::NetEase, || netease(track, &skip, &mut link));
        note("NetEase", &second, &mut notes);
        complete &= second.is_ok();
        lyrics = second.ok().flatten();
        origin = Origin::NetEase;
    }
    if lyrics.is_none() && online.genius {
        let third = OUTAGES.ask(Origin::Genius, || genius(track, &skip, &mut link));
        note("Genius", &third, &mut notes);
        complete &= third.is_ok();
        lyrics = third.ok().flatten();
        origin = Origin::Genius;
    }
    if lyrics.is_some() || complete {
        remember(dir, track, lyrics.as_ref(), origin, link.as_deref());
    }
    Answer {
        origin: lyrics.as_ref().map(|_| origin),
        link: link.filter(|_| lyrics.is_some()),
        lyrics,
        notes,
    }
}

/// Blocking lookup for batch use: the same chain as the Now playing panel (so lyrics that
/// are already local cost no network call), returning the lyrics and where they came from.
pub fn fetch(track: &Track, dir: &Path, online: Online) -> Option<(Lyrics, Origin)> {
    let Answer { lyrics, origin, .. } = find(track, dir, online);
    lyrics.zip(origin)
}

/// What `embed` did to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Embedded {
    Written,
    /// The file's tag already holds exactly this text, so the file was not touched.
    AlreadyThere,
    NoLyrics,
}

/// Writes the track's local lyrics (never the network) into the audio file's own tag, synced
/// ones as LRC text so players that read the tag still get the stamps.
pub fn embed(track: &Track, dir: &Path) -> Result<Embedded> {
    // one writer at a time, and only on a file that is still where the library saw it
    let _writing = crate::library::MEDIA_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(
        track.path.is_file(),
        "the song was moved or renamed; try again"
    );
    // find() with no online access is the local chain: yours, sidecar, tags, then the cache
    let found = find(track, dir, Online::default());
    let Some(lyrics) = found.lyrics else {
        return Ok(Embedded::NoLyrics);
    };
    // the tags are what find() read them from, so there is nothing to write
    if found.origin == Some(Origin::Tags) {
        return Ok(Embedded::AlreadyThere);
    }
    let text = lyrics.to_text();
    let mut file = match lofty::read_from_path(&track.path) {
        Ok(file) => file,
        // Matroska and WebM have no lyrics tag to write; Skratch keeps them on its own
        Err(_) if crate::video::may_have_video(&track.path) => return Ok(Embedded::NoLyrics),
        Err(error) => return Err(error).context("this audio format cannot be read"),
    };
    let held = file
        .primary_tag()
        .or_else(|| file.first_tag())
        .and_then(|tag| tag.get_string(&ItemKey::Lyrics));
    if held.is_some_and(|held| held.trim() == text.trim()) {
        return Ok(Embedded::AlreadyThere);
    }
    let tag_type = avoid_id3v1(&mut file);
    anyhow::ensure!(
        file.supports_tag_type(tag_type),
        "this audio format does not support tag editing"
    );
    if file.primary_tag().is_none() {
        file.insert_tag(Tag::new(tag_type));
    }
    let tag = file
        .primary_tag_mut()
        .context("audio format has no writable primary tag")?;
    anyhow::ensure!(
        tag.insert_text(ItemKey::Lyrics, text),
        "this tag type cannot hold lyrics"
    );
    // edit a copy and swap it in, so a failure halfway never leaves a damaged song behind
    let metadata = std::fs::metadata(&track.path).context("inspect the audio file")?;
    let parent = track.path.parent().context("audio file has no folder")?;
    let extension = track
        .path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .context("audio file has no UTF-8 extension")?;
    let temporary = tempfile::Builder::new()
        .prefix(crate::library::EDIT_PREFIX)
        .suffix(&format!(".{extension}"))
        .tempfile_in(parent)
        .context("create temporary media file")?;
    std::fs::copy(&track.path, temporary.path()).context("copy the audio file for editing")?;
    std::fs::set_permissions(temporary.path(), metadata.permissions())
        .context("keep the file's permissions")?;
    file.save_to_path(temporary.path(), lofty::config::WriteOptions::default())
        .context("write lyrics to the audio file")?;
    temporary
        .as_file()
        .sync_all()
        .context("sync the edited file")?;
    std::fs::rename(temporary.path(), &track.path).context("replace the audio file")?;
    temporary.keep().ok();
    Ok(Embedded::Written)
}

/// An ID3v1 tag is too small for lyrics: move it to ID3v2 (same rule as the library's editor).
fn avoid_id3v1(file: &mut TaggedFile) -> TagType {
    let Some(mut old) = file.remove(TagType::Id3v1) else {
        return file.primary_tag_type();
    };
    if file.primary_tag().is_none() {
        old.re_map(TagType::Id3v2);
        file.insert_tag(old);
    }
    file.primary_tag_type()
}

/// The first online lyrics that differ from `current`, preferring synced ones, and which
/// service gave them. `Err` only when no source could be reached at all.
fn other_source(
    track: &Track,
    current: Option<&Lyrics>,
    online: Online,
    skip: &[String],
) -> Result<Option<(Lyrics, Origin, Option<String>)>> {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    let mut answered = 0;
    let (mut netease_link, mut genius_link) = (None, None);
    let mut sources: Vec<(Origin, Result<Option<Lyrics>>)> = vec![(
        Origin::Lrclib,
        OUTAGES.ask(Origin::Lrclib, || lrclib(track, skip)),
    )];
    if online.fallback {
        sources.push((
            Origin::NetEase,
            OUTAGES.ask(Origin::NetEase, || netease(track, skip, &mut netease_link)),
        ));
    }
    if online.genius {
        sources.push((
            Origin::Genius,
            OUTAGES.ask(Origin::Genius, || genius(track, skip, &mut genius_link)),
        ));
    }
    for (origin, answer) in sources {
        match answer {
            Ok(lyrics) => {
                answered += 1;
                let link = match origin {
                    Origin::NetEase => netease_link.clone(),
                    Origin::Genius => genius_link.clone(),
                    _ => None,
                };
                found.extend(
                    lyrics
                        .filter(|l| current != Some(l))
                        .map(|l| (l, origin, link)),
                );
            }
            Err(error) => errors.push(error),
        }
    }
    let best = found
        .iter()
        .position(|(l, ..)| matches!(l, Lyrics::Synced(_)))
        .unwrap_or(0);
    if !found.is_empty() {
        return Ok(Some(found.swap_remove(best)));
    }
    match errors.into_iter().next() {
        Some(error) if answered == 0 => Err(error),
        _ => Ok(None),
    }
}

pub enum Status {
    Loading,
    Found(Lyrics),
    Missing,
}

/// Looks the playing track's lyrics up in the background and holds the answer.
pub struct Lookup {
    tx: Sender<(PathBuf, bool, Answer)>,
    rx: Receiver<(PathBuf, bool, Answer)>,
    track: Option<PathBuf>,
    /// The artist the lookup was made with; a fixed tag asks again.
    artist: String,
    /// Whether the answer in `status` already included the online lookup.
    asked_online: bool,
    pub status: Status,
    /// Where the lyrics in `status` came from, once they are found.
    pub origin: Option<Origin>,
    /// The service's page for these very lyrics, when it has one.
    pub link: Option<String>,
    /// What each source said when `status` is `Missing`.
    pub notes: Notes,
    /// The synced line the panel last scrolled to.
    pub scrolled: Option<usize>,
    /// The lyrics being typed or imported, while the editor is open.
    pub editing: Option<String>,
    /// Rhyme marks for each line of the lyrics in `status`; worked out on first display.
    pub marks: Option<Vec<Vec<Option<usize>>>>,
    /// Parsed line text for the lyrics currently in `status`.
    pub prepared: Vec<Arc<crate::lyricfx::PreparedLine>>,
    /// Whether most lines of the lyrics in `status` read right to left, so every line sits
    /// against the right edge; worked out on first display.
    pub rtl: Option<bool>,
    /// A `.lrc`/`.txt` file the user is choosing to import.
    pub picking: Option<Receiver<String>>,
    /// "Try another source" in flight: the track, and whether it found different lyrics.
    other: (Sender<Other>, Receiver<Other>),
    pub other_state: OtherState,
}

type Other = (PathBuf, Result<Option<(Lyrics, Origin, Option<String>)>>);

/// Where "Try another source" stands, for the menu to show.
#[derive(Clone, PartialEq)]
pub enum OtherState {
    Idle,
    Searching,
    /// Nothing different turned up (or no source could be reached); the lyrics were left alone.
    NothingElse(String),
}

/// Whether most of `lines` that have letters hold right-to-left ones.
pub fn reads_rtl<'a>(lines: impl IntoIterator<Item = &'a str>) -> bool {
    let (mut rtl, mut ltr) = (0, 0);
    for line in lines {
        if crate::rtl::has_rtl(line) {
            rtl += 1;
        } else if line.chars().any(char::is_alphabetic) {
            ltr += 1;
        }
    }
    rtl > ltr
}

impl Default for Lookup {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            track: None,
            artist: String::new(),
            asked_online: false,
            status: Status::Loading,
            origin: None,
            link: None,
            notes: Notes::new(),
            scrolled: None,
            editing: None,
            marks: None,
            prepared: Vec::new(),
            rtl: None,
            picking: None,
            other: mpsc::channel(),
            other_state: OtherState::Idle,
        }
    }
}

fn prepare_line(text: &str) -> Arc<crate::lyricfx::PreparedLine> {
    Arc::new(crate::lyricfx::PreparedLine::new(text))
}

impl Lookup {
    /// The lyrics panel only needs the prepared lines once it is shown.
    pub fn prepare_lines(&mut self) -> bool {
        if !self.prepared.is_empty() {
            return false;
        }
        self.prepared = match &self.status {
            Status::Found(Lyrics::Plain(text)) => text.lines().map(prepare_line).collect(),
            Status::Found(Lyrics::Synced(lines)) => {
                lines.iter().map(|(_, t)| prepare_line(t)).collect()
            }
            _ => return false,
        };
        !self.prepared.is_empty()
    }

    /// Starts a lookup for `track` if it changed (or `online` was just allowed and the first
    /// answer was "nothing"), and collects a finished one into `status`.
    pub fn update(&mut self, ctx: &egui::Context, track: &Track, dir: &Path, online: Online) {
        let changed =
            self.track.as_deref() != Some(track.path.as_path()) || self.artist != track.artist;
        let allowed_now =
            online.allowed && !self.asked_online && matches!(self.status, Status::Missing);
        if changed || allowed_now {
            self.track = Some(track.path.clone());
            self.artist.clone_from(&track.artist);
            self.asked_online = online.allowed;
            self.other_state = OtherState::Idle;
            self.status = Status::Loading;
            self.origin = None;
            self.link = None;
            self.notes.clear();
            self.scrolled = None;
            self.editing = None;
            self.prepared.clear();
            self.marks = None;
            self.rtl = None;
            self.spawn(ctx, track.clone(), dir.to_path_buf(), online);
        }
        while let Ok((path, result)) = self.other.1.try_recv() {
            if self.track.as_deref() != Some(path.as_path()) {
                continue;
            }
            self.other_state = match result {
                Ok(Some((lyrics, origin, link))) => {
                    self.prepared.clear();
                    self.marks = None;
                    self.rtl = None;
                    self.scrolled = None;
                    self.status = Status::Found(lyrics);
                    self.origin = Some(origin);
                    self.link = link;
                    OtherState::Idle
                }
                Ok(None) => OtherState::NothingElse("No other source had different lyrics.".into()),
                Err(error) => {
                    OtherState::NothingElse(format!("Could not reach a source: {error:#}"))
                }
            };
        }
        while let Ok((path, _, answer)) = self.rx.try_recv() {
            if self.track.as_deref() == Some(path.as_path()) {
                self.prepared.clear();
                self.marks = None;
                self.rtl = None;
                self.status = answer.lyrics.map_or(Status::Missing, Status::Found);
                self.origin = answer.origin;
                self.link = answer.link;
                self.notes = answer.notes;
            }
        }
    }

    /// Asks every online source for this track and swaps in the first lyrics that differ from
    /// the ones showing (synced ones first). When there are none, nothing changes.
    pub fn try_another(&mut self, ctx: &egui::Context, track: &Track, dir: &Path, online: Online) {
        if self.other_state == OtherState::Searching {
            return;
        }
        self.other_state = OtherState::Searching;
        OUTAGES.forget();
        let current = match &self.status {
            Status::Found(lyrics) => Some(lyrics.clone()),
            _ => None,
        };
        let (tx, ctx) = (self.other.0.clone(), ctx.clone());
        let (track, dir) = (track.clone(), dir.to_path_buf());
        std::thread::spawn(move || {
            let skip = rejected(&dir, &track);
            let result = other_source(&track, current.as_ref(), online, &skip);
            if let Ok(Some((lyrics, origin, link))) = &result {
                // the user's own file would hide the new lyrics on the next play
                if user_file(&dir, &track).exists() {
                    let _ = save(&dir, &track, &lyrics.to_text());
                } else {
                    remember(&dir, &track, Some(lyrics), *origin, link.as_deref());
                }
            }
            let _ = tx.send((track.path, result));
            ctx.request_repaint();
        });
    }

    /// Calls the lyrics on show wrong, when they came from an online service, so they are never
    /// offered for this track again. Returns whether there was anything to refuse.
    pub fn reject_shown(&self, dir: &Path, track: &Track) -> bool {
        match (&self.status, self.online_shown()) {
            (Status::Found(lyrics), true) => {
                reject(dir, track, lyrics);
                true
            }
            _ => false,
        }
    }

    /// The lyrics on show were found by an online service (so they can be refused).
    pub fn online_shown(&self) -> bool {
        matches!(self.status, Status::Found(_))
            && matches!(
                self.origin,
                Some(Origin::Lrclib | Origin::NetEase | Origin::Genius | Origin::Earlier)
            )
    }

    /// Looks again, e.g. after a network failure.
    pub fn retry(&mut self) {
        OUTAGES.forget();
        self.track = None;
    }

    /// Asks the online sources again even though an earlier "nothing" was remembered.
    pub fn ask_again(&mut self, dir: &Path, track: &Track) {
        let _ = fs::remove_file(cache_file(dir, track));
        self.retry();
    }

    fn spawn(&self, ctx: &egui::Context, track: Track, dir: PathBuf, online: Online) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = find(&track, &dir, online);
            let _ = tx.send((track.path, online.allowed, result));
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn prepared_lines_match_fresh_markup_and_keep_the_syllables_and_styles() {
        use crate::lyricfx::{PreparedLine, parse, syllables};

        let raw = ["{loud|Ride} (our {wave|little} wave)", "سلام عليكم", ""];
        let mut lookup = Lookup {
            status: Status::Found(Lyrics::Synced(
                raw.iter()
                    .enumerate()
                    .map(|(i, t)| (i as f64, t.to_string()))
                    .collect(),
            )),
            ..Lookup::default()
        };
        assert!(lookup.prepare_lines());
        let first = Arc::clone(&lookup.prepared[0]);
        assert!(!lookup.prepare_lines());
        assert!(Arc::ptr_eq(&first, &lookup.prepared[0]));
        for (cached, text) in lookup.prepared.iter().zip(raw) {
            let parsed = parse(text);
            let plain = parsed.plain();
            assert_eq!(cached.as_ref(), &PreparedLine::new(text));
            assert_eq!(cached.parsed, parsed);
            assert_eq!(
                cached.syllables,
                plain
                    .split_whitespace()
                    .map(syllables)
                    .sum::<f32>()
                    .max(1.0)
            );
        }
        assert_eq!(
            first.adlibs.iter().filter(|&&adlib| adlib).count(),
            "(our little wave)".chars().count()
        );
        assert!(lookup.prepared[1].starts_rtl);
    }

    #[test]
    fn odd_spaces_and_invisible_characters_become_plain_text() {
        let dirty = "[00:01.00]I\u{2005}can't\u{205f}concentrate\u{200b}\n[00:02.00]he\u{a0}gon'\u{feff} die";
        assert_eq!(
            Lyrics::from_text(dirty),
            Some(Lyrics::Synced(vec![
                (1.0, "I can't concentrate".into()),
                (2.0, "he gon' die".into())
            ]))
        );
    }

    #[test]
    fn a_song_mostly_in_arabic_reads_right_to_left() {
        let song = [
            "لما بدا يتثنى",
            "Lamma Bada مع الصباح",
            "القمر فوق البحر",
            "(Yeah)",
        ];
        assert!(reads_rtl(song));
        assert!(!reads_rtl([
            "Every window turns to gold",
            "سلام",
            "Glass and silver"
        ]));
        assert!(!reads_rtl(["", "..."]));
    }

    #[test]
    fn a_service_that_failed_is_left_alone_for_a_while() {
        use std::cell::Cell;
        let outages = Outages::new(Duration::from_millis(60));
        let asked = Cell::new(0);
        let fail = || {
            asked.set(asked.get() + 1);
            Err::<(), _>(anyhow::anyhow!("down"))
        };
        assert!(outages.ask(Origin::Lrclib, fail).is_err());
        // a second try right away is not made, but says why
        let again = outages.ask(Origin::Lrclib, fail).unwrap_err().to_string();
        assert_eq!(asked.get(), 1);
        assert!(again.contains("failed a moment ago"), "{again}");
        // the other service is unaffected
        assert!(outages.ask(Origin::NetEase, fail).is_err());
        assert_eq!(asked.get(), 2);
        // asking by hand clears it, and so does waiting
        outages.forget();
        assert!(outages.ask(Origin::Lrclib, fail).is_err());
        assert_eq!(asked.get(), 3);
        std::thread::sleep(Duration::from_millis(80));
        assert!(outages.ask(Origin::Lrclib, || Ok(())).is_ok());
        // an answer clears the failure
        assert!(outages.ask(Origin::Lrclib, || Ok(())).is_ok());
    }

    use super::*;

    #[test]
    fn lrc_text_is_parsed_into_timed_lines() {
        let lines = parse_lrc(
            "[ar:Someone]\n[00:12.50]first <00:13.00>line\n[01:05]second\n[00:01.00][00:30.00]\n",
        );
        assert_eq!(
            lines,
            vec![
                (1.0, String::new()),
                (12.5, "first line".into()),
                (30.0, String::new()),
                (65.0, "second".into()),
            ]
        );
        assert_eq!(
            Lyrics::from_text("just words\nno stamps"),
            Some(Lyrics::Plain("just words\nno stamps".into()))
        );
        assert_eq!(Lyrics::from_text("  \n"), None);
    }

    #[test]
    fn search_results_must_match_the_length_and_prefer_synced() {
        let results = json!([
            {"duration": 400.0, "syncedLyrics": "[00:01.00]live version"},
            {"duration": 181.0, "syncedLyrics": null, "plainLyrics": "plain"},
            {"duration": 180.0, "syncedLyrics": "[00:02.00]right one", "plainLyrics": "plain"},
        ]);
        assert_eq!(
            pick(&results, 180.4, &[]),
            Some(Lyrics::Synced(vec![(2.0, "right one".into())]))
        );
        assert_eq!(pick(&results, 30.0, &[]), None);
        assert_eq!(pick(&json!([]), 180.0, &[]), None);
    }

    #[test]
    fn refused_lyrics_are_skipped_for_the_next_best_result() {
        let results = json!([
            {"duration": 180.0, "syncedLyrics": "[00:01.00]wrong words"},
            {"duration": 180.0, "syncedLyrics": "[00:02.00]right words"},
        ]);
        let wrong = Lyrics::from_text("[00:01.00]wrong words").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let track = Track::default();
        assert!(!has_rejected(dir.path(), &track));
        reject(dir.path(), &track, &wrong);
        reject(dir.path(), &track, &wrong);
        assert_eq!(rejected(dir.path(), &track).len(), 1);
        let skip = rejected(dir.path(), &track);
        assert_eq!(
            pick(&results, 180.0, &skip),
            Some(Lyrics::Synced(vec![(2.0, "right words".into())]))
        );
        // spacing does not make it a different answer
        assert!(is_rejected(
            &skip,
            &Lyrics::from_text("[00:01.00]wrong  words").unwrap()
        ));
        assert!(is_rejected(
            &skip,
            &Lyrics::from_text("wrong words").unwrap()
        ));
        forget_rejected(dir.path(), &track);
        assert!(!has_rejected(dir.path(), &track));
    }

    #[test]
    fn netease_results_must_match_length_title_and_artist_and_drop_credits() {
        let results = json!({"result": {"songs": [
            {"id": 1, "name": "One More Time", "duration": 400000, "artists": [{"name": "Daft Punk"}]},
            {"id": 2, "name": "One More Time", "duration": 181000, "artists": [{"name": "Someone Else"}]},
            {"id": 3, "name": "One More Time (Remastered)", "duration": 179500, "artists": [{"name": "Pharrell"}, {"name": "daft punk"}]},
            {"id": 4, "name": "One More Night", "duration": 180000, "artists": [{"name": "Daft Punk"}]},
            {"id": 5, "name": "One More Time", "duration": 183500, "artists": [{"name": "Daft Punk"}]},
        ]}});
        let ids = |duration, artist, title| netease_ids(&results, duration, artist, title);
        // right length, title (brackets ignored) and artist
        assert_eq!(ids(180.0, "Daft Punk", "One More Time"), vec![3]);
        // another artist's song of the same name, other titles, and lengths 3+ s out are refused
        assert_eq!(ids(180.0, "", "One More Time"), vec![2, 3]);
        // a track with no length cannot be checked
        assert!(ids(0.0, "Daft Punk", "One More Time").is_empty());
        assert!(ids(180.0, "Daft Punk", "").is_empty());
        assert!(netease_ids(&json!({"code": 200}), 180.0, "x", "y").is_empty());
        let lrc = "[00:00.000] 作词 : Someone\n[00:01.000] 作曲：Someone\n[00:05.000]Hello there";
        assert_eq!(
            Lyrics::from_text(&without_credits(lrc)),
            Some(Lyrics::Synced(vec![(5.0, "Hello there".into())]))
        );
    }

    #[test]
    fn netease_lyrics_must_be_timed_and_end_with_the_song() {
        let lines = |last: f64| {
            Lyrics::Synced(
                (0..8)
                    .map(|i| (f64::from(i) * last / 7.0, "words".to_string()))
                    .collect(),
            )
        };
        assert!(netease_fits(&lines(170.0), 180.0));
        assert!(!netease_fits(&lines(260.0), 180.0), "runs past the end");
        assert!(!netease_fits(&lines(30.0), 180.0), "ends far too early");
        assert!(!netease_fits(&Lyrics::Plain("words".into()), 180.0));
        assert!(!netease_fits(
            &Lyrics::Synced(vec![(1.0, "one".into())]),
            3.0
        ));
    }

    #[test]
    fn stamping_a_line_replaces_its_old_stamp_and_moves_on() {
        let (text, next) = stamp_line("one\n[00:01.00]two\nthree", 6, 65.5);
        assert_eq!(text, "one\n[01:05.50]two\nthree");
        assert_eq!(next, 18);
        let (text, next) = stamp_line("last", 2, 3.0);
        assert_eq!(text, "[00:03.00]last\n");
        assert_eq!(next, 15);
    }

    #[test]
    fn user_lyrics_beat_a_sidecar_and_empty_means_none() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.mp3");
        fs::write(dir.path().join("song.lrc"), "[00:05.00]wrong").unwrap();
        let track = Track {
            path: song,
            ..Track::default()
        };
        let cache = dir.path().join("cache");
        save(&cache, &track, "right words").unwrap();
        assert_eq!(
            find(&track, &cache, Online::default()).lyrics,
            Some(Lyrics::Plain("right words".into()))
        );
        save(&cache, &track, "").unwrap();
        assert_eq!(find(&track, &cache, Online::default()).lyrics, None);
        restore(&cache, &track);
        assert_eq!(
            find(&track, &cache, Online::default()).lyrics,
            Some(Lyrics::Synced(vec![(5.0, "wrong".into())]))
        );
    }

    #[test]
    fn a_sidecar_lrc_is_found_without_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.mp3");
        fs::write(&song, b"not really audio").unwrap();
        fs::write(dir.path().join("song.lrc"), "[00:05.00]hello").unwrap();
        let track = Track {
            path: song,
            ..Track::default()
        };
        assert_eq!(
            find(&track, &dir.path().join("cache"), Online::default()).lyrics,
            Some(Lyrics::Synced(vec![(5.0, "hello".into())]))
        );
    }

    #[test]
    fn the_logo_hears_scratch_and_skratch() {
        assert!(mentions_scratch("Scratch my problems away"));
        assert!(mentions_scratch("Turntables, scratchin' all night"));
        assert!(mentions_scratch("this is SKRATCH"));
        assert!(!mentions_scratch("Scrap the plan, catch a flight"));
    }

    #[test]
    fn lyrics_say_where_they_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let track = Track {
            path: dir.path().join("song.mp3"),
            title: "Song".into(),
            artist: "Band".into(),
            duration: 100.0,
            ..Track::default()
        };
        let cache = dir.path().join("cache");
        let origin = |track: &Track| find(track, &cache, Online::default()).origin;
        // an online answer is remembered along with the service that gave it
        remember(
            &cache,
            &track,
            Some(&Lyrics::Plain("words".into())),
            Origin::NetEase,
            Some("https://music.163.com/#/song?id=1"),
        );
        assert_eq!(origin(&track), Some(Origin::NetEase));
        // ...and the page of the very song they came from
        assert_eq!(
            find(&track, &cache, Online::default()).link.as_deref(),
            Some("https://music.163.com/#/song?id=1")
        );
        // a NetEase answer saved before NetEase was checked closely is not believed
        fs::write(
            cache_file(&cache, &track),
            r#"{"plain":"words","source":"netease"}"#,
        )
        .unwrap();
        assert_eq!(origin(&track), None);
        // one remembered before the service was noted
        fs::write(cache_file(&cache, &track), r#"{"plain":"words"}"#).unwrap();
        assert_eq!(origin(&track), Some(Origin::Earlier));
        // a .lrc file beside the track comes first, then the user's own lyrics
        fs::write(dir.path().join("song.lrc"), "[00:05.00]hello").unwrap();
        assert_eq!(origin(&track), Some(Origin::Sidecar));
        save(&cache, &track, "mine").unwrap();
        assert_eq!(origin(&track), Some(Origin::Yours));
        // no lyrics, no origin
        save(&cache, &track, "").unwrap();
        assert_eq!(origin(&track), None);
        assert_eq!(Origin::NetEase.label(), "NetEase");
        assert_eq!(
            Origin::Genius.page("Band", "Song").as_deref(),
            Some("https://genius.com/search?q=Band%20Song")
        );
        assert!(Origin::Sidecar.page("Band", "Song").is_none());
        remember(
            &cache,
            &track,
            Some(&Lyrics::Plain("words".into())),
            Origin::Genius,
            None,
        );
        assert_eq!(Origin::from_key(Some("genius")), Origin::Genius);
        assert_eq!(Origin::Genius.label(), "Genius");
    }

    /// A silent 8 kHz mono WAV, the smallest real file lofty will tag.
    fn silent_wav(path: &Path) {
        let pcm = [0_u8; 1600];
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36_u32 + pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for field in [16_u32, 1 | 1 << 16, 8000, 16000, 2 | 16 << 16] {
            wav.extend_from_slice(&field.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);
        fs::write(path, wav).unwrap();
    }

    #[test]
    fn fetch_answers_from_local_files_without_the_network() {
        let dir = tempfile::tempdir().unwrap();
        let track = Track {
            path: dir.path().join("song.mp3"),
            ..Track::default()
        };
        let cache = dir.path().join("cache");
        // nothing local and online off: no answer, and nothing asked
        assert_eq!(fetch(&track, &cache, Online::default()), None);
        fs::write(dir.path().join("song.lrc"), "[00:05.00]first invented line").unwrap();
        // even with every service allowed, a local hit returns before any request is made
        let online = Online {
            allowed: true,
            fallback: true,
            genius: true,
        };
        assert_eq!(
            fetch(&track, &cache, online),
            Some((
                Lyrics::Synced(vec![(5.0, "first invented line".into())]),
                Origin::Sidecar
            ))
        );
    }

    #[test]
    fn embedding_writes_the_lyrics_once_and_keeps_the_rest_of_the_tag() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.wav");
        silent_wav(&song);
        let track = Track {
            path: song.clone(),
            ..Track::default()
        };
        let cache = dir.path().join("cache");
        assert_eq!(embed(&track, &cache).unwrap(), Embedded::NoLyrics);

        // give the file a title first, to check it survives
        let mut file = lofty::read_from_path(&song).unwrap();
        let tag_type = avoid_id3v1(&mut file);
        file.insert_tag(Tag::new(tag_type));
        file.primary_tag_mut()
            .unwrap()
            .set_title("kept title".into());
        file.save_to_path(&song, lofty::config::WriteOptions::default())
            .unwrap();

        fs::write(
            dir.path().join("song.lrc"),
            "[00:05.00]first invented line\n",
        )
        .unwrap();
        assert_eq!(embed(&track, &cache).unwrap(), Embedded::Written);
        let after = lofty::read_from_path(&song).unwrap();
        assert_eq!(
            after
                .primary_tag()
                .or_else(|| after.first_tag())
                .unwrap()
                .title()
                .as_deref(),
            Some("kept title")
        );
        assert_eq!(
            embedded(&song),
            Some(Lyrics::Synced(vec![(5.0, "first invented line".into())]))
        );

        // the same text again leaves the file alone
        let bytes = fs::read(&song).unwrap();
        assert_eq!(embed(&track, &cache).unwrap(), Embedded::AlreadyThere);
        assert_eq!(fs::read(&song).unwrap(), bytes);

        // the user's own lyrics replace what the tag holds
        save(&cache, &track, "second invented line").unwrap();
        assert_eq!(embed(&track, &cache).unwrap(), Embedded::Written);
        assert_eq!(
            embedded(&song),
            Some(Lyrics::Plain("second invented line".into()))
        );
    }
}
