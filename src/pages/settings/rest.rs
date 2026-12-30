//! Rest hours: the editor of the windows and what still runs, used by the
//! owner's settings and by a project with hours of its own, and the line that
//! says what they mean from now on.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use brayer::{
    icons::Icon,
    kit::{CheckboxHandle, FieldHandle, SwitchHandle},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, Unit, tz::TimeZone};
use niuma_core::{Project, RestExceptions, RestWindow, Settings, rest, schedule};

use super::{
    Latest,
    form::{self, Checks, Control, Form},
};
use crate::{
    pages::{Ctx, View},
    shell::Link,
    state::Changes,
    text,
    ui::{element, text_element},
};

/// A window that is all of its days, which the editor shows as days off.
const WHOLE_DAY: &str = "00:00";

/// `HH:MM` with two digits each, when the text is a time at all.
fn padded(time: &str) -> String {
    let time = time.trim();
    time.split_once(':')
        .filter(|(hour, minute)| hour.len() <= 2 && minute.len() == 2)
        .and_then(|(hour, minute)| Some((hour.parse::<u8>().ok()?, minute.parse::<u8>().ok()?)))
        .filter(|&(hour, minute)| hour < 24 && minute < 60)
        .map_or_else(
            || time.to_owned(),
            |(hour, minute)| format!("{hour:02}:{minute:02}"),
        )
}

/// What a form holds of rest hours.
pub type Hours = (Vec<RestWindow>, RestExceptions);

/// The editor's value as text, as a form compares it.
pub fn encode(windows: &[RestWindow], except: &RestExceptions) -> String {
    serde_json::to_string(&(windows, except)).unwrap_or_default()
}

/// The windows and exceptions of an editor's value, with padded times; the
/// first window that may not be saved is the error.
pub fn decode(value: &str) -> Result<Hours, String> {
    let (mut windows, except): Hours =
        serde_json::from_str(value).map_err(|_| text::REST_INVALID.get().to_owned())?;
    for window in &mut windows {
        rest::check(window, text::language()).map_err(|_| text::REST_INVALID.get().to_owned())?;
        window.start = padded(&window.start);
        window.end = padded(&window.end);
    }
    Ok((windows, except))
}

struct WindowRow {
    number: u32,
    node: NodeId,
    days: Checks,
    start: FieldHandle,
    end: FieldHandle,
    overnight: NodeId,
    error: NodeId,
}

struct EditorState {
    prefix: String,
    list: NodeId,
    none: NodeId,
    rows: RefCell<Vec<WindowRow>>,
    next: Cell<u32>,
    days_off: Checks,
    except: [CheckboxHandle; 3],
    changed: Changed,
}

type Changed = Box<dyn Fn(&mut Document, &RestEditor)>;

/// Windows with their weekdays, the days off and what runs all the same.
#[derive(Clone)]
pub struct RestEditor(Rc<EditorState>);

fn weekdays() -> Vec<(String, String)> {
    (1..=7)
        .map(|day| (day.to_string(), text::weekday(day).to_owned()))
        .collect()
}

