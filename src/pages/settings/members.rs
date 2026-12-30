//! The team's members: the list, and one open to edit or to add. A member's
//! name, role and instructions are its profile file; runtimes, model, autonomy
//! and whether it works are settings.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use brayer::{
    kit::{ComboHandle, SwitchHandle},
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{MemberSettings, MemberView, Op, RuntimeView, store::is_slug};
use serde::de::IgnoredAny;

use super::{
    Latest,
    form::{self, Dropdown, Form, Order},
    general::{autonomy_id, autonomy_of, filled},
};
use crate::{
    pages::{Ctx, View},
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Keyed, element, text_element},
};

/// What a member's page edits.
#[derive(Clone, Default)]
struct Draft {
    id: String,
    name: String,
    about: String,
    /// The instructions, the body of `profile.md`.
    profile: String,
    own: MemberSettings,
}

#[derive(Default)]
struct Known {
    members: Vec<MemberView>,
    runtimes: Vec<RuntimeView>,
    /// The open member's profile file as read, and its body.
    file: Option<(String, String)>,
}

struct Editor {
    /// None while a new member is typed.
    id: Option<String>,
    node: NodeId,
    title: NodeId,
    form: Rc<RefCell<Form<Draft>>>,
    runtimes: Order,
    model: ComboHandle,
    suggested: Vec<String>,
    autonomy: Dropdown,
    enabled: Option<SwitchHandle>,
}

struct Item {
    id: String,
    name: String,
    about: String,
    meta: String,
    disabled: bool,
}

struct State {
    link: Link,
    latest: Latest,
    known: RefCell<Known>,
    host: NodeId,
    editor: RefCell<Option<Editor>>,
}

pub struct Members {
    state: Rc<State>,
    list: NodeId,
    empty: NodeId,
    rows: Keyed<[NodeId; 4]>,
}

fn profile_path(id: &str) -> String {
    format!("agents/{id}/profile.md")
}

/// Whether the text can name a member: a slug without stray dashes.
fn is_member_id(id: &str) -> bool {
    is_slug(id) && !id.starts_with('-') && !id.ends_with('-') && !id.contains("--")
}

