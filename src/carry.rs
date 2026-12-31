//! Dragging pages from the sidebar, and tiles by their bars, to a place among
//! the tiles. Near an edge of a tile the cargo gets a tile there, in the middle
//! it takes the tile's own place.

use std::{cell::Cell, rc::Rc};

use brayer::ui::{
    Document, DragData, DragOps, DropOp, EventKind, NodeId, PointerButton, PointerType, Tag,
};

use crate::{
    shell::{Intent, Link, NARROW},
    tiles::{Axis, GAP, Toward},
    ui::element,
};

/// How far the pointer moves before a press becomes a drag.
const DRAG_START: f32 = 6.0;
/// The part of a tile at each edge that stands for that side.
const EDGE: f32 = 0.25;

#[derive(Clone, Debug, PartialEq)]
pub enum Cargo {
    /// The page this intent opens.
    Page(Box<Intent>),
    /// The tile with this id.
    Tile(u32),
}

/// What is being dragged, kept on the body until the drag ends.
struct Carried(Cargo, String);

/// The id of a tile, kept on its node.
pub struct TileId(pub u32);

/// Lets the mouse drag `cargo` by `node`. A finger scrolls instead, and a
/// phone has one tile at a time.
pub fn draggable(doc: &mut Document, node: NodeId, cargo: Cargo) {
    let pressed = Rc::new(Cell::new(None::<(f32, f32)>));
    let from = pressed.clone();
    let tile = matches!(cargo, Cargo::Tile(_));
    doc.on(node, EventKind::PointerDown, move |doc, ev| {
        let holds = ev.button == PointerButton::Primary
            && ev.pointer.kind == PointerType::Mouse
            && doc.viewport.w >= NARROW
            // The only tile has no other place, and its bar moves the window.
            && (!tile
                || doc.closest(node, ".app.many").is_some()
                    && doc.closest(ev.target, "button, input, .seg").is_none());
        if holds {
            from.set(Some((ev.x, ev.y)));
            doc.set_pointer_capture(node);
        }
    });
    let from = pressed.clone();
    doc.on(node, EventKind::PointerMove, move |doc, ev| {
        let moved = from
            .get()
            .is_some_and(|(x, y)| (ev.x - x).hypot(ev.y - y) > DRAG_START);
        if !moved {
            return;
        }
        from.set(None);
        ev.prevent();
        let name = named(doc, node).map_or_else(String::new, |name| doc.text_content(name));
        let body = doc.body();
        doc.set_state(body, Carried(cargo.clone(), name));
        doc.add_class(node, "carried");
        doc.add_class(body, "carrying");
        // Other programs have no use for it: the drag stays inside.
        doc.start_drag(DragData::default(), None, DragOps::MOVE);
        doc.drag_inside();
    });
    for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
        let from = pressed.clone();
        doc.on(node, kind, move |_, _| from.set(None));
    }
    doc.on(node, EventKind::DragEnd, move |doc, _| {
        doc.remove_class(node, "carried");
        forget(doc);
    });
}

/// Ends what a drag left when its source went away under it.
pub fn forget(doc: &mut Document) {
    let body = doc.body();
    if doc.take_state::<Carried>(body).is_some() {
        doc.remove_class(body, "carrying");
    }
}

/// The element under `node` with the name of what it stands for.
fn named(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.has_class(node, "label") || doc.has_class(node, "page-title") {
        return Some(node);
    }
    doc.children(node)
        .iter()
        .find_map(|&child| named(doc, child))
}

