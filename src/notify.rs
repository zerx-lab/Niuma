//! Desktop notifications: what of what arrives the owner is told about, once
//! each, and where a click on it leads. `main` posts them through the system.

use std::collections::{HashMap, HashSet};

use brayer::window::system::Notification;
use jiff::Timestamp;
use niuma_core::{
    DecisionView, EventKind, HubEvent, Priority, Project, Source, TaskState, TaskView, rest,
};

use crate::{
    pages::{Mode, Page, settings::Section},
    state::{Changes, Store},
    text,
};

/// What the ids of the notifications the owner tries out start with.
const TEST: &str = "test:";

/// The notification the settings send to try them out.
pub fn test(now: Timestamp) -> Notification {
    Notification {
        // Each its own, or the system would only replace the last one.
        id: format!("{TEST}{}", now.as_millisecond()),
        title: text::NOTIFY_TEST_TITLE.get().to_owned(),
        body: text::NOTIFY_TEST_BODY.get().to_owned(),
        ..Notification::default()
    }
}

pub fn is_test(id: &str) -> bool {
    id.starts_with(TEST)
}

/// Something that may be worth a notification.
#[derive(Clone, Copy)]
enum Item<'a> {
    /// A card that waits.
    Card(&'a DecisionView),
    /// A task that failed.
    Failure(&'a TaskView),
    /// An event of a channel.
    Event(&'a HubEvent),
}

impl<'a> Item<'a> {
    fn key(self) -> String {
        match self {
            Self::Card(card) => format!("card:{}", card.id),
            Self::Failure(task) => format!("failed:{}", task.id),
            Self::Event(event) => format!("event:{}", event.id),
        }
    }

    fn project(self) -> Option<&'a str> {
        match self {
            Self::Card(card) => card.project.as_deref(),
            Self::Failure(task) => task.project.as_deref(),
            Self::Event(event) => event.project.as_deref(),
        }
    }

    fn task<'s>(self, store: &'s Store) -> Option<&'s TaskView>
    where
        'a: 's,
    {
        match self {
            Self::Card(card) => card.task.as_deref().and_then(|id| store.task(id)),
            Self::Failure(task) => Some(task),
            Self::Event(event) => event.reference.as_deref().and_then(|id| store.task(id)),
        }
    }
}

/// Whether the owner is told about `item`: what the settings ask for, while
/// the window is not focused, and during a rest only what the owner allowed to
/// go on.
fn wanted(store: &Store, item: Item, focused: bool, now: Timestamp) -> bool {
    let notify = &store.settings.notify;
    let asked = match item {
        Item::Card(_) => notify.decisions,
        // A subtask's failure is its parent's to report.
        Item::Failure(task) => notify.results && task.parent.is_none(),
        Item::Event(event) => match event.kind {
            // The result of work the owner asked for is said in the channel;
            // the rest stays in its task's thread.
            EventKind::Result => notify.results && !event.thread,
            EventKind::Digest => notify.results,
            EventKind::Login => notify.logins,
            _ => false,
        },
    };
    if focused || !asked {
        return false;
    }
    let (source, priority) = item
        .task(store)
        .map_or((&Source::System, Priority::Normal), |task| {
            (&task.source, task.priority)
        });
    let project = item.project().and_then(|slug| store.project(slug));
    rest::may_start(&store.settings, project, source, priority, now).is_ok()
}

pub struct Notifier {
    /// What happened before the app started is not news.
    since: Timestamp,
    /// What was told or passed over, so that a reconnect says nothing twice.
    seen: HashSet<String>,
    /// Where a click on each posted notification leads.
    targets: HashMap<String, Page>,
}

impl Notifier {
    pub fn new(since: Timestamp) -> Self {
        Self {
            since,
            seen: HashSet::new(),
            targets: HashMap::new(),
        }
    }

