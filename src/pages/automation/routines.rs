//! The routines tab: each routine with its next and last run, and the dialog
//! that adds and edits them.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use brayer::{
    icons::Icon,
    kit::{Button, FieldAction, SegmentedAction, SelectAction, Switch, SwitchAction},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, civil::Time, tz::TimeZone};
use niuma_core::{
    Op, Routine, Source, rest,
    schedule::{self, Every, EveryError},
};

use super::{
    Data, Env, FormRow, Input, ProjectTag, area, confirm, form_dialog, icon_button, member_name,
    member_options, project_options, segmented, select, set_task_link, task_link, when,
};
use crate::{
    pages::Ctx,
    state::{Changes, Command},
    text::{self, Text},
    ui::{self, Keyed, Shown, StateView, element, text_element},
};

/// The member a new routine starts with, when the team has it.
const MEMBER: &str = "lead";
/// The days as `Routine.every` spells them, Monday first.
const DAYS: [&str; 7] = ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"];

/// The ways the dialog offers to say when a routine runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Daily,
    Weekdays,
    Weekly,
    Hours,
    /// Any other form `Every` reads.
    Custom,
}

const KINDS: [(Kind, &str, Text); 5] = [
    (Kind::Daily, "daily", text::ROUTINE_DAILY),
    (Kind::Weekdays, "weekdays", text::ROUTINE_WEEKDAYS),
    (Kind::Weekly, "weekly", text::ROUTINE_WEEKLY),
    (Kind::Hours, "hours", text::ROUTINE_INTERVAL),
    (Kind::Custom, "custom", text::ROUTINE_CUSTOM),
];

pub(super) struct Routines {
    state_box: NodeId,
    state: StateView,
    list: NodeId,
    rows: Keyed<Row>,
}

struct Row {
    switch: NodeId,
    project: ProjectTag,
    member: NodeId,
    prompt: NodeId,
    schedule: NodeId,
    next: NodeId,
    rest: NodeId,
    last: NodeId,
    task: NodeId,
    run: NodeId,
}

impl Routines {
    pub(super) fn mount(doc: &mut Document, panel: NodeId) -> Self {
        let state_box = element(doc, panel, Tag::Div, "auto-state");
        let state = StateView::mount(doc, state_box);
        let list = element(doc, panel, Tag::Div, "auto-list");
        doc.set_attr(list, "id", "routine-list");
        Self {
            state_box,
            state,
            list,
            rows: Keyed::default(),
        }
    }

    pub(super) fn update(&mut self, doc: &mut Document, ctx: &Ctx, env: &Env) {
        let store = ctx.store;
        let loaded = store.loaded(Changes::SETTINGS);
        let routines = &store.settings.routines;
        let empty = !loaded || routines.is_empty();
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
                    icon: Icon::Clock,
                    title: text::ROUTINE_NONE.get().to_owned(),
                    body: text::ROUTINE_NONE_HINT.get().to_owned(),
                },
            );
        }
        let zone = schedule::zone(&store.settings.owner.timezone);
        let items: Vec<(&String, &Routine)> = routines.iter().collect();
        self.rows.sync(
            doc,
            self.list,
            &items,
            |item| item.0.as_str(),
            |doc, item| build(doc, env, item.0),
            |doc, _, row, &(name, routine)| fill(doc, row, ctx, &zone, name, routine),
        );
    }
}

