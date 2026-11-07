//! Matroska files (lofty cannot read or write them, symphonia cannot decode them) get their
//! tags, cover and audio analysis through ffmpeg.
use skratch::{library::Library, model::MetadataEdit};
use std::process::Command;

#[test]
fn an_mkv_is_read_edited_given_a_cover_and_analysed() {
    if Command::new("ffmpeg").arg("-version").output().is_err()
        || Command::new("ffprobe").arg("-version").output().is_err()
    {
        eprintln!("SKIPPED matroska check: install ffmpeg");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let music = temp.path().join("music");
    std::fs::create_dir(&music).unwrap();
    let file = music.join("clip [abc].mkv");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=160x90:rate=10:duration=3")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
        .args(["-c:v", "libx264", "-c:a", "aac", "-shortest"])
        .args(["-metadata", "title=Clip"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(made.success());

    let data = temp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let mut library = Library::open(&data).unwrap();
    library.add_source(&music).unwrap();
    library.scan(true).unwrap();
    let track = library.tracks().unwrap().remove(0);
    assert_eq!(track.title, "Clip");
    assert!(track.duration > 2.0, "duration {}", track.duration);

    let mut edit = MetadataEdit::from(&track);
    edit.artist = "Some Artist".into();
    edit.album = "Some Album".into();
    let edited = library.edit(track.id, &edit).unwrap();
    assert_eq!(
        (edited.artist.as_str(), edited.album.as_str()),
        ("Some Artist", "Some Album")
    );
    // the file itself now says so, and still has its picture and sound
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags=artist:stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(&file)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&probe.stdout).to_lowercase();
    assert!(
        text.contains("some artist") && text.contains("video") && text.contains("audio"),
        "{text}"
    );

    let mut cover = Vec::new();
    image::RgbImage::from_pixel(64, 64, image::Rgb([200_u8, 60, 60]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .unwrap();
    library.set_cover(track.id, &cover, true).unwrap();
    library.scan(true).unwrap();
    let again = library.tracks().unwrap().remove(0);
    assert!(again.artwork.is_some());
    assert_eq!(again.artist, "Some Artist");

    let analysis = skratch::analysis::analyse(&file).expect("ffmpeg decodes the audio");
    assert!(!analysis.peaks.is_empty());
}

#[test]
fn container_edits_keep_the_video_and_refuse_damaged_files() {
    use skratch::container;
    if Command::new("ffmpeg").arg("-version").output().is_err()
        || Command::new("ffprobe").arg("-version").output().is_err()
    {
        eprintln!("SKIPPED matroska check: install ffmpeg");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("clip.mkv");
    // the picture carries a filename tag and the year sits in a YEAR tag: neither may confuse the edits
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=160x90:rate=10:duration=3")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
        .args(["-c:v", "libx264", "-c:a", "aac", "-shortest"])
        .args(["-metadata:s:v:0", "filename=original-video.h264"])
        .args(["-metadata", "YEAR=1999"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(made.success());
    assert_eq!(container::read(&file).unwrap().year, Some(1999));

    let png = temp.path().join("cover.png");
    image::RgbImage::from_pixel(64, 64, image::Rgb([200_u8, 30, 30]))
        .save(&png)
        .unwrap();
    let bytes = std::fs::read(&png).unwrap();
    let out = temp.path().join("out.mkv");
    container::write_cover(&file, &out, Some(&bytes)).unwrap();
    let streams = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(&out)
        .output()
        .unwrap();
    let codecs = String::from_utf8_lossy(&streams.stdout);
    assert!(codecs.contains("h264"), "the real video survived: {codecs}");
    assert!(container::read(&out).unwrap().cover.is_some());

    let edit = MetadataEdit {
        year: None,
        ..Default::default()
    };
    let cleared = temp.path().join("cleared.mkv");
    container::write_tags(&file, &cleared, &edit).unwrap();
    assert_eq!(container::read(&cleared).unwrap().year, None);

    // a file cut off part way is not copied as if it were whole
    let mut broken = std::fs::read(&file).unwrap();
    let at = broken.len() / 2;
    for byte in &mut broken[at..at + 2000] {
        *byte = 0xA5;
    }
    let damaged = temp.path().join("damaged.mkv");
    std::fs::write(&damaged, broken).unwrap();
    let copy = temp.path().join("copy.mkv");
    assert!(container::write_tags(&damaged, &copy, &edit).is_err());
    assert!(!copy.exists(), "the half copy is removed");
}
