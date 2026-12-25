//! External tools Skratch needs: mpv (installed through the system package
//! manager) and yt-dlp + ffmpeg (downloaded into the data directory).
//! Everything runs on a background thread and only ever starts from a button.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
#[cfg_attr(windows, allow(unused_imports))] // the Linux-only installers use these
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Sender},
    thread,
    time::Duration,
};

const YT_DLP_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const FFMPEG_BASE: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest";
const MAX_TOOL_BYTES: u64 = 300 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Mpv,
    YtDlp,
    Ffmpeg,
    UpdateYtDlp,
    /// Also the update: a fresh copy replaces the old one.
    SpotDl,
}

pub enum Msg {
    Log(String),
    Done(Step),
    Failed(Step, String),
    /// Every requested step has been tried.
    Finished,
}

/// What is installed right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub mpv: bool,
    /// The yt-dlp to run, from PATH or from our own copy.
    pub yt_dlp: Option<PathBuf>,
    /// True when `yt_dlp` is the copy Skratch downloaded (the only one it updates).
    pub yt_dlp_managed: bool,
    pub ffmpeg: bool,
    /// Set only for our own ffmpeg copy; a system ffmpeg is found by yt-dlp itself.
    pub ffmpeg_dir: Option<PathBuf>,
    /// The spotDL to run for Spotify links, from PATH or from our own copy.
    pub spotdl: Option<PathBuf>,
    /// True when `spotdl` is the copy Skratch downloaded (the only one it updates).
    pub spotdl_managed: bool,
}

impl Status {
    pub fn downloads_ready(&self) -> bool {
        self.yt_dlp.is_some() && self.ffmpeg
    }
}

/// What a program's file name ends with on this system.
#[cfg(windows)]
const EXE: &str = ".exe";
#[cfg(not(windows))]
const EXE: &str = "";

pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("{name}{EXE}")))
        .find(|candidate| candidate.is_file())
}

fn managed_yt_dlp(data_dir: &Path) -> PathBuf {
    data_dir.join("bin").join(format!("yt-dlp{EXE}"))
}

fn managed_spotdl(data_dir: &Path) -> PathBuf {
    data_dir.join("bin").join(format!("spotdl{EXE}"))
}

/// The mpv Skratch fetched itself (Windows has no package manager to install it with).
fn managed_mpv(data_dir: &Path) -> PathBuf {
    data_dir.join("mpv").join(format!("mpv{EXE}"))
}

static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Tells the player where Skratch keeps its own tools; called once at startup.
pub fn remember_data_dir(data_dir: &Path) {
    let _ = DATA_DIR.set(data_dir.to_owned());
}

/// What to run to start mpv: Skratch's own copy when it has one, otherwise whatever is on PATH.
pub fn mpv_program() -> PathBuf {
    DATA_DIR
        .get()
        .map(|dir| managed_mpv(dir))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("mpv"))
}

