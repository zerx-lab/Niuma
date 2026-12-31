//! The frame around the pages: the sidebar (a drawer on a narrow window), the
//! tiles the pages are in, GitHub beside them, the command palette, the dialogs
//! for new work, and the flow of changes from the backend into the views.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use brayer::{
    base::LinkOpen,
    icons::{AnyIcon, Icon},
    kit::{
        Dialog, DialogHandle, DialogSize, FieldAction, FieldHandle, IconButton, Menu, MenuItem,
        Palette, PaletteAfter, PaletteHandle, PaletteRow, PaletteSource, Scrollbar, Segmented,
        SegmentedAction, Select, SelectOption, TextArea, TextAreaHandle, TextField, Theme,
        ToastLevel, toast_level,
    },
    ui::{Document, Event, EventKind, Handle, Key, NodeId, ScrollBehavior, Tag, css::Length, ui},
    window::{Wake, system::Notification},
};
use jiff::{SignedDuration, Timestamp, civil, tz::TimeZone};
use niuma_core::{
    DecisionView, Hold, Language, NewTask, Op, Priority, Project, RestMode, RestOverride,
    TaskState, TaskView, rest,
    store::{is_slug, slugify},
};
use niuma_github::{DiffLayout, Repo, Source as GitHubSource, Target};
use serde::{Deserialize, Serialize};

use crate::{
    access::{Access, Alerts, Permission},
    carry::{self, Cargo},
    feed::PickFiles,
    github::Split,
    lightbox,
    markdown::CommitLink,
    notify::{self, Notifier},
    pages::{Ctx, Mode, Page, board::Grouping, settings::Section},
    panels::{self, Panel, Resize},
    state::{self, Backend, Changes, Command, Connection, Group, Message, Store},
    text,
    tiles::{Axis, Tiles, Toward},
    ui::{
        Dot, Keyed, clock, element, hold_text, project_dot, seconds_since, set_project_color,
        set_state_dot, state_dot, text_element,
    },
};

/// Under this width the sidebar is a drawer; `shell.css` says the same.
pub const NARROW: f32 = 760.0;
/// How often relative times are written again.
const CLOCK_MS: f64 = 30_000.0;
/// The hour `休息到明早` ends at, when the default rest hours end.
const MORNING_HOUR: i8 = 9;
/// What scrolls and has no scrollbar of its own.
const SCROLLERS: &str = ".view, .side-nav, .inbox, .board-scroll, .tasks-scroll, .task-facts, \
                         .auto-body, .report-list, .report-main, .file-side, .file-main, \
                         .section-scroll";

/// What the owner asks of the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    Open(Page),
    /// Opens the page a card is on, at the card with this id.
    OpenCard(Page, String),
    /// Carries this out in a new tile, when it opens a page.
    Beside(Box<Intent>),
    /// Gives half of the current tile to a new one, where its page is chosen.
    SplitTile(Axis),
    /// Puts what was dragged at this side of the tile with this id, or, with
    /// none, in its place.
    Drop(Cargo, u32, Option<Toward>),
    /// Closes the current tile, or GitHub when that has the focus.
    CloseTile,
    /// The tile with this id is the current one.
    FocusTile(u32),
    FocusGitHub,
    /// Goes to what is next to the current tile.
    FocusToward(Toward),
    /// Opens the overview, or a project by slug, in the view it was left in.
    Visit(Option<String>),
    /// Shows the work of the overview or the project on screen in this view.
    View(Mode),
    /// Makes the columns of the overview's board this way.
    Group(Grouping),
    Back,
    Forward,
    ToggleSidebar,
    /// Shows or hides what is known of a task beside its page.
    ToggleFacts,
    /// What the grip on a panel's edge asks for.
    Resize(Panel, Resize),
    CloseDrawer,
    Palette,
    /// With the project the dialog starts on: a slug, empty for none, or what
    /// the current page belongs to.
    NewTask(Option<String>),
    NewProject,
    /// The open dialog's primary action.
    Submit,
    /// Folds or unfolds a sidebar group.
    Fold(String),
    /// Shows or hides a group's finished tasks.
    More(String),
    RestMenu(NodeId),
    Rest(RestChoice),
    /// Asks until what time to rest.
    RestUntil,
    ThemeMenu(NodeId),
    Theme(ThemeChoice),
    /// Sends a command to the backend, for a page.
    Ask(Box<Command>),
    /// Updates the page again, after it changed something of its own.
    Redraw,
    /// Opens an address: a page of GitHub beside this one, any other in the
    /// system's browser.
    OpenUrl(String),
    /// Opens an address in the system's browser.
    Browse(String),
    /// Opens a commit a text names by its hash alone, with the task and the
    /// project the text belongs to.
    OpenCommit {
        link: CommitLink,
        task: Option<String>,
        project: Option<String>,
    },
    CloseGitHub,
    /// Gives GitHub all the room, or the page its part back.
    ExpandGitHub,
    /// GitHub shows another page, or knows its title now.
    GitHubChanged,
    /// Diffs are to be drawn this way, also the next time.
    GitHubDiff(DiffLayout),
    /// Lets the owner choose files for the composer at this node.
    PickFiles(NodeId),
    /// Opens what the clicked notification with this id is about.
    OpenNotification(String),
    /// Turns the notifications of this machine on, which may ask the owner for
    /// the system's permission, or off.
    Notifications(bool),
    TestNotification,
    /// Opens the system's settings of this app's notifications.
    NotificationSettings,
}

/// Asks for an address in the system's browser, from where a link is.
pub struct Browse(pub String);

/// The attribute with the id of the task (or card) what is in an element is
/// about, and the one with its project.
pub const ABOUT_TASK: &str = "data-about-task";
pub const ABOUT_PROJECT: &str = "data-about-project";

/// Says on `node` which work what is in it is about; the page's own when it
/// does not say.
pub fn set_about(doc: &mut Document, node: NodeId, task: Option<&str>, project: Option<&str>) {
    for (name, about) in [(ABOUT_TASK, task), (ABOUT_PROJECT, project)] {
        match about {
            Some(about) => doc.set_attr(node, name, about.to_owned()),
            None => doc.remove_attr(node, name),
        }
    }
}

/// What only the window can ask of the system.
pub enum Request {
    Notify(Notification),
    NotificationSettings,
    OpenUrl(String),
    /// Answered with `Incoming::Paths` on the node.
    PickFiles(NodeId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestChoice {
    Hour,
    Morning,
    Until(Timestamp),
    Resume,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

/// How the frame was left, kept in a file on this machine.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    theme: ThemeChoice,
    sidebar_hidden: bool,
    facts_hidden: bool,
    /// The widths the panels were dragged to; none is the default.
    sidebar_width: Option<f32>,
    facts_width: Option<f32>,
    github_width: Option<f32>,
    reports_width: Option<f32>,
    github_diff: DiffLayout,
    folded: BTreeSet<String>,
    read: BTreeMap<String, Timestamp>,
    /// The language of the settings last heard, for the next first frame.
    language: Option<Language>,
    /// The view the overview was left in.
    overview: Mode,
    /// The view each project was left in, by slug.
    views: BTreeMap<String, Mode>,
    /// How the overview's board makes its columns.
    board: Grouping,
    /// Whether the owner turned notifications on for this machine.
    notifications: bool,
}

impl Prefs {
    fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let part = path.with_extension("part");
        std::fs::write(&part, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(part, path)
    }

    /// Whether a panel was closed; GitHub starts closed every time, and the
    /// list of reports never closes.
    fn hidden(&mut self, panel: Panel) -> Option<&mut bool> {
        match panel {
            Panel::Sidebar => Some(&mut self.sidebar_hidden),
            Panel::Facts => Some(&mut self.facts_hidden),
            Panel::GitHub | Panel::Reports => None,
        }
    }

    fn width(&mut self, panel: Panel) -> &mut Option<f32> {
        match panel {
            Panel::Sidebar => &mut self.sidebar_width,
            Panel::Facts => &mut self.facts_width,
            Panel::GitHub => &mut self.github_width,
            Panel::Reports => &mut self.reports_width,
        }
    }
}

/// The shell and the intents that arrived while it was busy.
struct Hub {
    shell: RefCell<Shell>,
    queue: RefCell<VecDeque<Intent>>,
}

impl Hub {
    fn drain(&self, doc: &mut Document) {
        // A handler that runs while the shell changes the document leaves its
        // intent to the loop already running.
        let Ok(mut shell) = self.shell.try_borrow_mut() else {
            return;
        };
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some(intent) = next else { break };
            shell.handle(doc, intent);
        }
    }
}

/// What event handlers hold to reach the shell.
#[derive(Clone)]
pub struct Link(Weak<Hub>);

impl Link {
    /// One without a shell: what is sent goes nowhere.
    #[cfg(test)]
    pub fn nowhere() -> Self {
        Self(Weak::new())
    }

    pub fn send(&self, doc: &mut Document, intent: Intent) {
        if let Some(hub) = self.0.upgrade() {
            hub.queue.borrow_mut().push_back(intent);
            hub.drain(doc);
        }
    }

    /// Follows a link clicked with `ev`: with ⌘ into a new tile.
    pub fn go(&self, doc: &mut Document, ev: &Event, intent: Intent) {
        let intent = if ev.mods.primary {
            Intent::Beside(Box::new(intent))
        } else {
            intent
        };
        self.send(doc, intent);
    }
}

/// The mounted shell, as the window drives it.
pub struct Frame(Rc<Hub>);

impl Frame {
    /// Builds the frame into `doc`. `prefs` is where its own choices are kept;
    /// none keeps them for this run only. It starts in the language it was
    /// left in, else in `language`, until the settings say theirs.
    pub fn mount(
        doc: &mut Document,
        backend: Box<dyn Backend>,
        prefs: Option<PathBuf>,
        language: Language,
        access: Access,
        github: GitHubSource,
    ) -> Self {
        Self(Rc::new_cyclic(|hub| Hub {
            shell: RefCell::new(Shell::mount(
                doc,
                Link(hub.clone()),
                backend,
                prefs,
                language,
                access,
                github,
            )),
            queue: RefCell::default(),
        }))
    }

    pub fn connect(&self, wake: Wake) {
        let mut shell = self.0.shell.borrow_mut();
        shell.access.connect(wake.clone());
        shell.split.connect(wake.clone());
        shell.wake = Some(wake.clone());
        shell.backend.connect(wake);
    }

