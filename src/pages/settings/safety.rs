//! What notifies the owner, and which commands a run may not execute.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    kit::SwitchHandle,
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{NotifySettings, Settings};

use super::{Latest, form, form::Form};
use crate::{
    access::{Alerts, Permission},
    pages::{Ctx, View},
    shell::{Intent, Link},
    state::Changes,
    text,
    ui::{element, text_element},
};

/// The switches of the notifications: id, words, and the setting they hold.
type Kind = (
    &'static str,
    text::Text,
    fn(&NotifySettings) -> bool,
    fn(&mut NotifySettings, bool),
);

const KINDS: [Kind; 3] = [
    (
        "notify-decisions",
        text::NOTIFY_DECISIONS,
        |n| n.decisions,
        |n, on| n.decisions = on,
    ),
    (
        "notify-results",
        text::NOTIFY_RESULTS,
        |n| n.results,
        |n, on| n.results = on,
    ),
    (
        "notify-logins",
        text::NOTIFY_LOGINS,
        |n| n.logins,
        |n, on| n.logins = on,
    ),
];

/// The notifications of this machine: on or off, why not, and a way to try
/// them.
struct Machine {
    switch: SwitchHandle,
    state: NodeId,
    /// The way to the system's settings, while those refuse.
    blocked: NodeId,
    test: NodeId,
}

/// A row with a button at its end, hidden at first.
fn action(
    doc: &mut Document,
    parent: NodeId,
    id: &str,
    words: (text::Text, text::Text),
    label: text::Text,
    link: &Link,
    intent: Intent,
) -> NodeId {
    let row = element(doc, parent, Tag::Div, "frm-bar");
    doc.set_attr(row, "hidden", true);
    let about = element(doc, row, Tag::Div, "frm-words");
    text_element(doc, about, Tag::Span, "frm-item-name", words.0.get());
    text_element(doc, about, Tag::P, "frm-hint", words.1.get());
    let link = link.clone();
    form::button(doc, row, id, label.get(), move |doc| {
        link.send(doc, intent.clone());
    });
    row
}

impl Machine {
    fn mount(doc: &mut Document, parent: NodeId, link: &Link) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_NOTIFY.get(),
            text::SECTION_NOTIFY_HINT.get(),
        );
        let slot = element(doc, card, Tag::Div, "frm-switch");
        let words = element(doc, slot, Tag::Div, "frm-words");
        let label = text::NOTIFY_SYSTEM.get();
        text_element(doc, words, Tag::Span, "frm-item-name", label);
        let state = element(doc, words, Tag::P, "frm-hint");
        doc.set_attr(state, "id", "notify-state");
        doc.set_attr(state, "role", "status");
        let turns = link.clone();
        let switch = form::toggle(doc, slot, "notify-on", label, move |doc, on| {
            turns.send(doc, Intent::Notifications(on));
        });
        let blocked = action(
            doc,
            card,
            "notify-open-settings",
            (text::NOTIFY_BLOCKED, text::NOTIFY_BLOCKED_HINT),
            text::NOTIFY_OPEN_SETTINGS,
            link,
            Intent::NotificationSettings,
        );
        let test = action(
            doc,
            card,
            "notify-test",
            (text::NOTIFY_TEST, text::NOTIFY_TEST_HINT),
            text::NOTIFY_TEST_SEND,
            link,
            Intent::TestNotification,
        );
        Self {
            switch,
            state,
            blocked,
            test,
        }
    }

    fn show(&self, doc: &mut Document, alerts: Alerts) {
        let state = match alerts.permission {
            Permission::Unavailable => text::NOTIFY_UNAVAILABLE,
            _ if alerts.asking => text::NOTIFY_ASKING,
            Permission::Denied => text::NOTIFY_DENIED,
            _ if alerts.on => text::NOTIFY_ON,
            Permission::Granted => text::NOTIFY_OFF,
            Permission::Unknown | Permission::NotAsked => text::NOTIFY_NOT_ASKED,
        };
        doc.set_text(self.state, state.get());
        // A click turned the switch already; the system may have refused.
        self.switch.set_checked(doc, alerts.on || alerts.asking);
        self.switch
            .set_disabled(doc, alerts.permission == Permission::Unavailable);
        let denied = alerts.permission == Permission::Denied;
        form::show(doc, self.blocked, denied && !alerts.asking);
        form::show(doc, self.test, alerts.on);
    }
}

