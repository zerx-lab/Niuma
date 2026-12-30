//! Building feed events.

use std::sync::{Mutex, PoisonError};

use jiff::Timestamp;
use niuma_core::model::{DecisionMeta, EventKind, HubEvent, TaskMeta};

/// Crockford's base32: its digits sort as their values do.
const DIGITS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// An event still without its id and time.
#[must_use]
pub struct Say(HubEvent);

/// `from` is a member's id, `owner` or `hub`.
pub fn say(kind: EventKind, from: &str, text: impl Into<String>) -> Say {
    Say(HubEvent {
        id: String::new(),
        client_id: None,
        ts: Timestamp::UNIX_EPOCH,
        from: from.to_owned(),
        kind,
        text: text.into(),
        reference: None,
        project: None,
        thread: false,
        options: Vec::new(),
        recommendation: None,
        attachments: Vec::new(),
        withdrawn: None,
        answered: None,
    })
}

impl Say {
    /// About this task, in its project.
    pub fn task(mut self, task: &TaskMeta) -> Self {
        self.0.reference = Some(task.id.clone());
        self.0.project.clone_from(&task.project);
        self
    }

    /// About this card, in its project. An event that asks carries the card's
    /// choices.
    pub fn card(mut self, card: &DecisionMeta) -> Self {
        self.0.reference = Some(card.id.clone());
        self.0.project.clone_from(&card.project);
        if self.0.kind.asks() {
            self.0.options.clone_from(&card.options);
            self.0.recommendation.clone_from(&card.recommendation);
            self.0.attachments.clone_from(&card.attachments);
        }
        self
    }

    /// The channel; none is the general one.
    pub fn project(mut self, slug: Option<&str>) -> Self {
        self.0.project = slug.map(str::to_owned);
        self
    }

    /// Part of a task's conversation, not of the project's channel.
    pub fn thread(mut self) -> Self {
        self.0.thread = true;
        self
    }

    pub fn build(self, now: Timestamp) -> HubEvent {
        HubEvent {
            id: id(now),
            ts: now,
            ..self.0
        }
    }
}

/// `E-`, the milliseconds and a random tail, so ids sort by time. Within one
/// millisecond the tail counts up, so this process's events keep their order.
fn id(now: Timestamp) -> String {
    static LAST: Mutex<(u64, u64)> = Mutex::new((0, 0));
    let millis = u64::try_from(now.as_millisecond()).unwrap_or(0);
    let tail = {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0 == millis {
            last.1 += 1;
        } else {
            // 39 bits, which leaves the eighth digit room to count up.
            *last = (millis, rand::random::<u64>() >> 25);
        }
        last.1
    };
    let mut id = String::with_capacity(20);
    id.push_str("E-");
    for (value, digits) in [(millis, 10), (tail, 8)] {
        for place in (0..digits).rev() {
            id.push(char::from(DIGITS[(value >> (place * 5)) as usize % 32]));
        }
    }
    id
}
