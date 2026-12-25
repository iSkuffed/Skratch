//! Skratch updating itself from its GitHub releases. The release workflow signs each SHA256SUMS
//! file with the project's minisign key; a download only goes in once that signature and then
//! the file's checksum both match.
use crate::tools;
use anyhow::{Context, Result, anyhow, ensure};
use minisign_verify::{PublicKey, Signature};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc::Sender},
    thread,
};

const LATEST: &str = "https://api.github.com/repos/iSkuffed/Skratch/releases/latest";
/// The public half of the key in the repository's MINISIGN_KEY secret.
const PUBLIC_KEY: &str = "RWQGrygv3mQRcG7ujO4X5W47C2QW99SjnfY/z1+Fs5JI1v5WZJtC/Fi5";

#[cfg(windows)]
const ASSET_END: &str = "windows-x86_64.zip";
#[cfg(windows)]
const SUMS: &str = "SHA256SUMS-windows";
#[cfg(not(windows))]
const ASSET_END: &str = "x86_64.AppImage";
#[cfg(not(windows))]
const SUMS: &str = "SHA256SUMS";

/// Set at build time by a package (the AUR, Flatpak) to the name of whatever updates Skratch
/// there; such a build never asks GitHub for a new version.
pub const PACKAGED: Option<&str> = option_env!("SKRATCH_PACKAGED");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading "v", like "0.2.0".
    pub version: String,
    /// The release's page on GitHub.
    pub page: String,
    /// What the release's page says is new, as Markdown.
    pub notes: String,
    /// File name and download link of every file in the release.
    assets: Vec<(String, String)>,
}

pub enum Msg {
    /// A newer release than this build is out.
    Available(Release),
    /// This build is the newest.
    UpToDate,
    /// GitHub could not be asked, or its answer not read.
    CheckFailed(String),
    Log(String),
    /// The new version is in place and starts once this one closes.
    Installed,
    Failed(String),
}

/// The file this copy of Skratch runs from, when an update can replace it: the AppImage on
/// Linux, the exe on Windows. A build run straight from cargo on Linux, or one a package manager
/// installed, has none, so it can only point at the release page.
pub fn target() -> Option<PathBuf> {
    if !cfg!(target_arch = "x86_64") || PACKAGED.is_some() {
        return None; // the only builds released; packages update themselves
    }
    #[cfg(windows)]
    let path = std::env::current_exe().ok();
    #[cfg(not(windows))]
    let path = own_appimage(
        std::env::var_os("APPIMAGE").map(PathBuf::from),
        std::env::var_os("APPDIR").map(PathBuf::from),
        std::env::current_exe().ok(),
    );
    path.filter(|path| path.is_file())
}

/// `APPIMAGE` is inherited by everything an AppImage starts, so it only names Skratch's own file
/// when this program runs from inside that AppImage's mount (`APPDIR`). Otherwise a Skratch
/// started from another AppImage (a terminal, an editor) would update or link that one instead.
#[cfg(not(windows))]
fn own_appimage(
    appimage: Option<PathBuf>,
    appdir: Option<PathBuf>,
    exe: Option<PathBuf>,
) -> Option<PathBuf> {
    let (appdir, exe) = (appdir?, exe?);
    exe.starts_with(&appdir).then_some(appimage?)
}

/// Looks for a newer release on a background thread and sends what it found.
pub fn check(tx: Sender<Msg>, wake: Arc<dyn Fn() + Send + Sync>) {
    thread::spawn(move || {
        let _ = tx.send(match latest() {
            Ok(Some(release)) => Msg::Available(release),
            Ok(None) => Msg::UpToDate,
            Err(error) => Msg::CheckFailed(format!("{error:#}")),
        });
        wake();
    });
}

