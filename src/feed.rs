//! The messages of a channel, with cards and task results in them, and the
//! composer under them. Also what a card shares with them: attachments, names
//! and the line about the machine that is not at work.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, TryRecvError},
    thread,
};

use brayer::{
    icons::{Icon, IconHandle},
    kit::{
        Button, Completion, CompletionHover, CompletionPointer, Composer, ComposerAction,
        ComposerHandle, IconButton, KeyOutcome, ListboxAction, ListboxReveal, ListboxRow, Trigger,
        TriggerPosition,
    },
    ui::{
        Document, DropOp, EventKind, NodeId, Tag,
        css::{Image, Length, Property, Value},
        gfx::Size,
    },
};
use jiff::{Timestamp, civil};
use niuma_core::{
    DecisionKind, DecisionView, EventKind as Kind, GUEST_PREFIX, HubEvent, NewMessage,
};

use crate::{
    agent::{Agent, AgentLine},
    card::Card,
    compose::ComposeBox,
    follow::{Away, Follow},
    lightbox::{self, Shot},
    markdown::Markdown,
    pages::{Ctx, Page, settings::Latest},
    shell::{Intent, Link, set_about},
    state::{self, Changes, Command, Store},
    text::{self, Text},
    ui::{Keyed, Shown, StateView, clock, element, find_within, seconds_since, text_element},
};

/// Messages per `LoadFeed`.
const PAGE: u32 = 50;
/// A primary that has not reported for this long is offline.
const OFFLINE_AFTER: i64 = 20 * 60;
/// What `POST /api/media` takes.
const MEDIA_MAX: u64 = 25 * 1024 * 1024;
/// Messages of one sender closer than this are joined.
const JOIN: i64 = 10 * 60;

/// Asks the app to open the file dialog; the files come back as
/// [`Incoming::Paths`] on the node.
pub struct PickFiles(pub NodeId);

/// Files handed to a composer from outside the document: the file dialog or a
/// paste.
pub enum Incoming {
    Paths(Vec<PathBuf>),
    Image { name: String, png: Vec<u8> },
}

/// What outlives a page: drafts and messages on their way, per channel, and
/// the attachments already asked for.
#[derive(Default)]
pub(crate) struct Memory {
    channels: HashMap<String, Channel>,
    asked: HashSet<String>,
    next: u64,
}

#[derive(Default)]
struct Channel {
    draft: String,
    files: Vec<Attached>,
    outbox: Vec<Outgoing>,
}

struct Attached {
    /// Unique among the files of this run.
    id: String,
    name: String,
    size: u64,
    upload: Upload,
}

impl Attached {
    /// Takes what reading the file gave.
    fn take(&mut self, bytes: Result<Vec<u8>, Text>) {
        let bytes = bytes.and_then(|bytes| {
            self.size = bytes.len() as u64;
            if self.size > MEDIA_MAX {
                Err(text::FILE_TOO_LARGE)
            } else {
                Ok(bytes)
            }
        });
        self.upload = match bytes {
            Ok(bytes) => Upload::Ready(bytes),
            Err(reason) => Upload::Failed {
                bytes: Vec::new(),
                reason,
            },
        };
    }
}

enum Upload {
    Reading,
    /// Read; the channel's page starts the upload.
    Ready(Vec<u8>),
    /// `from` is how many uploads had arrived when this one started.
    Sending {
        bytes: Vec<u8>,
        from: usize,
    },
    Done(String),
    Failed {
        bytes: Vec<u8>,
        reason: Text,
    },
}

struct Outgoing {
    message: NewMessage,
    failed: bool,
}

/// The app's memory, kept with the document.
pub(crate) fn memory(doc: &mut Document) -> Rc<RefCell<Memory>> {
    let body = doc.body();
    if let Some(memory) = doc.state::<Rc<RefCell<Memory>>>(body) {
        return Rc::clone(memory);
    }
    let memory = Rc::default();
    doc.set_state(body, Rc::clone(&memory));
    memory
}

/// The name a sender goes by.
pub(crate) fn sender<'a>(store: &'a Store, from: &'a str) -> &'a str {
    match from {
        "owner" => text::ME.get(),
        "hub" => text::HUB.get(),
        id => store
            .status
            .members
            .iter()
            .find(|m| m.id == id)
            .map_or_else(
                || id.strip_prefix(GUEST_PREFIX).unwrap_or(id),
                |m| m.name.as_str(),
            ),
    }
}

/// Why nothing may happen for a while: the primary is offline, or the project
/// rests. Empty when neither.
pub(crate) fn work_note(ctx: &Ctx, project: Option<&str>) -> String {
    let store = ctx.store;
    if !store.loaded(Changes::STATUS) {
        return String::new();
    }
    let status = &store.status;
    let mut note = Vec::new();
    if status
        .hosts
        .iter()
        .find(|h| h.primary)
        .is_none_or(|h| seconds_since(ctx.now, h.seen) >= OFFLINE_AFTER)
    {
        note.push(text::PRIMARY_OFFLINE.get().to_owned());
    }
    let rest = project
        .and_then(|slug| status.project_rest.get(slug))
        .unwrap_or(&status.rest);
    if rest.resting {
        note.push(match rest.until.filter(|&until| until != Timestamp::MAX) {
            Some(until) => text::rest_until_start(&clock(until, &store.time_zone())),
            None => text::REST_NO_END.get().to_owned(),
        });
    }
    note.join(" · ")
}

/// The files of a message or a card: images inline, others as rows.
pub(crate) struct Attachments {
    host: NodeId,
    rows: Keyed<bool>,
}

impl Attachments {
    pub(crate) fn mount(doc: &mut Document, parent: NodeId) -> Self {
        Self {
            host: element(doc, parent, Tag::Div, "atts"),
            rows: Keyed::default(),
        }
    }

