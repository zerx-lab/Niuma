//! The shortcuts of the window and the app rather than of a page: quit and
//! close, and on macOS those of the menu bar's other window items.
//!
//! A document without a focused text field takes every key one of its
//! handlers saw, even when that handler left it alone, and an open dialog
//! takes them all. The shell listens on the body, so the menu bar would only
//! get ⌘Q while the owner types. These keys therefore never reach the document.

use brayer::{
    ui::{Key, KeyPress, Physical},
    window::{Doc, Event, Extension, Host, Lent},
};

use crate::shell::closes_tile;

/// Hands the host its shortcuts before the document sees them.
#[derive(Default)]
pub struct HostKeys;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostKey {
    Quit,
    Close,
    /// Another item of the macOS menu bar.
    MenuItem,
}

/// What `press` asks of the host; `None` leaves it to the document.
/// `closes_tile` is whether ⌘W has a tile to close first.
fn host_key(press: &KeyPress, closes_tile: bool) -> Option<HostKey> {
    let mods = press.mods;
    let Key::Char(key) = press.latin_key().lowercase() else {
        return None;
    };
    if !mods.primary || mods.shift {
        return None;
    }
    match (key, mods.secondary, mods.alt) {
        ('q', false, false) => Some(HostKey::Quit),
        ('w', false, false) if !closes_tile => Some(HostKey::Close),
        // Hide, hide others, minimize and full screen.
        ('h', false, _) | ('m', false, false) | ('f', true, false) if cfg!(target_os = "macos") => {
            Some(HostKey::MenuItem)
        }
        _ => None,
    }
}

impl<D: Doc> Extension<D> for HostKeys {
    fn host_event(
        &mut self,
        host: Option<&mut Host>,
        mut doc: Lent<'_>,
        event: Event,
    ) -> Result<bool, Event> {
        let (
            Some(host),
            &Event::Key {
                key,
                code,
                unshifted,
                mods,
                down: true,
                ..
            },
        ) = (host, &event)
        else {
            return Err(event);
        };
        let press = KeyPress {
            key,
            mods,
            physical: Physical { code, unshifted },
        };
        let Some(asked) = host_key(&press, closes_tile(doc.ui())) else {
            return Err(event);
        };
        // Not taken, so AppKit offers it to the menu bar.
        if cfg!(target_os = "macos") {
            return Ok(false);
        }
        // The other systems have no menu bar here to do it.
        match asked {
            HostKey::Quit => host.quit(),
            HostKey::Close => host.close(),
            HostKey::MenuItem => return Err(event),
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use brayer::ui::Modifiers;

    use super::*;

    fn cmd() -> Modifiers {
        Modifiers {
            primary: true,
            ..Modifiers::default()
        }
    }

    fn asked(key: char, mods: Modifiers, closes_tile: bool) -> Option<HostKey> {
        host_key(&KeyPress::new(Key::Char(key), mods), closes_tile)
    }

    #[test]
    fn quit_always_and_close_only_without_a_tile_to_close() {
        for closes_tile in [false, true] {
            assert_eq!(asked('q', cmd(), closes_tile), Some(HostKey::Quit));
        }
        assert_eq!(asked('w', cmd(), false), Some(HostKey::Close));
        assert_eq!(asked('w', cmd(), true), None);
        // Caps Lock.
        assert_eq!(asked('Q', cmd(), false), Some(HostKey::Quit));
    }

    #[test]
    fn typing_and_the_shortcuts_of_the_pages_stay_with_the_document() {
        for key in ['q', 'w', 'h', 'm', 'f'] {
            assert_eq!(asked(key, Modifiers::default(), false), None, "{key}");
        }
        for key in ['k', 'n', 'b', 'd', 'c', 'f', ',', '1'] {
            assert_eq!(asked(key, cmd(), false), None, "{key}");
        }
        let shift = Modifiers {
            shift: true,
            ..cmd()
        };
        assert_eq!(asked('w', shift, false), None);
    }
}
