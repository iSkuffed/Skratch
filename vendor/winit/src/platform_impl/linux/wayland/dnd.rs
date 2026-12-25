//! Incoming drag and drop of files (`HoveredFile`, `HoveredFileCancelled`, `DroppedFile`).
//!
//! Not part of upstream winit 0.30: based on the backport in egui issue 8805, reduced to the
//! receiving half. See `VENDORED.md` at the root of this crate.

use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use rustix::event::{PollFd, PollFlags};
use sctk::data_device_manager::data_device::DataDeviceHandler;
use sctk::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use sctk::data_device_manager::ReadPipe;
use sctk::reexports::client::protocol::wl_data_device::WlDataDevice;
use sctk::reexports::client::protocol::wl_data_device_manager::DndAction;
use sctk::reexports::client::protocol::wl_surface::WlSurface;
use sctk::reexports::client::{Connection, Proxy, QueueHandle};

use crate::event::WindowEvent;
use crate::platform_impl::wayland::state::WinitState;

/// Types we take, best first. Nothing else is accepted, so dragged text or images are refused.
const FILE_MIME_TYPES: [&str; 2] = ["text/uri-list", "x-special/gnome-copied-files"];

/// A drop that sends more than this, or stalls for longer than `READ_TIMEOUT`, is dropped.
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5);

fn pick_file_mime(offered: &[String]) -> Option<String> {
    FILE_MIME_TYPES.iter().find_map(|wanted| offered.iter().find(|m| m == wanted)).cloned()
}

