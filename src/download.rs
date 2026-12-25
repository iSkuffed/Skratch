use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};
use tempfile::{Builder, NamedTempFile, TempDir};
use url::Url;

mod spotify;
pub use spotify::{is_link as is_spotify_link, is_track as is_spotify_track};

const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_LOG_LINE_BYTES: usize = 8 * 1024;
const LOG_CHANNEL_CAPACITY: usize = 128;
const MAX_ERROR_BYTES: usize = 2 * 1024;
const FINISHED_MARKER: &str = "__SKRATCH_FINISHED__";
/// Printed before each item of a playlist that is about to be fetched.
const ITEM_MARKER: &str = "__SKRATCH_ITEM__";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadFormat {
    /// "Best" was the source's own codec (often Opus in WebM); settings that saved it get MP3.
    #[default]
    #[serde(alias = "Best")]
    Mp3,
    /// The picture too: best video and audio merged into one MP4.
    Video,
}

/// How sharp a video download may be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoQuality {
    P720,
    #[default]
    P1080,
    Best,
}

impl VideoQuality {
    pub const ALL: [Self; 3] = [Self::P720, Self::P1080, Self::Best];

    pub fn title(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::Best => "Best available",
        }
    }

    /// yt-dlp's format sort: closest to the height without going over, then H.264 + AAC, which
    /// every machine decodes cheaply.
    fn sort(self) -> &'static str {
        match self {
            Self::P720 => "res:720,vcodec:h264,acodec:m4a",
            Self::P1080 => "res:1080,vcodec:h264,acodec:m4a",
            Self::Best => "res,vcodec:h264,acodec:m4a",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub destination: PathBuf,
    pub format: DownloadFormat,
    /// Only used for `DownloadFormat::Video`.
    pub quality: VideoQuality,
    /// The link is a playlist: every item is fetched, each one landing in the folder as it
    /// finishes. Off, only the first item (or the one video) is.
    pub playlist: bool,
    /// Playlist runs: items whose id is in here are left out (the ids are file names without the
    /// extension, so the songs already in the library). `None` fetches every item.
    pub skip: Option<HashSet<String>>,
    /// Puts the song's own title and artist in place of the video's, like
    /// "Artist - Song (Official Video)" by the channel (see `clean_title`).
    pub clean_titles: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadEvent {
    Log(String),
    Finished(PathBuf),
    /// Playlist runs: item `index` of `total` is being fetched.
    Item {
        index: u32,
        total: u32,
    },
    /// Playlist runs: item `index` of `total` is in the folder.
    Track {
        path: PathBuf,
        index: u32,
        total: u32,
    },
    /// Playlist runs: over, with `saved` items in the folder (some may have been unavailable).
    PlaylistDone {
        /// Items that reached the folder in this run.
        saved: usize,
        /// Items the playlist has.
        total: usize,
        /// Items left out because they were already in the library.
        skipped: usize,
        title: String,
        /// Every item of the playlist in order, as file names without the extension.
        ids: Vec<String>,
    },
    Failed(String),
    Cancelled,
}

pub struct Downloader {
    pub events: Receiver<DownloadEvent>,
    sender: SyncSender<DownloadEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    worker: Option<JoinHandle<()>>,
    control: Arc<JobControl>,
    running: Arc<AtomicBool>,
    program: PathBuf,
    ffmpeg_dir: Option<PathBuf>,
    /// spotDL and the ffmpeg it should use, for Spotify links.
    spotdl: Option<(PathBuf, PathBuf)>,
}

#[derive(Clone)]
struct EventSink {
    sender: SyncSender<DownloadEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl EventSink {
    fn log(&self, message: String) {
        if self.sender.try_send(DownloadEvent::Log(message)).is_ok() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.wake)()));
        }
    }

    fn send(&self, event: DownloadEvent) {
        if self.sender.send(event).is_ok() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.wake)()));
        }
    }
}

impl Downloader {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_program(wake, PathBuf::from("yt-dlp"))
    }

    fn with_program(wake: Arc<dyn Fn() + Send + Sync>, program: PathBuf) -> Self {
        let (sender, events) = mpsc::sync_channel(LOG_CHANNEL_CAPACITY);
        Self {
            events,
            sender,
            wake,
            worker: None,
            control: Arc::new(JobControl::default()),
            running: Arc::new(AtomicBool::new(false)),
            program,
            ffmpeg_dir: None,
            spotdl: None,
        }
    }

    /// Where spotDL and ffmpeg are; without them a Spotify link cannot be downloaded.
    pub fn set_spotdl(&mut self, tools: Option<(PathBuf, PathBuf)>) {
        self.spotdl = tools;
    }

    /// Which yt-dlp to run, and where to find ffmpeg when it is not on PATH.
    pub fn set_tools(&mut self, program: PathBuf, ffmpeg_dir: Option<PathBuf>) {
        self.program = program;
        self.ffmpeg_dir = ffmpeg_dir;
    }

    pub fn start(&mut self, request: DownloadRequest) -> Result<()> {
        ensure!(!self.is_running(), "a download is already running");
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }

        let (url, destination) = validate_request(&request)?;
        let spotdl = if spotify::is_link(url.as_str()) {
            Some(
                self.spotdl
                    .clone()
                    .context("Spotify links need spotDL, which is not set up")?,
            )
        } else {
            None
        };
        let stage = Builder::new()
            .prefix(".skratch-download-")
            .tempdir_in(&destination)
            .context("create temporary download directory")?;
        let control = Arc::new(JobControl::default());
        self.control = Arc::clone(&control);
        self.running.store(true, Ordering::Release);

        let events = EventSink {
            sender: self.sender.clone(),
            wake: Arc::clone(&self.wake),
        };
        let running = Arc::clone(&self.running);
        let program = self.program.clone();
        let ffmpeg_dir = self.ffmpeg_dir.clone();
        let worker = thread::Builder::new()
            .name("skratch-download".to_owned())
            .spawn(move || {
                let _running = RunningGuard(running);
                let result = match spotdl {
                    Some(tools) => spotify::run(
                        tools,
                        request,
                        url,
                        destination,
                        stage,
                        control.clone(),
                        events.clone(),
                    ),
                    None => run_download(
                        (program, ffmpeg_dir),
                        request,
                        url,
                        destination,
                        stage,
                        control.clone(),
                        events.clone(),
                    ),
                };
                let event = match result {
                    Ok(event) => event,
                    Err(_error) if control.is_cancelled() => DownloadEvent::Cancelled,
                    Err(error) => {
                        DownloadEvent::Failed(bounded_text(format!("{error:#}"), MAX_ERROR_BYTES))
                    }
                };
                events.send(event);
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                self.running.store(false, Ordering::Release);
                return Err(error).context("start download worker");
            }
        };
        self.worker = Some(worker);
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.control.cancel();
    }
}

