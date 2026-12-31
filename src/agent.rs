//! Who does the work, as the composers show it: the agent's logo, its model,
//! how hard it thinks and the project the work is for. A click on it picks
//! another model or thinking level.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use brayer::{
    icons::{AnyIcon, Icon as Glyph, IconHandle},
    kit::{
        FieldAction, Listbox, ListboxAction, ListboxReveal, ListboxRow, Popover, PopoverAnchor,
        PopoverDismiss, PopoverFocus, PopoverHandle, SearchField,
    },
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::{ModelChoice, Project, RuntimeView, TaskView};
use tern_icons::Icon;

use crate::{
    state::Store,
    text,
    ui::{element, project_dot, set_project_color, text_element},
};

/// The runtime, model and thinking level some work has or would start with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    runtime: String,
    /// The runtime's name.
    name: String,
    /// The model's id at the runtime, and its name.
    model_id: Option<String>,
    model: Option<String>,
    /// The level's id at the runtime, and its name.
    level: Option<String>,
    effort: Option<String>,
}

/// The runtimes a machine has and the owner did not turn off.
pub fn installed(runtimes: &[RuntimeView]) -> impl Iterator<Item = &str> {
    runtimes
        .iter()
        .filter(|runtime| !runtime.hosts.is_empty())
        .map(|runtime| runtime.id.as_str())
}

/// The runtimes to choose from, id and name: the installed ones and those in
/// `held`, which are chosen already.
pub fn offered(runtimes: &[RuntimeView], held: &[String]) -> Vec<(String, String)> {
    runtimes
        .iter()
        .filter(|runtime| !runtime.hosts.is_empty() || held.contains(&runtime.id))
        .map(|runtime| (runtime.id.clone(), runtime.name.clone()))
        .collect()
}

impl Agent {
    /// What works on `task`: as its last run had it, else as the next one will.
    pub fn of_task(store: &Store, task: &TaskView) -> Option<Self> {
        let settings = &store.settings;
        let runtimes = &store.status.runtimes;
        let usable = |id: &&String| installed(runtimes).any(|held| held == id.as_str());
        let project = task.project.as_deref().and_then(|slug| store.project(slug));
        let member = store.status.members.iter().find(|m| m.id == task.member);
        let runtime = task
            .runtime
            .as_ref()
            .or_else(|| project?.runtimes.iter().find(usable))
            .or_else(|| member?.runtimes.iter().find(usable))
            .map(String::as_str)
            .or_else(|| settings.default_runtime(installed(runtimes)))?;
        let effort = task.effort.as_deref();
        if task.model.is_some() {
            return Some(Self::new(store, runtime, task.model.as_deref(), effort));
        }
        let (model, usual) = settings.choice_for(&task.member, runtime, installed(runtimes));
        Some(Self::by_default(store, runtime, model, effort.or(usual)))
    }

    /// What answers in the channels.
    pub fn of_chat(store: &Store) -> Option<Self> {
        let settings = &store.settings;
        let choice = &settings.brain;
        let runtime = choice
            .runtime
            .as_deref()
            .or_else(|| settings.default_runtime(installed(&store.status.runtimes)))?;
        let own = settings.runtimes.get(runtime);
        let model = choice.model.as_deref().or_else(|| own?.model.as_deref());
        let effort = choice.effort.as_deref();
        Some(Self::by_default(store, runtime, model, effort))
    }

    fn by_default(store: &Store, runtime: &str, model: Option<&str>, effort: Option<&str>) -> Self {
        let known = view(store, runtime);
        let model = model.or_else(|| known?.model.as_deref());
        let effort = effort.or_else(|| known?.effort.as_deref());
        Self::new(store, runtime, model, effort)
    }

    fn new(store: &Store, runtime: &str, model: Option<&str>, effort: Option<&str>) -> Self {
        let known = view(store, runtime);
        let name = known.map_or(runtime, |known| known.name.as_str());
        let model_id = model.map(str::to_owned);
        let model = model.map(|id| match id {
            "default" => text::default_model(name),
            id => known
                .and_then(|known| known.models.iter().find(|(held, _)| held == id))
                .map_or(id, |(_, name)| name.as_str())
                .to_owned(),
        });
        Self {
            runtime: runtime.to_owned(),
            name: name.to_owned(),
            model_id,
            model,
            level: effort.map(str::to_owned),
            effort: effort.map(|level| text::effort(level).to_owned()),
        }
    }