/// Downloads `release` and puts it in place of `target` on a background thread. The running copy
/// carries on as it is until it closes, and the new one is then started (see `relaunch_if_asked`).
pub fn install(
    release: Release,
    target: PathBuf,
    tx: Sender<Msg>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    thread::spawn(move || {
        let send = |msg: Msg| {
            let _ = tx.send(msg);
            wake();
        };
        let mut log = |line: String| send(Msg::Log(line));
        match fetch_and_swap(&release, &target, &mut log) {
            Ok(()) => {
                if let Ok(mut relaunch) = RELAUNCH.lock() {
                    *relaunch = Some(target);
                }
                send(Msg::Installed);
            }
            Err(error) => send(Msg::Failed(format!("{error:#}"))),
        }
    });
}

static RELAUNCH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Called last thing in `main`, once the window has closed and everything is saved: starts the
/// new copy if an update was installed.
pub fn relaunch_if_asked() {
    let program = RELAUNCH.lock().ok().and_then(|mut slot| slot.take());
    if let Some(program) = program {
        let _ = Command::new(program).spawn();
    }
}

/// Removes the old exe a Windows update moved aside (it cannot be deleted while it runs).
pub fn tidy() {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(old_copy(&exe));
    }
}

fn latest() -> Result<Option<Release>> {
    let text = tools::agent()
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .call()?
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_string()?;
    let release = parse(&text)?;
    Ok(newer(&release.version, env!("CARGO_PKG_VERSION")).then_some(release))
}

fn parse(json: &str) -> Result<Release> {
    let release: serde_json::Value = serde_json::from_str(json)?;
    let tag = release["tag_name"]
        .as_str()
        .context("the release has no tag")?;
    let assets = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|asset| {
            let name = asset["name"].as_str()?;
            let url = asset["browser_download_url"].as_str()?;
            Some((name.to_owned(), url.to_owned()))
        })
        .collect();
    Ok(Release {
        version: tag.trim_start_matches('v').to_owned(),
        page: release["html_url"].as_str().unwrap_or_default().to_owned(),
        notes: release["body"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(8000)
            .collect(),
        assets,
    })
}

/// Whether `latest` is a higher dotted version than `current` ("0.10.0" beats "0.9.3").
/// Anything that is not plain numbers, like "0.2.0-beta", is never offered.
pub fn newer(latest: &str, current: &str) -> bool {
    let parts = |version: &str| {
        version
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
    };
    matches!((parts(latest), parts(current)), (Some(a), Some(b)) if a > b)
}

impl Release {
    fn url(&self, file: &str) -> Result<&str> {
        self.assets
            .iter()
            .find(|(name, _)| name == file)
            .map(|(_, url)| url.as_str())
            .with_context(|| format!("the release has no {file}"))
    }
}

fn fetch_text(url: &str) -> Result<String> {
    Ok(tools::agent()
        .get(url)
        .call()?
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()?)
}

/// Checks that `sums` was signed with the project's key.
fn verify(sums: &str, signature: &str) -> Result<()> {
    let key = PublicKey::from_base64(PUBLIC_KEY).map_err(|e| anyhow!("{e}"))?;
    let signature = Signature::decode(signature).map_err(|e| anyhow!("{e}"))?;
    key.verify(sums.as_bytes(), &signature, false)
        .map_err(|_| anyhow!("the release's signature does not match, so it was not installed"))
}

fn fetch_and_swap(release: &Release, target: &Path, log: &mut dyn FnMut(String)) -> Result<()> {
    let name = format!("Skratch-{}-{ASSET_END}", release.version);
    log("Checking the release signature...".to_owned());
    let sums = fetch_text(release.url(SUMS)?)?;
    let signature = fetch_text(release.url(&format!("{SUMS}.minisig"))?)?;
    verify(&sums, &signature)?;
    let want = tools::expected_hash(&sums, &name)
        .with_context(|| format!("no checksum listed for {name}"))?;
    // next to the target, so the final rename never crosses file systems
    let dir = target.parent().context("the program has no folder")?;
    let part = dir.join(".skratch-update.part");
    let result = (|| {
        let got = tools::download(release.url(&name)?, &part, "Skratch", log)
            .with_context(|| format!("download into {}", dir.display()))?;
        ensure!(got == want, "the download failed its checksum");
        swap(&part, target)
    })();
    let _ = fs::remove_file(&part);
    result
}