impl RestEditor {
    /// Builds the editor with ids under `prefix`; `changed` runs after every
    /// edit.
    pub fn mount(
        doc: &mut Document,
        parent: NodeId,
        prefix: &str,
        changed: impl Fn(&mut Document, &Self) + 'static,
    ) -> Self {
        Self(Rc::new_cyclic(|weak: &Weak<EditorState>| {
            // Each control reports here, once the editor exists.
            let edited = |weak: Weak<EditorState>| {
                move |doc: &mut Document| {
                    if let Some(state) = weak.upgrade() {
                        Self(state).edited(doc);
                    }
                }
            };
            let root = element(doc, parent, Tag::Div, "frm-rest");
            doc.set_attr(root, "id", prefix.to_owned());
            text_element(doc, root, Tag::Span, "frm-sub", text::REST_WINDOWS.get());
            let list = element(doc, root, Tag::Div, "frm-windows");
            let none = text_element(doc, root, Tag::P, "frm-hint", text::REST_NO_WINDOWS.get());
            let add = element(doc, root, Tag::Div, "frm-bar");
            let added = weak.clone();
            form::button(
                doc,
                add,
                &format!("{prefix}-add"),
                text::REST_ADD.get(),
                move |doc| {
                    if let Some(state) = added.upgrade() {
                        let editor = Self(state);
                        editor.add(
                            doc,
                            &RestWindow {
                                days: Vec::new(),
                                start: "23:00".to_owned(),
                                end: "09:00".to_owned(),
                            },
                        );
                        editor.edited(doc);
                    }
                },
            );
            text_element(doc, root, Tag::Span, "frm-sub", text::REST_DAYS_OFF.get());
            let days_off = Checks::new(doc, root, &format!("{prefix}-off"), edited(weak.clone()));
            days_off.items(doc, weekdays());
            text_element(doc, root, Tag::Span, "frm-sub", text::REST_EXCEPT.get());
            let boxes = element(doc, root, Tag::Div, "frm-boxes");
            let except = [
                ("owner-urgent", text::REST_EXCEPT_URGENT.get()),
                ("chat", text::REST_EXCEPT_CHAT.get()),
                ("webhook-urgent", text::REST_EXCEPT_WEBHOOK.get()),
            ]
            .map(|(id, label)| {
                let handle = form::checkbox(doc, boxes, &format!("{prefix}-{id}"), label);
                form::on_check(doc, handle, edited(weak.clone()));
                handle
            });
            let typed = edited(weak.clone());
            doc.on(root, EventKind::Input, move |doc, _| typed(doc));
            EditorState {
                prefix: prefix.to_owned(),
                list,
                none,
                rows: RefCell::default(),
                next: Cell::new(0),
                days_off,
                except,
                changed: Box::new(changed),
            }
        }))
    }

    fn edited(&self, doc: &mut Document) {
        self.mark(doc);
        (self.0.changed)(doc, self);
    }

    fn add(&self, doc: &mut Document, window: &RestWindow) {
        let state = &self.0;
        let number = state.next.get();
        state.next.set(number + 1);
        let prefix = &state.prefix;
        let node = element(doc, state.list, Tag::Div, "frm-window");
        let weak = Rc::downgrade(state);
        let days = Checks::new(doc, node, &format!("{prefix}-days-{number}"), move |doc| {
            if let Some(state) = weak.upgrade() {
                Self(state).edited(doc);
            }
        });
        days.items(doc, weekdays());
        let chosen: Vec<String> = window.days.iter().map(u8::to_string).collect();
        days.set(doc, &chosen.join("\n"));
        let times = element(doc, node, Tag::Div, "frm-times");
        let start = form::text_field(
            doc,
            times,
            &format!("{prefix}-start-{number}"),
            text::REST_BEGIN.get(),
            "23:00",
        );
        start.set_value(doc, &window.start);
        text_element(doc, times, Tag::Span, "frm-to", text::REST_TO.get());
        let end = form::text_field(
            doc,
            times,
            &format!("{prefix}-end-{number}"),
            text::REST_END.get(),
            "09:00",
        );
        end.set_value(doc, &window.end);
        let overnight = text_element(doc, times, Tag::Span, "frm-tag", text::REST_OVERNIGHT.get());
        doc.set_attr(overnight, "id", format!("{prefix}-overnight-{number}"));
        let weak = Rc::downgrade(state);
        form::icon_button(
            doc,
            times,
            &format!("{prefix}-remove-{number}"),
            Icon::Trash,
            text::REST_REMOVE.get(),
            move |doc| {
                let Some(state) = weak.upgrade() else {
                    return;
                };
                let gone = {
                    let mut rows = state.rows.borrow_mut();
                    rows.iter()
                        .position(|row| row.number == number)
                        .map(|at| rows.remove(at))
                };
                if let Some(row) = gone {
                    doc.remove(row.node);
                    Self(state).edited(doc);
                }
            },
        );
        let error = element(doc, node, Tag::P, "frm-error");
        doc.set_attr(error, "id", format!("{prefix}-window-error-{number}"));
        doc.set_attr(error, "role", "alert");
        state.rows.borrow_mut().push(WindowRow {
            number,
            node,
            days,
            start,
            end,
            overnight,
            error,
        });
        self.mark(doc);
    }

