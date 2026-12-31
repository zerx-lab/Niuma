//! The reports page: the files under `reports/` by date and project, and the
//! chosen one rendered beside the list, below it on a narrow window.

use std::{cell::RefCell, cmp::Reverse, rc::Rc};

use brayer::{
    icons::Icon,
    kit::{Empty, FieldAction, PlaceholderShape, SearchField},
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use niuma_core::Settings;

use super::{
    Ctx, REPORTS, View,
    automation::{copy_button, set_copy, task_link},
};
use crate::{
    markdown::Markdown,
    panels::{self, Panel},
    shell::{Intent, Link, set_about},
    state::{Changes, Command, FileInfo},
    text,
    ui::{self, Keyed, Shown, StateView, element, page_header, text_element},
};

/// The folder of the reports that belong to no project.
const GENERAL: &str = "general";

/// One file under `reports/<project or general>/`.
struct Report {
    path: String,
    stem: String,
    project: Option<String>,
    /// The date its name starts with, else the day it last changed.
    date: Date,
    updated: Timestamp,
}

impl Report {
    fn of(file: &FileInfo, zone: &TimeZone) -> Option<Self> {
        let name = file.path.strip_prefix(REPORTS)?.strip_suffix(".md")?;
        let (project, stem) = match name.split_once('/') {
            Some((folder, stem)) => ((folder != GENERAL).then_some(folder), stem),
            None => (None, name),
        };
        let date = stem
            .get(..10)
            .and_then(|head| head.parse::<Date>().ok())
            .unwrap_or_else(|| file.updated.to_zoned_datetime(zone.clone()).date());
        Some(Self {
            path: file.path.clone(),
            stem: stem.to_owned(),
            project: project.map(str::to_owned),
            date,
            updated: file.updated,
        })
    }
}

/// A project as the list shows it.
struct Named {
    slug: String,
    name: String,
    color: u8,
}

/// A report's project: its name and color.
fn project_of<'a>(projects: &'a [Named], slug: Option<&'a str>) -> (&'a str, Option<u8>) {
    let Some(slug) = slug else {
        return (text::UNGROUPED.get(), None);
    };
    projects
        .iter()
        .find(|p| p.slug == slug)
        .map_or((slug, None), |p| (p.name.as_str(), Some(p.color)))
}

fn date_words(date: Date, today: Date) -> String {
    if date == today {
        text::REPORT_TODAY.get().to_owned()
    } else if today.yesterday().is_ok_and(|yesterday| date == yesterday) {
        text::REPORT_YESTERDAY.get().to_owned()
    } else if date.year() == today.year() {
        text::report_date(date.month(), date.day())
    } else {
        text::report_year_date(date.year(), date.month(), date.day())
    }
}

/// The task ids named in `text`.
fn task_ids(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("T-").filter_map(move |(at, prefix)| {
        let inside_a_word = text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        let digits = text[at + prefix.len()..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        (!inside_a_word && digits >= 4).then(|| &text[at..at + prefix.len() + digits])
    })
}

/// The task a report came from, when that is plain: the one its name gives,
/// else the only one its text names.
fn origin<'a>(stem: &'a str, content: &'a str) -> Option<&'a str> {
    if let Some(id) = task_ids(stem).next() {
        return Some(id);
    }
    let mut ids = task_ids(content);
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

/// What the empty page says: which routines write reports, if any do.
fn writers(settings: &Settings) -> String {
    let names: Vec<&str> = settings
        .routines
        .iter()
        .filter(|(name, routine)| {
            !routine.disabled
                && (routine.prompt.contains("报告")
                    || routine.prompt.to_lowercase().contains("report")
                    || name.contains("report"))
        })
        .map(|(name, _)| name.as_str())
        .collect();
    if names.is_empty() {
        text::REPORT_NONE_HINT.get().to_owned()
    } else {
        text::report_writers(&names)
    }
}

/// The list, the reader and what they show, shared with their handlers.
struct Inner {
    link: Link,
    list: NodeId,
    none: NodeId,
    rows: Keyed<Option<Row>>,
    reports: Vec<Report>,
    projects: Vec<Named>,
    /// The search, in lowercase.
    query: String,
    today: Date,
    selected: Option<String>,
    /// The `updated` of the chosen file when it was last asked for.
    asked: Option<Timestamp>,
    reader: Reader,
}

/// The nodes of a report in the list; a date's heading has none.
struct Row {
    dot: NodeId,
    project: NodeId,
}

struct Reader {
    node: NodeId,
    title: NodeId,
    about: NodeId,
    open: NodeId,
    copy: NodeId,
    loading: NodeId,
    markdown: Markdown,
}

enum Item<'a> {
    Day(String, Date),
    Report(&'a Report),
}

impl Item<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Day(key, _) => key,
            Self::Report(report) => &report.path,
        }
    }
}

