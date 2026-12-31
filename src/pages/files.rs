//! The files in a task's workspace, read from the machine that has it: the
//! tree, also shown beside the task, and the page with one file open.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

use brayer::{
    icons::{Entry, Icon},
    kit::{IconButton, Tree, TreeAction, TreeHandle, TreeItem},
    ui::{Document, Event, EventKind, NodeId, Tag},
};
use niuma_core::{FileView, FolderView, Look, LookRequest, Seen};

use super::{Ctx, Page, View, automation::task_link};
use crate::{
    markdown::{Markdown, fenced},
    output,
    shell::{Intent, Link, set_about},
    state::{Changes, Command, Store},
    text,
    ui::{Shown, StateView, element, page_header, text_element},
};

/// The looks the page of `path` starts with: the folders down to it, and the
/// file.
pub fn looks(host: &str, task: &str, path: &str) -> Vec<Command> {
    let folders = std::iter::once("").chain(above(path));
    folders
        .map(|folder| Look::Folder {
            path: folder.to_owned(),
        })
        .chain([Look::File {
            path: path.to_owned(),
        }])
        .map(|look| ask(host, task, look))
        .collect()
}

pub fn ask(host: &str, task: &str, look: Look) -> Command {
    Command::Look(request(host, task, look))
}

pub fn request(host: &str, task: &str, look: Look) -> LookRequest {
    LookRequest {
        host: host.to_owned(),
        task: task.to_owned(),
        look,
    }
}