    /// The notifications for what is new in `store`.
    pub fn collect(&mut self, store: &Store, focused: bool, now: Timestamp) -> Vec<Notification> {
        // Before the settings arrive their defaults would decide.
        if !store.loaded(Changes::SETTINGS) {
            return Vec::new();
        }
        let since = self.since;
        let cards = store
            .status
            .decisions
            .iter()
            .filter(|card| card.created > since)
            .map(Item::Card);
        let failures = store
            .status
            .tasks
            .iter()
            .filter(|task| {
                task.state == TaskState::Failed && task.finished.is_some_and(|at| at > since)
            })
            .map(Item::Failure);
        let events = store
            .feeds
            .values()
            .flat_map(|feed| feed.iter().rev().take_while(move |event| event.ts > since))
            .map(Item::Event);

        let mut out = Vec::new();
        for item in cards.chain(failures).chain(events) {
            let key = item.key();
            if self.seen.contains(&key) {
                continue;
            }
            if wanted(store, item, focused, now) {
                out.push(self.notification(store, item, key.clone()));
            }
            self.seen.insert(key);
        }
        out
    }

    /// Where a click on the notification `id` leads.
    pub fn target(&self, id: &str) -> Option<Page> {
        self.targets.get(id).cloned()
    }

    fn notification(&mut self, store: &Store, item: Item, id: String) -> Notification {
        let project = item.project().and_then(|slug| store.project(slug));
        let name = project.map_or(text::APP.get(), |p| p.name.as_str());
        // The view is named: the one last left may not show what arrived.
        let channel = |p: &Project| Page::Project(p.slug.clone(), Mode::Main);
        let (title, body, target) = match item {
            Item::Card(card) => (
                text::notify_card(name),
                card.question.as_str(),
                card.task.clone().map_or_else(
                    // A card of no project waits in the inbox.
                    || project.map_or(Page::Overview(Mode::Main), channel),
                    Page::Task,
                ),
            ),
            Item::Failure(task) => (
                text::notify_failed(name),
                task.title.as_str(),
                Page::Task(task.id.clone()),
            ),
            Item::Event(event) => {
                let target = item.task(store).map_or_else(
                    || project.map_or(Page::Chat, channel),
                    |task| Page::Task(task.id.clone()),
                );
                match event.kind {
                    EventKind::Login => (
                        text::NOTIFY_LOGIN.get().to_owned(),
                        event.text.as_str(),
                        Page::Settings(Section::Accounts),
                    ),
                    EventKind::Digest => (text::notify_digest(name), event.text.as_str(), target),
                    _ => (text::notify_done(name), event.text.as_str(), target),
                }
            }
        };
        self.targets.insert(id.clone(), target);
        Notification {
            id,
            title,
            body: body.lines().next().unwrap_or_default().to_owned(),
            ..Notification::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use niuma_core::{DecisionKind, RestMode, RestOverride, Settings, Status};

    use super::*;
    use crate::state::Message;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + second).expect("in range")
    }

    fn task(id: &str, source: Source, priority: Priority, parent: Option<&str>) -> TaskView {
        TaskView {
            id: id.to_owned(),
            title: id.to_owned(),
            state: TaskState::Failed,
            project: None,
            member: "lead".to_owned(),
            source,
            priority,
            repo: None,
            branch: None,
            thread_key: None,
            host: None,
            runtime: None,
            model: None,
            effort: None,
            decision: None,
            parent: parent.map(str::to_owned),
            summary: None,
            wait: None,
            hold: None,
            activity: None,
            created: at(0),
            updated: at(1),
            started: None,
            finished: Some(at(1)),
        }
    }

    fn card(id: &str, task: Option<&str>) -> DecisionView {
        DecisionView {
            id: id.to_owned(),
            kind: DecisionKind::Decision,
            project: None,
            task: task.map(str::to_owned),
            member: "lead".to_owned(),
            question: "合并吗".to_owned(),
            body: String::new(),
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            created: at(1),
        }
    }

    fn event(kind: EventKind, thread: bool) -> HubEvent {
        HubEvent {
            id: "e".to_owned(),
            client_id: None,
            ts: at(1),
            from: "lead".to_owned(),
            kind,
            text: "做完了".to_owned(),
            reference: None,
            project: None,
            thread,
            options: Vec::new(),
            recommendation: None,
            attachments: Vec::new(),
            withdrawn: None,
            answered: None,
        }
    }

