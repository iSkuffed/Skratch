use image::{Rgb, RgbImage};
use lofty::{file::TaggedFileExt, read_from_path, tag::Accessor};
use skratch::{library::Library, model::MetadataEdit};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn write_wav(path: &Path) {
    let samples = vec![0u8; 16_000];
    let mut wav = Vec::with_capacity(44 + samples.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8_000u32.to_le_bytes());
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(&samples);
    fs::write(path, wav).expect("write synthetic WAV");
}

fn edit_for(filename: &str) -> MetadataEdit {
    MetadataEdit {
        title: "Edited Title".to_owned(),
        artist: "Example Artist".to_owned(),
        album: "Example Album".to_owned(),
        album_artist: String::new(),
        genre: "Electronic".to_owned(),
        year: Some(2024),
        track_number: Some(3),
        disc_number: None,
        filename: filename.to_owned(),
    }
}

#[test]
fn scan_persists_sources_and_tracks_across_overlapping_roots() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let outer = temp.path().join("music");
    let nested = outer.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let media = nested.join("song.wav");
    write_wav(&media);

    let mut library = Library::open(&data).unwrap();
    library.add_source(&outer).unwrap();
    library.add_source(&nested).unwrap();
    let report = library.scan(false).unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(library.tracks().unwrap().len(), 1);
    let id = library.tracks().unwrap()[0].id;

    drop(library);
    let mut library = Library::open(&data).unwrap();
    assert_eq!(library.sources().unwrap().len(), 2);
    assert_eq!(library.tracks().unwrap()[0].id, id);

    library.remove_source(&outer).unwrap();
    assert_eq!(library.tracks().unwrap().len(), 1);
    library.remove_source(&nested).unwrap();
    assert!(library.tracks().unwrap().is_empty());
}

#[test]
fn offline_roots_keep_tracks_and_available_roots_prune_deleted_files() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    fs::rename(&music, temp.path().join("offline")).unwrap();
    let report = library.scan(false).unwrap();
    assert_eq!(library.tracks().unwrap().len(), 1);
    assert!(!report.warnings.is_empty());

    fs::rename(temp.path().join("offline"), &music).unwrap();
    fs::remove_file(music.join("song.wav")).unwrap();
    library.scan(false).unwrap();
    assert!(library.tracks().unwrap().is_empty());
}

#[test]
fn edits_tags_and_renames_without_changing_the_track_id() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let before = library.tracks().unwrap().remove(0);
    let edited = library.edit(before.id, &edit_for("renamed.WAV")).unwrap();

    assert_eq!(edited.id, before.id);
    assert_eq!(edited.path, music.join("renamed.WAV"));
    assert_eq!(edited.title, "Edited Title");
    assert_eq!(edited.artist, "Example Artist");
    let tagged = read_from_path(&edited.path).unwrap();
    let tag = tagged.primary_tag().unwrap();
    assert_eq!(tag.title().as_deref(), Some("Edited Title"));
    assert_eq!(tag.artist().as_deref(), Some("Example Artist"));

    drop(library);
    let mut library = Library::open(&data).unwrap();
    assert_eq!(library.tracks().unwrap()[0].id, before.id);
    assert_eq!(library.tracks().unwrap()[0].path, edited.path);
    library.scan(false).unwrap();
    assert_eq!(library.tracks().unwrap()[0].id, before.id);
}

#[test]
fn collision_and_invalid_filename_leave_media_bytes_unchanged() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    let source = music.join("song.wav");
    let collision = music.join("taken.wav");
    write_wav(&source);
    write_wav(&collision);
    let original_bytes = fs::read(&source).unwrap();
    let collision_bytes = fs::read(&collision).unwrap();

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let track = library
        .tracks()
        .unwrap()
        .into_iter()
        .find(|track| track.path == source)
        .unwrap();

    assert!(library.edit(track.id, &edit_for("taken.wav")).is_err());
    assert!(library.edit(track.id, &edit_for("../outside.wav")).is_err());
    assert_eq!(fs::read(&source).unwrap(), original_bytes);
    assert_eq!(fs::read(&collision).unwrap(), collision_bytes);
    assert!(!temp.path().join("outside.wav").exists());
}

#[test]
fn fallback_audio_files_are_indexed_with_filename_titles() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    fs::write(music.join("Unparsed MP4.mp4"), b"not a parseable MP4").unwrap();

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    let report = library.scan(false).unwrap();
    let tracks = library.tracks().unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].title, "Unparsed MP4");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("filename metadata fallback"))
    );
}