/// The folders `path` is in, the outermost first.
fn above(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Why a look shows nothing; none when it does.
pub fn trouble(seen: Option<&Result<Seen, String>>) -> Option<&str> {
    match seen? {
        Ok(Seen::Missing) => Some(text::FILE_MISSING.get()),
        Ok(Seen::Failed(why)) | Err(why) => Some(why),
        Ok(_) => None,
    }
}

/// The folders and files of a workspace. A folder is read when it opens.
pub struct FileTree {
    tree: TreeHandle,
    host: String,
    task: String,
    /// The folders that are open.
    open: Rc<RefCell<BTreeSet<String>>>,
    items: Vec<TreeItem>,
}

impl FileTree {
    /// `opens` is told of the file that was clicked, with the click unless the
    /// keyboard did it. The folders down to `shown` start open.
    pub fn mount(
        doc: &mut Document,
        parent: NodeId,
        link: &Link,
        (host, task): (&str, &str),
        shown: &str,
        opens: impl Fn(&mut Document, &str, Option<&Event>) + 'static,
    ) -> Self {
        let tree = Tree::default()
            .label(text::WORKSPACE_FILES.get())
            .mount(doc, parent);
        let open: BTreeSet<String> = above(shown).map(str::to_owned).collect();
        let open = Rc::new(RefCell::new(open));
        let opens = Rc::new(opens);

        // The tree says nothing of a click on the row that is chosen already,
        // and the arrows choose too, which must not open every file passed.
        let clicked = Rc::clone(&opens);
        doc.on(tree.root, EventKind::Click, move |doc, ev| {
            let node = doc
                .inclusive_ancestors(ev.target)
                .find(|&node| doc.has_class(node, "tree-node"));
            let Some(node) = node else { return };
            if doc.attr(node, "aria-expanded").is_some() {
                return;
            }
            let id = doc
                .attr(node, "data-id")
                .and_then(|id| Some(id.text()?.into_owned()));
            if let Some(id) = id.filter(|id| is_entry(id)) {
                clicked(doc, &id, Some(ev));
            }
        });
        let (link, held) = (link.clone(), Rc::clone(&open));
        let at = (host.to_owned(), task.to_owned());
        doc.on_action::<TreeAction>(tree.root, move |doc, action| {
            match action {
                TreeAction::Toggle(path, true) => {
                    held.borrow_mut().insert(path.clone());
                    let look = Look::Folder { path: path.clone() };
                    let command = ask(&at.0, &at.1, look);
                    link.send(doc, Intent::Ask(Box::new(command)));
                }
                TreeAction::Toggle(path, false) => {
                    held.borrow_mut().remove(path);
                }
                TreeAction::Activate(path) if is_entry(path) => opens(doc, path, None),
                TreeAction::Activate(_) | TreeAction::Select(_) => {}
            }
            true
        });
        Self {
            tree,
            host: host.to_owned(),
            task: task.to_owned(),
            open,
            items: Vec::new(),
        }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn node(&self) -> NodeId {
        self.tree.root
    }

    /// Reads the top and the open folders again.
    pub fn read(&self, doc: &mut Document, link: &Link) {
        let open = self.open.borrow().clone();
        for path in std::iter::once(String::new()).chain(open) {
            let command = ask(&self.host, &self.task, Look::Folder { path });
            link.send(doc, Intent::Ask(Box::new(command)));
        }
    }

    pub fn choose(&self, doc: &mut Document, path: &str) {
        self.tree.select(doc, Some(path));
    }

    pub fn draw(&mut self, doc: &mut Document, store: &Store) {
        let items = self.inside(store, "");
        if items != self.items {
            self.tree.set_items(doc, &items);
            self.items = items;
        }
    }

    /// What the folder `path` shows: its entries, or a line in their place.
    fn inside(&self, store: &Store, path: &str) -> Vec<TreeItem> {
        // No entry ends in a slash.
        let note = |words: &str| vec![TreeItem::new(format!("{path}/"), words)];
        let look = Look::Folder {
            path: path.to_owned(),
        };
        let seen = store.looks.get(&request(&self.host, &self.task, look));
        if let Some(why) = trouble(seen) {
            return note(why);
        }
        let Some(Ok(Seen::Folder(FolderView { entries, more }))) = seen else {
            return note(text::LOADING.get());
        };
        if entries.is_empty() {
            return note(text::FOLDER_EMPTY.get());
        }
        let mut items: Vec<TreeItem> = entries
            .iter()
            .map(|entry| {
                let path = if path.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{path}/{}", entry.name)
                };
                let item = TreeItem::new(path.clone(), entry.name.clone());
                if entry.folder {
                    let open = self.open.borrow().contains(&path);
                    item.icon(Icon::for_entry(&entry.name, Entry::Folder { open }))
                        .open(open)
                        .children(self.inside(store, &path))
                } else {
                    item.icon(Icon::for_entry(&entry.name, Entry::File { exec: false }))
                }
            })
            .collect();
        if *more > 0 {
            items.extend(note(&text::folder_more(*more)));
        }
        items
    }
}

/// Whether a row of the tree is a file or folder, not a line about them.
fn is_entry(id: &str) -> bool {
    !id.ends_with('/')
}

pub fn refresh_button(doc: &mut Document, parent: NodeId, id: &'static str) -> NodeId {
    let node = doc.mount_component::<IconButton>(
        parent,
        IconButton::default()
            .icon(Icon::Refresh)
            .label(text::WORKSPACE_REFRESH.get())
            .title(text::WORKSPACE_REFRESH.get()),
    );
    doc.set_attr(node, "id", id);
    node
}

struct Reader {
    node: NodeId,
    path: NodeId,
    about: NodeId,
    state_box: NodeId,
    state: StateView,
    markdown: Markdown,
    /// What it shows.
    shown: Option<(String, FileView)>,
}

impl Reader {
    fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let node = element(doc, parent, Tag::Div, "file-main");
        doc.set_attr(node, "id", "file-main");
        let head = element(doc, node, Tag::Div, "file-head");
        let path = element(doc, head, Tag::H2, "file-path");
        doc.set_attr(path, "id", "file-path");
        let about = element(doc, head, Tag::Span, "file-about");
        let state_box = element(doc, node, Tag::Div, "file-state");
        let state = StateView::mount(doc, state_box);
        let body = element(doc, node, Tag::Div, "file-body");
        doc.set_attr(body, "id", "file-body");
        let markdown = Markdown::mount(doc, body);
        Self {
            node,
            path,
            about,
            state_box,
            state,
            markdown,
            shown: None,
        }
    }

    fn draw(&mut self, doc: &mut Document, path: &str, seen: Option<&Result<Seen, String>>) {
        doc.set_text(self.path, path);
        let view = match seen {
            Some(Ok(Seen::File(view))) => Some(view),
            _ => None,
        };
        let about = view.map_or_else(String::new, |view| {
            let size = text::size(view.size);
            if view.cut && view.text.is_some() {
                text::file_cut(&size)
            } else {
                size
            }
        });
        doc.set_text(self.about, &about);
        let content = view.and_then(|view| view.text.as_deref());
        doc.set_attr(self.state_box, "hidden", content.is_some());
        let Some((view, content)) = view.zip(content) else {
            self.shown = None;
            self.markdown.set(doc, "");
            let shown = match (trouble(seen), view) {
                (Some(why), _) => Shown::Message {
                    icon: Icon::File,
                    title: text::FILE_UNSEEN.get().to_owned(),
                    body: why.to_owned(),
                },
                (None, Some(_)) => Shown::Message {
                    icon: Icon::File,
                    title: text::FILE_BINARY.get().to_owned(),
                    body: about,
                },
                (None, None) => Shown::Loading,
            };
            self.state.show(doc, shown);
            return;
        };
        let held = self.shown.as_ref();
        if held.is_some_and(|(held, shown)| held == path && shown == view) {
            return;
        }
        if held.is_none_or(|(held, _)| held != path) {
            doc.set_scroll(self.node, 0.0, 0.0);
        }
        self.markdown
            .set(doc, &fenced(output::extension(path), content));
        self.shown = Some((path.to_owned(), view.clone()));
    }
}

