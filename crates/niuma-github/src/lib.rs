//! GitHub pull requests, issues, commits and Actions runs inside the app, ported from
//! Tern's GitHub blocks. Answers and changes go through this machine's `gh`.
//!
//! A [`Pane`] mounts into any element and shows one page of github.com (a
//! [`Target`]) with its history; the app hands it the window's wake
//! ([`Pane::connect`]) and calls [`Pane::refresh`] when the window wakes.

mod avatar;
mod block;
mod diff;
mod github;
mod host;
mod i18n;
mod images;
mod links;
mod menus;
mod view;

use std::rc::Rc;

use serde::{Deserialize, Serialize};
use stencil_i18n::Locale;
pub use stencil_markdown_view::Picture;
use stencil_ui::Document;

pub use crate::{
    github::{PullTab, Repo, RunFilter, Source, State, Target},
    host::Pane,
    links::{draw_prose, end_addresses},
};

/// How the reader wants diffs drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffLayout {
    /// Side by side where there is room, else unified.
    pub split: bool,
    /// Long lines wrap, else they scroll.
    pub wrap: bool,
}

impl Default for DiffLayout {
    fn default() -> Self {
        Self {
            split: false,
            wrap: true,
        }
    }
}

/// What the pane asks of the app around it.
pub struct Options {
    /// Where answers come from.
    pub source: Source,
    /// The language to draw in, asked at every draw.
    pub locale: fn() -> Locale,
    /// Opens an address this pane does not show itself.
    #[expect(
        clippy::type_complexity,
        reason = "a callback's shape, spelled where it is read"
    )]
    pub open_url: Box<dyn Fn(&mut Document, &str)>,
    /// The page or its title changed.
    pub changed: Box<dyn Fn(&mut Document)>,
    /// How diffs are drawn at first.
    pub diff: DiffLayout,
    /// The reader wants diffs drawn this way from now on.
    #[expect(
        clippy::type_complexity,
        reason = "a callback's shape, spelled where it is read"
    )]
    pub diff_changed: Box<dyn Fn(&mut Document, DiffLayout)>,
    /// Shows a picture of the page large; it is given its name.
    #[expect(
        clippy::type_complexity,
        reason = "a callback's shape, spelled where it is read"
    )]
    pub open_image: Rc<dyn Fn(&mut Document, &str, Picture)>,
}