    /// Everything in one line, for who cannot see the logo.
    fn words(&self) -> String {
        let effort = self.effort.as_deref().map(text::thinking_level);
        [Some(self.name.clone()), self.model.clone(), effort]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn view<'a>(store: &'a Store, runtime: &str) -> Option<&'a RuntimeView> {
    store.status.runtimes.iter().find(|r| r.id == runtime)
}

/// The logo of a runtime; one of the owner's own shows its model's vendor.
pub fn logo(runtime: &str, model: Option<&str>) -> AnyIcon {
    match runtime {
        "claude" => Icon::ProviderAnthropic,
        "codex" => Icon::ProviderOpenaiCodex,
        "omp" => Icon::AppOmp,
        "gemini" => Icon::ProviderGemini,
        "opencode" => Icon::ProviderOpencode,
        "copilot" => Icon::ProviderGithubCopilot,
        "qwen" => Icon::ProviderQwenPortal,
        "kimi" => Icon::ProviderKimiCode,
        "cursor" => Icon::ProviderCursor,
        "vibe" => Icon::ProviderMistral,
        _ => model.and_then(Icon::of_model).unwrap_or(Icon::Terminal),
    }
    .any()
}

/// Puts `icon` into `slot`, which holds nothing else, at the size its style
/// gives.
pub fn show_logo(doc: &mut Document, slot: NodeId, icon: AnyIcon) {
    if let Some(&held) = doc.children(slot).first() {
        if (IconHandle { root: held }).current(doc) == Some(icon) {
            return;
        }
        doc.remove(held);
    }
    let svg = IconHandle::mount(icon, doc, slot).root;
    doc.set_attr(svg, "aria-hidden", "true");
    // A logo comes with the size of its file.
    doc.style(svg)
        .clear(brayer::ui::css::Property::Width)
        .clear(brayer::ui::css::Property::Height);
}

/// What the owner picked. None keeps what there is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub runtime: String,
    /// It is another runtime, which knows neither the model nor the level.
    pub moved: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Pick {
    /// Makes the pick in the settings.
    pub fn apply(self, choice: &mut ModelChoice) {
        if self.moved {
            *choice = ModelChoice::default();
        }
        choice.runtime = Some(self.runtime);
        choice.model = self.model.or(choice.model.take());
        choice.effort = self.effort.or(choice.effort.take());
    }
}

type Picked = Box<dyn Fn(&mut Document, Pick)>;

/// The models of the installed runtimes and the thinking levels of the one in
/// use, over the button that shows them.
struct Picker {
    button: NodeId,
    /// What the button shows.
    shown: RefCell<Option<Agent>>,
    /// The installed runtimes.
    runtimes: RefCell<Vec<RuntimeView>>,
    open: Cell<Option<PopoverHandle>>,
    picked: Picked,
}

impl Picker {
    /// Opens the list, or closes the open one.
    fn toggle(self: &Rc<Self>, doc: &mut Document) {
        if let Some(open) = self.open.take() {
            self.close(doc, open);
            return;
        }
        let Some(agent) = self.shown.borrow().clone() else {
            return;
        };
        let (held, closing) = (Rc::clone(self), Rc::clone(self));
        let open = Popover::new()
            .anchor(PopoverAnchor::Node(self.button))
            .dismiss(PopoverDismiss::Light {
                invoker: Some(self.button),
            })
            .focus(PopoverFocus::Restore)
            .role("dialog", text::PICK_MODEL.get())
            .content(move |doc, root| held.fill(doc, root, agent))
            .on_close(move |doc| {
                closing.open.set(None);
                doc.set_attr(closing.button, "aria-expanded", "false");
            })
            .open_window(doc);
        self.open.set(Some(open));
        doc.set_attr(self.button, "aria-expanded", "true");
    }

