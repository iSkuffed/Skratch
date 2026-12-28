//! Moving covers: a short piece of a video that runs over and over where a song's cover is. The
//! piece comes from a link (through yt-dlp) or a file; ffmpeg finds where the video repeats
//! itself, so the join can't be seen, and cuts it out. The square that is shown is chosen by the
//! user and kept beside the piece, not cut into it, so it can be changed later.
use crate::video::{self, VideoInfo};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tempfile::TempDir;

/// The file types the "Choose File" window offers.
pub const FILES: [&str; 6] = ["mp4", "webm", "mkv", "mov", "m4v", "gif"];
/// The longest piece, in seconds.
pub const MAX_LEN: f64 = 60.0;
pub const MIN_LEN: f64 = 1.0;
/// How long a piece that doesn't repeat by itself fades from its end into its start.
const JOIN: f64 = 0.7;
/// Only this much of a video is looked at and used.
const MAX_READ: f64 = 900.0;
/// Frames are compared at this size, in greys: small enough to be quick, and compression noise
/// averages out.
const SMALL: (usize, usize) = (32, 18);

/// The square part of the picture that is the cover.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Square {
    /// The top left corner, as shares of the picture's width and height.
    pub x: f32,
    pub y: f32,
    /// The side, as a share of the picture's shorter side.
    pub side: f32,
}

impl Square {
    /// The smallest side that can be picked.
    pub const MIN_SIDE: f32 = 0.15;

    /// The biggest square in the middle of a picture this size.
    pub fn middle(info: &VideoInfo) -> Self {
        let (w, h) = (info.width as f32, info.height as f32);
        let side = w.min(h);
        Self {
            x: (1.0 - side / w) / 2.0,
            y: (1.0 - side / h) / 2.0,
            side: 1.0,
        }
    }

    /// The square moved and shrunk as needed to lie inside a picture this size.
    pub fn inside(self, info: &VideoInfo) -> Self {
        let whole = |v: f32, or: f32| if v.is_finite() { v } else { or };
        let side = whole(self.side, 1.0).clamp(Self::MIN_SIDE, 1.0);
        let [_, _, w, h] = Self { side, ..self }.part(info);
        Self {
            x: whole(self.x, 0.0).clamp(0.0, (1.0 - w).max(0.0)),
            y: whole(self.y, 0.0).clamp(0.0, (1.0 - h).max(0.0)),
            side,
        }
    }

    /// Left, top, width and height as shares of the picture.
    pub fn part(&self, info: &VideoInfo) -> [f32; 4] {
        let (w, h) = (info.width as f32, info.height as f32);
        let side = self.side * w.min(h);
        [self.x, self.y, side / w, side / h]
    }
}

/// A song's moving cover: a file in the `moving` folder, and the square of it that is shown.
/// No file at all is a song left out of its album's cover.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moving {
    pub file: String,
    pub square: Square,
    /// Its first frame is the still cover too, wherever that shows. The song's own cover is
    /// left as it is and shows again once this is off.
    #[serde(default)]
    pub first_frame: bool,
}

impl Moving {
    /// Whether this is an animated cover (the effects of `motion` over the still one) rather than
    /// a video.
    pub fn is_recipe(&self) -> bool {
        self.file.ends_with(crate::motion::ENDING)
    }

    /// The name the first frame of this square of this piece is kept under, if it is to be the
    /// cover. Another square is another name, so nothing that keeps covers by path is stale.
    pub fn frame(&self) -> Option<String> {
        let stem = self
            .file
            .strip_suffix(".mp4")
            .filter(|_| self.first_frame)?;
        let Square { x, y, side } = self.square;
        let [x, y, side] = [x, y, side].map(f32::to_bits);
        Some(format!("{stem}-{x:08x}{y:08x}{side:08x}.png"))
    }
}

/// The moving cover of a whole album: every song in it, whenever it was added, that has none of
/// its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumMoving {
    /// The album and its artist, as `album_key` in the app gives them.
    pub key: (String, String),
    pub cover: Moving,
    /// The songs in it when the library was last listed, to know it again by when it is renamed.
    pub ids: Vec<i64>,
}