fn build(doc: &mut Document, env: &Env, name: &str) -> (NodeId, Row) {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "auto-item");
    doc.set_attr(node, "id", format!("routine-{name}"));

    let switch = doc.mount_component::<Switch>(
        node,
        Switch::<()>::default().aria_label(text::auto_enable(name)),
    );
    let (handler, held) = (env.clone(), name.to_owned());
    doc.on_action::<SwitchAction>(switch, move |doc, action| {
        let SwitchAction::Changed(on) = action;
        let on = *on;
        handler.save_settings(doc, |settings| {
            if let Some(routine) = settings.routines.get_mut(&held) {
                routine.disabled = !on;
            }
        });
        true
    });

    let main = element(doc, node, Tag::Div, "auto-main");
    let head = element(doc, main, Tag::Div, "auto-head");
    text_element(doc, head, Tag::Span, "auto-name", name);
    let project = ProjectTag::mount(doc, head);
    let member = element(doc, head, Tag::Span, "auto-tag");
    let prompt = element(doc, main, Tag::P, "auto-text");
    let facts = element(doc, main, Tag::Div, "auto-facts");
    let schedule = element(doc, facts, Tag::Span, "auto-schedule");
    let next = element(doc, facts, Tag::Span, "auto-next");
    let rest = text_element(
        doc,
        facts,
        Tag::Span,
        "auto-note",
        text::ROUTINE_REST_NOTE.get(),
    );
    let history = element(doc, main, Tag::Div, "auto-facts");
    let last = element(doc, history, Tag::Span, "auto-last");
    let task = task_link(doc, history, &env.link);

    let actions = element(doc, node, Tag::Div, "auto-acts");
    let run = doc.mount_component::<Button>(
        actions,
        Button::default()
            .label(text::ROUTINE_RUN.get())
            .icon(Some(Icon::Play))
            .quiet(true)
            .sm(true),
    );
    doc.patch_attr(run, "id", format!("routine-{name}-run"));
    let (handler, held) = (env.clone(), name.to_owned());
    doc.on(run, EventKind::Click, move |doc, _| {
        let op = Op::RunRoutine { name: held.clone() };
        handler.send(doc, Command::Act(op));
    });
    let (handler, held) = (env.clone(), name.to_owned());
    let edit = icon_button(
        doc,
        actions,
        Icon::Pen,
        &text::auto_edit(name),
        move |doc| open_dialog(doc, &handler, Some(&held)),
    );
    doc.patch_attr(edit, "id", format!("routine-{name}-edit"));
    let (handler, held) = (env.clone(), name.to_owned());
    let delete = icon_button(
        doc,
        actions,
        Icon::Trash,
        &text::auto_delete(name),
        move |doc| {
            let (handler, held) = (handler.clone(), held.clone());
            confirm(
                doc,
                &text::routine_delete_title(&held),
                text::ROUTINE_DELETE_BODY.get(),
                text::AUTO_DELETE.get(),
                move |doc| {
                    handler.save_settings(doc, |settings| {
                        settings.routines.remove(&held);
                    });
                },
            );
        },
    );
    doc.patch_attr(delete, "id", format!("routine-{name}-delete"));

    let row = Row {
        switch,
        project,
        member,
        prompt,
        schedule,
        next,
        rest,
        last,
        task,
        run,
    };
    (node, row)
}

/// When a routine runs next, as far as the app can tell.
enum Next {
    Off,
    /// Its schedule does not parse, so the team never runs it.
    Unreadable,
    /// It is overdue.
    Due,
    /// An interval that has not run yet counts from when it was enabled,
    /// which the app does not know.
    Within(i64),
    At(Timestamp),
}

fn next_run(
    routine: &Routine,
    every: Option<Every>,
    last: Option<Timestamp>,
    now: Timestamp,
    zone: &TimeZone,
) -> Next {
    if routine.disabled {
        return Next::Off;
    }
    let Some(every) = every else {
        return Next::Unreadable;
    };
    match (every, last) {
        (Every::Interval(gap), None) => Next::Within(gap.as_secs()),
        (Every::Interval(_), Some(run)) => {
            let at = schedule::next(every, Some(run), run, zone);
            if at <= now { Next::Due } else { Next::At(at) }
        }
        _ => Next::At(schedule::next(every, last, now, zone)),
    }
}

fn hm(time: Time) -> String {
    format!("{:02}:{:02}", time.hour(), time.minute())
}

/// A schedule in words.
fn words(every: Every) -> String {
    match every {
        Every::Interval(gap) => text::routine_every(gap.as_secs()),
        Every::Daily(at) => text::routine_daily(&hm(at)),
        Every::Weekdays(at) => text::routine_weekdays(&hm(at)),
        Every::Weekly(day, at) => {
            let day = usize::from(day.to_monday_one_offset().unsigned_abs());
            text::routine_weekly(day, &hm(at))
        }
    }
}