/// Marks the chosen row.
fn mark(doc: &mut Document, row: NodeId, on: bool) {
    doc.toggle_class(row, "on", on);
    doc.set_attr(row, "aria-current", if on { "true" } else { "false" });
}

impl Inner {
    /// Draws the reports the search leaves, under their dates.
    fn render_list(&mut self, doc: &mut Document, this: &Rc<RefCell<Self>>) {
        let (query, projects) = (self.query.as_str(), self.projects.as_slice());
        let mut items = Vec::new();
        let mut day = None;
        for report in &self.reports {
            let (project, _) = project_of(projects, report.project.as_deref());
            if !(query.is_empty()
                || report.path.to_lowercase().contains(query)
                || project.to_lowercase().contains(query))
            {
                continue;
            }
            if day != Some(report.date) {
                day = Some(report.date);
                items.push(Item::Day(format!("day-{}", report.date), report.date));
            }
            items.push(Item::Report(report));
        }
        doc.set_attr(self.none, "hidden", !items.is_empty());
        let (today, selected) = (self.today, self.selected.as_deref());
        self.rows.sync(
            doc,
            self.list,
            &items,
            Item::key,
            |doc, item| match item {
                Item::Day(..) => {
                    let node = doc.create(Tag::H3);
                    doc.add_class(node, "report-day");
                    (node, None)
                }
                Item::Report(report) => {
                    let (node, row) = build_row(doc, this, &report.path, &report.stem);
                    (node, Some(row))
                }
            },
            |doc, node, row, item| match (item, row) {
                (Item::Day(_, date), _) => doc.set_text(node, &date_words(*date, today)),
                (Item::Report(report), Some(row)) => {
                    let (name, color) = project_of(projects, report.project.as_deref());
                    ui::set_project_color(doc, row.dot, color);
                    doc.set_text(row.project, name);
                    mark(doc, node, selected == Some(report.path.as_str()));
                }
                (Item::Report(_), None) => {}
            },
        );
    }

    /// Turns the reader to `path`; what it says arrives with the file.
    fn select(&mut self, doc: &mut Document, path: &str) {
        let Some(report) = self.reports.iter().find(|r| r.path == path) else {
            return;
        };
        self.selected = Some(path.to_owned());
        self.asked = Some(report.updated);
        for row in doc.children(self.list).to_vec() {
            let held = doc.attr(row, "data-path").and_then(|p| p.text());
            if let Some(on) = held.map(|held| held == path) {
                mark(doc, row, on);
            }
        }
        let (project, _) = project_of(&self.projects, report.project.as_deref());
        let about = format!("{project} · {}", date_words(report.date, self.today));
        let reader = &mut self.reader;
        doc.set_text(reader.title, &report.stem);
        doc.set_text(reader.about, &about);
        for node in [reader.open, reader.copy] {
            doc.set_attr(node, "hidden", true);
        }
        doc.set_attr(reader.loading, "hidden", false);
        set_about(doc, reader.node, None, report.project.as_deref());
        reader.markdown.set(doc, "");
        doc.set_scroll(reader.node, 0.0, 0.0);
    }

    fn show_content(&mut self, doc: &mut Document, content: &str) {
        let Some(path) = &self.selected else { return };
        let Some(report) = self.reports.iter().find(|r| &r.path == path) else {
            return;
        };
        let reader = &mut self.reader;
        doc.set_attr(reader.loading, "hidden", true);
        reader.markdown.set(doc, content);
        set_copy(doc, reader.copy, content);
        doc.set_attr(reader.copy, "hidden", false);
        let task = origin(&report.stem, content);
        set_about(doc, reader.node, task, report.project.as_deref());
        doc.set_attr(reader.open, "hidden", task.is_none());
        if let Some(id) = task {
            doc.set_attr(reader.open, "data-task", id.to_owned());
            doc.set_text(reader.open, &text::report_open_task(id));
        }
    }
}

fn build_row(
    doc: &mut Document,
    this: &Rc<RefCell<Inner>>,
    path: &str,
    stem: &str,
) -> (NodeId, Row) {
    let node = doc.create(Tag::Button);
    doc.add_class(node, "report-row");
    doc.set_attr(node, "id", format!("report-{path}"));
    doc.set_attr(node, "data-path", path.to_owned());
    text_element(doc, node, Tag::Span, "report-name", stem);
    let tag = element(doc, node, Tag::Span, "auto-tag");
    let dot = ui::project_dot(doc, tag, None);
    let project = element(doc, tag, Tag::Span, "auto-tag-name");
    let (this, path) = (Rc::clone(this), path.to_owned());
    doc.on(node, EventKind::Click, move |doc, _| {
        let link = {
            let mut inner = this.borrow_mut();
            inner.select(doc, &path);
            inner.link.clone()
        };
        let command = Command::ReadFile { path: path.clone() };
        link.send(doc, Intent::Ask(Box::new(command)));
    });
    (node, Row { dot, project })
}

