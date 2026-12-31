//! Display formatting shared by the views: dates, path splitting, sizes and
//! key chords.

use jiff::{Timestamp, tz::TimeZone};
use stencil_i18n::tr;
use stencil_ui::{Key, Keymap, Shortcut};

/// Unix time `secs` in the local zone: `Mar 4, 2026 · 14:07`.
pub(super) fn date(secs: i64) -> String {
    let Ok(ts) = Timestamp::from_second(secs) else {
        return String::new();
    };
    ts.to_zoned(zone())
        .strftime("%b %-d, %Y · %H:%M")
        .to_string()
}

/// The zone dates show in: UTC while the harness pins the clock, so shots
/// match everywhere, as the Clock widget tells it; else the system's.
fn zone() -> TimeZone {
    if stencil_time::clock::pinned().is_some() {
        TimeZone::UTC
    } else {
        TimeZone::system()
    }
}

/// Now as Unix seconds ([`stencil_time::clock::now`], which a test may pin).
pub(super) fn now() -> i64 {
    stencil_time::clock::now().as_second()
}

/// `bytes` as people read sizes: `812 B`, `2.4 KB`, `18 MB`, `1.2 GB`
/// (decimal units, as Finder shows them).
pub(super) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = [
        "file_size.kilobytes",
        "file_size.megabytes",
        "file_size.gigabytes",
        "file_size.terabytes",
    ];
    if bytes < 1000 {
        return tr!("file_size.bytes", value = bytes);
    }
    #[expect(clippy::cast_precision_loss, reason = "a display value")]
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let precision = usize::from(value < 10.0);
    tr!(UNITS[unit], value = format!("{value:.precision$}"))
}

/// A view's own fixed chord `spelled` as keybinds spell it (`cmd+[`) as this
/// keyboard labels it: `⌘[`, `Ctrl+[`.
pub(super) fn chord_label(spelled: &str) -> String {
    let Ok(shortcut) = spelled.parse::<Shortcut>() else {
        return spelled.to_owned();
    };
    if stencil_kit::shortcut_keymap() != Keymap::Pc {
        return shortcut.caps().concat();
    }
    let key = match shortcut.key {
        Key::Enter => String::from("Enter"),
        _ => shortcut.caps().pop().unwrap_or_default().into_owned(),
    };
    let mods = shortcut.mods;
    [
        (mods.primary, "Ctrl"),
        (mods.alt, "Alt"),
        (mods.shift, "Shift"),
    ]
    .into_iter()
    .filter_map(|(held, name)| held.then_some(name))
    .chain([key.as_str()])
    .collect::<Vec<_>>()
    .join("+")
}

/// `title` and the keys of chord `spelled`, two spaces apart.
pub(super) fn spelled(title: &str, spelled: &str) -> String {
    format!("{title}  {}", chord_label(spelled))
}

/// `path` split into its directory (with the trailing `/`, empty at the
/// root) and file name.
pub(super) fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(at) => (&path[..=at], &path[at + 1..]),
        None => ("", path),
    }
}

#[cfg(test)]
mod tests {
    use super::split_path;

    #[test]
    fn paths_split_at_the_last_slash() {
        assert_eq!(split_path("src/ui/app.rs"), ("src/ui/", "app.rs"));
        assert_eq!(split_path("README.md"), ("", "README.md"));
    }
}
