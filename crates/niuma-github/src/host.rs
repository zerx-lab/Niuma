//! The pane's state and what acts on it.
//!
//! Views and their handlers act on a [`Host`]: the document, the cache of
//! `gh` answers, the one block and its view. A handler has only the
//! document, so it queues what it asks for ([`defer`]); the queue runs once
//! the handler returned, the pane is drawn again, and the app's callbacks
//! are called with nothing of the pane borrowed, so they may call it back.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use brayer::window::Wake;
use stencil_hash::HashMap;
use stencil_i18n::{Locale, with_locale};
use stencil_ui::{Document, NodeId};

use crate::{
    DiffLayout, Options,
    block::GitHubBlock,
    github::{Acted, GitHub, target::Target},
    images::Images,
    menus::Menus,
    view::{self, GitHubView},
};

/// What a handler asked for.
type Task = Box<dyn FnOnce(&mut Host<'_>)>;

/// The panes mounted in a document, on its root, by id.
#[derive(Clone, Default)]
struct Panes(Rc<RefCell<HashMap<u64, Weak<Shared>>>>);

/// Everything of a pane but its document.
struct State {
    /// Which pane of the document this is.
    id: u64,
    /// The cache of answers.
    github: GitHub,
    /// The page shown and its history; none while nothing is.
    block: Option<GitHubBlock>,
    /// The mounted elements and each page's own state.
    view: GitHubView,
    /// Avatars and pictures.
    images: Images,
    /// The open menu or title field.
    menus: Menus,
    /// How diffs are drawn.
    diff: DiffLayout,
    /// The app's language, for rows built as they scroll into view.
    locale: fn() -> Locale,
    /// Addresses to hand the app once the state is free.
    opened: Vec<String>,
    /// The page and title the app last heard of.
    told: (Option<Target>, String),
    /// How the app last heard diffs are drawn.
    told_diff: DiffLayout,
    /// The cache's revision last drawn.
    drawn: u64,
}

impl State {
    /// What views act on, while a page shows and the pane is still in `ui`.
    fn host<'a>(&'a mut self, ui: &'a mut Document) -> Option<Host<'a>> {
        if !ui.contains(self.view.root()) {
            return None;
        }
        Some(Host {
            id: self.id,
            ui,
            github: &mut self.github,
            block: self.block.as_mut()?,
            view: &mut self.view,
            images: &self.images,
            menus: &mut self.menus,
            diff: &mut self.diff,
            locale: self.locale,
            opened: &mut self.opened,
            drawn: &mut self.drawn,
        })
    }

    /// Draws the pane, when a page shows.
    fn render(&mut self, ui: &mut Document) {
        if let Some(mut host) = self.host(ui) {
            host.render();
        }
    }
}

/// What views and their handlers act on.
pub(crate) struct Host<'a> {
    /// The pane, for [`defer`].
    pub id: u64,
    /// The document.
    pub ui: &'a mut Document,
    /// The cache of answers.
    pub github: &'a mut GitHub,
    /// The page shown and its history.
    pub block: &'a mut GitHubBlock,
    /// The mounted elements and each page's own state.
    pub view: &'a mut GitHubView,
    /// Avatars and pictures.
    pub images: &'a Images,
    /// The open menu or title field.
    pub menus: &'a mut Menus,
    /// How diffs are drawn.
    pub diff: &'a mut DiffLayout,
    /// The app's language ([`Options::locale`]), for what draws outside
    /// [`Pane::refresh`] and [`defer`]: rows built as they scroll into view.
    pub locale: fn() -> Locale,
    /// Addresses to hand the app once the state is free.
    opened: &'a mut Vec<String>,
    /// The cache's revision last drawn.
    drawn: &'a mut u64,
}

impl Host<'_> {
    /// Draws the pane: the views patch what changed.
    pub fn render(&mut self) {
        *self.drawn = self.github.rev;
        view::sync(self);
    }

    /// Opens `url` outside the pane, through the app.
    pub fn open_outside(&mut self, url: String) {
        self.opened.push(url);
    }
}

/// What a pane's handle shares.
struct Shared {
    /// What the app gave.
    options: Options,
    /// What handlers asked for since the last run.
    queue: RefCell<Vec<Task>>,
    /// Everything else.
    state: RefCell<State>,
}

/// One mounted view of GitHub with its history. Handles share it.
#[derive(Clone)]
pub struct Pane(Rc<Shared>);

