//! Spotify links. Spotify's own audio is DRM-protected and cannot be saved, so spotDL reads the
//! playlist, finds each song on YouTube, downloads it and writes Spotify's tags and cover into the
//! file. Skratch only runs it and moves each finished song into the library.
use super::{
    DownloadEvent, DownloadRequest, EventSink, JobControl, MAX_LOG_LINE_BYTES, bounded_text,
    configure_process_group, playable_audio_path, publish, staged_output,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::Arc,
};
use tempfile::TempDir;
use url::Url;

/// A link to a song, album or playlist on Spotify's web player.
pub fn is_link(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.eq_ignore_ascii_case("open.spotify.com"))
        })
        .unwrap_or(false)
}

/// A link to one song, not an album or a playlist (`/track/ID`, or `/intl-de/track/ID`).
pub fn is_track(url: &str) -> bool {
    Url::parse(url).ok().is_some_and(|url| {
        let mut parts = url.path_segments().into_iter().flatten();
        let first = parts.next();
        let first = if first.is_some_and(|part| part.starts_with("intl-")) {
            parts.next()
        } else {
            first
        };
        first == Some("track")
    })
}

/// "Artist, Other - Song", the name spotDL gives the file (before it takes out what a file name
/// cannot hold).
fn stem(song: &Value) -> String {
    let artists: Vec<&str> = song["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    format!(
        "{} - {}",
        artists.join(", "),
        song["name"].as_str().unwrap_or_default()
    )
}

/// Letters and digits only, so names compare equal whatever spotDL did to the punctuation.
fn norm(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `Downloaded "Artist - Song": https://...` is what spotDL prints when a song is complete.
fn downloaded_name(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("Downloaded \"")?;
    Some(&rest[..rest.rfind("\":")?])
}

/// `5/10 complete`
fn progress(line: &str) -> Option<(u32, u32)> {
    let (done, total) = line.strip_suffix(" complete")?.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

pub(super) fn run(
    (spotdl, ffmpeg): (PathBuf, PathBuf),
    request: DownloadRequest,
    url: Url,
    destination: PathBuf,
    stage: TempDir,
    control: Arc<JobControl>,
    events: EventSink,
) -> Result<DownloadEvent> {
    ensure!(!control.is_cancelled(), "download cancelled");
    let stage = fs::canonicalize(stage.path()).context("resolve temporary download directory")?;
    let collection = request.playlist && !is_track(url.as_str());

    events.log("Reading the Spotify link...".into());
    let list = stage.join("list.spotdl");
    let mut command = Command::new(&spotdl);
    command
        .arg("save")
        .arg(url.as_str())
        .arg("--save-file")
        .arg(&list);
    let (_, tail) = run_command(command, &control, &mut |_| {})?;
    ensure!(!control.is_cancelled(), "download cancelled");
    let mut songs: Vec<Value> = fs::read_to_string(&list)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .with_context(|| format!("spotDL could not read the link: {}", last_line(&tail)))?;
    ensure!(!songs.is_empty(), "the Spotify link has no songs");
    let title = songs[0]["list_name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if !collection {
        songs.truncate(1);
    }
    let stems: Vec<String> = songs.iter().map(stem).collect();
    let known: HashSet<String> = request
        .skip
        .iter()
        .flatten()
        .map(|name| norm(name))
        .collect();
    let wanted: Vec<&Value> = songs
        .iter()
        .zip(&stems)
        .filter(|(_, stem)| !known.contains(&norm(stem)))
        .map(|(song, _)| song)
        .collect();
    let skipped = songs.len() - wanted.len();
    let done = |saved: usize, published: &HashMap<String, String>| DownloadEvent::PlaylistDone {
        saved,
        total: songs.len(),
        skipped,
        title: title.clone(),
        ids: stems
            .iter()
            .map(|stem| published.get(&norm(stem)).unwrap_or(stem).clone())
            .collect(),
    };
    if wanted.is_empty() {
        return Ok(done(0, &HashMap::new()));
    }
    let todo = stage.join("todo.spotdl");
    fs::write(&todo, serde_json::to_vec(&wanted)?).context("write the song list")?;

    let mut command = Command::new(&spotdl);
    command
        .arg("download")
        .arg(&todo)
        // spotDL tidies the folders of an output path (a leading dot goes), which would send the
        // songs somewhere else than the staging folder; a name relative to it stays put
        .current_dir(&stage)
        .args(["--output", "{artists} - {title}.{output-ext}"])
        .args(["--format", "mp3", "--simple-tui", "--ffmpeg"])
        .arg(ffmpeg_for_spotdl(&ffmpeg, &stage)?)
        .env("COLUMNS", "1000");
    let mut live = Live {
        stage: stage.clone(),
        destination,
        control: Arc::clone(&control),
        events: events.clone(),
        published: HashMap::new(),
        last: None,
        total: wanted.len() as u32,
    };
    let (status, tail) = run_command(command, &control, &mut |line| {
        events.log(line.to_owned());
        if let Some((done, total)) = progress(line) {
            events.send(DownloadEvent::Item {
                index: (done + 1).min(total),
                total,
            });
        } else if let Some(name) = downloaded_name(line) {
            live.file_named(name);
        }
    })?;
    ensure!(!control.is_cancelled(), "download cancelled");
    if status.success() {
        // anything the output did not announce
        live.sweep();
    }
    if live.published.is_empty() {
        bail!("spotDL did not save any song: {}", last_line(&tail));
    }
    match (collection, live.last.take()) {
        (false, Some(path)) => Ok(DownloadEvent::Finished(path)),
        _ => Ok(done(live.published.len(), &live.published)),
    }
}

/// A run: moves each finished song into the folder as it arrives.
struct Live {
    stage: PathBuf,
    destination: PathBuf,
    control: Arc<JobControl>,
    events: EventSink,
    /// Songs in the folder from this run: letters of the name, and the name without extension.
    published: HashMap<String, String>,
    last: Option<PathBuf>,
    total: u32,
}

impl Live {
    fn file_named(&mut self, name: &str) {
        let key = norm(name);
        if self.published.contains_key(&key) {
            return;
        }
        let found = fs::read_dir(&self.stage)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                playable_audio_path(path)
                    && path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| norm(s) == key)
            });
        if let Some(path) = found {
            self.file(&path);
        }
    }

    fn sweep(&mut self) {
        let files: Vec<PathBuf> = fs::read_dir(&self.stage)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| playable_audio_path(path))
            .collect();
        for path in files {
            let known = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| self.published.contains_key(&norm(stem)));
            if !known {
                self.file(&path);
            }
        }
    }

    fn file(&mut self, path: &Path) {
        if self.control.is_cancelled() {
            return;
        }
        let moved = staged_output(path, &self.stage).and_then(|output| {
            let name = output
                .file_name()
                .context("download output has no filename")?
                .to_owned();
            let target = self.destination.join(&name);
            // the same song is already there
            let target = if target.exists() {
                target
            } else {
                publish(&output, &self.destination, &name)?
            };
            let stem = output
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            Ok((stem, target))
        });
        match moved {
            Ok((stem, target)) => {
                self.published.insert(norm(&stem), stem);
                self.last = Some(target.clone());
                self.events.send(DownloadEvent::Track {
                    path: target,
                    index: self.published.len() as u32,
                    total: self.total,
                });
            }
            Err(error) => self.events.log(format!("Skipped a song: {error:#}")),
        }
    }
}

