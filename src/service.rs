use notify::{EventKind, RecursiveMode, Watcher};
use skratch::{
    library::Library,
    model::{MetadataEdit, Track},
};
use std::{
    any::Any,
    hash::{DefaultHasher, Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

/// A fingerprint of a library snapshot, so a rescan that found nothing new is not sent to the
/// window again (a minimised window would otherwise let a full copy pile up every 30 seconds).
fn fingerprint(sources: &[PathBuf], tracks: &[Track]) -> u64 {
    let mut hasher = DefaultHasher::new();
    sources.hash(&mut hasher);
    for t in tracks {
        (
            t.id,
            &t.path,
            (&t.title, &t.artist, &t.album, &t.album_artist, &t.genre),
            (t.year, t.track_number, t.disc_number, t.duration.to_bits()),
            (&t.artwork, t.plays, t.last_played, t.rating),
            // a new cover is written over the old file, so its date is what tells them apart
            t.artwork
                .as_ref()
                .and_then(|path| path.metadata().and_then(|meta| meta.modified()).ok()),
            (t.suggest, t.suggest_at),
        )
            .hash(&mut hasher);
    }
    hasher.finish()
}

pub enum Command {
    Refresh,
    Rescan,
    Add(PathBuf),
    Remove(PathBuf),
    Edit(i64, MetadataEdit),
    /// Many edits followed by a single rescan, for batch tagging.
    EditMany(Vec<(i64, MetadataEdit)>),
    /// Cover image for these tracks; the flag also embeds it into the audio files.
    SetCover(Vec<i64>, Vec<u8>, bool),
    /// A track was played through (id, seconds since the Unix epoch).
    Played(i64, i64),
    /// Stars (0 clears) for these tracks.
    Rate(Vec<i64>, u8),
    /// What was decided about suggestions for these tracks (`model::SUGGEST_*`) and when.
    Suggested(Vec<i64>, u8, i64),
    /// Takes these tracks out of Skratch (the files stay on the disk).
    Exclude(Vec<i64>),
    /// Deletes these tracks' files from the disk, for good.
    Delete(Vec<i64>),
    /// Lets these excluded files back into Skratch.
    Include(Vec<PathBuf>),
    /// Takes the cover out of these tracks' files (undoing an applied suggestion).
    RemoveCover(Vec<i64>),
}

impl Command {
    /// What is left once the temporary tracks (negative ids, see `app::open`) are taken out, or
    /// `None` when nothing is: the library knows nothing of them.
    pub fn without_temporary(mut self) -> Option<Self> {
        fn keep(ids: &mut Vec<i64>) -> bool {
            ids.retain(|id| *id > 0);
            !ids.is_empty()
        }
        let some = match &mut self {
            Self::Edit(id, _) | Self::Played(id, _) => *id > 0,
            Self::EditMany(edits) => {
                edits.retain(|(id, _)| *id > 0);
                !edits.is_empty()
            }
            Self::SetCover(ids, ..)
            | Self::Rate(ids, _)
            | Self::Suggested(ids, ..)
            | Self::Exclude(ids)
            | Self::Delete(ids)
            | Self::RemoveCover(ids) => keep(ids),
            _ => true,
        };
        some.then_some(self)
    }
}

pub enum Event {
    Snapshot(Vec<PathBuf>, Vec<Track>),
    Busy(bool),
    Message(String),
    Edited(i64),
    EditFailed(i64, String),
    /// The files taken out of Skratch.
    Excluded(Vec<PathBuf>),
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn panicked(panic: Box<dyn Any + Send>) -> anyhow::Error {
    let text = panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    anyhow::anyhow!("internal error ({text}); this file was skipped")
}

pub struct Service {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

impl Service {
    pub fn start(data_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (commands, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(event);
                wake();
            };
            let mut library = match Library::open(&data_dir) {
                Ok(l) => l,
                Err(e) => {
                    send(Event::Message(format!("Cannot open library: {e:#}")));
                    return;
                }
            };
            let dirty = Arc::new(AtomicBool::new(false));
            let changed = dirty.clone();
            let ignored_dir = data_dir.clone();
            let (watch_tx, watch_rx) = mpsc::channel();
            let mut watcher =
                notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                    match result {
                        Ok(event)
                            if !matches!(event.kind, EventKind::Access(_))
                                && event
                                    .paths
                                    .iter()
                                    .any(|path| !path.starts_with(&ignored_dir)) =>
                        {
                            changed.store(true, Ordering::Relaxed);
                        }
                        Err(e) => {
                            let _ = watch_tx.send(e.to_string());
                        }
                        _ => {}
                    }
                })
                .map_err(|e| {
                    send(Event::Message(format!(
                        "Folder watching unavailable: {e}. Use Refresh."
                    )))
                })
                .ok();
            let mut watched: Vec<PathBuf> = Vec::new();
            let mut rescan = true;
            let mut force = false;
            let mut changed_at = None;
            let mut last_periodic = Instant::now();
            let mut last_sent = None;
            let mut send_snapshot = |sources: Vec<PathBuf>, tracks: Vec<Track>| {
                let print = fingerprint(&sources, &tracks);
                if last_sent != Some(print) {
                    last_sent = Some(print);
                    send(Event::Snapshot(sources, tracks));
                }
            };
            // Show the cached library immediately while the startup scan runs.
            if let (Ok(sources), Ok(tracks)) = (library.sources(), library.tracks()) {
                send_snapshot(sources, tracks);
            }
            if let Ok(list) = library.excluded() {
                send(Event::Excluded(list));
            }
            loop {
                if rescan {
                    send(Event::Busy(true));
                    match catch_unwind(AssertUnwindSafe(|| library.scan(force)))
                        .unwrap_or_else(|panic| Err(panicked(panic)))
                    {
                        Ok(report) => {
                            if !report.warnings.is_empty() {
                                send(Event::Message(report.warnings.join("\n")));
                            }
                        }
                        Err(e) => send(Event::Message(format!("Scan failed: {e:#}"))),
                    }
                    match (library.sources(), library.tracks()) {
                        (Ok(sources), Ok(tracks)) => {
                            if let Some(watcher) = watcher.as_mut() {
                                for old in &watched {
                                    let _ = watcher.unwatch(old);
                                }
                                watched.clear();
                                for source in &sources {
                                    match watcher.watch(source, RecursiveMode::Recursive) {
                                        Ok(()) => watched.push(source.clone()),
                                        Err(e) => send(Event::Message(format!(
                                            "Cannot watch {}: {e}. Refresh is available.",
                                            source.display()
                                        ))),
                                    }
                                }
                            }
                            send_snapshot(sources, tracks);
                        }
                        (Err(e), _) | (_, Err(e)) => {
                            send(Event::Message(format!("Cannot read library: {e:#}")))
                        }
                    }
                    send(Event::Busy(false));
                    rescan = false;
                    force = false;
                }
                while let Ok(e) = watch_rx.try_recv() {
                    send(Event::Message(format!("Folder watcher: {e}")));
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(command) => {
                        // Play counts and ratings change nothing on disk, so no rescan.
                        let quiet = matches!(
                            command,
                            Command::Played(..) | Command::Rate(..) | Command::Suggested(..)
                        );
                        // A panic inside a command (a tag or image library choking on one
                        // odd file) must not kill the worker for the rest of the session.
                        let result = catch_unwind(AssertUnwindSafe(|| match command {
                            Command::Refresh => {
                                force = true;
                                Ok(())
                            }
                            Command::Rescan => Ok(()),
                            Command::Played(id, when) => library.record_play(id, when),
                            Command::Rate(ids, stars) => library.rate(&ids, stars),
                            Command::Suggested(ids, state, when) => {
                                library.set_suggest(&ids, state, when)
                            }
                            Command::Exclude(ids) => {
                                library.exclude(&ids)?;
                                send(Event::Excluded(library.excluded()?));
                                send(Event::Message(format!(
                                    "Took {} out of Skratch; the files are untouched.",
                                    plural(ids.len(), "song")
                                )));
                                Ok(())
                            }
                            Command::Include(paths) => {
                                library.include_again(&paths)?;
                                send(Event::Excluded(library.excluded()?));
                                Ok(())
                            }
                            Command::Delete(ids) => {
                                let (gone, failed) = library.delete_files(&ids)?;
                                let mut message =
                                    format!("Deleted {} from the disk.", plural(gone, "file"));
                                for line in failed.iter().take(3) {
                                    message.push_str(&format!("\nCould not delete {line}"));
                                }
                                send(Event::Message(message));
                                Ok(())
                            }
                            Command::RemoveCover(ids) => {
                                for id in ids {
                                    library.remove_cover(id)?;
                                }
                                Ok(())
                            }
                            Command::Add(path) => library.add_source(&path),
                            Command::Remove(path) => library.remove_source(&path),
                            Command::Edit(id, edit) => {
                                match library.edit(id, &edit) {
                                    Ok(_) => send(Event::Edited(id)),
                                    Err(e) => send(Event::EditFailed(id, format!("{e:#}"))),
                                }
                                Ok(())
                            }
                            Command::EditMany(edits) => {
                                let total = edits.len();
                                let mut failed = Vec::new();
                                for (id, edit) in edits {
                                    if let Err(e) = library.edit(id, &edit) {
                                        failed.push(format!("{}: {e:#}", edit.filename));
                                    }
                                }
                                let mut message = format!(
                                    "Updated tags on {} of {total} tracks.",
                                    total - failed.len()
                                );
                                for line in failed.iter().take(3) {
                                    message.push_str(&format!("\nSkipped {line}"));
                                }
                                send(Event::Message(message));
                                Ok(())
                            }
                            Command::SetCover(ids, image, embed) => {
                                let total = ids.len();
                                let mut failed = Vec::new();
                                for id in ids {
                                    if let Err(e) = library.set_cover(id, &image, embed) {
                                        failed.push(format!("{e:#}"));
                                    }
                                }
                                let mut message = format!(
                                    "Cover set on {} of {total} tracks.",
                                    total - failed.len()
                                );
                                if let Some(first) = failed.first() {
                                    message.push_str(&format!("\nProblem: {first}"));
                                }
                                send(Event::Message(message));
                                Ok(())
                            }
                        }))
                        .unwrap_or_else(|panic| Err(panicked(panic)));
                        if let Err(e) = result {
                            send(Event::Message(format!("{e:#}")));
                        }
                        rescan = !quiet;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if dirty.swap(false, Ordering::Relaxed) {
                    changed_at = Some(Instant::now());
                }
                if changed_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(700)) {
                    changed_at = None;
                    rescan = true;
                }
                // Reconnect offline/removable sources and recover missed watch events.
                if last_periodic.elapsed() >= Duration::from_secs(30) {
                    rescan = true;
                    last_periodic = Instant::now();
                }
            }
        });
        Self { commands, events }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    fn wav(path: &std::path::Path) {
        let mut file = fs::File::create(path).unwrap();
        let pcm = [0_u8; 1600];
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36_u32 + pcm.len() as u32).to_le_bytes())
            .unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&8000_u32.to_le_bytes()).unwrap();
        file.write_all(&16000_u32.to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&(pcm.len() as u32).to_le_bytes()).unwrap();
        file.write_all(&pcm).unwrap();
    }

    #[test]
    fn commands_about_temporary_tracks_never_reach_the_library() {
        let edit = MetadataEdit::default();
        let temp_only = [
            Command::Edit(-1, edit.clone()),
            Command::EditMany(vec![(-1, edit.clone()), (-2, edit.clone())]),
            Command::SetCover(vec![-1], vec![1], true),
            Command::Played(-3, 5),
            Command::Rate(vec![-1, -2], 5),
            Command::Suggested(vec![-1], 2, 5),
            Command::Exclude(vec![-1]),
            Command::Delete(vec![-1]),
            Command::RemoveCover(vec![-1]),
        ];
        for command in temp_only {
            assert!(command.without_temporary().is_none());
        }
        // a mix keeps only the library's tracks
        let Some(Command::Delete(ids)) = Command::Delete(vec![-1, 7, -2, 8]).without_temporary()
        else {
            panic!("the library's tracks stay")
        };
        assert_eq!(ids, [7, 8]);
        let Some(Command::EditMany(edits)) =
            Command::EditMany(vec![(-1, edit.clone()), (4, edit)]).without_temporary()
        else {
            panic!("the library's tracks stay")
        };
        assert_eq!(edits.len(), 1);
        assert!(Command::Rescan.without_temporary().is_some());
    }

    #[test]
    fn a_cover_written_over_the_old_one_changes_the_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let art = dir.path().join("1.png");
        fs::write(&art, b"old").unwrap();
        let track = Track {
            id: 1,
            artwork: Some(art.clone()),
            ..Track::default()
        };
        let before = fingerprint(&[], std::slice::from_ref(&track));
        let file = fs::File::options().write(true).open(&art).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        assert_ne!(before, fingerprint(&[], &[track]));
    }

    fn wait_count(service: &Service, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "No snapshot with {count} tracks");
            match service
                .events
                .recv_timeout(remaining)
                .expect("library event")
            {
                Event::Snapshot(_, tracks) if tracks.len() == count => return,
                Event::Message(message) => eprintln!("library message: {message}"),
                _ => {}
            }
        }
    }

    #[test]
    fn folder_watcher_discovers_and_removes_files_without_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let music = temp.path().join("music");
        fs::create_dir(&music).unwrap();
        wav(&music.join("first.wav"));
        let service = Service::start(temp.path().join("data"), Arc::new(|| {}));
        wait_count(&service, 0);
        service.commands.send(Command::Add(music.clone())).unwrap();
        wait_count(&service, 1);
        wav(&music.join("second.wav"));
        wait_count(&service, 2);
        fs::remove_file(music.join("second.wav")).unwrap();
        wait_count(&service, 1);
    }
}
