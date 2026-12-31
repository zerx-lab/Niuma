//! The automation page: routines, the GitHub webhook, generic hooks and their
//! deliveries, one tab each. What several of them need is here: the buttons
//! that copy and open, the dialogs and their fields.

mod deliveries;
mod github;
mod hooks;
mod routines;

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
};

use brayer::{
    icons::Icon,
    kit::{
        Button, Dialog, DialogHandle, DialogSize, FieldAction, FieldHandle, IconButton, Segmented,
        Select, SelectAction, SelectOption, Tab, Tabs, TabsAction, TextArea, TextAreaHandle,
        TextField, ToastLevel, toast_level,
    },
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, tz::TimeZone};
use niuma_core::{Hook, MemberView, Project, Settings};

use super::{Ctx, Page, View};
use crate::{
    shell::{Intent, Link},
    state::{Changes, Command, Store},
    text::{self, Text},
    ui::{self, element, page_header, state_word, text_element},
};

/// The tabs, in order: the value a tab carries, its panel's id and its label.
const PANELS: [(&str, &str, Text); 4] = [
    ("routines", "auto-routines", text::AUTO_ROUTINES),
    ("github", "auto-github", text::AUTO_GITHUB),
    ("hooks", "auto-hooks", text::AUTO_HOOKS),
    ("deliveries", "auto-deliveries", text::AUTO_DELIVERIES),
];
const ROUTINES: usize = 0;
const HOOKS: usize = 2;
const DELIVERIES: usize = 3;

/// How close to the end of the deliveries the next page is asked for, in px.
const NEAR_END: f32 = 240.0;

/// What the event handlers of the page reach.
#[derive(Clone)]
struct Env {
    link: Link,
    data: Rc<RefCell<Data>>,
}

/// The copy of the store the handlers read when a person acts.
#[derive(Default)]
struct Data {
    settings: Settings,
    /// Saving before the settings arrived would replace them with defaults.
    settings_ready: bool,
    hooks: Vec<Hook>,
    hooks_ready: bool,
    github_configured: bool,
    projects: Vec<Project>,
    members: Vec<MemberView>,
    now: Timestamp,
}

impl Env {
    fn send(&self, doc: &mut Document, command: Command) {
        self.link.send(doc, Intent::Ask(Box::new(command)));
    }

    /// Changes the settings and saves them whole.
    fn save_settings(&self, doc: &mut Document, edit: impl FnOnce(&mut Settings)) {
        let settings = {
            let mut data = self.data.borrow_mut();
            edit(&mut data.settings);
            data.settings.clone()
        };
        self.send(doc, Command::SaveSettings(Box::new(settings)));
    }
}

/// The header's buttons, one per tab that can add something.
#[derive(Clone, Copy)]
struct Adds {
    routine: NodeId,
    hook: NodeId,
}

impl Adds {
    fn show(self, doc: &mut Document, tab: usize, data: &Data) {
        doc.set_attr(
            self.routine,
            "hidden",
            tab != ROUTINES || !data.settings_ready,
        );
        doc.set_attr(self.hook, "hidden", tab != HOOKS || !data.hooks_ready);
    }
}

pub struct Automation {
    env: Env,
    adds: Adds,
    tab: Rc<Cell<usize>>,
    routines: routines::Routines,
    github: github::Github,
    hooks: hooks::Hooks,
    deliveries: deliveries::Deliveries,
    started: bool,
}

impl Automation {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        let header = page_header(doc, bar, text::AUTOMATION.get());
        let env = Env {
            link: link.clone(),
            data: Rc::default(),
        };
        let adds = Adds {
            routine: add_button(
                doc,
                header.actions,
                "page-add-routine",
                text::ROUTINE_NEW.get(),
            ),
            hook: add_button(doc, header.actions, "page-add-hook", text::HOOK_NEW.get()),
        };
        let handler = env.clone();
        doc.on(adds.routine, EventKind::Click, move |doc, _| {
            routines::open_dialog(doc, &handler, None);
        });
        let handler = env.clone();
        doc.on(adds.hook, EventKind::Click, move |doc, _| {
            hooks::open_dialog(doc, &handler, None);
        });

