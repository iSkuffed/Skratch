# eframe 0.33.3, vendored for Skratch

Upstream: https://github.com/emilk/egui (crates.io `eframe` 0.33.3, MIT OR Apache-2.0, see `LICENSE-APACHE`).
Skratch uses it through `[patch.crates-io]` in the root `Cargo.toml`.

Skratch's pop-outs are windows of their own, drawn on the main window's thread. Upstream waits for the
display (swap interval 1) in every window. On Wayland that wait does not end while a window is minimised or
hidden, so one hidden window freezes all of them.

## What differs from upstream 0.33.3

All in `src/native/glow_integration.rs`, marked `Skratch:`:

- Windows other than the main one never wait for the display.
- The main window does not wait either while another window is open. Frames are then held to the refresh rate
  by the clock (`GlutinWindowContext::pace`). With only the main window open nothing changed.

`Cargo.toml` lost its `readme`; `README.md`, `Cargo.lock` and `Cargo.toml.orig` are left out.

Drop this directory and the patch entry when eframe stops blocking on hidden windows.
