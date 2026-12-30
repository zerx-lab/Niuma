//! What notifies the owner, and which commands a run may not execute.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    kit::SwitchHandle,
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{NotifySettings, Settings};

use super::{Latest, form, form::Form};
use crate::{
    pages::{Ctx, View},
    shell::Link,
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

pub struct Notify {
    latest: Latest,
    switches: [SwitchHandle; 3],
}

impl Notify {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_NOTIFY.get(),
            text::SECTION_NOTIFY_HINT.get(),
        );
        let switches = KINDS.map(|(id, label, _, set)| {
            let (latest, link) = (latest.clone(), link.clone());
            form::switch(doc, card, id, label.get(), "", move |doc, on| {
                latest.save(doc, &link, |s| set(&mut s.notify, on));
            })
        });
        Self { latest, switches }
    }
}

impl View for Notify {
    fn update(&mut self, doc: &mut Document, _ctx: &Ctx, changes: Changes) {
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
