//! What a new tile starts on: the pages, projects and tasks it can show, with a
//! search over them. What is chosen takes this page's place.

use std::{cell::RefCell, rc::Rc};

use brayer::{
    icons::{AnyIcon, Icon},
    kit::{FieldAction, TextField},
    ui::{Document, EventKind, Key, NodeId, Tag},
};

use super::{Ctx, Page, View, settings::Section};
use crate::{
    shell::{Intent, Link},
    state::{self, Changes},
    text,
    ui::{
        Dot, Keyed, element, page_header, project_dot, set_project_color, set_state_dot, state_dot,
        text_element,
    },
};

/// What stands before a row's name.
#[derive(Clone, Copy)]
enum Mark {
    Icon(Icon),
    Project(Option<u8>),
    State(Dot),
}

struct Item {
    key: String,
    mark: Mark,
    label: String,
    detail: String,
    intent: Intent,
}

struct Row {
    mark: NodeId,
    label: NodeId,
    detail: NodeId,
}

/// A row as the search sees it.
struct Choice {
    node: NodeId,
    section: NodeId,
    /// In lower case.
    text: String,
    intent: Intent,
}

#[derive(Default)]
struct Choices {
    query: String,
    all: Vec<Choice>,
}

impl Choices {
    fn matches(&self) -> impl Iterator<Item = &Choice> {
        self.all.iter().filter(|c| c.text.contains(&self.query))
    }

    /// Shows what the search finds, and the sections with something in them.
    fn filter(&self, doc: &mut Document, sections: &[NodeId], none: NodeId) {
        for choice in &self.all {
            let hidden = !choice.text.contains(&self.query);
            doc.set_attr(choice.node, "hidden", hidden);
        }
        for &section in sections {
            let empty = !self.matches().any(|choice| choice.section == section);
            doc.set_attr(section, "hidden", empty);
        }
        doc.set_attr(none, "hidden", self.matches().next().is_some());
    }
}

struct Group {
    node: NodeId,
    list: NodeId,
    rows: Keyed<Row>,
}

pub struct Pick {
    link: Link,
    input: NodeId,
    sections: [Group; 3],
    none: NodeId,
    choices: Rc<RefCell<Choices>>,
    painted: bool,
}

impl Pick {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        page_header(doc, bar, text::TILE_PICK.get());
        let root = element(doc, view, Tag::Div, "pick");
        let search = doc.mount_component::<TextField>(
            root,
            TextField::default()
                .label(text::TILE_PICK_SEARCH.get())
                .placeholder(text::TILE_PICK_SEARCH.get())
                .icon(Icon::Search)
                .clearable(true),
        );
        let input = doc
            .component_state::<TextField>(search)
            .expect("the field was just mounted")
            .field()
            .input;
        doc.set_attr(input, "id", "pick-search");
        let sections = [
            text::PALETTE_PAGES,
            text::PALETTE_PROJECTS,
            text::PALETTE_TASKS,
        ]
        .map(|title| {
            let node = element(doc, root, Tag::Section, "pick-section");
            text_element(doc, node, Tag::H2, "pick-title", title.get());
            let list = element(doc, node, Tag::Div, "rows");
            Group {
                node,
                list,
                rows: Keyed::default(),
            }
        });
        let none = text_element(doc, root, Tag::P, "pick-none", text::TILE_PICK_NONE.get());
        doc.set_attr(none, "hidden", true);

        let choices = Rc::<RefCell<Choices>>::default();
        let nodes = sections.each_ref().map(|section| section.node);
        let (held, sender) = (choices.clone(), link.clone());
        doc.on_action::<FieldAction>(search, move |doc, action| {
            match action {
                FieldAction::Input(value) => {
                    let mut choices = held.borrow_mut();
                    choices.query = value.trim().to_lowercase();
                    choices.filter(doc, &nodes, none);
                }
                FieldAction::Submit(_) => {
                    let first = held.borrow().matches().next().map(|c| c.intent.clone());
                    if let Some(intent) = first {
                        sender.send(doc, intent);
                    }
                }
                FieldAction::Escape => {}
            }
            true
        });
        let held = choices.clone();
        doc.on(root, EventKind::KeyDown, move |doc, ev| {
            if ev.mods.primary || ev.mods.secondary || ev.mods.alt || ev.mods.shift {
                return;
            }
            let down = match ev.key {
                Some(Key::Down) => true,
                Some(Key::Up) => false,
                _ => return,
            };
            let mut stops = vec![input];
            stops.extend(held.borrow().matches().map(|choice| choice.node));
            let Some(at) = doc
                .focused()
                .and_then(|node| stops.iter().position(|&stop| stop == node))
            else {
                return;
            };
            let next = if down {
                Some(at + 1)
            } else {
                at.checked_sub(1)
            };
            ev.prevent();
            if let Some(&node) = next.and_then(|next| stops.get(next)) {
                doc.focus(node);
            }
        });
        Self {
            link: link.clone(),
            input,
            sections,
            none,
            choices,
            painted: false,
        }
    }
}

