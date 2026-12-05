//! Human-readable application names from freedesktop desktop entries.
//!
//! Window classes such as `foot` or `org.gnome.Nautilus` are identifiers, and
//! brand names such as "Foot" or "Write" do not say what a program is either.
//! A desktop entry's `GenericName` does ("Terminal", "Markdown Writer"), so it
//! is preferred; `Name` is the fallback. Display data only: capture identity
//! never depends on it.

use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

/// Desktop entries larger than this are not application launchers.
const MAX_ENTRY_BYTES: u64 = 256 * 1024;
/// Display strings are truncated to this many characters.
const MAX_TEXT_CHARS: usize = 80;

#[derive(Debug)]
struct Entry {
    /// File name without `.desktop`, e.g. `org.gnome.Nautilus`.
    id: String,
    wm_class: Option<String>,
    name: String,
    generic_name: Option<String>,
    terminal: bool,
}

/// Desktop entries from the XDG data directories, read once per listing.
#[derive(Debug, Default)]
pub struct DesktopIndex {
    entries: Vec<Entry>,
}

impl DesktopIndex {
    pub fn load() -> Self {
        Self::from_dirs(&application_dirs())
    }

    fn from_dirs(dirs: &[PathBuf]) -> Self {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for dir in dirs {
            let Ok(listing) = fs::read_dir(dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = listing
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
                .collect();
            paths.sort();
            for path in paths {
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                // Earlier directories override later ones for the same id.
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                if let Some(entry) = read_entry(&path, id) {
                    entries.push(entry);
                }
            }
        }
        Self { entries }
    }

    /// Describe a window by its class: `GenericName`, else "Terminal" for
    /// terminal emulators, else `Name`, else a tidied class.
    pub fn name_for(&self, class: &str) -> String {
        let matches = |test: &dyn Fn(&Entry) -> bool| self.entries.iter().find(|e| test(e));
        let found = matches(&|e| {
            e.wm_class
                .as_deref()
                .is_some_and(|wm| wm.eq_ignore_ascii_case(class))
        })
        .or_else(|| matches(&|e| e.id.eq_ignore_ascii_case(class)))
        .or_else(|| {
            matches(&|e| {
                e.id.rsplit('.')
                    .next()
                    .is_some_and(|last| last.eq_ignore_ascii_case(class))
            })
        });
        match found {
            Some(entry) => entry.generic_name.clone().unwrap_or_else(|| {
                if entry.terminal {
                    "Terminal".into()
                } else {
                    entry.name.clone()
                }
            }),
            None => tidy_class(class),
        }
    }
}

fn application_dirs() -> Vec<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".local/share")));
    let data_dirs = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_home
        .into_iter()
        .chain(
            data_dirs
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
        .map(|dir| dir.join("applications"))
        .collect()
}

fn read_entry(path: &Path, id: &str) -> Option<Entry> {
    if fs::metadata(path).ok()?.len() > MAX_ENTRY_BYTES {
        return None;
    }
    parse_entry(id, &fs::read_to_string(path).ok()?)
}

fn parse_entry(id: &str, text: &str) -> Option<Entry> {
    let mut in_main = false;
    let mut name = None;
    let mut generic_name = None;
    let mut wm_class = None;
    let mut terminal = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            // Actions such as foot's "New Terminal" live in other groups.
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = clean(value);
        match key.trim() {
            "Name" => name = value,
            "GenericName" => generic_name = value,
            "StartupWMClass" => wm_class = value,
            "Categories" => {
                terminal = value
                    .as_deref()
                    .is_some_and(|list| list.split(';').any(|c| c == "TerminalEmulator"));
            }
            "Hidden" if value.as_deref() == Some("true") => return None,
            _ => {}
        }
    }
    Some(Entry {
        id: id.to_owned(),
        wm_class,
        name: name?,
        generic_name,
        terminal,
    })
}

