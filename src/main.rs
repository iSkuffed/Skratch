// no console window behind the app on Windows
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod artwork;
mod service;
mod state;
mod style;
mod theme;

use std::path::PathBuf;

/// Every window's app id. A package with its own (Flatpak) sets it, so the desktop matches window
/// and icon.
const APP_ID: &str = match option_env!("SKRATCH_APP_ID") {
    Some(id) => id,
    None => "skratch",
};

// On Windows the icon comes from the exe itself (see build.rs), which has every size in it.
#[cfg(not(windows))]
fn window_icon() -> eframe::egui::IconData {
    let icon = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("bundled icon decodes")
        .into_rgba8();
    let (width, height) = icon.dimensions();
    eframe::egui::IconData {
        rgba: icon.into_raw(),
        width,
        height,
    }
}

/// Lets the C allocator keep two memory pools instead of one per worker thread. Each thread that
/// decodes a track or a cover otherwise gets a pool of its own that holds on to its busiest
/// moment for good, so a long session creeps up by tens of megabytes. `MALLOC_ARENA_MAX` in the
/// environment still wins.
#[cfg(target_os = "linux")]
fn share_allocator_pools() {
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    const M_ARENA_MAX: i32 = -8;
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: called first thing in `main`, before any other thread exists.
        unsafe { mallopt(M_ARENA_MAX, 2) };
    }
}

#[cfg(not(target_os = "linux"))]
fn share_allocator_pools() {}

fn main() -> anyhow::Result<()> {
    share_allocator_pools();
    skratch::update::tidy();
    let data_dir = if let Some(path) = std::env::var_os("SKRATCH_DATA_DIR") {
        PathBuf::from(path)
    } else {
        directories::ProjectDirs::from("", "", "skratch")
            .ok_or_else(|| anyhow::anyhow!("Cannot find application data directory"))?
            .data_dir()
            .to_path_buf()
    };
    std::fs::create_dir_all(&data_dir)?;
    skratch::tools::remember_data_dir(&data_dir);
    skratch::crash::install(&data_dir);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--install-tools") {
        skratch::tools::install_from_args(&data_dir, &args[1..]);
        return Ok(());
    }
    // songs named on the command line open here, or in the copy already running on this data folder
    let inbox = skratch::open::Inbox::claim(&data_dir);
    if !args.is_empty() {
        match inbox.send(&args) {
            Ok(()) if inbox.handed_over() => return Ok(()),
            Ok(()) => {}
            Err(error) => eprintln!("Cannot open {}: {error}", args.join(" ")),
        }
    }
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([900.0, 600.0])
        .with_app_id(APP_ID)
        .with_decorations(false)
        .with_transparent(true);
    #[cfg(not(windows))]
    let viewport = viewport.with_icon(window_icon());
    skratch::desktop::refresh();
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        vsync: true,
        ..Default::default()
    };
    let result = eframe::run_native(
        "Skratch",
        options,
        Box::new({
            let data_dir = data_dir.clone();
            move |cc| Ok(Box::new(app::Shell::new(cc, data_dir, inbox)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("the window could not open: {e}"));
    if let Err(error) = &result {
        skratch::crash::record_error(&data_dir, error);
    }
    // an update installed while it ran takes over now that everything is saved
    skratch::update::relaunch_if_asked();
    result
}