    /// The owner is back, maybe from the system's settings.
    pub fn focused(&self) {
        self.0.shell.borrow().access.refresh();
    }

    /// Takes what the window has to ask of the system.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.0.shell.borrow_mut().requests)
    }

    /// Carries out an intent from outside the document.
    pub fn send(&self, doc: &mut Document, intent: Intent) {
        Link(Rc::downgrade(&self.0)).send(doc, intent);
    }

    /// Takes the system's appearance, shown unless a theme was chosen.
    pub fn follow(&self, doc: &mut Document, dark: bool) {
        let mut shell = self.0.shell.borrow_mut();
        shell.system_dark = dark;
        shell.apply_theme(doc);
    }

    /// The height of a title bar whose middle is that of the bar's first row,
    /// which is where the traffic lights go.
    #[cfg_attr(target_os = "android", allow(dead_code, reason = "no title bar"))]
    pub fn titlebar_height(&self, doc: &mut Document) -> f64 {
        let shell = self.0.shell.borrow();
        // On a phone the bar may have a second row, so the button is measured,
        // which only one tile shows; signed out there is none.
        let button = shell
            .tiles
            .iter()
            .map(|tile| doc.rect(tile.nodes.toggle).raw())
            .find(|button| button.h > 0.0);
        let row = button.unwrap_or_else(|| doc.rect(shell.tiles.current().nodes.bar).raw());
        f64::from(row.center().y * 2.0)
    }

    /// Advances to the app's time `now_ms`.
    pub fn tick(&self, doc: &mut Document, now_ms: f64) {
        {
            let mut shell = self.0.shell.borrow_mut();
            shell.now_ms = now_ms;
            shell.pump(doc);
        }
        self.0.drain(doc);
    }

    /// Applies what the backend queued before it woke the window.
    pub fn refresh(&self, doc: &mut Document) {
        {
            let mut shell = self.0.shell.borrow_mut();
            shell.pump(doc);
            shell.split.refresh(doc);
        }
        self.0.drain(doc);
    }
}

/// The fields of the open dialog.
enum Form {
    Task {
        title: FieldHandle,
        details: TextAreaHandle,
        project: NodeId,
        priority: Rc<Cell<Priority>>,
    },
    Project {
        name: FieldHandle,
        slug: FieldHandle,
        repo: FieldHandle,
    },
    RestUntil {
        time: FieldHandle,
    },
}

struct Shell {
    link: Link,
    backend: Box<dyn Backend>,
    store: Store,
    prefs: Prefs,
    prefs_path: Option<PathBuf>,
    system_dark: bool,
    now_ms: f64,
    now: Timestamp,
    /// When relative times are written next.
    clock_at: f64,
    /// When the latest timer asked for is due.
    timer_at: f64,
    app: NodeId,
    tiles: Tiles,
    sidebar: Sidebar,
    split: Split,
    /// GitHub has the focus and not the current tile.
    on_github: bool,
    /// Where the split asks GitHub.
    github: GitHubSource,
    wake: Option<Wake>,
    palette: PaletteHandle,
    entries: Entries,
    dialog: Option<(DialogHandle, Form)>,
    /// The width the held edge of a panel was dragged to, before any limit.
    dragged: Option<f32>,
    /// The tasks whose transcripts are watched.
    watched: BTreeSet<String>,
    /// The cards that waited at the last status; none before the first.
    cards: Option<BTreeSet<String>>,
    notifier: Notifier,
    access: Access,
    requests: Vec<Request>,
}

impl Shell {
    fn mount(
        doc: &mut Document,
        link: Link,
        backend: Box<dyn Backend>,
        prefs_path: Option<PathBuf>,
        language: Language,
        access: Access,
        github: GitHubSource,
    ) -> Self {
        let mut store = Store::default();
        let (mut prefs, unreadable) = match prefs_path.as_deref().map(Prefs::load) {
            Some(Ok(prefs)) => (prefs, None),
            Some(Err(error)) => (Prefs::default(), Some(error)),
            None => (Prefs::default(), None),
        };
        text::set_language(prefs.language.unwrap_or(language));
        store.failure = unreadable.map(|error| text::labeled(text::PREFS_UNREADABLE.get(), error));
        store.read.clone_from(&prefs.read);

        // What hangs on the body is registered once; the rest is built again
        // when the language changes.
        let body = doc.body();
        shortcuts(doc, &link);
        Scrollbar::adopt(doc, body, SCROLLERS);
        let opens = link.clone();
        doc.on_action::<LinkOpen>(body, move |doc, open| {
            opens.send(doc, Intent::OpenUrl(open.href.clone()));
            true
        });
        let browses = link.clone();
        doc.on_action::<Browse>(body, move |doc, browse| {
            browses.send(doc, Intent::Browse(browse.0.clone()));
            true
        });
        let commits = link.clone();
        doc.on_action::<CommitLink>(body, move |doc, link| {
            let held = |name: &str| {
                let holder = doc.closest(link.node, &format!("[{name}]"))?;
                Some(doc.attr(holder, name)?.text()?.into_owned())
            };
            let (task, project) = (held(ABOUT_TASK), held(ABOUT_PROJECT));
            let link = link.clone();
            commits.send(
                doc,
                Intent::OpenCommit {
                    link,
                    task,
                    project,
                },
            );
            true
        });
        let picks = link.clone();
        doc.on_action::<PickFiles>(body, move |doc, pick| {
            picks.send(doc, Intent::PickFiles(pick.0));
            true
        });

        let app = element(doc, body, Tag::Div, "app");
        doc.set_attr(app, "id", "app");
        for panel in Panel::ALL {
            set_width(doc, app, panel, *prefs.width(panel));
            let hidden = prefs
                .hidden(panel)
                .map_or(panel == Panel::GitHub, |hidden| *hidden);
            doc.toggle_class(app, panel.hidden_class(), hidden);
        }
        let entries = Entries::default();
        let (main, sidebar, palette) = build(doc, &link, app, &entries);
        let page = Page::Overview(prefs.overview);
        let mut backend = backend;
        for command in page.load() {
            backend.send(command);
        }
        let tiles = Tiles::mount(doc, app, main, &link, page);
        let split = Split::mount(doc, main, &link, github.clone(), prefs.github_diff);
        let now = backend.now(0.0);
        let mut shell = Self {
            link,
            backend,
            store,
            prefs,
            prefs_path,
            system_dark: false,
            now_ms: 0.0,
            now,
            clock_at: 0.0,
            timer_at: 0.0,
            app,
            tiles,
            sidebar,
            split,
            on_github: false,
            github,
            wake: None,
            palette,
            entries,
            dialog: None,
            dragged: None,
            watched: BTreeSet::new(),
            cards: None,
            notifier: Notifier::new(now),
            access,
            requests: Vec::new(),
        };
        shell.render(doc, Changes::default());
        // What the backend can answer at once shows in the first frame.
        shell.pump(doc);
        shell
    }

    /// Takes the backend's messages and shows what they changed.
    fn pump(&mut self, doc: &mut Document) {
        let mut changes = Changes::default();
        for message in self.backend.poll(self.now_ms) {
            if matches!(message, Message::SettingsChanged) {
                self.backend.send(Command::LoadSettings);
            }
            changes |= self.store.apply(message);
        }
        self.now = self.backend.now(self.now_ms);
        if self.now_ms >= self.clock_at {
            self.clock_at = self.now_ms + CLOCK_MS;
            changes |= Changes::CLOCK;
        }
        if changes.any(Changes::STATUS) {
            self.unfold_new_cards(doc);
        }
        if changes.any(Changes::CONNECTION) && self.switch_login(doc) {
            self.show(doc);
        }
        self.follow_language(doc);
        // The login page says its failures itself, next to the field.
        if *self.tiles.page() != Page::Login
            && let Some(failure) = self.store.failure.take()
        {
            toast_level(doc, ToastLevel::Error, text::FAILED.get(), &failure);
        }
        if !changes.is_empty() {
            self.render(doc, changes);
            self.store.failure = None;
        }
        self.hear_access(doc);
        if changes.any(Changes::STATUS | Changes::FEED | Changes::SETTINGS) {
            let told = self
                .notifier
                .collect(&self.store, doc.window_focused(), self.now);
            // What arrives while they are off is passed over, not kept.
            if self.alerts().on {
                self.requests.extend(told.into_iter().map(Request::Notify));
            }
        }
        self.schedule(doc);
    }

    fn alerts(&self) -> Alerts {
        let permission = self.access.permission();
        Alerts {
            on: self.prefs.notifications
                && matches!(permission, Permission::Granted | Permission::Unknown),
            asking: self.access.asking(),
            permission,
        }
    }

    /// Takes what the system said about notifications.
    fn hear_access(&mut self, doc: &mut Document) {
        if !self.access.take_changed() {
            return;
        }
        if let Some(granted) = self.access.take_answer() {
            self.prefs.notifications = granted;
            self.save(doc);
        }
        self.render(doc, Changes::default());
    }

    /// Speaks the language of the settings once they are here, and remembers
    /// it for the next start. A dialog being filled in keeps its words until it
    /// closes.
    fn follow_language(&mut self, doc: &mut Document) {
        let filling = self
            .dialog
            .as_ref()
            .is_some_and(|(dialog, _)| dialog.is_open(doc));
        if filling || !self.store.loaded(Changes::SETTINGS) {
            return;
        }
        let language = self.store.settings.owner.language;
        let changed = language != text::language();
        text::set_language(language);
        if self.prefs.language != Some(language) {
            self.prefs.language = Some(language);
            self.save(doc);
        }
        if changed {
            self.rebuild(doc);
        }
    }

