# Changelog

## 0.2.2 — 2026-12-05

### Fixed

- A cast could go to the wrong device. Receivers stay listed for 10 minutes,
  and casting used the listed address; if that address had since been given
  to another Cast device, it received the video and audio. Caster now
  re-finds the selected TV by its Cast device id on the network before each
  cast and uses the address it answers from, or reports "Couldn't reach the
  TV". (Reported in marketplace review.)
- The panel works with Qt 6.12 (Omarchy 4.5+): colors use `Commons.Color`,
  which Qt's new `Color` type no longer shadows.

## 0.2.1 — 2026-12-05

### Fixed

- Caster failed to build from a clean checkout against FFmpeg 9.1 (Arch's
  current FFmpeg): its CUDA header uses types the old `ffmpeg-sys-next`
  bindings did not know. Updated to `ffmpeg-next` 9.1 / `ffmpeg-sys-next`
  9.1.1. Existing builds were unaffected until their build cache was cleared.
- CI now builds and tests in an Arch Linux container with the system FFmpeg
  and Wayland libraries, and runs the QML model tests.

## 0.2.0 — 2026-12-05

Rebuild the sender: `native/openscreen-live-input.patch` changed.

### Fixed

- Casts no longer stop when the cast window goes fullscreen or is resized.
- Casts to Google TV no longer stop after 30 seconds. The TV never reports
  playback latency, and Caster waited for it.
- A scan that missed the TV no longer empties the receiver list. Receivers
  seen in the last 10 minutes stay listed.
- The sender patch now includes the BT.709 color tagging.

### Changed

- Applications are named by what they are ("Terminal", "Markdown Writer")
  with their workspace, never by window class or title. Screens are named
  "Laptop screen" or by monitor model, numbered when there are several. Both
  lists use compact one-line rows.
- Failures are explained in plain language: one desktop notification, and a
  history under **Problems** in the panel (`caster problems`). The panel no
  longer shows raw errors.
- Technical logs are off by default. Turn on **Debug logging** under Advanced
  settings (or `caster settings --debug-logging on`) for bug reports. Logs go
  to `~/.local/state/caster/logs/`, keeping the last five casts.

## Unreleased (before 0.2.0)

- Preserved the hardware-tested native Cast prototype as the local Git
  baseline.
- Began the Caster production refactor with typed domain models, quality policy,
  and compile-time adapter contracts.