impl Drop for Downloader {
    fn drop(&mut self) {
        let (_sender, replacement) = mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.events, replacement));
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Default)]
struct JobControl {
    state: Mutex<ControlState>,
}

#[derive(Default)]
struct ControlState {
    process_group: Option<i32>,
    cancelled: bool,
    committing: bool,
}

impl JobControl {
    fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.committing {
            return;
        }
        state.cancelled = true;
        if let Some(process_group) = state.process_group {
            kill_process_group(process_group);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancelled
    }

    fn set_process_group(&self, process_group: i32) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.process_group = Some(process_group);
        if state.cancelled {
            kill_process_group(process_group);
        }
    }

    fn clear_process_group(&self) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .process_group = None;
    }

    fn begin_commit(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.cancelled {
            return false;
        }
        state.committing = true;
        true
    }
}

/// A web address that can be handed to yt-dlp.
pub fn check_url(text: &str) -> Result<Url> {
    ensure!(!text.is_empty(), "URL is required");
    ensure!(text.len() <= MAX_URL_BYTES, "URL is too long");
    ensure!(
        !text.chars().any(char::is_control) && !text.chars().any(char::is_whitespace),
        "URL must not contain whitespace or control characters"
    );
    let url = Url::parse(text).context("invalid URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "URL must use HTTP or HTTPS and include a host"
    );
    let authority = text
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
        .unwrap_or_default();
    ensure!(
        !authority.is_empty() && !authority.contains('\\'),
        "URL must include an explicit host after http:// or https://"
    );
    ensure!(
        !authority.contains('@') && url.username().is_empty() && url.password().is_none(),
        "URL credentials are not allowed"
    );
    Ok(url)
}

fn validate_request(request: &DownloadRequest) -> Result<(Url, PathBuf)> {
    let url = check_url(&request.url)?;
    ensure!(
        request.destination.is_absolute(),
        "destination must be an absolute existing directory"
    );
    let destination = fs::canonicalize(&request.destination)
        .with_context(|| format!("resolve destination {}", request.destination.display()))?;
    ensure!(
        destination.is_dir(),
        "destination must be an existing directory"
    );
    ensure!(
        destination.to_str().is_some(),
        "destination path must be valid UTF-8"
    );
    Ok((url, destination))
}

fn run_download(
    (program, ffmpeg_dir): (PathBuf, Option<PathBuf>),
    request: DownloadRequest,
    url: Url,
    destination: PathBuf,
    stage: TempDir,
    control: Arc<JobControl>,
    events: EventSink,
) -> Result<DownloadEvent> {
    if control.is_cancelled() {
        bail!("download cancelled");
    }
    let stage_path =
        fs::canonicalize(stage.path()).context("resolve temporary download directory")?;
    let plan = if request.playlist {
        events.log("Reading the playlist...".into());
        let plan = plan_playlist(&program, &url, request.skip.as_ref(), &control)?;
        if plan.wanted == 0 {
            return Ok(plan.done(0));
        }
        Some(plan)
    } else {
        None
    };
    // playlist items are published by the reader as they finish
    let live = request.playlist.then(|| {
        Arc::new(Live {
            stage: stage_path.clone(),
            destination: destination.clone(),
            control: Arc::clone(&control),
            events: events.clone(),
            clean: request.clean_titles,
        })
    });
    let mut args = command_args(
        &request,
        &url,
        &stage_path,
        plan.as_ref().and_then(|plan| plan.items.as_deref()),
    );
    if let Some(dir) = ffmpeg_dir {
        // before the `--` that ends the options
        let end = args.len() - 2;
        args.splice(end..end, ["--ffmpeg-location".into(), dir.into_os_string()]);
    }
    let mut command = Command::new(&program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut command);

    let mut child = command
        .spawn()
        .with_context(|| format!("start {}", program.display()))?;
    let pid = i32::try_from(child.id()).context("yt-dlp process id is out of range")?;
    control.set_process_group(pid);
    if control.is_cancelled() {
        control.cancel();
    }

    let marker = Arc::new(Mutex::new(MarkerState::default()));
    if let Some(plan) = &plan {
        let mut state = marker.lock().unwrap_or_else(|error| error.into_inner());
        (state.total, state.title) = (plan.wanted as u32, plan.title.clone());
    }
    let stdout = child.stdout.take().context("capture yt-dlp output")?;
    let stderr = child.stderr.take().context("capture yt-dlp errors")?;
    let stdout_reader = match spawn_reader(stdout, Arc::clone(&marker), events.clone(), live) {
        Ok(reader) => reader,
        Err(error) => {
            control.cancel();
            let _ = child.wait();
            control.clear_process_group();
            return Err(error).context("read yt-dlp output");
        }
    };
    let stderr_reader = match spawn_reader(stderr, Arc::clone(&marker), events.clone(), None) {
        Ok(reader) => reader,
        Err(error) => {
            control.cancel();
            let _ = child.wait();
            control.clear_process_group();
            let _ = stdout_reader.join();
            return Err(error).context("read yt-dlp output");
        }
    };

    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => {
            control.cancel();
            control.clear_process_group();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(error).context("wait for yt-dlp");
        }
    };
    control.clear_process_group();
    stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("yt-dlp output reader stopped unexpectedly"))??;
    stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("yt-dlp error reader stopped unexpectedly"))??;

    if control.is_cancelled() {
        bail!("download cancelled");
    }
    if let Some(plan) = plan {
        // yt-dlp exits non-zero when any item was unavailable; the ones that came are kept
        let saved = marker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .saved;
        // with some items skipped, getting nothing new is a result (the rest may be unavailable)
        ensure!(
            saved > 0 || plan.wanted < plan.ids.len(),
            "yt-dlp did not download any item of the playlist ({status})"
        );
        return Ok(plan.done(saved));
    }
    ensure!(status.success(), "yt-dlp exited with {status}");

    let marker = marker.lock().unwrap_or_else(|error| error.into_inner());
    ensure!(!marker.invalid, "yt-dlp returned an invalid output path");
    ensure!(
        marker.count == 1,
        "yt-dlp did not produce exactly one audio file"
    );
    let output = marker
        .path
        .as_ref()
        .context("yt-dlp did not report its output file")?;
    let output = staged_output(output, &stage_path)?;
    let file_name = output
        .file_name()
        .context("download output has no filename")?;
    if request.clean_titles {
        clean_title(&output, marker.info.as_ref(), &events);
    }
    ensure!(control.begin_commit(), "download cancelled");
    publish(&output, &destination, file_name).map(DownloadEvent::Finished)
}