/// Local paths in a `text/uri-list` (or GNOME's `copy`/`cut` + URIs) body. Anything that is not
/// a `file:` URI of this machine is skipped.
fn parse_uri_list(body: &[u8]) -> Vec<PathBuf> {
    let Ok(body) = std::str::from_utf8(body) else { return Vec::new() };
    body.lines().filter_map(|line| file_uri_to_path(line.trim())).collect()
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let scheme = uri.get(..5)?;
    if !scheme.eq_ignore_ascii_case("file:") {
        return None;
    }
    let rest = uri[5..].strip_prefix("//")?;
    let path = match rest.find('/') {
        // `file:///path`
        Some(0) => rest,
        Some(i) if rest[..i].eq_ignore_ascii_case("localhost") => &rest[i..],
        // A remote host, or no path at all.
        _ => return None,
    };
    let bytes = percent_decode_str(path).collect::<Vec<u8>>();
    // A NUL cannot be part of a Linux path.
    if bytes.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

/// Reads the pipe to its end. `None` if the source stalls, errors or sends too much.
fn read_all(mut pipe: ReadPipe) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut fds = [PollFd::new(&pipe, PollFlags::IN)];
        match rustix::event::poll(&mut fds, READ_TIMEOUT.as_millis() as i32) {
            Ok(0) => return None,
            Ok(_) => {},
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
        match pipe.read(&mut buf) {
            Ok(0) => return Some(data),
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.len() > MAX_LIST_BYTES {
                    return None;
                }
            },
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

// `sctk::delegate_data_device!` would also need a handler for `wl_data_source`, which only
// outgoing drags and clipboard sources use. We never create one.
sctk::reexports::client::delegate_dispatch!(WinitState: [
    sctk::reexports::client::protocol::wl_data_device_manager::WlDataDeviceManager: sctk::globals::GlobalData
] => sctk::data_device_manager::DataDeviceManagerState);
sctk::reexports::client::delegate_dispatch!(WinitState: [
    sctk::reexports::client::protocol::wl_data_offer::WlDataOffer: sctk::data_device_manager::data_offer::DataOfferData
] => sctk::data_device_manager::DataDeviceManagerState);
sctk::reexports::client::delegate_dispatch!(WinitState: [
    sctk::reexports::client::protocol::wl_data_device::WlDataDevice: sctk::data_device_manager::data_device::DataDeviceData
] => sctk::data_device_manager::DataDeviceManagerState);

impl DataOfferHandler for WinitState {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        offer: &mut DragOffer,
        action: DndAction,
    ) {
        // Our copy of the offer is a snapshot, so keep what the compositor picked.
        if let Some((_, _, ours)) = self.current_drag_offer.as_mut().filter(|(_, _, o)| o == offer)
        {
            ours.selected_action = action;
        }
    }
}

impl DataDeviceHandler for WinitState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        data_device: &WlDataDevice,
        _: f64,
        _: f64,
        surface: &WlSurface,
    ) {
        let window_id = super::make_wid(surface);
        if !self.windows.get_mut().contains_key(&window_id) {
            return;
        }
        let Some((seat, offer)) = self.seats.iter().find_map(|(seat, state)| {
            let device = state.data_device.as_ref().filter(|d| d.inner() == data_device)?;
            Some((seat.clone(), device.data().drag_offer()?))
        }) else {
            return;
        };

        let Some(mime) = offer.with_mime_types(pick_file_mime) else {
            // Not files: leave it unaccepted so the compositor shows "no drop here".
            return;
        };
        offer.accept_mime_type(offer.serial, Some(mime));
        // Copy only: if the source also offers "move", it must never delete the original.
        offer.set_actions(DndAction::Copy, DndAction::Copy);
        self.current_drag_offer = Some((window_id, seat, offer));

        // The paths are only read on drop, so there is no path to report while hovering.
        self.events_sink.push_window_event(WindowEvent::HoveredFile(PathBuf::new()), window_id);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        if let Some((window_id, ..)) = self.current_drag_offer.take() {
            self.events_sink.push_window_event(WindowEvent::HoveredFileCancelled, window_id);
        }
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some((window_id, _, offer)) = self.current_drag_offer.take() else { return };
        let cancel = |state: &mut Self| {
            offer.destroy();
            state.events_sink.push_window_event(WindowEvent::HoveredFileCancelled, window_id);
        };

        // Version 3 offers must have a copy picked, or `finish` is a protocol error.
        if offer.inner().version() >= 3 && offer.selected_action.is_empty() {
            return cancel(self);
        }
        let Some(mime) = offer.with_mime_types(pick_file_mime) else {
            return cancel(self);
        };
        let Ok(pipe) = offer.receive(mime) else {
            return cancel(self);
        };

        // The source may be slow, so read off the event loop and wake it up when done.
        let sink = self.window_events_sink.clone();
        let awakener = self.dnd_awakener.clone();
        std::thread::spawn(move || {
            let paths = read_all(pipe).map(|body| parse_uri_list(&body)).unwrap_or_default();
            // The data is in: tell the source it may clean up.
            if !paths.is_empty() {
                offer.finish();
            }
            offer.destroy();

            {
                let mut sink = sink.lock().unwrap();
                if paths.is_empty() {
                    sink.push_window_event(WindowEvent::HoveredFileCancelled, window_id);
                }
                for path in paths {
                    sink.push_window_event(WindowEvent::DroppedFile(path), window_id);
                }
            }
            if let Some(awakener) = awakener {
                awakener.ping();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(body: &str) -> Vec<PathBuf> {
        parse_uri_list(body.as_bytes())
    }

    #[test]
    fn plain_and_crlf_lines() {
        assert_eq!(
            paths("file:///home/a/one.mp3\r\nfile:///home/a/two.flac\r\n"),
            [PathBuf::from("/home/a/one.mp3"), PathBuf::from("/home/a/two.flac")]
        );
        assert_eq!(paths("file:///a\nfile:///b"), [PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn percent_escapes_and_unicode() {
        assert_eq!(
            paths("file:///m/A%20B%23%25%C3%A9.mp3\r\n"),
            [PathBuf::from("/m/A B#%\u{e9}.mp3")]
        );
    }

    #[test]
    fn non_utf8_names_survive() {
        let got = paths("file:///m/%FF%FE.mp3");
        assert_eq!(got[0].as_os_str().as_encoded_bytes(), b"/m/\xFF\xFE.mp3");
    }

    #[test]
    fn localhost_is_local_other_hosts_are_not() {
        assert_eq!(paths("file://localhost/home/a.mp3"), [PathBuf::from("/home/a.mp3")]);
        assert_eq!(paths("FILE://LocalHost/home/a.mp3"), [PathBuf::from("/home/a.mp3")]);
        assert!(paths("file://nas/share/a.mp3").is_empty());
        assert!(paths("file://localhost").is_empty());
        assert!(paths("file://").is_empty());
    }

    #[test]
    fn other_schemes_comments_and_junk_are_skipped() {
        assert_eq!(
            paths("# a comment\r\nhttps://example.com/a.mp3\r\n\r\n/plain/path\r\nfile:///ok.mp3\r\n"),
            [PathBuf::from("/ok.mp3")]
        );
        assert!(paths("").is_empty());
        assert!(paths("fi").is_empty());
        assert!(paths("file:relative").is_empty());
        assert!(paths("file:///a%00b").is_empty());
    }

    #[test]
    fn invalid_utf8_body_is_ignored() {
        assert!(parse_uri_list(b"file:///a\xFF\n").is_empty());
    }

    #[test]
    fn gnome_copied_files_body() {
        assert_eq!(
            paths("copy\nfile:///home/a/one.mp3\nfile:///home/a/two%20x.mp3"),
            [PathBuf::from("/home/a/one.mp3"), PathBuf::from("/home/a/two x.mp3")]
        );
    }

    #[test]
    fn only_file_types_are_picked() {
        let offered = |m: &[&str]| m.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick_file_mime(&offered(&["text/plain", "x-special/gnome-copied-files", "text/uri-list"])),
            Some("text/uri-list".to_string())
        );
        assert_eq!(
            pick_file_mime(&offered(&["x-special/gnome-copied-files"])),
            Some("x-special/gnome-copied-files".to_string())
        );
        assert_eq!(pick_file_mime(&offered(&["text/plain", "image/png", "text/html"])), None);
        assert_eq!(pick_file_mime(&[]), None);
    }

    #[test]
    fn pipe_is_read_to_the_end_and_capped() {
        use std::io::Write;
        let (r, w) = rustix::pipe::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            let mut w = std::fs::File::from(w);
            w.write_all(b"file:///a\r\n").unwrap();
        });
        assert_eq!(read_all(ReadPipe::from(r)).as_deref(), Some(&b"file:///a\r\n"[..]));
        writer.join().unwrap();

        let (r, w) = rustix::pipe::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            let mut w = std::fs::File::from(w);
            let chunk = [b'x'; 65536];
            // The reader gives up and closes its end, which ends this with a broken pipe.
            while w.write_all(&chunk).is_ok() {}
        });
        assert_eq!(read_all(ReadPipe::from(r)), None);
        writer.join().unwrap();
    }
}