    fn store(resting: bool, change: impl FnOnce(&mut Settings)) -> Store {
        let mut settings = Settings::default();
        settings.rest.enabled = false;
        if resting {
            settings.rest.manual = Some(RestOverride {
                mode: RestMode::Rest,
                until: at(3600),
            });
        }
        change(&mut settings);
        let mut store = Store::default();
        store.apply(Message::Status(Box::new(Status {
            tasks: vec![
                task("T-urgent", Source::Owner, Priority::Urgent, None),
                task("T-normal", Source::Owner, Priority::Normal, None),
                task("T-child", Source::Owner, Priority::Normal, Some("T-normal")),
            ],
            ..Status::default()
        })));
        store.apply(Message::Settings(Box::new(settings)));
        store
    }

    #[test]
    fn the_owner_is_told_what_the_settings_and_the_rest_allow() {
        let awake = store(false, |_| {});
        let resting = store(true, |_| {});
        let strict = store(true, |s| s.rest.except.owner_urgent = false);
        let quiet = store(false, |s| {
            s.notify.decisions = false;
            s.notify.results = false;
            s.notify.logins = false;
        });
        let task = |id: &str| awake.task(id).expect("in the status");
        let decision = card("D-1", None);
        let urgent_card = card("D-2", Some("T-urgent"));
        let result = event(EventKind::Result, false);
        let in_thread = event(EventKind::Result, true);
        let login = event(EventKind::Login, false);
        let notice = event(EventKind::Notice, false);
        let digest = event(EventKind::Digest, false);

        let cases = [
            ("a card", &awake, Item::Card(&decision), false, true),
            (
                "a card in front of the owner",
                &awake,
                Item::Card(&decision),
                true,
                false,
            ),
            (
                "a card during a rest",
                &resting,
                Item::Card(&decision),
                false,
                false,
            ),
            (
                "an urgent card during a rest",
                &resting,
                Item::Card(&urgent_card),
                false,
                true,
            ),
            (
                "urgent without the exception",
                &strict,
                Item::Card(&urgent_card),
                false,
                false,
            ),
            (
                "cards switched off",
                &quiet,
                Item::Card(&decision),
                false,
                false,
            ),
            (
                "a failure",
                &awake,
                Item::Failure(task("T-normal")),
                false,
                true,
            ),
            (
                "a subtask's failure",
                &awake,
                Item::Failure(task("T-child")),
                false,
                false,
            ),
            (
                "a failure during a rest",
                &resting,
                Item::Failure(task("T-normal")),
                false,
                false,
            ),
            (
                "an urgent failure",
                &resting,
                Item::Failure(task("T-urgent")),
                false,
                true,
            ),
            (
                "failures switched off",
                &quiet,
                Item::Failure(task("T-normal")),
                false,
                false,
            ),
            ("a result", &awake, Item::Event(&result), false, true),
            (
                "a result kept in its thread",
                &awake,
                Item::Event(&in_thread),
                false,
                false,
            ),
            (
                "results switched off",
                &quiet,
                Item::Event(&result),
                false,
                false,
            ),
            (
                "an account to log in",
                &awake,
                Item::Event(&login),
                false,
                true,
            ),
            (
                "logins switched off",
                &quiet,
                Item::Event(&login),
                false,
                false,
            ),
            (
                "a member's remark",
                &awake,
                Item::Event(&notice),
                false,
                false,
            ),
            (
                "the digest after a rest",
                &awake,
                Item::Event(&digest),
                false,
                true,
            ),
        ];
        for (what, store, item, focused, told) in cases {
            assert_eq!(wanted(store, item, focused, at(10)), told, "{what}");
        }
    }

    #[test]
    fn each_thing_is_told_once_and_a_click_opens_it() {
        let mut store = store(false, |_| {});
        store.apply(Message::Status(Box::new(Status {
            decisions: vec![card("D-1", Some("T-7"))],
            ..Status::default()
        })));
        let mut notifier = Notifier::new(at(0));
        let told = notifier.collect(&store, false, at(10));
        assert_eq!(told.len(), 1);
        assert_eq!(
            notifier.target(&told[0].id),
            Some(Page::Task("T-7".to_owned()))
        );
        // The same status again, as after a reconnect.
        assert!(notifier.collect(&store, false, at(20)).is_empty());
        // What was there before the app started is not news.
        assert!(
            Notifier::new(at(5))
                .collect(&store, false, at(20))
                .is_empty()
        );
    }
}