/// What a playlist link holds, and which of it is to be fetched.
struct Plan {
    /// Every item, in order.
    ids: Vec<String>,
    title: String,
    /// How many of them are not skipped.
    wanted: usize,
    /// `--playlist-items` for the ones that are, or `None` when that is all of them.
    items: Option<String>,
}

impl Plan {
    fn done(self, saved: usize) -> DownloadEvent {
        DownloadEvent::PlaylistDone {
            saved,
            total: self.ids.len(),
            skipped: self.ids.len() - self.wanted,
            title: self.title,
            ids: self.ids,
        }
    }
}

/// Lists the playlist without fetching anything and works out which items are new.
fn plan_playlist(
    program: &Path,
    url: &Url,
    skip: Option<&HashSet<String>>,
    control: &JobControl,
) -> Result<Plan> {
    let mut command = Command::new(program);
    command
        .args([
            "--no-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--flat-playlist",
            "--yes-playlist",
            "--socket-timeout",
            "20",
            "--retries",
            "3",
            "--extractor-retries",
            "3",
            "--print",
            "%(playlist_index)s|%(id)s|%(playlist_title)s",
            "--",
        ])
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut command);
    let child = command
        .spawn()
        .with_context(|| format!("start {}", program.display()))?;
    control.set_process_group(i32::try_from(child.id()).context("yt-dlp process id")?);
    let output = child.wait_with_output();
    control.clear_process_group();
    if control.is_cancelled() {
        bail!("download cancelled");
    }
    let output = output.context("read the playlist")?;
    if !output.status.success() {
        let errors = String::from_utf8_lossy(&output.stderr);
        let last = errors.lines().rev().find(|l| !l.trim().is_empty());
        bail!(
            "yt-dlp could not read the playlist: {}",
            bounded_text(last.unwrap_or("no reason given").to_owned(), 500)
        );
    }
    let mut entries: Vec<(u32, String)> = Vec::new();
    let mut title = String::new();
    for (n, line) in String::from_utf8_lossy(&output.stdout).lines().enumerate() {
        let mut parts = line.splitn(3, '|');
        let index = parts.next().and_then(|p| p.parse().ok());
        let id = parts.next().unwrap_or_default().trim();
        if id.is_empty() || id == "NA" {
            continue;
        }
        if title.is_empty() {
            title = parts
                .next()
                .filter(|t| *t != "NA")
                .unwrap_or_default()
                .to_owned();
        }
        // file names carry at most 80 characters of the id
        entries.push((index.unwrap_or(n as u32 + 1), id.chars().take(80).collect()));
    }
    ensure!(!entries.is_empty(), "the link has no items to download");
    let new: Vec<u32> = entries
        .iter()
        .filter(|(_, id)| !skip.is_some_and(|skip| skip.contains(id)))
        .map(|(index, _)| *index)
        .collect();
    let items = (new.len() < entries.len()).then(|| ranges(&new));
    Ok(Plan {
        wanted: new.len(),
        ids: entries.into_iter().map(|(_, id)| id).collect(),
        title,
        items,
    })
}

/// `[1, 2, 3, 6, 8, 9]` as `1-3,6,8-9`, which is how yt-dlp is told which items to fetch.
fn ranges(numbers: &[u32]) -> String {
    let mut out = Vec::new();
    let mut at = 0;
    while at < numbers.len() {
        let mut end = at;
        while end + 1 < numbers.len() && numbers[end + 1] == numbers[end] + 1 {
            end += 1;
        }
        out.push(if end > at {
            format!("{}-{}", numbers[at], numbers[end])
        } else {
            numbers[at].to_string()
        });
        at = end + 1;
    }
    out.join(",")
}

/// What a finished download has to be before it is moved into the library: a plain file made
/// inside the staging folder, of a kind the library plays. Returns its resolved path.
fn staged_output(output: &Path, stage: &Path) -> Result<PathBuf> {
    let metadata = fs::symlink_metadata(output).context("read completed download")?;
    ensure!(
        metadata.file_type().is_file(),
        "download output is not a regular file"
    );
    let output = fs::canonicalize(output).context("resolve completed download")?;
    ensure!(
        output.starts_with(stage),
        "download output escaped its temporary directory"
    );
    ensure!(
        playable_audio_path(&output),
        "download output format is not supported by the library"
    );
    ensure!(
        output.file_name().and_then(OsStr::to_str).is_some(),
        "download filename must be valid UTF-8"
    );
    Ok(output)
}

