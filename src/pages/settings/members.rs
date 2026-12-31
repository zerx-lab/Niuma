//! The team's members: the list, and the dialog that adds or edits one. A
//! member's name, role and instructions are its profile file; runtimes, model,
//! autonomy and whether it works are settings.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use brayer::{
    kit::{ComboHandle, DialogHandle, SelectAction, SwitchHandle},
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_acp::catalog;
use niuma_core::{Autonomy, MemberSettings, MemberView, Op, RuntimeView, store::is_slug};
use serde::de::IgnoredAny;

use super::{
    Latest,
    form::{self, Control as _, Dropdown, Form, Order},
    general::{autonomy_id, autonomy_of, filled},
};
use crate::{
    agent::{installed, offered},
    pages::{Ctx, View},
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Keyed, element, text_element},
};

/// What a member's dialog edits.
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

impl Known {
    fn runtime(&self, id: &str) -> Option<&RuntimeView> {
        self.runtimes.iter().find(|r| r.id == id)
    }

    fn runtime_name(&self, id: &str) -> String {
        self.runtime(id)
            .map(|r| r.name.as_str())
            .or_else(|| catalog::runtime(id).map(|r| r.name))
            .unwrap_or(id)
            .to_owned()
    }
}

/// The open dialog.
struct Editor {
    /// None while a new member is typed.
    id: Option<String>,
    dialog: DialogHandle,
    form: Rc<RefCell<Form<Draft>>>,
    runtime: Dropdown,
    /// The choices last given to `runtime`; giving them again would close its
    /// menu.
    runtimes: Vec<(String, String)>,
    fallback: Order,
    model: ComboHandle,
    model_hint: NodeId,
    /// The runtime the model is for.
    lead: String,
    suggested: Vec<String>,
    effort: Dropdown,
    efforts: Vec<(String, String)>,
    autonomy: Dropdown,
    levels: Vec<(String, String)>,
}

struct Item {
    id: String,
    name: String,
    about: String,
    meta: String,
    /// Why its first runtime cannot work.
    problem: Option<String>,
    disabled: bool,
}

struct Row {
    name: NodeId,
    about: NodeId,
    meta: NodeId,
    problem: NodeId,
    enabled: SwitchHandle,
}

struct State {
    link: Link,
    latest: Latest,
    known: RefCell<Known>,
    editor: RefCell<Option<Editor>>,
}

pub struct Members {
    state: Rc<State>,
    list: NodeId,
    empty: NodeId,
    rows: Keyed<Row>,
}

fn profile_path(id: &str) -> String {
    format!("agents/{id}/profile.md")
}

/// Whether the text can name a member: a slug without stray dashes.
fn is_member_id(id: &str) -> bool {
    is_slug(id) && !id.starts_with('-') && !id.ends_with('-') && !id.contains("--")
}