pub struct Reports {
    meta: NodeId,
    state_box: NodeId,
    state: StateView,
    root: NodeId,
    inner: Rc<RefCell<Inner>>,
    started: bool,
}

impl Reports {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link) -> Self {
        let header = page_header(doc, bar, text::REPORTS.get());
        let state_box = element(doc, view, Tag::Div, "auto-state");
        let state = StateView::mount(doc, state_box);
        let root = element(doc, view, Tag::Div, "reports");

        let side = element(doc, root, Tag::Div, "report-side");
        let search = doc.mount_component::<SearchField>(
            side,
            SearchField::<()>::default()
                .label(text::REPORT_SEARCH.get())
                .placeholder(text::REPORT_SEARCH.get())
                .sm(true),
        );
        let field = doc
            .component_state::<SearchField>(search)
            .expect("the field was just mounted")
            .field();
        doc.patch_attr(field.input, "id", "report-search");
        let list = element(doc, side, Tag::Div, "report-list");
        doc.set_attr(list, "id", "report-list");
        let none = text_element(doc, side, Tag::P, "auto-empty", text::REPORT_NO_MATCH.get());
        doc.set_attr(none, "id", "report-none");
        doc.set_attr(none, "hidden", true);
        panels::mount_grip(doc, side, link, Panel::Reports);

        let node = element(doc, root, Tag::Div, "report-main");
        doc.set_attr(node, "id", "report-reader");
        let head = element(doc, node, Tag::Div, "report-head");
        let names = element(doc, head, Tag::Div, "report-names");
        let title = element(doc, names, Tag::H2, "report-title");
        doc.set_attr(title, "id", "report-title");
        let about = element(doc, names, Tag::Span, "report-about");
        let open = task_link(doc, head, link);
        doc.set_attr(open, "id", "report-task");
        let copy = copy_button(doc, head, text::REPORT_COPY.get());
        doc.patch_attr(copy, "id", "report-copy");
        let loading = element(doc, node, Tag::Div, "report-loading");
        Empty::placeholder(doc, loading, PlaceholderShape::Rows(4), 7);
        let body = element(doc, node, Tag::Div, "report-body");
        doc.set_attr(body, "id", "report-body");
        let markdown = Markdown::mount(doc, body);

        let inner = Rc::new(RefCell::new(Inner {
            link: link.clone(),
            list,
            none,
            rows: Keyed::default(),
            reports: Vec::new(),
            projects: Vec::new(),
            query: String::new(),
            today: Date::default(),
            selected: None,
            asked: None,
            reader: Reader {
                node,
                title,
                about,
                open,
                copy,
                loading,
                markdown,
            },
        }));
        let held = Rc::clone(&inner);
        doc.on_action::<FieldAction>(search, move |doc, action| {
            let query = match action {
                FieldAction::Input(query) => query.trim().to_lowercase(),
                FieldAction::Escape => String::new(),
                FieldAction::Submit(_) => return true,
            };
            let mut inner = held.borrow_mut();
            inner.query = query;
            inner.render_list(doc, &held);
            true
        });

        Self {
            meta: header.meta,
            state_box,
            state,
            root,
            inner,
            started: false,
        }
    }

    fn show(&mut self, doc: &mut Document, shown: Option<Shown>) {
        doc.set_attr(self.state_box, "hidden", shown.is_none());
        doc.set_attr(self.root, "hidden", shown.is_some());
        if let Some(shown) = shown {
            self.state.show(doc, shown);
        }
    }
}