    /// Builds the frame and the pages again from what the shell holds, so that
    /// every word is in the language now set. Drafts outlive the pages; scroll
    /// offsets and the focus are put back.
    fn rebuild(&mut self, doc: &mut Document) {
        let app = self.app;
        let mut offsets = Vec::new();
        scroll_offsets(doc, app, &mut Vec::new(), &mut offsets);
        let focused = doc.focused().and_then(|node| path_to(doc, app, node));
        let layout = self.tiles.take(doc);

        lightbox::close(doc);
        self.palette.close(doc);
        doc.remove(self.palette.root());
        self.dialog = None;
        for child in doc.children(app).to_vec() {
            doc.remove(child);
        }
        let more = std::mem::take(&mut self.sidebar.more);
        let beside = self.split.target();
        let main;
        (main, self.sidebar, self.palette) = build(doc, &self.link, app, &self.entries);
        self.sidebar.more = more;
        self.tiles = Tiles::restore(doc, app, main, &self.link, layout);
        self.split = Split::mount(
            doc,
            main,
            &self.link,
            self.github.clone(),
            self.prefs.github_diff,
        );
        if let Some(wake) = &self.wake {
            self.split.connect(wake.clone());
        }
        if let Some(target) = beside {
            self.split.open(doc, target);
            let expanded = doc.has_class(app, "github-expanded");
            self.split.show_expanded(doc, expanded);
        }
        let loads: Vec<Command> = self
            .tiles
            .iter()
            .flat_map(|tile| tile.trail.page.load())
            .collect();
        for command in loads {
            self.backend.send(command);
        }
        self.render(doc, Changes::default());

        doc.after_layout(app, move |doc| {
            for (path, left, top) in &offsets {
                if let Some(node) = at_path(doc, app, path) {
                    doc.scroll_to(node, *left, *top, ScrollBehavior::Instant);
                }
            }
            if let Some(node) = focused.and_then(|path| at_path(doc, app, &path)) {
                doc.focus(node);
            }
        });
    }

    /// Opens the folded group a card arrived in: it waits for the owner.
    fn unfold_new_cards(&mut self, doc: &mut Document) {
        // Signed out there is nothing, and what comes after is not new.
        if self.store.connection == Connection::SignedOut {
            self.cards = None;
            return;
        }
        let waiting: BTreeSet<String> = self
            .store
            .status
            .decisions
            .iter()
            .map(|card| card.id.clone())
            .collect();
        if let Some(known) = self.cards.replace(waiting) {
            let mut unfolded = false;
            for group in state::sidebar(&self.store.status, &self.store.projects) {
                if group.cards.iter().any(|card| !known.contains(&card.id)) {
                    unfolded |= self.prefs.folded.remove(group.key());
                }
            }
            if unfolded {
                self.save(doc);
            }
        }
    }

    /// Goes to or from the login page as the connection says.
    fn switch_login(&mut self, doc: &mut Document) -> bool {
        let signed_out = self.store.connection == Connection::SignedOut;
        if signed_out == (*self.tiles.page() == Page::Login) {
            return false;
        }
        let page = if signed_out {
            Page::Login
        } else {
            Page::Overview(self.prefs.overview)
        };
        self.tiles.close_others(doc);
        self.tiles.current_mut().trail = page.into();
        doc.toggle_class(self.app, "signed-out", signed_out);
        true
    }

    /// Asks for a frame when the clock or the backend has something due.
    fn schedule(&mut self, doc: &mut Document) {
        let clock = self.clock_at - self.now_ms;
        let delay = self
            .backend
            .tick_after()
            .map_or(clock, |due| due.min(clock))
            .max(16.0);
        let at = self.now_ms + delay;
        if self.timer_at <= self.now_ms || at < self.timer_at - 1.0 {
            self.timer_at = at;
            // Only the frame is wanted: the tick does the work.
            let body = doc.body();
            doc.after_for(body, delay, |_| {});
        }
    }

    fn render(&mut self, doc: &mut Document, changes: Changes) {
        let mut read = false;
        let online = self.store.connection != Connection::Offline;
        for tile in self.tiles.iter() {
            read |= match &tile.trail.page {
                Page::Chat => self.store.mark_read(None),
                Page::Project(slug, Mode::Main) => self.store.mark_read(Some(slug)),
                _ => false,
            };
            doc.set_attr(tile.nodes.offline, "hidden", online);
        }
        if read {
            self.prefs.read.clone_from(&self.store.read);
            self.save(doc);
        }
        self.draw_sidebar(doc);
        let ctx = Ctx {
            store: &self.store,
            now: self.now,
            grouping: self.prefs.board,
            alerts: self.alerts(),
        };
        for tile in self.tiles.iter_mut() {
            tile.view.update(doc, &ctx, changes);
        }
        if self.palette.is_open(doc) && !changes.is_empty() {
            self.fill_palette();
            self.palette.relist(doc);
        }
    }

    fn draw_sidebar(&mut self, doc: &mut Document) {
        self.sidebar.update(
            doc,
            &self.link,
            &self.store,
            self.now,
            self.tiles.page(),
            &self.prefs.folded,
        );
    }

    fn save(&self, doc: &mut Document) {
        if let Some(path) = &self.prefs_path
            && let Err(error) = self.prefs.save(path)
        {
            toast_level(
                doc,
                ToastLevel::Error,
                text::PREFS_UNSAVED.get(),
                &error.to_string(),
            );
        }
    }

    fn handle(&mut self, doc: &mut Document, intent: Intent) {
        // Nothing but the login itself works before it.
        if *self.tiles.page() == Page::Login && !matches!(intent, Intent::Ask(_)) {
            return;
        }
        match intent {
            Intent::Ask(command) => self.backend.send(*command),
            Intent::Redraw => self.render(doc, Changes::default()),
            Intent::OpenUrl(url) => match Target::parse(&url) {
                Some(target) => self.open_github(doc, target),
                None => self.request(doc, Request::OpenUrl(url)),
            },
            Intent::Browse(url) => self.request(doc, Request::OpenUrl(url)),
            Intent::OpenCommit {
                link,
                task,
                project,
            } => {
                let mut repos = self
                    .repos_of(&link, task.as_deref(), project.as_deref())
                    .into_iter();
                match repos.next() {
                    Some(repo) => {
                        let target = Target::Commit {
                            repo,
                            sha: link.sha,
                            others: repos.collect(),
                        };
                        self.open_github(doc, target);
                    }
                    None => toast_level(
                        doc,
                        ToastLevel::Info,
                        text::COMMIT_NOWHERE.get(),
                        text::COMMIT_NOWHERE_NOTE.get(),
                    ),
                }
            }
            Intent::CloseGitHub => self.close_github(doc),
            Intent::ExpandGitHub => {
                let expanded = !doc.has_class(self.app, "github-expanded");
                self.expand_github(doc, expanded);
            }
            Intent::GitHubChanged => self.split.name(doc),
            Intent::GitHubDiff(diff) => {
                self.prefs.github_diff = diff;
                self.save(doc);
            }
            Intent::PickFiles(node) => self.request(doc, Request::PickFiles(node)),
            Intent::OpenNotification(id) => {
                if let Some(page) = self.notifier.target(&id) {
                    self.open(doc, page, None);
                }
            }
            Intent::Notifications(true) => {
                self.access.ask();
                self.render(doc, Changes::default());
                self.hear_access(doc);
            }
            Intent::Notifications(false) => {
                self.access.cancel();
                self.prefs.notifications = false;
                self.save(doc);
                self.render(doc, Changes::default());
            }
            Intent::TestNotification => {
                let test = notify::test(self.now);
                self.request(doc, Request::Notify(test));
            }
            Intent::NotificationSettings => self.request(doc, Request::NotificationSettings),
            Intent::Open(page) => self.open(doc, page, None),
            Intent::OpenCard(page, card) => self.open(doc, page, Some(&card)),
            Intent::Visit(project) => {
                let page = self.visited(project);
                self.open(doc, page, None);
            }
            Intent::Beside(intent) => match self.leads_to(&intent) {
                Some((page, _)) => self.open_beside(doc, page),
                None => self.handle(doc, *intent),
            },
            Intent::SplitTile(axis) => self.split_tile(doc, axis),
            Intent::Drop(cargo, tile, side) => self.drop_at(doc, cargo, tile, side),
            Intent::CloseTile if self.on_github => self.close_github(doc),
            Intent::CloseTile => {
                self.tiles.close(doc);
                self.watch();
                self.tiles.take_focus(doc);
                self.draw_sidebar(doc);
            }
            Intent::FocusTile(id) => self.focus_tile(doc, id),
            Intent::FocusGitHub => self.focus_github(doc, true),
            Intent::FocusToward(toward) => self.focus_toward(doc, toward),
            Intent::View(mode) => {
                let page = match self.tiles.page() {
                    Page::Overview(_) => Page::Overview(mode),
                    Page::Project(slug, _) | Page::ProjectSettings(slug) => {
                        Page::Project(slug.clone(), mode)
                    }
                    _ => return,
                };
                self.open(doc, page, None);
            }
            Intent::Group(grouping) => {
                self.prefs.board = grouping;
                self.save(doc);
                self.render(doc, Changes::default());
            }
            Intent::Back => {
                let trail = &mut self.tiles.current_mut().trail;
                if let Some(page) = trail.back.pop() {
                    trail.forward.push(std::mem::replace(&mut trail.page, page));
                    self.show(doc);
                }
            }
            Intent::Forward => {
                let trail = &mut self.tiles.current_mut().trail;
                if let Some(page) = trail.forward.pop() {
                    trail.back.push(std::mem::replace(&mut trail.page, page));
                    self.show(doc);
                }
            }
            Intent::ToggleSidebar => {
                if doc.viewport.w < NARROW {
                    let open = doc.has_class(self.app, "drawer-open");
                    doc.toggle_class(self.app, "drawer-open", !open);
                } else {
                    self.toggle_panel(doc, Panel::Sidebar);
                }
            }
            Intent::ToggleFacts => self.toggle_panel(doc, Panel::Facts),
            Intent::Resize(panel, resize) => self.resize(doc, panel, resize),
            Intent::CloseDrawer => self.close_drawer(doc),
            Intent::Palette => {
                if !self.palette.is_open(doc) {
                    self.fill_palette();
                }
                self.palette.toggle(doc);
            }
            Intent::NewTask(project) => self.new_task(doc, project),
            Intent::NewProject => self.new_project(doc),
            Intent::Submit => self.submit(doc),
            Intent::Fold(key) => {
                if !self.prefs.folded.remove(&key) {
                    self.prefs.folded.insert(key);
                }
                self.save(doc);
                self.render(doc, Changes::default());
            }
            Intent::More(key) => {
                self.sidebar.toggle_more(key);
                self.render(doc, Changes::default());
            }
            Intent::RestMenu(anchor) => self.rest_menu(doc, anchor),
            Intent::Rest(choice) => {
                if let Some(command) = self.rest(choice) {
                    self.backend.send(command);
                }
            }
            Intent::RestUntil => self.rest_until(doc),
            Intent::ThemeMenu(anchor) => self.theme_menu(doc, anchor),
            Intent::Theme(theme) => {
                self.prefs.theme = theme;
                self.apply_theme(doc);
                self.save(doc);
            }
        }
    }

