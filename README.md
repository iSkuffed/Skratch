# Skratch

A small, native, vinyl-themed music player and library for Linux and Windows. Your files stay where they are, the app is one Rust binary (no webview), and playback goes through `mpv`.

**[iskuffed.github.io/Skratch](https://iskuffed.github.io/Skratch/)**: downloads and a tour.

![Skipping through three songs in the Liquid Glass theme: the colours follow each cover](docs/screenshots/colours.gif)

Smoother videos of both themes, and of a moving cover, are on the [website](https://iskuffed.github.io/Skratch/).

![Now Playing with a moving cover for Death Race for Love](docs/media/moving-cover.jpg)

## Features

- **Library:** album, artist and track views over your folders. It watches them for changes and never copies or moves your music.
- **Tags and covers:** edit tags in the file safely (temp copy, atomic rename), fill tags from filenames in bulk, and find covers on iTunes, Deezer and MusicBrainz / Cover Art Archive. Covers stay in Skratch's own cache unless you tick "Also save into the audio file".
- **Lyrics:** synced or plain, from a `.lrc` file, the file's tags, or (if you switch it on) LRCLIB, NetEase and Genius. Synced lines follow the song word by word.
- **Now playing:** a spinning record that pulses with the bass, the visualizer, lyrics, queue and library in one page, and a full-screen visualizer.
- **Themes:** Classic and Liquid Glass (frosted panels with the cover's colours glowing through) built in, and your own as TOML files. Window buttons go left or right as you like.
- **Moving covers:** give a song, some songs or a whole album (songs added later too) a short looping video as its cover. Paste a link or choose a video, drag a square over the part you want, and Skratch finds where the video repeats so the loop joins cleanly. Right-click the big cover on Now Playing, or use Edit > Moving Cover... on a song. Links need `yt-dlp`; there is a switch in Settings > Appearance. The cover can also play blurred behind Now Playing and the lyrics.
- **Animated covers:** add snow, rain, embers, fog, glow, bloom or a slow sway to a still cover, over all of it, inside a part you select, or on one color. Effects can move with the bass. Right-click the big cover, or use Edit > Animate Cover... on a song. Export Video in the same window saves it with the song as an MP4: square, wide or tall.
- **Videos:** music videos play their picture, with an ambient glow in the video's colours around it.
- **Downloads:** paste a link and `yt-dlp` + `ffmpeg` save the audio. Any site yt-dlp supports, no DRM services. A YouTube playlist link saves the whole playlist, skips songs you already have, and can make a Skratch playlist from it. Spotify song, album and playlist links work through [spotDL](https://github.com/spotDL/spotify-downloader) (Skratch fetches it on request): Spotify's own audio is DRM-protected, so each song is found on YouTube and saved with Spotify's tags and cover.
- **Tidy up:** finds duplicates and unfinished tags, suggests fixes from MusicBrainz that you apply or skip, and marks loose songs as "Singles".
- **Playback:** queue, playlists, shuffle, repeat, gapless, fades between songs, loudness levelling, EQ, sleep timer, plays and ratings, media keys, a choice of output device.
- **Song lists:** one list everywhere, with the same search, sort, filter and select. Drag to reorder the queue and playlists, or use Play Next.
- **Playlists:** smart ones (Recently Added, Most Played, Top Rated, Never Played), and M3U import and export.
- **Open files:** drag songs or folders onto the window (Wayland too) or use Open With, then play them now or add them to the queue.
- **Keys and windows:** keyboard shortcuts (Settings > Shortcuts lists them) and a mini player that plays moving and animated covers too. The editing windows are windows of their own.
- **ListenBrainz:** optional, off until you switch it on and give it a token.
- **Updates:** Skratch checks GitHub for a new version on start (you can turn this off), checks its signature and swaps itself in place.

Everything that talks to the internet is off until you ask for it or tick it. [More screenshots](docs/screenshots).

## Install

**Linux (x86_64):** download `Skratch-<version>-x86_64.AppImage` from [Releases](https://github.com/iSkuffed/Skratch/releases), run `chmod +x` on it and start it. Settings > Setup > App menu adds it to your app launcher; the entry follows the file if you move it.

**Arch Linux:** `skratch` on the AUR, for example `yay -S skratch`. It builds from source and pulls in mpv; yt-dlp and ffmpeg are optional.

**Flatpak (x86_64):** download `Skratch-<version>-x86_64.flatpak` and run `flatpak install --user Skratch-<version>-x86_64.flatpak`. mpv comes inside it. Its data lives in `~/.var/app/io.github.iskuffed.Skratch/` instead of the folder below.

**Windows (64-bit, early):** download `Skratch-<version>-windows-x86_64-setup.exe` and run it. It installs for your user only, so no admin prompt, adds Skratch to the Start menu and downloads mpv (and, if you leave it ticked, yt-dlp and ffmpeg) for you; uninstall it from Settings > Apps, which keeps your library. To run without installing, take `Skratch-<version>-windows-x86_64.zip` instead, unzip it and run `Skratch.exe`. Neither is code-signed, so SmartScreen may warn: More info, then Run anyway. This build has had less testing than the Linux one, so please open an issue if something is off.

**From source:** needs a Rust toolchain, a C compiler, `pkg-config` and D-Bus headers on Linux (Fedora: `gcc pkgconf-pkg-config dbus-devel`, Debian/Ubuntu: `build-essential pkg-config libdbus-1-dev`).

```sh
git clone https://github.com/iSkuffed/Skratch
cd Skratch
cargo build --release
./target/release/skratch
```

The first launch has a welcome page that sets up the rest:

- **Music folder:** where your music lives.
- **mpv:** on Windows it is downloaded into Skratch's own folder. On Linux it runs your package manager (dnf, apt, pacman or zypper) through the desktop's password prompt, and shows the command if you'd rather run it yourself.
- **Downloads (optional):** fetches `yt-dlp` and `ffmpeg` (with `ffprobe`) from their official releases (and `spotDL`, if you ask for it, for Spotify links), checks their checksums and keeps them in Skratch's folder. Nothing is installed system-wide. Besides downloading, `ffmpeg` and `ffprobe` are what let Skratch play the picture of a video file and read `.mkv` and `.webm` files, so install them (or run this step) if you use those.

Your library, cached artwork and settings live in `~/.local/share/skratch` (on Windows, `%APPDATA%\skratch\data`). Set `SKRATCH_DATA_DIR` to use a separate library. If Skratch crashes, a report lands in the `logs` folder there; Settings > About counts them and opens the folder, and attaching one to an issue helps a lot.

## Performance

Measured on a synthetic library of 20,000 tracks in 2,000 albums, each with its own cover (Fedora, Ryzen 7 5700X, RTX 3060; memory is PSS as `ps_mem` reports it, mpv included while playing):

| | |
|---|---|
| First scan of the 20,000 tracks, cold disk cache | 30 s |
| Start-up with the library already known | 0.5 s to the window, library shown at once |
| Memory, idle | 83 MB (55 MB of it with an empty library: graphics driver, interface) |
| Memory, after scrolling every album cover and searching | 106 MB |
| Memory, playing (Skratch + mpv) | 185 MB |
| CPU, idle | 0.3% of one core |
| CPU, playing | 12-19% of one core, from drawing the spinning record; mpv itself under 2% |

To run it yourself: `bench/make-library.sh` makes the library, `bench/bench.py` times the scan and samples memory through a fixed round of scrolling, searching and playing in Xvfb, and `bench/gpu.sh` measures CPU on the real GPU in a headless gamescope. Set `BENCH` to where the library should go.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests use mpv's null audio output and generated media, never your music folders. Pushing a `v*` tag runs `.github/workflows/release.yml`, which builds the AppImage, the Windows zip and the Windows installer (`installer/skratch.iss`, Inno Setup) and attaches them to a release.

One layout rule: scroll areas use `style::scroll()`, never `egui::ScrollArea::vertical()`, so a scrollbar doesn't drift with the longest row. `clippy.toml` enforces it.

## Credits

Lookups use [MusicBrainz](https://musicbrainz.org), the [Cover Art Archive](https://coverartarchive.org), iTunes, [Deezer](https://www.deezer.com), [TheAudioDB](https://www.theaudiodb.com), [LRCLIB](https://lrclib.net), NetEase Cloud Music and [Genius](https://genius.com). The artwork and words belong to their artists and these services. Downloads use [yt-dlp](https://github.com/yt-dlp/yt-dlp), [ffmpeg](https://ffmpeg.org) and, for Spotify links, [spotDL](https://github.com/spotDL/spotify-downloader). Thanks to everyone who works on them.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). AIMP was an inspiration; no AIMP code, skins or artwork are included.

Made by [iSkuffed](https://github.com/iSkuffed).