        let root = element(doc, view, Tag::Div, "automation");
        let strip = element(doc, root, Tag::Div, "auto-strip");
        let tabs = doc.mount_component::<Tabs>(strip, tabs(PANELS[ROUTINES].0));
        doc.patch_attr(tabs, "id", "auto-tabs");
        let body = element(doc, root, Tag::Div, "auto-body");
        let panels = PANELS.map(|(_, id, _)| {
            let panel = element(doc, body, Tag::Div, "auto-panel");
            doc.set_attr(panel, "id", id);
            doc.set_attr(panel, "role", "tabpanel");
            doc.set_attr(panel, "hidden", id != PANELS[ROUTINES].1);
            panel
        });
        adds.show(doc, ROUTINES, &env.data.borrow());

        let routines = routines::Routines::mount(doc, panels[ROUTINES]);
        let github = github::Github::mount(doc, panels[1], &env);
        let hooks = hooks::Hooks::mount(doc, panels[HOOKS]);
        let deliveries = deliveries::Deliveries::mount(doc, panels[DELIVERIES], &env);

        let tab = Rc::new(Cell::new(ROUTINES));
        let (active, handler) = (Rc::clone(&tab), env.clone());
        doc.on_action::<TabsAction>(tabs, move |doc, action| {
            let TabsAction::Select(value) = action else {
                return false;
            };
            let Some(at) = PANELS.iter().position(|(held, ..)| held == value) else {
                return false;
            };
            doc.patch_component::<Tabs>(tabs, self::tabs(value));
            for (index, &panel) in panels.iter().enumerate() {
                doc.set_attr(panel, "hidden", index != at);
            }
            active.set(at);
            adds.show(doc, at, &handler.data.borrow());
            doc.set_scroll(body, 0.0, 0.0);
            true
        });
        let (active, more) = (Rc::clone(&tab), deliveries.more(&env));
        doc.on(body, EventKind::Scroll, move |doc, _| {
            if active.get() == DELIVERIES
                && doc.max_scroll(body).y - doc.node(body).scroll[1] < NEAR_END
            {
                more.request(doc);
            }
        });

        Self {
            env,
            adds,
            tab,
            routines,
            github,
            hooks,
            deliveries,
            started: false,
        }
    }
}

impl View for Automation {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let first = !std::mem::replace(&mut self.started, true);
        let changes = if first {
            Changes::SETTINGS
                | Changes::STATUS
                | Changes::PROJECTS
                | Changes::HOOKS
                | Changes::DELIVERIES
        } else {
            changes
        };
        let store = ctx.store;
        {
            let mut data = self.env.data.borrow_mut();
            data.now = ctx.now;
            if changes.any(Changes::SETTINGS) {
                data.settings.clone_from(&store.settings);
                data.settings_ready = store.loaded(Changes::SETTINGS);
            }
            if changes.any(Changes::HOOKS) {
                data.hooks.clone_from(&store.hooks);
                data.hooks_ready = store.loaded(Changes::HOOKS);
                data.github_configured = store.github.configured;
            }
            if changes.any(Changes::PROJECTS) {
                data.projects.clone_from(&store.projects);
            }
            if changes.any(Changes::STATUS) {
                data.members.clone_from(&store.status.members);
            }
            self.adds.show(doc, self.tab.get(), &data);
        }
        let shared = Changes::PROJECTS | Changes::STATUS | Changes::CLOCK;
        if changes.any(Changes::SETTINGS | shared) {
            self.routines.update(doc, ctx, &self.env);
        }
        if changes.any(Changes::HOOKS | Changes::PROJECTS) {
            self.github.update(doc, ctx, first);
        }
        if changes.any(Changes::HOOKS | shared) {
            self.hooks.update(doc, ctx, &self.env, first);
        }
        if changes.any(Changes::DELIVERIES | Changes::HOOKS | shared) {
            self.deliveries.update(doc, ctx, &self.env);
        }
    }
}

fn tabs(selected: &str) -> Tabs {
    Tabs::default()
        .label(text::AUTOMATION.get())
        .bare(true)
        .tab_class("auto-tab")
        .selected(selected)
        .tabs(
            PANELS
                .iter()
                .map(|&(value, panel, label)| Tab::new(value, label.get()).controls(panel))
                .collect(),
        )
}