    pub(crate) fn update(&mut self, doc: &mut Document, ctx: &Ctx, link: &Link, urls: &[String]) {
        doc.set_attr(self.host, "hidden", urls.is_empty());
        let memory = memory(doc);
        self.rows.sync(
            doc,
            self.host,
            urls,
            String::as_str,
            |doc, _| {
                let node = doc.create(Tag::Div);
                doc.add_class(node, "att");
                doc.append_text(node, text::LOADING.get());
                (node, false)
            },
            |doc, node, shown, url| {
                if *shown {
                    return;
                }
                let Some(bytes) = ctx.store.media.get(url) else {
                    if memory.borrow_mut().asked.insert(url.clone()) {
                        let (link, url) = (link.clone(), url.clone());
                        // After the layout: a page being mounted cannot ask yet.
                        doc.after_layout(node, move |doc| {
                            link.send(doc, Intent::Ask(Box::new(Command::LoadMedia { url })));
                        });
                    }
                    return;
                };
                *shown = true;
                let name = ctx
                    .store
                    .uploads
                    .iter()
                    .find(|(_, held)| held == url)
                    .map_or_else(
                        || url.rsplit('/').next().unwrap_or(url),
                        |(name, _)| name.as_str(),
                    );
                doc.set_text(node, "");
                if let Some(mime) = image_type(bytes) {
                    let source = Value::Images([Image::Url(data_url(mime, bytes).into())].into());
                    let Some(natural) = natural_size(bytes) else {
                        let image = element(doc, node, Tag::Div, "att-image");
                        doc.set_attr(image, "role", "img");
                        doc.set_attr(image, "aria-label", name.to_owned());
                        doc.style(image).set(Property::BackgroundImage, source);
                        return;
                    };
                    let image = element(doc, node, Tag::Button, "att-image");
                    doc.set_attr(image, "aria-label", text::enlarge(name));
                    // No wider than the picture, so that only it can be clicked.
                    let width = THUMB.w.min(THUMB.h * natural.w / natural.h);
                    doc.style(image)
                        .set(Property::BackgroundImage, source.clone())
                        .set(Property::Width, Value::Length(Length::Px(width)))
                        .set(
                            Property::Height,
                            Value::Length(Length::Px(width * natural.h / natural.w)),
                        );
                    let name = name.to_owned();
                    doc.on(image, EventKind::Click, move |doc, _| {
                        let shot = Shot::of_css(name.clone(), source.clone(), natural);
                        lightbox::open(doc, shot);
                    });
                } else {
                    let row = element(doc, node, Tag::Div, "att-file");
                    IconHandle::mount(Icon::File, doc, row);
                    text_element(doc, row, Tag::Span, "att-name", name);
                    text_element(
                        doc,
                        row,
                        Tag::Span,
                        "att-size",
                        &text::size(bytes.len() as u64),
                    );
                }
            },
        );
    }
}

/// The room a picture has among the messages.
const THUMB: Size = Size { w: 320.0, h: 200.0 };

/// A picture's own size, from its header.
fn natural_size(bytes: &[u8]) -> Option<Size> {
    const LIMITS: stencil_image::Limits = stencil_image::Limits {
        side: 32_768,
        pixels: 1 << 30,
    };
    let [width, height] = LIMITS.probe(bytes)?;
    (width > 0 && height > 0).then(|| Size::new(width as f32, height as f32))
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut url = String::with_capacity(bytes.len().div_ceil(3) * 4 + mime.len() + 13);
    url.push_str("data:");
    url.push_str(mime);
    url.push_str(";base64,");
    for chunk in bytes.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for place in 0..4 {
            url.push(if place <= chunk.len() {
                char::from(DIGITS[(bits >> (18 - 6 * place)) as usize & 63])
            } else {
                '='
            });
        }
    }
    url
}

/// How an event is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Message,
    Card,
    System,
}

fn shape(event: &HubEvent) -> Shape {
    match event.kind {
        Kind::System => Shape::System,
        Kind::Decision | Kind::Menu | Kind::Proposals if event.reference.is_some() => Shape::Card,
        _ => Shape::Message,
    }
}

/// The card of an event whose card is no longer open.
fn card_of(event: &HubEvent, id: &str) -> DecisionView {
    DecisionView {
        id: id.to_owned(),
        kind: match event.kind {
            Kind::Menu => DecisionKind::Menu,
            Kind::Proposals => DecisionKind::Proposals,
            _ => DecisionKind::Decision,
        },
        project: event.project.clone(),
        task: None,
        member: event.from.clone(),
        question: event.text.clone(),
        body: String::new(),
        options: event.options.clone(),
        recommendation: event.recommendation.clone(),
        attachments: event.attachments.clone(),
        created: event.ts,
    }
}

fn day_name(day: civil::Date, today: civil::Date) -> String {
    if day == today {
        text::TODAY.get().to_owned()
    } else if today.yesterday().is_ok_and(|yesterday| yesterday == day) {
        text::YESTERDAY.get().to_owned()
    } else {
        text::date(
            (day.year() != today.year()).then_some(day.year()),
            day.month(),
            day.day(),
        )
    }
}

enum Item<'a> {
    Day { key: String, name: String },
    Event { event: &'a HubEvent, joined: bool },
}

impl Item<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Day { key, .. } => key,
            // The owner's own message keeps its row when the hub's copy comes.
            Self::Event { event, .. } => event.client_id.as_deref().unwrap_or(&event.id),
        }
    }
}

enum Row {
    Day(NodeId),
    Message {
        who: NodeId,
        time: NodeId,
        body: Box<Markdown>,
        files: Box<Attachments>,
        task: Option<NodeId>,
    },
    Card {
        who: NodeId,
        time: NodeId,
        card: Box<Card>,
    },
    System {
        line: NodeId,
        time: NodeId,
    },
}

/// A message's header: who and when.
fn head(doc: &mut Document, parent: NodeId) -> (NodeId, NodeId) {
    let head = element(doc, parent, Tag::Div, "msg-head");
    (
        element(doc, head, Tag::Span, "msg-who"),
        element(doc, head, Tag::Span, "msg-time"),
    )
}