/// What to run for `ffmpeg` or `ffprobe`: the system's, else the copy Skratch fetched itself.
pub fn ffmpeg_tool(name: &str) -> PathBuf {
    if on_path(name).is_some() {
        return PathBuf::from(name);
    }
    DATA_DIR
        .get()
        .map(|dir| managed_ffmpeg(dir).join("bin").join(format!("{name}{EXE}")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Keeps a console window from flashing up when a helper program starts (Windows).
pub fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn managed_ffmpeg(data_dir: &Path) -> PathBuf {
    data_dir.join("ffmpeg")
}

pub fn detect(data_dir: &Path) -> Status {
    let mut status = Status {
        mpv: on_path("mpv").is_some() || managed_mpv(data_dir).is_file(),
        ..Status::default()
    };
    let own = managed_yt_dlp(data_dir);
    if let Some(system) = on_path("yt-dlp") {
        status.yt_dlp = Some(system);
    } else if own.is_file() {
        status.yt_dlp = Some(own);
        status.yt_dlp_managed = true;
    }
    let own = managed_spotdl(data_dir);
    if let Some(system) = on_path("spotdl") {
        status.spotdl = Some(system);
    } else if own.is_file() {
        status.spotdl = Some(own);
        status.spotdl_managed = true;
    }
    let bin = managed_ffmpeg(data_dir).join("bin");
    if on_path("ffmpeg").is_some() && on_path("ffprobe").is_some() {
        status.ffmpeg = true;
    } else if bin.join(format!("ffmpeg{EXE}")).is_file()
        && bin.join(format!("ffprobe{EXE}")).is_file()
    {
        status.ffmpeg = true;
        status.ffmpeg_dir = Some(bin);
    }
    status
}

/// The package-manager command that installs mpv, if we know this system's.
pub fn mpv_command(has: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let words: &[&str] = if has("dnf") {
        &["dnf", "install", "-y", "mpv"]
    } else if has("apt-get") {
        &["apt-get", "install", "-y", "mpv"]
    } else if has("pacman") {
        &["pacman", "-S", "--noconfirm", "mpv"]
    } else if has("zypper") {
        &["zypper", "--non-interactive", "install", "mpv"]
    } else {
        return None;
    };
    Some(words.iter().map(|word| (*word).to_owned()).collect())
}

/// The mpv install command for this machine, as a line the user can paste.
pub fn mpv_shell_line() -> Option<String> {
    mpv_command(&|name| on_path(name).is_some()).map(|words| format!("sudo {}", words.join(" ")))
}

pub fn can_ask_for_password() -> bool {
    on_path("pkexec").is_some()
}

/// Whether the "Install mpv" button can work here: Windows fetches mpv itself, Linux needs a
/// known package manager and a way to ask for the password.
pub fn can_install_mpv() -> bool {
    cfg!(windows) || (mpv_shell_line().is_some() && can_ask_for_password())
}

/// What a tool says its version is: the first line of `--version`.
pub fn installed_version(program: &Path) -> Option<String> {
    let mut command = Command::new(program);
    hide_window(&mut command);
    let output = command
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.trim_start_matches('v').to_owned())
}

/// The newest release of a GitHub project, without the leading "v".
pub fn latest_release(repo: &str) -> Result<String> {
    let text = agent()
        .get(&format!(
            "https://api.github.com/repos/{repo}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .call()?
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .read_to_string()?;
    let release: serde_json::Value = serde_json::from_str(&text)?;
    let tag = release["tag_name"]
        .as_str()
        .context("the release has no version")?;
    Ok(tag.trim_start_matches('v').to_owned())
}

/// Whether `latest` is a later version than `installed`; versions are dotted numbers
/// (4.6.0, 2025.12.05), compared part by part.
pub fn newer(latest: &str, installed: &str) -> bool {
    let parts = |text: &str| -> Option<Vec<u64>> {
        text.split('.').map(|part| part.parse().ok()).collect()
    };
    match (parts(latest), parts(installed)) {
        (Some(latest), Some(installed)) => latest > installed,
        _ => latest != installed,
    }
}

/// One tool's version on this computer and the newest one published.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub installed: Option<String>,
    pub latest: Option<String>,
}

impl Found {
    pub fn update_available(&self) -> bool {
        match (&self.latest, &self.installed) {
            (Some(latest), Some(installed)) => newer(latest, installed),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Versions {
    pub yt_dlp: Found,
    pub spotdl: Found,
}

/// Looks up what is installed and what GitHub has. Slow (it runs the tools and goes online), so
/// it only ever runs on a background thread, from a button.
pub fn check_versions(status: &Status) -> Versions {
    let find = |program: &Option<PathBuf>, repo: &str| Found {
        installed: program.as_deref().and_then(installed_version),
        latest: latest_release(repo).ok(),
    };
    Versions {
        yt_dlp: find(&status.yt_dlp, "yt-dlp/yt-dlp"),
        spotdl: find(&status.spotdl, "spotDL/spotify-downloader"),
    }
}

/// Starts the steps in order on a background thread.
pub fn run(
    data_dir: PathBuf,
    steps: Vec<Step>,
    tx: Sender<Msg>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let send = |msg: Msg| {
            let _ = tx.send(msg);
            wake();
        };
        for step in steps {
            let result = run_step(&data_dir, step, &mut |line| send(Msg::Log(line)));
            match result {
                Ok(()) => send(Msg::Done(step)),
                Err(error) => send(Msg::Failed(step, format!("{error:#}"))),
            }
        }
        send(Msg::Finished);
    });
}

fn run_step(data_dir: &Path, step: Step, log: &mut dyn FnMut(String)) -> Result<()> {
    match step {
        Step::Mpv => install_mpv(data_dir, log),
        Step::YtDlp => install_yt_dlp(data_dir, log),
        Step::Ffmpeg => install_ffmpeg(data_dir, log),
        Step::UpdateYtDlp => update_yt_dlp(data_dir, log),
        Step::SpotDl => install_spotdl(data_dir, log),
    }
}

/// `Skratch --install-tools mpv downloads`, run by the Windows installer: fetches what is asked
/// for and missing, with no window, writing what happened to `install-tools.log` in the data
/// folder. A failure is only logged; the welcome page offers the same steps again.
pub fn install_from_args(data_dir: &Path, words: &[String]) {
    let have = detect(data_dir);
    let mut steps = Vec::new();
    for word in words {
        match word.as_str() {
            "mpv" if !have.mpv => steps.push(Step::Mpv),
            "downloads" => {
                if have.yt_dlp.is_none() {
                    steps.push(Step::YtDlp);
                }
                if !have.ffmpeg {
                    steps.push(Step::Ffmpeg);
                }
            }
            _ => {}
        }
    }
    let mut lines = Vec::new();
    for step in steps {
        if let Err(error) = run_step(data_dir, step, &mut |line| lines.push(line)) {
            lines.push(format!("{step:?} failed: {error:#}"));
        }
    }
    lines.push("Finished.".to_owned());
    let _ = fs::write(data_dir.join("install-tools.log"), lines.join("\n"));
}

#[cfg(windows)]
fn install_mpv(data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    // the mpv builds Windows users usually take; GitHub lists a SHA-256 for every file
    const RELEASE: &str =
        "https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest";
    log("Looking up the latest mpv...".to_owned());
    let text = agent()
        .get(RELEASE)
        .header("Accept", "application/vnd.github+json")
        .call()?
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .read_to_string()?;
    let (url, want) = mpv_asset(&text)?;
    let archive = data_dir.join(".mpv.part.7z");
    let fresh = data_dir.join(".mpv.new");
    let result = (|| {
        let got = download(&url, &archive, "mpv", log)?;
        ensure!(got == want, "mpv download failed its checksum");
        log("Unpacking mpv...".to_owned());
        let _ = fs::remove_dir_all(&fresh);
        sevenz_rust2::decompress_file(&archive, &fresh).context("unpack mpv")?;
        let mut check = Command::new(fresh.join("mpv.exe"));
        hide_window(&mut check);
        let ok = check
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        ensure!(ok, "the downloaded mpv does not run on this system");
        let target = data_dir.join("mpv");
        let _ = fs::remove_dir_all(&target);
        fs::rename(&fresh, &target).context("put mpv in place")
    })();
    let _ = fs::remove_file(&archive);
    if result.is_err() {
        let _ = fs::remove_dir_all(&fresh);
    }
    result
}

/// The plain 64-bit mpv build in a GitHub release listing, with its SHA-256.
#[cfg(windows)]
fn mpv_asset(release_json: &str) -> Result<(String, String)> {
    let release: serde_json::Value = serde_json::from_str(release_json)?;
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|asset| {
            let name = asset["name"].as_str()?;
            // not the -dev, -v3 (needs newer CPUs) or other-architecture files
            let plain = name.starts_with("mpv-x86_64-")
                && !name.starts_with("mpv-x86_64-v3")
                && name.ends_with(".7z");
            let url = asset["browser_download_url"].as_str()?;
            let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
            plain.then(|| (url.to_owned(), hash.to_ascii_lowercase()))
        })
        .context("no mpv download with a checksum found for this system")
}

#[cfg(not(windows))]
fn install_mpv(_data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    let words = mpv_command(&|name| on_path(name).is_some())
        .context("no known package manager (dnf, apt, pacman or zypper) found")?;
    ensure!(can_ask_for_password(), "pkexec is not available");
    log(format!("Asking for permission to run: {}", words.join(" ")));
    let (reader, writer) = std::io::pipe()?;
    let mut child = Command::new("pkexec")
        .args(&words)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()
        .context("start pkexec")?;
    // dnf redraws progress with carriage returns; show only the latest piece.
    for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
        let text = String::from_utf8_lossy(&line);
        let text = text.rsplit('\r').find(|part| !part.trim().is_empty());
        if let Some(text) = text {
            log(text.trim().to_owned());
        }
    }
    let status = child.wait()?;
    match status.code() {
        Some(0) => {}
        Some(126 | 127) => bail!("the password prompt was cancelled or not allowed"),
        _ => bail!("the package manager failed ({status})"),
    }
    ensure!(on_path("mpv").is_some(), "mpv still isn't on PATH");
    Ok(())
}

fn asset_names() -> Result<(&'static str, &'static str)> {
    match std::env::consts::ARCH {
        "x86_64" if cfg!(windows) => {
            Ok(("yt-dlp.exe", "ffmpeg-master-latest-win64-gpl-shared.zip"))
        }
        "x86_64" => Ok((
            "yt-dlp_linux",
            "ffmpeg-master-latest-linux64-gpl-shared.tar.xz",
        )),
        "aarch64" => Ok((
            "yt-dlp_linux_aarch64",
            "ffmpeg-master-latest-linuxarm64-gpl-shared.tar.xz",
        )),
        other => bail!("no prebuilt downloads for {other}"),
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!(
            "Skratch/",
            env!("CARGO_PKG_VERSION"),
            " ( https://github.com/iSkuffed )"
        ))
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(20)))
        .build()
        .into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Looks `name` up in a `sha256sum`-style listing ("<hash>  <name>").
pub(crate) fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

fn fetch_sums(base: &str, file: &str, name: &str) -> Result<String> {
    let text = agent()
        .get(&format!("{base}/{file}"))
        .call()?
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()?;
    expected_hash(&text, name).with_context(|| format!("no checksum listed for {name}"))
}

/// Streams `url` into `dest`, returning the SHA-256 of what was written.
pub(crate) fn download(
    url: &str,
    dest: &Path,
    label: &str,
    log: &mut dyn FnMut(String),
) -> Result<String> {
    let response = agent().get(url).call()?;
    let total = response.body().content_length();
    let mut reader = response
        .into_body()
        .into_with_config()
        .limit(MAX_TOOL_BYTES)
        .reader();
    let mut file = fs::File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let (mut done, mut shown) = (0u64, 0u64);
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
        done += read as u64;
        if done - shown >= 2 * 1024 * 1024 {
            shown = done;
            let of = total.map(|t| format!(" of {} MB", t / 1_000_000));
            log(format!(
                "Downloading {label}: {} MB{}",
                done / 1_000_000,
                of.unwrap_or_default()
            ));
        }
    }
    file.sync_all()?;
    if let Some(total) = total {
        ensure!(done == total, "download of {label} ended early");
    }
    Ok(hex(&hasher.finalize()))
}

