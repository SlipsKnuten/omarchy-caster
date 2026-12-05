//! Supervised process graph; bounded stop, source lifetime checks and audio restoration.
use crate::{
    audio::{self, Mode},
    capture, config, debug_log, discovery, display,
    problems::Failure,
    storage, transport,
};
use anyhow::{Context, Result};
pub use caster_core::{Request, Status};
use caster_core::{
    SessionState,
    adapters::{AudioBackend, TransportBackend},
};
use serde::Deserialize;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn signal_stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

fn save(status: &Status) -> Result<()> {
    storage::write(
        &storage::directory(storage::Directory::Runtime)?.join("status.json"),
        status,
    )
}
pub fn validate_audio(request: &Request) -> Result<()> {
    use capture::Kind;
    let backend = audio::PulseAudioAdapter;
    anyhow::ensure!(
        !(request.audio == Mode::Application && request.source.kind != Kind::Window),
        "Application audio requires a selected window"
    );
    anyhow::ensure!(
        !(request.audio == Mode::System && request.source.kind == Kind::Window),
        "Window mode never captures system audio"
    );
    anyhow::ensure!(
        backend.supports(&request.source, request.audio),
        "Selected audio mode is not supported for this source"
    );
    Ok(())
}

/// What a supervised child does, so its exit can be explained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Audio,
    Video,
    Sender,
}