impl View for Pick {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        if self.painted && !changes.any(Changes::STATUS | Changes::PROJECTS) {
            return;
        }
        self.painted = true;
        let mut choices = self.choices.borrow_mut();
        choices.all.clear();
        for (section, items) in self
            .sections
            .iter_mut()
            .zip([pages(), projects(ctx), tasks(ctx)])
        {
            let (node, link) = (section.node, &self.link);
            section.rows.sync(
                doc,
                section.list,
                &items,
                |item| &item.key,
                |doc, item| build(doc, link, item),
                |doc, row, nodes, item| {
                    match item.mark {
                        Mark::Icon(_) => {}
                        Mark::Project(color) => set_project_color(doc, nodes.mark, color),
                        Mark::State(dot) => set_state_dot(doc, nodes.mark, dot),
                    }
                    doc.set_text(nodes.label, &item.label);
                    doc.set_text(nodes.detail, &item.detail);
                    choices.all.push(Choice {
                        node: row,
                        section: node,
                        text: format!("{} {}", item.label, item.detail).to_lowercase(),
                        intent: item.intent.clone(),
                    });
                },
            );
        }
        let nodes = self.sections.each_ref().map(|section| section.node);
        choices.filter(doc, &nodes, self.none);
    }

    fn reveal(&mut self, doc: &mut Document, _card: Option<&str>) {
        doc.focus(self.input);
    }
}

fn build(doc: &mut Document, link: &Link, item: &Item) -> (NodeId, Row) {
    let node = doc.create(Tag::Button);
    doc.add_class(node, "row");
    doc.set_attr(node, "id", format!("pick-{}", item.key));
    let mark = match item.mark {
        Mark::Icon(icon) => doc.mount_component::<AnyIcon>(node, icon.to_any()),
        Mark::Project(color) => project_dot(doc, node, color),
        Mark::State(dot) => state_dot(doc, node, dot),
    };
    let label = element(doc, node, Tag::Span, "label");
    let detail = element(doc, node, Tag::Span, "aside");
    let (link, intent) = (link.clone(), item.intent.clone());
    doc.on(node, EventKind::Click, move |doc, _| {
        link.send(doc, intent.clone());
    });
    let row = Row {
        mark,
        label,
        detail,
    };
    (node, row)
}

fn pages() -> Vec<Item> {
    [
        ("overview", Icon::Grid, text::OVERVIEW, Intent::Visit(None)),
        (
            "chat",
            Icon::Message,
            text::TEAM_CHAT,
            Intent::Open(Page::Chat),
        ),
        (
            "automation",
            Icon::Bolt,
            text::AUTOMATION,
            Intent::Open(Page::Automation),
        ),
        (
            "reports",
            Icon::Doc,
            text::REPORTS,
            Intent::Open(Page::Reports),
        ),
        (
            "hosts",
            Icon::Server,
            text::HOSTS,
            Intent::Open(Page::Hosts),
        ),
        (
            "settings",
            Icon::Gear,
            text::SETTINGS,
            Intent::Open(Page::Settings(Section::General)),
        ),
    ]
    .into_iter()
    .map(|(key, icon, label, intent)| Item {
        key: key.to_owned(),
        mark: Mark::Icon(icon),
        label: label.get().to_owned(),
        detail: String::new(),
        intent,
    })
    .collect()
}

fn projects(ctx: &Ctx) -> Vec<Item> {
    state::sidebar(&ctx.store.status, &ctx.store.projects)
        .iter()
        .filter_map(|group| group.project)
        .map(|project| Item {
            key: format!("project-{}", project.slug),
            mark: Mark::Project(Some(project.color)),
            label: project.name.clone(),
            detail: String::new(),
            intent: Intent::Visit(Some(project.slug.clone())),
        })
        .collect()
}

/// The tasks of the projects in use, the open ones first.
fn tasks(ctx: &Ctx) -> Vec<Item> {
    let store = ctx.store;
    let tasks = &store.status.tasks;
    let open = tasks.iter().filter(|task| !task.state.closed());
    let closed = tasks.iter().filter(|task| task.state.closed());
    open.chain(closed)
        .filter_map(|task| {
            let project = task.project.as_deref().and_then(|slug| store.project(slug));
            if project.is_some_and(|project| project.archived) {
                return None;
            }
            Some(Item {
                key: task.id.clone(),
                mark: Mark::State(Dot::from(task.state)),
                label: task.title.clone(),
                detail: project
                    .map_or(text::UNGROUPED.get(), |project| project.name.as_str())
                    .to_owned(),
                intent: Intent::Open(Page::Task(task.id.clone())),
            })
        })
        .collect()
}
