//! Rust Hyprland capture adapter.

mod clock;
pub mod desktop_entry;
pub mod media;
mod protocol;
pub mod window;

use anyhow::{Context, Result};
use caster_core::{Capabilities, Quality, Source, adapters::CaptureBackend};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

pub struct HyprlandCapture;

/// How long Hyprland may keep refusing frames before the window is treated as
/// gone. Resizes (fullscreen, tiling changes) refuse a frame or two; a closed
/// window or revoked share refuses every request.
const MAX_FAILED_CAPTURE: Duration = Duration::from_secs(2);
/// Delay before re-requesting a refused frame, so a closed window is not
/// polled in a tight loop.
const FAILED_CAPTURE_RETRY: Duration = Duration::from_millis(15);

impl CaptureBackend for HyprlandCapture {
    fn id(&self) -> &'static str {
        "hyprland"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            capture: vec!["window".into(), "screen".into()],
            ..Capabilities::default()
        }
    }

    fn sources(&self) -> caster_core::adapters::AdapterResult<Vec<Source>> {
        enumerate_sources().map_err(|error| {
            caster_core::adapters::AdapterError::new("capture.discovery", format!("{error:#}"))
        })
    }

    fn validate(&self, source: &Source) -> caster_core::adapters::AdapterResult<()> {
        validate_source(source).map_err(|error| {
            caster_core::adapters::AdapterError::new("capture.source_changed", format!("{error:#}"))
        })
    }
}

pub fn json_command(program: &str, args: &[&str]) -> Result<serde_json::Value> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("Cannot run {program}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{program}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub fn process_identity(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    Some(format!("{}:{}", pid, fields.split_whitespace().nth(19)?))
}

/// List capturable sources with display names for the picker.
pub fn enumerate_sources() -> Result<Vec<Source>> {
    let mut sources = list_sources(Some(&desktop_entry::DesktopIndex::load()))?;
    number_duplicate_labels(&mut sources);
    Ok(sources)
}