impl State {
    /// The member `id` as it is stored now.
    fn draft(&self, id: &str) -> Draft {
        let known = self.known.borrow();
        let member = known.members.iter().find(|m| m.id == id);
        Draft {
            id: id.to_owned(),
            name: member.map(|m| m.name.clone()).unwrap_or_default(),
            about: member.map(|m| m.about.clone()).unwrap_or_default(),
            profile: known
                .file
                .as_ref()
                .map(|(_, body)| body.clone())
                .unwrap_or_default(),
            own: self
                .latest
                .get()
                .members
                .get(id)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn close(&self, doc: &mut Document) {
        if let Some(editor) = self.editor.borrow_mut().take() {
            doc.remove(editor.node);
        }
    }

    /// Opens the member `id`, or an empty one to add.
    fn open(self: &Rc<Self>, doc: &mut Document, id: Option<String>) {
        self.close(doc);
        self.known.borrow_mut().file = None;
        let node = element(doc, self.host, Tag::Div, "frm-editor");
        doc.set_attr(node, "id", "member-editor");
        let title = text_element(doc, node, Tag::H2, "frm-title", text::MEMBER_NEW.get());
        let card = element(doc, node, Tag::Div, "frm-card");
        let mut form = Form::<Draft>::default();

        if id.is_none() {
            let weak = Rc::downgrade(self);
            form.text(
                doc,
                card,
                (
                    "member-id",
                    text::MEMBER_ID.get(),
                    text::MEMBER_ID_HINT.get(),
                ),
                "designer",
                |d| d.id.clone(),
                move |d, value| {
                    let value = value.trim();
                    if !is_member_id(value) {
                        return Err(text::MEMBER_ID_INVALID.get().to_owned());
                    }
                    if value != d.id && weak.upgrade().is_some_and(|state| state.taken(value)) {
                        return Err(text::MEMBER_ID_TAKEN.get().to_owned());
                    }
                    value.clone_into(&mut d.id);
                    Ok(())
                },
            );
        }
        form.text(
            doc,
            card,
            ("member-name", text::NAME.get(), ""),
            text::MEMBER_NAME_PLACEHOLDER.get(),
            |d| d.name.clone(),
            |d, value| {
                if value.trim().is_empty() {
                    return Err(text::NAME_MISSING.get().to_owned());
                }
                value.trim().clone_into(&mut d.name);
                Ok(())
            },
        );
        form.text(
            doc,
            card,
            ("member-about", text::MEMBER_ABOUT.get(), ""),
            text::MEMBER_ABOUT_PLACEHOLDER.get(),
            |d| d.about.clone(),
            |d, value| {
                value.trim().clone_into(&mut d.about);
                Ok(())
            },
        );
        form.area(
            doc,
            card,
            (
                "member-profile",
                text::MEMBER_PROFILE.get(),
                text::MEMBER_PROFILE_HINT.get(),
            ),
            "",
            |d| d.profile.trim_end().to_owned(),
            |d, value| {
                value.trim_end().clone_into(&mut d.profile);
                Ok(())
            },
        );
        let runtimes = form.custom(
            doc,
            card,
            ("member-runtimes", text::RUNTIME_ORDER.get(), ""),
            |doc, slot| {
                Order::new(
                    doc,
                    slot,
                    "member-order",
                    text::ORDER_FOLLOWS.get(),
                    |_, _| {},
                )
            },
            |d| form::join_lines(&d.own.runtimes),
            |d, value| {
                d.own.runtimes = form::lines(value);
                Ok(())
            },
        );
        let model = form.combo(
            doc,
            card,
            ("member-model", text::MODEL.get(), ""),
            text::MODEL_DEFAULT.get(),
            |d| d.own.model.clone().unwrap_or_default(),
            |d, value| {
                d.own.model = filled(value);
                Ok(())
            },
        );
        let autonomy = form.select(
            doc,
            card,
            ("member-autonomy", text::AUTONOMY.get(), ""),
            |d| {
                d.own
                    .autonomy
                    .map(autonomy_id)
                    .unwrap_or_default()
                    .to_owned()
            },
            |d, value| {
                d.own.autonomy = autonomy_of(value);
                Ok(())
            },
        );
        let enabled = id.clone().map(|id| {
            let weak = Rc::downgrade(self);
            form::switch(
                doc,
                card,
                "member-enabled",
                text::MEMBER_ENABLED.get(),
                text::MEMBER_ENABLED_HINT.get(),
                move |doc, on| {
                    let Some(state) = weak.upgrade() else {
                        return;
                    };
                    state.latest.save(doc, &state.link, |s| {
                        let own = s.members.entry(id.clone()).or_default();
                        own.disabled = !on;
                        if *own == MemberSettings::default() {
                            s.members.remove(&id);
                        }
                    });
                },
            )
        });

        let save = form.footer(doc, card, "member-save", text::SAVE.get());
        let weak = Rc::downgrade(self);
        doc.on(save, EventKind::Click, move |doc, _| {
            if let Some(state) = weak.upgrade() {
                state.save(doc);
            }
        });
        let bar = element(doc, node, Tag::Div, "frm-bar");
        let weak = Rc::downgrade(self);
        form::button(doc, bar, "member-close", text::CLOSE.get(), move |doc| {
            if let Some(state) = weak.upgrade() {
                state.close(doc);
            }
        });

        if let Some(id) = &id {
            self.link.send(
                doc,
                Intent::Ask(Box::new(Command::ReadFile {
                    path: profile_path(id),
                })),
            );
        }
        *self.editor.borrow_mut() = Some(Editor {
            id,
            node,
            title,
            form: Rc::new(RefCell::new(form)),
            runtimes,
            model,
            suggested: Vec::new(),
            autonomy,
            enabled,
        });
        self.fill(doc);
    }

    fn taken(&self, id: &str) -> bool {
        self.known.borrow().members.iter().any(|m| m.id == id)
            || self.latest.get().members.contains_key(id)
    }

    /// Writes what is stored into the open editor.
    fn fill(&self, doc: &mut Document) {
        let mut held = self.editor.borrow_mut();
        let Some(editor) = held.as_mut() else {
            return;
        };
        let stored = editor.id.as_deref().map(|id| self.draft(id));
        let known = self.known.borrow();
        editor.runtimes.items(
            doc,
            known
                .runtimes
                .iter()
                .map(|r| (r.id.clone(), r.name.clone()))
                .collect(),
        );
        let team = self.latest.get().autonomy;
        let options: Vec<(String, String)> =
            std::iter::once((String::new(), text::follows_team(text::level(team))))
                .chain(
                    [
                        niuma_core::Autonomy::Onboarding,
                        niuma_core::Autonomy::Assisted,
                        niuma_core::Autonomy::Autonomous,
                    ]
                    .map(|level| (autonomy_id(level).to_owned(), text::level(level).to_owned())),
                )
                .collect();
        if let Some(stored) = &stored {
            editor.form.borrow_mut().merge(doc, stored);
            doc.set_text(editor.title, &text::member_edit(&stored.name));
            if let Some(enabled) = editor.enabled {
                enabled.set_checked(doc, !stored.own.disabled);
            }
        }
        form::set_options(doc, editor.autonomy, &options);
        let chosen = editor.runtimes.chosen();
        let first = chosen.first().map(String::as_str);
        let mut models: Vec<String> = known
            .runtimes
            .iter()
            .filter(|r| first.is_none_or(|id| r.id == id))
            .flat_map(|r| r.models.iter().map(|(id, _)| id.clone()))
            .collect();
        models.sort_unstable();
        models.dedup();
        if editor.suggested != models {
            editor.model.set_suggestions(doc, models.clone());
            editor.suggested = models;
        }
    }

    fn save(&self, doc: &mut Document) {
        let Some((id, form)) = self
            .editor
            .borrow()
            .as_ref()
            .map(|editor| (editor.id.clone(), Rc::clone(&editor.form)))
        else {
            return;
        };
        if id.is_some() && self.known.borrow().file.is_none() {
            form.borrow_mut()
                .status(doc, Some(text::MEMBER_PROFILE_LOADING.get()));
            return;
        }
        let base = self.draft(id.as_deref().unwrap_or_default());
        let Some(next) = form.borrow_mut().submit(doc, &base) else {
            return;
        };
        let added = id.is_none();
        if added
            || next.name != base.name
            || next.about != base.about
            || next.profile != base.profile.trim_end()
        {
            self.link.send(
                doc,
                Intent::Ask(Box::new(Command::Act(Op::SaveMember {
                    id: next.id.clone(),
                    name: next.name.clone(),
                    about: next.about.clone(),
                    profile: next.profile.clone(),
                }))),
            );
        }
        if next.own != base.own {
            self.latest.save(doc, &self.link, |s| {
                if next.own == MemberSettings::default() {
                    s.members.remove(&next.id);
                } else {
                    s.members.insert(next.id.clone(), next.own.clone());
                }
            });
        }
        if added {
            // The editor now edits that member, whose profile is what was
            // just sent.
            if let Some(editor) = self.editor.borrow_mut().as_mut() {
                editor.id = Some(next.id.clone());
                if let Some(row) = editor.form.borrow().row("member-id") {
                    form::show(doc, row.root, false);
                }
                doc.set_text(editor.title, &text::member_edit(&next.name));
            }
            self.known.borrow_mut().file = Some((String::new(), next.profile.clone()));
        }
    }
}

impl Members {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_MEMBERS.get(),
            text::SECTION_MEMBERS_HINT.get(),
        );
        let list = element(doc, card, Tag::Div, "frm-list");
        doc.set_attr(list, "id", "member-list");
        let empty = form::note(doc, card, text::MEMBERS_EMPTY.get());
        let bar = element(doc, card, Tag::Div, "frm-bar");
        let host = element(doc, parent, Tag::Div, "frm-slot");
        let state = Rc::new(State {
            link: link.clone(),
            latest,
            known: RefCell::default(),
            host,
            editor: RefCell::default(),
        });
        let weak = Rc::downgrade(&state);
        form::button(doc, bar, "member-add", text::MEMBER_ADD.get(), move |doc| {
            if let Some(state) = weak.upgrade() {
                state.open(doc, None);
            }
        });
        Self {
            state,
            list,
            empty,
            rows: Keyed::default(),
        }
    }

