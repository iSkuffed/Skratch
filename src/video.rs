//! Pictures for tracks that have them. mpv keeps playing the sound exactly as it does for any
//! track; ffmpeg decodes only the picture, scaled to the box it is shown in, and the frames are
//! shown against mpv's clock. Nothing is decoded while the picture is not on screen.
use anyhow::{Context, Result, bail};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    time::{Duration, Instant},
};

/// The most frames a second that are decoded and drawn.
pub const MAX_FPS: f32 = 30.0;

/// What a file's picture is like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoInfo {
    /// Which stream of the file the picture is (cover art stored as a stream is not one).
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
}

/// Whether a file of this type can hold a picture at all; the rest are never asked about.
pub fn may_have_video(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp4" | "m4v" | "mov" | "mkv" | "webm"
            )
        })
}

/// Asks ffprobe whether `path` has a real picture (not a cover image) and what it is like.
pub fn probe(path: &Path) -> Option<VideoInfo> {
    let mut command = Command::new(crate::tools::ffmpeg_tool("ffprobe"));
    command
        .args(["-v", "error", "-select_streams", "v"])
        .args([
            "-show_entries",
            "stream=index,width,height,sample_aspect_ratio,avg_frame_rate,r_frame_rate:stream_disposition=attached_pic",
        ])
        .args(["-of", "json"])
        .arg(path.canonicalize().ok()?)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    crate::tools::hide_window(&mut command);
    let output = command.output().ok()?;
    parse_probe(std::str::from_utf8(&output.stdout).ok()?)
}

fn parse_probe(json: &str) -> Option<VideoInfo> {
    let json: serde_json::Value = serde_json::from_str(json).ok()?;
    let rate = |text: Option<&str>| {
        let (top, bottom) = text?.split_once('/')?;
        let (top, bottom): (f32, f32) = (top.parse().ok()?, bottom.parse().ok()?);
        (bottom > 0.0 && top > 0.0).then(|| top / bottom)
    };
    json["streams"].as_array()?.iter().find_map(|stream| {
        if stream["disposition"]["attached_pic"].as_i64().unwrap_or(0) != 0 {
            return None;
        }
        let (mut width, height) = (stream["width"].as_u64()?, stream["height"].as_u64()?);
        // pixels that are not square (a DVD-style 720x576 shown as 4:3): the picture is as wide
        // as it is meant to look
        let sar = stream["sample_aspect_ratio"]
            .as_str()
            .and_then(|text| text.split_once(':'))
            .and_then(|(top, bottom)| {
                Some((top.parse::<u64>().ok()?, bottom.parse::<u64>().ok()?))
            });
        if let Some((top, bottom)) = sar.filter(|(top, bottom)| *top > 0 && *bottom > 0) {
            width = (width * top + bottom / 2) / bottom;
        }
        let fps = rate(stream["avg_frame_rate"].as_str())
            .or_else(|| rate(stream["r_frame_rate"].as_str()))
            .unwrap_or(25.0);
        Some(VideoInfo {
            index: stream["index"].as_u64()? as u32,
            width: u32::try_from(width).ok().filter(|w| *w > 0)?,
            height: u32::try_from(height).ok().filter(|h| *h > 0)?,
            fps,
        })
    })
}

/// The size to decode at so the whole picture fits `max` (in pixels), with even sides, never
/// bigger than the picture itself.
pub fn fit(info: &VideoInfo, max: (u32, u32)) -> (u32, u32) {
    let scale = (max.0.max(2) as f32 / info.width as f32)
        .min(max.1.max(2) as f32 / info.height as f32)
        .min(1.0);
    let even = |side: f32| ((side * scale / 2.0).floor() as u32).max(1) * 2;
    (even(info.width as f32), even(info.height as f32))
}

/// One decoded picture, `time` seconds into the track.
pub struct Frame {
    pub time: f64,
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
    /// Where `rgba` goes afterwards, for the reader to fill again.
    recycle: SyncSender<Vec<u8>>,
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.recycle.try_send(std::mem::take(&mut self.rgba));
    }
}

/// A running ffmpeg handing over frames from `from` onwards.
pub struct Stream {
    child: Child,
    frames: Receiver<Frame>,
    ahead: Option<Frame>,
    ended: Arc<AtomicBool>,
    /// The decoder ended without ever giving a picture.
    empty: Arc<AtomicBool>,
    pub path: PathBuf,
    pub size: (u32, u32),
    pub fps: f32,
    /// When the newest frame handed out was due.
    last: f64,
    started: Instant,
}

impl Stream {
    pub fn start(
        path: &Path,
        info: &VideoInfo,
        from: f64,
        size: (u32, u32),
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        Self::spawn(path, info, from, size, None, wake)
    }

    /// The file over and over, without end: only `part` of the picture (left, top, width and
    /// height, as shares of it), at `size`. Frame times run on from one round to the next.
    pub fn start_loop(
        path: &Path,
        info: &VideoInfo,
        part: [f32; 4],
        size: (u32, u32),
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        Self::spawn(path, info, 0.0, size, Some(part), wake)
    }

