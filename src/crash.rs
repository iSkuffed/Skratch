//! Crash reports: a panic anywhere in Skratch, or a window that cannot open, is written to a
//! text file in `logs/` under the data folder. On Windows there is no terminal to read, so these
//! files are the only record. Settings > About counts them and opens the folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The most reports kept; the oldest go first.
const KEEP: usize = 20;

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// Writes every panic to a report, after the usual message on stderr.
pub fn install(data_dir: &Path) {
    let logs = dir(data_dir);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let thread = std::thread::current();
        let text = format!(
            "{}\nthread: {}\n{info}\n\nbacktrace:\n{}",
            header(),
            thread.name().unwrap_or("unnamed"),
            std::backtrace::Backtrace::force_capture()
        );
        let _ = write(&logs, "crash", &text);
    }));
}

/// Saves an error that ended Skratch without a panic, such as no usable graphics driver.
pub fn record_error(data_dir: &Path, error: &anyhow::Error) {
    let _ = write(&dir(data_dir), "error", &format!("{}\n{error:#}", header()));
}

/// How many reports there are.
pub fn count(data_dir: &Path) -> usize {
    reports(&dir(data_dir)).len()
}

fn header() -> String {
    format!(
        "Skratch {} on {} {}\nseconds since 1970: {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        now()
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn reports(logs: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(logs)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .collect();
    found.sort(); // names start with the time, so oldest first
    found
}

fn write(logs: &Path, kind: &str, text: &str) -> std::io::Result<PathBuf> {
    fs::create_dir_all(logs)?;
    let path = logs.join(format!("{}-{kind}.txt", now()));
    fs::write(&path, text)?;
    let all = reports(logs);
    for old in &all[..all.len().saturating_sub(KEEP)] {
        let _ = fs::remove_file(old);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_written_counted_and_capped() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(count(data.path()), 0);
        record_error(data.path(), &anyhow::anyhow!("no graphics"));
        assert_eq!(count(data.path()), 1);
        let report = fs::read_to_string(&reports(&dir(data.path()))[0]).unwrap();
        assert!(report.contains("no graphics") && report.contains(env!("CARGO_PKG_VERSION")));
        for i in 0..KEEP + 5 {
            fs::write(dir(data.path()).join(format!("0{i:03}-crash.txt")), "old").unwrap();
        }
        write(&dir(data.path()), "crash", "new").unwrap();
        assert_eq!(count(data.path()), KEEP);
    }
}