    /// Where the commit of `link` may be, likeliest first: the repositories
    /// linked next to it, those of its task and of its project, then the
    /// others its text links to. A text that leads to none may be about any
    /// project.
    fn repos_of(&self, link: &CommitLink, task: Option<&str>, project: Option<&str>) -> Vec<Repo> {
        let (page_task, page_project) = match self.tiles.page() {
            Page::Task(id) => (Some(id.as_str()), None),
            Page::Project(slug, _) => (None, Some(slug.as_str())),
            _ => (None, None),
        };
        // What a message is about may be a card, which is no task.
        let task = [task, page_task]
            .into_iter()
            .flatten()
            .find_map(|id| self.store.task(id));
        let project = task
            .and_then(|task| task.project.as_deref())
            .or(project)
            .or(page_project)
            .and_then(|slug| self.store.project(slug));

        let of_task = task.into_iter().flat_map(|task| {
            let thread = task
                .thread_key
                .as_deref()
                .and_then(|key| key.split_once('#'));
            [task.repo.as_deref(), thread.map(|(repo, _)| repo)]
        });
        let of_project = project.into_iter().flat_map(|project| &project.repos);
        let known = of_task
            .flatten()
            .chain(of_project.map(String::as_str))
            .filter_map(Repo::parse);
        let mut found = Vec::new();
        let mut add = |repo: Repo| {
            if !found.iter().any(|held: &Repo| held.is_same(&repo)) {
                found.push(repo);
            }
        };
        link.near.iter().cloned().for_each(&mut add);
        known.for_each(&mut add);
        link.far.iter().cloned().for_each(&mut add);
        if found.is_empty() {
            let all = self.store.projects.iter().flat_map(|p| &p.repos);
            found.extend(all.filter_map(|repo| Repo::parse(repo)));
        }
        found
    }

    /// Shows a page of GitHub beside the page.
    fn open_github(&mut self, doc: &mut Document, target: Target) {
        self.close_drawer(doc);
        doc.remove_class(self.app, Panel::GitHub.hidden_class());
        self.split.open(doc, target);
        self.focus_github(doc, true);
    }

    fn expand_github(&mut self, doc: &mut Document, expanded: bool) {
        doc.toggle_class(self.app, "github-expanded", expanded);
        self.split.show_expanded(doc, expanded);
    }

    /// GitHub takes the focus from the current tile, or gives it back.
    fn focus_github(&mut self, doc: &mut Document, on: bool) {
        self.on_github = on && !doc.has_class(self.app, Panel::GitHub.hidden_class());
        doc.toggle_class(self.app, "on-github", self.on_github);
    }

    fn close_github(&mut self, doc: &mut Document) {
        let app = self.app;
        doc.add_class(app, Panel::GitHub.hidden_class());
        self.expand_github(doc, false);
        self.focus_github(doc, false);
        // Its pictures go with it.
        lightbox::close(doc);
        self.split.close(doc);
        // The drag that closed it left it at its narrowest.
        set_width(doc, app, Panel::GitHub, self.prefs.github_width);
    }

    fn toggle_panel(&mut self, doc: &mut Document, panel: Panel) {
        let Some(hidden) = self.prefs.hidden(panel) else {
            self.close_github(doc);
            return;
        };
        *hidden = !*hidden;
        let hidden = *hidden;
        if !hidden {
            // The drag that closed it left it at its narrowest.
            set_width(doc, self.app, panel, *self.prefs.width(panel));
        }
        doc.toggle_class(self.app, panel.hidden_class(), hidden);
        self.save(doc);
    }

    fn resize(&mut self, doc: &mut Document, panel: Panel, resize: Resize) {
        let app = self.app;
        if let Resize::To(width) = resize {
            self.dragged = Some(width);
            doc.add_class(app, "resizing");
            doc.toggle_class(app, panel.closing_class(), panel.closes_at(width));
            set_width(doc, app, panel, Some(width));
            return;
        }
        let dragged = self.dragged.take();
        doc.remove_class(app, "resizing");
        doc.remove_class(app, panel.closing_class());
        match (resize, dragged) {
            (Resize::End, Some(width)) if panel.closes_at(width) => {
                self.toggle_panel(doc, panel);
            }
            (Resize::End, Some(width)) => {
                *self.prefs.width(panel) = Some(panel.width(Some(width)));
                self.save(doc);
            }
            (Resize::Reset, _) => {
                *self.prefs.width(panel) = None;
                set_width(doc, app, panel, None);
                self.save(doc);
            }
            _ => set_width(doc, app, panel, *self.prefs.width(panel)),
        }
    }

    /// Leaves `request` for the window, which looks after each frame.
    fn request(&mut self, doc: &mut Document, request: Request) {
        self.requests.push(request);
        let body = doc.body();
        doc.after_for(body, 0.0, |_| {});
    }

    /// The page of the overview, or of a project, in the view it was left in.
    fn visited(&self, project: Option<String>) -> Page {
        match project {
            None => Page::Overview(self.prefs.overview),
            Some(slug) => {
                let mode = self.prefs.views.get(&slug).copied().unwrap_or_default();
                Page::Project(slug, mode)
            }
        }
    }

    /// The page an intent opens, if it does, and the card on it.
    fn leads_to(&self, intent: &Intent) -> Option<(Page, Option<String>)> {
        match intent {
            Intent::Open(page) => Some((page.clone(), None)),
            Intent::OpenCard(page, card) => Some((page.clone(), Some(card.clone()))),
            Intent::Visit(project) => Some((self.visited(project.clone()), None)),
            _ => None,
        }
    }

    /// Goes to the tile that shows `page`, else opens it in the current one;
    /// either way at what its reader comes for, or at the `card`.
    fn open(&mut self, doc: &mut Document, page: Page, card: Option<&str>) {
        self.leave_github(doc);
        // A new tile gets the page chosen for it, wherever else that is open.
        let shown = match self.tiles.page() {
            Page::Pick => None,
            _ => self.tiles.showing(&page),
        };
        if let Some(id) = shown {
            self.tiles.select(doc, id);
            self.close_drawer(doc);
        } else {
            self.turn_to(doc, page);
        }
        self.tiles.current_mut().view.reveal(doc, card);
        self.render(doc, Changes::default());
    }

    /// The current tile shows `page`, with the last one in its history.
    fn turn_to(&mut self, doc: &mut Document, page: Page) {
        let trail = &mut self.tiles.current_mut().trail;
        let last = std::mem::replace(&mut trail.page, page);
        if last != Page::Pick {
            trail.back.push(last);
        }
        trail.forward.clear();
        self.show(doc);
    }

    /// Puts `cargo` at `side` of the tile `tile`, or in its place.
    fn drop_at(&mut self, doc: &mut Document, cargo: Cargo, tile: u32, side: Option<Toward>) {
        self.leave_github(doc);
        match cargo {
            Cargo::Tile(id) => self.tiles.shift(doc, id, tile, side),
            Cargo::Page(intent) => {
                let Some((page, card)) = self.leads_to(&intent) else {
                    return;
                };
                let open = self.tiles.working(&page).filter(|&id| id != tile);
                match (side, open) {
                    // Work open in another tile moves with its tile.
                    (Some(_), Some(id)) => self.tiles.shift(doc, id, tile, side),
                    (Some(side), None) => {
                        self.tiles.select(doc, tile);
                        self.tiles.split(doc, side, page);
                        self.shown(doc);
                    }
                    (None, _) => {
                        self.tiles.select(doc, tile);
                        if *self.tiles.page() != page {
                            self.turn_to(doc, page);
                        }
                    }
                }
                self.tiles.current_mut().view.reveal(doc, card.as_deref());
            }
        }
        self.tiles.take_focus(doc);
        self.render(doc, Changes::default());
    }

    /// Opens `page` in a tile of its own, as far as there is room.
    fn open_beside(&mut self, doc: &mut Document, page: Page) {
        let axis = [Axis::Across, Axis::Down]
            .into_iter()
            .find(|&axis| self.may_split(doc, axis));
        match axis {
            Some(axis) if self.tiles.showing(&page).is_none() => {
                self.leave_github(doc);
                self.tiles.split(doc, toward(axis), page);
                self.shown(doc);
            }
            _ => self.open(doc, page, None),
        }
    }

    /// A phone shows one tile at a time, so it makes no others.
    fn may_split(&self, doc: &mut Document, axis: Axis) -> bool {
        doc.viewport.w >= NARROW && self.tiles.has_room(doc, axis)
    }

    fn split_tile(&mut self, doc: &mut Document, axis: Axis) {
        if !self.may_split(doc, axis) {
            toast_level(
                doc,
                ToastLevel::Info,
                text::TILE_NO_ROOM.get(),
                text::TILE_NO_ROOM_NOTE.get(),
            );
            return;
        }
        self.leave_github(doc);
        self.tiles.split(doc, toward(axis), Page::Pick);
        self.shown(doc);
        // Its search has the focus.
        self.tiles.current_mut().view.reveal(doc, None);
    }

    /// The focus goes to the tiles, which show again if GitHub had their room.
    fn leave_github(&mut self, doc: &mut Document) {
        self.focus_github(doc, false);
        if doc.has_class(self.app, "github-expanded") {
            self.expand_github(doc, false);
        }
    }

    fn focus_tile(&mut self, doc: &mut Document, id: u32) {
        if self.on_github {
            self.focus_github(doc, false);
        }
        if self.tiles.select(doc, id) {
            self.draw_sidebar(doc);
        }
    }

    fn focus_toward(&mut self, doc: &mut Document, toward: Toward) {
        if self.on_github {
            if toward == Toward::Left {
                self.leave_github(doc);
                self.tiles.take_focus(doc);
            }
        } else if let Some(id) = self.tiles.toward(toward) {
            self.focus_tile(doc, id);
            self.tiles.take_focus(doc);
        } else if toward == Toward::Right {
            self.focus_github(doc, true);
            if self.on_github {
                self.split.take_focus(doc);
            }
        }
    }

    /// The current tile shows the page now in its history.
    fn show(&mut self, doc: &mut Document) {
        self.tiles.show(doc);
        self.shown(doc);
    }

    /// Loads and draws the page the current tile was just given.
    fn shown(&mut self, doc: &mut Document) {
        for command in self.tiles.page().load() {
            self.backend.send(command);
        }
        self.watch();
        self.remember(doc);
        self.close_drawer(doc);
        self.render(doc, Changes::default());
    }