fn clean(value: &str) -> Option<String> {
    let text: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

/// `org.gnome.Nautilus` → `Nautilus`, `foot` → `Foot`.
fn tidy_class(class: &str) -> String {
    let last = class.rsplit('.').next().unwrap_or(class);
    let base = if last.is_empty() { class } else { last };
    let mut chars = base.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars)
            .take(MAX_TEXT_CHARS)
            .collect(),
        None => "Unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOOT: &str = "[Desktop Entry]\nType=Application\nName=Foot\nGenericName=Terminal\nStartupWMClass=foot\n\n[Desktop Action new-window]\nName=New Terminal\nGenericName=Wrong\n";

    fn index(entries: &[(&str, &str)]) -> DesktopIndex {
        DesktopIndex {
            entries: entries
                .iter()
                .filter_map(|(id, text)| parse_entry(id, text))
                .collect(),
        }
    }

    #[test]
    fn describes_programs_rather_than_naming_brands() {
        let apps = index(&[
            ("foot", FOOT),
            (
                "omawrite",
                "[Desktop Entry]\nName=Write\nGenericName=Markdown Writer\n",
            ),
        ]);
        assert_eq!(apps.name_for("foot"), "Terminal");
        assert_eq!(apps.name_for("omawrite"), "Markdown Writer");
    }

    #[test]
    fn terminals_without_a_generic_name_are_still_terminals() {
        let apps = index(&[(
            "com.example.term",
            "[Desktop Entry]\nName=Zap\nCategories=System;TerminalEmulator;\n",
        )]);
        assert_eq!(apps.name_for("term"), "Terminal");
    }

    #[test]
    fn falls_back_to_the_name_without_a_generic_name() {
        let apps = index(&[("spotify", "[Desktop Entry]\nName=Spotify\n")]);
        assert_eq!(apps.name_for("spotify"), "Spotify");
    }

    #[test]
    fn matches_wm_class_before_file_name() {
        let apps = index(&[
            (
                "org.torproject.torbrowser-launcher",
                "[Desktop Entry]\nName=Tor Browser\nGenericName=Tor Browser\nStartupWMClass=Tor Browser\n",
            ),
            ("Tor Browser", "[Desktop Entry]\nName=Wrong\n"),
        ]);
        assert_eq!(apps.name_for("Tor Browser"), "Tor Browser");
    }

    #[test]
    fn matches_reverse_dns_file_names() {
        let apps = index(&[(
            "org.gnome.Nautilus",
            "[Desktop Entry]\nName=Files\nGenericName=File Manager\n",
        )]);
        assert_eq!(apps.name_for("nautilus"), "File Manager");
        assert_eq!(apps.name_for("org.gnome.Nautilus"), "File Manager");
    }

    #[test]
    fn hidden_entries_and_unknown_classes_fall_back_to_the_class() {
        let apps = index(&[("foot", "[Desktop Entry]\nName=Foot\nHidden=true\n")]);
        assert_eq!(apps.name_for("foot"), "Foot");
        assert_eq!(apps.name_for("org.example.thing"), "Thing");
        assert_eq!(apps.name_for(""), "Unknown");
    }

    #[test]
    fn display_text_is_bounded_and_free_of_control_characters() {
        let long = "x".repeat(500);
        let apps = index(&[(
            "evil",
            &format!("[Desktop Entry]\nGenericName=a\u{7}b{long}\nName=n\nStartupWMClass=evil\n"),
        )]);
        let name = apps.name_for("evil");
        assert!(name.starts_with("ab"));
        assert_eq!(name.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn earlier_directories_override_later_ones() {
        let root = std::env::temp_dir().join(format!("caster-desktop-{}", std::process::id()));
        let (user, system) = (root.join("user"), root.join("system"));
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&system).unwrap();
        fs::write(user.join("foot.desktop"), "[Desktop Entry]\nName=Mine\n").unwrap();
        fs::write(system.join("foot.desktop"), FOOT).unwrap();
        let apps = DesktopIndex::from_dirs(&[user, system]);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(apps.name_for("foot"), "Mine");
    }
}