    fn close(&self, doc: &mut Document, open: PopoverHandle) {
        self.open.set(None);
        doc.set_attr(self.button, "aria-expanded", "false");
        open.close(doc);
    }

    fn fill(self: Rc<Self>, doc: &mut Document, root: NodeId, agent: Agent) {
        // The surface of the kit's menus; a popover has none of its own.
        doc.add_class(root, "pop");
        let body = element(doc, root, Tag::Div, "agent-pick");
        doc.set_attr(body, "id", "agent-pick");
        self.models(doc, body, &agent);
        let levels = self
            .runtimes
            .borrow()
            .iter()
            .find(|runtime| runtime.id == agent.runtime)
            .map(|runtime| runtime.efforts.clone())
            .unwrap_or_default();
        if !levels.is_empty() {
            self.levels(doc, body, &agent, &levels);
        }
    }

    fn models(self: &Rc<Self>, doc: &mut Document, body: NodeId, agent: &Agent) {
        let mut picks = Vec::new();
        let mut rows = Vec::new();
        for runtime in self.runtimes.borrow().iter() {
            let own = runtime.id == agent.runtime;
            let mut add = |model: Option<&str>, label: String, detail: &str| {
                rows.push(ListboxRow {
                    group: runtime.name.clone(),
                    label,
                    detail: detail.to_owned(),
                    selected: own && (model.is_none() || model == agent.model_id.as_deref()),
                    // Two providers may name a model alike.
                    key: Some(rows.len() as u64),
                    ..ListboxRow::default()
                });
                picks.push(Pick {
                    runtime: runtime.id.clone(),
                    moved: !own,
                    model: model.map(str::to_owned),
                    effort: None,
                });
            };
            for (id, name) in &runtime.models {
                match id.as_str() {
                    "default" => add(Some(id), text::default_model(&runtime.name), ""),
                    _ if id == name => add(Some(id), name.clone(), ""),
                    _ => add(Some(id), name.clone(), id),
                }
            }
            if runtime.models.is_empty() {
                add(None, text::default_model(&runtime.name), "");
            }
        }
        let current = rows.iter().position(|row| row.selected);
        let search = doc.mount_component::<SearchField>(
            body,
            SearchField::<()>::default()
                .label(text::SEARCH_MODELS.get())
                .placeholder(text::SEARCH_MODELS.get()),
        );
        let input = doc
            .component_state::<SearchField>(search)
            .expect("the field was just mounted")
            .field()
            .input;
        doc.set_attr(input, "id", "agent-search");
        let list = doc.mount_component::<Listbox>(
            body,
            Listbox::new(rows).input(input).class("agent-models"),
        );
        let handle = *doc
            .component_state::<Listbox>(list)
            .expect("the list was just mounted");
        if let Some(current) = current {
            handle.select_source(doc, current, ListboxReveal::Nearest);
        }
        doc.on_action::<FieldAction>(search, move |doc, action| {
            if let FieldAction::Input(query) = action {
                handle.filter(doc, query);
            }
            true
        });
        let picker = Rc::clone(self);
        doc.on_action::<ListboxAction>(list, move |doc, action| {
            if let ListboxAction::Activate(at, _) = action {
                if let Some(open) = picker.open.get() {
                    picker.close(doc, open);
                }
                (picker.picked)(doc, picks[*at].clone());
            }
            true
        });
    }