/// Lets `tiles`, the element with the columns, take what is dragged. The
/// preview of the place lies over them in `main`.
pub fn droppable(doc: &mut Document, main: NodeId, tiles: NodeId, link: &Link) {
    let mark = element(doc, main, Tag::Div, "drop-mark");
    doc.set_attr(mark, "aria-hidden", "true");
    let name = element(doc, mark, Tag::Span, "drop-name");
    doc.on(tiles, EventKind::DragOver, move |doc, ev| {
        let Some(place) = place(doc, ev.target, ev.x, ev.y) else {
            doc.remove_class(mark, "on");
            return;
        };
        ev.set_drop_operation(Some(DropOp::Move));
        let origin = doc.rect(main).raw();
        let [x, y, w, h] = place.area;
        let (x, y) = (x - origin.x, y - origin.y);
        doc.set_style(
            mark,
            format!("left: {x}px; top: {y}px; width: {w}px; height: {h}px"),
        );
        let body = doc.body();
        let text = doc
            .state::<Carried>(body)
            .map(|Carried(_, name)| name.clone())
            .unwrap_or_default();
        doc.set_text(name, &text);
        doc.add_class(mark, "on");
    });
    doc.on(tiles, EventKind::DragLeave, move |doc, _| {
        doc.remove_class(mark, "on");
    });
    let link = link.clone();
    doc.on(tiles, EventKind::Drop, move |doc, ev| {
        doc.remove_class(mark, "on");
        let Some(place) = place(doc, ev.target, ev.x, ev.y) else {
            return;
        };
        let body = doc.body();
        if let Some(Carried(cargo, _)) = doc.take_state::<Carried>(body) {
            doc.remove_class(body, "carrying");
            link.send(doc, Intent::Drop(cargo, place.tile, place.side));
        }
    });
}

/// Where the cargo would go.
struct Place {
    tile: u32,
    /// None is the tile's own place.
    side: Option<Toward>,
    /// What it would cover: left, top, width and height.
    area: [f32; 4],
}

fn place(doc: &mut Document, over: NodeId, x: f32, y: f32) -> Option<Place> {
    let body = doc.body();
    let source = match doc.state::<Carried>(body)?.0 {
        Cargo::Page(_) => None,
        Cargo::Tile(id) => Some(doc.get_element_by_id(&format!("tile-{id}"))?),
    };
    let node = doc.closest(over, ".tile")?;
    let tile = doc.state::<TileId>(node)?.0;
    let column = doc.parent(node)?;
    let from = source.and_then(|source| doc.parent(source));
    // Alone in its column, a tile takes the column along.
    let alone = from.is_some_and(|from| {
        let tiles = doc.children(from).iter();
        tiles.filter(|&&child| doc.has_class(child, "tile")).count() == 1
    });

    let at = doc.rect(node).raw();
    let (left, top) = ((x - at.x) / at.w, (y - at.y) / at.h);
    let (near, side) = [
        (left, Toward::Left),
        (1.0 - left, Toward::Right),
        (top, Toward::Up),
        (1.0 - top, Toward::Down),
    ]
    .into_iter()
    .min_by(|a, b| a.0.total_cmp(&b.0))?;
    let side = Some(side).filter(|side| {
        near < EDGE
            && match side.axis() {
                // Changing the order needs no room.
                Axis::Across => alone || Axis::Across.halves(doc, column),
                Axis::Down => from == Some(column) || Axis::Down.halves(doc, node),
            }
    });
    // A tile can leave its column by itself, but not stand beside itself.
    if source == Some(node) && (alone || side.is_none_or(|side| side.axis() == Axis::Down)) {
        return None;
    }

    let area = if side.is_some_and(|side| side.axis() == Axis::Across) {
        doc.rect(column).raw()
    } else {
        at
    };
    let (w, h) = ((area.w - GAP) / 2.0, (area.h - GAP) / 2.0);
    let area = match side {
        None => [area.x, area.y, area.w, area.h],
        Some(Toward::Left) => [area.x, area.y, w, area.h],
        Some(Toward::Right) => [area.x + area.w - w, area.y, w, area.h],
        Some(Toward::Up) => [area.x, area.y, area.w, h],
        Some(Toward::Down) => [area.x, area.y + area.h - h, area.w, h],
    };
    Some(Place { tile, side, area })
}
