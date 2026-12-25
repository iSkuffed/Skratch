//! "Add to app menu" for the AppImage: a .desktop entry and an icon in the user's own
//! `~/.local/share`, pointing at wherever the AppImage is. Nothing outside the home folder.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const ICON: &[u8] = include_bytes!("../assets/icon.png");

/// What Skratch plays, for the menu entries ("Open with" lists it for these). The other two
/// entries (`assets/skratch.desktop`, the Flatpak one) carry the same list; a test keeps them equal.
const MIME_TYPES: &str = "audio/mpeg;audio/flac;audio/x-flac;audio/ogg;audio/x-vorbis+ogg;audio/opus;audio/x-opus+ogg;audio/wav;audio/x-wav;audio/mp4;audio/x-m4a;audio/aac;audio/aiff;audio/x-aiff;audio/x-ms-wma;audio/x-ape;audio/x-wavpack;audio/webm;video/mp4;video/x-m4v;video/quicktime;video/x-matroska;video/webm;";

/// The AppImage this copy runs from, when there is one (Linux only).
pub fn appimage() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    crate::update::target()
}

fn share() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.data_local_dir().to_path_buf())
}

fn entry_path(share: &Path) -> PathBuf {
    share.join("applications/skratch.desktop")
}

fn icon_path(share: &Path) -> PathBuf {
    share.join("icons/hicolor/512x512/apps/skratch.png")
}

fn entry(appimage: &Path) -> String {
    // the Exec value is quoted, so spaces in the path are fine; quotes and backslashes are escaped
    let exec = appimage
        .display()
        .to_string()
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\\\"")
        .replace('`', "\\\\`")
        .replace('$', "\\\\$");
    format!(
        "[Desktop Entry]\nType=Application\nName=Skratch\nComment=Music player\nExec=\"{exec}\" %F\nIcon=skratch\nTerminal=false\nCategories=AudioVideo;Audio;Player;\nMimeType={MIME_TYPES}\nKeywords=Music;Audio;Player;Library;\nStartupWMClass=skratch\n"
    )
}

pub fn is_added() -> bool {
    share().is_some_and(|share| entry_path(&share).is_file())
}

pub fn add(appimage: &Path) -> Result<()> {
    let share = share().context("no home folder")?;
    write_to(&share, appimage)
}

pub fn remove() -> Result<()> {
    let share = share().context("no home folder")?;
    let _ = fs::remove_file(icon_path(&share));
    fs::remove_file(entry_path(&share)).context("remove the menu entry")
}

/// On start: an entry made earlier follows the AppImage if it has been moved since.
pub fn refresh() {
    if let (Some(share), Some(appimage)) = (share(), appimage()) {
        let path = entry_path(&share);
        if let Ok(old) = fs::read_to_string(&path)
            && old != entry(&appimage)
        {
            let _ = write_to(&share, &appimage);
        }
    }
}

fn write_to(share: &Path, appimage: &Path) -> Result<()> {
    let icon = icon_path(share);
    fs::create_dir_all(icon.parent().context("icon folder")?)?;
    fs::write(&icon, ICON).context("write the icon")?;
    let path = entry_path(share);
    fs::create_dir_all(path.parent().context("menu folder")?)?;
    fs::write(&path, entry(appimage)).context("write the menu entry")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_quotes_the_path_and_files_land_in_share() {
        let text = entry(Path::new("/home/a b/Apps/Skratch $1.AppImage"));
        assert!(text.contains("Exec=\"/home/a b/Apps/Skratch \\\\$1.AppImage\" %F\n"));
        let share = tempfile::tempdir().unwrap();
        write_to(share.path(), Path::new("/x/Skratch.AppImage")).unwrap();
        assert!(icon_path(share.path()).is_file());
        assert!(
            fs::read_to_string(entry_path(share.path()))
                .unwrap()
                .contains("Exec=\"/x/Skratch.AppImage\" %F")
        );
    }

    #[test]
    fn every_menu_entry_opens_files_and_lists_the_same_types() {
        let own = entry(Path::new("/x/Skratch.AppImage"));
        for text in [
            own.as_str(),
            include_str!("../assets/skratch.desktop"),
            include_str!("../packaging/flatpak/io.github.iskuffed.Skratch.desktop"),
        ] {
            let line = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
            assert_eq!(line("MimeType="), Some(MIME_TYPES));
            assert!(line("Exec=").is_some_and(|exec| exec.ends_with(" %F")));
        }
        // the Arch package rewrites Exec; it must keep the files
        assert!(include_str!("../packaging/aur/PKGBUILD").contains("Exec=skratch %F"));
    }
}