/// Gives `dropdown` its choices when they are not those of `given`.
fn offer(
    doc: &mut Document,
    dropdown: Dropdown,
    given: &mut Vec<(String, String)>,
    options: Vec<(String, String)>,
) {
    let chosen = dropdown.value(doc);
    if *given != options || !options.iter().any(|(id, _)| *id == chosen) {
        form::set_options(doc, dropdown, &options);
        *given = options;
    }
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

    /// The runtime a member starts with that chose `runtime`, which is empty
    /// for the default order.
    fn lead(&self, runtime: &str) -> String {
        if !runtime.is_empty() {
            return runtime.to_owned();
        }
        let known = self.known.borrow();
        let settings = self.latest.get();
        let lead = settings.default_runtime(installed(&known.runtimes));
        lead.unwrap_or_default().to_owned()
    }

    fn turned_off(&self, runtime: &str) -> bool {
        self.latest
            .get()
            .runtimes
            .get(runtime)
            .is_some_and(|own| own.disabled)
    }

    /// The default order as a choice, naming what it starts with.
    fn default_label(&self, known: &Known) -> String {
        let lead = self.lead("");
        if lead.is_empty() {
            text::RUNTIME_DEFAULT.get().to_owned()
        } else {
            text::noted(text::RUNTIME_DEFAULT.get(), &known.runtime_name(&lead))
        }
    }

    /// Opens the member `id`, or an empty one to add.
    fn open(self: &Rc<Self>, doc: &mut Document, id: Option<String>) {
        self.known.borrow_mut().file = None;
        let fields = form::dialog_fields(doc, "member-editor");
        let mut form = Form::<Draft>::default();
        self.identity(doc, fields, &mut form, id.is_none());

        let runtime = form.select(
            doc,
            fields,
            (
                "member-runtime",
                text::MEMBER_RUNTIME.get(),
                text::MEMBER_RUNTIME_HINT.get(),
            ),
            |d| d.own.runtimes.first().cloned().unwrap_or_default(),
            |d, value| {
                d.own.runtimes = filled(value).into_iter().collect();
                Ok(())
            },
        );
        let weak = Rc::downgrade(self);
        doc.on_action::<SelectAction>(runtime.0, move |doc, action| {
            let SelectAction::Change(value) = action;
            if let Some(state) = weak.upgrade() {
                state.runtime_chosen(doc, value);
            }
            true
        });
        let model = form.combo(
            doc,
            fields,
            ("member-model", text::MODEL.get(), ""),
            text::MODEL_DEFAULT.get(),
            |d| d.own.model.clone().unwrap_or_default(),
            |d, value| {
                d.own.model = filled(value);
                Ok(())
            },
        );
        let body = form
            .row("member-model")
            .and_then(|row| doc.parent(row.control))
            .expect("the model's row");
        let model_hint = text_element(doc, body, Tag::P, "frm-hint", "");
        doc.set_attr(model_hint, "id", "member-model-hint");
        let effort = form.select(
            doc,
            fields,
            ("member-effort", text::EFFORT.get(), ""),
            |d| d.own.effort.clone().unwrap_or_default(),
            |d, value| {
                d.own.effort = filled(value);
                Ok(())
            },
        );
        let fallback = form.custom(
            doc,
            fields,
            (
                "member-fallback",
                text::MEMBER_FALLBACK.get(),
                text::MEMBER_FALLBACK_HINT.get(),
            ),
            |doc, slot| {
                Order::new(
                    doc,
                    slot,
                    "member-order",
                    text::MEMBER_FALLBACK_NONE.get(),
                    |_, _| {},
                )
            },
            |d| form::join_lines(d.own.runtimes.iter().skip(1)),
            // The runtime's row is written before this one.
            |d, value| {
                if let Some(first) = d.own.runtimes.first().cloned() {
                    let others = form::lines(value).into_iter().filter(|id| *id != first);
                    d.own.runtimes.extend(others);
                }
                Ok(())
            },
        );
        let autonomy = form.select(
            doc,
            fields,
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
        form.area(
            doc,
            fields,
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

        let name = id.as_deref().map(|id| self.draft(id).name);
        let state = Rc::clone(self);
        let Some(dialog) = form::edit_dialog(
            doc,
            "member",
            (name.as_deref(), text::MEMBER_NEW.get()),
            fields,
            move |doc| state.save(doc),
            None,
        ) else {
            return;
        };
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
            dialog,
            form: Rc::new(RefCell::new(form)),
            runtime,
            runtimes: Vec::new(),
            fallback,
            model,
            model_hint,
            lead: String::new(),
            suggested: Vec::new(),
            effort,
            efforts: Vec::new(),
            autonomy,
            levels: Vec::new(),
        });
        self.fill(doc);
    }

    /// The fields that say who the member is.
    fn identity(
        self: &Rc<Self>,
        doc: &mut Document,
        fields: NodeId,
        form: &mut Form<Draft>,
        new: bool,
    ) {
        if new {
            let weak = Rc::downgrade(self);
            form.text(
                doc,
                fields,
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
                    if weak.upgrade().is_some_and(|state| state.taken(value)) {
                        return Err(text::MEMBER_ID_TAKEN.get().to_owned());
                    }
                    value.clone_into(&mut d.id);
                    Ok(())
                },
            );
        }
        form.text(
            doc,
            fields,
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
            fields,
            ("member-about", text::MEMBER_ABOUT.get(), ""),
            text::MEMBER_ABOUT_PLACEHOLDER.get(),
            |d| d.about.clone(),
            |d, value| {
                value.trim().clone_into(&mut d.about);
                Ok(())
            },
        );
    }

    fn taken(&self, id: &str) -> bool {
        self.known.borrow().members.iter().any(|m| m.id == id)
            || self.latest.get().members.contains_key(id)
    }

    /// Writes what is stored into the open dialog.
    fn fill(&self, doc: &mut Document) {
        form::drop_closed(doc, &self.editor, |editor| editor.dialog);
        let mut held = self.editor.borrow_mut();
        let Some(editor) = held.as_mut() else {
            return;
        };
        let known = self.known.borrow();
        // A row of the order takes its name when it is built, so the names
        // come before the stored order.
        let names = known
            .runtimes
            .iter()
            .map(|r| (r.id.clone(), r.name.clone()))
            .collect();
        editor.fallback.items(doc, names);
        if let Some(id) = editor.id.as_deref() {
            editor.form.borrow_mut().merge(doc, &self.draft(id));
        }
        let chosen = editor.runtime.value(doc);
        let shown = |r: &&RuntimeView| !r.hosts.is_empty() || r.id == chosen;
        let runtimes = std::iter::once((String::new(), self.default_label(&known)))
            .chain(known.runtimes.iter().filter(shown).map(|r| {
                let label = if self.turned_off(&r.id) {
                    text::noted(&r.name, text::DISABLED.get())
                } else if r.hosts.is_empty() {
                    text::noted(&r.name, text::NO_MACHINE_HAS_IT.get())
                } else {
                    r.name.clone()
                };
                (r.id.clone(), label)
            }))
            .collect();
        offer(doc, editor.runtime, &mut editor.runtimes, runtimes);
        let team = self.latest.get().autonomy;
        let levels = std::iter::once((String::new(), text::follows_team(text::level(team))))
            .chain(
                [
                    Autonomy::Onboarding,
                    Autonomy::Assisted,
                    Autonomy::Autonomous,
                ]
                .map(|level| (autonomy_id(level).to_owned(), text::level(level).to_owned())),
            )
            .collect();
        offer(doc, editor.autonomy, &mut editor.levels, levels);
        self.follow_runtime(doc, editor, &known);
    }

    /// The owner chose `runtime` in the dialog. A model belongs to its
    /// runtime, so another runtime starts with the model stored for it or none.
    fn runtime_chosen(&self, doc: &mut Document, runtime: &str) {
        let mut held = self.editor.borrow_mut();
        let Some(editor) = held.as_mut() else {
            return;
        };
        if self.lead(runtime) != editor.lead {
            let stored = self.draft(editor.id.as_deref().unwrap_or_default()).own;
            let first = stored.runtimes.first().map_or("", String::as_str);
            let (model, effort) = if self.lead(first) == self.lead(runtime) {
                (stored.model, stored.effort)
            } else {
                (None, None)
            };
            editor.model.set_value(doc, &model.unwrap_or_default());
            editor.effort.set(doc, &effort.unwrap_or_default());
        }
        let others = editor.fallback.chosen();
        if others.iter().any(|id| id == runtime) {
            let kept = form::join_lines(others.iter().filter(|id| *id != runtime));
            editor.fallback.set(doc, &kept);
        }
        self.follow_runtime(doc, editor, &self.known.borrow());
    }

    /// Makes the fields under the runtime fit the one the dialog shows.
    fn follow_runtime(&self, doc: &mut Document, editor: &mut Editor, known: &Known) {
        let runtime = editor.runtime.value(doc);
        if let Some(row) = editor.form.borrow().row("member-fallback") {
            form::show(doc, row.root, !runtime.is_empty());
        }
        let mut others = offered(&known.runtimes, &editor.fallback.chosen());
        others.retain(|(id, _)| *id != runtime);
        editor.fallback.items(doc, others);

        editor.lead = self.lead(&runtime);
        let name = known.runtime_name(&editor.lead);
        let models: Vec<String> = known
            .runtime(&editor.lead)
            .map(|r| r.models.iter().map(|(id, _)| id.clone()).collect())
            .unwrap_or_default();
        let levels = known
            .runtime(&editor.lead)
            .map_or(&[][..], |r| r.efforts.as_slice());
        let options: Vec<(String, String)> =
            std::iter::once((String::new(), text::EFFORT_DEFAULT.get().to_owned()))
                .chain(
                    levels
                        .iter()
                        .map(|(id, _)| (id.clone(), text::effort(id).to_owned())),
                )
                .collect();
        offer(doc, editor.effort, &mut editor.efforts, options);
        let effort = !levels.is_empty() || !editor.effort.value(doc).is_empty();
        if let Some(row) = editor.form.borrow().row("member-effort") {
            form::show(doc, row.root, effort);
        }
        let settings = self.latest.get();
        let usual = settings
            .runtimes
            .get(&editor.lead)
            .and_then(|own| own.model.as_deref());
        let hint = if models.is_empty() {
            let example = catalog::runtime(&editor.lead).map_or("", |r| r.model_hint);
            text::member_model_unknown(&name, example)
        } else {
            text::member_model_hint(&name, usual)
        };
        doc.set_text(editor.model_hint, &hint);
        if editor.suggested != models {
            editor.model.set_suggestions(doc, models.clone());
            editor.suggested = models;
        }
    }

    /// Sends what the dialog holds; false keeps it open.
    fn save(&self, doc: &mut Document) -> bool {
        let Some((id, form)) = self
            .editor
            .borrow()
            .as_ref()
            .map(|editor| (editor.id.clone(), Rc::clone(&editor.form)))
        else {
            return true;
        };
        let base = self.draft(id.as_deref().unwrap_or_default());
        let Some(next) = form.borrow_mut().submit(doc, &base) else {
            return false;
        };
        let profile = id.is_none()
            || next.name != base.name
            || next.about != base.about
            || next.profile != base.profile.trim_end();
        if profile {
            // The file is written whole, so its instructions have to be known.
            if id.is_some() && self.known.borrow().file.is_none() {
                if let Some(row) = form.borrow().row("member-profile") {
                    row.error(doc, Some(text::MEMBER_PROFILE_LOADING.get()));
                }
                return false;
            }
            self.link.send(
                doc,
                Intent::Ask(Box::new(Command::Act(Op::SaveMember {
                    id: next.id.clone(),
                    name: next.name,
                    about: next.about,
                    profile: next.profile,
                }))),
            );
        }
        if next.own != base.own {
            self.change(doc, &next.id, |own| *own = next.own);
        }
        *self.editor.borrow_mut() = None;
        true
    }

    /// Saves the settings of the member `id` with `change` made.
    fn change(&self, doc: &mut Document, id: &str, change: impl FnOnce(&mut MemberSettings)) {
        self.latest.save(doc, &self.link, |s| {
            let own = s.members.entry(id.to_owned()).or_default();
            change(own);
            if *own == MemberSettings::default() {
                s.members.remove(id);
            }
        });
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
        let state = Rc::new(State {
            link: link.clone(),
            latest,
            known: RefCell::default(),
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
        ids.into_iter()
            .map(|id| {
                let member = known.members.iter().find(|m| m.id == id);
                let own = settings.members.get(id).cloned().unwrap_or_default();
                let runtimes = if own.runtimes.is_empty() {
                    self.state.default_label(&known)
                } else {
                    let names: Vec<String> = own
                        .runtimes
                        .iter()
                        .map(|id| known.runtime_name(id))
                        .collect();
                    names.join(" → ")
                };
                let problem = own.runtimes.first().and_then(|id| {
                    let name = known.runtime_name(id);
                    if self.state.turned_off(id) {
                        Some(text::runtime_turned_off(&name))
                    } else {
                        let absent = known.runtime(id).is_some_and(|r| r.hosts.is_empty());
                        absent.then(|| text::runtime_absent(&name))
                    }
                });
                let model = own.model.as_deref().unwrap_or(text::MODEL_DEFAULT.get());
                let model = match own.effort.as_deref() {
                    Some(effort) => format!("{model} · {}", text::effort(effort)),
                    None => model.to_owned(),
                };
                let level = text::level(own.autonomy.unwrap_or(settings.autonomy));
                Item {
                    id: id.to_owned(),
                    name: member.map_or_else(|| id.to_owned(), |m| m.name.clone()),
                    about: member.map(|m| m.about.clone()).unwrap_or_default(),
                    meta: format!("{runtimes} · {model} · {level}"),
                    problem,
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
            |doc, item| build_row(doc, &weak, item),
            |doc, _, row, item| {
                doc.set_text(row.name, &item.name);
                doc.set_text(row.about, &item.about);
                doc.set_text(row.meta, &item.meta);
                form::say(doc, row.problem, item.problem.as_deref());
                row.enabled.set_checked(doc, !item.disabled);
            },
        );
    }
}

fn build_row(doc: &mut Document, state: &Weak<State>, item: &Item) -> (NodeId, Row) {
    let row = doc.create(Tag::Div);
    doc.add_class(row, "frm-line");
    doc.set_attr(row, "id", format!("member-{}", item.id));
    let words = element(doc, row, Tag::Div, "frm-words");
    let name = element(doc, words, Tag::Span, "frm-item-name");
    let about = element(doc, words, Tag::Span, "frm-item-about");
    let meta = element(doc, words, Tag::Span, "frm-item-meta");
    let problem = element(doc, words, Tag::Span, "frm-note");
    let (weak, id) = (state.clone(), item.id.clone());
    let enabled = form::toggle(
        doc,
        row,
        &format!("member-on-{}", item.id),
        &text::enable(&item.name),
        move |doc, on| {
            if let Some(state) = weak.upgrade() {
                state.change(doc, &id, |own| own.disabled = !on);
            }
        },
    );
    let (weak, id) = (state.clone(), item.id.clone());
    let edit = move |doc: &mut Document| {
        if let Some(state) = weak.upgrade() {
            state.open(doc, Some(id.clone()));
        }
    };
    // The button is for the keyboard too; the words are a larger target.
    let click = edit.clone();
    doc.on(words, EventKind::Click, move |doc, _| click(doc));
    form::button(
        doc,
        row,
        &format!("member-edit-{}", item.id),
        text::EDIT.get(),
        edit,
    );
    let handles = Row {
        name,
        about,
        meta,
        problem,
        enabled,
    };
    (row, handles)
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
        }
    }
}