    /// Has the transcripts of the tasks on screen streamed, and no others.
    fn watch(&mut self) {
        let tasks: BTreeSet<String> = self
            .tiles
            .iter()
            .filter_map(|tile| match &tile.trail.page {
                Page::Task(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        if tasks != self.watched {
            self.watched = tasks;
            self.backend.send(Command::Watch {
                tasks: self.watched.iter().cloned().collect(),
            });
        }
    }

    /// Keeps the view the current page shows, for the next visit.
    fn remember(&mut self, doc: &mut Document) {
        let changed = match self.tiles.page() {
            Page::Overview(mode) => std::mem::replace(&mut self.prefs.overview, *mode) != *mode,
            Page::Project(slug, mode) => {
                let held = self.prefs.views.insert(slug.clone(), *mode);
                held.unwrap_or_default() != *mode
            }
            _ => false,
        };
        if changed {
            self.save(doc);
        }
    }

    fn close_drawer(&self, doc: &mut Document) {
        doc.remove_class(self.app, "drawer-open");
    }

    fn apply_theme(&self, doc: &mut Document) {
        let dark = match self.prefs.theme {
            ThemeChoice::System => self.system_dark,
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        };
        if dark { Theme::Dark } else { Theme::Light }.apply(doc);
    }

    fn theme_menu(&self, doc: &mut Document, anchor: NodeId) {
        let items = [
            (ThemeChoice::System, text::THEME_SYSTEM.get()),
            (ThemeChoice::Light, text::THEME_LIGHT.get()),
            (ThemeChoice::Dark, text::THEME_DARK.get()),
        ]
        .map(|(theme, label)| {
            menu_item(label, &self.link, Intent::Theme(theme)).checked(self.prefs.theme == theme)
        });
        let logout = Intent::Ask(Box::new(Command::Logout));
        Menu::<()>::default()
            .label(text::APPEARANCE.get())
            .item(MenuItem::section(text::APPEARANCE.get()))
            .items(items)
            .item(MenuItem::separator())
            .item(menu_item(text::LOGOUT.get(), &self.link, logout))
            .open_below(doc, anchor);
    }

    fn rest_menu(&self, doc: &mut Document, anchor: NodeId) {
        let loaded = self.store.loaded(Changes::SETTINGS);
        let resting = self.store.status.rest.resting;
        let item = |label, choice| menu_item(label, &self.link, Intent::Rest(choice));
        Menu::<()>::default()
            .label(text::REST_MENU.get())
            .items([
                item(text::REST_HOUR.get(), RestChoice::Hour).disabled(!loaded),
                item(text::REST_MORNING.get(), RestChoice::Morning).disabled(!loaded),
                menu_item(text::REST_UNTIL.get(), &self.link, Intent::RestUntil).disabled(!loaded),
                item(text::RESUME.get(), RestChoice::Resume).disabled(!loaded || !resting),
            ])
            .open_below(doc, anchor);
    }

    /// The settings with the owner's switch for now.
    fn rest(&self, choice: RestChoice) -> Option<Command> {
        // Saving before they arrived would replace them with the defaults.
        if !self.store.loaded(Changes::SETTINGS) {
            return None;
        }
        let mut settings = self.store.settings.clone();
        let now = self.now;
        let resting = |until| {
            Some(RestOverride {
                mode: RestMode::Rest,
                until,
            })
        };
        settings.rest.manual = match choice {
            RestChoice::Hour => resting(now + SignedDuration::from_hours(1)),
            RestChoice::Morning => resting(next_at(
                now,
                &self.store.time_zone(),
                civil::time(MORNING_HOUR, 0, 0, 0),
            )),
            RestChoice::Until(until) => resting(until),
            RestChoice::Resume => {
                settings.rest.manual = None;
                let scheduled = rest::state(&settings, None, now);
                // Inside the rest hours it takes a switch to work until they end.
                scheduled.resting.then(|| RestOverride {
                    mode: RestMode::Work,
                    until: scheduled
                        .until
                        .filter(|&until| until != Timestamp::MAX)
                        .unwrap_or_else(|| now + SignedDuration::from_hours(24)),
                })
            }
        };
        Some(Command::SaveSettings(Box::new(settings)))
    }

    fn rest_until(&mut self, doc: &mut Document) {
        let Some(dialog) = self.dialog(doc, text::REST_UNTIL_TITLE.get(), text::REST_START.get())
        else {
            return;
        };
        let form = element(doc, dialog.body, Tag::Div, "form");
        let row = form_row(doc, form, text::REST_UNTIL_LABEL.get());
        let time = text_field(
            doc,
            row,
            "rest-until",
            text::REST_UNTIL_LABEL.get(),
            text::REST_UNTIL_HINT.get(),
            &self.link,
        );
        dialog.focus_first(doc);
        self.dialog = Some((dialog, Form::RestUntil { time }));
    }

    fn fill_palette(&self) {
        let mut entries = self.entries.0.borrow_mut();
        entries.clear();
        let shown = |task: &&TaskView| {
            task.project
                .as_deref()
                .and_then(|slug| self.store.project(slug))
                .is_none_or(|project| !project.archived)
        };
        // Open tasks first, so that an empty search starts on work under way.
        let open = self.store.status.tasks.iter().filter(|t| !t.state.closed());
        let closed = self.store.status.tasks.iter().filter(|t| t.state.closed());
        entries.extend(open.chain(closed).filter(shown).map(|task| {
            let project = task
                .project
                .as_deref()
                .and_then(|slug| self.store.project(slug))
                .map_or(text::UNGROUPED.get(), |p| p.name.as_str());
            Entry {
                group: text::PALETTE_TASKS.get(),
                icon: match task.state {
                    TaskState::Active => Icon::Activity,
                    TaskState::Done => Icon::Check,
                    TaskState::Failed | TaskState::Rejected => Icon::X,
                    TaskState::Proposed | TaskState::Blocked => Icon::Inbox,
                    TaskState::Inbox | TaskState::Waiting => Icon::Clock,
                },
                label: task.title.clone(),
                detail: format!("{project} · {}", task.id),
                keys: &[],
                intent: Intent::Open(Page::Task(task.id.clone())),
            }
        }));
        let groups = state::sidebar(&self.store.status, &self.store.projects);
        entries.extend(groups.iter().filter_map(|g| g.project).flat_map(|project| {
            [
                Entry {
                    group: text::PALETTE_PROJECTS.get(),
                    icon: Icon::Folder,
                    label: project.name.clone(),
                    detail: project.slug.clone(),
                    keys: &[],
                    intent: Intent::Visit(Some(project.slug.clone())),
                },
                Entry {
                    group: text::PALETTE_PROJECTS.get(),
                    icon: Icon::Activity,
                    label: text::project_tasks(&project.name),
                    detail: project.slug.clone(),
                    keys: &[],
                    intent: Intent::Open(Page::Project(project.slug.clone(), Mode::List)),
                },
            ]
        }));
        let open = Intent::Open;
        let pages: [(Icon, &str, &'static [&'static str], Intent); 12] = [
            (Icon::Grid, text::OVERVIEW.get(), &[], Intent::Visit(None)),
            (Icon::Message, text::TEAM_CHAT.get(), &[], open(Page::Chat)),
            (
                Icon::Activity,
                text::ALL_TASKS.get(),
                &[],
                open(Page::Overview(Mode::List)),
            ),
            (
                Icon::Bolt,
                text::AUTOMATION.get(),
                &[],
                open(Page::Automation),
            ),
            (Icon::Doc, text::REPORTS.get(), &[], open(Page::Reports)),
            (Icon::Server, text::HOSTS.get(), &[], open(Page::Hosts)),
            (
                Icon::Gear,
                text::SETTINGS.get(),
                &["⌘", ","],
                open(Page::Settings(Section::General)),
            ),
            (
                Icon::Plus,
                text::NEW_TASK.get(),
                &["⌘", "N"],
                Intent::NewTask(None),
            ),
            (
                Icon::Folder,
                text::NEW_PROJECT.get(),
                &[],
                Intent::NewProject,
            ),
            (
                Icon::Sidebar,
                text::TOGGLE_SIDEBAR.get(),
                &["⌘", "B"],
                Intent::ToggleSidebar,
            ),
            (
                Icon::Split,
                text::TILE_SPLIT_RIGHT.get(),
                &["⌘", "D"],
                Intent::SplitTile(Axis::Across),
            ),
            (
                Icon::SplitDown,
                text::TILE_SPLIT_DOWN.get(),
                &["⇧", "⌘", "D"],
                Intent::SplitTile(Axis::Down),
            ),
        ];
        let close: (Icon, &str, &'static [&'static str], Intent) = (
            Icon::X,
            text::TILE_CLOSE_CURRENT.get(),
            &["⌘", "W"],
            Intent::CloseTile,
        );
        let close = (self.on_github || self.tiles.len() > 1).then_some(close);
        entries.extend(
            pages
                .into_iter()
                .chain(close)
                .map(|(icon, label, keys, intent)| Entry {
                    group: text::PALETTE_PAGES.get(),
                    icon,
                    label: label.to_owned(),
                    detail: String::new(),
                    keys,
                    intent,
                }),
        );
    }

    /// Opens a dialog whose primary action submits, unless one is open.
    fn dialog(&mut self, doc: &mut Document, title: &str, primary: &str) -> Option<DialogHandle> {
        if self
            .dialog
            .as_ref()
            .is_some_and(|(dialog, _)| dialog.is_open(doc))
        {
            return None;
        }
        self.palette.close(doc);
        self.close_drawer(doc);
        let link = self.link.clone();
        Some(
            Dialog::new(title)
                .size(DialogSize::Md)
                .cancel(text::CANCEL.get())
                .primary(primary, move |doc| link.send(doc, Intent::Submit))
                .open(doc, self.app),
        )
    }

    fn new_task(&mut self, doc: &mut Document, project: Option<String>) {
        let project = project.unwrap_or_else(|| match self.tiles.page() {
            Page::Project(slug, _) | Page::ProjectSettings(slug) => slug.clone(),
            Page::Task(id) => self
                .store
                .task(id)
                .and_then(|task| task.project.clone())
                .unwrap_or_default(),
            _ => String::new(),
        });
        let Some(dialog) = self.dialog(doc, text::NEW_TASK.get(), text::CREATE.get()) else {
            return;
        };
        let form = element(doc, dialog.body, Tag::Div, "form");
        let row = form_row(doc, form, text::TASK_TITLE.get());
        let title = text_field(
            doc,
            row,
            "task-title",
            text::TASK_TITLE.get(),
            text::TASK_TITLE_HINT.get(),
            &self.link,
        );
        let row = form_row(doc, form, text::TASK_DETAILS.get());
        let area = doc.mount_component::<TextArea>(
            row,
            TextArea::<()>::default()
                .label(text::TASK_DETAILS.get())
                .placeholder(text::TASK_DETAILS_HINT.get())
                .rows(4),
        );
        let details = doc
            .component_state::<TextArea>(area)
            .expect("the area was just mounted")
            .area();
        doc.set_attr(details.input, "id", "task-details");

        let row = form_row(doc, form, text::PROJECT.get());
        let mut options: Vec<SelectOption<String>> =
            state::sidebar(&self.store.status, &self.store.projects)
                .iter()
                .filter_map(|group| group.project)
                .map(|p| SelectOption::new(p.slug.clone(), p.name.clone()))
                .collect();
        options.push(SelectOption::new(String::new(), text::UNGROUPED.get()));
        let select = doc.mount_component::<Select>(
            row,
            Select::default()
                .label(text::PROJECT.get())
                .options(options)
                .value(project),
        );
        doc.set_attr(select, "id", "task-project");

        let row = form_row(doc, form, text::PRIORITY.get());
        let segmented = doc.mount_component::<Segmented>(
            row,
            Segmented::default()
                .class("mode-seg")
                .option("urgent", text::URGENT.get())
                .option("high", text::HIGH.get())
                .option("normal", text::NORMAL.get())
                .option("low", text::LOW.get())
                .value("normal"),
        );
        let priority = Rc::new(Cell::new(Priority::Normal));
        let chosen = Rc::clone(&priority);
        doc.on_action::<SegmentedAction>(segmented, move |_, action| {
            let SegmentedAction::Select(value) = action;
            chosen.set(match value.as_str() {
                "urgent" => Priority::Urgent,
                "high" => Priority::High,
                "low" => Priority::Low,
                _ => Priority::Normal,
            });
            true
        });
        dialog.focus_first(doc);
        self.dialog = Some((
            dialog,
            Form::Task {
                title,
                details,
                project: select,
                priority,
            },
        ));
    }

    fn new_project(&mut self, doc: &mut Document) {
        let Some(dialog) = self.dialog(doc, text::NEW_PROJECT.get(), text::CREATE.get()) else {
            return;
        };
        let form = element(doc, dialog.body, Tag::Div, "form");
        let field = |doc: &mut Document, id, label, hint| {
            let row = form_row(doc, form, label);
            text_field(doc, row, id, label, hint, &self.link)
        };
        let name = field(doc, "project-name", text::PROJECT_NAME.get(), "");
        let slug = field(
            doc,
            "project-slug",
            text::PROJECT_SLUG.get(),
            text::PROJECT_SLUG_HINT.get(),
        );
        let repo = field(
            doc,
            "project-repo",
            text::PROJECT_REPO.get(),
            text::PROJECT_REPO_HINT.get(),
        );
        dialog.focus_first(doc);
        self.dialog = Some((dialog, Form::Project { name, slug, repo }));
    }

    fn submit(&mut self, doc: &mut Document) {
        let Some((dialog, form)) = &self.dialog else {
            return;
        };
        let dialog = *dialog;
        if !dialog.is_open(doc) {
            return;
        }
        let outcome = match form {
            Form::Task {
                title,
                details,
                project,
                priority,
            } => {
                let title = title.value(doc).trim().to_owned();
                if title.is_empty() {
                    Err(text::TITLE_MISSING.get())
                } else {
                    let new = NewTask {
                        title,
                        details: details.value(doc).trim().to_owned(),
                        project: Select::current(doc, *project).filter(|slug| !slug.is_empty()),
                        priority: priority.get(),
                        ..NewTask::default()
                    };
                    Ok((Command::Act(Op::CreateTask(new)), None))
                }
            }
            Form::Project { name, slug, repo } => self
                .project_from(
                    name.value(doc).trim(),
                    slug.value(doc).trim(),
                    repo.value(doc).trim(),
                )
                .map(|project| {
                    let page = Page::Project(project.slug.clone(), Mode::Main);
                    (Command::SaveProject(Box::new(project)), Some(page))
                }),
            Form::RestUntil { time } => parse_time(&time.value(doc))
                .and_then(|time| {
                    let until = next_at(self.now, &self.store.time_zone(), time);
                    self.rest(RestChoice::Until(until))
                })
                .map(|command| (command, None))
                .ok_or(text::REST_UNTIL_INVALID.get()),
        };
        match outcome {
            Err(problem) => dialog.set_error(doc, Some(problem)),
            Ok((command, page)) => {
                self.backend.send(command);
                dialog.close(doc);
                self.dialog = None;
                if let Some(page) = page {
                    self.open(doc, page, None);
                }
            }
        }
    }

    /// The project the dialog's fields describe, or what is wrong with them.
    fn project_from(&self, name: &str, slug: &str, repo: &str) -> Result<Project, &'static str> {
        let projects = &self.store.projects;
        if name.is_empty() {
            return Err(text::NAME_MISSING.get());
        }
        let slug = if slug.is_empty() {
            slugify(name, projects)
        } else {
            slug.to_owned()
        };
        if !is_slug(&slug) {
            return Err(text::SLUG_INVALID.get());
        }
        if self.store.project(&slug).is_some() {
            return Err(text::SLUG_TAKEN.get());
        }
        let repo_ok = repo.split_once('/').is_some_and(|(owner, name)| {
            !owner.is_empty()
                && !name.is_empty()
                && !name.contains('/')
                && !repo.contains(char::is_whitespace)
        });
        if !repo.is_empty() && !repo_ok {
            return Err(text::REPO_INVALID.get());
        }
        Ok(Project {
            slug,
            name: name.to_owned(),
            goal: String::new(),
            // Six series colors, taken in turn.
            color: (projects.len() % 6) as u8,
            repos: (!repo.is_empty())
                .then(|| repo.to_owned())
                .into_iter()
                .collect(),
            folders: BTreeMap::new(),
            member: None,
            runtimes: Vec::new(),
            checks: Vec::new(),
            webhooks: Default::default(),
            rest: None,
            max_parallel: None,
            order: projects.iter().map(|p| p.order).max().map_or(0, |o| o + 1),
            archived: false,
            created: self.now,
        })
    }
}