#[test]
fn folder_cover_is_thumbnailed_and_refreshed_when_changed() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));
    RgbImage::from_pixel(512, 128, Rgb([220, 20, 30]))
        .save(music.join("cover.png"))
        .unwrap();

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let track = library.tracks().unwrap().remove(0);
    let artwork_path = track.artwork.unwrap();
    let first_thumbnail = fs::read(&artwork_path).unwrap();
    let dimensions = image::image_dimensions(&artwork_path).unwrap();
    assert!(dimensions.0 <= 256 && dimensions.1 <= 256);

    RgbImage::from_pixel(512, 256, Rgb([10, 50, 220]))
        .save(music.join("cover.png"))
        .unwrap();
    library.scan(false).unwrap();
    assert_ne!(fs::read(&artwork_path).unwrap(), first_thumbnail);
}

#[test]
fn filename_only_rename_works_for_fallback_formats_without_changing_bytes() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    let source = music.join("Unparsed MP4.mp4");
    fs::write(&source, b"not a parseable MP4").unwrap();
    let original_bytes = fs::read(&source).unwrap();

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let track = library.tracks().unwrap().remove(0);
    let mut edit = MetadataEdit::from(&track);
    edit.filename = "Renamed.mp4".to_owned();

    let renamed = library.edit(track.id, &edit).unwrap();
    assert_eq!(renamed.id, track.id);
    assert_eq!(renamed.path, music.join("Renamed.mp4"));
    assert_eq!(fs::read(&renamed.path).unwrap(), original_bytes);
    assert!(!source.exists());
}

#[test]
fn clearing_year_from_mp3_and_m4a_persists_after_rescan() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping MP3/M4A year round-trip: ffmpeg is unavailable");
        return;
    }

    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    for (extension, codec) in [("mp3", "libmp3lame"), ("m4a", "aac")] {
        let path = music.join(format!("year.{extension}"));
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "0.2",
                "-metadata",
                "date=1999",
                "-codec:a",
                codec,
                "-y",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "ffmpeg could not create {extension} fixture"
        );
    }

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    for mut track in library.tracks().unwrap() {
        assert_eq!(
            track.year,
            Some(1999),
            "year missing for {}",
            track.path.display()
        );
        let mut edit = MetadataEdit::from(&track);
        edit.year = None;
        track = library.edit(track.id, &edit).unwrap();
        assert_eq!(track.year, None);
        let tagged = read_from_path(&track.path).unwrap();
        assert_eq!(
            tagged.primary_tag().and_then(Accessor::year),
            None,
            "year remained in {}",
            track.path.display()
        );
    }
    library.scan(true).unwrap();
    assert!(
        library
            .tracks()
            .unwrap()
            .iter()
            .all(|track| track.year.is_none())
    );
}

#[test]
fn unfinished_downloads_are_hidden_until_published() {
    let temp = tempdir().unwrap();
    let music = temp.path().join("music");
    let staging = music.join(".skratch-download-fixture");
    fs::create_dir_all(&staging).unwrap();
    write_wav(&staging.join("unfinished.wav"));
    let mut library = Library::open(&temp.path().join("data")).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    assert!(library.tracks().unwrap().is_empty());
    fs::rename(staging.join("unfinished.wav"), music.join("finished.wav")).unwrap();
    library.scan(false).unwrap();
    assert_eq!(library.tracks().unwrap().len(), 1);
}

fn cover_png(color: [u8; 3]) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    RgbImage::from_pixel(600, 600, Rgb(color))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    png.into_inner()
}

#[test]
fn online_cover_stays_in_the_cache_and_survives_rescans() {
    let temp = tempdir().unwrap();
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));
    // a folder cover would normally win; the chosen cover must beat it
    RgbImage::from_pixel(64, 64, Rgb([220, 20, 30]))
        .save(music.join("cover.png"))
        .unwrap();
    let before = fs::read(music.join("song.wav")).unwrap();

    let mut library = Library::open(&temp.path().join("data")).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let id = library.tracks().unwrap()[0].id;

    library
        .set_cover(id, &cover_png([10, 50, 220]), false)
        .unwrap();
    for force in [false, true] {
        library.scan(force).unwrap();
        let art = library.tracks().unwrap()[0].artwork.clone().unwrap();
        let pixel = image::open(&art).unwrap().to_rgb8().get_pixel(5, 5).0;
        assert!(
            pixel[2] > 150 && pixel[0] < 60,
            "online cover was replaced: {pixel:?}"
        );
    }
    assert_eq!(
        fs::read(music.join("song.wav")).unwrap(),
        before,
        "file must be untouched"
    );
    assert!(library.set_cover(id, b"not an image", false).is_err());
}