impl View for Reports {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, changes: Changes) {
        let first = !std::mem::replace(&mut self.started, true);
        let listed = first
            || changes.any(Changes::FILES | Changes::PROJECTS | Changes::SETTINGS | Changes::CLOCK);
        if !listed {
            return;
        }
        let store = ctx.store;
        let Some(files) = store.files.get(REPORTS) else {
            self.show(doc, Some(Shown::Loading));
            return;
        };
        let zone = store.time_zone();
        let held = Rc::clone(&self.inner);
        let mut inner = held.borrow_mut();
        inner.reports = files.iter().filter_map(|f| Report::of(f, &zone)).collect();
        inner.reports.sort_by(|a, b| {
            (Reverse(a.date), Reverse(a.updated), &a.path).cmp(&(
                Reverse(b.date),
                Reverse(b.updated),
                &b.path,
            ))
        });
        let count = inner.reports.len();
        let meta = if count == 0 {
            String::new()
        } else {
            text::report_count(count)
        };
        doc.set_text(self.meta, &meta);
        if count == 0 {
            drop(inner);
            let shown = Shown::Message {
                icon: Icon::Doc,
                title: text::REPORT_NONE.get().to_owned(),
                body: writers(&store.settings),
            };
            self.show(doc, Some(shown));
            return;
        }
        self.show(doc, None);
        inner.projects = store
            .projects
            .iter()
            .map(|p| Named {
                slug: p.slug.clone(),
                name: p.name.clone(),
                color: p.color,
            })
            .collect();
        inner.today = ctx.now.to_zoned_datetime(zone).date();
        inner.render_list(doc, &held);

        // The newest report opens by itself, and the open one is read again
        // when it changes.
        let chosen = inner
            .selected
            .as_ref()
            .and_then(|path| inner.reports.iter().find(|r| &r.path == path));
        let read = match chosen.map(|r| (r.path.clone(), r.updated)) {
            None => {
                let path = inner.reports[0].path.clone();
                inner.select(doc, &path);
                Some(path)
            }
            Some((path, updated)) if inner.asked != Some(updated) => {
                inner.asked = Some(updated);
                Some(path)
            }
            Some(_) => None,
        };
        if (first || read.is_some() || changes.any(Changes::FILES))
            && let Some(content) = inner
                .selected
                .as_ref()
                .and_then(|path| store.documents.get(path))
        {
            inner.show_content(doc, content);
        }
        let link = inner.link.clone();
        drop(inner);
        if let Some(path) = read {
            let command = Command::ReadFile { path };
            link.send(doc, Intent::Ask(Box::new(command)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use brayer::{
        harness::{Session, Viewport},
        prelude::*,
    };

    use crate::Niuma;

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

    fn hidden(session: &mut Session<Niuma>, id: &str) -> bool {
        let doc = session.app().ui();
        let node = doc.get_element_by_id(id).expect(id);
        doc.attr(node, "hidden").is_some()
    }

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
        session
    }

    #[test]
    fn dragging_the_edge_of_the_list_resizes_it_and_never_closes_it() {
        let mut session = open();
        run(&mut session, &["click \"#nav-reports\"", "wait 300"]);
        // The box of the list with its edge, and the middle of the grip.
        let measure = |session: &mut Session<Niuma>| {
            let doc = session.app().ui();
            let grip = doc.get_element_by_id("reports-grip").expect("a grip");
            let side = doc.parent(grip).expect("the list");
            let at = doc.rect(grip).raw().center();
            (doc.rect(side).raw().w, at.x, at.y)
        };
        let drag = |session: &mut Session<Niuma>, by: f32| {
            let (_, x, y) = measure(session);
            let to = x + by;
            for command in [
                format!("move {x} {y}"),
                "down".to_owned(),
                format!("move {to} {y}"),
                "up".to_owned(),
                "wait 300".to_owned(),
            ] {
                run(session, &[&command]);
            }
        };
        let (before, ..) = measure(&mut session);
        drag(&mut session, 100.0);
        let (wider, ..) = measure(&mut session);
        assert!((wider - before - 100.0).abs() < 1.0, "{before} -> {wider}");
        drag(&mut session, -600.0);
        let (least, ..) = measure(&mut session);
        assert!(least > 100.0 && least < before, "{least}");
        run(&mut session, &["dblclick \"#reports-grip\"", "wait 300"]);
        assert_eq!(measure(&mut session).0, before);
    }

    #[test]
    fn opening_a_report_renders_it_and_leads_to_its_task() {
        let mut session = open();
        run(
            &mut session,
            &[
                "click \"#nav-reports\"",
                "wait 300",
                "click \"[id='report-reports/general/2026-12-29.md']\"",
                "wait 300",
            ],
        );
        assert_eq!(text(&mut session, "report-title"), "2026-12-29");
        assert!(text(&mut session, "report-body").contains("完成 3 个任务"));
        // It names several tasks, so none of them is the one it came from.
        assert!(hidden(&mut session, "report-task"));

        run(
            &mut session,
            &[
                "click \"[id='report-reports/shop/payment.md']\"",
                "wait 300",
            ],
        );
        assert!(text(&mut session, "report-body").contains("超时没有重试"));
        assert_eq!(text(&mut session, "report-task"), "打开任务 T-0021");
        run(&mut session, &["click \"#report-task\"", "wait 300"]);
        assert_eq!(text(&mut session, "page-title"), "结算页优惠券叠加算错");
    }
}
