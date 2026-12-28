//! The window's app: the interface behind a lock, with a thread that keeps playback going while
//! no frames are drawn.
//!
//! A minimised window gets no frame callbacks on Wayland, so the drawing loop stalls (egui issue
//! #5136), and with it everything that ran once per frame: a track that ends would not start the
//! next one, and the media keys and the desktop's now-playing widget would not answer until the
//! window came back. The watcher notices that frames have stopped and does that work itself.
use super::Skratch;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread::Thread,
    time::{Duration, Instant},
};

/// How often the watcher works once frames have stopped, and how long without one counts as
/// that. A window with nothing moving hardly draws either; for one that is showing, the watcher
/// only handles what is already waiting.
const WATCH_EVERY: Duration = Duration::from_millis(200);
const STALLED_AFTER: Duration = Duration::from_millis(600);
/// How often it works while nothing plays: then only a `nudge` brings anything new.
const IDLE_EVERY: Duration = Duration::from_secs(1);

/// The watcher, for `nudge`.
static WATCHER: OnceLock<Thread> = OnceLock::new();

/// Something happened on another thread: has the watcher look at once, in case no frame will.
pub(super) fn nudge() {
    if let Some(watcher) = WATCHER.get() {
        watcher.unpark();
    }
}

/// What the watcher needs from the app it keeps going.
trait Watched {
    /// When the last frame began.
    fn last_frame(&self) -> Instant;
    /// Nothing is playing.
    fn idle(&self) -> bool;
    /// Does the playback work a frame would have done. True when the window should redraw.
    fn step(&mut self, ctx: &egui::Context) -> bool;
}

impl Watched for Skratch {
    fn last_frame(&self) -> Instant {
        self.frame_at
    }

    fn idle(&self) -> bool {
        !self.playing
    }

    fn step(&mut self, ctx: &egui::Context) -> bool {
        self.drain_events();
        self.keep_playing(ctx)
    }
}

/// Starts the watcher thread: once no frame has begun for `stalled`, it does the playback work
/// itself, every `every` (or when nudged). It ends once the app has been dropped.
fn watch<T: Watched + Send + 'static>(
    app: &Arc<Mutex<T>>,
    ctx: egui::Context,
    every: Duration,
    stalled: Duration,
) {
    let app = Arc::downgrade(app);
    // without a watcher the app still works, it just stalls when minimised as it always did
    let watcher = std::thread::Builder::new()
        .name("playback-watch".into())
        .spawn(move || {
            loop {
                let Some(app) = app.upgrade() else { return };
                let Ok(mut watched) = app.lock() else { return };
                let since = watched.last_frame().elapsed();
                let wait = if since < stalled {
                    None
                } else {
                    if watched.step(&ctx) {
                        ctx.request_repaint();
                    }
                    Some(if watched.idle() { IDLE_EVERY } else { every })
                };
                drop(watched);
                drop(app);
                match wait {
                    Some(wait) => std::thread::park_timeout(wait),
                    // not before frames can count as stopped
                    None => std::thread::sleep((stalled - since).max(every)),
                }
            }
        });
    if let Ok(watcher) = watcher {
        let _ = WATCHER.set(watcher.thread().clone());
    }
}

/// What `eframe` runs: the interface, shared with the watcher.
pub struct Shell(Arc<Mutex<Skratch>>);

impl Shell {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        data_dir: PathBuf,
        inbox: skratch::open::Inbox,
    ) -> Self {
        let app = Arc::new(Mutex::new(Skratch::new(cc, data_dir, inbox)));
        watch(&app, cc.egui_ctx.clone(), WATCH_EVERY, STALLED_AFTER);
        Self(app)
    }

    fn app(&self) -> MutexGuard<'_, Skratch> {
        // a panic on the watcher must not take the window down with it
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        eframe::App::raw_input_hook(&mut *self.app(), ctx, raw_input);
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        eframe::App::update(&mut *self.app(), ctx, frame);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        eframe::App::clear_color(&*self.app(), visuals)
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        eframe::App::on_exit(&mut *self.app(), gl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        frame: Instant,
        steps: Arc<AtomicUsize>,
    }

    impl Watched for Fake {
        fn last_frame(&self) -> Instant {
            self.frame
        }

        fn idle(&self) -> bool {
            false
        }

        fn step(&mut self, _: &egui::Context) -> bool {
            self.steps.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    #[test]
    fn the_watcher_steps_in_only_once_frames_have_stopped() {
        let steps = Arc::new(AtomicUsize::new(0));
        let app = Arc::new(Mutex::new(Fake {
            frame: Instant::now(),
            steps: steps.clone(),
        }));
        watch(
            &app,
            egui::Context::default(),
            Duration::from_millis(5),
            Duration::from_millis(300),
        );
        // frames keep coming, so the watcher leaves everything to them
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(5));
            app.lock().unwrap().frame = Instant::now();
        }
        assert_eq!(steps.load(Ordering::SeqCst), 0);
        // the window is minimised: frames stop and the watcher takes over
        std::thread::sleep(Duration::from_millis(700));
        assert!(steps.load(Ordering::SeqCst) > 0);
    }
}
