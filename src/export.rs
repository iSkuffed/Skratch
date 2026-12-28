//! Writes an animated cover and its song into an MP4. The app draws the frames and hands them
//! over; ffmpeg, on a thread of its own, lays them out, encodes them and adds the sound.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
};

/// Frames a second, as many as the app draws an animated cover with.
pub const FPS: u32 = 30;
/// Frames that may wait for ffmpeg.
const WAITING: usize = 4;

/// The picture's shape. Around the cover, the others show it again, blurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    #[default]
    Square,
    Wide,
    Tall,
}

impl Shape {
    pub const ALL: [Self; 3] = [Self::Square, Self::Wide, Self::Tall];

    pub fn name(self) -> &'static str {
        match self {
            Self::Square => "Square",
            Self::Wide => "Wide",
            Self::Tall => "Tall",
        }
    }

    pub fn size(self) -> (u32, u32) {
        match self {
            Self::Square => (1080, 1080),
            Self::Wide => (1920, 1080),
            Self::Tall => (1080, 1920),
        }
    }

    /// The side of the cover in it, which is what the frames handed over must be.
    pub fn cover(self) -> u32 {
        match self {
            Self::Square => 1080,
            Self::Wide => 864,
            Self::Tall => 960,
        }
    }

    /// From the frames `[0:v]` to the picture `[v]`.
    fn graph(self) -> String {
        let yuv = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setsar=1[v]";
        if self == Self::Square {
            return format!("[0:v]{yuv}");
        }
        let (w, h) = self.size();
        // blurred while it is small, which is quicker and looks the same
        let (tw, th) = (w / 8, h / 8);
        let long = tw.max(th);
        format!(
            "[0:v]split[cover][under];\
             [under]scale={long}:{long}:flags=area,crop={tw}:{th},gblur=sigma=6,\
             scale={w}:{h}:flags=bicubic,lutrgb=r=val*0.5:g=val*0.5:b=val*0.5[back];\
             [back][cover]overlay=(W-w)/2:(H-h)/2:format=gbrp,{yuv}"
        )
    }
}

/// What to write.
pub struct Job {
    pub song: PathBuf,
    pub title: String,
    pub artist: String,
    /// Seconds into the song.
    pub start: f64,
    pub frames: u32,
    pub shape: Shape,
    pub out: PathBuf,
}