    fn levels(
        self: &Rc<Self>,
        doc: &mut Document,
        body: NodeId,
        agent: &Agent,
        levels: &[(String, String)],
    ) {
        let row = element(doc, body, Tag::Div, "agent-levels");
        doc.set_attr(row, "role", "group");
        doc.set_attr(row, "aria-label", text::EFFORT.get());
        text_element(doc, row, Tag::Span, "agent-levels-name", text::EFFORT.get());
        let buttons: Rc<[NodeId]> = levels
            .iter()
            .map(|(id, _)| {
                let button = text_element(doc, row, Tag::Button, "agent-level", text::effort(id));
                doc.set_attr(button, "type", "button");
                doc.set_attr(button, "id", format!("agent-level-{id}"));
                let on = agent.level.as_ref() == Some(id);
                doc.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
                button
            })
            .collect();
        for (at, (id, _)) in levels.iter().enumerate() {
            let (picker, all) = (Rc::clone(self), Rc::clone(&buttons));
            let pick = Pick {
                runtime: agent.runtime.clone(),
                moved: false,
                model: None,
                effort: Some(id.clone()),
            };
            doc.on(buttons[at], EventKind::Click, move |doc, _| {
                for (other, &button) in all.iter().enumerate() {
                    let on = other == at;
                    doc.set_attr(button, "aria-pressed", if on { "true" } else { "false" });
                }
                (picker.picked)(doc, pick.clone());
            });
        }
    }
}

/// The agent and the project in the row under a composer's words.
pub struct AgentLine {
    picker: Rc<Picker>,
    logo: NodeId,
    model: NodeId,
    effort: NodeId,
    project: NodeId,
    dot: NodeId,
    name: NodeId,
}

impl AgentLine {
    /// `picked` gets what the owner picks.
    pub fn mount(
        doc: &mut Document,
        lead: NodeId,
        picked: impl Fn(&mut Document, Pick) + 'static,
    ) -> Self {
        let agent = element(doc, lead, Tag::Button, "compose-pill");
        doc.set_attr(agent, "id", "composer-agent");
        doc.set_attr(agent, "type", "button");
        doc.set_attr(agent, "aria-haspopup", "dialog");
        doc.set_attr(agent, "aria-expanded", "false");
        let logo = element(doc, agent, Tag::Span, "agent-logo");
        let model = element(doc, agent, Tag::Span, "compose-pill-text");
        let effort = element(doc, agent, Tag::Span, "compose-pill-more");
        let chevron = element(doc, agent, Tag::Span, "compose-pill-chevron");
        doc.mount_component::<AnyIcon>(chevron, Glyph::Chev.to_any());
        let picker = Rc::new(Picker {
            button: agent,
            shown: RefCell::default(),
            runtimes: RefCell::default(),
            open: Cell::default(),
            picked: Box::new(picked),
        });
        let held = Rc::clone(&picker);
        doc.on(agent, EventKind::Click, move |doc, _| held.toggle(doc));
        let project = element(doc, lead, Tag::Div, "compose-pill");
        doc.set_attr(project, "id", "composer-project");
        let dot = project_dot(doc, project, None);
        let name = element(doc, project, Tag::Span, "compose-pill-text");
        Self {
            picker,
            logo,
            model,
            effort,
            project,
            dot,
            name,
        }
    }

    pub fn draw(
        &self,
        doc: &mut Document,
        store: &Store,
        agent: Option<Agent>,
        project: Option<&Project>,
    ) {
        let button = self.picker.button;
        let usable = |runtime: &&RuntimeView| !runtime.hosts.is_empty();
        let runtimes = &store.status.runtimes;
        if !self
            .picker
            .runtimes
            .borrow()
            .iter()
            .eq(runtimes.iter().filter(usable))
        {
            *self.picker.runtimes.borrow_mut() = runtimes.iter().filter(usable).cloned().collect();
        }
        doc.set_attr(button, "hidden", agent.is_none());
        if let Some(agent) = &agent {
            show_logo(doc, self.logo, logo(&agent.runtime, agent.model.as_deref()));
            doc.set_text(self.model, agent.model.as_deref().unwrap_or(&agent.name));
            doc.set_attr(self.effort, "hidden", agent.effort.is_none());
            doc.set_text(self.effort, agent.effort.as_deref().unwrap_or_default());
            let words = agent.words();
            doc.set_attr(button, "aria-label", words.clone());
            doc.set_attr(button, "title", words);
        }
        *self.picker.shown.borrow_mut() = agent;
        doc.set_attr(self.project, "hidden", project.is_none());
        if let Some(project) = project {
            set_project_color(doc, self.dot, Some(project.color));
            doc.set_text(self.name, &project.name);
            doc.set_attr(self.project, "title", text::in_project(&project.name));
        }
    }
}