/// Asks pane `id` to run `task` once the handler calling this returned, then
/// to draw again.
pub(crate) fn defer(doc: &mut Document, id: u64, task: impl FnOnce(&mut Host<'_>) + 'static) {
    let Some(shared) = doc
        .state::<Panes>(doc.root())
        .and_then(|panes| panes.0.borrow().get(&id).and_then(Weak::upgrade))
    else {
        return;
    };
    let mut queue = shared.queue.borrow_mut();
    let first = queue.is_empty();
    queue.push(Box::new(task));
    drop(queue);
    if first {
        let weak = Rc::downgrade(&shared);
        let body = doc.body();
        doc.after_for(body, 0.0, move |doc| {
            if let Some(shared) = weak.upgrade() {
                Pane(shared).drain(doc);
            }
        });
    }
}

impl Pane {
    /// Mounts an empty pane that fills `parent`.
    pub fn mount(doc: &mut Document, parent: NodeId, options: Options) -> Self {
        /// Ids for [`defer`], one per pane of the process.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let view = with_locale((options.locale)(), || view::mount(doc, parent, id));
        let images = Images::new(
            options.source == crate::Source::Gh,
            Some(options.open_image.clone()),
        );
        let state = State {
            id,
            github: GitHub::new(options.source.clone()),
            block: None,
            view,
            images,
            menus: Menus::default(),
            diff: options.diff,
            locale: options.locale,
            opened: Vec::new(),
            told: (None, String::new()),
            told_diff: options.diff,
            drawn: 0,
        };
        let shared = Rc::new(Shared {
            options,
            queue: RefCell::default(),
            state: RefCell::new(state),
        });
        let root = doc.root();
        let panes = doc.state::<Panes>(root).cloned().unwrap_or_else(|| {
            let panes = Panes::default();
            doc.set_state(root, panes.clone());
            panes
        });
        let mut list = panes.0.borrow_mut();
        list.retain(|_, pane| pane.strong_count() > 0);
        list.insert(id, Rc::downgrade(&shared));
        drop(list);
        Self(shared)
    }

    /// Runs `f` on the state in the app's language, then tells the app what
    /// came of it.
    fn run(&self, doc: &mut Document, f: impl FnOnce(&mut State, &mut Document)) {
        with_locale((self.0.options.locale)(), || {
            f(&mut self.0.state.borrow_mut(), doc)
        });
        let opened = std::mem::take(&mut self.0.state.borrow_mut().opened);
        for url in opened {
            (self.0.options.open_url)(doc, &url);
        }
        let changed = {
            let mut state = self.0.state.borrow_mut();
            let now = state.block.as_ref().map(|b| (&b.target, b.title.as_str()));
            let (target, title) = now.map_or((None, ""), |(target, title)| (Some(target), title));
            let changed = state.told.0.as_ref() != target || state.told.1 != title;
            if changed {
                state.told = (target.cloned(), title.to_owned());
            }
            changed
        };
        if changed {
            (self.0.options.changed)(doc);
        }
        let diff = {
            let mut state = self.0.state.borrow_mut();
            let diff = state.diff;
            (std::mem::replace(&mut state.told_diff, diff) != diff).then_some(diff)
        };
        if let Some(diff) = diff {
            (self.0.options.diff_changed)(doc, diff);
        }
    }

    /// Runs what handlers asked for, then draws once.
    fn drain(&self, doc: &mut Document) {
        if self.0.queue.borrow().is_empty() {
            return;
        }
        self.run(doc, |state, doc| {
            loop {
                let tasks = std::mem::take(&mut *self.0.queue.borrow_mut());
                if tasks.is_empty() {
                    break;
                }
                for task in tasks {
                    if let Some(mut host) = state.host(doc) {
                        task(&mut host);
                    }
                }
            }
            state.render(doc);
        });
    }

    /// Answers wake the window through `wake`; the app then calls
    /// [`Pane::refresh`].
    pub fn connect(&self, wake: Wake) {
        let mut state = self.0.state.borrow_mut();
        state.images.set_wake(wake.clone());
        state.github.set_wake(wake);
    }

    /// Shows `target`; the page before it goes on the history.
    pub fn open(&self, doc: &mut Document, target: Target) {
        self.run(doc, |state, doc| {
            match &mut state.block {
                Some(block) => {
                    if !block.navigate(target) {
                        return;
                    }
                }
                None => state.block = Some(GitHubBlock::new(target)),
            }
            state.render(doc);
        });
    }

    /// Takes what landed and draws what it changed.
    pub fn refresh(&self, doc: &mut Document) {
        self.run(doc, |state, doc| {
            // Nothing shown: what a change changed is not asked again.
            let acted = state.github.poll(doc.now, state.block.is_some());
            for Acted { act, result } in acted {
                view::report(doc, &act, result);
            }
            let pictures = state.images.poll(doc, state.view.root());
            if pictures || state.github.rev != state.drawn {
                state.render(doc);
            }
        });
    }

    /// Shows nothing, and asks GitHub nothing until the next [`Pane::open`].
    pub fn clear(&self, doc: &mut Document) {
        self.0.queue.borrow_mut().clear();
        self.run(doc, |state, doc| {
            state.block = None;
            state.menus.close(doc);
            state.view.clear(doc);
            state.images.release(doc);
        });
    }

    /// The page shown now; none after [`Pane::clear`] or before the first
    /// [`Pane::open`].
    pub fn target(&self) -> Option<Target> {
        let state = self.0.state.borrow();
        state.block.as_ref().map(|b| b.target.clone())
    }

    /// What the page shown is called; empty while nothing is.
    pub fn title(&self) -> String {
        let state = self.0.state.borrow();
        state.block.as_ref().map_or_default(|b| b.title.clone())
    }

    /// Whether an answer is still out.
    pub fn busy(&self) -> bool {
        self.0.state.borrow().github.busy()
    }
}
