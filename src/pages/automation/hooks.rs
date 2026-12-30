//! The hooks tab: addresses any service can post to, the token a new one shows
//! once, and the dialog that adds and edits them.

use std::{cell::Cell, rc::Rc};

use brayer::{
    icons::Icon,
    kit::{Button, IconButton, SegmentedAction, Switch, SwitchAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{Hook, HookCreated, Priority, store::is_slug};

use super::{
    Env, Input, ProjectTag, area, confirm, copy_button, form_dialog, icon_button, member_name,
    member_options, project_options, segmented, select, set_copy,
};
use crate::{
    pages::Ctx,
    state::{Changes, Command},
    text::{self, Text},
    ui::{Keyed, Shown, StateView, element, text_element},
};

const PRIORITIES: [(Priority, &str, Text); 4] = [
    (Priority::Urgent, "urgent", text::URGENT),
    (Priority::High, "high", text::HIGH),
    (Priority::Normal, "normal", text::NORMAL),
    (Priority::Low, "low", text::LOW),
];

/// The ids the two forges' routes take.
const FORGES: [&str; 2] = ["github", "forgejo"];

pub(super) struct Hooks {
    state_box: NodeId,
    state: StateView,
    created: Created,
    list: NodeId,
    rows: Keyed<Row>,
    /// What the store held last. The answer that was there when the page
    /// opened has been shown before and is not shown again.
    seen: Option<HookCreated>,
}

/// The panel with a new hook's address and token.
struct Created {
    node: NodeId,
    title: NodeId,
    url: Secret,
    token: Secret,
    example: Secret,
}

/// A text with the button that copies it.
struct Secret {
    text: NodeId,
    copy: NodeId,
}

impl Secret {
    fn mount(
        doc: &mut Document,
        parent: NodeId,
        tag: Tag,
        id: &'static str,
        label: &str,
        copy: &str,
    ) -> Self {
        let line = element(doc, parent, Tag::Div, "auto-line");
        text_element(doc, line, Tag::Span, "auto-key", label);
        let text = element(doc, line, tag, "auto-value");
        doc.set_attr(text, "id", id);
        let copy = copy_button(doc, line, copy);
        Self { text, copy }
    }

    fn set(&self, doc: &mut Document, value: &str) {
        doc.set_text(self.text, value);
        set_copy(doc, self.copy, value);
    }
}

struct Row {
    switch: NodeId,
    name: NodeId,
    project: ProjectTag,
    member: NodeId,
    priority: NodeId,
    instructions: NodeId,
    edit: NodeId,
    delete: NodeId,
}

fn example(url: &str, token: &str) -> String {
    format!(
        "curl -X POST '{url}' \\\n  -H 'Authorization: Bearer {token}' \\\n  \
         -H 'Content-Type: application/json' \\\n  -d '{}'",
        text::HOOK_EXAMPLE_BODY.get()
    )
}

impl Hooks {
    pub(super) fn mount(doc: &mut Document, panel: NodeId) -> Self {
        let node = element(doc, panel, Tag::Div, "auto-card");
        doc.set_attr(node, "id", "hook-created");
        doc.set_attr(node, "hidden", true);
        let title = element(doc, node, Tag::H2, "auto-title");
        let url = Secret::mount(
            doc,
            node,
            Tag::Code,
            "hook-created-url",
            text::HOOK_URL.get(),
            text::AUTO_COPY_URL.get(),
        );
        let token = Secret::mount(
            doc,
            node,
            Tag::Code,
            "hook-created-token",
            text::HOOK_TOKEN.get(),
            text::AUTO_COPY_TOKEN.get(),
        );
        let example = Secret::mount(
            doc,
            node,
            Tag::Pre,
            "hook-created-example",
            text::HOOK_EXAMPLE.get(),
            text::AUTO_COPY_EXAMPLE.get(),
        );
        let foot = element(doc, node, Tag::Div, "auto-foot");
        let dismiss = doc.mount_component::<Button>(
            foot,
            Button::default().label(text::HOOK_DISMISS.get()).sm(true),
        );
        doc.patch_attr(dismiss, "id", "hook-dismiss");
        doc.on(dismiss, EventKind::Click, move |doc, _| {
            doc.set_attr(node, "hidden", true);
        });

        let state_box = element(doc, panel, Tag::Div, "auto-state");
        let state = StateView::mount(doc, state_box);
        let list = element(doc, panel, Tag::Div, "auto-list");
        doc.set_attr(list, "id", "hook-list");
        Self {
            state_box,
            state,
            created: Created {
                node,
                title,
                url,
                token,
                example,
            },
            list,
            rows: Keyed::default(),
            seen: None,
        }
    }

    pub(super) fn update(&mut self, doc: &mut Document, ctx: &Ctx, env: &Env, first: bool) {
        let store = ctx.store;
        if first {
            self.seen.clone_from(&store.hook_created);
        } else if store.hook_created != self.seen {
            self.seen.clone_from(&store.hook_created);
            if let Some(answer) = &self.seen {
                let created = &self.created;
                doc.set_text(created.title, &text::hook_created(&answer.hook.name));
                created.url.set(doc, &answer.url);
                created.token.set(doc, &answer.token);
                created
                    .example
                    .set(doc, &example(&answer.url, &answer.token));
                doc.set_attr(created.node, "data-hook", answer.hook.id.clone());
                doc.set_attr(created.node, "hidden", false);
            }
        }

        let loaded = store.loaded(Changes::HOOKS);
        let empty = !loaded || store.hooks.is_empty();
        doc.set_attr(self.state_box, "hidden", !empty);
        doc.set_attr(self.list, "hidden", empty);
        if !loaded {
            self.state.show(doc, Shown::Loading);
            return;
        }
        if empty {
            self.state.show(
                doc,
                Shown::Message {
                    icon: Icon::Bolt,
                    title: text::HOOK_NONE.get().to_owned(),
                    body: text::HOOK_NONE_HINT.get().to_owned(),
                },
            );
        }
        self.rows.sync(
            doc,
            self.list,
            &store.hooks,
            |hook| &hook.id,
            |doc, hook| build(doc, env, &hook.id),
            |doc, _, row, hook| fill(doc, row, ctx, hook),
        );
    }
}

fn build(doc: &mut Document, env: &Env, id: &str) -> (NodeId, Row) {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "auto-item");
    doc.set_attr(node, "id", format!("hook-{id}"));

    let switch = doc.mount_component::<Switch>(node, Switch::<()>::default());
    let (handler, held) = (env.clone(), id.to_owned());
    doc.on_action::<SwitchAction>(switch, move |doc, action| {
        let SwitchAction::Changed(on) = action;
        let changed = {
            let mut data = handler.data.borrow_mut();
            data.hooks.iter_mut().find(|h| h.id == held).map(|hook| {
                hook.disabled = !*on;
                hook.clone()
            })
        };
        if let Some(hook) = changed {
            handler.send(doc, Command::SaveHook(Box::new(hook)));
        }
        true
    });

    let main = element(doc, node, Tag::Div, "auto-main");
    let head = element(doc, main, Tag::Div, "auto-head");
    let name = element(doc, head, Tag::Span, "auto-name");
    text_element(doc, head, Tag::Code, "auto-code", id);
    let project = ProjectTag::mount(doc, head);
    let member = element(doc, head, Tag::Span, "auto-tag");
    let priority = element(doc, head, Tag::Span, "auto-tag");
    let instructions = element(doc, main, Tag::P, "auto-text");

    let actions = element(doc, node, Tag::Div, "auto-acts");
    let (handler, held) = (env.clone(), id.to_owned());
    let edit = icon_button(doc, actions, Icon::Pen, id, move |doc| {
        open_dialog(doc, &handler, Some(&held));
    });
    doc.patch_attr(edit, "id", format!("hook-{id}-edit"));
    let (handler, held) = (env.clone(), id.to_owned());
    let delete = icon_button(doc, actions, Icon::Trash, id, move |doc| {
        ask_delete(doc, &handler, &held);
    });
    doc.patch_attr(delete, "id", format!("hook-{id}-delete"));

    let row = Row {
        switch,
        name,
        project,
        member,
        priority,
        instructions,
        edit,
        delete,
    };
    (node, row)
}

fn fill(doc: &mut Document, row: &Row, ctx: &Ctx, hook: &Hook) {
    let store = ctx.store;
    doc.patch_component::<Switch>(
        row.switch,
        Switch::<()>::default()
            .aria_label(text::auto_enable(&hook.name))
            .checked(!hook.disabled),
    );
    for (button, icon, label) in [
        (row.edit, Icon::Pen, text::auto_edit(&hook.name)),
        (row.delete, Icon::Trash, text::auto_delete(&hook.name)),
    ] {
        doc.patch_component::<IconButton>(
            button,
            IconButton::default()
                .icon(icon)
                .label(label.as_str())
                .title(label.as_str()),
        );
    }
    doc.set_text(row.name, &hook.name);
    row.project.set(doc, store, hook.project.as_deref());
    let member = hook.member.as_deref();
    doc.set_attr(row.member, "hidden", member.is_none());
    if let Some(member) = member {
        doc.set_text(row.member, member_name(&store.status.members, member));
    }
    doc.set_attr(row.priority, "hidden", hook.priority == Priority::Normal);
    if let Some(&(.., label)) = PRIORITIES.iter().find(|(held, ..)| *held == hook.priority) {
        doc.set_text(row.priority, label.get());
    }
    doc.set_text(row.instructions, &hook.instructions);
}

fn ask_delete(doc: &mut Document, env: &Env, id: &str) {
    let data = env.data.borrow();
    let Some(hook) = data.hooks.iter().find(|h| h.id == id) else {
        return;
    };
    let title = text::hook_delete_title(&hook.name);
    drop(data);
    let (env, id) = (env.clone(), id.to_owned());
    confirm(
        doc,
        &title,
        &text::hook_delete_body(&id),
        text::AUTO_DELETE.get(),
        move |doc| {
            // Its address and token go with it.
            if let Some(node) = doc.get_element_by_id("hook-created")
                && doc
                    .attr(node, "data-hook")
                    .and_then(|held| held.text())
                    .is_some_and(|held| held == id)
            {
                doc.set_attr(node, "hidden", true);
            }
            env.send(doc, Command::DeleteHook { id: id.clone() });
        },
    );
}

/// Opens the dialog for a new hook, or for the one with the id `editing`.
pub(super) fn open_dialog(doc: &mut Document, env: &Env, editing: Option<&str>) {
    let data = env.data.borrow();
    if !data.hooks_ready {
        return;
    }
    let old = editing.and_then(|id| data.hooks.iter().find(|h| h.id == id));
    if editing.is_some() && old.is_none() {
        return;
    }
    let project_value = old.and_then(|h| h.project.clone()).unwrap_or_default();
    let member_value = old.and_then(|h| h.member.clone()).unwrap_or_default();
    let chosen = old.map_or(Priority::Normal, |h| h.priority);

    let form = doc.create(Tag::Div);
    doc.add_class(form, "form");
    let name = Input::mount(
        doc,
        form,
        "hook-name",
        text::HOOK_NAME.get(),
        "",
        old.map_or("", |h| h.name.as_str()),
    );
    // The address and the deliveries go by the id, so it never changes.
    let id = editing.is_none().then(|| {
        Input::mount(
            doc,
            form,
            "hook-id",
            text::HOOK_ID.get(),
            text::HOOK_ID_HINT.get(),
            "",
        )
    });
    let (instructions_row, instructions) = area(
        doc,
        form,
        "hook-instructions",
        text::HOOK_INSTRUCTIONS.get(),
        text::HOOK_INSTRUCTIONS_HINT.get(),
        old.map_or("", |h| h.instructions.as_str()),
    );
    let project = select(
        doc,
        form,
        "hook-project",
        text::PROJECT.get(),
        project_options(&data.projects, &project_value),
        project_value,
    );
    let mut members = member_options(&data.members, &member_value);
    members.insert(
        0,
        (String::new(), text::HOOK_MEMBER_DEFAULT.get().to_owned()),
    );
    let member = select(
        doc,
        form,
        "hook-member",
        text::ROUTINE_MEMBER.get(),
        members,
        member_value,
    );
    let choices = PRIORITIES.map(|(_, value, label)| (value, label.get()));
    let value = PRIORITIES.iter().find(|(held, ..)| *held == chosen);
    let (_, priority_node) = segmented(
        doc,
        form,
        "hook-priority",
        text::PRIORITY.get(),
        &choices,
        value.map_or("normal", |&(_, value, _)| value),
    );
    let priority = Rc::new(Cell::new(chosen));
    let held = Rc::clone(&priority);
    doc.on_action::<SegmentedAction>(priority_node, move |_, action| {
        let SegmentedAction::Select(value) = action;
        if let Some(&(priority, ..)) = PRIORITIES.iter().find(|(_, name, _)| name == value) {
            held.set(priority);
        }
        true
    });
    drop(data);

    let (title, verb) = match editing {
        Some(_) => (text::HOOK_EDIT.get(), text::AUTO_SAVE.get()),
        None => (text::HOOK_NEW.get(), text::CREATE.get()),
    };
    let env = env.clone();
    let editing = editing.map(str::to_owned);
    form_dialog(doc, title, verb, form, move |doc| {
        let new_name = name.value(doc);
        let new_instructions = instructions.value(doc).trim().to_owned();
        let name_problem = new_name.is_empty().then_some(text::NAME_MISSING.get());
        name.row.set_error(doc, name_problem);
        let instructions_problem = new_instructions
            .is_empty()
            .then_some(text::ROUTINE_PROMPT_MISSING.get());
        instructions_row.set_error(doc, instructions_problem);
        let data = env.data.borrow();
        let new_id = match id {
            Some(input) => {
                let new_id = input.value(doc);
                let problem = if !is_slug(&new_id) {
                    Some(text::SLUG_INVALID.get())
                } else if FORGES.contains(&new_id.as_str()) {
                    Some(text::HOOK_ID_RESERVED.get())
                } else {
                    let taken = data.hooks.iter().any(|h| h.id == new_id);
                    taken.then_some(text::SLUG_TAKEN.get())
                };
                input.row.set_error(doc, problem);
                problem.is_none().then_some(new_id)
            }
            None => editing.clone(),
        };
        let Some(new_id) = new_id else { return false };
        if name_problem.is_some() || instructions_problem.is_some() {
            return false;
        }
        let disabled = data.hooks.iter().any(|h| h.id == new_id && h.disabled);
        drop(data);
        let hook = Box::new(Hook {
            id: new_id,
            name: new_name,
            project: Some(project.borrow().clone()).filter(|slug| !slug.is_empty()),
            member: Some(member.borrow().clone()).filter(|id| !id.is_empty()),
            priority: priority.get(),
            instructions: new_instructions,
            disabled,
        });
        let command = match editing {
            Some(_) => Command::SaveHook(hook),
            None => Command::CreateHook(hook),
        };
        env.send(doc, command);
        true
    });
}