fn link_button(doc: &mut Document, parent: NodeId, link: &Link, label: &str, page: Page) -> NodeId {
    let button = text_element(doc, parent, Tag::Button, "msg-link", label);
    doc.set_attr(button, "type", "button");
    let link = link.clone();
    doc.on(button, EventKind::Click, move |doc, ev| {
        link.go(doc, ev, Intent::Open(page.clone()));
    });
    button
}

fn build_row(doc: &mut Document, link: &Link, item: &Item) -> (NodeId, Row) {
    let node = doc.create(Tag::Div);
    let event = match item {
        Item::Day { .. } => {
            doc.add_class(node, "day");
            return (node, Row::Day(element(doc, node, Tag::Span, "day-name")));
        }
        Item::Event { event, .. } => *event,
    };
    let row = match shape(event) {
        Shape::System => {
            doc.add_class(node, "sys");
            Row::System {
                line: element(doc, node, Tag::Span, "sys-text"),
                time: element(doc, node, Tag::Span, "msg-time"),
            }
        }
        Shape::Card => {
            doc.add_class(node, "msg");
            let (who, time) = head(doc, node);
            let id = event.reference.as_deref().unwrap_or_default();
            Row::Card {
                who,
                time,
                card: Box::new(Card::mount(doc, node, link, id)),
            }
        }
        Shape::Message => {
            doc.add_class(node, "msg");
            let project = event.project.as_deref();
            set_about(doc, node, event.reference.as_deref(), project);
            let (who, time) = head(doc, node);
            let body = Box::new(Markdown::mount(doc, node));
            let files = Box::new(Attachments::mount(doc, node));
            let task = match (&event.kind, &event.reference) {
                (Kind::Result, Some(id)) => {
                    let button = link_button(doc, node, link, id, Page::Task(id.clone()));
                    doc.set_attr(button, "id", format!("msg-task-{id}"));
                    Some(button)
                }
                (Kind::Login, _) => {
                    link_button(doc, node, link, text::OPEN_HOSTS.get(), Page::Hosts);
                    None
                }
                _ => None,
            };
            Row::Message {
                who,
                time,
                body,
                files,
                task,
            }
        }
    };
    (node, row)
}

