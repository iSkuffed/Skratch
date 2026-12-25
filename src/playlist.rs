//! Playlists beyond the hand-made ones: M3U files, and the lists Skratch fills in itself.

use crate::model::Track;
use anyhow::{Context, Result};
use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

/// How many songs Recently Added, Most Played and Top Rated hold.
pub const SMART_LIMIT: usize = 100;

/// A playlist worked out from the library instead of saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Smart {
    RecentlyAdded,
    MostPlayed,
    /// Four stars or five.
    TopRated,
    NeverPlayed,
}

impl Smart {
    pub const ALL: [Self; 4] = [
        Self::RecentlyAdded,
        Self::MostPlayed,
        Self::TopRated,
        Self::NeverPlayed,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::RecentlyAdded => "Recently Added",
            Self::MostPlayed => "Most Played",
            Self::TopRated => "Top Rated",
            Self::NeverPlayed => "Never Played",
        }
    }

    /// What it holds, for under its name.
    pub fn about(self) -> &'static str {
        match self {
            Self::RecentlyAdded => "The songs added to your library most recently.",
            Self::MostPlayed => "The songs you have played most.",
            Self::TopRated => "Songs rated four or five stars, the best first.",
            Self::NeverPlayed => "Songs that have not been played yet.",
        }
    }

    /// The ids of its songs, in its order. Ties keep the order of `tracks`.
    pub fn ids(self, tracks: &[Track]) -> Vec<i64> {
        let mut found: Vec<&Track> = tracks
            .iter()
            .filter(|t| match self {
                Self::RecentlyAdded => true,
                Self::MostPlayed => t.plays > 0,
                Self::TopRated => t.rating >= 4,
                Self::NeverPlayed => t.plays == 0,
            })
            .collect();
        match self {
            Self::RecentlyAdded => found.sort_by_key(|t| Reverse(t.added_at)),
            Self::MostPlayed => found.sort_by_key(|t| Reverse((t.plays, t.last_played))),
            Self::TopRated => found.sort_by_key(|t| Reverse((t.rating, t.plays))),
            Self::NeverPlayed => {}
        }
        if self != Self::NeverPlayed {
            found.truncate(SMART_LIMIT);
        }
        found.into_iter().map(|t| t.id).collect()
    }
}

/// An M3U file matched against the library.
#[derive(Debug, Default)]
pub struct Import {
    /// The file's name without its extension, for the playlist's name.
    pub name: String,
    /// The songs found, in the file's order.
    pub ids: Vec<i64>,
    /// Entries that are not songs in the library.
    pub missing: Vec<PathBuf>,
}

/// Reads `file` (M3U or M3U8) and finds its entries among `tracks`. Relative paths count from
/// the file's folder; web addresses are left out.
pub fn import_m3u(file: &Path, tracks: &[Track]) -> Result<Import> {
    let bytes = fs::read(file).with_context(|| format!("read {}", file.display()))?;
    // old .m3u files are often Latin-1
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect());
    let base = file.parent().unwrap_or(Path::new(""));
    let by_path: HashMap<&Path, i64> = tracks.iter().map(|t| (t.path.as_path(), t.id)).collect();
    let mut import = Import {
        name: file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        ..Import::default()
    };
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let path = if line.starts_with("file:") {
            match url::Url::parse(line)
                .ok()
                .and_then(|u| u.to_file_path().ok())
            {
                Some(path) => path,
                None => continue,
            }
        } else if line.contains("://") {
            continue;
        } else {
            let mut path = base.join(line);
            // written on Windows
            if cfg!(unix) && !path.exists() && line.contains('\\') {
                path = base.join(line.replace('\\', "/"));
            }
            path
        };
        let id = by_path.get(path.as_path()).copied().or_else(|| {
            let real = fs::canonicalize(&path).ok()?;
            by_path.get(real.as_path()).copied()
        });
        match id {
            Some(id) => import.ids.push(id),
            None => import.missing.push(path),
        }
    }
    Ok(import)
}

