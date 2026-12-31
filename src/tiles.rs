//! The pages side by side: columns of tiles, each tile with a bar, a history
//! and a page of its own. One of them is the current one, where the sidebar,
//! the palette and the shortcuts open pages.

use std::{cell::Cell, mem, rc::Rc};

use brayer::{
    icons::Icon,
    kit::IconButton,
    ui::{Document, EventKind, Key, NodeId, PointerButton, Tag},
};

use crate::{
    pages::{self, Page, View},
    shell::{Intent, Link},
    text,
    ui::{element, text_element},
};

/// The room between two tiles; `shell.css` says the same.
const GAP: f32 = 8.0;
/// How far an arrow key moves an edge.
const STEP: f32 = 16.0;

/// The way tiles stand next to each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Across,
    Down,
}

impl Axis {
    /// The least size of a tile a split makes.
    const fn least(self) -> f32 {
        match self {
            Self::Across => 320.0,
            Self::Down => 200.0,
        }
    }

    fn size(self, doc: &mut Document, node: NodeId) -> f32 {
        let rect = doc.rect(node).raw();
        match self {
            Self::Across => rect.w,
            Self::Down => rect.h,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
    Up,
    Down,
}

/// The page of a tile and those before and after it.
pub struct Trail {
    pub page: Page,
    pub back: Vec<Page>,
    pub forward: Vec<Page>,
}

impl From<Page> for Trail {
    fn from(page: Page) -> Self {
        Self {
            page,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct TileNodes {
    root: NodeId,
    pub toggle: NodeId,
    pub bar: NodeId,
    pub offline: NodeId,
    pub view: NodeId,
    back: NodeId,
    forward: NodeId,
}

pub struct Tile {
    id: u32,
    pub nodes: TileNodes,
    pub trail: Trail,
    pub view: Box<dyn View>,
}

impl Tile {
    fn mount(
        doc: &mut Document,
        column: NodeId,
        before: Option<NodeId>,
        link: &Link,
        id: u32,
        trail: Trail,
    ) -> Self {
        let root = doc.create(Tag::Div);
        doc.add_class(root, "tile");
        doc.set_attr(root, "id", format!("tile-{id}"));
        doc.insert_before(column, root, before);
        // Before what is pressed acts, so that it acts on its own tile.
        let sender = link.clone();
        doc.on_capture(root, EventKind::PointerDown, move |doc, _| {
            sender.send(doc, Intent::FocusTile(id));
        });
        let sender = link.clone();
        doc.on(root, EventKind::FocusIn, move |doc, _| {
            sender.send(doc, Intent::FocusTile(id));
        });
        mount_grip(doc, root, Axis::Down);

        let panel = element(doc, root, Tag::Section, "panel");
        let head = element(doc, panel, Tag::Header, "bar");
        let toggle = element(doc, head, Tag::Div, "bar-menu");
        let nav = element(doc, head, Tag::Div, "bar-nav");
        let bar = element(doc, head, Tag::Div, "bar-page");
        let own = element(doc, head, Tag::Div, "bar-tile");
        let button = |doc: &mut Document, parent, name: &'static str, icon, label: &str| {
            let node = doc.mount_component::<IconButton>(
                parent,
                IconButton::default().icon(icon).label(label).title(label),
            );
            doc.set_attr(node, "id", name);
            node
        };
        let sidebar = button(
            doc,
            toggle,
            "toggle-sidebar",
            Icon::Sidebar,
            text::TOGGLE_SIDEBAR.get(),
        );
        let back = button(doc, nav, "nav-back", Icon::ArrowLeft, text::BACK.get());
        let forward = button(
            doc,
            nav,
            "nav-forward",
            Icon::ArrowRight,
            text::FORWARD.get(),
        );
        for (node, intent) in [
            (sidebar, Intent::ToggleSidebar),
            (back, Intent::Back),
            (forward, Intent::Forward),
        ] {
            let link = link.clone();
            doc.on(node, EventKind::Click, move |doc, _| {
                link.send(doc, intent.clone());
            });
        }
        let split = button(doc, own, "tile-split", Icon::Split, text::TILE_SPLIT.get());
        let sender = link.clone();
        doc.on(split, EventKind::Click, move |doc, ev| {
            let axis = if ev.mods.alt {
                Axis::Down
            } else {
                Axis::Across
            };
            sender.send(doc, Intent::SplitTile(axis));
        });
        let close = button(doc, own, "tile-close", Icon::X, text::TILE_CLOSE.get());
        doc.add_class(close, "tile-close");
        let sender = link.clone();
        doc.on(close, EventKind::Click, move |doc, _| {
            sender.send(doc, Intent::CloseTile);
        });

        let disconnected = text::DISCONNECTED.get();
        let offline = text_element(doc, panel, Tag::Div, "bar-offline", disconnected);
        doc.set_attr(offline, "id", "offline");
        doc.set_attr(offline, "role", "status");
        doc.set_attr(offline, "hidden", true);
        let content = element(doc, panel, Tag::Div, "view");
        doc.set_attr(content, "id", "view");
        // Takes the focus a shortcut brings to the tile.
        doc.set_attr(content, "tabindex", "-1");

        let view = pages::mount(doc, &trail.page, bar, content, link);
        let tile = Self {
            id,
            nodes: TileNodes {
                root,
                toggle,
                bar,
                offline,
                view: content,
                back,
                forward,
            },
            trail,
            view,
        };
        tile.history_buttons(doc);
        tile
    }

    /// Replaces the header and the content with those of the current page;
    /// what the last page owned goes with its nodes.
    pub fn show(&mut self, doc: &mut Document, link: &Link) {
        let TileNodes { bar, view, .. } = self.nodes;
        for parent in [bar, view] {
            for child in doc.children(parent).to_vec() {
                doc.remove(child);
            }
        }
        doc.set_scroll(view, 0.0, 0.0);
        self.view = pages::mount(doc, &self.trail.page, bar, view, link);
        self.history_buttons(doc);
    }

    fn history_buttons(&self, doc: &mut Document) {
        for (button, empty) in [
            (self.nodes.back, self.trail.back.is_empty()),
            (self.nodes.forward, self.trail.forward.is_empty()),
        ] {
            doc.set_attr(button, "disabled", empty);
            doc.toggle_class(button, "dis", empty);
        }
    }
}

struct Column {
    node: NodeId,
    tiles: Vec<Tile>,
}

/// The share of the room a tile takes, its id and its pages.
type Kept = (f32, u32, Trail);

/// The tiles without their nodes, to build them again.
pub struct Layout {
    current: u32,
    next: u32,
    /// The share of each column, with its tiles.
    columns: Vec<(f32, Vec<Kept>)>,
}

pub struct Tiles {
    link: Link,
    app: NodeId,
    root: NodeId,
    /// Never empty, and no column is.
    columns: Vec<Column>,
    current: u32,
    /// The id of the next tile.
    next: u32,
}

impl Tiles {
    /// One tile with `page`, in `main`.
    pub fn mount(doc: &mut Document, app: NodeId, main: NodeId, link: &Link, page: Page) -> Self {
        let layout = Layout {
            current: 1,
            next: 2,
            columns: vec![(1.0, vec![(1.0, 1, page.into())])],
        };
        Self::restore(doc, app, main, link, layout)
    }

    pub fn restore(
        doc: &mut Document,
        app: NodeId,
        main: NodeId,
        link: &Link,
        layout: Layout,
    ) -> Self {
        let root = element(doc, main, Tag::Div, "tiles");
        doc.set_attr(root, "id", "tiles");
        let columns = layout
            .columns
            .into_iter()
            .map(|(width, tiles)| {
                let node = mount_column(doc, root, None, width);
                let tiles = tiles
                    .into_iter()
                    .map(|(height, id, trail)| {
                        let tile = Tile::mount(doc, node, None, link, id, trail);
                        set_grow(doc, tile.nodes.root, height);
                        tile
                    })
                    .collect();
                Column { node, tiles }
            })
            .collect();
        let tiles = Self {
            link: link.clone(),
            app,
            root,
            columns,
            current: layout.current,
            next: layout.next,
        };
        tiles.mark(doc);
        tiles
    }

    /// Takes the tiles out, before their nodes go.
    pub fn take(&mut self, doc: &Document) -> Layout {
        let columns = mem::take(&mut self.columns)
            .into_iter()
            .map(|column| {
                let tiles = column
                    .tiles
                    .into_iter()
                    .map(|tile| (grow(doc, tile.nodes.root), tile.id, tile.trail))
                    .collect();
                (grow(doc, column.node), tiles)
            })
            .collect();
        Layout {
            current: self.current,
            next: self.next,
            columns,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Tile> {
        self.columns.iter().flat_map(|column| &column.tiles)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Tile> {
        self.columns.iter_mut().flat_map(|column| &mut column.tiles)
    }

    pub fn len(&self) -> usize {
        self.columns.iter().map(|column| column.tiles.len()).sum()
    }

    /// The column and the row of the current tile.
    fn at(&self) -> (usize, usize) {
        self.columns
            .iter()
            .enumerate()
            .find_map(|(column, held)| {
                let row = held.tiles.iter().position(|tile| tile.id == self.current)?;
                Some((column, row))
            })
            .expect("the current tile is one of them")
    }

    pub fn current(&self) -> &Tile {
        let (column, row) = self.at();
        &self.columns[column].tiles[row]
    }

    pub fn current_mut(&mut self) -> &mut Tile {
        let (column, row) = self.at();
        &mut self.columns[column].tiles[row]
    }

    pub fn page(&self) -> &Page {
        &self.current().trail.page
    }

    /// The current tile shows its page anew.
    pub fn show(&mut self, doc: &mut Document) {
        let link = self.link.clone();
        self.current_mut().show(doc, &link);
    }

    /// Makes the tile `id` the current one; false when it is, or is gone.
    pub fn select(&mut self, doc: &mut Document, id: u32) -> bool {
        if id == self.current || !self.iter().any(|tile| tile.id == id) {
            return false;
        }
        self.current = id;
        self.mark(doc);
        true
    }

    /// The tile to go to instead of opening `page`: the current one, or for
    /// what is worked in, a task or the team's channel, any that shows it.
    pub fn showing(&self, page: &Page) -> Option<u32> {
        if self.page() == page {
            return Some(self.current);
        }
        matches!(page, Page::Task(_) | Page::Chat)
            .then(|| self.iter().find(|tile| tile.trail.page == *page))
            .flatten()
            .map(|tile| tile.id)
    }

    /// The tile next to the current one.
    pub fn toward(&self, toward: Toward) -> Option<u32> {
        let (column, row) = self.at();
        let beside = |column: usize| {
            let tiles = &self.columns.get(column)?.tiles;
            tiles.get(row).or_else(|| tiles.last())
        };
        let tile = match toward {
            Toward::Left => beside(column.checked_sub(1)?),
            Toward::Right => beside(column + 1),
            Toward::Up => self.columns[column].tiles.get(row.checked_sub(1)?),
            Toward::Down => self.columns[column].tiles.get(row + 1),
        };
        tile.map(|tile| tile.id)
    }

    /// Whether the current tile is large enough to be two.
    pub fn has_room(&self, doc: &mut Document, axis: Axis) -> bool {
        axis.size(doc, self.current().nodes.root) >= 2.0 * axis.least() + GAP
    }

    /// Gives half of the current tile to a new one with `page`, which becomes
    /// the current one.
    pub fn split(&mut self, doc: &mut Document, axis: Axis, page: Page) {
        let (column, row) = self.at();
        let id = self.next;
        self.next += 1;
        let link = &self.link;
        match axis {
            Axis::Across => {
                freeze(doc, self.root, axis);
                let half = halve(doc, self.columns[column].node);
                let before = self.columns.get(column + 1).map(|next| next.node);
                let node = mount_column(doc, self.root, before, half);
                let tile = Tile::mount(doc, node, None, link, id, page.into());
                let tiles = vec![tile];
                self.columns.insert(column + 1, Column { node, tiles });
            }
            Axis::Down => {
                let Column { node, tiles } = &mut self.columns[column];
                freeze(doc, *node, axis);
                let half = halve(doc, tiles[row].nodes.root);
                let before = tiles.get(row + 1).map(|next| next.nodes.root);
                let tile = Tile::mount(doc, *node, before, link, id, page.into());
                set_grow(doc, tile.nodes.root, half);
                tiles.insert(row + 1, tile);
            }
        }
        self.current = id;
        self.mark(doc);
    }

    /// Closes the current tile, unless it is the only one. Its neighbor takes
    /// its room and its place.
    pub fn close(&mut self, doc: &mut Document) {
        if self.len() == 1 {
            return;
        }
        let (column, row) = self.at();
        let alone = self.columns[column].tiles.len() == 1;
        let (gone, heir) = if alone {
            freeze(doc, self.root, Axis::Across);
            let gone = self.columns.remove(column).node;
            let heir = &self.columns[column.saturating_sub(1)];
            let tile = heir.tiles.get(row).unwrap_or(&heir.tiles[0]);
            self.current = tile.id;
            (gone, heir.node)
        } else {
            let Column { node, tiles } = &mut self.columns[column];
            freeze(doc, *node, Axis::Down);
            let gone = tiles.remove(row).nodes.root;
            let heir = &tiles[row.saturating_sub(1)];
            self.current = heir.id;
            (gone, heir.nodes.root)
        };
        let room = grow(doc, heir) + grow(doc, gone) + GAP;
        set_grow(doc, heir, room);
        doc.remove(gone);
        self.mark(doc);
    }

    /// Closes all but the current tile.
    pub fn close_others(&mut self, doc: &mut Document) {
        let (column, row) = self.at();
        let mut kept = self.columns.swap_remove(column);
        let tile = kept.tiles.swap_remove(row);
        for other in kept.tiles {
            doc.remove(other.nodes.root);
        }
        for other in self.columns.drain(..) {
            doc.remove(other.node);
        }
        self.columns.push(Column {
            node: kept.node,
            tiles: vec![tile],
        });
        self.mark(doc);
    }

    /// Brings the keyboard into the current tile.
    pub fn take_focus(&self, doc: &mut Document) {
        let TileNodes { root, view, .. } = self.current().nodes;
        let inside = doc
            .focused()
            .is_some_and(|node| node == root || doc.ancestors(node).any(|node| node == root));
        if !inside {
            doc.focus(view);
        }
    }

    /// Says in classes which tile is the current one, and which are at the
    /// window's corners, where its buttons are.
    fn mark(&self, doc: &mut Document) {
        doc.toggle_class(self.app, "many", self.len() > 1);
        let last = self.columns.len() - 1;
        for (column, held) in self.columns.iter().enumerate() {
            let current = held.tiles.iter().any(|tile| tile.id == self.current);
            doc.toggle_class(held.node, "cur", current);
            for (row, tile) in held.tiles.iter().enumerate() {
                let root = tile.nodes.root;
                doc.toggle_class(root, "cur", tile.id == self.current);
                doc.toggle_class(root, "lead", column == 0 && row == 0);
                doc.toggle_class(root, "trail", column == last && row == 0);
            }
        }
    }
}

/// The share of the room a tile or a column takes, kept on its node.
struct Grow(f32);

fn grow(doc: &Document, node: NodeId) -> f32 {
    doc.state::<Grow>(node).map_or(1.0, |grow| grow.0)
}

fn set_grow(doc: &mut Document, node: NodeId, share: f32) {
    doc.set_state(node, Grow(share));
    doc.set_style(node, format!("flex-grow: {share}"));
}

/// Makes the shares in `parent` the sizes they give now, so that one can
/// change without the others.
fn freeze(doc: &mut Document, parent: NodeId, axis: Axis) {
    for child in doc.children(parent).to_vec() {
        if !doc.has_class(child, "grip") {
            let size = axis.size(doc, child);
            set_grow(doc, child, size);
        }
    }
}

/// Takes half the room of `node`, which is frozen, for a new neighbor.
fn halve(doc: &mut Document, node: NodeId) -> f32 {
    let half = (grow(doc, node) - GAP) / 2.0;
    set_grow(doc, node, half);
    half
}

fn mount_column(doc: &mut Document, root: NodeId, before: Option<NodeId>, share: f32) -> NodeId {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "tile-col");
    doc.insert_before(root, node, before);
    set_grow(doc, node, share);
    mount_grip(doc, node, Axis::Across);
    node
}

/// Moves the edge between `node` and the one before it, whose sizes were
/// `sizes`, by `shift`.
fn slide(doc: &mut Document, axis: Axis, [before, node]: [NodeId; 2], sizes: [f32; 2], shift: f32) {
    let room = sizes[0] + sizes[1];
    let least = axis.least().min(room / 2.0);
    let size = (sizes[0] + shift).clamp(least, room - least);
    set_grow(doc, before, size);
    set_grow(doc, node, room - size);
}

/// Mounts the grip between `node` and the one before it; the first has none
/// to show. The arrows move the edge too, a double click makes both alike.
fn mount_grip(doc: &mut Document, node: NodeId, axis: Axis) {
    let grip = element(doc, node, Tag::Div, "grip");
    doc.set_attr(grip, "role", "separator");
    let orientation = match axis {
        Axis::Across => "vertical",
        Axis::Down => {
            doc.add_class(grip, "flat");
            "horizontal"
        }
    };
    doc.set_attr(grip, "aria-orientation", orientation);
    doc.set_attr(grip, "aria-label", text::RESIZE_TILE.get());
    doc.set_attr(grip, "tabindex", "0");

    // Freezes the row, and gives both sides of the edge with their sizes.
    let sides = move |doc: &mut Document| {
        let parent = doc.parent(node)?;
        let at = doc.children(parent).iter().position(|&n| n == node)?;
        let before = doc.children(parent)[at.checked_sub(1)?];
        if doc.has_class(before, "grip") {
            return None;
        }
        freeze(doc, parent, axis);
        Some(([before, node], [grow(doc, before), grow(doc, node)]))
    };
    type Held = (f32, [NodeId; 2], [f32; 2]);
    let held = Rc::new(Cell::new(None::<Held>));
    let from = held.clone();
    doc.on(grip, EventKind::PointerDown, move |doc, ev| {
        if ev.button != PointerButton::Primary {
            return;
        }
        ev.prevent();
        let Some((nodes, sizes)) = sides(doc) else {
            return;
        };
        let at = if axis == Axis::Across { ev.x } else { ev.y };
        from.set(Some((at, nodes, sizes)));
        doc.set_pointer_capture(grip);
        doc.add_class(grip, "dragging");
    });
    let from = held.clone();
    doc.on(grip, EventKind::PointerMove, move |doc, ev| {
        if let Some((start, nodes, sizes)) = from.get() {
            let at = if axis == Axis::Across { ev.x } else { ev.y };
            slide(doc, axis, nodes, sizes, at - start);
        }
    });
    let from = held.clone();
    doc.on(grip, EventKind::PointerUp, move |doc, _| {
        from.set(None);
        doc.remove_class(grip, "dragging");
    });
    doc.on(grip, EventKind::PointerCancel, move |doc, _| {
        doc.remove_class(grip, "dragging");
        if let Some((_, nodes, sizes)) = held.take() {
            slide(doc, axis, nodes, sizes, 0.0);
        }
    });
    doc.on(grip, EventKind::DblClick, move |doc, ev| {
        ev.stop();
        if let Some((nodes, sizes)) = sides(doc) {
            slide(doc, axis, nodes, sizes, (sizes[1] - sizes[0]) / 2.0);
        }
    });
    doc.on(grip, EventKind::KeyDown, move |doc, ev| {
        if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
            return;
        }
        let shift = match (axis, ev.key) {
            (Axis::Across, Some(Key::Left)) | (Axis::Down, Some(Key::Up)) => -STEP,
            (Axis::Across, Some(Key::Right)) | (Axis::Down, Some(Key::Down)) => STEP,
            _ => return,
        };
        ev.prevent();
        ev.stop();
        if let Some((nodes, sizes)) = sides(doc) {
            slide(doc, axis, nodes, sizes, shift);
        }
    });
}

#[cfg(test)]
mod tests {
    use brayer::{harness::Session, prelude::*};

    use crate::{
        Niuma,
        feed::testing::{node, open, run},
        ui::find_within,
    };

    /// The tiles on screen as `id:task`, the current one with a star.
    fn tiles(session: &mut Session<Niuma>) -> Vec<String> {
        let root = node(session, "tiles");
        let doc = session.app().ui();
        let mut found = Vec::new();
        for &column in doc.children(root) {
            for &tile in doc.children(column) {
                if !doc.has_class(tile, "tile") {
                    continue;
                }
                let id = doc
                    .attr(tile, "id")
                    .and_then(|id| id.text().map(String::from));
                let task = find_within(doc, tile, "task-page").is_some();
                let star = if doc.has_class(tile, "cur") { "*" } else { "" };
                let page = if task { ":task" } else { "" };
                found.push(format!("{}{page}{star}", id.expect("a tile has an id")));
            }
        }
        found
    }

    #[test]
    fn a_split_takes_the_next_page_and_a_press_moves_the_focus() {
        let mut session = open(760.0);
        run(
            &mut session,
            &["key cmd+d", "wait 100", "click \"#row-T-0012\"", "wait 300"],
        );
        assert_eq!(tiles(&mut session), ["tile-1", "tile-2:task*"]);
        run(&mut session, &["click \"#tile-1 #view\"", "wait 100"]);
        assert_eq!(tiles(&mut session), ["tile-1*", "tile-2:task"]);
        // The task is open already: its tile takes the focus.
        run(&mut session, &["click \"#row-T-0012\"", "wait 300"]);
        assert_eq!(tiles(&mut session), ["tile-1", "tile-2:task*"]);
        run(&mut session, &["key alt+cmd+ArrowLeft", "wait 100"]);
        assert_eq!(tiles(&mut session), ["tile-1*", "tile-2:task"]);
    }

    #[test]
    fn closing_tiles_ends_with_the_last_one() {
        let mut session = open(760.0);
        run(
            &mut session,
            &["key cmd+d", "wait 100", "key cmd+shift+d", "wait 100"],
        );
        assert_eq!(tiles(&mut session), ["tile-1", "tile-2", "tile-3*"]);
        run(&mut session, &["key cmd+w", "wait 100"]);
        assert_eq!(tiles(&mut session), ["tile-1", "tile-2*"]);
        run(&mut session, &["click \"#tile-2 #tile-close\"", "wait 100"]);
        assert_eq!(tiles(&mut session), ["tile-1*"]);
    }

    #[test]
    fn a_click_with_cmd_opens_beside_and_a_tile_too_small_is_not_split() {
        let mut session = open(760.0);
        run(&mut session, &["click \"#row-T-0012\" cmd", "wait 300"]);
        assert_eq!(tiles(&mut session), ["tile-1", "tile-2:task*"]);
        // The half of the window has no room for two more side by side.
        run(&mut session, &["key cmd+d", "wait 100"]);
        assert_eq!(tiles(&mut session).len(), 2);
    }

    #[test]
    fn a_phone_shows_the_current_tile_alone() {
        let mut session = open(760.0);
        run(
            &mut session,
            &["key cmd+d", "wait 100", "size 390 844", "wait 100"],
        );
        let [first, second] = ["tile-1", "tile-2"].map(|id| node(&mut session, id));
        let doc = session.app().ui();
        assert_eq!(doc.rect(first).raw().w, 0.0);
        assert_eq!(doc.rect(second).raw().w, 390.0);
    }

    #[test]
    fn github_takes_the_focus_and_closes_before_a_tile_does() {
        let mut session = open(760.0);
        run(
            &mut session,
            &[
                "size 1500 860",
                "click \"#row-T-0012\"",
                "wait 300",
                "click \"#fact-issue .task-link\"",
                "wait 300",
            ],
        );
        let app = node(&mut session, "app");
        assert!(session.app().ui().has_class(app, "on-github"));
        run(&mut session, &["click \".task-standing\"", "wait 100"]);
        assert!(!session.app().ui().has_class(app, "on-github"));
        run(&mut session, &["key alt+cmd+ArrowRight", "wait 100"]);
        assert!(session.app().ui().has_class(app, "on-github"));
        run(&mut session, &["key cmd+w", "wait 100"]);
        assert!(session.app().ui().has_class(app, "github-hidden"));
        assert_eq!(tiles(&mut session), ["tile-1:task*"]);
    }
}