fn install_yt_dlp(data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    let (asset, _) = asset_names()?;
    let dir = data_dir.join("bin");
    fs::create_dir_all(&dir)?;
    let part = dir.join(".yt-dlp.part");
    let result = (|| {
        log("Checking the yt-dlp checksum...".to_owned());
        let want = fetch_sums(YT_DLP_BASE, "SHA2-256SUMS", asset)?;
        let got = download(&format!("{YT_DLP_BASE}/{asset}"), &part, "yt-dlp", log)?;
        ensure!(got == want, "yt-dlp download failed its checksum");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&part, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&part, managed_yt_dlp(data_dir)).context("put yt-dlp in place")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// spotDL publishes one self-contained program per system, with its SHA-256 in the release listing.
fn install_spotdl(data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    const RELEASE: &str = "https://api.github.com/repos/spotDL/spotify-downloader/releases/latest";
    let suffix = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "-win32.exe",
        ("linux", "x86_64") => "-linux",
        (os, arch) => {
            bail!("spotDL has no download for {os} on {arch}; install it yourself with pip")
        }
    };
    log("Looking up the latest spotDL...".to_owned());
    let text = agent()
        .get(RELEASE)
        .header("Accept", "application/vnd.github+json")
        .call()?
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .read_to_string()?;
    let (url, want) = spotdl_asset(&text, suffix)?;
    let dir = data_dir.join("bin");
    fs::create_dir_all(&dir)?;
    let part = dir.join(".spotdl.part");
    let result = (|| {
        let got = download(&url, &part, "spotDL", log)?;
        ensure!(got == want, "spotDL download failed its checksum");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&part, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&part, managed_spotdl(data_dir)).context("put spotDL in place")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// The spotDL program whose file name ends with `suffix` in a GitHub release listing, with its SHA-256.
fn spotdl_asset(release_json: &str, suffix: &str) -> Result<(String, String)> {
    let release: serde_json::Value = serde_json::from_str(release_json)?;
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|asset| {
            let name = asset["name"].as_str()?;
            let url = asset["browser_download_url"].as_str()?;
            let hash = asset["digest"].as_str()?.strip_prefix("sha256:")?;
            (name.starts_with("spotdl-") && name.ends_with(suffix))
                .then(|| (url.to_owned(), hash.to_ascii_lowercase()))
        })
        .context("no spotDL download with a checksum found for this system")
}

fn update_yt_dlp(data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    let program = managed_yt_dlp(data_dir);
    ensure!(
        program.is_file(),
        "Skratch has no yt-dlp copy of its own to update"
    );
    log("Updating yt-dlp...".to_owned());
    let mut command = Command::new(&program);
    hide_window(&mut command);
    let output = command
        .arg("-U")
        .stdin(Stdio::null())
        .output()
        .context("run yt-dlp -U")?;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        log(line.to_owned());
    }
    ensure!(output.status.success(), "yt-dlp could not update itself");
    Ok(())
}

fn install_ffmpeg(data_dir: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    let (_, asset) = asset_names()?;
    fs::create_dir_all(data_dir)?;
    let archive = data_dir.join(".ffmpeg.part.archive");
    let fresh = data_dir.join(".ffmpeg.new");
    let result = (|| {
        log("Checking the ffmpeg checksum...".to_owned());
        let want = fetch_sums(FFMPEG_BASE, "checksums.sha256", asset)?;
        let got = download(&format!("{FFMPEG_BASE}/{asset}"), &archive, "ffmpeg", log)?;
        ensure!(got == want, "ffmpeg download failed its checksum");
        log("Unpacking ffmpeg...".to_owned());
        let _ = fs::remove_dir_all(&fresh);
        extract_ffmpeg(&archive, &fresh)?;
        for tool in ["ffmpeg", "ffprobe"] {
            let mut check = Command::new(fresh.join("bin").join(format!("{tool}{EXE}")));
            hide_window(&mut check);
            let ok = check
                .arg("-version")
                .stdin(Stdio::null())
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false);
            ensure!(ok, "the downloaded {tool} does not run on this system");
        }
        let target = managed_ffmpeg(data_dir);
        let _ = fs::remove_dir_all(&target);
        fs::rename(&fresh, &target).context("put ffmpeg in place")
    })();
    let _ = fs::remove_file(&archive);
    if result.is_err() {
        let _ = fs::remove_dir_all(&fresh);
    }
    result
}