fn update_row(
    doc: &mut Document,
    ctx: &Ctx,
    link: &Link,
    node: NodeId,
    row: &mut Row,
    item: &Item,
    failed: bool,
) {
    let store = ctx.store;
    let header = |doc: &mut Document, who, time, event: &HubEvent| {
        doc.set_text(who, sender(store, &event.from));
        doc.set_text(time, &clock(event.ts, &store.time_zone()));
    };
    match (row, item) {
        (Row::Day(label), Item::Day { name, .. }) => doc.set_text(*label, name),
        (Row::System { line, time }, Item::Event { event, .. }) => {
            doc.set_text(*line, &event.text);
            doc.set_text(*time, &clock(event.ts, &store.time_zone()));
        }
        (Row::Card { who, time, card }, Item::Event { event, .. }) => {
            header(doc, *who, *time, event);
            let id = event.reference.as_deref().unwrap_or_default();
            if failed {
                card.failed(doc);
            }
            match store.status.decisions.iter().find(|d| d.id == id) {
                Some(view) => card.update(doc, ctx, view),
                None => card.update(doc, ctx, &card_of(event, id)),
            }
        }
        (
            Row::Message {
                who,
                time,
                body,
                files,
                task,
            },
            Item::Event { event, joined },
        ) => {
            header(doc, *who, *time, event);
            doc.toggle_class(node, "joined", *joined);
            doc.toggle_class(node, "own", event.from == "owner");
            body.set(doc, &event.text);
            files.update(doc, ctx, link, &event.attachments);
            if let (Some(button), Some(id)) = (task, &event.reference) {
                let title = store.task(id).map_or(id.as_str(), |t| t.title.as_str());
                doc.set_text(*button, title);
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
struct Nodes {
    scroller: NodeId,
    state: NodeId,
    list: NodeId,
    outbox: NodeId,
    jump: NodeId,
    composer: NodeId,
    files: NodeId,
    mentions: NodeId,
    compose: ComposeBox,
    note: NodeId,
}

struct Pending {
    body: Markdown,
    status: NodeId,
    retry: NodeId,
}

struct Mention {
    popup: Completion,
    trigger: Trigger,
    ids: Vec<String>,
}

/// What the feed and its handlers both change.
struct Shared {
    /// The channel: a project's slug, or `""` for the general one.
    key: String,
    link: Link,
    memory: Rc<RefCell<Memory>>,
    nodes: Nodes,
    outbox: RefCell<Keyed<Pending>>,
    chips: RefCell<Keyed<NodeId>>,
    mention: RefCell<Option<Mention>>,
    /// Members to mention: id and name.
    members: RefCell<Vec<(String, String)>>,
    /// Keeps the newest message in sight.
    follow: Follow,
    /// The newest message that was in sight.
    seen: Cell<Option<Timestamp>>,
    newest: Cell<Option<Timestamp>>,
    oldest: RefCell<Option<String>>,
    /// The `before` of the last request for older messages.
    asked_before: RefCell<Option<String>>,
    /// Whether the last message listed is the owner's.
    own_last: Cell<bool>,
    uploads: Cell<usize>,
    now: Cell<Timestamp>,
}

pub struct Feed {
    shared: Rc<Shared>,
    agent: AgentLine,
    latest: Latest,
    state: StateView,
    rows: Keyed<Row>,
    /// The card to bring in sight once it is listed.
    wanted: Option<String>,
}

impl Feed {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, project: Option<&str>) -> Self {
        let key = project.unwrap_or_default().to_owned();
        let memory = memory(doc);

        let root = element(doc, parent, Tag::Div, "feed");
        let scroller = element(doc, root, Tag::Div, "feed-scroll");
        doc.set_attr(scroller, "id", "feed-scroll");
        doc.set_attr(scroller, "tabindex", "0");
        doc.set_attr(scroller, "role", "log");
        doc.set_attr(scroller, "aria-label", text::MESSAGES.get());
        let state_host = element(doc, scroller, Tag::Div, "feed-state");
        let state = StateView::mount(doc, state_host);
        let list = element(doc, scroller, Tag::Div, "feed-list");
        doc.set_attr(list, "id", "feed-list");
        let outbox = element(doc, scroller, Tag::Div, "feed-outbox");
        doc.set_attr(outbox, "id", "feed-outbox");
        let contents = [state_host, list, outbox];
        let follow = Follow::mount(doc, root, scroller, &contents, true);

        let bar = element(doc, root, Tag::Div, "feed-jump");
        let jump = doc.mount_component::<Button>(bar, Button::default().sm(true));
        doc.set_attr(jump, "id", "feed-new");
        doc.set_attr(jump, "hidden", true);

        let composer = element(doc, root, Tag::Div, "composer");
        doc.set_attr(composer, "id", "composer");
        doc.set_attr(composer, "data-attach", "");
        let mentions = element(doc, composer, Tag::Div, "composer-mentions");
        let draft = memory
            .borrow_mut()
            .channels
            .entry(key.clone())
            .or_default()
            .draft
            .clone();
        let compose = ComposeBox::mount(
            doc,
            composer,
            Composer::default()
                .label(text::COMPOSER.get())
                .placeholder(text::COMPOSER_HINT.get())
                .value(draft)
                .min_rows(1)
                .max_rows(8)
                .trigger("@", TriggerPosition::WordStart),
            text::SEND.get(),
        );
        doc.set_attr(compose.area.input, "id", "composer-input");
        doc.set_attr(compose.send, "id", "composer-send");
        let files = doc.create(Tag::Div);
        doc.add_class(files, "composer-files");
        doc.set_attr(files, "id", "composer-files");
        doc.insert_before(compose.root, files, Some(compose.field));
        let attach = doc.mount_component::<IconButton>(
            compose.lead,
            IconButton::default()
                .icon(Icon::Plus)
                .label(text::ADD_FILES.get())
                .title(text::ADD_FILES.get()),
        );
        doc.set_attr(attach, "id", "composer-attach");
        let latest = Latest::default();
        let (held, to) = (latest.clone(), link.clone());
        let agent = AgentLine::mount(doc, compose.lead, move |doc, pick| {
            held.save(doc, &to, |settings| pick.apply(&mut settings.brain));
        });
        let note = element(doc, compose.lead, Tag::Div, "compose-note");
        doc.set_attr(note, "id", "composer-note");
        doc.set_attr(note, "hidden", true);

        let shared = Rc::new(Shared {
            key,
            link: link.clone(),
            memory,
            nodes: Nodes {
                scroller,
                state: state_host,
                list,
                outbox,
                jump,
                composer,
                files,
                mentions,
                compose,
                note,
            },
            outbox: RefCell::default(),
            chips: RefCell::default(),
            mention: RefCell::default(),
            members: RefCell::default(),
            follow,
            seen: Cell::default(),
            newest: Cell::default(),
            oldest: RefCell::default(),
            asked_before: RefCell::default(),
            own_last: Cell::new(false),
            uploads: Cell::new(0),
            now: Cell::new(Timestamp::UNIX_EPOCH),
        });
        listen(doc, &shared, attach);
        render_files(doc, &shared);
        render_outbox(doc, &shared);

        let (held, key) = (link.clone(), shared.key.clone());
        doc.after_layout(root, move |doc| {
            let load = Command::LoadFeed {
                project: Some(key),
                before: None,
                limit: PAGE,
            };
            held.send(doc, Intent::Ask(Box::new(load)));
        });

        Self {
            shared,
            agent,
            latest,
            state,
            rows: Keyed::default(),
            wanted: None,
        }
    }

    /// Brings the card `id` in sight, at once or when it arrives.
    pub fn reveal(&mut self, doc: &mut Document, id: &str) {
        self.wanted = Some(id.to_owned());
        self.show_wanted(doc);
    }

    fn show_wanted(&mut self, doc: &mut Document) {
        let Some(id) = &self.wanted else { return };
        let nodes = self.shared.nodes;
        if let Some(card) = find_within(doc, nodes.list, &format!("dcard-{id}")) {
            self.wanted = None;
            self.shared.follow.show(doc, card);
        }
    }

    pub fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let relevant = Changes::FEED
            | Changes::STATUS
            | Changes::PROJECTS
            | Changes::SETTINGS
            | Changes::TASKS
            | Changes::DETAIL
            | Changes::ACCOUNT
            | Changes::FAILURE
            | Changes::CLOCK;
        if !changes.is_empty() && !changes.any(relevant) {
            return;
        }
        let shared = Rc::clone(&self.shared);
        let store = ctx.store;
        let failed = changes.any(Changes::FAILURE);
        shared.now.set(ctx.now);
        shared.uploads.set(store.uploads.len());
        {
            let mut members = shared.members.borrow_mut();
            members.clear();
            members.extend(
                store
                    .status
                    .members
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone())),
            );
        }
        let project = (!shared.key.is_empty()).then_some(shared.key.as_str());
        let note = work_note(ctx, project);
        doc.set_attr(shared.nodes.note, "hidden", note.is_empty());
        doc.set_text(shared.nodes.note, &note);
        if changes.is_empty() || changes.any(Changes::SETTINGS) {
            self.latest.hear(&store.settings);
        }
        // A pick saves all settings, so there is none before they are known.
        let known = store.loaded(Changes::SETTINGS);
        let agent = known.then(|| Agent::of_chat(store)).flatten();
        let about = project.and_then(|slug| store.project(slug));
        self.agent.draw(doc, store, agent, about);

        let events: &[HubEvent] = store.feeds.get(&shared.key).map_or(&[], Vec::as_slice);
        {
            let mut memory = shared.memory.borrow_mut();
            let channel = memory.channels.entry(shared.key.clone()).or_default();
            // The hub's copy takes the place of what was on its way.
            channel.outbox.retain(|sent| {
                !events
                    .iter()
                    .rev()
                    .any(|e| e.client_id == sent.message.client_id)
            });
            if failed {
                for sent in &mut channel.outbox {
                    sent.failed = true;
                }
            }
            settle_uploads(&mut channel.files, &store.uploads, failed);
        }
        start_uploads(doc, &shared);
        render_files(doc, &shared);

        let waiting = shared.memory.borrow().channels[&shared.key]
            .outbox
            .is_empty();
        let shown = if !events.is_empty() || !waiting {
            None
        } else if store.loaded(Changes::FEED) {
            Some(Shown::Message {
                icon: Icon::Message,
                title: text::NO_MESSAGES.get().to_owned(),
                body: text::NO_MESSAGES_HINT.get().to_owned(),
            })
        } else {
            Some(Shown::Loading)
        };
        doc.set_attr(shared.nodes.state, "hidden", shown.is_none());
        if let Some(shown) = shown {
            self.state.show(doc, shown);
        }

        if failed {
            shared.asked_before.replace(None);
        }
        let oldest = events.first().map(|e| e.id.clone());
        let previous = shared.oldest.replace(oldest.clone());
        let scroller = shared.nodes.scroller;
        // At the very top nothing anchors the view while older messages go in
        // above it.
        if previous.is_some() && previous != oldest && doc.node(scroller).scroll.y < 1.0 {
            doc.set_scroll(scroller, 0.0, 1.0);
        }

        let zone = store.time_zone();
        let today = ctx.now.to_zoned_datetime(zone.clone()).date();
        let mut items = Vec::with_capacity(events.len() + 4);
        let (mut day, mut last) = (None, None::<&HubEvent>);
        let carded: Vec<&str> = events
            .iter()
            .filter(|event| shape(event) == Shape::Card)
            .filter_map(|event| event.reference.as_deref())
            .collect();
        for event in events {
            // The card says how it was answered or why it was withdrawn.
            if (event.answered.is_some() || event.withdrawn.is_some())
                && shape(event) == Shape::System
                && event
                    .reference
                    .as_deref()
                    .is_some_and(|id| carded.contains(&id))
            {
                continue;
            }
            let date = event.ts.to_zoned_datetime(zone.clone()).date();
            if day != Some(date) {
                (day, last) = (Some(date), None);
                items.push(Item::Day {
                    key: format!("day-{date}"),
                    name: day_name(date, today),
                });
            }
            let message = shape(event) == Shape::Message;
            let joined = message
                && last.is_some_and(|last| {
                    last.from == event.from && seconds_since(event.ts, last.ts) < JOIN
                });
            last = message.then_some(event);
            items.push(Item::Event { event, joined });
        }
        let link = &shared.link;
        self.rows.sync(
            doc,
            shared.nodes.list,
            &items,
            Item::key,
            |doc, item| build_row(doc, link, item),
            |doc, node, row, item| update_row(doc, ctx, link, node, row, item, failed),
        );
        shared.own_last.set(last.is_some_and(|e| e.from == "owner"));
        render_outbox(doc, &shared);

        let newest = events.last().map(|e| e.ts);
        shared.newest.set(newest);
        self.show_wanted(doc);
        if store.loaded(Changes::FEED) {
            // Not among what is here: it must not pull the reader away later.
            self.wanted = None;
        }
        if shared.follow.pinned() {
            caught_up(doc, &shared);
        } else {
            let count = state::unread(events, shared.seen.get());
            doc.set_attr(shared.nodes.jump, "hidden", count == 0);
            if count > 0 {
                doc.patch_component::<Button>(
                    shared.nodes.jump,
                    Button::default()
                        .label(text::unread(count))
                        .icon(Some(Icon::ArrowDown))
                        .sm(true),
                );
            }
        }
    }
}

