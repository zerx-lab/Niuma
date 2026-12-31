//! Keeps the end of what scrolls in sight while it grows, until the reader
//! scrolls up from it, and draws its scrollbar over the content.

use std::{cell::Cell, rc::Rc};

use brayer::{
    kit::{Scrollbar, ScrollbarHandle},
    ui::{Document, EventKind, NodeId, ScrollBlock},
};

/// A move up that ends closer to the end than this lets go of nothing.
const SLACK: f32 = 4.0;
/// Scrolled down to this close to the end, the reader is back at it.
const NEAR: f32 = 24.0;

/// Said on the scroller when its end goes out of sight (true) or comes back.
pub struct Away(pub bool);

/// Said by what the reader opens or closes inside a scroller: its head stays
/// where it is, although the end moves.
pub struct Unfolded;

struct Inner {
    scroller: NodeId,
    bar: ScrollbarHandle,
    pinned: Cell<bool>,
    away: Cell<bool>,
    /// The offset last seen, which tells a move up from growth below.
    top: Cell<f32>,
}

#[derive(Clone)]
pub struct Follow(Rc<Inner>);

impl Follow {
    /// `frame` is the positioned element around `scroller`; `contents` are
    /// all that can grow in it.
    pub fn mount(
        doc: &mut Document,
        frame: NodeId,
        scroller: NodeId,
        contents: &[NodeId],
        pinned: bool,
    ) -> Self {
        let follow = Self(Rc::new(Inner {
            scroller,
            bar: Scrollbar::attach(doc, frame, scroller),
            pinned: Cell::new(pinned),
            away: Cell::new(false),
            top: Cell::new(0.0),
        }));
        for &node in std::iter::once(&scroller).chain(contents) {
            let held = follow.clone();
            doc.observe_size(node, move |doc, _, _| held.settle(doc));
        }
        let held = follow.clone();
        doc.on(scroller, EventKind::Scroll, move |doc, ev| {
            if ev.target == scroller {
                held.scrolled(doc, ev.anchored);
            }
        });
        let held = follow.clone();
        doc.on_action::<Unfolded>(scroller, move |doc, _| {
            held.let_go(doc);
            true
        });
        follow
    }

    pub fn scroller(&self) -> NodeId {
        self.0.scroller
    }

    /// Whether the end stays in sight.
    pub fn pinned(&self) -> bool {
        self.0.pinned.get()
    }

    /// Goes to the end and stays there.
    pub fn pin(&self, doc: &mut Document) {
        self.0.pinned.set(true);
        let held = self.clone();
        doc.after_layout(self.0.scroller, move |doc| held.settle(doc));
    }

    /// Stays where it is; the end is followed again if it is in sight once
    /// what changed is laid out.
    pub fn let_go(&self, doc: &mut Document) {
        self.0.pinned.set(false);
        let held = self.clone();
        doc.after_layout(self.0.scroller, move |doc| held.look(doc));
    }

    /// Brings `node` in sight: all of it, or its start when it is taller.
    pub fn show(&self, doc: &mut Document, node: NodeId) {
        self.0.pinned.set(false);
        let held = self.clone();
        doc.after_layout(self.0.scroller, move |doc| {
            let scroller = held.0.scroller;
            let taller = doc.box_size(node).h > doc.client_size(scroller).h;
            let block = if taller {
                ScrollBlock::Start
            } else {
                ScrollBlock::Nearest
            };
            doc.scroll_into_view_within(node, scroller, block);
            held.look(doc);
        });
    }

    /// The offset and the greatest one.
    fn offsets(&self, doc: &Document) -> (f32, f32) {
        let scroller = self.0.scroller;
        (doc.node(scroller).scroll.y, doc.max_scroll(scroller).y)
    }

    fn look(&self, doc: &mut Document) {
        let (top, end) = self.offsets(doc);
        self.0.pinned.set(top >= end - NEAR);
        self.tell(doc);
    }

    fn settle(&self, doc: &mut Document) {
        let (top, end) = self.offsets(doc);
        if self.0.pinned.get() && top < end {
            doc.set_scroll(self.0.scroller, 0.0, end);
        }
        self.tell(doc);
    }

    /// `anchored` is a scroll that followed what changed above: nobody moved.
    fn scrolled(&self, doc: &mut Document, anchored: bool) {
        let (top, end) = self.offsets(doc);
        if !anchored {
            if top < self.0.top.get() - 0.5 {
                if top < end - SLACK {
                    self.0.pinned.set(false);
                }
            } else if top >= end - NEAR {
                self.0.pinned.set(true);
            }
        }
        self.tell(doc);
    }

    fn tell(&self, doc: &mut Document) {
        let (top, end) = self.offsets(doc);
        self.0.top.set(top);
        self.0.bar.sync(doc);
        let away = top < end - NEAR;
        if self.0.away.replace(away) != away {
            doc.emit(self.0.scroller, Away(away));
        }
    }
}
