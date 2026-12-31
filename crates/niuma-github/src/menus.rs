//! The menus the views open (from a toolbar or title button, or at a
//! secondary press) and the field a title is edited in.

use stencil_i18n::tr;
use stencil_kit::{InlineEdit, InlineEditAction, Menu, MenuHandle, MenuItem};
use stencil_ui::{
    Document, NodeId, Sheet,
    placement::{Overflow, Side},
    sheet,
    top_layer::{Anchor, AnchorPlacement, AnchorSizing, InputTrap, KeyScope, LayerTier},
    ui,
};
use tern_icons::Icon;

use crate::{
    github::{Act, Repo, query::Edit, target::Target},
    host::{Host, defer},
    view,
};

/// The title field's look.
pub(crate) const SHEET: Sheet = sheet!("../styles/rename.css");

/// What is open over the pane.
#[derive(Default)]
pub(crate) struct Menus {
    /// The open menu.
    menu: Option<MenuHandle>,
    /// The button that opened it, whose next press closes it.
    invoker: Option<NodeId>,
    /// The open title field.
    rename: Option<NodeId>,
}

impl Menus {
    /// Closes whatever is open.
    pub fn close(&mut self, doc: &mut Document) {
        self.invoker = None;
        if let Some(menu) = self.menu.take() {
            menu.close(doc);
        }
        if let Some(root) = self.rename.take()
            && doc.contains(root)
        {
            doc.retire_top_layer(root);
            doc.remove(root);
        }
    }
}

/// Opens `items` with the top-left corner at viewport (`x`, `y`), kept on
/// screen; replaces any open menu.
pub(crate) fn open_at(app: &mut Host<'_>, x: f32, y: f32, items: Vec<MenuItem>) -> MenuHandle {
    app.menus.close(app.ui);
    let handle = Menu::default().items(items).open_at(app.ui, x, y);
    app.menus.menu = Some(handle);
    app.ui.set_layer_light_dismiss(handle.root, None);
    handle
}

/// Opens `items` under toggle control `anchor`, left-aligned with it; a
/// second press of `anchor` closes the menu instead.
pub(crate) fn toggle_below(app: &mut Host<'_>, anchor: NodeId, items: Vec<MenuItem>) {
    let open =
        app.menus.invoker == Some(anchor) && app.menus.menu.is_some_and(|m| m.is_open(app.ui));
    app.menus.close(app.ui);
    if open || !app.ui.contains(anchor) {
        return;
    }
    let r = app.ui.rect_now(anchor).raw();
    // The control reads as pressed while its menu shows.
    let marked = app.ui.attr(anchor, "aria-expanded").is_none();
    if marked {
        app.ui.set_attr(anchor, "aria-expanded", "true");
    }
    let handle = Menu::default()
        .items(items)
        .invoker(anchor)
        .on_close(move |doc: &mut Document| {
            if marked && doc.contains(anchor) {
                doc.remove_attr(anchor, "aria-expanded");
            }
        })
        .open_at(app.ui, r.x, r.bottom() + 4.0);
    app.menus.menu = Some(handle);
    app.menus.invoker = Some(anchor);
    app.ui.set_layer_light_dismiss(handle.root, Some(anchor));
    app.ui.set_layer_anchor_sizing(
        handle.root,
        Some(AnchorPlacement {
            anchor: Anchor::Node(anchor),
            prefer: Side::Below,
            gap: 4.0,
            margin: 6.0,
        }),
        AnchorSizing::Fixed(Overflow::Flip),
    );
}