/// The newest message is in sight.
fn caught_up(doc: &mut Document, shared: &Shared) {
    shared.seen.set(shared.newest.get());
    doc.set_attr(shared.nodes.jump, "hidden", true);
}

/// Goes to the newest message and keeps it in sight.
fn go_to_end(doc: &mut Document, shared: &Shared) {
    shared.follow.pin(doc);
    caught_up(doc, shared);
}

fn load_older(doc: &mut Document, shared: &Shared) {
    let Some(oldest) = shared.oldest.borrow().clone() else {
        return;
    };
    if shared.asked_before.borrow().as_ref() == Some(&oldest) {
        return;
    }
    shared.asked_before.replace(Some(oldest.clone()));
    let load = Command::LoadFeed {
        project: Some(shared.key.clone()),
        before: Some(oldest),
        limit: PAGE,
    };
    shared.link.send(doc, Intent::Ask(Box::new(load)));
}

fn listen(doc: &mut Document, shared: &Rc<Shared>, attach: NodeId) {
    let nodes = shared.nodes;

    let held = Rc::clone(shared);
    doc.on(nodes.scroller, EventKind::Scroll, move |doc, ev| {
        if ev.target != held.nodes.scroller {
            return;
        }
        if doc.node(held.nodes.scroller).scroll.y < 400.0 {
            load_older(doc, &held);
        }
    });
    let held = Rc::clone(shared);
    doc.on_action::<Away>(nodes.scroller, move |doc, away| {
        if !away.0 {
            caught_up(doc, &held);
        }
        true
    });

    let held = Rc::clone(shared);
    doc.on(nodes.jump, EventKind::Click, move |doc, _| {
        go_to_end(doc, &held)
    });

    let held = Rc::clone(shared);
    doc.on_action::<ComposerAction>(nodes.compose.field, move |doc, action| {
        match action {
            ComposerAction::Input(value) => {
                set_draft(&held, value);
                refresh_send(doc, &held);
            }
            ComposerAction::Submit(value) => submit(doc, &held, value),
            ComposerAction::Trigger(trigger) => suggest(doc, &held, trigger),
            ComposerAction::TriggerEnd => close_mentions(doc, &held),
        }
        true
    });

    // Ahead of the field, so that Enter picks a member instead of sending.
    let held = Rc::clone(shared);
    doc.on_capture(nodes.composer, EventKind::KeyDown, move |doc, ev| {
        let Some(popup) = held.mention.borrow().as_ref().map(|m| m.popup) else {
            return;
        };
        match popup.key(doc, ev) {
            KeyOutcome::Ignored => return,
            KeyOutcome::Select(index) => {
                popup.select(doc, index, ListboxReveal::Nearest);
            }
            KeyOutcome::Accept(index) => accept(doc, &held, index),
            KeyOutcome::Dismiss => close_mentions(doc, &held),
        }
        ev.prevent();
        ev.stop();
    });

    let held = Rc::clone(shared);
    doc.on(nodes.compose.send, EventKind::Click, move |doc, _| {
        let draft = held.nodes.compose.area.value(doc);
        submit(doc, &held, &draft);
    });

    let composer = nodes.composer;
    doc.on(attach, EventKind::Click, move |doc, _| {
        doc.emit(composer, PickFiles(composer));
    });

    let held = Rc::clone(shared);
    doc.on_action::<Incoming>(composer, move |doc, incoming| {
        match incoming {
            Incoming::Paths(paths) => add_paths(doc, &held, paths),
            Incoming::Image { name, png } => {
                let mut file = new_file(&held, name.clone());
                file.take(Ok(png.clone()));
                with_channel(&held, |channel| channel.files.push(file));
                start_uploads(doc, &held);
                render_files(doc, &held);
            }
        }
        true
    });

    // Files may be dropped anywhere on the channel.
    let Some(root) = doc.parent(composer) else {
        return;
    };
    doc.on(root, EventKind::DragOver, |_, ev| {
        if ev.kinds.files > 0 {
            ev.set_drop_operation(Some(DropOp::Copy));
            ev.prevent();
        }
    });
    let held = Rc::clone(shared);
    doc.on(root, EventKind::Drop, move |doc, ev| {
        if let Some(data) = &ev.data {
            add_paths(doc, &held, &data.files);
            ev.prevent();
        }
    });
}