fn add_button(doc: &mut Document, parent: NodeId, id: &'static str, label: &str) -> NodeId {
    let button =
        doc.mount_component::<Button>(parent, Button::default().label(label).accent(true).sm(true));
    doc.patch_attr(button, "id", id);
    button
}

/// An icon button that runs `act`; `label` is its name and its tooltip.
fn icon_button(
    doc: &mut Document,
    parent: NodeId,
    icon: Icon,
    label: &str,
    act: impl Fn(&mut Document) + 'static,
) -> NodeId {
    let button = doc.mount_component::<IconButton>(
        parent,
        IconButton::default().icon(icon).label(label).title(label),
    );
    doc.on(button, EventKind::Click, move |doc, _| act(doc));
    button
}

/// A button that copies what [`set_copy`] gave it.
pub(super) fn copy_button(doc: &mut Document, parent: NodeId, label: &str) -> NodeId {
    let button = doc.mount_component::<IconButton>(
        parent,
        IconButton::default()
            .icon(Icon::Copy)
            .label(label)
            .title(label),
    );
    doc.on(button, EventKind::Click, move |doc, _| {
        let Some(value) = attr_text(doc, button, "data-copy") else {
            return;
        };
        doc.copy(value);
        toast_level(doc, ToastLevel::Success, text::AUTO_COPIED.get(), "");
    });
    button
}

pub(super) fn set_copy(doc: &mut Document, button: NodeId, value: &str) {
    doc.set_attr(button, "data-copy", value.to_owned());
}

fn attr_text(doc: &Document, node: NodeId, name: &str) -> Option<String> {
    doc.attr(node, name)
        .and_then(|value| value.text())
        .map(Cow::into_owned)
}

/// A link to a task; [`set_task_link`] says which.
pub(super) fn task_link(doc: &mut Document, parent: NodeId, link: &Link) -> NodeId {
    let node = element(doc, parent, Tag::Button, "auto-link");
    let link = link.clone();
    doc.on(node, EventKind::Click, move |doc, _| {
        if let Some(id) = attr_text(doc, node, "data-task") {
            link.send(doc, Intent::Open(Page::Task(id)));
        }
    });
    node
}

/// Points a [`task_link`] at `id`, or hides it.
fn set_task_link(doc: &mut Document, node: NodeId, store: &Store, id: Option<&str>) {
    doc.set_attr(node, "hidden", id.is_none());
    let Some(id) = id else { return };
    doc.set_attr(node, "data-task", id.to_owned());
    match store.task(id) {
        Some(task) => doc.set_text(node, &format!("{id} {} · {}", task.title, state_word(task))),
        None => doc.set_text(node, id),
    }
}

/// A time as a person says it: 今天 09:00, 明天 09:00, 周一 09:00, 1月5日 09:00.
fn when(time: Timestamp, now: Timestamp, zone: &TimeZone) -> String {
    let then = time.to_zoned_datetime(zone.clone()).date();
    let today = now.to_zoned_datetime(zone.clone()).date();
    let clock = ui::clock(time, zone);
    match today.until(then).map(|span| span.get_days()) {
        Ok(0) => text::day_today(&clock),
        Ok(1) => text::day_tomorrow(&clock),
        Ok(2..=6) => {
            let weekday = then.weekday().to_monday_one_offset();
            text::day_of_week(usize::from(weekday.unsigned_abs()), &clock)
        }
        _ => text::day_of_month(then.month(), then.day(), &clock),
    }
}

/// A member's name, or its id when the team does not list it.
fn member_name<'a>(members: &'a [MemberView], id: &'a str) -> &'a str {
    members
        .iter()
        .find(|member| member.id == id)
        .map_or(id, |member| member.name.as_str())
}

/// A project's dot and name in a row.
#[derive(Clone, Copy)]
struct ProjectTag {
    dot: NodeId,
    name: NodeId,
}