/// A playlist run: moves each finished item into the folder as it arrives.
struct Live {
    stage: PathBuf,
    destination: PathBuf,
    control: Arc<JobControl>,
    events: EventSink,
    clean: bool,
}

impl Live {
    fn finished(&self, marker: &Mutex<MarkerState>) {
        let (path, index, total, info) = {
            let mut state = marker.lock().unwrap_or_else(|error| error.into_inner());
            (
                state.path.clone(),
                state.item,
                state.total,
                state.info.take(),
            )
        };
        if self.control.is_cancelled() {
            return;
        }
        let moved = path
            .context("yt-dlp did not report its output file")
            .and_then(|path| staged_output(&path, &self.stage))
            .and_then(|output| {
                let name = output
                    .file_name()
                    .context("download output has no filename")?;
                // the name is the video's id, so a copy already there is this same item
                let target = self.destination.join(name);
                if target.exists() {
                    Ok(target)
                } else {
                    if self.clean {
                        clean_title(&output, info.as_ref(), &self.events);
                    }
                    publish(&output, &self.destination, name)
                }
            });
        match moved {
            Ok(path) => {
                let mut state = marker.lock().unwrap_or_else(|error| error.into_inner());
                state.saved += 1;
                drop(state);
                self.events
                    .send(DownloadEvent::Track { path, index, total });
            }
            Err(error) => self.events.log(format!("Skipped item {index}: {error:#}")),
        }
    }
}

fn command_args(
    request: &DownloadRequest,
    url: &Url,
    stage: &Path,
    items: Option<&str>,
) -> Vec<OsString> {
    let mut args = vec![
        "--no-config".into(),
        "--no-plugin-dirs".into(),
        "--no-cache-dir".into(),
        "--socket-timeout".into(),
        "20".into(),
        "--retries".into(),
        "3".into(),
        "--fragment-retries".into(),
        "3".into(),
        "--extractor-retries".into(),
        "3".into(),
        "--file-access-retries".into(),
        "3".into(),
        "--newline".into(),
        "--no-colors".into(),
        "--progress".into(),
    ];
    if request.playlist {
        args.extend([
            "--yes-playlist".into(),
            "--print".into(),
            // yt-dlp takes a template without a %(field)s for the name of a field, so it has one
            format!("before_dl:{ITEM_MARKER}%(id)s").into(),
        ]);
        if let Some(items) = items {
            args.extend(["--playlist-items".into(), items.into()]);
        }
    } else {
        args.extend([
            "--no-playlist".into(),
            "--playlist-items".into(),
            "1".into(),
        ]);
    }
    if request.format == DownloadFormat::Video {
        args.extend([
            "--format".into(),
            "bv*+ba/b".into(),
            "--format-sort".into(),
            request.quality.sort().into(),
            "--merge-output-format".into(),
            "mp4".into(),
            // a site that offers one finished WebM stream is not merged, so make it MP4 too
            "--remux-video".into(),
            "mp4".into(),
        ]);
    } else {
        args.extend([
            "--format".into(),
            "bestaudio/best".into(),
            "--extract-audio".into(),
            "--audio-format".into(),
            "mp3".into(),
            "--audio-quality".into(),
            "0".into(),
        ]);
    }
    args.extend([
        "--embed-metadata".into(),
        "--embed-thumbnail".into(),
        "--convert-thumbnails".into(),
        "jpg".into(),
        "--paths".into(),
        stage.as_os_str().to_owned(),
        "--output".into(),
        "%(id).80s.%(ext)s".into(),
        "--print".into(),
        // the path, then what the site knows of the song for `clean_title`
        format!("after_move:{FINISHED_MARKER}%(filepath)j %(.{{track,artist,title,uploader}})j")
            .into(),
        "--no-simulate".into(),
        "--".into(),
        url.as_str().into(),
    ]);
    args
}

fn spawn_reader<R: Read + Send + 'static>(
    stream: R,
    marker: Arc<Mutex<MarkerState>>,
    events: EventSink,
    live: Option<Arc<Live>>,
) -> io::Result<JoinHandle<io::Result<()>>> {
    thread::Builder::new().spawn(move || {
        let mut reader = BufReader::new(stream);
        while let Some(bytes) = read_bounded_line(&mut reader)? {
            let line = bounded_line(&bytes);
            if line.starts_with(FINISHED_MARKER) {
                record_marker(&line, &marker);
                if let Some(live) = &live {
                    live.finished(&marker);
                }
            } else if line.starts_with(ITEM_MARKER) {
                if let Some((index, total)) = record_item(&line, &marker) {
                    events.send(DownloadEvent::Item { index, total });
                }
            } else {
                events.log(line.trim_end_matches('\r').to_owned());
            }
        }
        Ok(())
    })
}