/// A piece of a video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clip {
    pub start: f64,
    pub len: f64,
    /// It ends exactly as it starts, so it needs no fade to run on from its end.
    pub exact: bool,
}

/// A video to take a moving cover from.
pub struct Source {
    pub file: PathBuf,
    pub info: VideoInfo,
    /// Seconds of it that can be used.
    pub duration: f64,
    /// The piece Skratch suggests.
    pub clip: Clip,
    /// Nothing in it moves: a still picture with sound, as many "official audio" videos are.
    pub still: bool,
    /// Where a downloaded video waits; deleted when this is dropped.
    _stage: Option<TempDir>,
}

pub fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("moving")
}

/// Downloads the picture of the video at `url` (no sound) and finds the piece to use.
/// `progress` is given how far the download is, from 0 to 1.
pub fn fetch(
    yt_dlp: &Path,
    url: &str,
    data_dir: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(f32) + Sync),
) -> Result<Source> {
    let url = crate::download::check_url(url)?;
    let dir = folder(data_dir);
    fs::create_dir_all(&dir).context("make the folder for moving covers")?;
    let stage = tempfile::Builder::new()
        .prefix(".fetch-")
        .tempdir_in(&dir)
        .context("make a folder for the download")?;
    // YouTube now and then refuses a download that works a moment later
    let mut tries = 0;
    let file = loop {
        tries += 1;
        match download(yt_dlp, &url, stage.path(), cancel, progress) {
            Err(error) if tries < 3 && error.to_string().contains("403") => {}
            done => break done?,
        }
    };
    let mut source = open(&file, cancel)?;
    source._stage = Some(stage);
    Ok(source)
}

fn download(
    yt_dlp: &Path,
    url: &url::Url,
    stage: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(f32) + Sync),
) -> Result<PathBuf> {
    let errors = stage.join("errors.txt");
    let mut command = Command::new(yt_dlp);
    command
        .args(["--no-config", "--no-plugin-dirs", "--no-cache-dir"])
        .args(["--socket-timeout", "20", "--retries", "3"])
        .args(["--newline", "--no-colors", "--progress", "--no-playlist"])
        .args(["--playlist-items", "1", "--max-filesize", "600M"])
        .args(["--match-filters", "!is_live"])
        .args(["--progress-template", "download:%(progress._percent_str)s"])
        // the picture alone where the site has it; H.264 because every ffmpeg reads it quickly
        .args(["--format", "bv*/b", "--format-sort", "res:1080,vcodec:h264"])
        .arg("--output")
        .arg(stage.join("video.%(ext)s"))
        .args(["--", url.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&errors).context("write into the download folder")?);
    crate::player::die_with_parent(&mut command);
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().context("start yt-dlp")?;
    let stdout = child.stdout.take();
    let ok = std::thread::scope(|scope| {
        if let Some(stdout) = stdout {
            scope.spawn(move || {
                // read to the end even if a line is odd, or yt-dlp would wait on a full pipe
                for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                    let line = String::from_utf8_lossy(&line);
                    if let Ok(percent) = line.trim().trim_end_matches('%').parse::<f32>() {
                        progress((percent / 100.0).clamp(0.0, 1.0));
                    }
                }
            });
        }
        finish(&mut child, cancel)
    })?;
    let file = fs::read_dir(stage)
        .context("read the download folder")?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_stem().is_some_and(|stem| stem == "video")
                && path.extension().is_some_and(|ext| ext != "part")
        });
    let Some(file) = file.filter(|_| ok) else {
        let said = fs::read_to_string(&errors).unwrap_or_default();
        let why = said
            .lines()
            .rev()
            .find_map(|line| line.strip_prefix("ERROR: "))
            .unwrap_or("there is no video at that link");
        bail!("{why}");
    };
    Ok(file)
}

