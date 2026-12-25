//! Runs the real spotDL against Spotify and YouTube. Skipped unless SKRATCH_SPOTDL names a spotDL
//! program, because it needs the network.
use skratch::download::{DownloadEvent, DownloadFormat, DownloadRequest, Downloader, VideoQuality};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

fn run(
    downloader: &mut Downloader,
    url: &str,
    dir: &std::path::Path,
    playlist: bool,
    skip: Option<std::collections::HashSet<String>>,
) -> Vec<DownloadEvent> {
    downloader
        .start(DownloadRequest {
            url: url.into(),
            destination: dir.to_owned(),
            format: DownloadFormat::Mp3,
            quality: VideoQuality::default(),
            playlist,
            skip,
            clean_titles: true,
        })
        .unwrap();
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < Duration::from_secs(300) {
        if let Ok(event) = downloader.events.recv_timeout(Duration::from_secs(1)) {
            let end = matches!(
                event,
                DownloadEvent::Finished(_)
                    | DownloadEvent::PlaylistDone { .. }
                    | DownloadEvent::Failed(_)
                    | DownloadEvent::Cancelled
            );
            seen.push(event);
            if end {
                break;
            }
        }
    }
    seen
}

#[test]
fn spotdl_saves_a_song_with_a_slash_in_the_artist_and_a_short_album() {
    let Some(spotdl) = std::env::var_os("SKRATCH_SPOTDL").map(PathBuf::from) else {
        eprintln!("SKIPPED real spotDL check: set SKRATCH_SPOTDL");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut downloader = Downloader::new(Arc::new(|| {}));
    downloader.set_spotdl(Some((spotdl, PathBuf::from("ffmpeg"))));

    let events = run(
        &mut downloader,
        "https://open.spotify.com/track/08mG3Y1vljYA6bvDt4Wqkj",
        dir.path(),
        true,
        None,
    );
    println!("{events:#?}");
    let Some(DownloadEvent::Finished(path)) = events.last() else {
        panic!("a song link should end with Finished: {events:#?}");
    };
    assert!(path.starts_with(dir.path()) && path.is_file(), "{path:?}");
    println!("saved as {path:?}");

    // an album: one song is already in the library, so it is left out but still listed
    let album = tempfile::tempdir().unwrap();
    let skip = ["Rick Astley - Slipping Away".to_owned()]
        .into_iter()
        .collect();
    let events = run(
        &mut downloader,
        "https://open.spotify.com/album/6eUW0wxWtzkFdaEFsTJto6",
        album.path(),
        true,
        Some(skip),
    );
    let Some(DownloadEvent::PlaylistDone {
        saved,
        total,
        skipped,
        title,
        ids,
    }) = events.last()
    else {
        panic!(
            "an album link should end with PlaylistDone: {:#?}",
            events.last()
        );
    };
    assert_eq!((*saved, *total, *skipped), (9, 10, 1), "{events:#?}");
    assert_eq!(title, "Whenever You Need Somebody");
    assert_eq!(ids.len(), 10);
    assert_eq!(
        std::fs::read_dir(album.path()).unwrap().count(),
        9,
        "only the songs, no leftovers"
    );
}
