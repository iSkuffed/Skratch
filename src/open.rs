//! Songs that come from outside the library: the command line, "Open with", a drop on the
//! window, the desktop's own open request. Each arrives as text (a path or a `file://` link) and
//! goes through `plan`. A second launch hands its paths to the copy already running on the same
//! data folder and exits.
//!
//! The hand-over is a lock file plus an inbox folder in the data folder. The operating system
//! drops the lock when its copy ends, however it ends, so a crash leaves nothing stale behind.
use crate::{
    library::{self, is_audio_file},
    model::Track,
};
use notify::{EventKind, RecursiveMode, Watcher};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, SystemTime},
};

/// A hand-over older than this was left by a copy that crashed before it could read it.
const STALE: Duration = Duration::from_secs(60);
/// Check for a hand-over even if folder notifications are unavailable or missed.
const INBOX_RECHECK: Duration = Duration::from_secs(5);

/// This copy's place in the data folder: the lock (when it is the copy that listens) and the inbox.
pub struct Inbox {
    dir: PathBuf,
    lock: Option<File>,
    busy: bool,
}

impl Inbox {
    /// Takes the lock on `data_dir`, unless another copy holds it.
    pub fn claim(data_dir: &Path) -> Self {
        let dir = data_dir.join("inbox");
        let lock = File::create(data_dir.join("open.lock")).ok();
        let (lock, busy) = match lock.map(|file| (file.try_lock(), file)) {
            Some((Ok(()), file)) => (Some(file), false),
            Some((Err(fs::TryLockError::WouldBlock), _)) => (None, true),
            // no lock to be had here (an odd file system): carry on alone
            _ => (None, false),
        };
        if lock.is_some() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let old = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_none_or(|age| age > STALE);
                if old {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Self { dir, lock, busy }
    }

    /// Another copy listens on this data folder, so what `send` writes goes to it.
    pub fn handed_over(&self) -> bool {
        self.busy
    }

    /// Leaves `args` for the copy that listens. Relative paths are made absolute here, against this
    /// process's folder, because the listener's is not the sender's.
    pub fn send(&self, args: &[String]) -> io::Result<()> {
        let cwd = std::env::current_dir()?;
        let list: Vec<String> = args.iter().map(|arg| resolve(arg, &cwd)).collect();
        fs::create_dir_all(&self.dir)?;
        let name = format!(
            "{:020}-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            std::process::id()
        );
        // written under another name first, so a reader never sees half of it
        let part = self.dir.join(format!(".{name}"));
        fs::write(&part, serde_json::to_vec(&list)?)?;
        fs::rename(part, self.dir.join(format!("{name}.json")))
    }

    /// Everything sent so far, oldest first. Taken out of the inbox as it is read.
    pub fn take(&self) -> Vec<String> {
        take(&self.dir)
    }

    /// Takes hand-overs as the inbox changes and calls `wake` after delivering them.
    /// `None` unless this copy holds the lock: only that copy may read it.
    pub fn watch(&self, wake: Arc<dyn Fn() + Send + Sync>) -> Option<mpsc::Receiver<Vec<String>>> {
        self.lock.as_ref()?;
        let (tx, rx) = mpsc::channel();
        let dir = self.dir.clone();
        std::thread::Builder::new()
            .name("open-inbox".into())
            .spawn(move || {
                let (notify_tx, notify_rx) = mpsc::sync_channel(1);
                let _watcher = fs::create_dir_all(&dir).ok().and_then(|()| {
                    let changed = notify_tx.clone();
                    let mut watcher = notify::recommended_watcher(move |event| {
                        signal_inbox_change(&changed, event);
                    })
                    .ok()?;
                    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
                    Some(watcher)
                });
                // Keep notify_tx alive so the same timed wait works without a watcher.
                loop {
                    let args = take(&dir);
                    if !args.is_empty() {
                        if tx.send(args).is_err() {
                            return;
                        }
                        wake();
                    }
                    let _ = notify_rx.recv_timeout(INBOX_RECHECK);
                }
            })
            .ok()?;
        Some(rx)
    }
}

fn signal_inbox_change(tx: &mpsc::SyncSender<()>, event: notify::Result<notify::Event>) {
    // Listing and reading the inbox can themselves generate Access events.
    if !matches!(event, Ok(event) if matches!(event.kind, EventKind::Access(_))) {
        let _ = tx.try_send(());
    }
}

fn take(dir: &Path) -> Vec<String> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    let mut all = Vec::new();
    for file in files {
        let list = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok());
        let _ = fs::remove_file(&file);
        all.extend(list.into_iter().flatten());
    }
    all
}

/// The file a path or a `file://` link names. Anything else (a web link, say) is refused.
pub fn parse(arg: &str, cwd: &Path) -> Result<PathBuf, String> {
    if arg.is_empty() {
        return Err("An empty name cannot be opened".into());
    }
    // a one-letter "scheme" is a Windows drive, and "Live: Song.mp3" may be a file right here
    match url::Url::parse(arg) {
        Ok(url) if url.scheme().len() > 1 && !cwd.join(arg).exists() => match url.to_file_path() {
            Ok(path) if url.scheme() == "file" => Ok(path),
            _ => Err(format!("Only files on this computer can be opened: {arg}")),
        },
        _ => Ok(cwd.join(arg)),
    }
}