fn with_channel<R>(shared: &Shared, f: impl FnOnce(&mut Channel) -> R) -> R {
    f(shared
        .memory
        .borrow_mut()
        .channels
        .entry(shared.key.clone())
        .or_default())
}

fn set_draft(shared: &Shared, value: &str) {
    with_channel(shared, |channel| value.clone_into(&mut channel.draft));
}

/// Whether there is something to send and every file of it has arrived.
fn sendable(channel: &Channel, draft: &str) -> bool {
    channel
        .files
        .iter()
        .all(|f| matches!(f.upload, Upload::Done(_)))
        && (!draft.trim().is_empty() || !channel.files.is_empty())
}

fn refresh_send(doc: &mut Document, shared: &Shared) {
    let draft = shared.nodes.compose.area.value(doc);
    let ready = with_channel(shared, |channel| sendable(channel, &draft));
    shared.nodes.compose.set_sendable(doc, ready);
}

fn submit(doc: &mut Document, shared: &Rc<Shared>, draft: &str) {
    let id = {
        let mut memory = shared.memory.borrow_mut();
        memory.next += 1;
        format!("app-{}-{}", shared.now.get().as_millisecond(), memory.next)
    };
    let message = with_channel(shared, |channel| {
        if !sendable(channel, draft) {
            return None;
        }
        let attachments = channel
            .files
            .drain(..)
            .filter_map(|f| match f.upload {
                Upload::Done(url) => Some(url),
                _ => None,
            })
            .collect();
        let message = NewMessage {
            text: draft.trim().to_owned(),
            client_id: Some(id),
            project: (!shared.key.is_empty()).then(|| shared.key.clone()),
            attachments,
            ..NewMessage::default()
        };
        channel.draft.clear();
        channel.outbox.push(Outgoing {
            message: message.clone(),
            failed: false,
        });
        Some(message)
    });
    let Some(message) = message else {
        return;
    };
    shared.nodes.compose.area.set_value(doc, "");
    close_mentions(doc, shared);
    render_files(doc, shared);
    render_outbox(doc, shared);
    doc.set_attr(shared.nodes.state, "hidden", true);
    go_to_end(doc, shared);
    shared
        .link
        .send(doc, Intent::Ask(Box::new(Command::Send(message))));
}

/// The messages on their way, after what the channel has.
fn render_outbox(doc: &mut Document, shared: &Rc<Shared>) {
    let items: Vec<(String, String, bool)> = with_channel(shared, |channel| {
        channel
            .outbox
            .iter()
            .map(|sent| {
                (
                    sent.message.client_id.clone().unwrap_or_default(),
                    sent.message.text.clone(),
                    sent.failed,
                )
            })
            .collect()
    });
    let own_last = shared.own_last.get();
    shared.outbox.borrow_mut().sync(
        doc,
        shared.nodes.outbox,
        &items,
        |(id, ..)| id,
        |doc, (id, ..)| {
            let node = doc.create(Tag::Div);
            doc.add_class(node, "msg");
            doc.add_class(node, "own");
            doc.add_class(node, "pending");
            let (who, _) = head(doc, node);
            doc.set_text(who, text::ME.get());
            let body = Markdown::mount(doc, node);
            let line = element(doc, node, Tag::Div, "msg-state");
            let status = element(doc, line, Tag::Span, "msg-status");
            let retry = text_element(doc, line, Tag::Button, "msg-link", text::RETRY.get());
            doc.set_attr(retry, "type", "button");
            let (held, id) = (Rc::clone(shared), id.clone());
            doc.on(retry, EventKind::Click, move |doc, _| {
                let message = with_channel(&held, |channel| {
                    let sent = channel
                        .outbox
                        .iter_mut()
                        .find(|sent| sent.message.client_id.as_ref() == Some(&id))?;
                    sent.failed = false;
                    Some(sent.message.clone())
                });
                if let Some(message) = message {
                    render_outbox(doc, &held);
                    let send = Intent::Ask(Box::new(Command::Send(message)));
                    held.link.send(doc, send);
                }
            });
            (
                node,
                Pending {
                    body,
                    status,
                    retry,
                },
            )
        },
        |doc, node, pending, (_, body, failed)| {
            doc.toggle_class(node, "joined", own_last);
            doc.toggle_class(node, "failed", *failed);
            pending.body.set(doc, body);
            doc.set_text(
                pending.status,
                if *failed {
                    text::NOT_SENT.get()
                } else {
                    text::SENDING.get()
                },
            );
            doc.set_attr(pending.retry, "hidden", !failed);
        },
    );
}