/// Draws `panel` as wide as `wanted`, within its limits.
fn set_width(doc: &mut Document, app: NodeId, panel: Panel, wanted: Option<f32>) {
    doc.style(app)
        .var(panel.variable(), Length::Px(panel.width(wanted)));
}

/// The frame's elements inside `app`, and its palette, in the language now
/// set. The first is the empty one the tiles and GitHub go into.
fn build(
    doc: &mut Document,
    link: &Link,
    app: NodeId,
    entries: &Entries,
) -> (NodeId, Sidebar, PaletteHandle) {
    let (mut scrim, mut side) = (NodeId::default(), NodeId::default());
    ui!(retain doc, app =>
        <div id="scrim" class="scrim" ref={&mut scrim}/>
    );
    ui!(retain doc, app =>
        <aside id="side" class="side" ref={&mut side}/>
    );
    let main = element(doc, app, Tag::Main, "main");
    on_click(doc, scrim, link, Intent::CloseDrawer);

    let sidebar = Sidebar::mount(doc, side, link);
    panels::mount_grip(doc, side, link, Panel::Sidebar);
    let body = doc.body();
    let palette = Palette::new(Source {
        entries: entries.clone(),
        link: link.clone(),
    })
    .placeholder(text::PALETTE_PLACEHOLDER.get())
    .label(text::PALETTE.get())
    .empty(|doc, host| {
        doc.set_text(host, text::PALETTE_EMPTY.get());
    })
    .mount(doc, body);

    (main, sidebar, palette)
}

/// The child positions that lead from `root` to `node` in it.
fn path_to(doc: &Document, root: NodeId, node: NodeId) -> Option<Vec<usize>> {
    let mut path = Vec::new();
    let mut at = node;
    while at != root {
        let parent = doc.parent(at)?;
        path.push(doc.children(parent).iter().position(|&n| n == at)?);
        at = parent;
    }
    path.reverse();
    Some(path)
}

fn at_path(doc: &Document, root: NodeId, path: &[usize]) -> Option<NodeId> {
    path.iter()
        .try_fold(root, |node, &at| doc.children(node).get(at).copied())
}

/// The scrolled elements under `node`, each by the child positions leading to
/// it, which are the same after a rebuild of the same page.
fn scroll_offsets(
    doc: &Document,
    node: NodeId,
    path: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, f32, f32)>,
) {
    let scroll = doc.node(node).scroll;
    if scroll.x != 0.0 || scroll.y != 0.0 {
        out.push((path.clone(), scroll.x, scroll.y));
    }
    for (at, &child) in doc.children(node).iter().enumerate() {
        path.push(at);
        scroll_offsets(doc, child, path, out);
        path.pop();
    }
}

/// The next time it is `time` in the owner's zone.
fn next_at(now: Timestamp, zone: &TimeZone, time: civil::Time) -> Timestamp {
    let local = now.to_zoned_datetime(zone.clone()).datetime();
    let today = local.date().to_datetime(time);
    let next = if local < today {
        Ok(today)
    } else {
        today.tomorrow()
    };
    next.and_then(|next| zone.to_timestamp(next))
        // Only at the end of the calendar.
        .unwrap_or_else(|_| now + SignedDuration::from_hours(12))
}

/// `HH:MM`, with either colon.
fn parse_time(text: &str) -> Option<civil::Time> {
    let (hour, minute) = text.trim().split_once([':', '：'])?;
    civil::Time::new(hour.parse().ok()?, minute.parse().ok()?, 0, 0).ok()
}

