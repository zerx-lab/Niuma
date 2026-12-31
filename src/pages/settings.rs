//! The settings: a list of sections and the one that is open. A form saves as a
//! whole, a switch at once; both start from the settings last heard.

use std::{
    cell::{Ref, RefCell},
    rc::Rc,
};

use brayer::ui::{Document, EventKind, NodeId, ScrollBlock, Tag};
use niuma_core::Settings;

mod accounts;
pub mod form;
mod general;
mod members;
pub mod rest;
mod runtimes;
mod safety;
#[cfg(test)]
mod tests;
mod version;

use self::form::Form;
use super::{Ctx, Page, View};
use crate::{
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Shown, StateView, element, page_header, text_element},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    General,
    Members,
    Runtimes,
    Accounts,
    Rest,
    Notify,
    Safety,
}

impl Section {
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Members,
        Self::Runtimes,
        Self::Accounts,
        Self::Rest,
        Self::Notify,
        Self::Safety,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::General => "section-general",
            Self::Members => "section-members",
            Self::Runtimes => "section-runtimes",
            Self::Accounts => "section-accounts",
            Self::Rest => "section-rest",
            Self::Notify => "section-notify",
            Self::Safety => "section-safety",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::General => text::SECTION_GENERAL.get(),
            Self::Members => text::SECTION_MEMBERS.get(),
            Self::Runtimes => text::SECTION_RUNTIMES.get(),
            Self::Accounts => text::SECTION_ACCOUNTS.get(),
            Self::Rest => text::SECTION_REST.get(),
            Self::Notify => text::SECTION_NOTIFY.get(),
            Self::Safety => text::SECTION_SAFETY.get(),
        }
    }
}

/// The settings as last heard, with what was changed from here since, so that
/// two quick changes do not undo each other.
#[derive(Clone, Default)]
pub struct Latest(Rc<RefCell<Settings>>);

impl Latest {
    pub fn get(&self) -> Ref<'_, Settings> {
        self.0.borrow()
    }

    pub fn hear(&self, settings: &Settings) {
        self.0.borrow_mut().clone_from(settings);
    }

    /// Sends the settings with `change` made.
    pub fn save(&self, doc: &mut Document, link: &Link, change: impl FnOnce(&mut Settings)) {
        let mut next = self.get().clone();
        change(&mut next);
        self.0.borrow_mut().clone_from(&next);
        link.send(
            doc,
            Intent::Ask(Box::new(Command::SaveSettings(Box::new(next)))),
        );
    }

    /// Sends the settings with the fields of `form` in them, when they are
    /// right.
    pub fn submit(&self, doc: &mut Document, link: &Link, form: &RefCell<Form<Settings>>) {
        let base = self.get().clone();
        let next = form.borrow_mut().submit(doc, &base);
        if let Some(next) = next {
            self.save(doc, link, |settings| *settings = next);
        }
    }
}

pub struct SettingsPage {
    loading: NodeId,
    body: NodeId,
    state: StateView,
    panel: Box<dyn View>,
    latest: Latest,
    /// Whether the panel has had the settings.
    shown: bool,
}

impl SettingsPage {
    pub fn mount(
        doc: &mut Document,
        bar: NodeId,
        view: NodeId,
        link: &Link,
        section: Section,
    ) -> Self {
        page_header(doc, bar, text::SETTINGS.get());
        let root = element(doc, view, Tag::Div, "settings");
        let list = element(doc, root, Tag::Nav, "sections");
        for other in Section::ALL {
            let row = element(doc, list, Tag::Button, "row");
            doc.set_attr(row, "id", other.id());
            text_element(doc, row, Tag::Span, "label", other.title());
            if other == section {
                doc.add_class(row, "on");
                doc.set_attr(row, "aria-current", "page");
                // On a narrow window the list is one line that scrolls.
                doc.after_layout(row, move |doc| {
                    doc.scroll_into_view(row, ScrollBlock::Nearest);
                });
            }
            let link = link.clone();
            doc.on(row, EventKind::Click, move |doc, _| {
                link.send(doc, Intent::Open(Page::Settings(other)));
            });
        }
        let scroll = element(doc, root, Tag::Div, "section-scroll");
        let loading = element(doc, scroll, Tag::Div, "frm-loading");
        let state = StateView::mount(doc, loading);
        let body = element(doc, scroll, Tag::Div, "frm-page");
        doc.set_attr(body, "hidden", true);
        let latest = Latest::default();
        let panel: Box<dyn View> = match section {
            Section::General => Box::new(general::General::mount(doc, body, link, latest.clone())),
            Section::Members => Box::new(members::Members::mount(doc, body, link, latest.clone())),
            Section::Runtimes => {
                Box::new(runtimes::Runtimes::mount(doc, body, link, latest.clone()))
            }
            Section::Accounts => {
                Box::new(accounts::Accounts::mount(doc, body, link, latest.clone()))
            }
            Section::Rest => Box::new(rest::RestSection::mount(doc, body, link, latest.clone())),
            Section::Notify => Box::new(safety::Notify::mount(doc, body, link, latest.clone())),
            Section::Safety => Box::new(safety::Safety::mount(doc, body, link, latest.clone())),
        };
        Self {
            loading,
            body,
            state,
            panel,
            latest,
            shown: false,
        }
    }
}

impl View for SettingsPage {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, mut changes: Changes) {
        if !ctx.store.loaded(Changes::SETTINGS) {
            self.state.show(doc, Shown::Loading);
            return;
        }
        if !self.shown {
            self.shown = true;
            form::show(doc, self.loading, false);
            form::show(doc, self.body, true);
            changes |= Changes::SETTINGS
                | Changes::STATUS
                | Changes::PROJECTS
                | Changes::ACCOUNT
                | Changes::FILES;
        }
        if changes.any(Changes::SETTINGS) {
            self.latest.hear(&ctx.store.settings);
        }
        self.panel.update(doc, ctx, changes);
    }
}
