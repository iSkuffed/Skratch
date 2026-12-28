//! Loudness of a track over time: the low end for the halo on the Now playing page, the
//! overall level for the waveform in the player bar, and the spectrum for the visualizer.
//! Decoding the whole file up front (a second or two) keeps this independent of mpv.
use eframe::egui;
use std::{
    cell::RefCell,
    f32::consts::TAU,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Instant,
};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    errors::Error,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

/// Samples of the envelope per second of audio.
pub const RATE: f32 = 30.0;

/// Cut-off of the low-pass filter that isolates kick and bass.
const BASS_HZ: f32 = 150.0;

/// Bars in the visualizer's spectrum, log-spaced from `LOW_HZ` to `HIGH_HZ`.
pub const BANDS: usize = 48;
const LOW_HZ: f32 = 40.0;
const HIGH_HZ: f32 = 16_000.0;
/// Samples per Fourier transform (a power of two).
const FFT: usize = 2048;

/// What one decoding pass learns about a track, one value (0 to 1) every `1 / RATE` seconds.
pub struct Analysis {
    pub bass: Vec<f32>,
    /// Overall loudness, for the waveform.
    pub peaks: Vec<f32>,
    /// `BANDS` values (0 to 255) per step, low to high pitch.
    pub bands: Vec<u8>,
}

static TWIDDLES: OnceLock<Vec<(f32, f32)>> = OnceLock::new();

/// In-place radix-2 Fourier transform; the length must be a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // the rotation of every stage, computed once: stage `len` starts at `len / 2 - 1`
    let twiddles = TWIDDLES.get_or_init(|| {
        let mut table = Vec::with_capacity(FFT);
        let mut len = 2;
        while len <= FFT {
            let step = -TAU / len as f32;
            table.extend((0..len / 2).map(|k| (step * k as f32).sin_cos()));
            len <<= 1;
        }
        table
    });
    let mut len = 2;
    while len <= n {
        let stage = &twiddles[len / 2 - 1..len - 1];
        for start in (0..n).step_by(len) {
            for (k, &(sin, cos)) in stage.iter().enumerate() {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
            }
        }
        len <<= 1;
    }
}

/// Turns the latest `FFT` samples into `BANDS` levels in dB, rising ~4.5 dB per octave to make
/// up for the way music falls off towards the treble.
fn spectrum(history: &[f32], rate: f32, window: &[f32], out: &mut [f32; BANDS]) {
    let mut re = vec![0.0f32; FFT];
    let mut im = vec![0.0f32; FFT];
    let take = history.len().min(FFT);
    for (i, s) in history[history.len() - take..].iter().enumerate() {
        re[i] = s * window[i];
    }
    fft(&mut re, &mut im);
    let hz = rate / FFT as f32;
    let ratio = (HIGH_HZ.min(rate / 2.0) / LOW_HZ).powf(1.0 / BANDS as f32);
    for (b, level) in out.iter_mut().enumerate() {
        let lo = LOW_HZ * ratio.powi(b as i32);
        let hi = lo * ratio;
        let first = ((lo / hz) as usize).max(1);
        let last = ((hi / hz).ceil() as usize).clamp(first + 1, FFT / 2);
        let power = (first..last)
            .map(|k| re[k] * re[k] + im[k] * im[k])
            .sum::<f32>()
            / (last - first) as f32;
        let tilt = 4.5 * (lo / 1000.0).log2();
        *level = 10.0 * (power / (FFT * FFT) as f32 + 1e-12).log10() + tilt;
    }
}

/// Scales so the loud parts reach 1 whatever the mastering level.
fn normalise(values: &[f32]) -> Vec<f32> {
    let mut sorted = values.to_vec();
    let at = sorted.len() * 95 / 100;
    let top = (*sorted.select_nth_unstable_by(at, f32::total_cmp).1).max(1e-4);
    values.iter().map(|v| (v / top).min(1.0)).collect()
}

/// Turns decoded samples into the envelopes of an `Analysis`.
struct Meter {
    window: Vec<f32>,
    history: Vec<f32>,
    decibels: Vec<f32>,
    energy: Vec<f32>,
    loudness: Vec<f32>,
    low: f32,
    sum: f32,
    full: f32,
    count: usize,
}