/// List sources. Without `apps`, labels are raw classes: validation runs every
/// half second and only compares identities, so it skips desktop entries.
fn list_sources(apps: Option<&desktop_entry::DesktopIndex>) -> Result<Vec<Source>> {
    use caster_core::SourceKind;

    let monitors = json_command("hyprctl", &["monitors", "-j"])?;
    let windows = json_command("hyprctl", &["clients", "-j"])?;
    let mut screens = Vec::new();
    for row in monitors.as_array().context("Malformed monitor list")? {
        let name = row["name"]
            .as_str()
            .context("Monitor has no name")?
            .to_owned();
        screens.push((
            row["id"].as_i64().unwrap_or(i64::MAX),
            Source {
                id: format!("screen:{name}"),
                kind: SourceKind::Screen,
                label: screen_label(&name, row["model"].as_str().unwrap_or("")),
                name,
                pid: 0,
                identity: String::new(),
                app: String::new(),
                workspace: String::new(),
            },
        ));
    }
    // Hyprland's monitor order, so "Screen 2" in the panel is stable.
    screens.sort_by_key(|(id, _)| *id);
    let mut result: Vec<Source> = screens.into_iter().map(|(_, source)| source).collect();
    let mut window_rows = Vec::new();
    for row in windows.as_array().context("Malformed window list")? {
        if row["mapped"].as_bool() == Some(false) {
            continue;
        }
        let Some(pid) = row["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) else {
            continue;
        };
        let Some(identity) = process_identity(pid) else {
            continue;
        };
        let name = row["address"]
            .as_str()
            .context("Window has no address")?
            .to_owned();
        let app = row["class"].as_str().unwrap_or("Unknown").to_owned();
        let label = apps.map_or_else(|| app.clone(), |apps| apps.name_for(&app));
        let workspace_id = row["workspace"]["id"].as_i64().unwrap_or(i64::MAX);
        // Window titles are deliberately not part of the label: they can
        // carry private page or document names and must stay out of status
        // files and logs.
        window_rows.push((
            workspace_order(workspace_id),
            Source {
                id: format!("window:{name}"),
                kind: SourceKind::Window,
                label,
                name,
                pid,
                identity,
                app,
                workspace: row["workspace"]["name"].as_str().unwrap_or("").to_owned(),
            },
        ));
    }
    window_rows.sort_by(|(a_order, a), (b_order, b)| {
        a_order
            .cmp(b_order)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    result.extend(window_rows.into_iter().map(|(_, source)| source));
    Ok(result)
}

/// Built-in panels (eDP, LVDS, DSI connectors).
fn is_builtin_display(connector: &str) -> bool {
    ["eDP", "LVDS", "DSI"]
        .iter()
        .any(|prefix| connector.starts_with(prefix))
}

/// What a person calls a screen: "Laptop screen", the monitor's model, or
/// "External screen". Connector names (eDP-1) and hex panel codes (0x41A0)
/// are identifiers, not names.
fn screen_label(connector: &str, model: &str) -> String {
    if is_builtin_display(connector) {
        return "Laptop screen".into();
    }
    let model: String = model
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    let is_code = model
        .strip_prefix("0x")
        .is_some_and(|hex| hex.chars().all(|c| c.is_ascii_hexdigit()));
    if model.is_empty() || is_code {
        "External screen".into()
    } else {
        model
    }
}

/// Regular workspaces first by number, then special workspaces (negative ids).
fn workspace_order(id: i64) -> (bool, i64) {
    (id < 0, id.abs())
}

/// Tell apart several windows of one app on the same workspace: `Foot (2)`.
fn number_duplicate_labels(sources: &mut [Source]) {
    use std::collections::HashMap;

    let key = |source: &Source| (source.workspace.clone(), source.label.clone());
    let mut totals: HashMap<(String, String), usize> = HashMap::new();
    for source in sources
        .iter()
        .filter(|s| s.kind == caster_core::SourceKind::Window)
    {
        *totals.entry(key(source)).or_default() += 1;
    }
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    for source in sources
        .iter_mut()
        .filter(|s| s.kind == caster_core::SourceKind::Window)
    {
        let key = key(source);
        if totals[&key] > 1 {
            let index = seen.entry(key).or_default();
            *index += 1;
            source.label = format!("{} ({index})", source.label);
        }
    }
}

pub(crate) fn window_handle(address: &str) -> Result<u32> {
    Ok(u64::from_str_radix(address.trim_start_matches("0x"), 16)? as u32)
}

/// Whether the selected source still exists with the same identity.
///
/// `Ok(false)` means it is gone (window closed, output unplugged). An error
/// means Hyprland could not be asked, or the answer was unsafe to act on;
/// callers must not report that as the source having closed.
pub fn source_present(selected: &Source) -> Result<bool> {
    use caster_core::SourceKind;

    let current = list_sources(None)?;
    if !current
        .iter()
        .any(|source| source.id == selected.id && source.identity == selected.identity)
    {
        return Ok(false);
    }
    if selected.kind == SourceKind::Window {
        let id = window_handle(&selected.name)?;
        anyhow::ensure!(
            current
                .iter()
                .filter(|source| {
                    source.kind == SourceKind::Window
                        && window_handle(&source.name).ok() == Some(id)
                })
                .count()
                == 1,
            "Ambiguous window handle; capture refused"
        );
    }
    Ok(true)
}

pub fn validate_source(selected: &Source) -> Result<()> {
    anyhow::ensure!(
        source_present(selected)?,
        "Selected source closed or changed; choose it again"
    );
    Ok(())
}

/// Capture one Hyprland toplevel and write a paced raw I420/NUT stream.
///
/// This is intentionally a library entry point so alternative supervisors can
/// reuse the backend without duplicating its media pipeline.
pub fn stream_window(address: &str, quality: Quality) -> Result<()> {
    anyhow::ensure!(quality.fps > 0, "Frame rate must be positive");
    let mut output = media::NutVideoWriter::open(
        Path::new("pipe:1"),
        quality.width,
        quality.height,
        quality.fps,
    )?;
    let shared = Arc::new((Mutex::new(LatestFrame::default()), Condvar::new()));
    let producer_state = shared.clone();
    let address = address.to_owned();
    let fps = output.fps();
    thread::spawn(move || {
        let result = (|| -> Result<()> {
            let mut capture = window::WindowCapturer::connect(&address)?;
            let epoch = Instant::now();
            let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));
            let mut frame_number = 0_u32;
            let mut failures = FailureRun::default();
            loop {
                let Some(frame) = capture.next_frame()? else {
                    anyhow::ensure!(
                        failures.record(Instant::now()) < MAX_FAILED_CAPTURE,
                        "Selected window is unavailable or sharing was revoked"
                    );
                    thread::sleep(FAILED_CAPTURE_RETRY);
                    continue;
                };
                failures.reset();
                // Stamp at capture so downstream queueing and scaling never
                // shift the frame relative to audio from the other process.
                let captured_us = clock::monotonic_micros();
                let (lock, ready) = &*producer_state;
                lock.lock().unwrap().publish(frame, captured_us);
                ready.notify_one();
                frame_number = frame_number.wrapping_add(1);
                let deadline = epoch + frame_interval.mul_f64(f64::from(frame_number));
                if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                    thread::sleep(remaining);
                }
            }
        })();
        if let Err(error) = result {
            let (lock, ready) = &*producer_state;
            lock.lock().unwrap().failure = Some(format!("{error:#}"));
            ready.notify_one();
        }
    });
    loop {
        let (lock, ready) = &*shared;
        let mut latest = lock.lock().unwrap();
        while latest.frame.is_none() && latest.failure.is_none() {
            latest = ready.wait(latest).unwrap();
        }
        if let Some(failure) = latest.failure.take() {
            anyhow::bail!(failure);
        }
        let frame = latest.frame.take().expect("frame checked above");
        let latest_captured_us = latest.captured_us;
        drop(latest);
        output.write_frame_at(&frame, latest_captured_us)?;
    }
}