#[test]
fn embedding_a_cover_writes_it_into_the_file_and_keeps_the_tags() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping cover embed: ffmpeg is unavailable");
        return;
    }
    let temp = tempdir().unwrap();
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    for (name, codec) in [
        ("a.mp3", "libmp3lame"),
        ("b.flac", "flac"),
        ("c.m4a", "aac"),
    ] {
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=8000:cl=mono",
                "-t",
                "0.2",
                "-metadata",
                "title=Keep Me",
                "-codec:a",
                codec,
                "-y",
            ])
            .arg(music.join(name))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let mut library = Library::open(&temp.path().join("data")).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    for track in library.tracks().unwrap() {
        library
            .set_cover(track.id, &cover_png([200, 40, 40]), true)
            .unwrap();
        let tagged = read_from_path(&track.path).unwrap();
        let tag = tagged.primary_tag().unwrap();
        assert_eq!(
            tag.pictures().len(),
            1,
            "no cover in {}",
            track.path.display()
        );
        assert_eq!(tag.title().as_deref(), Some("Keep Me"));
    }
    library.scan(false).unwrap();
    let tracks = library.tracks().unwrap();
    assert!(
        tracks
            .iter()
            .all(|t| t.artwork.is_some() && t.title == "Keep Me")
    );
    // no leftover temp copies next to the music
    assert!(fs::read_dir(&music).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".skratch-edit-")
    }));

    // taking the covers out again (undoing a suggestion) leaves the tags and the scan agrees
    for track in &tracks {
        library.remove_cover(track.id).unwrap();
        let tagged = read_from_path(&track.path).unwrap();
        assert!(
            tagged.primary_tag().unwrap().pictures().is_empty(),
            "cover left in {}",
            track.path.display()
        );
        assert_eq!(
            tagged.primary_tag().unwrap().title().as_deref(),
            Some("Keep Me")
        );
    }
    library.scan(false).unwrap();
    assert!(
        library
            .tracks()
            .unwrap()
            .iter()
            .all(|t| t.artwork.is_none() && t.title == "Keep Me")
    );
}

#[test]
fn a_cover_can_be_embedded_into_an_mp3_that_only_has_id3v1_tags() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping ID3v1 cover embed: ffmpeg is unavailable");
        return;
    }
    let temp = tempdir().unwrap();
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    // the accent straddles byte 30, where an ID3v1 field gets cut
    let title = format!("{}é tail", "x".repeat(29));
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi"])
        .args(["-i", "anullsrc=r=8000:cl=mono", "-t", "0.2"])
        .args(["-metadata", &format!("title={title}")])
        .args(["-write_id3v2", "0", "-write_id3v1", "1", "-y"])
        .arg(music.join("old.mp3"))
        .status()
        .unwrap();
    assert!(status.success());
    let mut library = Library::open(&temp.path().join("data")).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let track = library.tracks().unwrap().remove(0);
    library
        .set_cover(track.id, &cover_png([40, 90, 200]), true)
        .unwrap();
    let tagged = read_from_path(&track.path).unwrap();
    assert_eq!(tagged.primary_tag().unwrap().pictures().len(), 1);
}

#[test]
fn plays_and_ratings_are_kept_across_edits_rescans_and_restarts() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let id = library.tracks().unwrap()[0].id;
    let fresh = &library.tracks().unwrap()[0];
    assert_eq!((fresh.plays, fresh.last_played, fresh.rating), (0, None, 0));

    library.record_play(id, 1_000).unwrap();
    library.record_play(id, 2_000).unwrap();
    library.rate(&[id], 4).unwrap();
    library.edit(id, &edit_for("renamed.WAV")).unwrap();
    library.scan(true).unwrap();
    drop(library);

    let library = Library::open(&data).unwrap();
    let track = &library.tracks().unwrap()[0];
    assert_eq!(track.id, id);
    assert_eq!(
        (track.plays, track.last_played, track.rating),
        (2, Some(2_000), 4)
    );
}

#[test]
fn unfinished_editing_copies_are_not_songs() {
    let temp = tempdir().unwrap();
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));
    // what an interrupted lyrics or tag write leaves behind
    let copy = music.join(".skratch-edit-leftover.wav");
    write_wav(&copy);

    let mut library = Library::open(&temp.path().join("data")).unwrap();
    library.add_source(&music).unwrap();
    assert_eq!(library.scan(false).unwrap().indexed, 1);
    // a recent copy might still be in use, so it stays
    assert!(copy.exists());
}

#[test]
fn suggestion_answers_are_kept_and_an_older_database_gains_the_columns() {
    use skratch::model::{SUGGEST_APPLIED, SUGGEST_NEVER};
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("song.wav"));

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let id = library.tracks().unwrap()[0].id;
    assert_eq!(library.tracks().unwrap()[0].suggest, 0);
    library.set_suggest(&[id], SUGGEST_APPLIED, 5_000).unwrap();
    library.rate(&[id], 3).unwrap();
    library.set_suggest(&[id], SUGGEST_NEVER, 6_000).unwrap();
    library.scan(true).unwrap();
    drop(library);

    // a library made before the answers were kept: the table lacks the columns
    let old = rusqlite::Connection::open(data.join("library.sqlite3")).unwrap();
    old.execute_batch(
        "ALTER TABLE track_stats DROP COLUMN suggest; ALTER TABLE track_stats DROP COLUMN suggest_at;",
    )
    .unwrap();
    drop(old);
    let library = Library::open(&data).unwrap();
    let track = &library.tracks().unwrap()[0];
    assert_eq!(
        (track.suggest, track.suggest_at, track.rating),
        (0, None, 3)
    );
    drop(library);

    let mut library = Library::open(&data).unwrap();
    library.set_suggest(&[id], SUGGEST_NEVER, 7_000).unwrap();
    let track = &library.tracks().unwrap()[0];
    assert_eq!(
        (track.suggest, track.suggest_at),
        (SUGGEST_NEVER, Some(7_000))
    );
}

