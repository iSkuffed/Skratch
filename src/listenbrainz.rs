//! Telling ListenBrainz what was played. Nothing is sent unless it is switched on and there is
//! a user token; the token only ever goes into the `Authorization` header.

use crate::model::Track;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::time::Duration;

/// The real server, for `submit`.
pub const SERVER: &str = "https://api.listenbrainz.org";

/// Sends one listen of `track`. `started` is when the song began, in seconds since the Unix
/// epoch, for a finished listen (half of it or four minutes heard, as a play is counted);
/// `None` says it is playing now.
///
/// Returns `false` when it is off, there is no token, the track has no artist or title
/// (ListenBrainz requires both; nothing is sent then), or the server refuses this listen. Blocks, so call it from its own thread.
pub fn submit(
    server: &str,
    enabled: bool,
    token: &str,
    track: &Track,
    started: Option<i64>,
) -> Result<bool> {
    let token = token.trim();
    if !enabled || token.is_empty() || track.artist.is_empty() || track.title.is_empty() {
        return Ok(false);
    }
    let body = serde_json::to_vec(&body(track, started))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("Skratch/", env!("CARGO_PKG_VERSION")))
        .https_only(server.starts_with("https://"))
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    match agent
        .post(format!("{server}/1/submit-listens"))
        .header("Authorization", format!("Token {token}"))
        .header("Content-Type", "application/json")
        .send(&body[..])
    {
        Ok(_) => Ok(true),
        // this listen will never be taken, so sending it again would only hold up the others
        Err(ureq::Error::StatusCode(400)) => Ok(false),
        Err(ureq::Error::StatusCode(401)) => Err(anyhow!("ListenBrainz did not accept the token")),
        Err(error) => Err(anyhow!("ListenBrainz: {error}")),
    }
}

fn body(track: &Track, started: Option<i64>) -> Value {
    let mut info = json!({
        "media_player": "Skratch",
        "submission_client": "Skratch",
        "submission_client_version": env!("CARGO_PKG_VERSION"),
    });
    if track.duration > 0.0 {
        info["duration_ms"] = json!((track.duration * 1000.0) as u64);
    }
    if let Some(number) = track.track_number {
        info["tracknumber"] = json!(number);
    }
    let mut metadata = json!({
        "artist_name": track.artist,
        "track_name": track.title,
        "additional_info": info,
    });
    if !track.album.is_empty() {
        metadata["release_name"] = json!(track.album);
    }
    let mut listen = json!({ "track_metadata": metadata });
    if let Some(at) = started {
        listen["listened_at"] = json!(at);
    }
    let kind = if started.is_some() {
        "single"
    } else {
        "playing_now"
    };
    json!({ "listen_type": kind, "payload": [listen] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Answers one request with `status` and hands back its head and body.
    fn fake_server(status: &'static str) -> (String, std::thread::JoinHandle<(String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut head).unwrap(), 0);
            }
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    (name.eq_ignore_ascii_case("content-length")).then(|| value.trim().parse())
                })
                .unwrap()
                .unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            (head, serde_json::from_slice(&body).unwrap())
        });
        (server, thread)
    }

    fn track() -> Track {
        Track {
            title: "Night Drive".into(),
            artist: "The Lamps".into(),
            duration: 90.5,
            ..Track::default()
        }
    }

    #[test]
    fn a_listen_carries_the_token_and_the_song() {
        let (server, thread) = fake_server("200 OK");
        assert!(submit(&server, true, " secret ", &track(), Some(1_700_000_000)).unwrap());
        let (head, body) = thread.join().unwrap();
        assert!(head.starts_with("POST /1/submit-listens "));
        assert!(
            head.to_lowercase()
                .contains("authorization: token secret\r\n")
        );
        assert_eq!(body["listen_type"], "single");
        let listen = &body["payload"][0];
        assert_eq!(listen["listened_at"], 1_700_000_000);
        assert_eq!(listen["track_metadata"]["artist_name"], "The Lamps");
        assert_eq!(listen["track_metadata"]["track_name"], "Night Drive");
        assert_eq!(
            listen["track_metadata"]["additional_info"]["duration_ms"],
            90500
        );
        assert!(listen["track_metadata"].get("release_name").is_none());

        let now = super::body(&track(), None);
        assert_eq!(now["listen_type"], "playing_now");
        assert!(now["payload"][0].get("listened_at").is_none());
    }

    #[test]
    fn a_refused_token_is_reported_without_it() {
        let (server, thread) = fake_server("401 Unauthorized");
        let error = submit(&server, true, "secret", &track(), None).unwrap_err();
        thread.join().unwrap();
        let text = format!("{error:?}");
        assert!(text.contains("token") && !text.contains("secret"), "{text}");
    }

    #[test]
    fn nothing_is_sent_when_off_or_without_a_token() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        assert!(!submit(&server, false, "secret", &track(), None).unwrap());
        assert!(!submit(&server, true, "  ", &track(), None).unwrap());
        assert!(!submit(&server, true, "secret", &Track::default(), None).unwrap());
        assert!(listener.accept().is_err(), "something connected");
    }
}