fn fill(doc: &mut Document, row: &Row, ctx: &Ctx, zone: &TimeZone, name: &str, routine: &Routine) {
    let store = ctx.store;
    doc.patch_component::<Switch>(
        row.switch,
        Switch::<()>::default()
            .aria_label(text::auto_enable(name))
            .checked(!routine.disabled),
    );
    row.project.set(doc, store, routine.project.as_deref());
    doc.set_text(
        row.member,
        member_name(&store.status.members, &routine.member),
    );
    match &routine.flow {
        Some(flow) => doc.set_text(row.prompt, &text::routine_flow(flow)),
        None => doc.set_text(row.prompt, &routine.prompt),
    }

    let every = routine.every.parse::<Every>().ok();
    match every {
        Some(every) => doc.set_text(row.schedule, &words(every)),
        None => doc.set_text(row.schedule, &routine.every),
    }
    let task = store
        .status
        .tasks
        .iter()
        .filter(|task| matches!(&task.source, Source::Routine(held) if held == name))
        .max_by_key(|task| task.created);
    let next = next_run(routine, every, task.map(|t| t.created), ctx.now, zone);
    let (said, at) = match next {
        Next::Off => (text::ROUTINE_OFF.get().to_owned(), None),
        Next::Unreadable => (text::ROUTINE_BAD.get().to_owned(), None),
        Next::Due => (text::ROUTINE_DUE.get().to_owned(), Some(ctx.now)),
        Next::Within(seconds) => (text::routine_within(seconds), None),
        Next::At(at) => (text::routine_next(&when(at, ctx.now, zone)), Some(at)),
    };
    doc.set_text(row.next, &said);
    doc.toggle_class(row.next, "bad", matches!(next, Next::Unreadable));
    let project = routine
        .project
        .as_deref()
        .and_then(|slug| store.project(slug));
    let resting = at.is_some_and(|at| rest::state(&store.settings, project, at).resting);
    doc.set_attr(row.rest, "hidden", !resting);

    match task {
        Some(task) => {
            let ago = ui::relative_time(ctx.now, task.created);
            doc.set_text(row.last, &text::routine_last(&ago));
        }
        None => doc.set_text(row.last, text::ROUTINE_NEVER.get()),
    }
    set_task_link(doc, row.task, store, task.map(|t| t.id.as_str()));
    // While its last task is open the team does not start another.
    doc.set_attr(row.run, "hidden", task.is_some_and(|t| !t.state.closed()));
}

/// What the dialog's schedule fields start with.
struct Start {
    kind: Kind,
    time: String,
    /// 1 for Monday.
    day: usize,
    hours: String,
    custom: String,
}

impl Start {
    fn of(every: &str) -> Self {
        let mut start = Self {
            kind: Kind::Daily,
            time: "09:00".to_owned(),
            day: 1,
            hours: "2".to_owned(),
            custom: String::new(),
        };
        match every.parse::<Every>() {
            Ok(Every::Daily(at)) => start.time = hm(at),
            Ok(Every::Weekdays(at)) => {
                start.kind = Kind::Weekdays;
                start.time = hm(at);
            }
            Ok(Every::Weekly(day, at)) => {
                start.kind = Kind::Weekly;
                start.day = usize::from(day.to_monday_one_offset().unsigned_abs());
                start.time = hm(at);
            }
            Ok(Every::Interval(gap)) if gap.as_secs() % 3600 == 0 => {
                start.kind = Kind::Hours;
                start.hours = (gap.as_secs() / 3600).to_string();
            }
            _ => {
                start.kind = Kind::Custom;
                every.clone_into(&mut start.custom);
            }
        }
        start
    }
}

/// The schedule fields of the dialog and the preview under them.
struct Schedule {
    kind: Cell<Kind>,
    day: Cell<usize>,
    time: Input,
    weekday: FormRow,
    hours: Input,
    custom: Input,
    preview: NodeId,
    note: NodeId,
}

impl Schedule {
    /// The `every` the fields spell, or the field that is wrong and why.
    fn read(&self, doc: &Document) -> Result<(String, Every), (FormRow, String)> {
        let kind = self.kind.get();
        let (text, row) = match kind {
            Kind::Daily => (format!("daily {}", self.time.value(doc)), self.time.row),
            Kind::Weekdays => (format!("weekdays {}", self.time.value(doc)), self.time.row),
            Kind::Weekly => {
                let day = DAYS[self.day.get() - 1];
                let text = format!("weekly {day} {}", self.time.value(doc));
                (text, self.time.row)
            }
            Kind::Hours => match self.hours.value(doc).parse::<u32>() {
                Ok(hours) if hours > 0 => (format!("{hours}h"), self.hours.row),
                _ => return Err((self.hours.row, text::ROUTINE_HOURS_INVALID.get().to_owned())),
            },
            Kind::Custom => (self.custom.value(doc), self.custom.row),
        };
        match text.parse::<Every>() {
            Ok(every) => Ok((text, every)),
            Err(_) if matches!(kind, Kind::Daily | Kind::Weekdays | Kind::Weekly) => {
                Err((row, text::ROUTINE_TIME_INVALID.get().to_owned()))
            }
            Err(EveryError::Unknown(written)) => Err((row, text::every_unknown(&written))),
            Err(EveryError::TooShort(written)) => Err((row, text::every_too_short(&written))),
        }
    }

