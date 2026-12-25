//! Telling ListenBrainz what is played, from a thread of its own so a slow server never holds
//! up the window. Listens that could not be sent wait in memory and go out with the next one.
use super::{Skratch, listen::now_secs};
use skratch::{listenbrainz, model::Track};
use std::{
    sync::{Arc, mpsc},
    thread,
};

/// Unsent listens kept while ListenBrainz is out of reach; the oldest go first past this.
/// ponytail: a long outage loses the oldest listens, a file on disk would keep them.
const KEPT: usize = 500;

struct Job {
    token: String,
    track: Track,
    /// When the song began, for a finished listen; `None` says it is playing now.
    started: Option<i64>,
}

/// The sending thread and what it says back.
pub struct Scrobbler {
    jobs: mpsc::Sender<Job>,
    /// One text per failure streak: the thread is quiet again until something goes through.
    failures: mpsc::Receiver<String>,
}

impl Scrobbler {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_server(listenbrainz::SERVER.to_owned(), wake)
    }

    fn with_server(server: String, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (jobs, jobs_rx) = mpsc::channel::<Job>();
        let (failed_tx, failures) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("listenbrainz".into())
            .spawn(move || {
                let mut unsent: Vec<(Track, i64)> = Vec::new();
                let mut failing = false;
                for job in jobs_rx {
                    let mut up = true;
                    if let Some(at) = job.started {
                        unsent.push((job.track.clone(), at));
                        if unsent.len() > KEPT {
                            unsent.remove(0);
                        }
                    }
                    let mut error = None;
                    // the waiting listens first, oldest first; the first failure stops the lot
                    while let Some((track, at)) = unsent.first() {
                        match listenbrainz::submit(&server, true, &job.token, track, Some(*at)) {
                            Ok(_) => {
                                unsent.remove(0);
                            }
                            Err(e) => {
                                error = Some(e);
                                up = false;
                                break;
                            }
                        }
                    }
                    if up
                        && job.started.is_none()
                        && let Err(e) = listenbrainz::submit(&server, true, &job.token, &job.track, None)
                    {
                        error = Some(e);
                    }
                    match error {
                        None => failing = false,
                        Some(e) if !failing => {
                            failing = true;
                            let _ = failed_tx.send(format!(
                                "{e:#}. Listens that did not go through are kept and sent with the next song."
                            ));
                            wake();
                        }
                        Some(_) => {}
                    }
                }
            });
        Self { jobs, failures }
    }
}

impl Skratch {
    fn scrobble(&mut self, track: &Track, started: Option<i64>) {
        // a temporary track is not in the library; nothing about it leaves the machine
        if !self.state.listenbrainz
            || track.id <= 0
            || self.state.listenbrainz_token.trim().is_empty()
        {
            return;
        }
        let _ = self.listen.scrobble.jobs.send(Job {
            token: self.state.listenbrainz_token.clone(),
            track: track.clone(),
            started,
        });
    }

    /// A song has just started: ListenBrainz shows it as playing now.
    pub(super) fn song_started(&mut self) {
        if let Some(track) = self.current().cloned() {
            self.scrobble(&track, None);
        }
    }

    /// The song counted as played, `heard` seconds ago it began.
    pub(super) fn song_counted(&mut self, track: &Track, heard: f64) {
        self.scrobble(track, Some(now_secs() - heard as i64));
    }

    /// Shows what the sending thread reports; run every frame.
    pub(super) fn poll_scrobble(&mut self) {
        while let Ok(text) = self.listen.scrobble.failures.try_recv() {
            self.message(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        time::Duration,
    };

    /// Answers each request with the next of `statuses`, giving back every body received.
    fn server(statuses: Vec<&'static str>) -> (String, mpsc::Receiver<serde_json::Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for status in statuses {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap() == 0 {
                        return;
                    }
                }
                let length = head
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                tx.send(serde_json::from_slice(&body).unwrap()).unwrap();
            }
        });
        (address, rx)
    }

    fn job(title: &str, started: Option<i64>) -> Job {
        Job {
            token: "secret".into(),
            track: Track {
                title: title.into(),
                artist: "The Lamps".into(),
                ..Track::default()
            },
            started,
        }
    }

    #[test]
    fn a_failed_listen_waits_and_goes_out_with_the_next_one_after_one_message() {
        let (address, bodies) = server(vec!["500 Internal Server Error", "200 OK", "200 OK"]);
        let scrobbler = Scrobbler::with_server(address, Arc::new(|| {}));
        // fails: one message, the listen is kept
        scrobbler.jobs.send(job("First", Some(100))).unwrap();
        let said = scrobbler
            .failures
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(!said.contains("secret"), "{said}");
        assert_eq!(
            bodies.recv_timeout(Duration::from_secs(10)).unwrap()["payload"][0]["track_metadata"]["track_name"],
            "First"
        );
        // the next one takes the kept one along, oldest first, and no second message comes
        scrobbler.jobs.send(job("Second", Some(200))).unwrap();
        let names: Vec<_> = (0..2)
            .map(|_| bodies.recv_timeout(Duration::from_secs(10)).unwrap()["payload"][0]["track_metadata"]["track_name"].clone())
            .collect();
        assert_eq!(names, ["First", "Second"]);
        assert!(
            scrobbler
                .failures
                .recv_timeout(Duration::from_millis(300))
                .is_err()
        );
    }
}
