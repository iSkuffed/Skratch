//! Tags and covers for video containers (Matroska, WebM) that lofty cannot read or write, and
//! the audio of any file the decoder lacks, all through ffmpeg. Edits go to a temporary copy
//! the caller swaps in, like every other edit.
use crate::{model::MetadataEdit, tools::ffmpeg_tool};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::Read,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

/// How long ffprobe, or a cover dump, may take before it is given up on.
const PROBE_LIMIT: Duration = Duration::from_secs(60);
/// ...and a copy of a whole file with new tags.
const REMUX_LIMIT: Duration = Duration::from_secs(30 * 60);
/// The biggest picture taken out of a file as its cover.
const MAX_COVER: u64 = 16 << 20;

/// What a file's own tags say.
#[derive(Default)]
pub struct Tags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration: f64,
    pub cover: Option<Vec<u8>>,
}

fn run<S: AsRef<std::ffi::OsStr>>(program: &str, args: &[S]) -> Command {
    let mut command = Command::new(ffmpeg_tool(program));
    command
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    crate::tools::hide_window(&mut command);
    command
}

/// Runs `command` to the end, killing it if it takes longer than `limit`.
fn capture(mut command: Command, limit: Duration) -> Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start ffmpeg or ffprobe")?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().context("wait for ffmpeg or ffprobe")? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("ffmpeg or ffprobe took too long");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok((
        status,
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    ))
}

fn probe_json(path: &Path, entries: &[&str]) -> Result<Value> {
    let full = path.canonicalize().context("find the file")?;
    let mut args: Vec<std::ffi::OsString> = vec!["-v".into(), "error".into()];
    for entry in entries {
        args.extend(["-show_entries".into(), (*entry).into()]);
    }
    args.extend(["-of".into(), "json".into(), full.into()]);
    let (status, stdout, _) = capture(run("ffprobe", &args), PROBE_LIMIT)?;
    ensure!(status.success(), "ffprobe could not read the file");
    serde_json::from_slice(&stdout).context("read ffprobe's answer")
}

/// A tag by name, whatever the case the container stored it in.
fn tag<'a>(tags: &'a Value, name: &str) -> Option<&'a str> {
    tags.as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// "3" or "3/12" as 3.
fn number(text: Option<&str>) -> Option<u32> {
    text?.split('/').next()?.trim().parse().ok()
}

pub fn parse_tags(json: &Value) -> Tags {
    let tags = &json["format"]["tags"];
    let text = |name: &str| tag(tags, name).unwrap_or_default().to_owned();
    Tags {
        title: text("title"),
        artist: text("artist"),
        album: text("album"),
        album_artist: text("album_artist"),
        genre: text("genre"),
        // "2019", or a full date like "2019-03-08" (yt-dlp writes "20190308")
        year: tag(tags, "date")
            .or_else(|| tag(tags, "year"))
            .and_then(|date| date.get(..4))
            .and_then(|year| year.parse().ok()),
        track_number: number(tag(tags, "track")),
        disc_number: number(tag(tags, "disc")),
        duration: json["format"]["duration"]
            .as_str()
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or(0.0),
        cover: None,
    }
}

/// A file attached to a Matroska container: stream `index`, whether it is a cover picture, and
/// whether ffmpeg counts it an attachment (a picture it can decode is shown as a video stream).
#[derive(Debug, PartialEq)]
struct Attached {
    index: u64,
    cover: bool,
    plain: bool,
}

fn attachments(json: &Value) -> Vec<Attached> {
    json["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|stream| {
            let name = tag(&stream["tags"], "filename")?;
            let mime = tag(&stream["tags"], "mimetype").unwrap_or_default();
            let plain = stream["codec_type"] == "attachment";
            // a real video stream can carry a filename tag too: only a picture ffmpeg marks as
            // attached art is a cover
            let picture = stream["disposition"]["attached_pic"].as_i64().unwrap_or(0) != 0;
            Some(Attached {
                index: stream["index"].as_u64()?,
                cover: if plain {
                    name.to_ascii_lowercase().starts_with("cover") || mime.starts_with("image/")
                } else {
                    picture
                },
                plain,
            })
        })
        .collect()
}