    fn items(&self) -> Vec<Item> {
        let known = self.state.known.borrow();
        let settings = self.state.latest.get();
        let mut ids: Vec<&str> = known.members.iter().map(|m| m.id.as_str()).collect();
        ids.extend(
            settings
                .members
                .keys()
                .map(String::as_str)
                .filter(|id| !known.members.iter().any(|m| m.id == *id)),
        );
        let runtime = |id: &String| {
            known
                .runtimes
                .iter()
                .find(|r| r.id == *id)
                .map_or_else(|| id.clone(), |r| r.name.clone())
        };
        ids.into_iter()
            .map(|id| {
                let member = known.members.iter().find(|m| m.id == id);
                let own = settings.members.get(id).cloned().unwrap_or_default();
                let order = if own.runtimes.is_empty() {
                    text::DEFAULT_ORDER.get().to_owned()
                } else {
                    let names: Vec<String> = own.runtimes.iter().map(runtime).collect();
                    names.join(" → ")
                };
                let model = own.model.as_deref().unwrap_or(text::MODEL_DEFAULT.get());
                let level = text::level(own.autonomy.unwrap_or(settings.autonomy));
                Item {
                    id: id.to_owned(),
                    name: member.map_or_else(|| id.to_owned(), |m| m.name.clone()),
                    about: member.map(|m| m.about.clone()).unwrap_or_default(),
                    meta: format!("{order} · {model} · {level}"),
                    disabled: own.disabled,
                }
            })
            .collect()
    }