/// Unpacks only `bin/` of a .zip with one top-level directory.
#[cfg(windows)]
fn extract_ffmpeg(archive: &Path, dest: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(archive)?)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let Some(path) = entry.enclosed_name() else {
            bail!("unsafe path in the downloaded archive");
        };
        let parts: Vec<_> = path.components().collect();
        // parts[0] is the top-level directory
        if entry.is_dir() || parts.len() != 3 || parts[1].as_os_str() != "bin" {
            continue;
        }
        fs::create_dir_all(dest.join("bin"))?;
        let mut out = fs::File::create(dest.join("bin").join(parts[2].as_os_str()))?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

/// Unpacks only `bin/` and `lib/` of a .tar.xz with one top-level directory.
#[cfg(not(windows))]
fn extract_ffmpeg(archive: &Path, dest: &Path) -> Result<()> {
    let file = fs::File::open(archive)?;
    let mut tar = tar::Archive::new(xz2::read::XzDecoder::new(file));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => parts.push(part.to_owned()),
                Component::CurDir => {}
                _ => bail!("unsafe path in archive: {}", path.display()),
            }
        }
        // parts[0] is the top-level directory
        if parts.len() < 3 || !(parts[1] == "bin" || parts[1] == "lib") {
            continue;
        }
        let target: PathBuf = std::iter::once(dest.to_owned())
            .chain(parts[1..].iter().map(PathBuf::from))
            .collect();
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        entry.unpack(&target)?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn ffmpeg_zip_keeps_only_bin_and_refuses_paths_that_escape() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            ("top/bin/ffmpeg.exe", "exe"),
            ("top/bin/avcodec.dll", "dll"),
            ("top/lib/avcodec.lib", "lib"),
            ("top/LICENSE.txt", "license"),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let out = dir.path().join("out");
        extract_ffmpeg(&archive, &out).unwrap();
        assert_eq!(fs::read(out.join("bin/ffmpeg.exe")).unwrap(), b"exe");
        assert!(out.join("bin/avcodec.dll").is_file());
        assert!(!out.join("lib").exists());
    }

    #[test]
    fn the_plain_mpv_build_is_chosen_with_its_checksum() {
        let json = r#"{"assets":[
          {"name":"mpv-dev-x86_64-1.7z","browser_download_url":"u0","digest":"sha256:00"},
          {"name":"mpv-x86_64-v3-1.7z","browser_download_url":"u1","digest":"sha256:11"},
          {"name":"mpv-aarch64-1.7z","browser_download_url":"u2","digest":"sha256:22"},
          {"name":"mpv-x86_64-1.7z","browser_download_url":"u3","digest":"sha256:AB"}]}"#;
        assert_eq!(mpv_asset(json).unwrap(), ("u3".into(), "ab".into()));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tar_xz(
        build: impl FnOnce(&mut tar::Builder<xz2::write::XzEncoder<fs::File>>),
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let file = fs::File::create(dir.path().join("a.tar.xz")).unwrap();
        let mut builder = tar::Builder::new(xz2::write::XzEncoder::new(file, 1));
        build(&mut builder);
        builder.into_inner().unwrap().finish().unwrap();
        dir
    }

    fn file_entry(
        builder: &mut tar::Builder<xz2::write::XzEncoder<fs::File>>,
        path: &str,
        body: &[u8],
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        builder.append_data(&mut header, path, body).unwrap();
    }

    #[test]
    fn newer_compares_dotted_numbers_part_by_part() {
        assert!(newer("4.7.0", "4.6.0"));
        assert!(newer("4.10.0", "4.9.9"));
        assert!(newer("2025.12.05", "2025.11.30"));
        assert!(!newer("4.6.0", "4.6.0"));
        assert!(!newer("4.6.0", "4.7.0"));
        assert!(!newer("2025.12.05", "2025.12.05.232904"));
    }

    #[test]
    fn the_spotdl_program_for_this_system_is_chosen_with_its_checksum() {
        let json = r#"{"assets":[{"name":"spotDL","browser_download_url":"u0","digest":"sha256:aa"},
            {"name":"spotdl-4.6.0-linux","browser_download_url":"u1","digest":"sha256:BB"},
            {"name":"spotdl-4.6.0-win32.exe","browser_download_url":"u2","digest":"sha256:cc"}]}"#;
        assert_eq!(
            spotdl_asset(json, "-linux").unwrap(),
            ("u1".into(), "bb".into())
        );
        assert_eq!(spotdl_asset(json, "-win32.exe").unwrap().0, "u2");
        assert!(spotdl_asset(json, "-darwin").is_err());
    }

    #[test]
    fn checksum_listing_is_matched_by_name() {
        let sums = "AAA111  other.bin\nbbb222 *yt-dlp_linux\nccc333  yt-dlp_linux_aarch64\n";
        assert_eq!(
            expected_hash(sums, "yt-dlp_linux").as_deref(),
            Some("bbb222")
        );
        assert_eq!(expected_hash(sums, "other.bin").as_deref(), Some("aaa111"));
        assert_eq!(expected_hash(sums, "missing"), None);
    }

    #[test]
    fn mpv_command_follows_the_package_manager() {
        let only = |name: &'static str| move |c: &str| c == name;
        assert_eq!(mpv_command(&only("dnf")).unwrap()[0], "dnf");
        assert_eq!(mpv_command(&only("apt-get")).unwrap()[0], "apt-get");
        assert_eq!(mpv_command(&only("pacman")).unwrap()[0], "pacman");
        assert_eq!(mpv_command(&only("zypper")).unwrap()[0], "zypper");
        assert!(mpv_command(&|_| false).is_none());
    }

    #[test]
    fn ffmpeg_extraction_keeps_bin_and_lib_and_skips_the_rest() {
        let dir = tar_xz(|b| {
            file_entry(b, "top/bin/ffmpeg", b"#!/bin/sh\n");
            file_entry(b, "top/lib/libx.so.1", b"lib");
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            b.append_link(&mut link, "top/lib/libx.so", "libx.so.1")
                .unwrap();
            file_entry(b, "top/include/a.h", b"header");
            file_entry(b, "top/LICENSE.txt", b"license");
        });
        let out = dir.path().join("out");
        extract_ffmpeg(&dir.path().join("a.tar.xz"), &out).unwrap();
        let mode = fs::metadata(out.join("bin/ffmpeg"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "ffmpeg must stay executable");
        assert_eq!(fs::read(out.join("lib/libx.so")).unwrap(), b"lib");
        assert!(!out.join("include").exists());
        assert!(!out.join("LICENSE.txt").exists());
    }

    #[test]
    fn ffmpeg_extraction_refuses_paths_that_escape() {
        let dir = tar_xz(|b| {
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o644);
            let name = b"top/bin/../../evil";
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            b.append(&header, &b"x"[..]).unwrap();
        });
        let out = dir.path().join("out");
        assert!(extract_ffmpeg(&dir.path().join("a.tar.xz"), &out).is_err());
        assert!(!dir.path().join("evil").exists());
    }
}
