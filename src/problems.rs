//! Failures explained for people, their history, and how they are announced.
//!
//! A session failure becomes one desktop notification and one entry in a
//! short history the panel shows on request. Neither carries technical
//! detail: that only exists in the opt-in debug log.

use crate::storage::{self, Directory};
use anyhow::Result;
use caster_core::Problem;
use std::{
    fmt,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

/// How many problems the history keeps.
const HISTORY_LIMIT: usize = 20;
const HISTORY_FILE: &str = "problems.json";

/// Why a session ended badly. Attach with `anyhow::Error::context` (or
/// return it as the error) at the place that knows the cause; anything
/// without one is reported as [`Failure::Unexpected`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The TV stopped the mirroring app (remote Back/Home, standby, another app).
    ReceiverEnded,
    /// The connection to the TV broke mid-cast.
    ConnectionLost,
    /// The TV could not be reached at all.
    ReceiverUnreachable,
    /// The TV accepted the connection but never started playing.
    ReceiverNeverStarted,
    /// The selected window was closed or the screen disconnected.
    SourceClosed,
    /// Application or system audio capture stopped.
    AudioFailed,
    /// Audio routing could not be put back after the cast.
    AudioNotRestored,
    Unexpected,
}

impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Self::ReceiverEnded => "receiver_ended",
            Self::ConnectionLost => "connection_lost",
            Self::ReceiverUnreachable => "receiver_unreachable",
            Self::ReceiverNeverStarted => "receiver_never_started",
            Self::SourceClosed => "source_closed",
            Self::AudioFailed => "audio_failed",
            Self::AudioNotRestored => "audio_not_restored",
            Self::Unexpected => "unexpected",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::ReceiverEnded => "The TV ended the cast",
            Self::ConnectionLost => "Lost the connection to the TV",
            Self::ReceiverUnreachable => "Couldn't reach the TV",
            Self::ReceiverNeverStarted => "The TV didn't start playing",
            Self::SourceClosed => "The window you were casting was closed",
            Self::AudioFailed => "Sound stopped working",
            Self::AudioNotRestored => "Your sound output may need resetting",
            Self::Unexpected => "Casting stopped unexpectedly",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::ReceiverEnded => {
                "It may have been turned off or switched to another app. Cast again to resume."
            }
            Self::ConnectionLost => {
                "Check that the TV is on and on the same network, then cast again."
            }
            Self::ReceiverUnreachable => {
                "Check that the TV is on and on the same network as this computer."
            }
            Self::ReceiverNeverStarted => "Try again. If it keeps happening, restart the TV.",
            Self::SourceClosed => "Choose another window and cast again.",
            Self::AudioFailed => "Cast again, or cast without sound.",
            Self::AudioNotRestored => {
                "If sound plays from the wrong device, pick it again in the sound settings."
            }
            Self::Unexpected => {
                "Cast again. If it keeps happening, turn on debug logging under Advanced settings."
            }
        }
    }

    /// The cause recorded in `error`, outermost first. `downcast_ref` sees
    /// both a `Failure` used as the error and one attached as context.
    pub fn of(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<Self>()
            .copied()
            .unwrap_or(Self::Unexpected)
    }

    pub fn problem(self) -> Problem {
        Problem {
            code: self.code().into(),
            title: self.title().into(),
            hint: self.hint().into(),
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.title())
    }
}

impl std::error::Error for Failure {}

/// Recent problems, newest first.
pub fn history() -> Result<Vec<Problem>> {
    let path = storage::directory(Directory::State)?.join(HISTORY_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    storage::read(&path)
}

pub fn clear() -> Result<()> {
    storage::write(
        &storage::directory(Directory::State)?.join(HISTORY_FILE),
        &Vec::<Problem>::new(),
    )
}

/// Remember a problem and tell the user about it once.
pub fn report(problem: &Problem) {
    // A broken history file must not stop the notification, nor the reverse.
    let _ = remember(problem);
    notify(problem);
}

fn remember(problem: &Problem) -> Result<()> {
    let mut problems = history().unwrap_or_default();
    problems.insert(0, problem.clone());
    problems.truncate(HISTORY_LIMIT);
    storage::write(
        &storage::directory(Directory::State)?.join(HISTORY_FILE),
        &problems,
    )
}

fn notify(problem: &Problem) {
    // Arguments are passed as data; notify-send never sees a shell.
    let _ = Command::new("notify-send")
        .args([
            "--app-name=Caster",
            "--icon=video-display",
            "--urgency=normal",
            &problem.title,
            &problem.hint,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn causes_survive_added_context() {
        let error = anyhow::Error::new(Failure::SourceClosed).context("while streaming");
        assert_eq!(Failure::of(&error), Failure::SourceClosed);
        let error = Err::<(), _>(anyhow::anyhow!("hyprctl exited"))
            .context(Failure::AudioFailed)
            .unwrap_err();
        assert_eq!(Failure::of(&error), Failure::AudioFailed);
    }

    #[test]
    fn unknown_errors_are_unexpected() {
        assert_eq!(
            Failure::of(&anyhow::anyhow!("exit status: 1")),
            Failure::Unexpected
        );
    }

    #[test]
    fn problems_speak_plainly() {
        for failure in [
            Failure::ReceiverEnded,
            Failure::ConnectionLost,
            Failure::ReceiverUnreachable,
            Failure::ReceiverNeverStarted,
            Failure::SourceClosed,
            Failure::AudioFailed,
            Failure::AudioNotRestored,
            Failure::Unexpected,
        ] {
            let problem = failure.problem();
            assert!(!problem.title.is_empty() && !problem.hint.is_empty());
            for jargon in ["exit status", "session.log", "process", "pipe", "stderr"] {
                assert!(!problem.title.contains(jargon) && !problem.hint.contains(jargon));
            }
        }
    }
}