    fn paint(&mut self, doc: &mut Document) {
        let items = self.items();
        form::show(doc, self.empty, items.is_empty());
        let weak: Weak<State> = Rc::downgrade(&self.state);
        self.rows.sync(
            doc,
            self.list,
            &items,
            |item| &item.id,
            |doc, item| {
                let row = doc.create(Tag::Button);
                doc.add_class(row, "frm-item");
                doc.set_attr(row, "id", format!("member-{}", item.id));
                let head = element(doc, row, Tag::Span, "frm-item-head");
                let name = element(doc, head, Tag::Span, "frm-item-name");
                let tag = text_element(doc, head, Tag::Span, "frm-tag", text::DISABLED.get());
                let about = element(doc, row, Tag::Span, "frm-item-about");
                let meta = element(doc, row, Tag::Span, "frm-item-meta");
                let (state, id) = (weak.clone(), item.id.clone());
                doc.on(row, EventKind::Click, move |doc, _| {
                    if let Some(state) = state.upgrade() {
                        state.open(doc, Some(id.clone()));
                    }
                });
                (row, [name, about, meta, tag])
            },
            |doc, _, [name, about, meta, tag], item| {
                doc.set_text(*name, &item.name);
                doc.set_text(*about, &item.about);
                doc.set_text(*meta, &item.meta);
                form::show(doc, *tag, item.disabled);
            },
        );
    }
}

impl View for Members {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if changes.any(Changes::STATUS) {
            let mut known = self.state.known.borrow_mut();
            known.members.clone_from(&ctx.store.status.members);
            known.runtimes.clone_from(&ctx.store.status.runtimes);
        }
        if changes.any(Changes::FILES) {
            let open = self
                .state
                .editor
                .borrow()
                .as_ref()
                .and_then(|editor| editor.id.as_deref().map(profile_path));
            if let Some(text) = open.and_then(|path| ctx.store.documents.get(&path)) {
                let mut known = self.state.known.borrow_mut();
                if known.file.as_ref().is_none_or(|(raw, _)| raw != text) {
                    // A file without front matter is all instructions.
                    let body = niuma_core::doc::parse::<IgnoredAny>(text)
                        .map_or_else(|_| text.clone(), |(_, body)| body);
                    known.file = Some((text.clone(), body));
                }
            }
        }
        if changes.any(Changes::SETTINGS | Changes::STATUS) {
            self.paint(doc);
        }
        if changes.any(Changes::SETTINGS | Changes::STATUS | Changes::FILES) {
            self.state.fill(doc);
            if changes.any(Changes::SETTINGS | Changes::STATUS)
                && let Some(editor) = self.state.editor.borrow().as_ref()
            {
                editor.form.borrow_mut().confirm_saved(doc);
            }
        }
    }
}
