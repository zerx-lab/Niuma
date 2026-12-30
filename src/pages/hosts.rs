//! The machines of the team: whether each is there, its load, the runtimes
//! and accounts on it, what it runs, and how to add another.

use brayer::{
    icons::Icon,
    ui::{Document, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{AccountState, AccountView, HostView, RuntimeView, TaskView};

use super::{
    Ctx, View,
    settings::{form, rest},
    tasks::TaskRow,
};
use crate::{
    shell::Link,
    state::Changes,
    text,
    ui::{
        Header, Keyed, Shown, StateView, element, page_header, relative_time, seconds_since,
        text_element,
    },
};

/// A machine that has not reported for this long counts as offline.
const OFFLINE_AFTER: i64 = 11 * 60;

/// What a machine says about one of its accounts.
pub fn account_state(held: &AccountView, now: Timestamp, zone: &TimeZone) -> String {
    match held.state {
        AccountState::Ok => text::ACCOUNT_OK.get().to_owned(),
        AccountState::Cooldown => held.until.map_or_else(
            || text::ACCOUNT_COOLDOWN.get().to_owned(),
            |until| text::account_cooldown_until(&rest::when(now, until, zone)),
        ),
        AccountState::NeedsLogin => text::ACCOUNT_NEEDS_LOGIN.get().to_owned(),
        AccountState::Off => text::ACCOUNT_OFF.get().to_owned(),
    }
}

/// The nodes of one machine's card that change.
struct Card {
    state: NodeId,
    about: NodeId,
    load: NodeId,
    runtimes: NodeId,
    accounts: NodeId,
    tasks: NodeId,
    idle: NodeId,
    rows: Keyed<TaskRow>,
}

impl Card {
    fn build(doc: &mut Document, name: &str) -> (NodeId, Self) {
        let node = doc.create(Tag::Section);
        doc.add_class(node, "host");
        doc.set_attr(node, "id", format!("host-{name}"));
        let head = element(doc, node, Tag::Div, "host-head");
        text_element(doc, head, Tag::H2, "frm-title", name);
        let state = element(doc, head, Tag::Span, "host-state");
        let about = element(doc, node, Tag::P, "frm-item-meta");
        let load = element(doc, node, Tag::P, "host-load");
        let facts = element(doc, node, Tag::Div, "frm-card");
        let line = |doc: &mut Document, label: &str| {
            let row = element(doc, facts, Tag::Div, "frm-row");
            text_element(doc, row, Tag::Span, "frm-label", label);
            let values = element(doc, row, Tag::Div, "frm-control");
            doc.add_class(values, "host-values");
            values
        };
        let runtimes = line(doc, "Runtime");
        let accounts = line(doc, text::SECTION_ACCOUNTS.get());
        let running = element(doc, node, Tag::Div, "frm-card");
        let tasks = element(doc, running, Tag::Div, "host-tasks");
        let idle = form::note(doc, running, text::HOST_IDLE.get());
        (
            node,
            Self {
                state,
                about,
                load,
                runtimes,
                accounts,
                tasks,
                idle,
                rows: Keyed::default(),
            },
        )
    }

    fn update(&mut self, doc: &mut Document, ctx: &Ctx, link: &Link, host: &HostView) {
        let online = seconds_since(ctx.now, host.seen) < OFFLINE_AFTER;
        let mut states = Vec::with_capacity(3);
        if host.primary {
            states.push(text::HOST_PRIMARY.get().to_owned());
        }
        states.push(if online {
            text::HOST_ONLINE.get().to_owned()
        } else {
            text::host_offline(&relative_time(ctx.now, host.seen))
        });
        if online && host.load.owner_active {
            states.push(text::HOST_OWNER_ACTIVE.get().to_owned());
        }
        doc.set_text(self.state, &states.join(" · "));
        doc.toggle_class(self.state, "offline", !online);

        let mut about = vec![
            format!("{} {}", host.os, host.arch),
            format!("niumad {}", host.version),
        ];
        if !host.caps.is_empty() {
            about.push(text::list(&host.caps));
        }
        doc.set_text(self.about, &about.join(" · "));
        doc.set_text(
            self.load,
            &text::host_load(&host.load, host.running.len(), host.max_parallel),
        );
        // What an offline machine last said about its load is not its load.
        form::show(doc, self.load, online);

        let runtimes: Vec<String> = host
            .runtimes
            .iter()
            .map(|id| runtime_line(id, &ctx.store.status.runtimes))
            .collect();
        lines(doc, self.runtimes, &runtimes, text::HOST_NO_RUNTIME.get());
        let zone = ctx.store.time_zone();
        let accounts: Vec<String> = host
            .accounts
            .iter()
            .map(|held| {
                let name = if held.label.is_empty() {
                    &held.id
                } else {
                    &held.label
                };
                text::account_on_host(name, &held.runtime, &account_state(held, ctx.now, &zone))
            })
            .collect();
        lines(doc, self.accounts, &accounts, text::HOST_NO_ACCOUNT.get());

        let tasks: Vec<&TaskView> = host
            .running
            .iter()
            .filter_map(|id| ctx.store.status.tasks.iter().find(|task| task.id == *id))
            .collect();
        form::show(doc, self.idle, tasks.is_empty());
        self.rows.sync(
            doc,
            self.tasks,
            &tasks,
            |task| &task.id,
            |doc, task| TaskRow::build(doc, link, &task.id),
            |doc, _, row, task| row.update(doc, ctx, task, true),
        );
    }
}

fn runtime_line(id: &str, known: &[RuntimeView]) -> String {
    known.iter().find(|held| held.id == id).map_or_else(
        || id.to_owned(),
        |held| text::runtime_on_host(&held.name, held.protocol, held.version.as_deref()),
    )
}

/// Makes `parent` hold one span a line, or `none`.
fn lines(doc: &mut Document, parent: NodeId, lines: &[String], none: &str) {
    let none = [none.to_owned()];
    let wanted = if lines.is_empty() { &none[..] } else { lines };
    if doc.text_content(parent) == wanted.concat() {
        return;
    }
    for child in doc.children(parent).to_vec() {
        doc.remove(child);
    }
    for line in wanted {
        text_element(doc, parent, Tag::Span, "", line);
    }
}

pub struct Hosts {
    link: Link,
    header: Header,
    loading: NodeId,
    state: StateView,
    body: NodeId,
    list: NodeId,
    join: NodeId,
    cards: Keyed<Card>,
    /// The hub the join commands name.
    hub: Option<String>,
    painted: bool,
}

impl Hosts {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        let header = page_header(doc, bar, text::HOSTS.get());
        let root = element(doc, view, Tag::Div, "settings");
        let loading = element(doc, root, Tag::Div, "frm-loading");
        let state = StateView::mount(doc, loading);
        let body = element(doc, root, Tag::Div, "frm-page");
        doc.set_attr(body, "hidden", true);
        let list = element(doc, body, Tag::Div, "hosts");
        let card = form::group(doc, body, text::HOST_ADD.get(), text::HOST_ADD_HINT.get());
        let join = element(doc, card, Tag::Div, "frm-login");
        let mut hosts = Self {
            link: link.clone(),
            header,
            loading,
            state,
            body,
            list,
            join,
            cards: Keyed::default(),
            hub: None,
            painted: false,
        };
        hosts.paint_join(doc, None);
        hosts
    }

    fn paint_join(&mut self, doc: &mut Document, hub: Option<&str>) {
        for child in doc.children(self.join).to_vec() {
            doc.remove(child);
        }
        match hub {
            Some(url) => {
                form::note(doc, self.join, text::HOST_JOIN_STEP.get());
                form::command_line(doc, self.join, "host-join", &format!("niumad join {url}"));
                form::note(doc, self.join, text::HOST_SERVICE_STEP.get());
                form::command_line(doc, self.join, "host-service", "niumad service install");
            }
            None => {
                form::note(doc, self.join, text::HOST_JOIN_NO_HUB.get());
            }
        }
        self.hub = hub.map(str::to_owned);
    }
}

impl View for Hosts {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if ctx.store.hub.as_deref() != self.hub.as_deref() {
            self.paint_join(doc, ctx.store.hub.as_deref());
        }
        if !ctx.store.loaded(Changes::STATUS) {
            self.state.show(doc, Shown::Loading);
            return;
        }
        // A page opened later is first updated with no changes.
        if self.painted && !changes.any(Changes::STATUS | Changes::CLOCK | Changes::SETTINGS) {
            return;
        }
        self.painted = true;
        let hosts = &ctx.store.status.hosts;
        form::show(doc, self.body, true);
        form::show(doc, self.loading, hosts.is_empty());
        if hosts.is_empty() {
            self.state.show(
                doc,
                Shown::Message {
                    icon: Icon::Server,
                    title: text::NO_HOSTS.get().to_owned(),
                    body: text::NO_HOSTS_HINT.get().to_owned(),
                },
            );
        }
        let running = hosts.iter().map(|host| host.running.len()).sum();
        doc.set_text(self.header.meta, &text::hosts(hosts.len(), running));
        let link = &self.link;
        self.cards.sync(
            doc,
            self.list,
            hosts,
            |host| &host.name,
            |doc, host| Card::build(doc, &host.name),
            |doc, _, card, host| card.update(doc, ctx, link, host),
        );
    }
}