/// Writes these songs to `file` as an M3U playlist (UTF-8). Songs under the file's folder are
/// written relative to it, so the folder can be moved or copied as a whole.
pub fn export_m3u(file: &Path, tracks: &[&Track]) -> Result<()> {
    let base = file.parent().unwrap_or(Path::new(""));
    let mut text = String::from("#EXTM3U\n");
    for track in tracks {
        let path = track.path.strip_prefix(base).unwrap_or(&track.path);
        // a line break cannot be written in this format
        let Some(path) = path.to_str().filter(|p| !p.contains(['\n', '\r'])) else {
            continue;
        };
        let name = if track.artist.is_empty() {
            track.title.clone()
        } else {
            format!("{} - {}", track.artist, track.title)
        };
        let seconds = track.duration.round() as i64;
        // a leading '#' would read back as a comment
        let dot = if path.starts_with('#') { "./" } else { "" };
        text.push_str(&format!(
            "#EXTINF:{seconds},{}\n{dot}{path}\n",
            name.replace(['\n', '\r'], " ")
        ));
    }
    fs::write(file, text).with_context(|| format!("write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: i64, path: impl Into<PathBuf>) -> Track {
        Track {
            id,
            path: path.into(),
            title: format!("Song {id}"),
            ..Track::default()
        }
    }

    #[test]
    fn an_exported_playlist_reads_back() {
        let temp = tempfile::tempdir().unwrap();
        let music = temp.path().join("music");
        fs::create_dir(&music).unwrap();
        let tracks = [
            track(1, music.join("#1 one.mp3")),
            track(2, temp.path().join("elsewhere/two ü.mp3")),
        ];
        let file = music.join("Mix.m3u8");
        export_m3u(&file, &[&tracks[1], &tracks[0]]).unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("#EXTINF:0,Song 1\n./#1 one.mp3\n"), "{text}");
        let import = import_m3u(&file, &tracks).unwrap();
        assert_eq!(import.name, "Mix");
        assert_eq!(import.ids, [2, 1]);
        assert!(import.missing.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn other_players_files_are_understood() {
        let temp = tempfile::tempdir().unwrap();
        let music = temp.path().join("music");
        fs::create_dir_all(music.join("a")).unwrap();
        fs::write(music.join("a/x y.mp3"), b"").unwrap();
        let tracks = [
            track(1, music.join("a/x y.mp3")),
            track(2, "/abs/caf\u{e9}.mp3"),
        ];
        let file = music.join("old.m3u");
        let mut bytes = b"a\\x y.mp3\r\n\r\n# comment\r\nhttp://radio/x\r\n".to_vec();
        bytes.extend_from_slice(b"a/../a/x y.mp3\r\n/abs/caf\xe9.mp3\r\ngone.mp3\r\n");
        bytes.extend_from_slice(b"file:///abs/caf%C3%A9.mp3\r\n");
        fs::write(&file, bytes).unwrap();
        let import = import_m3u(&file, &tracks).unwrap();
        assert_eq!(import.ids, [1, 1, 2, 2]);
        assert_eq!(import.missing, [music.join("gone.mp3")]);
    }

    #[test]
    fn smart_playlists_pick_and_order() {
        let mut tracks: Vec<Track> = (1..=4).map(|id| track(id, format!("{id}.mp3"))).collect();
        (tracks[0].plays, tracks[0].rating, tracks[0].added_at) = (2, 4, 10);
        (tracks[1].plays, tracks[1].rating, tracks[1].added_at) = (5, 3, 30);
        (tracks[2].rating, tracks[2].added_at) = (5, 20);
        assert_eq!(Smart::RecentlyAdded.ids(&tracks), [2, 3, 1, 4]);
        assert_eq!(Smart::MostPlayed.ids(&tracks), [2, 1]);
        assert_eq!(Smart::TopRated.ids(&tracks), [3, 1]);
        assert_eq!(Smart::NeverPlayed.ids(&tracks), [3, 4]);
        let many: Vec<Track> = (0..150).map(|id| track(id, "x.mp3")).collect();
        assert_eq!(Smart::RecentlyAdded.ids(&many).len(), SMART_LIMIT);
        assert_eq!(Smart::NeverPlayed.ids(&many).len(), 150);
    }
}