/// Reads the tags, and the cover attachment when there is one.
pub fn read(path: &Path) -> Result<Tags> {
    let json = probe_json(
        path,
        &[
            "format=duration:format_tags",
            "stream=index,codec_type:stream_tags=filename,mimetype:stream_disposition=attached_pic",
        ],
    )?;
    let mut tags = parse_tags(&json);
    if let Some(found) = attachments(&json).into_iter().find(|a| a.cover) {
        tags.cover = dump_attachment(path, &found);
    }
    Ok(tags)
}

fn dump_attachment(path: &Path, found: &Attached) -> Option<Vec<u8>> {
    let out = tempfile::Builder::new()
        .prefix("skratch-cover-")
        .suffix(".png")
        .tempfile()
        .ok()?;
    let full = path.canonicalize().ok()?;
    if found.plain {
        let specifier = format!("-dump_attachment:{}", found.index);
        // ffmpeg then complains it has no output file; the attachment is written all the same
        let _ = capture(
            run(
                "ffmpeg",
                &[
                    "-y".as_ref(),
                    std::ffi::OsStr::new(&specifier),
                    out.path().as_os_str(),
                    "-i".as_ref(),
                    full.as_os_str(),
                ],
            ),
            PROBE_LIMIT,
        );
    } else {
        let map = format!("0:{}", found.index);
        let _ = capture(
            run(
                "ffmpeg",
                &[
                    "-y".as_ref(),
                    "-i".as_ref(),
                    full.as_os_str(),
                    "-map".as_ref(),
                    std::ffi::OsStr::new(&map),
                    "-frames:v".as_ref(),
                    "1".as_ref(),
                    "-update".as_ref(),
                    "1".as_ref(),
                    out.path().as_os_str(),
                ],
            ),
            PROBE_LIMIT,
        );
    }
    if std::fs::metadata(out.path()).ok()?.len() > MAX_COVER {
        return None;
    }
    std::fs::read(out.path())
        .ok()
        .filter(|bytes| image_type(bytes).is_some())
}

/// The MIME type and a file name for a picture ffmpeg can attach, from its first bytes.
fn image_type(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(("image/png", "cover.png"))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "cover.jpg"))
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "cover.webp"))
    } else {
        None
    }
}

/// Copies `source` to `output` with new tags, and optionally a new cover, without re-encoding.
/// `cover`: `None` leaves the pictures as they are, `Some(None)` takes the cover out, and
/// `Some(Some(image))` replaces it.
fn remux(
    source: &Path,
    output: &Path,
    tags: &[(&str, String)],
    cover: Option<Option<&[u8]>>,
) -> Result<()> {
    let full = source.canonicalize().context("find the file")?;
    let mut args: Vec<std::ffi::OsString> = vec![
        "-v".into(),
        "error".into(),
        "-xerror".into(),
        "-y".into(),
        "-i".into(),
        full.into(),
        "-map".into(),
        "0".into(),
    ];
    let mut image = None;
    if let Some(new) = cover {
        ensure!(
            output
                .extension()
                .is_none_or(|e| !e.eq_ignore_ascii_case("webm")),
            "WebM files cannot hold a cover"
        );
        let json = probe_json(
            source,
            &[
                "stream=index,codec_type:stream_tags=filename,mimetype:stream_disposition=attached_pic",
            ],
        )?;
        let all = attachments(&json);
        for old in all.iter().filter(|a| a.cover) {
            args.extend(["-map".into(), format!("-0:{}", old.index).into()]);
        }
        if let Some(bytes) = new {
            let kept = all.iter().filter(|a| a.plain && !a.cover).count();
            let (mime, name) =
                image_type(bytes).context("the cover is not a PNG, JPEG or WebP picture")?;
            let file = tempfile::Builder::new()
                .prefix("skratch-cover-")
                .suffix(name)
                .tempfile()
                .context("write the cover for ffmpeg")?;
            std::fs::write(file.path(), bytes)?;
            args.extend(["-attach".into(), file.path().into()]);
            args.extend([
                format!("-metadata:s:t:{kept}").into(),
                format!("mimetype={mime}").into(),
                format!("-metadata:s:t:{kept}").into(),
                format!("filename={name}").into(),
            ]);
            image = Some(file);
        }
    }
    args.extend(["-c".into(), "copy".into()]);
    for (key, value) in tags {
        args.extend(["-metadata".into(), format!("{key}={value}").into()]);
    }
    args.push(output.into());
    let (status, _, problems) = capture(run("ffmpeg", &args), REMUX_LIMIT)?;
    drop(image);
    // ffmpeg can exit cleanly after dropping the damaged part of a file it could not read, and
    // the copy would then replace the original
    if !status.success() || !problems.iter().all(u8::is_ascii_whitespace) {
        let _ = std::fs::remove_file(output);
        bail!(
            "ffmpeg could not copy the file cleanly: {}",
            String::from_utf8_lossy(&problems).trim()
        );
    }
    // the copy is about to replace the original, so make sure it is on the disk first
    std::fs::OpenOptions::new()
        .write(true)
        .open(output)
        .and_then(|file| file.sync_all())
        .context("save the changed copy")?;
    Ok(())
}