fn add_paths(doc: &mut Document, shared: &Rc<Shared>, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let mut wanted = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
            .into_owned();
        let file = new_file(shared, name);
        wanted.push((file.id.clone(), path.clone()));
        with_channel(shared, |channel| channel.files.push(file));
    }
    render_files(doc, shared);

    // Not here: a file in the cloud or on another machine may take minutes.
    let (send, files) = mpsc::channel();
    let wake = doc.work_wake();
    thread::spawn(move || {
        for (id, path) in wanted {
            if send.send((id, read_file(&path))).is_err() {
                return;
            }
            wake.wake();
        }
    });
    // The draft outlives the page, so its files arrive on the body.
    let (memory, key, link) = (
        Rc::clone(&shared.memory),
        shared.key.clone(),
        shared.link.clone(),
    );
    let body = doc.body();
    doc.after_work_for(body, move |doc| {
        let mut arrived = false;
        let done = loop {
            let (id, bytes) = match files.try_recv() {
                Ok(file) => file,
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            };
            let mut memory = memory.borrow_mut();
            // It may have been taken out of the draft meanwhile.
            if let Some(file) = memory
                .channels
                .get_mut(&key)
                .and_then(|channel| channel.files.iter_mut().find(|file| file.id == id))
            {
                file.take(bytes);
                arrived = true;
            }
        };
        if arrived {
            link.send(doc, Intent::Redraw);
        }
        done
    });
}

/// A file for the draft, still to be read.
fn new_file(shared: &Shared, name: String) -> Attached {
    let mut memory = shared.memory.borrow_mut();
    memory.next += 1;
    Attached {
        id: format!("file-{}", memory.next),
        name,
        size: 0,
        upload: Upload::Reading,
    }
}

/// Only a regular file: reading a pipe or a device may never end.
fn read_file(path: &Path) -> Result<Vec<u8>, Text> {
    match std::fs::metadata(path) {
        Ok(file) if file.is_file() && file.len() > MEDIA_MAX => Err(text::FILE_TOO_LARGE),
        Ok(file) if file.is_file() => std::fs::read(path).map_err(|_| text::FILE_UNREADABLE),
        _ => Err(text::FILE_UNREADABLE),
    }
}

/// Sends the files that were read on their way.
fn start_uploads(doc: &mut Document, shared: &Shared) {
    let from = shared.uploads.get();
    let commands: Vec<Command> = with_channel(shared, |channel| {
        channel
            .files
            .iter_mut()
            .filter_map(|file| {
                let Upload::Ready(bytes) = &mut file.upload else {
                    return None;
                };
                let bytes = std::mem::take(bytes);
                let command = Command::UploadMedia {
                    name: file.name.clone(),
                    bytes: bytes.clone(),
                };
                file.upload = Upload::Sending { bytes, from };
                Some(command)
            })
            .collect()
    });
    for command in commands {
        shared.link.send(doc, Intent::Ask(Box::new(command)));
    }
}

/// Gives each upload on its way the address that arrived for it.
fn settle_uploads(files: &mut [Attached], uploads: &[(String, String)], failed: bool) {
    for at in 0..files.len() {
        let Upload::Sending { from, .. } = files[at].upload else {
            continue;
        };
        let arrived = uploads.iter().skip(from).find(|(name, url)| {
            *name == files[at].name
                && !files
                    .iter()
                    .any(|f| matches!(&f.upload, Upload::Done(held) if held == url))
        });
        if let Some((_, url)) = arrived {
            files[at].upload = Upload::Done(url.clone());
        } else if failed && let Upload::Sending { bytes, .. } = &mut files[at].upload {
            let bytes = std::mem::take(bytes);
            files[at].upload = Upload::Failed {
                bytes,
                reason: text::UPLOAD_FAILED,
            };
        }
    }
}

/// The files of the draft, each with its state and a way to take it out.
fn render_files(doc: &mut Document, shared: &Rc<Shared>) {
    // Name, size line, whether it failed and whether it can be tried again.
    let items: Vec<(String, String, String, bool, bool)> = with_channel(shared, |channel| {
        channel
            .files
            .iter()
            .map(|f| {
                let (status, failed, again) = match &f.upload {
                    Upload::Reading | Upload::Ready(_) | Upload::Sending { .. } => {
                        (text::UPLOADING.get().to_owned(), false, false)
                    }
                    Upload::Done(_) => (text::size(f.size), false, false),
                    Upload::Failed { bytes, reason } => {
                        (reason.get().to_owned(), true, !bytes.is_empty())
                    }
                };
                (f.id.clone(), f.name.clone(), status, failed, again)
            })
            .collect()
    });
    doc.set_attr(shared.nodes.files, "hidden", items.is_empty());
    shared.chips.borrow_mut().sync(
        doc,
        shared.nodes.files,
        &items,
        |(id, ..)| id,
        |doc, (id, name, ..)| {
            let node = doc.create(Tag::Div);
            doc.add_class(node, "chip");
            text_element(doc, node, Tag::Span, "chip-name", name);
            let status = element(doc, node, Tag::Span, "chip-status");
            let retry = text_element(doc, node, Tag::Button, "msg-link", text::RETRY.get());
            doc.set_attr(retry, "type", "button");
            let remove = doc.mount_component::<IconButton>(
                node,
                IconButton::default()
                    .icon(Icon::X)
                    .label(text::remove_file(name))
                    .title(text::REMOVE.get()),
            );
            element(doc, node, Tag::Div, "chip-bar");
            let (held, wanted) = (Rc::clone(shared), id.clone());
            doc.on(remove, EventKind::Click, move |doc, _| {
                with_channel(&held, |channel| channel.files.retain(|f| f.id != wanted));
                render_files(doc, &held);
                held.nodes.compose.area.focus(doc);
            });
            let (held, wanted) = (Rc::clone(shared), id.clone());
            doc.on(retry, EventKind::Click, move |doc, _| {
                with_channel(&held, |channel| {
                    if let Some(file) = channel.files.iter_mut().find(|f| f.id == wanted)
                        && let Upload::Failed { bytes, .. } = &mut file.upload
                    {
                        file.upload = Upload::Ready(std::mem::take(bytes));
                    }
                });
                start_uploads(doc, &held);
                render_files(doc, &held);
            });
            (node, status)
        },
        |doc, node, status, (_, _, line, failed, again)| {
            doc.set_text(*status, line);
            doc.toggle_class(node, "failed", *failed);
            doc.toggle_class(node, "sending", line == text::UPLOADING.get());
            if let Some(&retry) = doc.children(node).get(2) {
                doc.set_attr(retry, "hidden", !again);
            }
        },
    );
    refresh_send(doc, shared);
}