impl ProjectTag {
    fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let node = element(doc, parent, Tag::Span, "auto-tag");
        let dot = ui::project_dot(doc, node, None);
        let name = element(doc, node, Tag::Span, "auto-tag-name");
        Self { dot, name }
    }

    /// Shows the project `slug`; one the store does not have by its slug.
    fn set(self, doc: &mut Document, store: &Store, slug: Option<&str>) {
        let project = slug.and_then(|slug| store.project(slug));
        ui::set_project_color(doc, self.dot, project.map(|p| p.color));
        let name = project.map_or_else(
            || slug.unwrap_or(text::UNGROUPED.get()),
            |project| project.name.as_str(),
        );
        doc.set_text(self.name, name);
    }
}

/// The choices of a project select: none, then every project that takes work,
/// and `current` even when it takes none any more.
fn project_options(projects: &[Project], current: &str) -> Vec<(String, String)> {
    let mut shown: Vec<&Project> = projects
        .iter()
        .filter(|p| !p.archived || p.slug == current)
        .collect();
    shown.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
    let mut options = vec![(String::new(), text::UNGROUPED.get().to_owned())];
    options.extend(shown.iter().map(|p| (p.slug.clone(), p.name.clone())));
    if !options.iter().any(|(value, _)| value == current) {
        options.push((current.to_owned(), current.to_owned()));
    }
    options
}

/// The choices of a member select, with `current` even when the team does not
/// list it.
fn member_options(members: &[MemberView], current: &str) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = members
        .iter()
        .map(|m| (m.id.clone(), m.name.clone()))
        .collect();
    if !current.is_empty() && !members.iter().any(|m| m.id == current) {
        options.push((current.to_owned(), current.to_owned()));
    }
    options
}

/// A labelled control of a dialog with the line that says what is wrong with
/// it.
#[derive(Clone, Copy)]
struct FormRow {
    row: NodeId,
    control: NodeId,
    error: NodeId,
}

impl FormRow {
    fn mount(doc: &mut Document, form: NodeId, label: &str) -> Self {
        let row = element(doc, form, Tag::Div, "form-row");
        text_element(doc, row, Tag::Span, "form-label", label);
        let control = element(doc, row, Tag::Div, "form-control");
        let error = element(doc, row, Tag::Span, "form-error");
        doc.set_attr(error, "role", "alert");
        doc.set_attr(error, "hidden", true);
        let this = Self {
            row,
            control,
            error,
        };
        // What was wrong is no longer so once the field is typed in.
        doc.on(row, EventKind::Input, move |doc, _| {
            this.set_error(doc, None)
        });
        this
    }

    fn set_error(self, doc: &mut Document, message: Option<&str>) {
        doc.set_attr(self.error, "hidden", message.is_none());
        doc.set_text(self.error, message.unwrap_or(""));
    }
}

/// A one-line field of a dialog.
#[derive(Clone, Copy)]
struct Input {
    row: FormRow,
    field: FieldHandle,
}

impl Input {
    fn mount(
        doc: &mut Document,
        form: NodeId,
        id: &'static str,
        label: &str,
        placeholder: &str,
        value: &str,
    ) -> Self {
        let row = FormRow::mount(doc, form, label);
        let node = doc.mount_component::<TextField>(
            row.control,
            TextField::<()>::default()
                .label(label)
                .placeholder(placeholder)
                .value(value),
        );
        let field = doc
            .component_state::<TextField>(node)
            .expect("the field was just mounted")
            .field();
        doc.patch_attr(field.input, "id", id);
        Self { row, field }
    }

    fn value(self, doc: &Document) -> String {
        self.field.value(doc).trim().to_owned()
    }
}

/// A field of several lines of a dialog.
fn area(
    doc: &mut Document,
    form: NodeId,
    id: &'static str,
    label: &str,
    placeholder: &str,
    value: &str,
) -> (FormRow, TextAreaHandle) {
    let row = FormRow::mount(doc, form, label);
    let node = doc.mount_component::<TextArea>(
        row.control,
        TextArea::<()>::default()
            .label(label)
            .placeholder(placeholder)
            .value(value)
            .rows(4),
    );
    let area = doc
        .component_state::<TextArea>(node)
        .expect("the area was just mounted")
        .area();
    doc.set_attr(area.input, "id", id);
    (row, area)
}