/// Tracks how long consecutive capture failures have been going on.
#[derive(Default)]
struct FailureRun {
    since: Option<Instant>,
}

impl FailureRun {
    /// Record a failure and return how long the current run has lasted.
    fn record(&mut self, now: Instant) -> Duration {
        now.saturating_duration_since(*self.since.get_or_insert(now))
    }

    fn reset(&mut self) {
        self.since = None;
    }
}

#[derive(Default)]
struct LatestFrame {
    frame: Option<window::Frame>,
    captured_us: i64,
    failure: Option<String>,
}

impl LatestFrame {
    fn publish(&mut self, frame: window::Frame, captured_us: i64) {
        self.frame = Some(frame);
        self.captured_us = captured_us;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_identity_includes_start_time() {
        let pid = std::process::id();
        assert!(
            process_identity(pid)
                .unwrap()
                .starts_with(&format!("{pid}:"))
        );
    }

    #[test]
    fn window_handles_are_data_not_commands() {
        assert_eq!(window_handle("0x1234").unwrap(), 0x1234);
        assert!(window_handle("0x12;command").is_err());
    }

    fn window(workspace: &str, label: &str) -> Source {
        Source {
            id: format!("window:{workspace}{label}"),
            kind: caster_core::SourceKind::Window,
            name: String::new(),
            label: label.into(),
            pid: 1,
            identity: String::new(),
            app: String::new(),
            workspace: workspace.into(),
        }
    }

    #[test]
    fn duplicate_apps_on_one_workspace_are_numbered() {
        let mut sources = vec![
            window("1", "Foot"),
            window("1", "Foot"),
            window("3", "Foot"),
        ];
        number_duplicate_labels(&mut sources);
        let labels: Vec<_> = sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Foot (1)", "Foot (2)", "Foot"]);
    }

    #[test]
    fn screens_are_named_for_people() {
        assert_eq!(screen_label("eDP-1", "0x41A0"), "Laptop screen");
        assert_eq!(screen_label("LVDS-1", ""), "Laptop screen");
        assert_eq!(screen_label("DP-2", "DELL U2720Q"), "DELL U2720Q");
        assert_eq!(screen_label("HDMI-A-1", "0x1234"), "External screen");
        assert_eq!(screen_label("HDMI-A-1", "  "), "External screen");
        assert_eq!(screen_label("DP-1", "LG\u{7}HDR 4K"), "LGHDR 4K");
    }

    #[test]
    fn special_workspaces_sort_after_numbered_ones() {
        let mut ids = vec![-98, 5, 1, -99, 10];
        ids.sort_by_key(|id| workspace_order(*id));
        assert_eq!(ids, [1, 5, 10, -98, -99]);
    }

    #[test]
    fn transient_capture_failures_are_tolerated_until_budget() {
        let start = Instant::now();
        let mut run = FailureRun::default();
        assert_eq!(run.record(start), Duration::ZERO);
        assert!(run.record(start + Duration::from_millis(500)) < MAX_FAILED_CAPTURE);
        run.reset();
        assert_eq!(run.record(start + Duration::from_secs(10)), Duration::ZERO);
        assert!(run.record(start + Duration::from_secs(13)) >= MAX_FAILED_CAPTURE);
    }

    #[test]
    fn latest_frame_replaces_stale_pending_frame() {
        use window::{Frame, PixelFormat};
        let frame = |timestamp_ns| Frame {
            width: 1,
            height: 1,
            stride: 4,
            format: PixelFormat::Argb8888,
            y_invert: false,
            timestamp_ns,
            data: vec![0; 4],
        };
        let mut latest = LatestFrame::default();
        latest.publish(frame(1), 10);
        latest.publish(frame(2), 20);
        assert_eq!(latest.captured_us, 20);
        assert_eq!(latest.frame.unwrap().timestamp_ns, 2);
    }
}
