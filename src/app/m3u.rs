//! Playlists to and from M3U files. The file dialog runs in a thread, like the folder picker;
//! the file itself is small enough to read or write here.
use super::{Skratch, View};
use crate::state::Playlist;
use skratch::{model::Track, playlist};
use std::{collections::HashMap, path::PathBuf, sync::mpsc};

pub(super) struct Pending {
    /// `Some`: the playlist's name and songs to write to the file; `None`: a file to read.
    export: Option<(String, Vec<i64>)>,
    rx: mpsc::Receiver<Option<PathBuf>>,
}

/// The library's songs among `ids`, in order. A temporary track (a negative id) is not in the
/// library and is never written to a playlist file.
fn library_songs<'a>(
    ids: &[i64],
    by_id: &HashMap<i64, usize>,
    tracks: &'a [Track],
) -> Vec<&'a Track> {
    ids.iter()
        .filter(|id| **id > 0)
        .filter_map(|id| by_id.get(id).map(|i| &tracks[*i]))
        .collect()
}

fn songs(n: usize) -> String {
    format!("{n} song{}", if n == 1 { "" } else { "s" })
}

/// What an import tells the user.
fn summary(name: &str, found: usize, missing: usize) -> String {
    match (found, missing) {
        (0, 0) => format!("{name} has no songs in it."),
        (0, m) => format!("None of the {} in {name} are in your library.", songs(m)),
        (f, 0) => format!("Added the playlist {name} with {}.", songs(f)),
        (f, m) => format!(
            "Added the playlist {name} with {}. {} missing from your library.",
            songs(f),
            songs(m)
        ),
    }
}

/// `name` without what a file's name can't have.
pub(super) fn file_name(name: &str) -> String {
    name.chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect()
}

impl Skratch {
    fn pick_m3u(&mut self, export: Option<(String, Vec<i64>)>) {
        let (tx, rx) = mpsc::channel();
        let saving = export.is_some();
        let name: String = export
            .as_ref()
            .map_or_else(String::new, |(name, _)| file_name(name));
        self.m3u = Some(Pending { export, rx });
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().add_filter("M3U playlist", &["m3u8", "m3u"]);
            let file = if saving {
                dialog
                    .set_title("Export playlist")
                    .set_file_name(format!("{name}.m3u8"))
                    .save_file()
            } else {
                dialog.set_title("Import playlist").pick_file()
            };
            let _ = tx.send(file);
            wake();
        });
    }

    pub(super) fn import_m3u(&mut self) {
        self.pick_m3u(None);
    }

    pub(super) fn export_m3u(&mut self, name: &str, ids: Vec<i64>) {
        self.pick_m3u(Some((name.to_owned(), ids)));
    }

    /// Does what the chosen file was asked for.
    pub(super) fn poll_m3u(&mut self) {
        let Some(pending) = self.m3u.as_ref() else {
            return;
        };
        let file = match pending.rx.try_recv() {
            Ok(file) => file,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let Some(Pending { export, .. }) = self.m3u.take() else {
            return;
        };
        let Some(mut file) = file else {
            return;
        };
        let message = match export {
            Some((_, ids)) => {
                if file.extension().is_none() {
                    file.set_extension("m3u8");
                }
                let tracks = library_songs(&ids, &self.by_id, &self.tracks);
                match playlist::export_m3u(&file, &tracks) {
                    Ok(()) => format!("Exported {} to {}.", songs(tracks.len()), file.display()),
                    Err(e) => format!("Could not export the playlist: {e:#}"),
                }
            }
            None => match playlist::import_m3u(&file, &self.tracks) {
                Ok(import) => {
                    let message = summary(&import.name, import.ids.len(), import.missing.len());
                    if !import.ids.is_empty() {
                        self.state.playlists.push(Playlist {
                            name: import.name,
                            ids: import.ids,
                        });
                        self.view = View::Playlist(self.state.playlists.len() - 1);
                        self.selected_group = None;
                        self.selected.clear();
                        self.rebuild();
                    }
                    message
                }
                Err(e) => format!("Could not read the playlist: {e:#}"),
            },
        };
        self.message(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_tracks_are_never_exported() {
        let tracks: Vec<Track> = (1..=2)
            .map(|id| Track {
                id,
                ..Track::default()
            })
            .collect();
        let by_id: HashMap<i64, usize> = [(1, 0), (2, 1), (-1, 0)].into();
        // -1 would find a row if it were not left out; 9 is not in the library
        let found = library_songs(&[2, -1, 9, 1], &by_id, &tracks);
        assert_eq!(found.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn the_import_says_how_many_were_missing() {
        assert_eq!(
            summary("Mix", 12, 1),
            "Added the playlist Mix with 12 songs. 1 song missing from your library."
        );
        assert_eq!(summary("Mix", 1, 0), "Added the playlist Mix with 1 song.");
        assert_eq!(
            summary("Mix", 0, 3),
            "None of the 3 songs in Mix are in your library."
        );
    }
}
