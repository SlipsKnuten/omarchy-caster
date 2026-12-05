//! Opt-in technical logs of recent casts, for bug reports.
//!
//! Off by default: unless the user turns on debug logging, helper and sender
//! output is discarded and nothing is written to disk. When on, each cast gets
//! its own file under `$XDG_STATE_HOME/caster/logs/` and only the newest
//! [`KEEP`] are kept.

use crate::{
    config,
    storage::{self, Directory},
};
use anyhow::Result;
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// How many cast logs are kept.
pub const KEEP: usize = 5;
const PREFIX: &str = "cast-";
const SUFFIX: &str = ".log";

pub fn directory() -> Result<PathBuf> {
    Ok(storage::directory(Directory::State)?.join("logs"))
}

/// A log for this cast, or `None` when debug logging is off.
pub fn open() -> Result<Option<File>> {
    if !config::load()?.settings.debug_logging {
        return Ok(None);
    }
    let dir = directory()?;
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    // Zero-padded so names sort in time order.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join(format!("{PREFIX}{seconds:012}{SUFFIX}")))?;
    prune(&dir, KEEP);
    Ok(Some(file))
}

/// Append a line to the log, if there is one.
pub fn note(log: Option<&File>, message: impl std::fmt::Display) {
    if let Some(mut file) = log {
        let _ = writeln!(file, "caster: {message}");
    }
}

fn prune(dir: &Path, keep: usize) {
    let Ok(listing) = fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<PathBuf> = listing
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PREFIX) && name.ends_with(SUFFIX))
        })
        .collect();
    logs.sort();
    let excess = logs.len().saturating_sub(keep);
    for old in &logs[..excess] {
        let _ = fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_newest_logs_and_nothing_else_is_touched() {
        let dir = std::env::temp_dir().join(format!("caster-logs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for seconds in 1..=8_u64 {
            fs::write(dir.join(format!("{PREFIX}{seconds:012}{SUFFIX}")), "").unwrap();
        }
        fs::write(dir.join("notes.txt"), "").unwrap();
        prune(&dir, 5);
        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names.len(), 6);
        assert_eq!(names[0], format!("{PREFIX}{:012}{SUFFIX}", 4));
        assert!(names.contains(&"notes.txt".to_owned()));
    }
}