    fn spawn(
        path: &Path,
        info: &VideoInfo,
        from: f64,
        size: (u32, u32),
        looped: Option<[f32; 4]>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let full = path.canonicalize().context("find the video file")?;
        let fps = info.fps.clamp(1.0, MAX_FPS);
        let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
        let mut crop = String::new();
        if let Some([x, y, w, h]) = looped {
            command.args(["-stream_loop", "-1"]);
            crop = format!("crop=iw*{w:.5}:ih*{h:.5}:iw*{x:.5}:ih*{y:.5},");
        }
        command
            .args(["-v", "quiet", "-nostdin", "-ss"])
            .arg(format!("{:.3}", from.max(0.0)))
            .arg("-i")
            .arg(&full)
            .args(["-map", &format!("0:{}", info.index), "-an", "-sn", "-dn"])
            .arg("-vf")
            .arg(format!(
                "{crop}fps={fps:.3},scale={}:{}:flags=fast_bilinear",
                size.0, size.1
            ))
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"]);
        crate::player::die_with_parent(&mut command);
        crate::tools::hide_window(&mut command);
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start ffmpeg (needed to show video)")?;
        let Some(mut pipe) = child.stdout.take() else {
            let _ = child.kill();
            bail!("ffmpeg gave no output");
        };
        // one waiting frame is enough (the reader holds the next, `ahead` another): at 1080p a frame is
        // 8 MB, and three more waiting was 17 MB for no smoother a picture
        let (tx, frames) = mpsc::sync_channel(1);
        let (recycle, buffers) = mpsc::sync_channel::<Vec<u8>>(3);
        let ended = Arc::new(AtomicBool::new(false));
        let done = ended.clone();
        let empty = Arc::new(AtomicBool::new(false));
        let nothing = empty.clone();
        let bytes = size.0 as usize * size.1 as usize * 4;
        let spawned = std::thread::Builder::new()
            .name("skratch-video".to_owned())
            .spawn(move || {
                let mut n_sent = 0u64;
                for n in 0u64.. {
                    let mut rgba = buffers.try_recv().unwrap_or_else(|_| vec![0u8; bytes]);
                    if pipe.read_exact(&mut rgba).is_err() {
                        break;
                    }
                    let frame = Frame {
                        time: from + n as f64 / f64::from(fps),
                        size: [size.0 as usize, size.1 as usize],
                        rgba,
                        recycle: recycle.clone(),
                    };
                    if tx.send(frame).is_err() {
                        return;
                    }
                    n_sent += 1;
                    wake();
                }
                nothing.store(n_sent == 0, Ordering::Release);
                done.store(true, Ordering::Release);
                wake();
            });
        if let Err(error) = spawned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error).context("start the video reader");
        }
        Ok(Self {
            child,
            frames,
            ahead: None,
            ended,
            empty,
            path: path.to_owned(),
            size,
            fps,
            last: from,
            started: Instant::now(),
        })
    }

    /// The newest frame that is due by `now`, if one has arrived since the last call.
    pub fn frame_at(&mut self, now: f64) -> Option<Frame> {
        if self.ended.load(Ordering::Acquire) {
            // a finished ffmpeg is collected now rather than when the stream is dropped
            let _ = self.child.try_wait();
        }
        let mut newest = None;
        while let Some(frame) = self.ahead.take().or_else(|| self.frames.try_recv().ok()) {
            if frame.time <= now {
                self.last = frame.time;
                newest = Some(frame);
            } else {
                self.ahead = Some(frame);
                break;
            }
        }
        newest
    }

    /// Whether the audio has moved somewhere this stream will not get to in time (a seek, or
    /// decoding that cannot keep up), so it should start over at `now`.
    pub fn lost_sync(&self, now: f64, playing: bool) -> bool {
        out_of_step(
            now,
            self.last,
            self.ended.load(Ordering::Acquire),
            self.started.elapsed(),
            playing,
        )
    }

    /// Whether it started so recently that `lost_sync` may still hold back its answer.
    pub fn is_new(&self) -> bool {
        self.started.elapsed() < Duration::from_secs(2)
    }

    /// ffmpeg ran out without ever giving a picture: it cannot decode this one.
    pub fn produced_nothing(&self) -> bool {
        self.empty.load(Ordering::Acquire)
    }
}

