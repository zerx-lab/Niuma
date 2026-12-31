//! Diffs as rows, for a pull request's Files changed tab.
//!
//! - [`rows`]: one file's diff as visual rows, and how each is painted (styled
//!   by [`SHEET`]).
//! - [`model`]: which line every visual row shows, and the unchanged lines
//!   outside the hunks.

pub(crate) mod model;
pub(crate) mod rows;

use stencil_i18n::{Arg, tr};
use stencil_ui::{Sheet, sheet};

/// The rows' look, on `.ghf-rows`.
pub(crate) const SHEET: Sheet = sheet!("../../styles/diff-rows.css");

/// The code's text size (px).
pub(crate) const DEFAULT_FONT: u16 = 13;

/// The side of a diff a comment's lines are on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    /// The old side: removed lines.
    Old,
    /// The new side: added and unchanged lines.
    New,
}

/// `Line 4` or `Lines 4–9`.
pub(crate) fn lines_label(start: u32, end: u32) -> String {
    if start == end {
        tr!("cli.reviews.line", end = Arg::display(&end))
    } else {
        tr!(
            "cli.reviews.lines",
            start = Arg::display(&start),
            end = Arg::display(&end)
        )
    }
}

/// Splits a parsed hunk header into its formatted ranges and section.
fn hunk_header(header: &str) -> (String, &str) {
    let Some(mut parsed) = stencil_diff::patch::HunkHeader::parse(header) else {
        return (header.to_owned(), "");
    };
    let section = parsed.section.unwrap_or("");
    parsed.section = None;
    (parsed.to_string(), section)
}