/// Looks at a video or GIF and finds the piece to use.
pub fn open(file: &Path, cancel: &AtomicBool) -> Result<Source> {
    let info = video::probe(file).context("there is no moving picture in that file")?;
    let fps = info.fps.clamp(1.0, video::MAX_FPS);
    let frames = small_frames(file, &info, fps, cancel)?;
    let count = frames.len() / (SMALL.0 * SMALL.1);
    let duration = count as f64 / f64::from(fps);
    ensure!(duration >= MIN_LEN, "that video is shorter than a second");
    let (found, still) = find_loop(&frames, fps);
    let gif = file
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gif"));
    let clip = match found {
        Some((start, len)) => Clip {
            start: start as f64 / f64::from(fps),
            len: len as f64 / f64::from(fps),
            exact: true,
        },
        // a GIF is made to run over and over
        None if gif && duration <= MAX_LEN => Clip {
            start: 0.0,
            len: duration,
            exact: true,
        },
        None if duration <= 20.0 => Clip {
            start: 0.0,
            len: duration,
            exact: false,
        },
        None => Clip {
            start: duration * 0.3,
            len: 10.0,
            exact: false,
        },
    };
    Ok(Source {
        file: file.to_owned(),
        info,
        duration,
        clip,
        still,
        _stage: None,
    })
}