/// Writes `edit`'s tags into `output`, a copy of `source`.
pub fn write_tags(source: &Path, output: &Path, edit: &MetadataEdit) -> Result<()> {
    let number = |value: Option<u32>| value.map(|n| n.to_string()).unwrap_or_default();
    remux(
        source,
        output,
        &[
            ("title", edit.title.clone()),
            ("artist", edit.artist.clone()),
            ("album", edit.album.clone()),
            ("album_artist", edit.album_artist.clone()),
            ("genre", edit.genre.clone()),
            ("date", number(edit.year)),
            // some files keep the year under a tag of its own; an empty value removes it
            ("year", String::new()),
            ("track", number(edit.track_number)),
            ("disc", number(edit.disc_number)),
        ],
        None,
    )
}

/// Puts `image` (or, with `None`, nothing) in as the cover of `output`, a copy of `source`.
pub fn write_cover(source: &Path, output: &Path, image: Option<&[u8]>) -> Result<()> {
    remux(source, output, &[], Some(image))
}

/// Decodes a file's sound to mono 32-bit samples at `rate` and hands them over in blocks.
pub fn decode(path: &Path, rate: u32, mut block: impl FnMut(&[f32])) -> Option<()> {
    let full = path.canonicalize().ok()?;
    let rate = rate.to_string();
    let mut command = Command::new(ffmpeg_tool("ffmpeg"));
    command
        .args(["-v", "quiet", "-nostdin", "-i"])
        .arg(&full)
        .args(["-vn", "-sn", "-ac", "1", "-ar", &rate, "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::tools::hide_window(&mut command);
    let mut child = command.spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let mut bytes = vec![0u8; 1 << 16];
    let (mut held, mut samples, mut total) = (0, Vec::new(), 0usize);
    loop {
        let read = match pipe.read(&mut bytes[held..]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        };
        let end = held + read;
        let whole = end / 4 * 4;
        total += whole / 4;
        samples.clear();
        samples.extend(
            bytes[..whole]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        );
        block(&samples);
        bytes.copy_within(whole..end, 0);
        held = end - whole;
    }
    // a decode that failed part way, or found no sound, is not an analysis of the file
    let status = child.wait().ok()?;
    (status.success() && total > 0).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_found_whatever_their_case() {
        let json: Value = serde_json::from_str(
            r#"{"format":{"duration":"185.2","tags":{"TITLE":"Narcotics","ARTIST":"Juice WRLD","DATE":"20190308","track":"3/12"}}}"#,
        )
        .unwrap();
        let tags = parse_tags(&json);
        assert_eq!(
            (tags.title.as_str(), tags.artist.as_str()),
            ("Narcotics", "Juice WRLD")
        );
        assert_eq!((tags.year, tags.track_number), (Some(2019), Some(3)));
        assert!((tags.duration - 185.2).abs() < 1e-9);
    }

    #[test]
    fn only_image_attachments_count_as_covers() {
        let json: Value = serde_json::from_str(
            r#"{"streams":[{"index":2,"codec_type":"attachment","tags":{"filename":"font.ttf","mimetype":"font/ttf"}},
                           {"index":3,"codec_type":"attachment","tags":{"filename":"cover.jpg","mimetype":"image/jpeg"}}]}"#,
        )
        .unwrap();
        assert_eq!(
            attachments(&json),
            vec![
                Attached {
                    index: 2,
                    cover: false,
                    plain: true
                },
                Attached {
                    index: 3,
                    cover: true,
                    plain: true
                }
            ]
        );
    }
}