/// The members that match what follows `@`.
fn suggest(doc: &mut Document, shared: &Rc<Shared>, trigger: &Trigger) {
    close_mentions(doc, shared);
    let query = trigger.query.to_lowercase();
    let (ids, rows): (Vec<String>, Vec<ListboxRow>) = shared
        .members
        .borrow()
        .iter()
        .filter(|(id, name)| {
            id.to_lowercase().contains(&query) || name.to_lowercase().contains(&query)
        })
        .map(|(id, name)| {
            let row = ListboxRow {
                label: name.clone(),
                detail: id.clone(),
                ..ListboxRow::default()
            };
            (id.clone(), row)
        })
        .unzip();
    if rows.is_empty() {
        return;
    }
    let popup = Completion::mount_in(
        doc,
        shared.nodes.mentions,
        "mentions",
        text::MENTION.get(),
        &rows,
        8,
        CompletionPointer::KeepFocus,
        CompletionHover::Select,
    );
    let held = Rc::clone(shared);
    doc.on_action::<ListboxAction>(popup.root(), move |doc, action| {
        if let ListboxAction::Activate(index, _) = action {
            accept(doc, &held, *index);
        }
        true
    });
    shared.mention.replace(Some(Mention {
        popup,
        trigger: trigger.clone(),
        ids,
    }));
}

fn close_mentions(doc: &mut Document, shared: &Shared) {
    let mention = shared.mention.borrow_mut().take();
    if let Some(mention) = mention {
        mention.popup.remove(doc);
    }
}

fn accept(doc: &mut Document, shared: &Shared, index: usize) {
    let mention = shared.mention.borrow_mut().take();
    let Some(mention) = mention else {
        return;
    };
    mention.popup.remove(doc);
    if let Some(id) = mention.ids.get(index) {
        let field = ComposerHandle {
            area: shared.nodes.compose.area,
        };
        field.accept(doc, &mention.trigger, &format!("@{id} "));
        set_draft(shared, &shared.nodes.compose.area.value(doc));
        refresh_send(doc, shared);
    }
}

/// What the tests of the feed, its cards and the overview drive the app with.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        prelude::*,
        ui::NodeId,
    };

    use crate::Niuma;

    /// The demo app in a window of this height.
    pub(crate) fn open(height: f32) -> Session<Niuma> {
        let mut session = Session::<Niuma>::new(vec!["--demo".to_owned()]).expect("a GPU");
        let viewport = Viewport {
            width: 1200.0,
            height,
            scale: 1.0,
        };
        session
            .open("niuma", PathBuf::new(), viewport, false, "")
            .expect("boots");
        session
    }

    pub(crate) fn run(session: &mut Session<Niuma>, commands: &[&str]) {
        for command in commands {
            session.control(command).0.expect(command);
        }
    }

    pub(crate) fn node(session: &mut Session<Niuma>, id: &str) -> NodeId {
        session.app().ui().get_element_by_id(id).expect(id)
    }

    pub(crate) fn text_of(session: &mut Session<Niuma>, id: &str) -> String {
        let node = node(session, id);
        session.app().ui().text_content(node)
    }

    /// Whether the element exists and nothing around it is hidden.
    pub(crate) fn shown(session: &mut Session<Niuma>, id: &str) -> bool {
        let doc = session.app().ui();
        doc.get_element_by_id(id).is_some_and(|node| {
            std::iter::once(node)
                .chain(doc.ancestors(node))
                .all(|node| doc.attr(node, "hidden").is_none())
        })
    }
}

#[cfg(test)]
mod tests {
    use brayer::{harness::Session, prelude::*};

    use super::testing::{node, open, run, shown, text_of};
    use crate::Niuma;

    #[test]
    fn a_sent_message_shows_once() {
        let mut session = open(900.0);
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "click \"#composer-input\"",
                "type \"发版前跑一遍回归\"",
                "key Enter",
            ],
        );
        fn times(session: &mut Session<Niuma>) -> usize {
            text_of(session, "feed-scroll")
                .matches("发版前跑一遍回归")
                .count()
        }
        assert_eq!(times(&mut session), 1, "at once, before the hub answers");
        run(&mut session, &["wait 500"]);
        assert_eq!(times(&mut session), 1, "replaced by the real one");
    }

    #[test]
    fn a_feed_scrolled_up_stays_and_counts_what_arrives() {
        let mut session = open(420.0);
        // The lead answers a moment after the owner writes.
        run(
            &mut session,
            &[
                "click \"#project-tern\"",
                "wait 300",
                "click \"#composer-input\"",
                "type \"进展如何\"",
                "key Enter",
                "wait 300",
                "hover \"#feed-scroll\"",
                "wheel 0 -400",
                "wait 500",
            ],
        );
        let scroller = node(&mut session, "feed-scroll");
        let doc = session.app().ui();
        let at = doc.node(scroller).scroll.y;
        assert!(at < doc.max_scroll(scroller).y - 8.0, "scrolled up");
        assert!(!shown(&mut session, "feed-new"));

        run(&mut session, &["wait 2000"]);
        assert_eq!(session.app().ui().node(scroller).scroll.y, at);
        assert!(shown(&mut session, "feed-new"));
        assert!(text_of(&mut session, "feed-new").contains('1'));
    }
}
