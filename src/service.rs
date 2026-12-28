use notify::{EventKind, RecursiveMode, Watcher};
use skratch::{
    library::Library,
    model::{MetadataEdit, Track},
};
use std::{
    any::Any,
    cell::Cell,
    collections::HashMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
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
    let mut artwork_dates = HashMap::new();
    for t in tracks {
        (
            t.id,
            &t.path,
            (&t.title, &t.artist, &t.album, &t.album_artist, &t.genre),
            (t.year, t.track_number, t.disc_number, t.duration.to_bits()),
            (&t.artwork, t.plays, t.last_played, t.rating),
            // a new cover is written over the old file, so its date is what tells them apart
            t.artwork.as_ref().and_then(|path| {
                *artwork_dates
                    .entry(path)
                    .or_insert_with(|| path.metadata().and_then(|meta| meta.modified()).ok())
            }),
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
    /// Moves these tracks' files to the system trash.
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

const DEBOUNCE: Duration = Duration::from_millis(700);
const PERIODIC: Duration = Duration::from_secs(30);

struct ScanSchedule {
    periodic: Instant,
    debounce: Option<Instant>,
}

impl ScanSchedule {
    fn new(now: Instant) -> Self {
        Self {
            periodic: now + PERIODIC,
            debounce: None,
        }
    }

    fn changed(&mut self, now: Instant) {
        self.debounce = Some(now + DEBOUNCE);
    }

    fn next(&self, change_pending: bool) -> Instant {
        if change_pending {
            return self.periodic;
        }
        self.debounce
            .map_or(self.periodic, |at| at.min(self.periodic))
    }

    fn due(&mut self, now: Instant, change_pending: bool) -> bool {
        let debounced = !change_pending && self.debounce.is_some_and(|at| at <= now);
        if debounced {
            self.debounce = None;
        }
        // Reconnect offline/removable sources and recover missed watch events.
        let periodic = self.periodic <= now;
        if periodic {
            self.periodic = now + PERIODIC;
        }
        debounced || periodic
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirectoryIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl DirectoryIdentity {
    fn read(path: &Path) -> std::io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        })
    }
}

fn reconcile_watches(
    watcher: &mut impl Watcher,
    watched: &mut HashMap<PathBuf, Option<DirectoryIdentity>>,
    sources: &[PathBuf],
    report: impl Fn(&Path, &dyn std::fmt::Display),
) {
    let live: HashMap<_, _> = sources
        .iter()
        .filter_map(|path| match DirectoryIdentity::read(path) {
            Ok(identity) => Some((path.as_path(), identity)),
            Err(error) => {
                report(path, &error);
                None
            }
        })
        .collect();

    let mut removed = Vec::new();
    watched.retain(|path, identity| {
        let keep = identity.is_some() && live.get(path.as_path()) == identity.as_ref();
        if !keep {
            let _ = watcher.unwatch(path);
            removed.push(path.clone());
        }
        keep
    });

    for path in sources {
        let Some(&identity) = live.get(path.as_path()) else {
            continue;
        };
        // Recursive watches may share backend registrations when sources overlap.
        // Restore coverage after removing an overlapping registration.
        if watched.contains_key(path)
            && !removed
                .iter()
                .any(|old| old.starts_with(path) || path.starts_with(old))
        {
            continue;
        }
        let registered = match watcher.watch(path, RecursiveMode::Recursive) {
            Ok(()) => Some(identity),
            Err(error) => {
                report(path, &error);
                None
            }
        };
        watched.insert(path.clone(), registered);
    }
}

enum Work {
    Command(Command),
    FolderChanged,
    WatchError(notify::Error),
    Shutdown,
}

pub struct Commands(Sender<Work>);

impl Commands {
    pub fn send(&self, command: Command) -> std::io::Result<()> {
        self.0
            .send(Work::Command(command))
            .map_err(|_| std::io::ErrorKind::BrokenPipe.into())
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        // The watcher also has a sender, so disconnect alone cannot stop the worker.
        let _ = self.0.send(Work::Shutdown);
    }
}

pub struct Events {
    rx: Receiver<Event>,
    snapshot_generation: Cell<u64>,
}

impl Events {
    pub fn try_recv(&self) -> Result<Event, mpsc::TryRecvError> {
        let event = self.rx.try_recv()?;
        if matches!(event, Event::Snapshot(..)) {
            self.snapshot_generation
                .set(self.snapshot_generation.get().wrapping_add(1));
        }
        Ok(event)
    }

    /// Changes when the window takes a new snapshot, including a same-size replacement.
    pub fn snapshot_generation(&self) -> u64 {
        self.snapshot_generation.get()
    }
}

pub struct Service {
    pub commands: Commands,
    pub events: Events,
}

impl Service {
    pub fn start(data_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (commands, rx) = mpsc::channel();
        let watch_tx = commands.clone();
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
                            // One pending message is enough, even during a long scan.
                            if !changed.swap(true, Ordering::Relaxed) {
                                let _ = watch_tx.send(Work::FolderChanged);
                            }
                        }
                        Err(e) => {
                            let _ = watch_tx.send(Work::WatchError(e));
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
            let mut watched = HashMap::new();
            let mut rescan = true;
            let mut force = false;
            let mut schedule = ScanSchedule::new(Instant::now());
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
                rescan |= schedule.due(Instant::now(), dirty.load(Ordering::Relaxed));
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
                                reconcile_watches(watcher, &mut watched, &sources, |source, e| {
                                    send(Event::Message(format!(
                                        "Cannot watch {}: {e}. Refresh is available.",
                                        source.display()
                                    )));
                                });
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
                let wait = schedule
                    .next(dirty.load(Ordering::Relaxed))
                    .saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(Work::Command(command)) => {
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
                                    "Removed {} from the library; the files are untouched.",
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
                                    format!("Moved {} to the trash.", plural(gone, "file"));
                                for line in failed.iter().take(3) {
                                    message.push_str(&format!("\nCould not move {line}"));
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
                    Ok(Work::FolderChanged) => {
                        dirty.store(false, Ordering::Relaxed);
                        schedule.changed(Instant::now());
                    }
                    Ok(Work::WatchError(error)) => {
                        for (path, identity) in &mut watched {
                            if error.paths.is_empty()
                                || error.paths.iter().any(|p| p.starts_with(path))
                            {
                                *identity = None;
                            }
                        }
                        send(Event::Message(format!("Folder watcher: {error}")));
                    }
                    Ok(Work::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        });
        Self {
            commands: Commands(commands),
            events: Events {
                rx: events,
                snapshot_generation: Cell::new(0),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    #[derive(Default)]
    struct RecordingWatcher {
        registered: Vec<PathBuf>,
        stopped: Vec<PathBuf>,
        fail_next: bool,
    }

    impl Watcher for RecordingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            Ok(Self::default())
        }

        fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            assert_eq!(mode, RecursiveMode::Recursive);
            self.registered.push(path.to_owned());
            if std::mem::take(&mut self.fail_next) {
                return Err(notify::Error::watch_not_found());
            }
            Ok(())
        }

        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            self.stopped.push(path.to_owned());
            Ok(())
        }

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    #[test]
    fn watches_are_kept_for_live_sources_and_retried_after_failure_or_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let stable = temp.path().join("stable");
        let changing = temp.path().join("changing");
        for path in [&stable, &changing] {
            fs::create_dir(path).unwrap();
        }
        let sources = [changing.clone(), stable.clone()];
        let mut watcher = RecordingWatcher {
            fail_next: true,
            ..Default::default()
        };
        let mut watched = HashMap::new();
        let report = |_: &Path, _: &dyn std::fmt::Display| {};
        reconcile_watches(&mut watcher, &mut watched, &sources, report);
        assert_eq!(watcher.registered, sources);
        assert!(watched[&changing].is_none());

        watcher.registered.clear();
        reconcile_watches(&mut watcher, &mut watched, &sources, report);
        assert_eq!(
            watcher.registered.as_slice(),
            std::slice::from_ref(&changing)
        );
        assert_eq!(watcher.stopped.as_slice(), std::slice::from_ref(&changing));
        assert!(watched[&changing].is_some());

        watcher.registered.clear();
        watcher.stopped.clear();
        reconcile_watches(&mut watcher, &mut watched, &sources, report);
        assert!(watcher.registered.is_empty() && watcher.stopped.is_empty());

        #[cfg(unix)]
        {
            fs::rename(&changing, temp.path().join("old")).unwrap();
            fs::create_dir(&changing).unwrap();
            reconcile_watches(&mut watcher, &mut watched, &sources, report);
            assert_eq!(
                watcher.registered.as_slice(),
                std::slice::from_ref(&changing)
            );
            assert_eq!(watcher.stopped.as_slice(), std::slice::from_ref(&changing));
        }

        watcher.registered.clear();
        watcher.stopped.clear();
        fs::remove_dir(&changing).unwrap();
        fs::write(&changing, b"not a directory").unwrap();
        reconcile_watches(&mut watcher, &mut watched, &sources, report);
        assert!(watcher.registered.is_empty());
        assert_eq!(watcher.stopped.as_slice(), std::slice::from_ref(&changing));

        watcher.stopped.clear();
        reconcile_watches(&mut watcher, &mut watched, &[], report);
        assert!(watcher.registered.is_empty());
        assert_eq!(watcher.stopped, [stable]);
        assert!(watched.is_empty());
    }

    #[test]
    fn scans_wait_for_the_next_deadline_and_new_events_extend_the_debounce() {
        let now = Instant::now();
        let mut scans = ScanSchedule::new(now);
        assert_eq!(scans.next(false), now + PERIODIC);
        scans.changed(now);
        assert_eq!(scans.next(false), now + DEBOUNCE);
        assert!(!scans.due(now + DEBOUNCE, true), "a change is queued");
        let changed = now + DEBOUNCE;
        scans.changed(changed);
        let debounced = changed + DEBOUNCE;
        assert_eq!(scans.next(false), debounced);
        assert!(!scans.due(changed, false));
        assert!(scans.due(debounced, false));
        assert_eq!(scans.next(false), now + PERIODIC);
        assert!(scans.due(now + PERIODIC, false));
        assert_eq!(scans.next(false), now + PERIODIC * 2);
    }

    #[test]
    fn taking_a_snapshot_updates_the_generation_even_when_track_count_stays_the_same() {
        let (tx, rx) = mpsc::channel();
        let events = Events {
            rx,
            snapshot_generation: Cell::new(0),
        };
        for id in 1..=2 {
            tx.send(Event::Busy(true)).unwrap();
            tx.send(Event::Snapshot(
                Vec::new(),
                vec![Track {
                    id,
                    ..Track::default()
                }],
            ))
            .unwrap();
            assert!(matches!(events.try_recv(), Ok(Event::Busy(true))));
            assert_eq!(events.snapshot_generation(), id as u64 - 1);
            assert!(matches!(events.try_recv(), Ok(Event::Snapshot(..))));
            assert_eq!(events.snapshot_generation(), id as u64);
        }
    }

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
                .rx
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