/// Runs spotDL with its errors and output as one stream of lines. Returns how it ended and the
/// last few lines it printed.
fn run_command(
    mut command: Command,
    control: &JobControl,
    on_line: &mut dyn FnMut(&str),
) -> Result<(ExitStatus, Vec<String>)> {
    let program = command.get_program().to_string_lossy().into_owned();
    let (reader, writer) = io::pipe().context("open a pipe for spotDL's output")?;
    command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    configure_process_group(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("start {program}"))?;
    // the command still holds the writing ends, and the output only ends once they are closed
    drop(command);
    control.set_process_group(i32::try_from(child.id()).context("spotDL process id")?);
    if control.is_cancelled() {
        control.cancel();
    }
    let mut tail: Vec<String> = Vec::new();
    for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
        let text = String::from_utf8_lossy(&line);
        // progress bars redraw with carriage returns; the last piece is the current one
        let Some(text) = text
            .rsplit('\r')
            .map(str::trim)
            .find(|part| !part.is_empty())
        else {
            continue;
        };
        let text = bounded_text(text.to_owned(), MAX_LOG_LINE_BYTES);
        on_line(&text);
        tail.push(text);
        if tail.len() > 6 {
            tail.remove(0);
        }
    }
    let status = child.wait().context("wait for spotDL")?;
    control.clear_process_group();
    Ok((status, tail))
}

/// The last line that says what went wrong, for an error message.
fn last_line(tail: &[String]) -> String {
    tail.iter()
        .rev()
        .find(|line| progress(line).is_none())
        .cloned()
        .unwrap_or_else(|| "no reason given".to_owned())
}

/// spotDL's program carries its own copies of system libraries and leaves them on the library path
/// of everything it starts, which stops the system's ffmpeg from running. A small script gives
/// the ffmpeg the library path spotDL was started with.
#[cfg(unix)]
fn ffmpeg_for_spotdl(ffmpeg: &Path, stage: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let script = stage.join("ffmpeg-for-spotdl");
    let quoted = ffmpeg.to_string_lossy().replace('\'', r"'\''");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nLD_LIBRARY_PATH=\"$LD_LIBRARY_PATH_ORIG\"\nexport LD_LIBRARY_PATH\nexec '{quoted}' \"$@\"\n"
        ),
    )
    .context("write the ffmpeg helper")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

#[cfg(not(unix))]
fn ffmpeg_for_spotdl(ffmpeg: &Path, _stage: &Path) -> Result<PathBuf> {
    Ok(ffmpeg.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_links_are_told_apart() {
        assert!(is_link(
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=x"
        ));
        assert!(!is_link("https://www.youtube.com/watch?v=abc"));
        assert!(!is_link("https://open.spotify.com.evil.example/track/1"));
        assert!(is_track(
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        ));
        assert!(is_track(
            "https://open.spotify.com/intl-de/track/4cOdK2wGLETKBW3PvgPWqT"
        ));
        assert!(!is_track(
            "https://open.spotify.com/album/6eUW0wxWtzkFdaEFsTJto6"
        ));
    }

    #[test]
    fn names_match_whatever_happens_to_the_punctuation() {
        let song: Value =
            serde_json::json!({"artists": ["AC/DC", "Other"], "name": "Back In Black"});
        assert_eq!(stem(&song), "AC/DC, Other - Back In Black");
        assert_eq!(
            norm("AC/DC, Other - Back In Black"),
            norm("AC DC, Other - back in black")
        );
    }

    #[test]
    fn spotdl_output_lines_are_read() {
        assert_eq!(
            downloaded_name(
                "Downloaded \"Rick Astley - Slipping Away\": https://music.youtube.com/watch?v=0125n60K-z8"
            ),
            Some("Rick Astley - Slipping Away")
        );
        assert_eq!(downloaded_name("Rick Astley - Slipping Away: Done"), None);
        assert_eq!(progress("5/10 complete"), Some((5, 10)));
        assert_eq!(progress("Rick Astley - Slipping Away: Done"), None);
    }
}