/// The global shortcuts. Escape on the drawer is here too; layers above it
/// take their own.
fn shortcuts(doc: &mut Document, link: &Link) {
    let link = link.clone();
    let body = doc.body();
    doc.on(body, EventKind::KeyDown, move |doc, ev| {
        if !ev.mods.primary {
            if ev.key == Some(Key::Escape) {
                link.send(doc, Intent::CloseDrawer);
            }
            return;
        }
        let toward = match ev.key {
            Some(Key::Left) => Some(Toward::Left),
            Some(Key::Right) => Some(Toward::Right),
            Some(Key::Up) => Some(Toward::Up),
            Some(Key::Down) => Some(Toward::Down),
            _ => None,
        };
        if let Some(toward) = toward.filter(|_| ev.mods.alt) {
            ev.prevent();
            link.send(doc, Intent::FocusToward(toward));
            return;
        }
        let intent = match ev.key {
            Some(Key::Char('d')) if ev.mods.shift => Intent::SplitTile(Axis::Down),
            Some(Key::Char('d')) => Intent::SplitTile(Axis::Across),
            // With nothing to close beside the page it closes the window
            // (`hostkeys`).
            Some(Key::Char('w')) if closes_tile(doc) => Intent::CloseTile,
            Some(Key::Char('k')) => Intent::Palette,
            Some(Key::Char('n')) => Intent::NewTask(None),
            Some(Key::Char('b')) => Intent::ToggleSidebar,
            Some(Key::Char('1')) => Intent::View(Mode::Main),
            Some(Key::Char('2')) => Intent::View(Mode::Board),
            Some(Key::Char('3')) => Intent::View(Mode::List),
            Some(Key::Char(',')) => Intent::Open(Page::Settings(Section::General)),
            Some(Key::Char('[')) => Intent::Back,
            Some(Key::Char(']')) => Intent::Forward,
            _ => return,
        };
        ev.prevent();
        link.send(doc, intent);
    });
}

/// Whether a tile, or GitHub, can close and a page is left.
pub fn closes_tile(doc: &Document) -> bool {
    doc.get_element_by_id("app")
        .is_some_and(|app| doc.has_class(app, "many") || doc.has_class(app, "on-github"))
}

/// Where a split without a side of its own puts the new tile.
const fn toward(axis: Axis) -> Toward {
    match axis {
        Axis::Across => Toward::Right,
        Axis::Down => Toward::Down,
    }
}

/// A row that opens a page with a click, or where it is dragged to.
fn opens(doc: &mut Document, node: NodeId, link: &Link, intent: Intent) {
    carry::draggable(doc, node, Cargo::Page(Box::new(intent.clone())));
    on_click(doc, node, link, intent);
}

fn on_click(doc: &mut Document, node: NodeId, link: &Link, intent: Intent) {
    let link = link.clone();
    doc.on(node, EventKind::Click, move |doc, ev| {
        link.go(doc, ev, intent.clone());
    });
}

fn menu_item(label: &str, link: &Link, intent: Intent) -> MenuItem {
    let link = link.clone();
    MenuItem::new(label).on_click(move |doc| link.send(doc, intent.clone()))
}

fn icon_button(doc: &mut Document, parent: NodeId, id: &str, icon: Icon, label: &str) -> NodeId {
    let button =
        doc.mount_component::<IconButton>(parent, IconButton::default().icon(icon).label(label));
    doc.patch_attr(button, "id", id);
    button
}

fn form_row(doc: &mut Document, form: NodeId, label: &str) -> NodeId {
    let row = element(doc, form, Tag::Div, "form-row");
    text_element(doc, row, Tag::Span, "form-label", label);
    row
}

/// A field of a dialog; ⏎ in it submits.
fn text_field(
    doc: &mut Document,
    row: NodeId,
    id: &str,
    label: &str,
    hint: &str,
    link: &Link,
) -> FieldHandle {
    // Submitting closes the dialog and hands the focus back to what opened it:
    // the field claims ⏎, so that the same press cannot press that button.
    let node = doc.mount_component::<TextField>(
        row,
        TextField::<()>::default()
            .label(label)
            .placeholder(hint)
            .claim_submit(true),
    );
    let link = link.clone();
    doc.on_action::<FieldAction>(node, move |doc, action| {
        if matches!(action, FieldAction::Submit(_)) {
            link.send(doc, Intent::Submit);
        }
        true
    });
    let field = doc
        .component_state::<TextField>(node)
        .expect("the field was just mounted")
        .field();
    doc.patch_attr(field.input, "id", id);
    field
}

/// A palette entry as the shell lists it.
struct Entry {
    group: &'static str,
    icon: Icon,
    label: String,
    detail: String,
    keys: &'static [&'static str],
    intent: Intent,
}

/// The entries the open palette searches. The shell fills them, so that the
/// palette can read them while the shell is busy opening it.
#[derive(Clone, Default)]
struct Entries(Rc<RefCell<Vec<Entry>>>);

struct Source {
    entries: Entries,
    link: Link,
}

impl PaletteSource for Source {
    fn rows(&self, _doc: &Document, _query: &str) -> Vec<PaletteRow> {
        self.entries
            .0
            .borrow()
            .iter()
            .map(|entry| {
                let link = self.link.clone();
                let intent = entry.intent.clone();
                let mut row = PaletteRow::new(entry.label.clone(), move |doc, _| {
                    link.send(doc, intent.clone());
                })
                .after(PaletteAfter::CloseKeepFocus);
                row.group = entry.group.to_owned();
                row.icon = Some(entry.icon.to_any());
                row.detail.clone_from(&entry.detail);
                row.keys = entry.keys.iter().map(|&key| key.to_owned()).collect();
                row
            })
            .collect()
    }
}

struct RowNodes {
    dot: NodeId,
    label: NodeId,
    time: NodeId,
    moon: NodeId,
}

/// One list of rows in a group.
struct List {
    node: NodeId,
    rows: Keyed<RowNodes>,
}

impl List {
    fn mount(doc: &mut Document, parent: NodeId, class: &str) -> Self {
        let node = element(doc, parent, Tag::Div, "rows");
        doc.add_class(node, class);
        Self {
            node,
            rows: Keyed::default(),
        }
    }
}

struct GroupNodes {
    root: NodeId,
    fold: NodeId,
    name: NodeId,
    dot: NodeId,
    label: NodeId,
    /// Cards behind a folded head.
    hidden_cards: NodeId,
    count: NodeId,
    add: NodeId,
    body: NodeId,
    cards: List,
    running: List,
    queued: List,
    more: NodeId,
    recent: List,
}

struct Sidebar {
    rest: NodeId,
    rest_text: NodeId,
    badge: NodeId,
    /// The rows that open a page of their own.
    nav: [NodeId; 6],
    groups_node: NodeId,
    groups: Keyed<GroupNodes>,
    /// Groups whose finished tasks show.
    more: BTreeSet<String>,
}

impl Sidebar {
    fn mount(doc: &mut Document, side: NodeId, link: &Link) -> Self {
        let (mut rest, mut rest_text, mut rest_menu) =
            (NodeId::default(), NodeId::default(), NodeId::default());
        let (mut overview, mut badge, mut groups_node, mut new_project) = (
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
        );
        let mut chat = NodeId::default();
        let (mut automation, mut reports, mut hosts, mut settings, mut foot) = (
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
            NodeId::default(),
        );
        ui!(retain doc, side =>
            <header class="side-head">
                <strong class="app-name">
                    // `assets/logo/app-icon-24.svg`, in the colors of the theme.
                    <svg viewBox="0 0 24 24" aria-hidden="true">
                        <path class="mark-bar" d="M8 9L16 17V20.5L15 21L8 14Z"/>
                        <path class="mark-horns" d="M1.3 2C2.2 5.1 3.9 6.5 6.2 6.8C8 7 9 8.2 9 10.2V21H5V12.6C5 11.2 4.4 10.3 3.3 9.5C1.2 8 .6 5.2 1.3 2ZM22.7 2C21.8 5.1 20.1 6.5 17.8 6.8C16 7 15 8.2 15 10.2V21H19V12.6C19 11.2 19.6 10.3 20.7 9.5C22.8 8 23.4 5.2 22.7 2Z"/>
                    </svg>
                    <span>{text::APP.get()}</span>
                </strong>
                <span id="rest" class="rest" ref={&mut rest}>
                    <span><i:moon/></span>
                    <span ref={&mut rest_text}/>
                </span>
                <span class="rest-menu" ref={&mut rest_menu}/>
            </header>
        );
        ui!(retain doc, side =>
            <nav class="side-nav">
                <button id="nav-overview" class="row" ref={&mut overview}>
                    <i:grid/>
                    <span class="label">{text::OVERVIEW.get()}</span>
                    <span id="overview-badge" class="badge" ref={&mut badge}/>
                </button>
                <button id="nav-chat" class="row" ref={&mut chat}>
                    <i:message/>
                    <span class="label">{text::TEAM_CHAT.get()}</span>
                </button>
                <div class="groups" ref={&mut groups_node}/>
                <button id="new-project" class="row" ref={&mut new_project}>
                    <i:plus/>
                    <span class="label">{text::NEW_PROJECT.get()}</span>
                </button>
            </nav>
        );
        ui!(retain doc, side =>
            <footer class="side-foot">
                <button id="nav-automation" class="row" ref={&mut automation}>
                    <i:bolt/>
                    <span class="label">{text::AUTOMATION.get()}</span>
                </button>
                <button id="nav-reports" class="row" ref={&mut reports}>
                    <i:doc/>
                    <span class="label">{text::REPORTS.get()}</span>
                </button>
                <button id="nav-hosts" class="row" ref={&mut hosts}>
                    <i:server/>
                    <span class="label">{text::HOSTS.get()}</span>
                </button>
                <div class="foot-last" ref={&mut foot}>
                    <button id="nav-settings" class="row" ref={&mut settings}>
                        <i:gear/>
                        <span class="label">{text::SETTINGS.get()}</span>
                    </button>
                </div>
            </footer>
        );
        opens(doc, overview, link, Intent::Visit(None));
        for (node, page) in [
            (chat, Page::Chat),
            (automation, Page::Automation),
            (reports, Page::Reports),
            (hosts, Page::Hosts),
            (settings, Page::Settings(Section::General)),
        ] {
            opens(doc, node, link, Intent::Open(page));
        }
        on_click(doc, new_project, link, Intent::NewProject);
        for (parent, id, icon, label, intent) in [
            (
                rest_menu,
                "rest-menu",
                Icon::Chev,
                text::REST_MENU.get(),
                Intent::RestMenu as fn(NodeId) -> Intent,
            ),
            (
                foot,
                "foot-menu",
                Icon::Sun,
                text::APPEARANCE.get(),
                Intent::ThemeMenu,
            ),
        ] {
            let button = icon_button(doc, parent, id, icon, label);
            on_click(doc, button, link, intent(button));
        }
        Self {
            rest,
            rest_text,
            badge,
            nav: [overview, chat, automation, reports, hosts, settings],
            groups_node,
            groups: Keyed::default(),
            more: BTreeSet::new(),
        }
    }