/// Cuts `clip` out of the source into the `moving` folder, without sound. Gives the file's name.
pub fn save(source: &Source, clip: Clip, data_dir: &Path, cancel: &AtomicBool) -> Result<String> {
    let dir = folder(data_dir);
    fs::create_dir_all(&dir).context("make the folder for moving covers")?;
    let fps = f64::from(source.info.fps.clamp(1.0, video::MAX_FPS));
    let total = (source.duration * fps).round() as u64;
    let start = ((clip.start.max(0.0) * fps).round() as u64).min(total.saturating_sub(fps as u64));
    let room = total - start;
    let want = (clip.len.clamp(MIN_LEN, MAX_LEN) * fps).round() as u64;
    // a piece that doesn't repeat by itself is read a little further, and that end fades into
    // its start
    let join = if clip.exact {
        0
    } else {
        ((JOIN * fps) as u64).min(want.min(room) / 4)
    };
    let len = want.min(room - join).max(2);
    let (w, h) = video::fit(&source.info, (1920, 1080));
    let base = format!(
        "[0:{}]fps={fps:.3},scale={w}:{h},setsar=1,format=yuv420p,trim=end_frame={}",
        source.info.index,
        len + join
    );
    let graph = if join == 0 {
        format!("{base}[v]")
    } else {
        format!(
            "{base},split[a][b];\
             [a]trim=start_frame={join},setpts=PTS-STARTPTS,fps={fps:.3}[main];\
             [b]trim=end_frame={join},setpts=PTS-STARTPTS,fps={fps:.3}[head];\
             [main][head]xfade=transition=fade:duration={:.4}:offset={:.4}[v]",
            join as f64 / fps,
            (len - join) as f64 / fps
        )
    };
    let part = tempfile::Builder::new()
        .prefix(".cut-")
        .suffix(".mp4")
        .tempfile_in(&dir)
        .context("write into the folder for moving covers")?;
    // not every ffmpeg has x264
    let encoders: [&[&str]; 3] = [
        &["libx264", "-preset", "veryfast", "-crf", "18"],
        &["libopenh264", "-b:v", "8M"],
        &["mpeg4", "-q:v", "3"],
    ];
    for encoder in encoders {
        let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
        command
            .args(["-v", "error", "-nostdin", "-y", "-ss"])
            .arg(format!("{:.4}", start as f64 / fps))
            .arg("-i")
            .arg(source.file.canonicalize().context("find the video")?)
            .args(["-filter_complex", &graph, "-map", "[v]", "-an"])
            .args(["-frames:v", &len.to_string(), "-c:v"])
            .args(encoder)
            .args(["-movflags", "+faststart", "-map_metadata", "-1"])
            .arg(part.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::player::die_with_parent(&mut command);
        crate::tools::hide_window(&mut command);
        let mut child = command.spawn().context("start ffmpeg")?;
        if finish(&mut child, cancel)? && video::probe(part.path()).is_some() {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let name = format!("{stamp}.mp4");
            part.persist_noclobber(dir.join(&name))
                .context("keep the moving cover")?;
            return Ok(name);
        }
    }
    bail!("ffmpeg could not cut that video")
}

/// Keeps the first frame of the piece, cut to the square, as the picture `moving.frame()` names
/// in the `moving` folder: a small copy, and a full-size one ending `.full` beside it (see
/// `library::full_cover`). Gives the small copy's path.
pub fn save_frame(moving: &Moving, data_dir: &Path) -> Result<PathBuf> {
    let name = moving.frame().context("this cover keeps no frame")?;
    let dir = folder(data_dir);
    let piece = dir.join(&moving.file);
    let info = video::probe(&piece).context("there is no moving picture in that file")?;
    let [x, y, w, h] = moving.square.inside(&info).part(&info);
    let (wide, high) = (info.width as f32, info.height as f32);
    let side = (w * wide).round().min((h * high).round()).max(2.0);
    let (left, top) = (
        (x * wide).round().min(wide - side),
        (y * high).round().min(high - side),
    );
    let small = dir.join(&name);
    let full_part = tempfile::Builder::new()
        .prefix(".cut-")
        .suffix(".png")
        .tempfile_in(&dir)
        .context("write into the folder for moving covers")?;
    let small_part = tempfile::Builder::new()
        .prefix(".cut-")
        .suffix(".png")
        .tempfile_in(&dir)
        .context("write into the folder for moving covers")?;
    let full_size = side.min(1024.0) as u32;
    let small_size = side.min(256.0) as u32;
    let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
    command.args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(piece.canonicalize().context("find the video")?)
        .arg("-filter_complex")
        .arg(format!("[0:{}]format=rgb24,crop={side}:{side}:{left}:{top},split=2[a][b];[a]scale={full_size}:{full_size}:flags=lanczos[full];[b]scale={small_size}:{small_size}:flags=lanczos[small]", info.index))
        .args(["-map", "[full]", "-frames:v", "1"]).arg(full_part.path())
        .args(["-map", "[small]", "-frames:v", "1"]).arg(small_part.path())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    crate::player::die_with_parent(&mut command);
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().context("start ffmpeg")?;
    let ok = finish(&mut child, &AtomicBool::new(false))?;
    ensure!(
        ok && [full_part.path(), small_part.path()]
            .iter()
            .all(|p| p.metadata().is_ok_and(|m| m.len() > 0)),
        "ffmpeg could not take a picture from that video"
    );
    // the small copy last: it being there means both are
    full_part
        .persist(small.with_extension("full"))
        .context("keep the first frame")?;
    small_part.persist(&small).context("keep the first frame")?;
    Ok(small)
}

/// Deletes the pieces and first frames no song uses any more. `used` has the names of both
/// (`Moving::file` and `Moving::frame`). Only files `save` and `save_frame` named are touched.
pub fn tidy(data_dir: &Path, used: &HashSet<&str>) {
    let Ok(entries) = fs::read_dir(folder(data_dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        // a video, or the recipe of an animated cover
        let piece = [".mp4", crate::motion::ENDING]
            .iter()
            .any(|ending| name.strip_suffix(ending).is_some_and(digits));
        let frame = name
            .strip_suffix(".png")
            .or_else(|| name.strip_suffix(".full"))
            .filter(|stem| {
                stem.split_once('-').is_some_and(|(stamp, square)| {
                    digits(stamp)
                        && square.len() == 24
                        && square.bytes().all(|b| b.is_ascii_hexdigit())
                })
            });
        // the full-size copy stays as long as the small one does
        let unused = match frame {
            Some(stem) => !used.contains(format!("{stem}.png").as_str()),
            None => piece && !used.contains(name),
        };
        if unused {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Deletes downloads and cuts that were left half done when Skratch was closed or killed. Only
/// for the start, when none are under way.
pub fn sweep(data_dir: &Path) {
    let Ok(entries) = fs::read_dir(folder(data_dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".fetch-") {
            let _ = fs::remove_dir_all(entry.path());
        } else if name.starts_with(".cut-") || name.starts_with(".tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Waits for `child`, or stops it once `cancel` is set. Whether it ended well.
pub(crate) fn finish(child: &mut Child, cancel: &AtomicBool) -> Result<bool> {
    loop {
        if let Some(status) = child.try_wait().context("wait for a helper program")? {
            return Ok(status.success());
        }
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Every frame at the `SMALL` size, one byte a pixel.
fn small_frames(file: &Path, info: &VideoInfo, fps: f32, cancel: &AtomicBool) -> Result<Vec<u8>> {
    let filter = format!(
        "fps={fps:.3},scale={}:{}:flags=area,format=gray",
        SMALL.0, SMALL.1
    );
    let mut frames = Vec::new();
    read_frames(file, info, &filter, SMALL.0 * SMALL.1, cancel, |frame| {
        frames.extend_from_slice(frame);
    })?;
    Ok(frames)
}

/// A whole piece at a tiny size, for the moving background: small enough to keep in memory, so
/// nothing is decoded while it plays.
pub struct Tiny {
    pub size: (u32, u32),
    /// RGBA, one picture every `step` frames of the piece.
    pub frames: Vec<Vec<u8>>,
    pub step: usize,
    /// How many frames the piece has, and how many it shows a second.
    pub total: usize,
    pub fps: f32,
}

/// The longer side of a `Tiny` picture, and about how many of them it keeps a second.
const TINY: u32 = 64;
const TINY_FPS: f32 = 8.0;

pub fn tiny(file: &Path, info: &VideoInfo, cancel: &AtomicBool) -> Result<Tiny> {
    let fps = info.fps.clamp(1.0, video::MAX_FPS);
    let step = (fps / TINY_FPS).round().max(1.0) as usize;
    let size = video::fit(info, (TINY, TINY));
    let filter = format!(
        "fps={fps:.3},scale={}:{}:flags=area,format=rgba",
        size.0, size.1
    );
    let most = (MAX_LEN * f64::from(fps)).ceil() as usize + step;
    let (mut frames, mut total) = (Vec::new(), 0);
    let bytes = (size.0 * size.1 * 4) as usize;
    read_frames(file, info, &filter, bytes, cancel, |frame| {
        if total < most {
            if total % step == 0 {
                frames.push(frame.to_vec());
            }
            total += 1;
        }
    })?;
    ensure!(!frames.is_empty(), "the video has no pictures");
    Ok(Tiny {
        size,
        frames,
        step,
        total,
        fps,
    })
}

/// Runs the video through an ffmpeg `filter` that ends in a raw format, and hands over the
/// frames, `bytes` each.
fn read_frames(
    file: &Path,
    info: &VideoInfo,
    filter: &str,
    bytes: usize,
    cancel: &AtomicBool,
    mut each: impl FnMut(&[u8]),
) -> Result<()> {
    use std::io::Read;
    let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
    command
        .args(["-v", "quiet", "-nostdin", "-t", &MAX_READ.to_string(), "-i"])
        .arg(file.canonicalize().context("find the video")?)
        .args(["-map", &format!("0:{}", info.index), "-an", "-vf", filter])
        .args(["-f", "rawvideo", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::player::die_with_parent(&mut command);
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().context("start ffmpeg")?;
    if let Some(pipe) = child.stdout.take() {
        let mut pipe = BufReader::with_capacity(1 << 16, pipe);
        let mut frame = vec![0; bytes];
        while !cancel.load(Ordering::Acquire) && pipe.read_exact(&mut frame).is_ok() {
            each(&frame);
        }
    }
    finish(&mut child, cancel)?;
    Ok(())
}

/// Where a video repeats itself: the first frame and the number of frames of one round, if it
/// does, and whether it is just a still picture.
fn find_loop(frames: &[u8], fps: f32) -> (Option<(usize, usize)>, bool) {
    const N: usize = SMALL.0 * SMALL.1;
    let frame = |i: usize| &frames[i * N..(i + 1) * N];
    let apart = |a: usize, b: usize| -> f32 {
        let sum: u32 = frame(a)
            .iter()
            .zip(frame(b))
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        sum as f32 / N as f32
    };
    let count = frames.len() / N;
    // one round has to be seen again for at least two seconds to be believed
    let again = (fps * 2.0) as usize;
    let longest = count
        .saturating_sub(again)
        .min((MAX_LEN as f32 * fps) as usize);
    if longest < 2 {
        return (None, false);
    }
    // how different the video is from itself so many frames later, on average
    let by_shift: Vec<f32> = (0..=longest)
        .map(|shift| {
            let pairs = count - shift;
            let step = (pairs / 300).max(1);
            let at = (0..pairs).step_by(step);
            let n = at.len() as f32;
            at.map(|i| apart(i, i + shift)).sum::<f32>() / n
        })
        .collect();
    let mut sorted = by_shift.clone();
    sorted.sort_by(f32::total_cmp);
    let usual = sorted[sorted.len() / 2];
    if sorted[sorted.len() - 1] < 0.25 {
        return (None, true);
    }
    // neighbouring frames are always alike; a round starts counting once the video has changed
    let Some(changed) = by_shift.iter().position(|d| *d > usual * 0.5) else {
        return (None, false);
    };
    let from = changed.max((fps * MIN_LEN as f32) as usize);
    let Some(best) = by_shift
        .get(from..)
        .and_then(|rest| rest.iter().copied().min_by(f32::total_cmp))
    else {
        return (None, false);
    };
    if best > usual * 0.25 {
        return (None, false);
    }
    // two rounds match as well as one: take the first dip about as deep as the deepest
    let near = best * 1.5 + usual * 0.03;
    let Some(mut len) = (from..=longest).find(|i| by_shift[*i] <= near) else {
        return (None, false);
    };
    while len < longest && by_shift[len + 1] < by_shift[len] {
        len += 1;
    }
    // away from the titles at the start and the end, where the two ends match best
    let last = count - len;
    let (low, high) = (last / 4, (last * 3 / 4).max(last / 4 + 1));
    let start = (low..high)
        .min_by(|a, b| apart(*a, a + len).total_cmp(&apart(*b, b + len)))
        .unwrap_or(0);
    (Some((start, len)), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = SMALL.0 * SMALL.1;

    /// A bright bar at `at` (0 to 1) across the picture.
    fn bar(at: f32) -> Vec<u8> {
        (0..N)
            .map(|i| {
                let x = (i % SMALL.0) as f32 / SMALL.0 as f32;
                (255.0 * (1.0 - (x - at).abs() * 4.0).max(0.0)) as u8
            })
            .collect()
    }

    #[test]
    fn a_repeating_video_gives_one_round_and_others_give_none() {
        // 47 frames a round, five rounds
        let round = |i: usize| ((i % 47) as f32 / 47.0 * std::f32::consts::TAU).sin() * 0.5 + 0.5;
        let frames: Vec<u8> = (0..235).flat_map(|i| bar(round(i))).collect();
        let (found, still) = find_loop(&frames, 15.0);
        assert_eq!(found.map(|(_, len)| len), Some(47));
        assert!(!still);
        // a bar that crosses once never comes back
        let once: Vec<u8> = (0..235).flat_map(|i| bar(i as f32 / 235.0)).collect();
        assert_eq!(find_loop(&once, 15.0), (None, false));
        let picture: Vec<u8> = (0..235).flat_map(|_| bar(0.4)).collect();
        assert_eq!(find_loop(&picture, 15.0), (None, true));
        assert_eq!(find_loop(&[], 15.0), (None, false));
    }

    #[test]
    fn a_square_stays_inside_the_picture() {
        let info = VideoInfo {
            index: 0,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        let middle = Square::middle(&info);
        let [x, y, w, h] = middle.part(&info);
        assert!((x + w / 2.0 - 0.5).abs() < 1e-5 && y == 0.0 && h == 1.0);
        assert_eq!(middle.inside(&info), middle);
        let out = Square {
            x: 0.9,
            y: -1.0,
            side: 0.5,
        }
        .inside(&info);
        let [x, y, w, h] = out.part(&info);
        assert!(x + w <= 1.0001 && y == 0.0 && (h - 0.5).abs() < 1e-5);
        let odd = Square {
            x: f32::NAN,
            y: f32::INFINITY,
            side: f32::NAN,
        }
        .inside(&info);
        assert_eq!((odd.x, odd.y, odd.side), (0.0, 0.0, 1.0));
    }

    #[test]
    fn tidy_only_deletes_pieces_no_song_uses() {
        let data = tempfile::tempdir().unwrap();
        let dir = folder(data.path());
        fs::create_dir_all(&dir).unwrap();
        for name in ["1.mp4", "2.mp4", "mine.mp4", "3.txt", ".cut-a.mp4"] {
            fs::write(dir.join(name), "x").unwrap();
        }
        fs::create_dir_all(dir.join(".fetch-a/b")).unwrap();
        tidy(data.path(), &HashSet::from(["1.mp4"]));
        let left = |name: &str| dir.join(name).exists();
        assert!(left("1.mp4") && !left("2.mp4") && left("mine.mp4") && left("3.txt"));
        assert!(left(".cut-a.mp4") && left(".fetch-a"));
        sweep(data.path());
        assert!(left("1.mp4") && !left(".cut-a.mp4") && !left(".fetch-a"));
    }

    #[test]
    fn a_save_from_before_first_frames_loads_with_them_off() {
        let old = r#"{"file":"1.mp4","square":{"x":0.0,"y":0.0,"side":1.0}}"#;
        let old: Moving = serde_json::from_str(old).unwrap();
        assert!(!old.first_frame && old.frame().is_none());
        let on = Moving {
            first_frame: true,
            ..old.clone()
        };
        let name = on.frame().unwrap();
        let back: Moving = serde_json::from_str(&serde_json::to_string(&on).unwrap()).unwrap();
        assert_eq!(back, on);
        let mut moved = on;
        moved.square.x = 0.25;
        assert_ne!(moved.frame().unwrap(), name);
    }

    #[test]
    fn tidy_keeps_the_recipes_in_use() {
        let data = tempfile::tempdir().unwrap();
        let mut motion = crate::motion::Motion {
            effects: crate::motion::light_snow(),
            ..Default::default()
        };
        let used = crate::motion::save(&motion, data.path()).unwrap();
        motion.effects = crate::motion::soft_rain();
        let gone = crate::motion::save(&motion, data.path()).unwrap();
        let dir = folder(data.path());
        fs::write(dir.join("mine.motion"), "x").unwrap();
        fs::write(dir.join(".tmpAbC123"), "x").unwrap();
        tidy(data.path(), &HashSet::from([used.as_str()]));
        assert!(dir.join(&used).exists() && !dir.join(&gone).exists());
        assert!(dir.join("mine.motion").exists() && dir.join(".tmpAbC123").exists());
        sweep(data.path());
        assert!(dir.join(&used).exists() && !dir.join(".tmpAbC123").exists());
    }

    #[test]
    fn tidy_keeps_first_frames_in_use_and_deletes_the_rest() {
        let data = tempfile::tempdir().unwrap();
        let dir = folder(data.path());
        fs::create_dir_all(&dir).unwrap();
        let used = format!("1-{:024x}.png", 1);
        let full = format!("1-{:024x}.full", 1);
        let gone = [format!("1-{:024x}.png", 2), format!("1-{:024x}.full", 2)];
        for name in [&used, &full, &gone[0], &gone[1], "my-art.png"] {
            fs::write(dir.join(name), "x").unwrap();
        }
        tidy(data.path(), &HashSet::from([used.as_str()]));
        assert!([&used, &full].iter().all(|name| dir.join(name).exists()));
        assert!(gone.iter().all(|name| !dir.join(name).exists()));
        assert!(dir.join("my-art.png").exists());
    }

    #[test]
    fn the_first_frame_is_cut_to_the_square() {
        let data = tempfile::tempdir().unwrap();
        let dir = folder(data.path());
        fs::create_dir_all(&dir).unwrap();
        // red on the left half, blue on the right
        let made = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=600x600:d=1",
            ])
            .args(["-f", "lavfi", "-i", "color=blue:s=600x600:d=1"])
            .args(["-filter_complex", "hstack", "-c:v", "mpeg4"])
            .arg(dir.join("1.mp4"))
            .status();
        if !made.is_ok_and(|status| status.success()) {
            return; // no ffmpeg here
        }
        for (x, red) in [(0.0, true), (0.5, false)] {
            let moving = Moving {
                file: "1.mp4".into(),
                square: Square {
                    x,
                    y: 0.0,
                    side: 1.0,
                },
                first_frame: true,
            };
            let small = save_frame(&moving, data.path()).unwrap();
            let reference = dir.join("reference.png");
            let left = if red { 0 } else { 600 };
            for (path, size) in [(small.with_extension("full"), 600), (small, 256)] {
                let ok = Command::new("ffmpeg")
                    .args(["-v", "error", "-nostdin", "-y", "-i"])
                    .arg(dir.join("1.mp4"))
                    .args(["-map", "0:0", "-frames:v", "1", "-vf"])
                    .arg(format!(
                        "format=rgb24,crop=600:600:{left}:0,scale={size}:{size}:flags=lanczos"
                    ))
                    .arg(&reference)
                    .status()
                    .unwrap();
                assert!(ok.success());
                assert_eq!(fs::read(&path).unwrap(), fs::read(&reference).unwrap());
                let image = image::load_from_memory(&fs::read(path).unwrap())
                    .unwrap()
                    .to_rgb8();
                assert_eq!(image.dimensions(), (size, size));
                let [r, _, b] = image.get_pixel(100, 100).0;
                assert_eq!(r > b, red);
            }
        }
    }

    #[test]
    fn a_piece_is_cut_to_length_with_and_without_a_join() {
        let data = tempfile::tempdir().unwrap();
        let clip = data.path().join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .args(["testsrc=size=320x180:rate=20:duration=8", "-c:v", "mpeg4"])
            .arg(&clip)
            .status();
        if !made.is_ok_and(|status| status.success()) {
            return; // no ffmpeg here
        }
        let go = AtomicBool::new(false);
        let source = open(&clip, &go).unwrap();
        assert!((source.duration - 8.0).abs() < 0.2 && !source.still);
        for exact in [true, false] {
            let want = Clip {
                start: 1.0,
                len: 3.0,
                exact,
            };
            let name = save(&source, want, data.path(), &go).unwrap();
            let cut = open(&folder(data.path()).join(name), &go).unwrap();
            assert!((cut.duration - 3.0).abs() < 0.06, "{}", cut.duration);
        }
        // asking for more than there is gives what there is
        let all = save(
            &source,
            Clip {
                start: 0.0,
                len: 30.0,
                exact: false,
            },
            data.path(),
            &go,
        );
        let cut = open(&folder(data.path()).join(all.unwrap()), &go).unwrap();
        assert!((cut.duration - 7.3).abs() < 0.1, "{}", cut.duration);
        // cancelled work stops and leaves nothing behind
        go.store(true, Ordering::Release);
        let before = fs::read_dir(folder(data.path())).unwrap().count();
        assert!(save(&source, source.clip, data.path(), &go).is_err());
        assert_eq!(fs::read_dir(folder(data.path())).unwrap().count(), before);
    }

    /// SKRATCH_MOVING_URL and SKRATCH_MOVING_DIR: a real link, fetched and cut.
    #[test]
    #[ignore = "goes online"]
    fn a_real_link() {
        let url = std::env::var("SKRATCH_MOVING_URL").unwrap();
        let dir = PathBuf::from(std::env::var("SKRATCH_MOVING_DIR").unwrap());
        let go = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let source = fetch(Path::new("yt-dlp"), &url, &dir, &go, &|p| eprint!("{p} ")).unwrap();
        eprintln!(
            "\n{:?} {:?} {:.2}s still {} in {:?}",
            source.info,
            source.clip,
            source.duration,
            source.still,
            started.elapsed()
        );
        eprintln!("{:?}", save(&source, source.clip, &dir, &go).unwrap());
    }
}