    /// Says which windows end the next day, and clears the errors of those
    /// typed right since.
    fn mark(&self, doc: &mut Document) {
        let rows = self.0.rows.borrow();
        for row in rows.iter() {
            let (start, end) = (padded(&row.start.value(doc)), padded(&row.end.value(doc)));
            let window = RestWindow {
                days: Vec::new(),
                start,
                end,
            };
            let valid = rest::check(&window, text::language()).is_ok();
            form::show(doc, row.overnight, valid && window.end <= window.start);
            if valid || doc.text_content(row.error).is_empty() {
                form::say(doc, row.error, None);
            }
        }
        form::show(doc, self.0.none, rows.is_empty());
    }

    /// Shows what is wrong next to each window; true when nothing is.
    pub fn check(&self, doc: &mut Document) -> bool {
        let mut valid = true;
        for row in self.0.rows.borrow().iter() {
            let window = RestWindow {
                days: Vec::new(),
                start: row.start.value(doc).trim().to_owned(),
                end: row.end.value(doc).trim().to_owned(),
            };
            let wrong = rest::check(&window, text::language()).err();
            valid &= wrong.is_none();
            form::say(doc, row.error, wrong.as_deref());
        }
        valid
    }

    pub fn read(&self, doc: &Document) -> Hours {
        let day = |day: &String| day.parse().ok();
        let mut windows: Vec<RestWindow> = self
            .0
            .rows
            .borrow()
            .iter()
            .map(|row| RestWindow {
                days: row.days.chosen().iter().filter_map(day).collect(),
                start: row.start.value(doc).trim().to_owned(),
                end: row.end.value(doc).trim().to_owned(),
            })
            .collect();
        let off: Vec<u8> = self.0.days_off.chosen().iter().filter_map(day).collect();
        if !off.is_empty() {
            windows.push(RestWindow {
                days: off,
                start: WHOLE_DAY.to_owned(),
                end: WHOLE_DAY.to_owned(),
            });
        }
        let [owner_urgent, chat, webhook_urgent] = self.0.except.map(|handle| handle.checked(doc));
        (
            windows,
            RestExceptions {
                owner_urgent,
                chat,
                webhook_urgent,
            },
        )
    }

    fn write(&self, doc: &mut Document, (windows, except): &Hours) {
        for row in self.0.rows.borrow_mut().drain(..) {
            doc.remove(row.node);
        }
        self.0.next.set(0);
        let mut off = Vec::new();
        for window in windows {
            if !window.days.is_empty() && window.start == WHOLE_DAY && window.end == WHOLE_DAY {
                off.extend(window.days.iter().map(u8::to_string));
            } else {
                self.add(doc, window);
            }
        }
        self.0.days_off.set(doc, &off.join("\n"));
        for (handle, on) in
            self.0
                .except
                .into_iter()
                .zip([except.owner_urgent, except.chat, except.webhook_urgent])
        {
            handle.set_state(doc, on);
        }
        self.mark(doc);
    }
}

impl Control for RestEditor {
    fn value(&self, doc: &Document) -> String {
        let (windows, except) = self.read(doc);
        encode(&windows, &except)
    }

    fn set(&self, doc: &mut Document, value: &str) {
        if let Ok(hours) = serde_json::from_str::<Hours>(value) {
            self.write(doc, &hours);
        }
    }
}

/// `今天 23:00`, `明天 09:00`, `周五 09:00` or `3月5日 09:00`.
pub fn when(now: Timestamp, at: Timestamp, zone: &TimeZone) -> String {
    let today = now.to_zoned_datetime(zone.clone()).date();
    let local = at.to_zoned_datetime(zone.clone());
    let days = today
        .until((Unit::Day, local.date()))
        .map_or(0, |span| span.get_days());
    let time = format!("{:02}:{:02}", local.hour(), local.minute());
    match days {
        0 => text::day_today(&time),
        1 => text::day_tomorrow(&time),
        2 => text::day_after(&time),
        3..7 => {
            let day = local.weekday().to_monday_one_offset();
            text::day_of_week(usize::from(day.unsigned_abs()), &time)
        }
        _ => text::day_of_month(local.month(), local.day(), &time),
    }
}