/// A secondary press on link `url`: open it here or in the browser, or
/// copy it.
pub(crate) fn link_menu(app: &mut Host<'_>, x: f32, y: f32, url: String) {
    let id = app.id;
    let here = Target::parse(&url);
    let item = |label: std::borrow::Cow<'static, str>, icon, run: Box<dyn Fn(&mut Host<'_>)>| {
        let run = std::rc::Rc::new(run);
        MenuItem::new(label).lead(icon).on_click(move |doc| {
            let run = std::rc::Rc::clone(&run);
            defer(doc, id, move |app| run(app));
        })
    };
    let mut items = Vec::new();
    let outside = url.clone();
    if let Some(target) = here {
        items.push(item(
            tr!("core.menus.open_link"),
            Icon::Globe,
            Box::new(move |app| view::navigate(app, target.clone())),
        ));
        items.push(item(
            tr!("core.menus.open_link_in_browser"),
            Icon::Open,
            Box::new(move |app| app.open_outside(outside.clone())),
        ));
    } else {
        items.push(item(
            tr!("core.menus.open_link"),
            Icon::Open,
            Box::new(move |app| view::open_url(app, &outside, false)),
        ));
    }
    items.push(
        MenuItem::new(tr!("core.menus.copy_link"))
            .lead(Icon::Link)
            .on_click(move |doc| doc.copy(url.clone())),
    );
    open_at(app, x, y, items);
}

/// A secondary press on selected text `text`: copy it.
pub(crate) fn copy_menu(app: &mut Host<'_>, x: f32, y: f32, text: String) {
    let copy = MenuItem::new(tr!("core.menus.copy"))
        .lead(Icon::Copy)
        .on_click(move |doc| doc.copy(text.clone()));
    open_at(app, x, y, vec![copy]);
}

/// Opens the title field under `anchor` (a page's Edit title) for pull
/// request (`pull`) or issue `number` of `repo`, holding `current`; ↵
/// retitles it on GitHub.
pub(crate) fn rename(
    app: &mut Host<'_>,
    anchor: NodeId,
    current: &str,
    repo: Repo,
    number: u64,
    pull: bool,
) {
    app.menus.close(app.ui);
    if !app.ui.contains(anchor) {
        return;
    }
    let id = app.id;
    let title = tr!("github.more.save_title");
    let blank = tr!("github.more.title");
    let ui = &mut *app.ui;
    let (mut row, mut field) = (NodeId::default(), NodeId::default());
    let body = ui.body();
    let pop = ui!(retain ui, body =>
        <div class="pop gh-rename" role="dialog" aria-label={title.clone()}>
            <div class="gh-rename-row" ref={&mut row}>
                <i:pen/>
                <div class="gh-rename-slot" ref={&mut field}></div>
                <span class="gh-rename-act">{title.clone()}</span>
            </div>
        </div>
    );
    let edit = ui.mount_component::<InlineEdit>(
        field,
        InlineEdit::default()
            .value(current)
            .label(title)
            .class("gh-rename-in"),
    );
    ui.set_attr(edit, "placeholder", blank);
    ui.on_action::<InlineEditAction>(edit, move |doc, act| {
        match act {
            InlineEditAction::Commit(name) => {
                let (name, repo) = (name.trim().to_owned(), repo.clone());
                defer(doc, id, move |app| {
                    app.menus.close(app.ui);
                    // GitHub takes no blank title.
                    if !name.is_empty() {
                        view::act(
                            app,
                            Act::Edit {
                                repo,
                                number,
                                pull,
                                edit: Edit::Title(name),
                            },
                        );
                    }
                });
            }
            InlineEditAction::Blur(_) | InlineEditAction::Cancel => {
                defer(doc, id, move |app| {
                    // A retiring editor's blur must not close its replacement.
                    if app.menus.rename == Some(pop) {
                        app.menus.close(app.ui);
                    }
                });
            }
            InlineEditAction::Input(_) | InlineEditAction::Move(..) => {}
        }
        true
    });
    app.menus.rename = Some(pop);
    ui.show_top_layer(pop, LayerTier::Popover, InputTrap::None);
    ui.set_layer_key_scope(pop, KeyScope::Local);
    ui.set_layer_light_dismiss(pop, None);
    ui.on_layer_dismiss(pop, move |doc| {
        defer(doc, id, move |app| {
            if app.menus.rename == Some(pop) {
                app.menus.close(app.ui);
            }
        });
    });
    ui.set_layer_anchor_sizing(
        pop,
        Some(AnchorPlacement {
            anchor: Anchor::Node(anchor),
            prefer: Side::Below,
            gap: 6.0,
            margin: 8.0,
        }),
        AnchorSizing::Fixed(Overflow::Flip),
    );
}