fn read_bounded_line(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::with_capacity(MAX_LOG_LINE_BYTES);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        let end = available
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(available.len());
        let take = end.min(MAX_LOG_LINE_BYTES.saturating_sub(line.len()));
        line.extend_from_slice(&available[..take]);
        let has_newline = end < available.len();
        let consumed = if has_newline {
            end + 1
        } else {
            available.len()
        };
        reader.consume(consumed);
        if has_newline {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

fn bounded_line(bytes: &[u8]) -> String {
    let mut line = String::with_capacity(bytes.len());
    for character in String::from_utf8_lossy(bytes).chars() {
        if line.len() + character.len_utf8() > MAX_LOG_LINE_BYTES {
            break;
        }
        line.push(character);
    }
    line
}

#[derive(Default)]
struct MarkerState {
    count: usize,
    invalid: bool,
    path: Option<PathBuf>,
    /// Playlist runs: the item being fetched, the size and title of the list, and how many items
    /// have reached the folder.
    item: u32,
    total: u32,
    title: String,
    saved: usize,
    /// What the site said about the item that just finished.
    info: Option<Info>,
}

/// The fields of a finished item that `clean_title` looks at. Missing ones are left out.
#[derive(Debug, Default, Deserialize)]
struct Info {
    track: Option<String>,
    artist: Option<String>,
    title: Option<String>,
    uploader: Option<String>,
}

/// Cleans a fresh download's title and artist (`tagparse::clean_video_title`) before it is
/// published. A site that knows the song itself (YouTube Music data: a track name) already gave
/// the right tags through `--embed-metadata`, so then the file is left alone. A failure only
/// costs the cleanup, never the download.
fn clean_title(path: &Path, info: Option<&Info>, events: &EventSink) {
    let Some(info) = info else { return };
    if info
        .track
        .as_deref()
        .is_some_and(|track| !track.trim().is_empty())
    {
        return;
    }
    let Some(title) = info.title.as_deref() else {
        return;
    };
    // what --embed-metadata wrote as the artist
    let artist = info.artist.as_deref().or(info.uploader.as_deref());
    let Some(clean) = crate::tagparse::clean_video_title(title, artist.unwrap_or_default()) else {
        return;
    };
    let new_title = clean.title.unwrap_or_default();
    match crate::library::retitle(path, &new_title, clean.artist.as_deref()) {
        Ok(()) => events.log(format!("Title cleaned up: {new_title}")),
        Err(error) => events.log(format!("Could not clean up the title: {error:#}")),
    }
}

fn record_item(line: &str, marker: &Mutex<MarkerState>) -> Option<(u32, u32)> {
    line.strip_prefix(ITEM_MARKER)?;
    let mut marker = marker.lock().unwrap_or_else(|error| error.into_inner());
    marker.item += 1;
    Some((marker.item, marker.total))
}

fn record_marker(line: &str, marker: &Mutex<MarkerState>) {
    let mut marker = marker.lock().unwrap_or_else(|error| error.into_inner());
    marker.count = marker.count.saturating_add(1);
    let Some(json) = line.strip_prefix(FINISHED_MARKER) else {
        marker.invalid = true;
        return;
    };
    // the path, then (optionally) the item's fields, as two JSON values
    let mut values =
        serde_json::Deserializer::from_str(json.trim()).into_iter::<serde_json::Value>();
    match values.next() {
        Some(Ok(serde_json::Value::String(path))) if !path.is_empty() => {
            marker.path = Some(PathBuf::from(path));
        }
        _ => marker.invalid = true,
    }
    marker.info = values
        .next()
        .and_then(Result::ok)
        .and_then(|value| serde_json::from_value(value).ok());
}

fn publish(source: &Path, destination: &Path, file_name: &OsStr) -> Result<PathBuf> {
    let target = destination.join(file_name);
    match fs::hard_link(source, &target) {
        Ok(()) => Ok(target),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            bail!(
                "destination already contains {}",
                file_name.to_string_lossy()
            )
        }
        Err(_) => {
            let mut temporary = NamedTempFile::new_in(
                source
                    .parent()
                    .context("download has no staging directory")?,
            )
            .context("create temporary publish file")?;
            io::copy(
                &mut fs::File::open(source).context("open completed download")?,
                &mut temporary,
            )
            .context("copy completed download")?;
            temporary
                .as_file()
                .sync_all()
                .context("flush completed download")?;
            match temporary.persist_noclobber(&target) {
                Ok(_) => Ok(target),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    bail!(
                        "destination already contains {}",
                        file_name.to_string_lossy()
                    )
                }
                Err(error) => Err(error.error).context("publish completed download"),
            }
        }
    }
}

fn playable_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp3"
                    | "flac"
                    | "wav"
                    | "ogg"
                    | "opus"
                    | "m4a"
                    | "mp4"
                    | "m4v"
                    | "mov"
                    | "mkv"
                    | "webm"
                    | "aac"
                    | "aiff"
                    | "aif"
                    | "wma"
                    | "ape"
                    | "wv"
            )
        })
}