/// `arg` as an absolute path, or unchanged when it is not one (the receiver says why).
fn resolve(arg: &str, cwd: &Path) -> String {
    parse(arg, cwd).map_or_else(
        |_| arg.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// What to do with what was opened.
#[derive(Debug, Default)]
pub struct Plan {
    /// Songs to play, in the order given.
    pub songs: Vec<PathBuf>,
    /// Folders, which are asked about.
    pub folders: Vec<PathBuf>,
    /// One line for each thing that could not be opened.
    pub problems: Vec<String>,
}

pub fn plan(args: &[String]) -> Plan {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut plan = Plan::default();
    for arg in args {
        let path = match parse(arg, &cwd) {
            Ok(path) => path,
            Err(problem) => {
                plan.problems.push(problem);
                continue;
            }
        };
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let (list, wanted) = match fs::metadata(&path) {
            Err(_) => {
                plan.problems.push(format!("{name} was not found"));
                continue;
            }
            Ok(meta) if meta.is_dir() => (&mut plan.folders, true),
            Ok(_) => (&mut plan.songs, is_audio_file(&path)),
        };
        if !wanted {
            plan.problems
                .push(format!("{name} is not a song Skratch can play"));
        } else if !list.contains(&path) {
            list.push(path);
        }
    }
    plan
}

/// The songs in `folder` and everything under it, by name.
pub fn songs_in(folder: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(folder)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file() && is_audio_file(entry.path()))
        .map(walkdir::DirEntry::into_path)
        .collect()
}

/// A song ready to be queued.
pub enum Song {
    /// One the library already has, by id.
    Library(i64),
    /// One it does not have, read for playing only.
    Loose(Box<Track>),
}

/// Reads the songs that are not in the library (`None`), which can take a while for a folder.
pub fn load(items: Vec<(PathBuf, Option<i64>)>, art_dir: &Path) -> Vec<Song> {
    items
        .into_iter()
        .map(|(path, id)| match id {
            Some(id) => Song::Library(id),
            None => Song::Loose(Box::new(library::read_loose(&path, art_dir))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wav(path: &Path) {
        let data = vec![0u8; 16_000];
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for field in [16u32, 0x0001_0001, 8_000, 16_000, 0x0010_0002] {
            wav.extend_from_slice(&field.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        fs::write(path, wav).unwrap();
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A path as it is handed over: absolute, which on Windows adds the drive.
    fn full(path: &str) -> String {
        let cwd = std::env::current_dir().unwrap();
        cwd.join(path).to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn paths_and_links_become_files_and_other_links_are_refused() {
        let cwd = Path::new("/home/me");
        let parse = |arg| parse(arg, cwd);
        assert_eq!(parse("/m/a b.mp3"), Ok("/m/a b.mp3".into()));
        assert_eq!(parse("songs/a.mp3"), Ok("/home/me/songs/a.mp3".into()));
        assert_eq!(parse("file:///m/a%20b%23.mp3"), Ok("/m/a b#.mp3".into()));
        assert_eq!(parse("file://localhost/m/a.mp3"), Ok("/m/a.mp3".into()));
        assert!(parse("file://nas/m/a.mp3").is_err());
        assert!(parse("https://example.com/a.mp3").is_err());
        assert!(parse("http://localhost/a.mp3").is_err());
        assert!(parse("").is_err());
        assert_eq!(resolve("songs/a.mp3", cwd), "/home/me/songs/a.mp3");
        assert_eq!(resolve("file:///m/a%20b.mp3", cwd), "/m/a b.mp3");
        assert_eq!(resolve("https://x.org/a", cwd), "https://x.org/a");
    }

    #[test]
    fn the_plan_sorts_songs_folders_and_problems() {
        let temp = tempfile::tempdir().unwrap();
        let (song, folder, text) = (
            temp.path().join("a.wav"),
            temp.path().join("album"),
            temp.path().join("notes.txt"),
        );
        write_wav(&song);
        fs::create_dir(&folder).unwrap();
        fs::write(&text, "x").unwrap();
        let of = |p: &Path| p.to_str().unwrap().to_owned();
        let plan = plan(&[
            of(&song),
            of(&song),
            of(&folder),
            of(&text),
            of(&temp.path().join("gone.mp3")),
            "https://example.com/a.mp3".into(),
        ]);
        assert_eq!(plan.songs, [song]);
        assert_eq!(plan.folders, [folder]);
        assert_eq!(plan.problems.len(), 3);
        assert!(plan.problems[0].contains("notes.txt is not a song"));
        assert!(plan.problems[1].contains("gone.mp3 was not found"));
    }

    #[test]
    fn a_folder_gives_its_songs_by_name() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("sub")).unwrap();
        for name in ["b.wav", "sub/a.wav", "c.txt"] {
            write_wav(&temp.path().join(name));
        }
        let names: Vec<_> = songs_in(temp.path())
            .iter()
            .map(|p| p.strip_prefix(temp.path()).unwrap().to_owned())
            .collect();
        assert_eq!(names, [PathBuf::from("b.wav"), PathBuf::from("sub/a.wav")]);
    }

    #[test]
    fn a_second_launch_hands_over_to_the_copy_on_the_same_data_folder_only() {
        let temp = tempfile::tempdir().unwrap();
        let (one, other) = (temp.path().join("one"), temp.path().join("other"));
        fs::create_dir_all(&one).unwrap();
        fs::create_dir_all(&other).unwrap();
        let first = Inbox::claim(&one);
        assert!(!first.handed_over() && first.lock.is_some());
        // same data folder: the lock is taken, so this one only sends
        let second = Inbox::claim(&one);
        assert!(second.handed_over() && second.watch(Arc::new(|| {})).is_none());
        second.send(&args(&["/m/a.mp3", "rel/b.mp3"])).unwrap();
        second.send(&args(&["/m/c.mp3"])).unwrap();
        // another data folder is its own copy and shares nothing
        let alone = Inbox::claim(&other);
        assert!(!alone.handed_over());
        alone.send(&args(&["/m/elsewhere.mp3"])).unwrap();
        assert_eq!(
            first.take(),
            ["/m/a.mp3", "rel/b.mp3", "/m/c.mp3"].map(full)
        );
        assert!(first.take().is_empty());
        assert_eq!(alone.take(), [full("/m/elsewhere.mp3")]);
        // the copy that ended gives the lock up
        drop(first);
        assert!(!Inbox::claim(&one).handed_over());
    }

    #[test]
    fn a_lock_file_left_by_a_crash_does_not_block_and_old_hand_overs_are_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let inbox = temp.path().join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        // what a crashed copy leaves: the lock file, a hand-over nobody read, a half-written one
        fs::write(temp.path().join("open.lock"), "4242").unwrap();
        let old = inbox.join("00000000000000000001-4242.json");
        fs::write(&old, r#"["/m/old.mp3"]"#).unwrap();
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        fs::write(inbox.join(".99999999999999999999-1"), "[").unwrap();
        let fresh = inbox.join("99999999999999999999-1.json");
        fs::write(&fresh, r#"["/m/new.mp3"]"#).unwrap();
        let claimed = Inbox::claim(temp.path());
        assert!(!claimed.handed_over() && claimed.lock.is_some());
        assert!(!old.exists());
        assert_eq!(claimed.take(), ["/m/new.mp3"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn listing_the_inbox_generates_access_without_waking_the_listener() {
        use notify::event::AccessKind;

        let temp = tempfile::tempdir().unwrap();
        let (raw_tx, raw_rx) = mpsc::channel();
        let (wake_tx, wake_rx) = mpsc::sync_channel(1);
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = &event {
                    let _ = raw_tx.send(event.kind);
                }
                signal_inbox_change(&wake_tx, event);
            })
            .unwrap();
        watcher
            .watch(temp.path(), RecursiveMode::NonRecursive)
            .unwrap();

        assert!(take(temp.path()).is_empty());
        assert!(matches!(
            raw_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            EventKind::Access(AccessKind::Open(_))
        ));
        assert_eq!(
            wake_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert_eq!(INBOX_RECHECK, Duration::from_secs(5));

        fs::write(temp.path().join("new.json"), b"[]").unwrap();
        wake_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn the_listener_gets_what_is_sent() {
        let temp = tempfile::tempdir().unwrap();
        let first = Inbox::claim(temp.path());
        let rx = first.watch(Arc::new(|| {})).unwrap();
        Inbox::claim(temp.path())
            .send(&args(&["/m/a.mp3"]))
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            [full("/m/a.mp3")]
        );
    }

    #[test]
    fn reading_loose_songs_leaves_the_library_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let (data, music, outside) = (
            temp.path().join("data"),
            temp.path().join("music"),
            temp.path().join("outside"),
        );
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(&outside).unwrap();
        write_wav(&music.join("in.wav"));
        write_wav(&outside.join("loose.wav"));
        let mut library = library::Library::open(&data).unwrap();
        library.add_source(&music).unwrap();
        library.scan(false).unwrap();
        let everything = |dir: &Path| -> Vec<(PathBuf, Vec<u8>)> {
            let mut files: Vec<_> = walkdir::WalkDir::new(dir)
                .into_iter()
                .flatten()
                .filter(|e| e.file_type().is_file())
                .map(|e| (e.path().to_owned(), fs::read(e.path()).unwrap()))
                .collect();
            files.sort();
            files
        };
        let count = library.tracks().unwrap().len();
        let before = everything(&data);
        let songs = load(
            vec![
                (outside.join("loose.wav"), None),
                (music.join("in.wav"), Some(1)),
            ],
            &temp.path().join("art"),
        );
        let Song::Loose(track) = &songs[0] else {
            panic!("a song outside the library is read loose")
        };
        assert_eq!(
            (track.title.as_str(), track.id, track.plays),
            ("loose", 0, 0)
        );
        assert!(matches!(songs[1], Song::Library(1)));
        assert_eq!(library.tracks().unwrap().len(), count);
        assert!(everything(&data) == before, "the data folder changed");
    }
}
