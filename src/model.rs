use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Track {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration: f64,
    pub artwork: Option<PathBuf>,
    /// A picture the app shows instead of `artwork`: the first frame of a moving cover. Never
    /// saved, and `artwork` stays what the file, its folder or the library has.
    #[serde(skip)]
    pub frame: Option<PathBuf>,
    /// Times it has been played through (kept in the library database, not the file).
    #[serde(default)]
    pub plays: u32,
    /// When it was last played, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_played: Option<i64>,
    /// Stars from 1 to 5; 0 means not rated.
    #[serde(default)]
    pub rating: u8,
    /// What was decided about online suggestions for it: one of the `SUGGEST_*` values.
    #[serde(default)]
    pub suggest: u8,
    /// When that was decided, in seconds since the Unix epoch.
    #[serde(default)]
    pub suggest_at: Option<i64>,
    /// When the library first saw the file, in seconds since the Unix epoch.
    #[serde(default)]
    pub added_at: i64,
}

impl Track {
    /// The still cover to show. Whatever writes, looks for or suggests covers reads `artwork`.
    pub fn cover(&self) -> Option<&std::path::Path> {
        self.frame.as_deref().or(self.artwork.as_deref())
    }

    /// Whether every word of `query` (lowercase) is somewhere in the title, artist, album,
    /// album artist, genre or file path, each word in any of them.
    pub fn matches(&self, query: &str) -> bool {
        let mut words = query.split_whitespace().peekable();
        if words.peek().is_none() {
            return true;
        }
        let text = [
            &self.title,
            &self.artist,
            &self.album,
            &self.album_artist,
            &self.genre,
            // words never contain a line break, so none can match across two fields
            &*self.path.to_string_lossy(),
        ]
        .join("\n")
        .to_lowercase();
        words.all(|word| text.contains(word))
    }
}

/// `Track::suggest`: nothing was found online (asked again after a while).
pub const SUGGEST_NOTHING: u8 = 1;
/// ...the user took a suggestion (all or part of it).
pub const SUGGEST_APPLIED: u8 = 2;
/// ...the user said never to suggest anything for it.
pub const SUGGEST_NEVER: u8 = 3;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetadataEdit {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    /// A single filename in the existing directory, including the unchanged extension.
    pub filename: String,
}

impl From<&Track> for MetadataEdit {
    fn from(t: &Track) -> Self {
        Self {
            title: t.title.clone(),
            artist: t.artist.clone(),
            album: t.album.clone(),
            album_artist: t.album_artist.clone(),
            genre: t.genre.clone(),
            year: t.year,
            track_number: t.track_number,
            disc_number: t.disc_number,
            filename: t
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_may_match_a_different_field() {
        let track = Track {
            title: "Night Drive".into(),
            artist: "The Lamps".into(),
            album: "Road".into(),
            path: "/music/demo/07.flac".into(),
            ..Track::default()
        };
        for query in ["", "  ", "lamps night", "road  drive flac", "demo/07 the"] {
            assert!(track.matches(query), "{query:?}");
        }
        for query in ["lamps missing", "drivethe"] {
            assert!(!track.matches(query), "{query:?}");
        }
    }

    #[test]
    fn a_frame_covers_the_artwork_without_replacing_it() {
        let mut track = Track {
            artwork: Some("own.png".into()),
            frame: Some("1-frame.png".into()),
            ..Track::default()
        };
        assert_eq!(track.cover(), Some("1-frame.png".as_ref()));
        assert_eq!(track.artwork.as_deref(), Some("own.png".as_ref()));
        // never saved with the song
        let saved = serde_json::to_string(&track).unwrap();
        assert!(!saved.contains("frame"));
        track.frame = None;
        assert_eq!(track.cover(), Some("own.png".as_ref()));
    }
}