/// What the hours of `project`, or the owner's, mean from `now` on:
/// `今天 23:00 开始休息，明天 09:00 恢复`.
pub fn preview(settings: &Settings, project: Option<&Project>, now: Timestamp) -> String {
    let zone = schedule::zone(&settings.owner.timezone);
    let state = rest::state(settings, project, now);
    let at = |time: Timestamp| when(now, time, &zone);
    let line = match (state.resting, state.until) {
        (true, Some(until)) => text::resting_now(&at(until)),
        (true, None) => text::REST_FOREVER.get().to_owned(),
        (false, None) => text::REST_NEVER.get().to_owned(),
        (false, Some(start)) => {
            let end = rest::state(settings, project, start).until;
            text::rest_next(&at(start), end.map(at).as_deref())
        }
    };
    if state.manual {
        text::rest_manual(&line)
    } else {
        line
    }
}

/// What a preview needs besides the editor's value.
#[derive(Clone)]
struct Preview {
    node: NodeId,
    latest: Latest,
    now: Rc<Cell<Timestamp>>,
}

impl Preview {
    fn show(&self, doc: &mut Document, editor: &RestEditor) {
        let (windows, except) = editor.read(doc);
        let words = match decode(&encode(&windows, &except)) {
            Ok((windows, except)) => {
                let mut settings = self.latest.get().clone();
                settings.rest.windows = windows;
                settings.rest.except = except;
                preview(&settings, None, self.now.get())
            }
            Err(_) => text::REST_PREVIEW_WAITS.get().to_owned(),
        };
        doc.set_text(self.node, &words);
    }
}

/// The rest hours section of the settings.
pub struct RestSection {
    preview: Preview,
    enabled: SwitchHandle,
    editor: RestEditor,
    form: Rc<RefCell<Form<Settings>>>,
}

impl RestSection {
    pub fn mount(doc: &mut Document, parent: NodeId, link: &Link, latest: Latest) -> Self {
        let card = form::group(
            doc,
            parent,
            text::SECTION_REST.get(),
            text::SECTION_REST_HINT.get(),
        );
        let node = text_element(doc, card, Tag::P, "frm-preview", "");
        doc.set_attr(node, "id", "rest-preview");
        doc.set_attr(node, "role", "status");
        let preview = Preview {
            node,
            latest: latest.clone(),
            now: Rc::new(Cell::new(Timestamp::UNIX_EPOCH)),
        };
        let enabled = {
            let (latest, link) = (latest.clone(), link.clone());
            form::switch(
                doc,
                card,
                "rest-enabled",
                text::REST_ENABLED.get(),
                "",
                move |doc, on| latest.save(doc, &link, |s| s.rest.enabled = on),
            )
        };

        let mut fields = Form::<Settings>::default();
        let editor = fields.custom(
            doc,
            card,
            ("rest-hours", "", ""),
            |doc, control| {
                let preview = preview.clone();
                RestEditor::mount(doc, control, "rest", move |doc, editor| {
                    preview.show(doc, editor);
                })
            },
            |settings| encode(&settings.rest.windows, &settings.rest.except),
            |settings, value| {
                (settings.rest.windows, settings.rest.except) = decode(value)?;
                Ok(())
            },
        );
        let save = fields.footer(doc, card, "rest-save", text::SAVE.get());
        let form = Rc::new(RefCell::new(fields));
        {
            let (form, editor, link) = (Rc::clone(&form), editor.clone(), link.clone());
            doc.on(save, EventKind::Click, move |doc, _| {
                if !editor.check(doc) {
                    form.borrow_mut()
                        .status(doc, Some(text::FORM_INVALID.get()));
                    return;
                }
                latest.submit(doc, &link, &form);
            });
        }

        let after = form::group(doc, parent, text::REST_HAPPENS.get(), "");
        for line in [
            text::REST_RUNNING.get(),
            text::REST_QUEUED.get(),
            text::REST_DIGEST.get(),
        ] {
            form::note(doc, after, line);
        }
        Self {
            preview,
            enabled,
            editor,
            form,
        }
    }
}

impl View for RestSection {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        self.preview.now.set(ctx.now);
        if changes.any(Changes::SETTINGS) {
            let settings = self.preview.latest.get().clone();
            self.enabled.set_checked(doc, settings.rest.enabled);
            let mut form = self.form.borrow_mut();
            form.merge(doc, &settings);
            form.confirm_saved(doc);
        }
        self.preview.show(doc, &self.editor);
    }
}