    /// Shows the fields of the chosen kind and the next three times, with a
    /// note when one of them falls into the rest hours of `project`.
    fn show(&self, doc: &mut Document, data: &Data, project: &str) {
        let kind = self.kind.get();
        let timed = matches!(kind, Kind::Daily | Kind::Weekdays | Kind::Weekly);
        for (row, shown) in [
            (self.time.row, timed),
            (self.weekday, kind == Kind::Weekly),
            (self.hours.row, kind == Kind::Hours),
            (self.custom.row, kind == Kind::Custom),
        ] {
            doc.set_attr(row.row, "hidden", !shown);
        }
        let every = self.read(doc).ok().map(|(_, every)| every);
        doc.set_attr(self.preview, "hidden", every.is_none());
        let Some(every) = every else {
            doc.set_attr(self.note, "hidden", true);
            return;
        };
        let zone = schedule::zone(&data.settings.owner.timezone);
        let project = data.projects.iter().find(|p| p.slug == project);
        let mut resting = false;
        let mut after = data.now;
        let times: Vec<String> = (0..3)
            .map(|_| {
                after = schedule::next(every, Some(after), data.now, &zone);
                let mut said = when(after, data.now, &zone);
                if rest::state(&data.settings, project, after).resting {
                    resting = true;
                    said = text::noted(&said, text::ROUTINE_REST.get());
                }
                said
            })
            .collect();
        let said = text::labeled(text::ROUTINE_NEXT.get(), text::list(&times));
        doc.set_text(self.preview, &said);
        doc.set_attr(self.note, "hidden", !resting);
    }
}