/// `last` is when the newest frame handed out was due. A jump back past it needs a restart
/// (the frames already shown are gone), at once; running far ahead of it only once decoding has
/// had time to start up.
fn out_of_step(now: f64, last: f64, ended: bool, age: Duration, playing: bool) -> bool {
    // while paused the clock does not wobble, so even a small step back is a seek
    let slack = if playing { 0.75 } else { 0.05 };
    let behind = now < last - slack && age > Duration::from_millis(250);
    let skipped = !ended && now > last + 2.5 && age > Duration::from_millis(1500);
    behind || skipped
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum Entry {
    Asked,
    Done(Option<VideoInfo>),
}

/// What is known about which files have a picture, found out one at a time in the background.
pub struct Catalog {
    known: Arc<Mutex<HashMap<PathBuf, Entry>>>,
    ask: Sender<PathBuf>,
}

impl Catalog {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let known: Arc<Mutex<HashMap<PathBuf, Entry>>> = Arc::default();
        let (ask, questions) = mpsc::channel::<PathBuf>();
        let answers = known.clone();
        let _ = std::thread::Builder::new()
            .name("skratch-probe".to_owned())
            .spawn(move || {
                for path in questions {
                    let info = probe(&path);
                    answers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(path, Entry::Done(info));
                    wake();
                }
            });
        Self { known, ask }
    }

    /// `None` while the answer is still being found, then `Some(None)` for a file with no
    /// picture or `Some(Some(_))` for one with. Asks on the first call.
    pub fn info(&self, path: &Path) -> Option<Option<VideoInfo>> {
        if !may_have_video(path) {
            return Some(None);
        }
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        match known.get(path) {
            Some(Entry::Done(info)) => Some(*info),
            Some(Entry::Asked) => None,
            None => {
                known.insert(path.to_owned(), Entry::Asked);
                let _ = self.ask.send(path.to_owned());
                None
            }
        }
    }

    pub fn has_video(&self, path: &Path) -> bool {
        matches!(self.info(path), Some(Some(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_return_buffers_to_a_bounded_pool() {
        let (tx, rx) = mpsc::sync_channel(1);
        let frame = Frame {
            time: 0.0,
            size: [1, 1],
            rgba: vec![1, 2, 3, 255],
            recycle: tx.clone(),
        };
        drop(frame);
        assert_eq!(rx.try_recv().unwrap(), vec![1, 2, 3, 255]);
        let _ = tx.try_send(vec![1]);
        drop(Frame {
            time: 1.0,
            size: [1, 1],
            rgba: vec![2],
            recycle: tx,
        });
        assert_eq!(rx.try_recv().unwrap(), vec![1]);
    }

    #[test]
    fn cover_art_streams_are_not_video() {
        let json = r#"{"streams":[
            {"index":1,"width":600,"height":600,"avg_frame_rate":"0/0","r_frame_rate":"90000/1","disposition":{"attached_pic":1}},
            {"index":0,"width":1920,"height":1080,"avg_frame_rate":"30000/1001","r_frame_rate":"30000/1001","disposition":{"attached_pic":0}}]}"#;
        let info = parse_probe(json).unwrap();
        assert_eq!((info.index, info.width, info.height), (0, 1920, 1080));
        assert!((info.fps - 29.97).abs() < 0.01);
        let only_art = r#"{"streams":[{"index":1,"width":600,"height":600,"disposition":{"attached_pic":1}}]}"#;
        assert!(parse_probe(only_art).is_none());
        assert!(parse_probe(r#"{"streams":[]}"#).is_none());
    }

    #[test]
    fn scrubbing_back_inside_the_decoded_stretch_restarts_the_stream() {
        let age = Duration::from_secs(5);
        // started at 10 s, shown up to 30 s, then scrubbed back to 20 s
        assert!(out_of_step(20.0, 30.0, false, age, true));
        assert!(!out_of_step(29.5, 30.0, false, age, true));
        assert!(out_of_step(29.8, 30.0, false, age, false));
        assert!(out_of_step(60.0, 30.0, false, age, true));
        assert!(!out_of_step(60.0, 30.0, true, age, true));
        assert!(!out_of_step(
            20.0,
            30.0,
            false,
            Duration::from_millis(100),
            true
        ));
    }

    #[test]
    fn non_square_pixels_widen_the_picture() {
        let json = r#"{"streams":[{"index":0,"width":720,"height":576,"sample_aspect_ratio":"16:15","avg_frame_rate":"25/1","disposition":{"attached_pic":0}}]}"#;
        let info = parse_probe(json).unwrap();
        assert_eq!((info.width, info.height), (768, 576));
        let square = json.replace("16:15", "1:1");
        assert_eq!(parse_probe(&square).unwrap().width, 720);
        let unknown = json.replace("16:15", "0:1");
        assert_eq!(parse_probe(&unknown).unwrap().width, 720);
    }

    #[test]
    fn the_decoded_size_fits_the_box_and_never_grows_the_picture() {
        let info = VideoInfo {
            index: 0,
            width: 1920,
            height: 1080,
            fps: 30.0,
        };
        assert_eq!(fit(&info, (960, 960)), (960, 540));
        assert_eq!(fit(&info, (4000, 4000)), (1920, 1080));
        let (w, h) = fit(&info, (333, 333));
        assert!(w % 2 == 0 && h % 2 == 0 && w <= 333 && h <= 333);
    }

    #[test]
    fn only_video_containers_are_asked_about() {
        assert!(may_have_video(Path::new("a.MKV")));
        assert!(!may_have_video(Path::new("a.mp3")));
    }
}