pub struct Files {
    host: String,
    task: String,
    /// The open file.
    path: Rc<RefCell<String>>,
    title: NodeId,
    root: NodeId,
    tree: Rc<RefCell<FileTree>>,
    reader: Reader,
}

impl Files {
    pub fn mount(
        doc: &mut Document,
        bar: NodeId,
        view: NodeId,
        link: &Link,
        (host, task, path): (&str, &str, &str),
    ) -> Self {
        let header = page_header(doc, bar, name(path));
        doc.set_text(header.meta, &format!("{task} · {host}"));
        let open = task_link(doc, header.actions, link);
        doc.set_attr(open, "id", "file-task");
        doc.set_attr(open, "data-task", task.to_owned());
        doc.set_text(open, &text::report_open_task(task));
        let again = refresh_button(doc, header.actions, "file-refresh");

        let root = element(doc, view, Tag::Div, "files");
        let side = element(doc, root, Tag::Div, "file-side");
        doc.set_attr(side, "id", "file-tree");
        let held = Rc::new(RefCell::new(path.to_owned()));
        let (chosen, sender) = (Rc::clone(&held), link.clone());
        let at = (host.to_owned(), task.to_owned());
        let opens = move |doc: &mut Document, path: &str, ev: Option<&Event>| {
            if ev.is_some_and(|ev| ev.mods.primary) {
                let page = Page::File {
                    host: at.0.clone(),
                    task: at.1.clone(),
                    path: path.to_owned(),
                };
                let beside = Intent::Beside(Box::new(Intent::Open(page)));
                sender.send(doc, beside);
                return;
            }
            path.clone_into(&mut chosen.borrow_mut());
            let look = Look::File {
                path: path.to_owned(),
            };
            sender.send(doc, Intent::Ask(Box::new(ask(&at.0, &at.1, look))));
            sender.send(doc, Intent::Redraw);
        };
        let tree = FileTree::mount(doc, side, link, (host, task), path, opens);
        let tree = Rc::new(RefCell::new(tree));
        let reader = Reader::mount(doc, root);

        let (sender, chosen, shared) = (link.clone(), Rc::clone(&held), Rc::clone(&tree));
        let at = (host.to_owned(), task.to_owned());
        doc.on(again, EventKind::Click, move |doc, _| {
            let path = chosen.borrow().clone();
            let command = ask(&at.0, &at.1, Look::File { path });
            sender.send(doc, Intent::Ask(Box::new(command)));
            shared.borrow().read(doc, &sender);
        });
        Self {
            host: host.to_owned(),
            task: task.to_owned(),
            path: held,
            title: header.title,
            root,
            tree,
            reader,
        }
    }
}

impl View for Files {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if !changes.is_empty() && !changes.any(Changes::WORKSPACE | Changes::STATUS) {
            return;
        }
        let project = ctx.store.task(&self.task).and_then(|t| t.project.clone());
        set_about(doc, self.root, Some(&self.task), project.as_deref());
        let path = self.path.borrow().clone();
        doc.set_text(self.title, name(&path));
        // The handlers borrow it too, but never while the page is drawn.
        let mut tree = self.tree.borrow_mut();
        tree.draw(doc, ctx.store);
        tree.choose(doc, &path);
        let look = Look::File { path: path.clone() };
        let seen = ctx.store.looks.get(&request(&self.host, &self.task, look));
        self.reader.draw(doc, &path, seen);
    }
}

/// `path` as a row says it: its name, then the folder it is in.
pub fn path_row(doc: &mut Document, parent: NodeId, path: &str) {
    text_element(doc, parent, Tag::Span, "file-name", name(path));
    if let Some((folder, _)) = path.rsplit_once('/') {
        text_element(doc, parent, Tag::Span, "file-folder", folder);
    }
}