#[test]
fn excluded_songs_stay_out_of_scans_and_deleted_ones_leave_the_disk() {
    let temp = tempdir().unwrap();
    let data = temp.path().join("data");
    let music = temp.path().join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("keep.wav"));
    write_wav(&music.join("hide.wav"));
    write_wav(&music.join("gone.wav"));

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let id = |library: &Library, name: &str| {
        library
            .tracks()
            .unwrap()
            .into_iter()
            .find(|t| t.path.ends_with(name))
            .map(|t| t.id)
    };
    let (hide, gone) = (
        id(&library, "hide.wav").unwrap(),
        id(&library, "gone.wav").unwrap(),
    );

    library.exclude(&[hide]).unwrap();
    assert!(music.join("hide.wav").exists(), "excluding keeps the file");
    library.scan(true).unwrap();
    assert_eq!(
        id(&library, "hide.wav"),
        None,
        "a scan does not bring it back"
    );
    assert_eq!(library.excluded().unwrap().len(), 1);

    // not the real trash: the temporary folder's volume would get a trash folder of its own
    let (count, failed) = library
        .delete_files_with(&[gone], |path| {
            fs::remove_file(path).map_err(|e| e.to_string())
        })
        .unwrap();
    assert_eq!((count, failed.len()), (1, 0));
    assert!(!music.join("gone.wav").exists());
    library.scan(true).unwrap();
    assert_eq!(library.tracks().unwrap().len(), 1);

    let hidden = library.excluded().unwrap();
    library.include_again(&hidden).unwrap();
    library.scan(true).unwrap();
    assert_eq!(library.tracks().unwrap().len(), 2);
    assert!(library.excluded().unwrap().is_empty());
}

#[test]
fn the_date_added_is_kept_and_older_rows_read_as_the_files_date() {
    let temp = tempfile::tempdir().unwrap();
    let (data, music) = (temp.path().join("data"), temp.path().join("music"));
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("a.wav"));
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    fs::File::options()
        .write(true)
        .open(music.join("a.wav"))
        .unwrap()
        .set_modified(old)
        .unwrap();

    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let added = library.tracks().unwrap()[0].added_at;
    assert!(added > 1_000_000, "{added}");
    library.scan(true).unwrap();
    assert_eq!(library.tracks().unwrap()[0].added_at, added);
    drop(library);

    // a library from before the column was there
    rusqlite::Connection::open(data.join("library.sqlite3"))
        .unwrap()
        .execute_batch("ALTER TABLE tracks DROP COLUMN added_at;")
        .unwrap();
    let library = Library::open(&data).unwrap();
    assert_eq!(library.tracks().unwrap()[0].added_at, 1_000_000);
}

/// The test starts itself again with its own data folder, so the trash it fills is inside the
/// temporary folder and never the user's.
#[cfg(target_os = "linux")]
#[test]
fn deleted_files_go_to_the_trash() {
    let Some(root) = std::env::var_os("SKRATCH_TRASH_TEST") else {
        let temp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "deleted_files_go_to_the_trash"])
            .env("SKRATCH_TRASH_TEST", temp.path())
            .env("XDG_DATA_HOME", temp.path().join("share"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let root = std::path::PathBuf::from(root);
    let music = root.join("music");
    fs::create_dir_all(&music).unwrap();
    write_wav(&music.join("gone.wav"));
    write_wav(&music.join("already.wav"));
    let mut library = Library::open(&root.join("data")).unwrap();
    library.add_source(&music).unwrap();
    library.scan(false).unwrap();
    let ids: Vec<i64> = library.tracks().unwrap().iter().map(|t| t.id).collect();
    fs::remove_file(music.join("already.wav")).unwrap();

    let (count, failed) = library.delete_files(&ids).unwrap();
    assert_eq!((count, failed), (2, Vec::new()));
    assert!(!music.join("gone.wav").exists());
    assert!(root.join("share/Trash/files/gone.wav").is_file());
    assert!(root.join("share/Trash/info/gone.wav.trashinfo").is_file());
    assert!(library.tracks().unwrap().is_empty());
}