/// A select of a dialog and the choice it holds. Its actions go on bubbling,
/// so that the form can follow them.
fn select(
    doc: &mut Document,
    form: NodeId,
    id: &'static str,
    label: &str,
    options: Vec<(String, String)>,
    value: String,
) -> Rc<RefCell<String>> {
    let row = FormRow::mount(doc, form, label);
    let options: Vec<SelectOption<String>> = options
        .into_iter()
        .map(|(value, label)| SelectOption::new(value, label))
        .collect();
    let node = doc.mount_component::<Select>(
        row.control,
        Select::default()
            .label(label)
            .options(options)
            .value(value.clone()),
    );
    doc.patch_attr(node, "id", id);
    let chosen = Rc::new(RefCell::new(value));
    let held = Rc::clone(&chosen);
    doc.on_action::<SelectAction>(node, move |_, action| {
        let SelectAction::Change(value) = action;
        held.borrow_mut().clone_from(value);
        false
    });
    chosen
}

/// A row of choices in a dialog.
fn segmented(
    doc: &mut Document,
    form: NodeId,
    id: &'static str,
    label: &str,
    options: &[(&str, &str)],
    value: &str,
) -> (FormRow, NodeId) {
    let row = FormRow::mount(doc, form, label);
    let mut choices = Segmented::default().class("mode-seg").value(value);
    for &(value, label) in options {
        choices = choices.option(value, label);
    }
    let node = doc.mount_component::<Segmented>(row.control, choices);
    doc.patch_attr(node, "id", id);
    doc.patch_attr(node, "aria-label", label.to_owned());
    (row, node)
}

fn form_dialog(
    doc: &mut Document,
    title: &str,
    verb: &str,
    form: NodeId,
    submit: impl Fn(&mut Document) -> bool + 'static,
) {
    open_form(doc, Dialog::new(title), verb, form, submit);
}

/// Opens `form` in `dialog` over the app. Its accent button and ⏎ in a field
/// run `submit`; the dialog closes when that returns true.
pub(super) fn open_form(
    doc: &mut Document,
    dialog: Dialog,
    verb: &str,
    form: NodeId,
    submit: impl Fn(&mut Document) -> bool + 'static,
) -> Option<DialogHandle> {
    let app = doc.get_element_by_id("app")?;
    let slot: Rc<Cell<Option<DialogHandle>>> = Rc::default();
    let own = Rc::clone(&slot);
    let run: Rc<dyn Fn(&mut Document)> = Rc::new(move |doc: &mut Document| {
        if submit(doc)
            && let Some(dialog) = own.get()
        {
            dialog.close(doc);
        }
    });
    let enter = Rc::clone(&run);
    doc.on_action::<FieldAction>(form, move |doc, action| {
        if matches!(action, FieldAction::Submit(_)) {
            enter(doc);
            return true;
        }
        false
    });
    let dialog = dialog
        .size(DialogSize::Md)
        .cancel(text::CANCEL.get())
        .primary(verb, move |doc| run(doc))
        .body(move |doc, body| doc.append(body, form))
        .open(doc, app);
    slot.set(Some(dialog));
    dialog.focus_first(doc);
    Some(dialog)
}

