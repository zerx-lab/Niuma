//! The panels at the sides of the window and of its pages: how wide each may
//! be, and the grip on its edge that resizes it. The shell keeps the widths and
//! whether they show.

use std::{cell::Cell, rc::Rc};

use brayer::ui::{Document, EventKind, Key, NodeId, PointerButton, Tag};

use crate::{
    shell::{Intent, Link},
    text,
    ui::element,
};

/// How far an arrow key moves an edge.
const STEP: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// The app's sidebar, at the left.
    Sidebar,
    /// What is known of a task, at the right of its page.
    Facts,
    /// GitHub, at the right of the window.
    GitHub,
    /// The list at the left of the reports page. It never closes: nothing else
    /// leads to a report.
    Reports,
}

/// What a grip asks of its panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resize {
    /// This width while the edge is held, before any limit.
    To(f32),
    /// The edge was let go: the width stays, or the panel closes.
    End,
    /// The drag was interrupted: back to the width before it.
    Cancel,
    /// The width it has by default.
    Reset,
}

impl Panel {
    pub const ALL: [Self; 4] = [Self::Sidebar, Self::Facts, Self::GitHub, Self::Reports];

    /// The least, the default and the greatest width.
    const fn widths(self) -> [f32; 3] {
        match self {
            Self::Sidebar => [200.0, 248.0, 400.0],
            Self::Facts => [200.0, 248.0, 360.0],
            Self::GitHub => [360.0, 520.0, 1200.0],
            Self::Reports => [160.0, 280.0, 560.0],
        }
    }

    /// The width to draw for the one asked for, or by default.
    pub fn width(self, wanted: Option<f32>) -> f32 {
        let [min, default, max] = self.widths();
        wanted.unwrap_or(default).clamp(min, max)
    }

    /// Whether an edge dragged to this width closes the panel when let go.
    pub fn closes_at(self, width: f32) -> bool {
        self != Self::Reports && width < self.widths()[0] / 2.0
    }

    /// The variable on the frame that holds the width.
    pub const fn variable(self) -> &'static str {
        match self {
            Self::Sidebar => "--side-w",
            Self::Facts => "--facts-w",
            Self::GitHub => "--github-w",
            Self::Reports => "--reports-w",
        }
    }

    /// The frame's class while the panel is closed.
    pub const fn hidden_class(self) -> &'static str {
        match self {
            Self::Sidebar => "side-hidden",
            Self::Facts => "facts-hidden",
            Self::GitHub => "github-hidden",
            Self::Reports => "reports-hidden",
        }
    }

    /// The frame's class while letting go would close the panel.
    pub const fn closing_class(self) -> &'static str {
        match self {
            Self::Sidebar => "side-closing",
            Self::Facts => "facts-closing",
            Self::GitHub => "github-closing",
            Self::Reports => "reports-closing",
        }
    }
}

/// Mounts the grip on the inner edge of `node`, the element as wide as `panel`.
/// A double click brings the default width back; the arrows move the edge too.
pub fn mount_grip(doc: &mut Document, node: NodeId, link: &Link, panel: Panel) {
    let (id, label) = match panel {
        Panel::Sidebar => ("side-grip", text::RESIZE_SIDEBAR.get()),
        Panel::Facts => ("facts-grip", text::RESIZE_FACTS.get()),
        Panel::GitHub => ("github-grip", text::RESIZE_GITHUB.get()),
        Panel::Reports => ("reports-grip", text::RESIZE_REPORTS.get()),
    };
    let grip = element(doc, node, Tag::Div, "grip");
    doc.set_attr(grip, "id", id);
    doc.set_attr(grip, "role", "separator");
    doc.set_attr(grip, "aria-orientation", "vertical");
    doc.set_attr(grip, "aria-label", label);
    doc.set_attr(grip, "tabindex", "0");
    // Which way the edge goes when the panel grows.
    let grows = match panel {
        Panel::Sidebar | Panel::Reports => 1.0,
        Panel::Facts | Panel::GitHub => -1.0,
    };

    // Where the pointer went down, and the width there.
    let held = Rc::new(Cell::new(None::<(f32, f32)>));
    let from = held.clone();
    doc.on(grip, EventKind::PointerDown, move |doc, ev| {
        if ev.button != PointerButton::Primary {
            return;
        }
        ev.prevent();
        ev.stop();
        from.set(Some((ev.x, doc.rect(node).raw().w)));
        doc.set_pointer_capture(grip);
        doc.add_class(grip, "dragging");
    });
    let (from, sender) = (held.clone(), link.clone());
    doc.on(grip, EventKind::PointerMove, move |doc, ev| {
        if let Some((x, width)) = from.get() {
            let width = width + (ev.x - x) * grows;
            sender.send(doc, Intent::Resize(panel, Resize::To(width)));
        }
    });
    for (kind, last) in [
        (EventKind::PointerUp, Resize::End),
        (EventKind::PointerCancel, Resize::Cancel),
    ] {
        let (from, sender) = (held.clone(), link.clone());
        doc.on(grip, kind, move |doc, _| {
            if from.take().is_some() {
                doc.remove_class(grip, "dragging");
                sender.send(doc, Intent::Resize(panel, last));
            }
        });
    }
    let sender = link.clone();
    doc.on(grip, EventKind::DblClick, move |doc, ev| {
        ev.stop();
        sender.send(doc, Intent::Resize(panel, Resize::Reset));
    });
    let sender = link.clone();
    doc.on(grip, EventKind::KeyDown, move |doc, ev| {
        if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
            return;
        }
        let step = match ev.key {
            Some(Key::Left) => -STEP,
            Some(Key::Right) => STEP,
            _ => return,
        };
        ev.prevent();
        ev.stop();
        let width = doc.rect(node).raw().w + step * grows;
        sender.send(doc, Intent::Resize(panel, Resize::To(width)));
        sender.send(doc, Intent::Resize(panel, Resize::End));
    });
}