/// The first H.264 encoder this ffmpeg has that works; not every ffmpeg has x264. Takes a moment.
pub fn encoder() -> Result<&'static [&'static str]> {
    let encoders: [&[&str]; 3] = [
        &["libx264", "-preset", "veryfast", "-crf", "18"],
        &["libopenh264", "-b:v", "10M"],
        &["mpeg4", "-q:v", "3"],
    ];
    for encoder in encoders {
        let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
        command
            .args(["-v", "quiet", "-nostdin", "-f", "lavfi"])
            .args(["-i", "color=s=256x256:d=0.1", "-pix_fmt", "yuv420p", "-c:v"])
            .args(encoder)
            .args(["-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::tools::hide_window(&mut command);
        if command.status().context("start ffmpeg")?.success() {
            return Ok(encoder);
        }
    }
    bail!("this ffmpeg can't write MP4 videos")
}

/// A video being written.
pub struct Writer {
    frames: Option<SyncSender<Vec<u8>>>,
    /// Written frames come back to be filled again.
    empty: Receiver<Vec<u8>>,
    done: Receiver<Result<()>>,
    cancel: Arc<AtomicBool>,
}

impl Writer {
    pub fn start(
        job: Job,
        encoder: &'static [&'static str],
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (frames, waiting) = mpsc::sync_channel::<Vec<u8>>(WAITING);
        let (back, empty) = mpsc::channel();
        for _ in 0..WAITING {
            let _ = back.send(Vec::new());
        }
        let (tx, done) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(write(&job, encoder, &waiting, &back, &stop));
            wake();
        });
        Self {
            frames: Some(frames),
            empty,
            done,
            cancel,
        }
    }

    /// A buffer for the next frame, when ffmpeg has room for one.
    pub fn buffer(&self) -> Option<Vec<u8>> {
        self.empty.try_recv().ok()
    }

    /// Hands over the next frame: rows from the top, four bytes a pixel.
    pub fn push(&self, frame: Vec<u8>) {
        if let Some(frames) = &self.frames {
            // there is one place for every buffer; an error means writing ended, which `done` tells
            let _ = frames.try_send(frame);
        }
    }

    /// There are no more frames.
    pub fn end(&mut self) {
        self.frames = None;
    }

    /// How it went, once it is over.
    pub fn done(&self) -> Option<Result<()>> {
        match self.done.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("the export stopped"))),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn write(
    job: &Job,
    encoder: &[&str],
    frames: &Receiver<Vec<u8>>,
    back: &mpsc::Sender<Vec<u8>>,
    cancel: &AtomicBool,
) -> Result<()> {
    let song = job.song.canonicalize().context("find the song")?;
    ensure!(
        job.out.canonicalize().ok().as_ref() != Some(&song),
        "that is the song's own file, pick another name"
    );
    let dir = job
        .out
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // a file already there is only replaced by a finished video
    let mut part = tempfile::Builder::new();
    part.prefix(".skratch-").suffix(".mp4");
    // temporary files are private; the video is as open as any new file
    #[cfg(unix)]
    part.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let part = part.tempfile_in(dir).context("write into that folder")?;
    let mut log = tempfile::tempfile().context("keep ffmpeg's messages")?;
    let side = job.shape.cover();
    let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
    command
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"])
        .args(["-s", &format!("{side}x{side}")])
        .args(["-framerate", &FPS.to_string(), "-i", "pipe:0"])
        .args(["-ss", &format!("{:.3}", job.start.max(0.0))])
        .args([
            "-t",
            &format!("{:.3}", f64::from(job.frames) / f64::from(FPS)),
        ])
        .arg("-i")
        .arg(&song)
        .args(["-filter_complex", &job.shape.graph()])
        .args(["-map", "[v]", "-map", "1:a:0", "-c:v"])
        .args(encoder)
        .args(["-colorspace", "bt709", "-color_primaries", "bt709"])
        .args(["-color_trc", "bt709", "-color_range", "tv"])
        .args(["-c:a", "aac", "-b:a", "256k", "-ac", "2"])
        .args(["-map_metadata", "-1", "-map_chapters", "-1"])
        .args(["-metadata", &format!("title={}", job.title)])
        .args(["-metadata", &format!("artist={}", job.artist)])
        .args(["-movflags", "+faststart"])
        .arg(part.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log.try_clone().context("keep ffmpeg's messages")?);
    crate::player::die_with_parent(&mut command);
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().context("start ffmpeg")?;
    let mut pipe = child.stdin.take().context("reach ffmpeg")?;
    let mut count = 0;
    while let Ok(frame) = frames.recv() {
        // ffmpeg gave up: its messages tell why
        if cancel.load(Ordering::Acquire) || pipe.write_all(&frame).is_err() {
            break;
        }
        count += 1;
        let _ = back.send(frame);
    }
    drop(pipe);
    let ended = crate::moving::finish(&mut child, cancel)?;
    if !ended || count != job.frames {
        let mut text = String::new();
        let _ = log.rewind().and_then(|()| log.read_to_string(&mut text));
        let line = text.lines().rfind(|l| !l.trim().is_empty());
        bail!("{}", line.unwrap_or("ffmpeg stopped early").trim());
    }
    part.persist(&job.out).context("keep the video")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn quiet() -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(|| {})
    }

    /// Two seconds of a tone, or `None` without ffmpeg.
    fn song(dir: &Path) -> Option<PathBuf> {
        let song = dir.join("song.wav");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=440:d=2"])
            .arg(&song)
            .status();
        made.is_ok_and(|s| s.success()).then_some(song)
    }

    fn job(song: &Path, out: &Path, shape: Shape) -> Job {
        Job {
            song: song.to_path_buf(),
            title: "A = B; \"C\"".to_owned(),
            artist: "-y".to_owned(),
            start: 0.5,
            frames: 30,
            shape,
            out: out.to_path_buf(),
        }
    }

    /// Hands over `count` frames in one color and gives how it went.
    fn run(job: Job, count: u32) -> Result<()> {
        let side = job.shape.cover() as usize;
        let mut writer = Writer::start(job, encoder().unwrap(), quiet());
        let from = Instant::now();
        let mut sent = 0;
        loop {
            assert!(from.elapsed() < Duration::from_secs(60), "ffmpeg hangs");
            if let Some(result) = writer.done() {
                return result;
            }
            if sent == count {
                writer.end();
            } else if let Some(mut frame) = writer.buffer() {
                frame.clear();
                frame.extend([200, 60, 20, 255].repeat(side * side));
                writer.push(frame);
                sent += 1;
                continue;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn every_shape_is_a_video_with_the_song() {
        let dir = tempfile::tempdir().unwrap();
        let Some(song) = song(dir.path()) else {
            return;
        };
        for shape in Shape::ALL {
            let out = dir.path().join(format!("{}.mp4", shape.name()));
            std::fs::write(&out, "an older file").unwrap();
            run(job(&song, &out, shape), 30).unwrap();
            let info = crate::video::probe(&out).unwrap();
            assert_eq!((info.width, info.height), shape.size());
            assert_eq!(info.fps, FPS as f32);
            let shown = Command::new("ffprobe")
                .args(["-v", "error", "-show_entries"])
                .args(["stream=codec_type,duration,nb_frames:format_tags=title,artist"])
                .args(["-of", "default=nw=1"])
                .arg(&out)
                .output()
                .unwrap();
            let shown = String::from_utf8(shown.stdout).unwrap();
            for part in ["codec_type=audio", "nb_frames=30", "A = B; \"C\"", "=-y"] {
                assert!(shown.contains(part), "{part} not in {shown}");
            }
            for line in shown.lines().filter_map(|l| l.strip_prefix("duration=")) {
                let length: f64 = line.parse().unwrap();
                assert!((length - 1.0).abs() < 0.1, "{length}");
            }
            // the first pixel is the edge, the one in the middle the cover
            let raw = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&out)
                .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
                .output()
                .unwrap()
                .stdout;
            let (w, h) = shape.size();
            let middle = ((h / 2 * w + w / 2) * 3) as usize;
            let near = |at: usize, want: [u8; 3]| {
                let got = &raw[at..at + 3];
                let off = got.iter().zip(want).map(|(a, b)| a.abs_diff(b)).max();
                assert!(off <= Some(6), "{shape:?} at {at}: {got:?} for {want:?}");
            };
            near(middle, [200, 60, 20]);
            let edge = if shape == Shape::Square {
                [200, 60, 20]
            } else {
                [100, 30, 10]
            };
            near(0, edge);
        }
    }

    #[test]
    fn a_stopped_or_refused_export_leaves_everything_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let Some(song) = song(dir.path()) else {
            return;
        };
        let before = std::fs::read(&song).unwrap();
        assert!(run(job(&song, &song, Shape::Square), 0).is_err());
        assert_eq!(std::fs::read(&song).unwrap(), before);
        // too few frames, as when it is stopped
        let out = dir.path().join("out.mp4");
        assert!(run(job(&song, &out, Shape::Square), 5).is_err());
        // dropped while it runs
        let writer = Writer::start(job(&song, &out, Shape::Square), encoder().unwrap(), quiet());
        drop(writer);
        let from = Instant::now();
        while std::fs::read_dir(dir.path()).unwrap().count() > 1 {
            assert!(from.elapsed() < Duration::from_secs(20), "files are left");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