pub struct Notify {
    latest: Latest,
    machine: Machine,
    switches: [SwitchHandle; 3],
}

impl Notify {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let machine = Machine::mount(doc, parent, link);
        let card = form::group(
            doc,
            parent,
            text::NOTIFY_KINDS.get(),
            text::NOTIFY_KINDS_HINT.get(),
        );
        let switches = KINDS.map(|(id, label, _, set)| {
            let (latest, link) = (latest.clone(), link.clone());
            form::switch(doc, card, id, label.get(), "", move |doc, on| {
                latest.save(doc, &link, |s| set(&mut s.notify, on));
            })
        });
        Self {
            latest,
            machine,
            switches,
        }
    }
}

impl View for Notify {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        self.machine.show(doc, ctx.alerts);
        if changes.any(Changes::SETTINGS) {
            let notify = self.latest.get().notify.clone();
            for (switch, (_, _, get, _)) in self.switches.iter_mut().zip(KINDS) {
                switch.set_checked(doc, get(&notify));
            }
        }
    }
}

pub struct Safety {
    latest: Latest,
    form: Rc<RefCell<Form<Settings>>>,
}

/// A titled list of commands, one a line.
fn commands(doc: &mut Document, parent: NodeId, title: &str, lines: &[&str]) {
    let block = element(doc, parent, Tag::Div, "frm-commands");
    text_element(doc, block, Tag::H3, "frm-label", title);
    let list = element(doc, block, Tag::Ul, "frm-mono");
    for line in lines {
        text_element(doc, list, Tag::Li, "frm-gate", line);
    }
}

impl Safety {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_SAFETY.get(),
            text::SECTION_SAFETY_HINT.get(),
        );
        commands(
            doc,
            card,
            text::GATE_APPROVABLE.get(),
            &[
                "gh pr merge",
                "gh pr review --approve",
                "gh release create",
                "gh repo edit",
                "cargo | npm | bun | pnpm publish",
                "git push --force",
                text::GATE_DEFAULT_BRANCH.get(),
            ],
        );
        commands(
            doc,
            card,
            text::GATE_NEVER.get(),
            &[
                "gh repo delete",
                "gh secret",
                "rm -rf /  rm -rf ~",
                "pkill",
                "killall",
            ],
        );

        let mut fields = Form::<Settings>::default();
        fields.area(
            doc,
            card,
            (
                "gates-extra",
                text::GATE_EXTRA.get(),
                text::GATE_EXTRA_HINT.get(),
            ),
            "kubectl delete",
            |s| s.gates.extra.join("\n"),
            |s, value| {
                s.gates.extra = form::lines(value);
                Ok(())
            },
        );
        let save = fields.footer(doc, card, "gates-save", text::SAVE.get());
        let form = Rc::new(RefCell::new(fields));
        {
            let (form, latest, link) = (Rc::clone(&form), latest.clone(), link.clone());
            doc.on(save, EventKind::Click, move |doc, _| {
                latest.submit(doc, &link, &form);
            });
        }
        Self { latest, form }
    }
}

impl View for Safety {
    fn update(&mut self, doc: &mut Document, _ctx: &Ctx, changes: Changes) {
        if changes.any(Changes::SETTINGS) {
            let settings = self.latest.get();
            let mut form = self.form.borrow_mut();
            form.merge(doc, &settings);
            form.confirm_saved(doc);
        }
    }
}