struct Processes(Vec<(Role, Child)>);
impl Processes {
    fn stop(&mut self) {
        for (_, child) in &mut self.0 {
            if matches!(child.try_wait(), Ok(None)) {
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGTERM);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for (_, child) in &mut self.0 {
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}
impl Drop for Processes {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn worker() -> Result<()> {
    STOP.store(false, Ordering::Relaxed);
    unsafe {
        libc::signal(
            libc::SIGTERM,
            signal_stop as *const () as libc::sighandler_t,
        );
        libc::signal(libc::SIGINT, signal_stop as *const () as libc::sighandler_t);
    }
    let spec: Request = match storage::directory(storage::Directory::Runtime)
        .and_then(|dir| storage::read(&dir.join("request.json")))
    {
        Ok(spec) => spec,
        Err(error) => return Err(fail_before_session(error)),
    };
    let state = Arc::new(Mutex::new(Status {
        state: SessionState::Connecting,
        detail: "Starting native Cast".into(),
        device: spec.receiver.name.clone(),
        source: spec.source.label.clone(),
        source_id: spec.source.id.clone(),
        device_id: spec.receiver.id.clone(),
        source_kind: Some(spec.source.kind),
        ..Status::default()
    }));
    save(&state.lock().unwrap())?;
    // A log that cannot be opened must not stop the cast; it is only for bugs.
    let log = debug_log::open().unwrap_or(None);
    let result = run(&spec, state.clone(), log.as_ref());
    let restoration = audio::recover()
        .and(display::recover())
        .context(Failure::AudioNotRestored);
    let mut status = state.lock().unwrap();
    let outcome = match (result, restoration) {
        // The cast's own failure explains more than the cleanup's.
        (Err(error), _) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    };
    match outcome {
        Ok(()) => {
            status.state = SessionState::Idle;
            status.detail = "Stopped".into();
            status.problem = None;
            save(&status)?;
            Ok(())
        }
        Err(error) => {
            debug_log::note(log.as_ref(), format_args!("session failed: {error:#}"));
            let problem = Failure::of(&error).problem();
            status.state = SessionState::Error;
            status.detail = problem.title.clone();
            status.problem = Some(problem.clone());
            save(&status)?;
            crate::problems::report(&problem);
            Err(error)
        }
    }
}

/// Report a failure that happened before any session state existed, so it
/// is never silent: the worker prints nothing.
fn fail_before_session(error: anyhow::Error) -> anyhow::Error {
    let log = debug_log::open().unwrap_or(None);
    debug_log::note(
        log.as_ref(),
        format_args!("worker failed to start: {error:#}"),
    );
    let problem = Failure::of(&error).problem();
    let _ = save(&Status {
        state: SessionState::Error,
        detail: problem.title.clone(),
        problem: Some(problem.clone()),
        ..Status::default()
    });
    crate::problems::report(&problem);
    error
}

/// Fail as `SourceClosed` only when the source is really gone; a failure to
/// ask Hyprland is something else and stays unexplained.
fn check_source(source: &capture::Source) -> Result<()> {
    if capture::present(source)? {
        Ok(())
    } else {
        Err(anyhow::anyhow!("source no longer listed").context(Failure::SourceClosed))
    }
}

/// Where a child's output goes: the debug log when it is on, otherwise nowhere.
fn output(log: Option<&File>) -> Result<Stdio> {
    Ok(match log {
        Some(file) => Stdio::from(file.try_clone()?),
        None => Stdio::null(),
    })
}

fn run(spec: &Request, state: Arc<Mutex<Status>>, log: Option<&File>) -> Result<()> {
    validate_audio(spec)?;
    audio::recover()?;
    display::recover()?;
    check_source(&spec.source)?;
    // Before anything is captured: the address the user picked may be stale.
    let receiver = discovery::confirm(&spec.receiver).context(Failure::ReceiverUnreachable)?;
    if spec.source.kind == capture::Kind::Screen {
        display::engage(&spec.source.name)?;
    }
    let bins = config::binaries()?;
    let (profile, quality) =
        caster_core::receiver_profiles::resolve_quality(&receiver, spec.quality, spec.bitrate);
    transport::OpenScreenTransport
        .validate_quality(quality)
        .map_err(|error| anyhow::anyhow!(error.message))?;
    {
        let mut status = state.lock().unwrap();
        status.resolved_quality = format!(
            "{}×{} · {} fps · {} Mbps · {}",
            quality.width,
            quality.height,
            quality.fps,
            quality.bitrate / 1_000_000,
            profile.id
        );
        save(&status)?;
    }
    let mut routing = match spec.audio {
        Mode::Off => None,
        mode => Some(
            audio::AppAudio::new(spec.source.clone(), mode == Mode::System)
                .context(Failure::AudioFailed)?,
        ),
    };
    let monitor = routing.as_ref().map(audio::AppAudio::monitor);
    let mut children = Processes(Vec::new());
    let mut audio_pipe = None;
    if let Some(monitor) = monitor {
        let mut child = audio::command(&monitor)?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(output(log)?)
            .spawn()
            .context("Starting audio capture")
            .context(Failure::AudioFailed)?;
        audio_pipe = child.stdout.take();
        children.0.push((Role::Audio, child));
    }
    let audio_fd = audio_pipe.as_ref().map(AsRawFd::as_raw_fd);
    let mut video = capture::command(&spec.source, quality)?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(output(log)?)
        .spawn()
        .context("Starting video capture")?;
    let video_pipe = video.stdout.take().context("No video pipe")?;
    children.0.push((Role::Video, video));
    let (event_read, event_write) =
        UnixStream::pair().context("Creating transport event channel")?;
    let event_fd = event_write.as_raw_fd();
    let mut command = transport::command(&bins.sender, &receiver, quality, audio_fd, event_fd)?;
    // Only the sender inherits these pipes; no global CLOEXEC changes.
    unsafe {
        command.pre_exec(move || {
            for descriptor in [audio_fd, Some(event_fd)].into_iter().flatten() {
                if libc::fcntl(descriptor, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let sender = command
        .stdin(video_pipe)
        .stdout(output(log)?)
        .stderr(output(log)?)
        .spawn()
        .context("Starting Open Screen sender")?;
    children.0.push((Role::Sender, sender));
    drop(audio_pipe);
    drop(event_write);
    let observed = state.clone();
    let events = thread::spawn(move || observe_events(event_read, observed));
    let started = Instant::now();
    let loop_result = (|| -> Result<()> {
        while !STOP.load(Ordering::Relaxed) {
            for (role, child) in &mut children.0 {
                if let Some(exit) = child.try_wait()? {
                    let failure = match role {
                        Role::Audio => Failure::AudioFailed,
                        // A window closing can kill the capture helper before
                        // the next lifetime check notices.
                        Role::Video if matches!(capture::present(&spec.source), Ok(false)) => {
                            Failure::SourceClosed
                        }
                        Role::Video | Role::Sender => Failure::Unexpected,
                    };
                    return Err(
                        anyhow::anyhow!("{role:?} process stopped ({exit})").context(failure)
                    );
                }
            }
            check_source(&spec.source)?;
            if let Some(routing) = routing.as_mut() {
                let mut status = state.lock().unwrap();
                status.audio_detail = routing.update().context(Failure::AudioFailed)?;
                save(&status)?;
            }
            if started.elapsed() >= Duration::from_secs(30)
                && state.lock().unwrap().state != SessionState::Streaming
            {
                return Err(anyhow::anyhow!("no health event within 30 seconds")
                    .context(Failure::ReceiverNeverStarted));
            }
            thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    })();
    children.stop();
    let ended_by = events
        .join()
        .map_err(|_| anyhow::anyhow!("Transport event reader panicked"))?;
    match (loop_result, ended_by) {
        // Stopped on request: whatever the receiver said while closing is moot.
        (Ok(()), Ok(_)) => Ok(()),
        // The receiver's side ended first; the other exits followed from it.
        (Err(error), Ok(Some(failure))) => {
            debug_log::note(log, format_args!("after transport end: {error:#}"));
            Err(anyhow::Error::new(failure))
        }
        (Err(error), _) | (Ok(()), Err(error)) => Err(error),
    }
}

#[derive(Debug, Deserialize)]
struct EventEnvelope {
    api: u32,
    #[serde(flatten)]
    event: TransportEvent,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum TransportEvent {
    Connecting,
    Negotiating,
    Negotiated {
        max_width: u32,
        max_height: u32,
        max_fps: f64,
        max_bitrate: u32,
        supports_scaling: bool,
    },
    Health {
        /// Null when the receiver does not report playout (e.g. Google TV).
        video_latency_ms: Option<f64>,
        audio_latency_ms: Option<f64>,
        video_fps: f64,
    },
    Fatal {
        code: String,
    },
}

fn apply_event(status: &mut Status, envelope: EventEnvelope) -> Result<Option<Failure>> {
    anyhow::ensure!(envelope.api == 1, "Unsupported transport event API");
    match envelope.event {
        TransportEvent::Connecting => {
            anyhow::ensure!(
                status.state.can_transition_to(SessionState::Connecting),
                "Invalid transition to connecting"
            );
            status.state = SessionState::Connecting;
            status.detail = "Connecting to receiver".into();
        }
        TransportEvent::Negotiating => {
            anyhow::ensure!(
                status.state.can_transition_to(SessionState::Negotiating),
                "Invalid transition to negotiating"
            );
            status.state = SessionState::Negotiating;
            status.detail = "Negotiating Cast capabilities".into();
        }
        TransportEvent::Negotiated {
            max_width,
            max_height,
            max_fps,
            max_bitrate,
            supports_scaling,
        } => {
            status.detail = format!(
                "Receiver supports up to {max_width}×{max_height} at {max_fps:.0} fps, {} Mbps{}",
                max_bitrate / 1_000_000,
                if supports_scaling {
                    " with scaling"
                } else {
                    ""
                }
            );
        }
        TransportEvent::Health {
            video_latency_ms,
            audio_latency_ms,
            video_fps,
        } => {
            let valid_latency =
                |latency: Option<f64>| latency.is_none_or(|ms| ms.is_finite() && ms >= 0.0);
            anyhow::ensure!(
                valid_latency(video_latency_ms)
                    && valid_latency(audio_latency_ms)
                    && video_fps.is_finite()
                    && video_fps > 0.0,
                "Invalid transport health event"
            );
            anyhow::ensure!(
                status.state.can_transition_to(SessionState::Streaming),
                "Invalid transition to streaming"
            );
            status.state = SessionState::Streaming;
            status.detail = format!("{} · Native Cast", status.resolved_quality);
            status.scheduled_playout = match (video_latency_ms, audio_latency_ms) {
                (Some(video), Some(audio)) => {
                    format!("video {video:.0} ms · audio {audio:.0} ms · {video_fps:.1} fps")
                }
                (Some(video), None) => format!("video {video:.0} ms · {video_fps:.1} fps"),
                (None, _) => format!("{video_fps:.1} fps"),
            };
        }
        // The worker decides the final state once every process has stopped;
        // the sender only says why its side ended.
        TransportEvent::Fatal { code } => return Ok(Some(transport_failure(&code))),
    }
    Ok(None)
}

fn transport_failure(code: &str) -> Failure {
    match code {
        "receiver_stopped" => Failure::ReceiverEnded,
        "connection_closed" | "socket" => Failure::ConnectionLost,
        "socket_factory" => Failure::ReceiverUnreachable,
        _ => Failure::Unexpected,
    }
}

/// Apply transport events until the sender closes the channel, and return
/// the first reason it gave for ending, if any.
fn observe_events(stream: UnixStream, state: Arc<Mutex<Status>>) -> Result<Option<Failure>> {
    let mut ended_by = None;
    for line in BufReader::new(stream).lines() {
        let envelope: EventEnvelope = serde_json::from_str(&line?)?;
        let mut status = state.lock().unwrap();
        if let Some(failure) = apply_event(&mut status, envelope)? {
            ended_by.get_or_insert(failure);
        }
        save(&status)?;
    }
    Ok(ended_by)
}

#[cfg(test)]
mod tests {
    use super::*;
    use caster_core::{Receiver, Source};
    #[test]
    fn structured_events_drive_typed_states() {
        let mut status = Status {
            state: SessionState::Connecting,
            resolved_quality: "1080p30".into(),
            ..Status::default()
        };
        let negotiating: EventEnvelope =
            serde_json::from_str(r#"{"api":1,"event":"negotiating"}"#).unwrap();
        apply_event(&mut status, negotiating).unwrap();
        assert_eq!(status.state, SessionState::Negotiating);
        let health: EventEnvelope = serde_json::from_str(
            r#"{"api":1,"event":"health","video_latency_ms":410.0,"audio_latency_ms":390.0,"video_fps":29.9}"#,
        )
        .unwrap();
        apply_event(&mut status, health).unwrap();
        assert_eq!(status.state, SessionState::Streaming);
        assert!(status.scheduled_playout.contains("410 ms"));
    }

    #[test]
    fn health_without_receiver_latency_still_streams() {
        let mut status = Status {
            state: SessionState::Negotiating,
            ..Status::default()
        };
        let event: EventEnvelope = serde_json::from_str(
            r#"{"api":1,"event":"health","video_latency_ms":null,"audio_latency_ms":null,"video_fps":29.9}"#,
        )
        .unwrap();
        apply_event(&mut status, event).unwrap();
        assert_eq!(status.state, SessionState::Streaming);
        assert_eq!(status.scheduled_playout, "29.9 fps");
    }

    #[test]
    fn receiver_endings_are_explained() {
        let mut status = Status {
            state: SessionState::Streaming,
            ..Status::default()
        };
        let event: EventEnvelope =
            serde_json::from_str(r#"{"api":1,"event":"fatal","code":"receiver_stopped"}"#).unwrap();
        assert_eq!(
            apply_event(&mut status, event).unwrap(),
            Some(Failure::ReceiverEnded)
        );
        // The worker, not the event, ends the session.
        assert_eq!(status.state, SessionState::Streaming);
        assert_eq!(
            transport_failure("socket_factory"),
            Failure::ReceiverUnreachable
        );
        assert_eq!(
            transport_failure("connection_closed"),
            Failure::ConnectionLost
        );
        assert_eq!(transport_failure("negotiation"), Failure::Unexpected);
    }

    #[test]
    fn invalid_health_events_are_rejected() {
        let mut status = Status {
            state: SessionState::Negotiating,
            ..Status::default()
        };
        let event: EventEnvelope = serde_json::from_str(
            r#"{"api":1,"event":"health","video_latency_ms":-1.0,"audio_latency_ms":null,"video_fps":0.0}"#,
        )
        .unwrap();
        assert!(apply_event(&mut status, event).is_err());
        assert_ne!(status.state, SessionState::Streaming);
    }
    fn request(kind: capture::Kind, audio: Mode) -> Request {
        Request {
            receiver: Receiver {
                id: "id".into(),
                name: "TV".into(),
                host: "127.0.0.1".into(),
                port: 8009,
                model: String::new(),
            },
            source: Source {
                id: "id".into(),
                kind,
                name: "source".into(),
                label: "source".into(),
                pid: 1,
                identity: "1:2".into(),
                app: "app".into(),
                workspace: String::new(),
            },
            audio,
            quality: caster_core::QualityPreset::Auto,
            bitrate: caster_core::BitrateChoice::Auto,
        }
    }
    #[test]
    fn never_substitutes_system_audio_for_window_audio() {
        assert!(validate_audio(&request(capture::Kind::Window, Mode::System)).is_err());
        assert!(validate_audio(&request(capture::Kind::Window, Mode::Application)).is_ok());
        assert!(validate_audio(&request(capture::Kind::Window, Mode::Off)).is_ok());
    }
    #[test]
    fn monitor_requires_explicit_system_audio() {
        assert!(validate_audio(&request(capture::Kind::Screen, Mode::Application)).is_err());
        assert!(validate_audio(&request(capture::Kind::Screen, Mode::System)).is_ok());
    }
}