    fn toggle_more(&mut self, key: String) {
        if !self.more.remove(&key) {
            self.more.insert(key);
        }
    }

    fn update(
        &mut self,
        doc: &mut Document,
        link: &Link,
        store: &Store,
        now: Timestamp,
        page: &Page,
        folded: &BTreeSet<String>,
    ) {
        let zone = store.time_zone();
        let rest = &store.status.rest;
        doc.set_attr(self.rest, "hidden", !rest.resting);
        if let Some(until) = rest.until.filter(|&until| until != Timestamp::MAX) {
            doc.set_text(self.rest_text, &text::resting_until(&clock(until, &zone)));
        } else {
            doc.set_text(self.rest_text, text::RESTING.get());
        }

        for (node, on) in self.nav.into_iter().zip([
            matches!(page, Page::Overview(_)),
            *page == Page::Chat,
            *page == Page::Automation,
            *page == Page::Reports,
            *page == Page::Hosts,
            matches!(page, Page::Settings(_)),
        ]) {
            select(doc, node, on);
        }
        mark_unread(doc, self.nav[1], store.unread(None));

        let groups = state::sidebar(&store.status, &store.projects);
        let waiting: usize = groups.iter().map(|g| g.cards.len()).sum();
        doc.set_attr(self.badge, "hidden", waiting == 0);
        doc.set_text(self.badge, &waiting.to_string());

        let draw = Draw {
            link,
            store,
            now,
            zone: &zone,
            page,
        };
        let more = &self.more;
        self.groups.sync(
            doc,
            self.groups_node,
            &groups,
            |group| group.key(),
            |doc, group| mount_group(doc, link, group),
            |doc, _, nodes, group| {
                let key = group.key();
                draw.group(doc, nodes, group, folded.contains(key), more.contains(key));
            },
        );
    }
}

/// The mark of a channel's row that has messages the owner has not seen.
fn mark_unread(doc: &mut Document, row: NodeId, unread: usize) {
    doc.toggle_class(row, "unread", unread > 0);
    doc.patch_attr(row, "title", (unread > 0).then(|| text::unread(unread)));
}

fn select(doc: &mut Document, node: NodeId, on: bool) {
    doc.toggle_class(node, "on", on);
    if on {
        doc.set_attr(node, "aria-current", "page");
    } else {
        doc.remove_attr(node, "aria-current");
    }
}

fn mount_group(doc: &mut Document, link: &Link, group: &Group) -> (NodeId, GroupNodes) {
    let key = group.key();
    let root = doc.create(Tag::Div);
    doc.add_class(root, "group");
    doc.set_attr(root, "id", format!("group-{key}"));
    let head = element(doc, root, Tag::Div, "group-head");

    let fold = element(doc, head, Tag::Button, "fold");
    doc.set_attr(fold, "id", format!("fold-{key}"));
    doc.mount_component::<AnyIcon>(fold, Icon::Chev.to_any());
    on_click(doc, fold, link, Intent::Fold(key.to_owned()));

    let name = element(doc, head, Tag::Button, "row");
    doc.add_class(name, "name");
    doc.set_attr(name, "id", format!("project-{key}"));
    let dot = project_dot(doc, name, None);
    let label = element(doc, name, Tag::Span, "label");
    let hidden_cards = state_dot(doc, name, Dot::Card);
    let count = element(doc, name, Tag::Span, "aside");
    // The work without a project has no page; its name folds it.
    match group.project {
        Some(project) => opens(doc, name, link, Intent::Visit(Some(project.slug.clone()))),
        None => on_click(doc, name, link, Intent::Fold(key.to_owned())),
    }

    let title = group
        .project
        .map_or(text::UNGROUPED.get(), |p| p.name.as_str());
    let add = icon_button(
        doc,
        head,
        &format!("add-{key}"),
        Icon::Plus,
        &text::new_task_in(title),
    );
    doc.add_class(add, "add");
    let project = group.project.map_or(String::new(), |p| p.slug.clone());
    on_click(doc, add, link, Intent::NewTask(Some(project)));

    let body = element(doc, root, Tag::Div, "group-body");
    let cards = List::mount(doc, body, "cards");
    let running = List::mount(doc, body, "running");
    let queued = List::mount(doc, body, "queued");
    let more = element(doc, body, Tag::Button, "row");
    doc.add_class(more, "more");
    doc.set_attr(more, "id", format!("more-{key}"));
    on_click(doc, more, link, Intent::More(key.to_owned()));
    let recent = List::mount(doc, body, "recent");

    (
        root,
        GroupNodes {
            root,
            fold,
            name,
            dot,
            label,
            hidden_cards,
            count,
            add,
            body,
            cards,
            running,
            queued,
            more,
            recent,
        },
    )
}

fn mount_row(doc: &mut Document, link: &Link, id: String, intent: Intent) -> (NodeId, RowNodes) {
    let row = doc.create(Tag::Button);
    doc.add_class(row, "row");
    doc.set_attr(row, "id", id);
    let dot = state_dot(doc, row, Dot::Queued);
    let label = element(doc, row, Tag::Span, "label");
    let time = element(doc, row, Tag::Span, "aside");
    let moon = element(doc, row, Tag::Span, "aside");
    doc.mount_component::<AnyIcon>(moon, Icon::Moon.to_any());
    opens(doc, row, link, intent);
    (
        row,
        RowNodes {
            dot,
            label,
            time,
            moon,
        },
    )
}

/// What the rows of the sidebar draw from.
struct Draw<'a> {
    link: &'a Link,
    store: &'a Store,
    now: Timestamp,
    zone: &'a TimeZone,
    page: &'a Page,
}

impl Draw<'_> {
    fn group(
        &self,
        doc: &mut Document,
        nodes: &mut GroupNodes,
        group: &Group,
        folded: bool,
        more: bool,
    ) {
        doc.toggle_class(nodes.root, "folded", folded);
        doc.set_attr(nodes.body, "hidden", folded);
        doc.set_attr(
            nodes.fold,
            "aria-expanded",
            if folded { "false" } else { "true" },
        );
        let fold_label = if folded {
            text::UNFOLD.get()
        } else {
            text::FOLD.get()
        };
        doc.set_attr(nodes.fold, "aria-label", fold_label);

        let name = group
            .project
            .map_or(text::UNGROUPED.get(), |p| p.name.as_str());
        set_project_color(doc, nodes.dot, group.project.map(|p| p.color));
        doc.set_text(nodes.label, name);
        doc.set_attr(
            nodes.hidden_cards,
            "hidden",
            !folded || group.cards.is_empty(),
        );
        doc.set_attr(nodes.count, "hidden", group.open == 0);
        doc.set_text(nodes.count, &group.open.to_string());
        let unread = group
            .project
            .map_or(0, |p| self.store.unread(Some(&p.slug)));
        mark_unread(doc, nodes.name, unread);
        let on = matches!(
            (self.page, group.project),
            (
                Page::Project(slug, _) | Page::ProjectSettings(slug),
                Some(project),
            ) if *slug == project.slug
        );
        select(doc, nodes.name, on);
        let add = text::new_task_in(name);
        doc.patch_attr(nodes.add, "aria-label", &add);
        doc.patch_attr(nodes.add, "title", add);

        self.cards(doc, &mut nodes.cards, &group.cards);
        self.tasks(doc, &mut nodes.running, &group.running);
        self.tasks(doc, &mut nodes.queued, &group.queued);
        doc.set_attr(nodes.more, "hidden", group.recent.is_empty());
        doc.set_text(
            nodes.more,
            if more {
                text::LESS.get()
            } else {
                text::MORE.get()
            },
        );
        doc.set_attr(nodes.recent.node, "hidden", !more);
        self.tasks(doc, &mut nodes.recent, &group.recent);
    }

    fn cards(&self, doc: &mut Document, list: &mut List, cards: &[&DecisionView]) {
        let page = |card: &DecisionView| match (&card.task, &card.project) {
            (Some(task), _) => Page::Task(task.clone()),
            // A card is in the channel and the inbox, whatever view was left.
            (None, Some(project)) => Page::Project(project.clone(), Mode::Main),
            (None, None) => Page::Overview(Mode::Main),
        };
        list.rows.sync(
            doc,
            list.node,
            cards,
            |card| card.id.as_str(),
            |doc, card| {
                let intent = Intent::OpenCard(page(card), card.id.clone());
                mount_row(doc, self.link, format!("card-{}", card.id), intent)
            },
            |doc, node, row, card| {
                set_state_dot(doc, row.dot, Dot::Card);
                doc.set_text(row.label, &card.question);
                doc.set_attr(row.time, "hidden", true);
                doc.set_attr(row.moon, "hidden", true);
                doc.patch_attr(node, "title", &card.question);
                let on = card.task.is_some() && page(card) == *self.page;
                select(doc, node, on);
            },
        );
    }

    fn tasks(&self, doc: &mut Document, list: &mut List, tasks: &[&TaskView]) {
        list.rows.sync(
            doc,
            list.node,
            tasks,
            |task| task.id.as_str(),
            |doc, task| {
                let page = Page::Task(task.id.clone());
                mount_row(
                    doc,
                    self.link,
                    format!("row-{}", task.id),
                    Intent::Open(page),
                )
            },
            |doc, node, row, task| {
                set_state_dot(doc, row.dot, Dot::from(task.state));
                doc.set_text(row.label, &task.title);
                let elapsed = task
                    .started
                    .filter(|_| task.state == TaskState::Active)
                    .map(|started| text::duration(seconds_since(self.now, started)));
                doc.set_attr(row.time, "hidden", elapsed.is_none());
                doc.set_text(row.time, elapsed.as_deref().unwrap_or_default());
                let hold = task.hold.as_ref().filter(|_| !task.state.closed());
                doc.set_attr(row.moon, "hidden", !matches!(hold, Some(Hold::Rest { .. })));
                match hold {
                    Some(hold) => doc.patch_attr(node, "title", hold_text(hold, self.zone)),
                    None => doc.patch_attr(node, "title", &task.title),
                }
                let on = matches!(self.page, Page::Task(id) if *id == task.id);
                select(doc, node, on);
            },
        );
    }
}