/// Linux lets a running AppImage be renamed over; the old one stays mounted until it exits.
#[cfg(not(windows))]
fn swap(part: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(part, fs::Permissions::from_mode(0o755))?;
    fs::rename(part, target).context("put the new version in place")
}

#[cfg(windows)]
fn old_copy(exe: &Path) -> PathBuf {
    exe.with_extension("exe.old")
}

/// Windows will not overwrite a running exe but will rename it, so the old one moves aside.
#[cfg(windows)]
fn swap(part: &Path, target: &Path) -> Result<()> {
    let fresh = target.with_extension("exe.new");
    let unpacked = (|| -> Result<()> {
        let mut zip = zip::ZipArchive::new(fs::File::open(part)?)?;
        let mut exe = zip
            .by_name("Skratch/Skratch.exe")
            .context("no Skratch.exe in the download")?;
        std::io::copy(&mut exe, &mut fs::File::create(&fresh)?)?;
        Ok(())
    })();
    if let Err(error) = unpacked {
        let _ = fs::remove_file(&fresh);
        return Err(error).context("unpack the new version");
    }
    let old = old_copy(target);
    let _ = fs::remove_file(&old);
    fs::rename(target, &old).context("move the running copy aside")?;
    if let Err(error) = fs::rename(&fresh, target) {
        let _ = fs::rename(&old, target);
        let _ = fs::remove_file(&fresh);
        return Err(error).context("put the new version in place");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn only_the_appimage_we_run_inside_counts() {
        let p = |s: &str| Some(PathBuf::from(s));
        let ours = own_appimage(
            p("/home/a/Skratch.AppImage"),
            p("/tmp/.mount_SkratcX"),
            p("/tmp/.mount_SkratcX/usr/bin/skratch"),
        );
        assert_eq!(ours, p("/home/a/Skratch.AppImage"));
        // started from another AppImage's terminal: its variables are inherited, not ours
        let theirs = own_appimage(
            p("/home/a/Editor.AppImage"),
            p("/tmp/.mount_EditorY"),
            p("/home/a/Skratch/target/release/skratch"),
        );
        assert_eq!(theirs, None);
        assert_eq!(own_appimage(None, None, p("/usr/bin/skratch")), None);
    }

    /// "abc123  Skratch-9.9.9-x86_64.AppImage\n", signed with the release key.
    const SIGNED: &str = "abc123  Skratch-9.9.9-x86_64.AppImage\n";
    const SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RUQGrygv3mQRcCpHx3G5VSvSQREJLFIfG4JJPU88lemffYKOhIx6xxS1C7lP58somkFz5YQ3iifOcEsub31iJYrWYBwkFZSQWw0=
trusted comment: fixture
Wtwk4kWIFvCu71sil4/MoTNK8YESmNrsWlEEaIXRylqLnMNWUzFZ5a4oFs5I/XCU/PWsgxm0O78OoR+fDpKsBA==
";

    #[test]
    fn only_a_signed_checksum_list_passes() {
        verify(SIGNED, SIGNATURE).unwrap();
        let tampered = SIGNED.replace("abc123", "abc124");
        assert!(verify(&tampered, SIGNATURE).is_err());
        assert!(verify(SIGNED, "not a signature").is_err());
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("0.2.0", "0.1.0"));
        assert!(newer("0.10.0", "0.9.3"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("0.2.0-beta", "0.1.0"));
    }

    #[test]
    fn a_release_listing_gives_version_page_and_files() {
        let json = r#"{"tag_name":"v0.2.0","html_url":"https://github.com/iSkuffed/Skratch/releases/tag/v0.2.0",
            "assets":[{"name":"SHA256SUMS","browser_download_url":"https://example.invalid/sums"}]}"#;
        let release = parse(json).unwrap();
        assert_eq!(release.version, "0.2.0");
        assert!(release.page.ends_with("/v0.2.0"));
        assert_eq!(
            release.url("SHA256SUMS").unwrap(),
            "https://example.invalid/sums"
        );
        assert!(release.url("missing").is_err());
    }
}