fn bounded_text(mut text: String, max_bytes: usize) -> String {
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_process_group(command: &mut Command) {
    crate::tools::hide_window(command);
}

#[cfg(unix)]
fn kill_process_group(process_group: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    // The child is its process-group leader; killing the group also stops ffmpeg children.
    let _ = unsafe { kill(-process_group, SIGKILL) };
}

#[cfg(not(unix))]
fn kill_process_group(process_id: i32) {
    // /T also stops the ffmpeg that yt-dlp started
    let mut command = Command::new("taskkill");
    crate::tools::hide_window(&mut command);
    let _ = command
        .args(["/PID", &process_id.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(all(test, unix))] // the fakes are shell scripts
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    fn fake_program(body: &str) -> (TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("fake-yt-dlp");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        (dir, path)
    }

    fn output_script(extra: &str) -> String {
        format!(
            r#"
for arg do printf 'ARG=%s\n' "$arg"; done
stage=''
while [ "$#" -gt 0 ]; do
  if [ "$1" = '--paths' ]; then stage="$2"; shift 2; else shift; fi
done
{extra}
printf 'fake audio bytes' > "$stage/fake.mp3"
printf '__SKRATCH_FINISHED__"%s"\n' "$stage/fake.mp3"
"#
        )
    }

    /// A yt-dlp that lists a three-item playlist (a, b, c) and, asked to download, makes the
    /// files named in `made` and then fails like yt-dlp does when an item was unavailable.
    fn playlist_script(made: &str) -> String {
        format!(
            r#"
case " $* " in *' --flat-playlist '*)
  printf '1|a|Road trip\n2|b|Road trip\n3|c|Road trip\n'; exit 0;;
esac
stage=''
for arg do printf 'ARG=%s\n' "$arg"; done
while [ "$#" -gt 0 ]; do
  if [ "$1" = '--paths' ]; then stage="$2"; shift 2; else shift; fi
done
for n in {made}; do
  printf '__SKRATCH_ITEM__\n'
  printf 'bytes' > "$stage/$n.mp3"
  printf '__SKRATCH_FINISHED__"%s"\n' "$stage/$n.mp3"
done
printf 'ERROR: [youtube] gone: Video unavailable\n' >&2
exit 1
"#
        )
    }

    fn request(destination: &Path, url: &str) -> DownloadRequest {
        DownloadRequest {
            url: url.to_owned(),
            destination: destination.to_owned(),
            format: DownloadFormat::Mp3,
            quality: Default::default(),
            playlist: false,
            skip: None,
            clean_titles: false,
        }
    }

    fn terminal(downloader: &Downloader, timeout: Duration) -> DownloadEvent {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match downloader.events.recv_timeout(remaining).unwrap() {
                event @ DownloadEvent::Finished(_)
                | event @ DownloadEvent::PlaylistDone { .. }
                | event @ DownloadEvent::Failed(_)
                | event @ DownloadEvent::Cancelled => return event,
                DownloadEvent::Log(_)
                | DownloadEvent::Item { .. }
                | DownloadEvent::Track { .. } => {}
            }
        }
    }

    /// The download's staging folder, once the worker has made it.
    fn stage_dir(destination: &Path) -> Option<PathBuf> {
        fs::read_dir(destination)
            .ok()?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .find(|path| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.starts_with(".skratch-download-"))
            })
    }

    fn wait_for_pid_file(destination: &Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // the worker makes the folder a moment after it starts
            if let Some(stage) = stage_dir(destination)
                && let Ok(pid) = fs::read_to_string(stage.join("child.pid"))
                && let Ok(pid) = pid.trim().parse()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "fake child did not start");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn process_running(pid: u32) -> bool {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some((_, fields)) = stat.rsplit_once(") ") else {
            return false;
        };
        !fields.starts_with(['Z', 'X'])
    }

    fn wait_for_process_exit(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while process_running(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!process_running(pid), "fake ffmpeg child is still running");
    }

    #[test]
    fn video_downloads_merge_into_an_mp4_at_the_chosen_height() {
        let mut video = request(Path::new("/tmp"), "https://example.test/watch?v=one");
        video.format = DownloadFormat::Video;
        video.quality = VideoQuality::P720;
        let url = Url::parse(&video.url).unwrap();
        let args: Vec<String> = command_args(&video, &url, Path::new("/tmp/stage"), None)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let after = |flag: &str| {
            let at = args.iter().position(|arg| arg == flag).unwrap();
            args[at + 1].clone()
        };
        assert_eq!(after("--merge-output-format"), "mp4");
        assert_eq!(after("--remux-video"), "mp4");
        assert!(after("--format-sort").starts_with("res:720"));
        assert!(!args.iter().any(|arg| arg == "--extract-audio"));
    }

    #[test]
    fn command_is_argument_based_and_uses_bounded_single_item_options() {
        let request = request(Path::new("/tmp"), "https://example.test/watch?v=one");
        let url = Url::parse(&request.url).unwrap();
        let args = command_args(
            &request,
            &url,
            Path::new("/tmp/.skratch-download-stage"),
            None,
        );
        let args = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>();
        for option in [
            "--no-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-playlist",
            "--playlist-items",
            "--socket-timeout",
            "--retries",
            "--fragment-retries",
            "--extractor-retries",
            "--file-access-retries",
            "--progress",
            "--embed-metadata",
            "--embed-thumbnail",
            "--no-simulate",
        ] {
            assert!(args.iter().any(|arg| arg == option), "missing {option}");
        }
        assert_eq!(args.last().unwrap(), "https://example.test/watch?v=one");
        assert_eq!(args[args.len() - 2], "--");
        assert!(args.contains(&"%(id).80s.%(ext)s".into()));
        assert!(
            args.iter()
                .any(|arg| arg.starts_with("after_move:__SKRATCH_FINISHED__"))
        );
    }

    #[test]
    fn the_finished_line_carries_the_path_and_the_song_fields() {
        let marker = Mutex::new(MarkerState::default());
        record_marker(
            r#"__SKRATCH_FINISHED__"/stage/a.mp3" {"title": "A - B", "uploader": "C"}"#,
            &marker,
        );
        let state = marker.lock().unwrap();
        assert!(!state.invalid);
        assert_eq!(state.path.as_deref(), Some(Path::new("/stage/a.mp3")));
        let info = state.info.as_ref().unwrap();
        assert_eq!(info.title.as_deref(), Some("A - B"));
        assert!(info.track.is_none());
        drop(state);
        // an older line with the path alone still works
        record_marker(r#"__SKRATCH_FINISHED__"/stage/b.mp3""#, &marker);
        assert!(marker.lock().unwrap().info.is_none());
    }

    #[test]
    fn validation_rejects_bad_urls_and_destinations_before_creating_a_stage() {
        let temp = tempdir().unwrap();
        let valid = temp.path().join("music");
        fs::create_dir(&valid).unwrap();
        for url in [
            "file:///tmp/song.mp3",
            "https:///missing-host",
            "https://user:pass@example.test/audio",
            "https://@example.test/audio",
            "https://example.test/audio\nhttps://other.test/audio",
            "https://example.test/audio with spaces",
        ] {
            assert!(
                validate_request(&request(&valid, url)).is_err(),
                "accepted {url:?}"
            );
        }
        assert!(
            validate_request(&request(
                &temp.path().join("missing"),
                "https://example.test/a"
            ))
            .is_err()
        );
        assert!(
            validate_request(&request(Path::new("relative"), "https://example.test/a")).is_err()
        );
        assert_eq!(fs::read_dir(&valid).unwrap().count(), 0);
    }

    #[test]
    fn a_playlist_run_keeps_every_item_that_came_and_tolerates_the_missing_one() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        // item two is already in the folder, item three is unavailable
        fs::write(destination.join("b.mp3"), b"already here").unwrap();
        let (fake_dir, program) = fake_program(&playlist_script("a b"));
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        let mut playlist = request(&destination, "https://example.test/playlist?list=x");
        playlist.playlist = true;
        downloader.start(playlist).unwrap();
        let mut tracks = Vec::new();
        let done = loop {
            match downloader
                .events
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
            {
                DownloadEvent::Track { path, index, total } => tracks.push((path, index, total)),
                DownloadEvent::Log(_) | DownloadEvent::Item { .. } => {}
                other => break other,
            }
        };
        assert_eq!(
            done,
            DownloadEvent::PlaylistDone {
                saved: 2,
                total: 3,
                skipped: 0,
                title: "Road trip".into(),
                ids: vec!["a".into(), "b".into(), "c".into()],
            }
        );
        let names: Vec<_> = tracks
            .iter()
            .map(|(path, index, total)| {
                (
                    path.file_name().unwrap().to_str().unwrap().to_owned(),
                    *index,
                    *total,
                )
            })
            .collect();
        assert_eq!(names, [("a.mp3".into(), 1, 3), ("b.mp3".into(), 2, 3)]);
        assert_eq!(fs::read(destination.join("a.mp3")).unwrap(), b"bytes");
        assert_eq!(
            fs::read(destination.join("b.mp3")).unwrap(),
            b"already here"
        );
        let _ = fake_dir;
    }

    #[test]
    fn skipping_known_items_fetches_only_the_new_ones_and_still_lists_them_all() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let (fake_dir, program) = fake_program(&playlist_script("a c"));
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        let mut playlist = request(&destination, "https://example.test/playlist?list=x");
        playlist.playlist = true;
        playlist.skip = Some(["b".to_owned()].into());
        downloader.start(playlist).unwrap();
        let (mut asked, mut tracks) = (false, Vec::new());
        let done = loop {
            match downloader
                .events
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
            {
                DownloadEvent::Log(line) => asked |= line == "ARG=1,3",
                DownloadEvent::Track { index, total, .. } => tracks.push((index, total)),
                DownloadEvent::Item { .. } => {}
                other => break other,
            }
        };
        assert!(asked, "yt-dlp was not told to fetch items 1 and 3 only");
        assert_eq!(tracks, [(1, 2), (2, 2)]);
        assert_eq!(
            done,
            DownloadEvent::PlaylistDone {
                saved: 2,
                total: 3,
                skipped: 1,
                title: "Road trip".into(),
                ids: vec!["a".into(), "b".into(), "c".into()],
            }
        );
        let _ = fake_dir;
    }

    #[test]
    fn a_playlist_with_nothing_new_downloads_nothing_and_is_not_an_error() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        // a download would fail this fake, so it must not be asked for one
        let (fake_dir, program) = fake_program(&playlist_script(""));
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        let mut playlist = request(&destination, "https://example.test/playlist?list=x");
        playlist.playlist = true;
        playlist.skip = Some(["a", "b", "c"].map(String::from).into());
        downloader.start(playlist).unwrap();
        match terminal(&downloader, Duration::from_secs(5)) {
            DownloadEvent::PlaylistDone { saved, skipped, .. } => {
                assert_eq!((saved, skipped), (0, 3))
            }
            other => panic!("unexpected terminal event: {other:?}"),
        }
        let _ = fake_dir;
    }

    #[test]
    fn item_numbers_are_written_as_ranges() {
        assert_eq!(ranges(&[1, 2, 3, 6, 8, 9]), "1-3,6,8-9");
        assert_eq!(ranges(&[4]), "4");
    }

    #[test]
    fn a_playlist_run_asks_for_the_whole_list_and_a_single_run_for_one_item() {
        let url = Url::parse("https://example.test/playlist?list=x").unwrap();
        let mut asked = request(Path::new("/tmp"), url.as_str());
        let args = |r: &DownloadRequest| -> Vec<String> {
            command_args(r, &url, Path::new("/tmp/stage"), None)
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let single = args(&asked);
        assert!(single.contains(&"--no-playlist".to_owned()));
        asked.playlist = true;
        let whole = args(&asked);
        assert!(whole.contains(&"--yes-playlist".to_owned()));
        assert!(
            whole
                .iter()
                .any(|a| a.starts_with("before_dl:") && a.contains("%("))
        );
        assert!(
            !whole
                .iter()
                .any(|a| a == "--no-playlist" || a == "--playlist-items")
        );
    }

    #[test]
    fn successful_fake_download_keeps_url_as_one_argument_and_publishes_once() {
        let destination_root = tempdir().unwrap();
        let destination = destination_root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let url = "https://example.test/watch?v=$(touch%20SHOULD_NOT_EXIST);x=1";
        let (fake_dir, program) = fake_program(&output_script(""));
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader.start(request(&destination, url)).unwrap();
        let final_path = match terminal(&downloader, Duration::from_secs(5)) {
            DownloadEvent::Finished(path) => path,
            other => panic!("unexpected terminal event: {other:?}"),
        };
        assert!(final_path.is_absolute());
        assert_eq!(fs::read(&final_path).unwrap(), b"fake audio bytes");
        assert!(!destination_root.path().join("SHOULD_NOT_EXIST").exists());
        assert!(fs::read_dir(&destination).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".skratch-download-")
        }));
        let _ = fake_dir;
    }

    #[test]
    fn a_video_title_is_cleaned_before_the_file_is_published() {
        use lofty::{file::TaggedFileExt, tag::Accessor};
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        // a tiny silent WAV: 44-byte header and 100 mono 16-bit samples
        let source = root.path().join("source.wav");
        let mut wav = Vec::new();
        for part in [
            &b"RIFF"[..],
            &(36u32 + 200).to_le_bytes(),
            b"WAVEfmt ",
            &16u32.to_le_bytes(),
            &1u16.to_le_bytes(),
            &1u16.to_le_bytes(),
            &8000u32.to_le_bytes(),
            &16000u32.to_le_bytes(),
            &2u16.to_le_bytes(),
            &16u16.to_le_bytes(),
            b"data",
            &200u32.to_le_bytes(),
            &[0; 200],
        ] {
            wav.extend_from_slice(part);
        }
        fs::write(&source, wav).unwrap();
        let script = format!(
            r#"
stage=''
while [ "$#" -gt 0 ]; do
  if [ "$1" = '--paths' ]; then stage="$2"; shift 2; else shift; fi
done
cp '{}' "$stage/song.wav"
printf '__SKRATCH_FINISHED__"%s" {{"title": "Lil Yachty - Strike (Holster) (Official Music Video)", "uploader": "Lyrical Lemonade"}}\n' "$stage/song.wav"
"#,
            source.display()
        );
        let (fake_dir, program) = fake_program(&script);
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        let mut asked = request(&destination, "https://example.test/watch?v=one");
        asked.clean_titles = true;
        downloader.start(asked).unwrap();
        let path = match terminal(&downloader, Duration::from_secs(5)) {
            DownloadEvent::Finished(path) => path,
            other => panic!("unexpected terminal event: {other:?}"),
        };
        let file = lofty::read_from_path(&path).unwrap();
        let tag = file.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some("Strike (Holster)"));
        assert_eq!(tag.artist().as_deref(), Some("Lil Yachty"));
        let _ = fake_dir;
    }

    #[test]
    fn failures_and_existing_names_leave_user_bytes_unchanged() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("fake.mp3"), b"keep me").unwrap();
        let (fake_dir, program) = fake_program(&output_script(""));
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader
            .start(request(&destination, "https://example.test/audio"))
            .unwrap();
        match terminal(&downloader, Duration::from_secs(5)) {
            DownloadEvent::Failed(message) => assert!(message.contains("already contains")),
            other => panic!("unexpected terminal event: {other:?}"),
        }
        assert_eq!(fs::read(destination.join("fake.mp3")).unwrap(), b"keep me");
        assert!(!stage_dir_if_any(&destination));
        let _ = fake_dir;
    }

    fn stage_dir_if_any(destination: &Path) -> bool {
        fs::read_dir(destination).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".skratch-download-")
        })
    }

    #[test]
    fn tool_failure_is_reported_and_cleans_the_staging_directory() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let (fake_dir, program) = fake_program("echo tool-failure >&2\nexit 7");
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader
            .start(request(&destination, "https://example.test/audio"))
            .unwrap();
        match terminal(&downloader, Duration::from_secs(5)) {
            DownloadEvent::Failed(message) => assert!(message.contains("exited with")),
            other => panic!("unexpected terminal event: {other:?}"),
        }
        assert!(!stage_dir_if_any(&destination));
        let _ = fake_dir;
    }

    #[test]
    fn log_lines_and_queued_progress_events_are_bounded() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let script = output_script(
            "i=0; while [ $i -lt 400 ]; do printf '%012000d\\n' 0; i=$((i + 1)); done",
        );
        let (fake_dir, program) = fake_program(&script);
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader
            .start(request(&destination, "https://example.test/audio"))
            .unwrap();
        let final_path = match terminal(&downloader, Duration::from_secs(10)) {
            DownloadEvent::Finished(path) => path,
            other => panic!("unexpected terminal event: {other:?}"),
        };
        let mut count = 1;
        while let Ok(event) = downloader.events.try_recv() {
            if let DownloadEvent::Log(line) = event {
                assert!(line.len() <= MAX_LOG_LINE_BYTES);
            }
            count += 1;
        }
        assert!(count <= LOG_CHANNEL_CAPACITY + 1);
        assert!(final_path.exists());
        let _ = fake_dir;
    }

    #[test]
    fn a_second_job_is_rejected_and_cancel_kills_the_child_process_group() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let (fake_dir, program) = fake_program(
            "stage=''; while [ \"$#\" -gt 0 ]; do if [ \"$1\" = '--paths' ]; then stage=\"$2\"; shift 2; else shift; fi; done\nsleep 30 &\necho $! > \"$stage/child.pid\"\nwait",
        );
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader
            .start(request(&destination, "https://example.test/audio"))
            .unwrap();
        let pid = wait_for_pid_file(&destination);
        assert!(downloader.is_running());
        assert!(
            downloader
                .start(request(&destination, "https://example.test/second"))
                .is_err()
        );
        downloader.cancel();
        assert_eq!(
            terminal(&downloader, Duration::from_secs(5)),
            DownloadEvent::Cancelled
        );
        wait_for_process_exit(pid);
        assert!(!stage_dir_if_any(&destination));
        let _ = fake_dir;
    }

    #[test]
    fn dropping_downloader_cancels_and_reaps_the_active_worker() {
        let root = tempdir().unwrap();
        let destination = root.path().join("music");
        fs::create_dir(&destination).unwrap();
        let (fake_dir, program) = fake_program(
            "stage=''; while [ \"$#\" -gt 0 ]; do if [ \"$1\" = '--paths' ]; then stage=\"$2\"; shift 2; else shift; fi; done\nsleep 30 &\necho $! > \"$stage/child.pid\"\nwait",
        );
        let mut downloader = Downloader::with_program(Arc::new(|| {}), program);
        downloader
            .start(request(&destination, "https://example.test/audio"))
            .unwrap();
        let pid = wait_for_pid_file(&destination);
        drop(downloader);
        wait_for_process_exit(pid);
        assert!(!stage_dir_if_any(&destination));
        let _ = fake_dir;
    }
}