/// Opens the dialog for a new routine, or for the one named `editing`.
pub(super) fn open_dialog(doc: &mut Document, env: &Env, editing: Option<&str>) {
    let data = env.data.borrow();
    if !data.settings_ready {
        return;
    }
    let old = editing.and_then(|name| data.settings.routines.get(name));
    let start = Start::of(old.map_or("daily 09:00", |r| r.every.as_str()));
    let project_value = old.and_then(|r| r.project.clone()).unwrap_or_default();
    let member_value = match old {
        Some(routine) => routine.member.clone(),
        None => data
            .members
            .iter()
            .find(|m| m.id == MEMBER)
            .or_else(|| data.members.first())
            .map_or_else(|| MEMBER.to_owned(), |m| m.id.clone()),
    };

    let form = doc.create(Tag::Div);
    doc.add_class(form, "form");
    let name = Input::mount(
        doc,
        form,
        "routine-name",
        text::ROUTINE_NAME.get(),
        "",
        editing.unwrap_or(""),
    );
    let (prompt_row, prompt) = area(
        doc,
        form,
        "routine-prompt",
        text::ROUTINE_PROMPT.get(),
        text::ROUTINE_PROMPT_HINT.get(),
        old.map_or("", |r| r.prompt.as_str()),
    );
    // The stages of a flow have the instructions.
    let is_flow = old.is_some_and(|r| r.flow.is_some());
    doc.set_attr(prompt_row.row, "hidden", is_flow);
    let project = select(
        doc,
        form,
        "routine-project",
        text::PROJECT.get(),
        project_options(&data.projects, &project_value),
        project_value,
    );
    let member = select(
        doc,
        form,
        "routine-member",
        text::ROUTINE_MEMBER.get(),
        member_options(&data.members, &member_value),
        member_value,
    );
    drop(data);

    let group = element(doc, form, Tag::Div, "form");
    let kinds = KINDS.map(|(_, value, label)| (value, label.get()));
    let value = KINDS.iter().find(|(kind, ..)| *kind == start.kind);
    let (_, kind_node) = segmented(
        doc,
        group,
        "routine-kind",
        text::ROUTINE_SCHEDULE.get(),
        &kinds,
        value.map_or("daily", |&(_, value, _)| value),
    );
    let numbers = ["1", "2", "3", "4", "5", "6", "7"];
    let days: [(&str, &str); 7] = std::array::from_fn(|at| (numbers[at], text::weekday(at + 1)));
    let (weekday, day_node) = segmented(
        doc,
        group,
        "routine-weekday",
        text::ROUTINE_WEEKDAY.get(),
        &days,
        numbers[start.day - 1],
    );
    let time = Input::mount(
        doc,
        group,
        "routine-time",
        text::ROUTINE_TIME.get(),
        "09:00",
        &start.time,
    );
    let hours = Input::mount(
        doc,
        group,
        "routine-hours",
        text::ROUTINE_HOURS.get(),
        "",
        &start.hours,
    );
    let custom = Input::mount(
        doc,
        group,
        "routine-custom",
        text::ROUTINE_EXPRESSION.get(),
        text::ROUTINE_EXPRESSION_HINT.get(),
        &start.custom,
    );
    let preview = element(doc, group, Tag::P, "auto-preview");
    doc.set_attr(preview, "id", "routine-preview");
    let note = text_element(
        doc,
        group,
        Tag::P,
        "auto-note",
        text::ROUTINE_REST_NOTE.get(),
    );
    doc.set_attr(note, "id", "routine-rest-note");
    let schedule = Rc::new(Schedule {
        kind: Cell::new(start.kind),
        day: Cell::new(start.day),
        time,
        weekday,
        hours,
        custom,
        preview,
        note,
    });

    let refresh = refresher(&schedule, env, &project);
    refresh(doc);
    let (held, then) = (Rc::clone(&schedule), Rc::clone(&refresh));
    doc.on_action::<SegmentedAction>(kind_node, move |doc, action| {
        let SegmentedAction::Select(value) = action;
        if let Some(&(kind, ..)) = KINDS.iter().find(|(_, held, _)| held == value) {
            held.kind.set(kind);
            then(doc);
        }
        true
    });
    let (held, then) = (Rc::clone(&schedule), Rc::clone(&refresh));
    doc.on_action::<SegmentedAction>(day_node, move |doc, action| {
        let SegmentedAction::Select(value) = action;
        if let Ok(day @ 1..=7) = value.parse::<usize>() {
            held.day.set(day);
            then(doc);
        }
        true
    });
    let then = Rc::clone(&refresh);
    doc.on_action::<SelectAction>(form, move |doc, _| {
        then(doc);
        true
    });
    // Enter goes on up to the form, which submits.
    doc.on_action::<FieldAction>(group, move |doc, action| {
        if matches!(action, FieldAction::Input(_)) {
            refresh(doc);
        }
        false
    });

    let title = match editing {
        Some(_) => text::ROUTINE_EDIT.get(),
        None => text::ROUTINE_NEW.get(),
    };
    let verb = match editing {
        Some(_) => text::AUTO_SAVE.get(),
        None => text::CREATE.get(),
    };
    let env = env.clone();
    let editing = editing.map(str::to_owned);
    form_dialog(doc, title, verb, form, move |doc| {
        let new_name = name.value(doc);
        let new_prompt = prompt.value(doc).trim().to_owned();
        let data = env.data.borrow();
        let taken =
            editing.as_ref() != Some(&new_name) && data.settings.routines.contains_key(&new_name);
        let name_problem = if new_name.is_empty() {
            Some(text::NAME_MISSING.get())
        } else {
            taken.then_some(text::ROUTINE_NAME_TAKEN.get())
        };
        name.row.set_error(doc, name_problem);
        let prompt_problem =
            (new_prompt.is_empty() && !is_flow).then_some(text::ROUTINE_PROMPT_MISSING.get());
        prompt_row.set_error(doc, prompt_problem);
        for row in [schedule.time.row, schedule.hours.row, schedule.custom.row] {
            row.set_error(doc, None);
        }
        let every = schedule.read(doc);
        if let Err((row, problem)) = &every {
            row.set_error(doc, Some(problem));
        }
        let Ok((every, _)) = every else {
            return false;
        };
        if name_problem.is_some() || prompt_problem.is_some() {
            return false;
        }
        // What the dialog does not show stays as it is now.
        let held = editing
            .as_ref()
            .and_then(|name| data.settings.routines.get(name));
        let routine = Routine {
            project: Some(project.borrow().clone()).filter(|slug| !slug.is_empty()),
            every,
            member: member.borrow().clone(),
            prompt: new_prompt,
            flow: held.and_then(|r| r.flow.clone()),
            auto: held.is_some_and(|r| r.auto),
            disabled: held.is_some_and(|r| r.disabled),
            readonly: held.is_some_and(|r| r.readonly),
            heavy: held.is_some_and(|r| r.heavy),
        };
        drop(data);
        env.save_settings(doc, |settings| {
            if let Some(old) = &editing {
                settings.routines.remove(old);
            }
            settings.routines.insert(new_name, routine);
        });
        true
    });
}

/// Redraws the schedule fields from what the dialog holds now.
fn refresher(
    schedule: &Rc<Schedule>,
    env: &Env,
    project: &Rc<RefCell<String>>,
) -> Rc<dyn Fn(&mut Document)> {
    let (schedule, env, project) = (Rc::clone(schedule), env.clone(), Rc::clone(project));
    Rc::new(move |doc: &mut Document| {
        schedule.show(doc, &env.data.borrow(), &project.borrow());
    })
}