impl Meter {
    fn new() -> Self {
        Self {
            window: (0..FFT)
                .map(|i| 0.5 - 0.5 * (TAU * i as f32 / FFT as f32).cos())
                .collect(),
            history: Vec::new(),
            decibels: Vec::new(),
            energy: Vec::new(),
            loudness: Vec::new(),
            low: 0.0,
            sum: 0.0,
            full: 0.0,
            count: 0,
        }
    }

    /// Takes interleaved samples of `channels` at `rate` Hz.
    fn feed(&mut self, rate: f32, channels: usize, samples: &[f32]) {
        let alpha = 1.0 - (-TAU * BASS_HZ / rate).exp();
        let step = (rate / RATE) as usize;
        for frame in samples.chunks_exact(channels.max(1)) {
            let mono = frame.iter().sum::<f32>() / channels as f32;
            self.low += alpha * (mono - self.low);
            self.sum += self.low * self.low;
            self.full += mono * mono;
            self.count += 1;
            self.history.push(mono);
            if self.count >= step {
                let count = self.count as f32;
                self.energy.push((self.sum / count).sqrt());
                self.loudness.push((self.full / count).sqrt());
                (self.sum, self.count, self.full) = (0.0, 0, 0.0);
                if self.history.len() > 2 * FFT {
                    self.history.drain(..self.history.len() - FFT);
                }
                let mut bands = [0.0; BANDS];
                spectrum(&self.history, rate, &self.window, &mut bands);
                self.decibels.extend(bands);
            }
        }
    }

    fn finish(self) -> Option<Analysis> {
        if self.energy.is_empty() {
            return None;
        }
        // the loud parts reach the top of the bars; 38 dB below them is the floor
        let top = percentile(&self.decibels, self.decibels.len() * 97 / 100);
        let bands = self
            .decibels
            .iter()
            .map(|db| (((db - top) / 38.0 + 1.0).clamp(0.0, 1.0) * 255.0) as u8)
            .collect();
        // square the bass for punch; the waveform gets a square root so quiet passages still show
        Some(Analysis {
            bands,
            bass: normalise(&self.energy).into_iter().map(|e| e * e).collect(),
            peaks: normalise(&self.loudness)
                .into_iter()
                .map(f32::sqrt)
                .collect(),
        })
    }
}

/// Selects by the same bit order as total_cmp, keeping the samples in time order.
fn percentile(values: &[f32], mut at: usize) -> f32 {
    const SIGN: u32 = 1 << 31;
    let mut prefix = 0;
    let mut mask = 0;
    for shift in [24, 16, 8, 0] {
        let mut counts = [0; 256];
        for value in values {
            let bits = value.to_bits();
            let key = if bits & SIGN == 0 { bits ^ SIGN } else { !bits };
            if key & mask == prefix {
                counts[((key >> shift) & 255) as usize] += 1;
            }
        }
        for (byte, count) in counts.into_iter().enumerate() {
            if at < count {
                prefix |= (byte as u32) << shift;
                break;
            }
            at -= count;
        }
        mask |= 255 << shift;
    }
    f32::from_bits(if prefix & SIGN == 0 {
        !prefix
    } else {
        prefix ^ SIGN
    })
}

/// Decodes the whole file, or `None` if it can't be decoded. Files the built-in decoder does
/// not know (Matroska, WebM) are decoded by ffmpeg instead.
pub fn analyse(path: &Path) -> Option<Analysis> {
    analyse_until(path, &AtomicBool::new(false))
}

fn analyse_until(path: &Path, stopped: &AtomicBool) -> Option<Analysis> {
    let analysis = analyse_with_symphonia(path, stopped).or_else(|| {
        if stopped.load(Ordering::Relaxed) {
            return None;
        }
        analyse_with_ffmpeg(path, stopped)
    });
    analysis.filter(|_| !stopped.load(Ordering::Relaxed))
}

