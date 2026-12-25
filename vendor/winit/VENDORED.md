# winit 0.30.13, vendored for Skratch

Upstream: https://github.com/rust-windowing/winit (crates.io `winit` 0.30.13, Apache-2.0, see `LICENSE`).
Skratch uses it through `[patch.crates-io]` in the root `Cargo.toml`, because eframe 0.33 pins
winit 0.30 and 0.30 has no file drop support on Wayland.

## What differs from upstream 0.30.13

Added (Wayland, incoming file drops only; based on the backport in https://github.com/emilk/egui/issues/8805
with its outgoing-drag half left out):

- `src/platform_impl/linux/wayland/dnd.rs`: `DataDeviceHandler` and `DataOfferHandler` for `WinitState`,
  the `text/uri-list` parser, and its unit tests. It sends `HoveredFile` (with an empty path: the
  list can only be read on drop), `HoveredFileCancelled` and `DroppedFile`.
  - Only `text/uri-list` and `x-special/gnome-copied-files` are accepted. Text, images and other types are
    not, and there is no fallback to the first offered type.
  - Only the Copy action is offered, so a source that also offers Move never deletes the original.
  - `file:///path` and `file://localhost/path` are taken, other hosts and schemes are skipped, and paths
    stay raw bytes (non-UTF-8 names survive).
  - The list is read on a short-lived thread (5 s without data, 4 MiB at most) that wakes the event loop.
- `wayland/state.rs`: `data_device_manager_state` (optional: a compositor without
  `wl_data_device_manager` just has no file drops), `current_drag_offer`, `dnd_awakener`.
- `wayland/seat/mod.rs`: `WinitSeatState::data_device`, created in `new_seat`, released when the seat goes
  (`remove_seat` also cancels a hover that came from it).
- `wayland/event_loop/mod.rs`: stores the event loop awakener in `dnd_awakener`.
- `wayland/mod.rs`: `mod dnd;`.

Changed:

- `Cargo.toml`: dropped the `[[example]]`, `[[test]]`, `[dev-dependencies]` and docs.rs sections and the
  `readme`; `include` lists only what is kept; the `wayland` feature also enables `percent-encoding`
  (upstream only had it under `x11`). No dependency or version changed, so `Cargo.lock` only lost
  winit's registry `source` and `checksum`.

Left out (the build does not need them): `examples/`, `tests/`, `docs/`, `README.md`, `FEATURES.md`.
Everything else under `src/` is unchanged, including other platforms.

To run the DnD unit tests: `cargo test --offline -p winit --lib` from the repository root.

Not outgoing drags: `start_drag*`, data sources and global state from the backport are not here.
Drop this directory and the patch entry when eframe moves to a winit with Wayland drops (0.31).