/// Asks before something is lost for good.
fn confirm(
    doc: &mut Document,
    title: &str,
    body: &str,
    verb: &str,
    act: impl Fn(&mut Document) + 'static,
) {
    let Some(app) = doc.get_element_by_id("app") else {
        return;
    };
    let slot: Rc<Cell<Option<DialogHandle>>> = Rc::default();
    let own = Rc::clone(&slot);
    let dialog = Dialog::new(title)
        .subtitle(body)
        .alert()
        .danger(true)
        .size(DialogSize::Sm)
        .cancel(text::CANCEL.get())
        .primary(verb, move |doc| {
            act(doc);
            if let Some(dialog) = own.get() {
                dialog.close(doc);
            }
        })
        .open(doc, app);
    slot.set(Some(dialog));
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        prelude::*,
    };

    use crate::Niuma;

    /// The demo on the automation page. It opens at 23:40 on a Wednesday,
    /// inside the rest hours of 23:00 to 09:00.
    fn open() -> Session<Niuma> {
        let mut session = Session::<Niuma>::new(vec!["--demo".to_owned()]).expect("a GPU");
        let viewport = Viewport {
            width: 1200.0,
            height: 760.0,
            scale: 1.0,
        };
        session
            .open("niuma", PathBuf::new(), viewport, false, "")
            .expect("boots");
        run(&mut session, &["click \"#nav-automation\"", "wait 300"]);
        session
    }

    fn run(session: &mut Session<Niuma>, commands: &[&str]) {
        for command in commands {
            session.control(command).0.expect(command);
        }
    }

    fn text(session: &mut Session<Niuma>, id: &str) -> String {
        let doc = session.app().ui();
        let node = doc.get_element_by_id(id).expect(id);
        doc.text_content(node)
    }

    /// Whether the element exists and nothing around it is hidden.
    fn shown(session: &mut Session<Niuma>, id: &str) -> bool {
        let doc = session.app().ui();
        doc.get_element_by_id(id).is_some_and(|node| {
            std::iter::once(node)
                .chain(doc.ancestors(node))
                .all(|node| doc.attr(node, "hidden").is_none())
        })
    }

    #[test]
    fn a_new_routine_previews_its_next_times_and_is_saved() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#page-add-routine\"",
                "wait 300",
                "click \"#routine-name\"",
                "type \"周报\"",
                "click \"#routine-prompt\"",
                "type \"汇总这周的进展\"",
            ],
        );
        assert_eq!(
            text(&mut session, "routine-preview"),
            "接下来：明天 09:00、周五 09:00、周六 09:00"
        );
        assert!(!shown(&mut session, "routine-rest-note"));
        run(&mut session, &["click \".mdl-go\"", "wait 300"]);
        let row = text(&mut session, "routine-周报");
        for said in ["汇总这周的进展", "组长", "每天 09:00", "下次 明天 09:00"] {
            assert!(row.contains(said), "{said} is missing from {row}");
        }
    }

    #[test]
    fn a_time_in_the_rest_hours_is_noted() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#page-add-routine\"",
                "wait 300",
                "click \"#routine-time\"",
                "key cmd+a",
                "type \"02:00\"",
            ],
        );
        assert!(shown(&mut session, "routine-rest-note"));
        assert!(text(&mut session, "routine-preview").contains("明天 02:00（休息时间）"));
    }

    #[test]
    fn a_new_hook_shows_its_token_once() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#auto-tabs [data-m='hooks']\"",
                "click \"#page-add-hook\"",
                "wait 300",
                "click \"#hook-name\"",
                "type \"磁盘告警\"",
                "click \"#hook-id\"",
                "type \"disk\"",
                "click \"#hook-instructions\"",
                "type \"清理构建缓存\"",
                "click \".mdl-go\"",
                "wait 300",
            ],
        );
        assert!(shown(&mut session, "hook-created"));
        assert_eq!(
            text(&mut session, "hook-created-token"),
            "demo-hook-token-1"
        );
        assert!(
            text(&mut session, "hook-created-example")
                .contains("Authorization: Bearer demo-hook-token-1")
        );
        assert!(text(&mut session, "hook-disk").contains("磁盘告警"));

        run(
            &mut session,
            &[
                "click \"#nav-reports\"",
                "click \"#nav-automation\"",
                "wait 300",
                "click \"#auto-tabs [data-m='hooks']\"",
            ],
        );
        assert!(shown(&mut session, "hook-disk"));
        assert!(!shown(&mut session, "hook-created"));
    }

    #[test]
    fn replaying_a_failed_delivery_shows_its_new_outcome() {
        let mut session = open();
        run(
            &mut session,
            &["click \"#auto-tabs [data-m='deliveries']\""],
        );
        assert_eq!(
            text(&mut session, "delivery-d-0-outcome"),
            "失败：仓库还没有 clone 到任何机器"
        );
        run(&mut session, &["click \"#delivery-d-0-replay\""]);
        assert_eq!(
            text(&mut session, "delivery-d-0-outcome"),
            "重放中，等主机处理"
        );
        assert!(!shown(&mut session, "delivery-d-0-replay"));
        run(&mut session, &["wait 2000"]);
        assert_eq!(text(&mut session, "delivery-d-0-outcome"), "已处理");
        assert!(text(&mut session, "delivery-d-0").contains("T-0013"));
    }
}