// The streaming fallback checks between blocks and reaps ffmpeg when the track changes.
fn analyse_with_ffmpeg(path: &Path, stopped: &AtomicBool) -> Option<Analysis> {
    let mut command = Command::new(crate::tools::ffmpeg_tool("ffmpeg"));
    command
        .args(["-v", "quiet", "-nostdin", "-i"])
        .arg(path.canonicalize().ok()?)
        .args(["-vn", "-sn", "-ac", "1", "-ar", "44100", "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().ok()?;
    let mut pipe = child.stdout.take().expect("piped stdout");
    let mut bytes = vec![0; 1 << 16];
    let (mut held, mut samples) = (0, Vec::new());
    let mut meter = Meter::new();
    let complete = loop {
        if stopped.load(Ordering::Relaxed) {
            break false;
        }
        let read = match pipe.read(&mut bytes[held..]) {
            Ok(0) => break true,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        };
        let end = held + read;
        let whole = end / 4 * 4;
        samples.clear();
        samples.extend(
            bytes[..whole]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        );
        meter.feed(44_100.0, 1, &samples);
        bytes.copy_within(whole..end, 0);
        held = end - whole;
    };
    if !complete {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    if !complete || !status.success() || stopped.load(Ordering::Relaxed) {
        return None;
    }
    meter.finish()
}

fn analyse_with_symphonia(path: &Path, stopped: &AtomicBool) -> Option<Analysis> {
    if stopped.load(Ordering::Relaxed) {
        return None;
    }
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let stream = MediaSourceStream::new(
        Box::new(std::fs::File::open(path).ok()?),
        Default::default(),
    );
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let track_id = track.id;
    let params = track.codec_params.as_ref()?.audio()?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .ok()?;

    let mut samples = Vec::new();
    let mut meter = Meter::new();
    while !stopped.load(Ordering::Relaxed) {
        let Ok(Some(packet)) = format.next_packet() else {
            break;
        };
        if packet.track_id != track_id {
            continue;
        }
        let buffer = match decoder.decode(&packet) {
            Ok(buffer) => buffer,
            Err(Error::IoError(_) | Error::DecodeError(_)) => continue,
            Err(_) => break,
        };
        buffer.copy_to_vec_interleaved(&mut samples);
        meter.feed(
            buffer.spec().rate() as f32,
            buffer.spec().channels().count(),
            &samples,
        );
    }
    if stopped.load(Ordering::Relaxed) {
        return None;
    }
    meter.finish()
}

/// The smoothed bass level `dt` seconds later, when the music is at `target`.
fn follow(pulse: f32, target: f32, dt: f32) -> f32 {
    let rate = if target > pulse { 40.0 } else { 5.0 };
    pulse + (target - pulse) * (1.0 - (-rate * dt).exp())
}

/// What `Reactive::level` would give at each of `count` frames, `fps` a second, from `start`
/// seconds on.
pub fn beats(bass: &[f32], start: f64, fps: u32, count: u32) -> Vec<f32> {
    let fps = f64::from(fps);
    // from a second before, so it starts as if the song had been playing
    let before = start.min(1.0) * fps;
    let mut pulse = 0.0;
    let mut all = (0..before as u32 + count).map(|i| {
        let at = start + (f64::from(i) - before.floor()) / fps;
        let target = bass.get((at.max(0.0) * f64::from(RATE)) as usize);
        pulse = follow(pulse, target.copied().unwrap_or(0.0), 1.0 / fps as f32);
        pulse
    });
    all.by_ref().take(before as usize).for_each(drop);
    all.collect()
}

/// One revision of a track's waveform and the maxima for its recently used bar counts.
#[derive(Default)]
pub struct Waveform {
    samples: Vec<f32>,
    bars: RefCell<Vec<(usize, Arc<[f32]>)>>,
}

impl Waveform {
    pub fn new(samples: Vec<f32>) -> Self {
        Self {
            samples,
            ..Self::default()
        }
    }

    pub fn bars(
        &self,
        count: usize,
        compute: impl FnOnce(&[f32], usize) -> Arc<[f32]>,
    ) -> Arc<[f32]> {
        let mut bars = self.bars.borrow_mut();
        if let Some(i) = bars.iter().position(|entry| entry.0 == count) {
            let entry = bars.remove(i);
            let maxima = Arc::clone(&entry.1);
            bars.push(entry);
            return maxima;
        }
        let maxima = compute(&self.samples, count);
        // the regular and mini bars can both be alive, including while a window resizes
        if bars.len() == 4 {
            bars.remove(0);
        }
        bars.push((count, Arc::clone(&maxima)));
        maxima
    }
}

/// Follows the bass of whatever is playing, smoothed so a beat snaps up and then falls away.
pub struct Reactive {
    rx: Receiver<Analysis>,
    track: Option<PathBuf>,
    stopped: Arc<AtomicBool>,
    levels: Vec<f32>,
    peaks: Waveform,
    bands: Vec<u8>,
    /// The last position mpv reported and when it arrived, so time can run between reports.
    anchor: (f64, Instant),
    pulse: f32,
}

impl Default for Reactive {
    fn default() -> Self {
        let (_, rx) = mpsc::channel();
        Self {
            rx,
            track: None,
            stopped: Arc::default(),
            levels: Vec::new(),
            peaks: Waveform::default(),
            bands: Vec::new(),
            anchor: (0.0, Instant::now()),
            pulse: 0.0,
        }
    }
}

impl Drop for Reactive {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

impl Reactive {
    /// Starts analysing `path` if it is not the current track, and collects a finished analysis.
    pub fn track(&mut self, ctx: &egui::Context, path: &Path) {
        if self.track.as_deref() != Some(path) {
            self.track = Some(path.to_path_buf());
            self.stopped.store(true, Ordering::Relaxed);
            self.stopped = Arc::default();
            // a separate channel for each job keeps even an old result for this path out
            let (tx, rx) = mpsc::channel();
            self.rx = rx;
            self.levels.clear();
            self.peaks = Waveform::default();
            self.bands.clear();
            let (path, ctx) = (path.to_path_buf(), ctx.clone());
            let stopped = Arc::clone(&self.stopped);
            std::thread::spawn(move || {
                if let Some(analysis) = analyse_until(&path, &stopped)
                    && tx.send(analysis).is_ok()
                {
                    ctx.request_repaint();
                }
            });
        }
        if let Ok(analysis) = self.rx.try_recv() {
            self.levels = analysis.bass;
            self.peaks = Waveform::new(analysis.peaks);
            self.bands = analysis.bands;
        }
    }

    /// The whole track's loudness for the waveform; empty until the analysis finishes, or for
    /// formats the decoder lacks.
    pub fn peaks(&self) -> &Waveform {
        &self.peaks
    }

    /// The spectrum (0 to 1 per band) at the current moment, or `None` before the analysis is
    /// done. Blends the two nearest steps so motion stays smooth at any frame rate.
    pub fn spectrum(&self) -> Option<[f32; BANDS]> {
        let at = self.now() * RATE as f64;
        let (i, mix) = (at as usize, at.fract() as f32);
        let frame = |i: usize| self.bands.get(i * BANDS..(i + 1) * BANDS);
        let (a, b) = (frame(i)?, frame(i + 1).unwrap_or(frame(i)?));
        let mut out = [0.0; BANDS];
        for (k, v) in out.iter_mut().enumerate() {
            *v = (f32::from(a[k]) * (1.0 - mix) + f32::from(b[k]) * mix) / 255.0;
        }
        Some(out)
    }

    /// The playback position, running on between the player's reports.
    pub fn now(&self) -> f64 {
        self.anchor.0 + self.anchor.1.elapsed().as_secs_f64().min(0.5)
    }

    /// The smoothed bass level (0 to 1) for this frame, and whether the next one's will differ.
    /// Until the analysis finishes, or for formats the decoder lacks, the level stays at zero.
    pub fn level(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        position: f64,
        playing: bool,
    ) -> (f32, bool) {
        self.track(ctx, path);
        if position != self.anchor.0 {
            self.anchor = (position, Instant::now());
        }
        let now = self.now();
        let target = match self.levels.get((now * RATE as f64) as usize) {
            Some(level) if playing => *level,
            _ => 0.0,
        };
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        self.pulse = follow(self.pulse, target, dt);
        (self.pulse, self.pulse > 0.01 || target > 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beats_start_as_if_the_song_was_playing() {
        // half a second of bass in every second
        let bass: Vec<f32> = (0..300).map(|i| (i % 30 < 15) as u8 as f32).collect();
        let all = beats(&bass, 0.0, 30, 300);
        let part = beats(&bass, 4.2, 30, 60);
        assert_eq!((all.len(), part.len()), (300, 60));
        assert!(all[14] > 0.95 && all[29] < 0.2);
        for (a, b) in all[126..].iter().zip(&part) {
            assert!((a - b).abs() < 0.02, "{a} against {b}");
        }
    }

    /// One second of a loud 60 Hz tone followed by one second of silence, as a 16-bit mono WAV.
    fn wav() -> Vec<u8> {
        let rate = 22050u32;
        let data: Vec<u8> = (0..rate * 2)
            .flat_map(|i| {
                let tone = (i as f32 / rate as f32 * 60.0 * TAU).sin() * 20000.0;
                (if i < rate { tone as i16 } else { 0 }).to_le_bytes()
            })
            .collect();
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data.len() as u32).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 1, 0]);
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    #[test]
    fn switching_back_starts_a_new_analysis_job() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.wav");
        let b = dir.path().join("b.wav");
        std::fs::write(&a, wav()).unwrap();
        let mut reactive = Reactive::default();
        reactive.track(&ctx, &a);
        let old = Arc::clone(&reactive.stopped);
        reactive.track(&ctx, &b);
        assert!(old.load(Ordering::Relaxed));
        assert!(analyse_until(&a, &old).is_none());
        reactive.track(&ctx, &a);
        assert!(!Arc::ptr_eq(&old, &reactive.stopped));
        assert!(analyse_until(&a, &reactive.stopped).is_some());
    }

    #[test]
    fn follows_the_bass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        std::fs::write(&path, wav()).unwrap();
        let analysis = analyse(&path).expect("decodes");
        let (levels, peaks) = (analysis.bass, analysis.peaks);
        // the 60 Hz tone sits in the lowest bars, the silent half in none
        let band = |t: usize, b: usize| analysis.bands[t * BANDS + b];
        let tone = (0..6).map(|b| band(10, b)).max().unwrap();
        assert!(tone > 200, "tone: {tone}");
        assert!(band(10, BANDS - 1) < 60, "treble: {}", band(10, BANDS - 1));
        assert!(band(50, 0) < 5, "silence: {}", band(50, 0));
        assert!((55..=65).contains(&levels.len()), "{}", levels.len());
        assert!(levels[10] > 0.8, "loud half: {}", levels[10]);
        assert!(levels[50] < 0.05, "silent half: {}", levels[50]);
        assert!(
            peaks[10] > 0.8 && peaks[50] < 0.05,
            "{} {}",
            peaks[10],
            peaks[50]
        );
    }
}

#[cfg(test)]
mod equivalence {
    use super::*;

    /// The transform as it was before the rotations were cached.
    fn direct_fft(re: &mut [f32], im: &mut [f32]) {
        let n = re.len();
        let mut j = 0;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = -TAU / len as f32;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (sin, cos) = (step * k as f32).sin_cos();
                    let (a, b) = (start + k, start + k + len / 2);
                    let (tr, ti) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                    (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                    (re[a], im[a]) = (re[a] + tr, im[a] + ti);
                }
            }
            len <<= 1;
        }
    }

    fn noise(count: usize, mut seed: u32) -> Vec<f32> {
        (0..count)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn cached_rotations_give_the_same_transform_to_rounding() {
        for n in [2, 8, 256, FFT] {
            let (mut re, mut im) = (noise(n, 7), noise(n, 99));
            let (mut direct_re, mut direct_im) = (re.clone(), im.clone());
            fft(&mut re, &mut im);
            direct_fft(&mut direct_re, &mut direct_im);
            let scale = direct_re
                .iter()
                .chain(&direct_im)
                .fold(0.0_f32, |m, v| m.max(v.abs()));
            for (a, b) in re.iter().chain(&im).zip(direct_re.iter().chain(&direct_im)) {
                // a few units in the last place; the bars store whole steps of 1/255
                assert!((a - b).abs() <= scale * 1e-5, "{a} against {b} at size {n}");
            }
        }
    }

    #[test]
    fn spectrum_percentile_matches_sorting_bit_for_bit() {
        for count in [1, 4, 48, 100, 16_003] {
            let mut values = noise(count, 17);
            values.extend([
                f32::NEG_INFINITY,
                -0.0,
                0.0,
                f32::INFINITY,
                f32::NAN,
                -f32::NAN,
            ]);
            let mut sorted = values.clone();
            sorted.sort_by(f32::total_cmp);
            for at in [
                0,
                values.len() / 2,
                values.len() * 97 / 100,
                values.len() - 1,
            ] {
                assert_eq!(percentile(&values, at).to_bits(), sorted[at].to_bits());
            }
        }
    }

    #[test]
    fn selecting_the_percentile_matches_sorting() {
        for count in [1, 2, 7, 100, 4097] {
            let values: Vec<f32> = noise(count, count as u32)
                .iter()
                .map(|v| v.abs() * 3.0)
                .collect();
            let mut sorted = values.clone();
            sorted.sort_by(f32::total_cmp);
            let top = sorted[sorted.len() * 95 / 100].max(1e-4);
            let sorted_way: Vec<f32> = values.iter().map(|v| (v / top).min(1.0)).collect();
            let selected_way = normalise(&values);
            assert!(
                sorted_way
                    .iter()
                    .zip(&selected_way)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
    }
}
