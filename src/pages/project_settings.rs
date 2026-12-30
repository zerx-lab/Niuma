//! One project's settings: what it is, its code, who works on it, what its
//! repositories start, its own rest hours, archive and delete. The form saves
//! as a whole, a switch at once; both start from the project last heard.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use brayer::{
    icons::Icon,
    kit::SwitchHandle,
    ui::{Document, EventKind, NodeId, Tag},
};
use jiff::Timestamp;
use niuma_core::{Project, PublicPolicy, RestSettings, Settings, WebhookPolicy};

use super::{
    Ctx, View,
    settings::{
        form::{self, Checks, Dropdown, Form, Order, Radios},
        rest::{RestEditor, decode, encode, preview},
    },
};
use crate::{
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Header, Shown, StateView, element, page_header, set_project_color, text_element},
};

const COLORS: [&str; 6] = ["0", "1", "2", "3", "4", "5"];

/// The events a repository may start work with: id, words, and the setting.
type Event = (
    &'static str,
    text::Text,
    fn(&WebhookPolicy) -> bool,
    fn(&mut WebhookPolicy, bool),
);

const EVENTS: [Event; 4] = [
    (
        "issues",
        text::EVENT_ISSUES,
        |w| w.issues,
        |w, on| w.issues = on,
    ),
    (
        "reviews",
        text::EVENT_REVIEWS,
        |w| w.reviews,
        |w, on| w.reviews = on,
    ),
    (
        "follow-ups",
        text::EVENT_FOLLOW_UPS,
        |w| w.follow_ups,
        |w, on| w.follow_ups = on,
    ),
    ("ci", text::EVENT_CI, |w| w.ci, |w, on| w.ci = on),
];

/// What the page last heard, with what was changed from here since.
#[derive(Default)]
struct Held {
    project: Option<Project>,
    /// The other projects' names and repositories.
    others: Vec<(String, Vec<String>)>,
    settings: Settings,
    now: Timestamp,
}

struct State {
    slug: String,
    link: Link,
    held: RefCell<Held>,
    deleting: Cell<bool>,
}

impl State {
    fn project(&self) -> Option<Project> {
        self.held.borrow().project.clone()
    }

    fn send(&self, doc: &mut Document, command: Command) {
        self.link.send(doc, Intent::Ask(Box::new(command)));
    }

    /// Saves the project with `change` made.
    fn change(&self, doc: &mut Document, change: impl FnOnce(&mut Project)) {
        let Some(mut next) = self.project() else {
            return;
        };
        change(&mut next);
        self.held.borrow_mut().project = Some(next.clone());
        self.send(doc, Command::SaveProject(Box::new(next)));
    }

    /// Saves the fields of `form`, when they are right.
    fn submit(&self, doc: &mut Document, form: &RefCell<Form<Project>>) {
        let Some(base) = self.project() else {
            return;
        };
        let next = form.borrow_mut().submit(doc, &base);
        if let Some(next) = next {
            self.change(doc, |project| *project = next);
        }
    }
}

/// `owner/name`, as GitHub and Forgejo write a repository.
fn is_repository(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        !owner.is_empty()
            && !name.is_empty()
            && !name.contains('/')
            && !repo.contains(char::is_whitespace)
    })
}

/// The nodes and controls of the page that data writes into.
struct Parts {
    header: Header,
    loading: NodeId,
    status: StateView,
    body: NodeId,
    form: Rc<RefCell<Form<Project>>>,
    member: Dropdown,
    runtimes: Order,
    hosts: NodeId,
    webhooks: SwitchHandle,
    events: NodeId,
    own_rest: SwitchHandle,
    rest: NodeId,
    rest_preview: NodeId,
    rest_editor: RestEditor,
    rest_form: Rc<RefCell<Form<Project>>>,
    archived: SwitchHandle,
    delete: NodeId,
    busy: NodeId,
}

pub struct ProjectSettings {
    state: Rc<State>,
    parts: Parts,
    painted: bool,
}

/// Says what the hours in `editor` would mean for the project.
fn show_preview(doc: &mut Document, state: &State, editor: &RestEditor, node: NodeId) {
    let (windows, except) = editor.read(doc);
    let held = state.held.borrow();
    let Some(mut project) = held.project.clone() else {
        return;
    };
    let words = match decode(&encode(&windows, &except)) {
        Ok((windows, except)) => {
            project.rest = Some(RestSettings {
                windows,
                except,
                ..project.rest.unwrap_or_default()
            });
            preview(&held.settings, Some(&project), held.now)
        }
        Err(_) => text::REST_PREVIEW_WAITS.get().to_owned(),
    };
    doc.set_text(node, &words);
}

/// The form of the project and the nodes around it that data writes into.
struct Mounted {
    fields: Form<Project>,
    member: Dropdown,
    runtimes: Order,
    hosts: NodeId,
    webhooks: SwitchHandle,
    events: NodeId,
    footer: NodeId,
}

/// The fields of the project, saved by one button. The webhooks switch saves
/// at once, through `webhooks`.
fn mount_form(
    doc: &mut Document,
    parent: NodeId,
    state: &Rc<State>,
    webhooks: impl Fn(&mut Document, bool) + 'static,
) -> Mounted {
    let mut fields = Form::<Project>::default();

    let basics = form::group(doc, parent, text::PROJECT_BASICS.get(), "");
    fields.text(
        doc,
        basics,
        ("project-name", text::NAME.get(), ""),
        "",
        |p| p.name.clone(),
        |p, value| {
            let value = value.trim();
            if value.is_empty() {
                return Err(text::NAME_MISSING.get().to_owned());
            }
            value.clone_into(&mut p.name);
            Ok(())
        },
    );
    fields.area(
        doc,
        basics,
        (
            "project-goal",
            text::PROJECT_GOAL.get(),
            text::PROJECT_GOAL_HINT.get(),
        ),
        "",
        |p| p.goal.clone(),
        |p, value| {
            value.trim().clone_into(&mut p.goal);
            Ok(())
        },
    );
    fields.custom(
        doc,
        basics,
        ("project-color", text::PROJECT_COLOR.get(), ""),
        |doc, slot| {
            Radios::new(
                doc,
                slot,
                "project-color",
                "frm-swatches",
                &COLORS,
                |doc, button, at| {
                    doc.set_attr(button, "aria-label", text::color_of(at + 1));
                    let dot = element(doc, button, Tag::Span, "pdot");
                    set_project_color(doc, dot, u8::try_from(at).ok());
                },
            )
        },
        |p| p.color.to_string(),
        |p, value| {
            p.color = value.parse().map_err(|_| text::PICK_ONE.get().to_owned())?;
            Ok(())
        },
    );

    let code = form::group(doc, parent, text::PROJECT_CODE.get(), "");
    let weak: Weak<State> = Rc::downgrade(state);
    fields.area(
        doc,
        code,
        ("project-repos", text::REPOS.get(), text::REPOS_HINT.get()),
        "owner/name",
        |p| p.repos.join("\n"),
        move |p, value| {
            let repos: Vec<String> = form::lines(value)
                .iter()
                .map(|repo| repo.to_lowercase())
                .collect();
            for repo in &repos {
                if !is_repository(repo) {
                    return Err(text::repository_invalid(repo));
                }
                if let Some(state) = weak.upgrade()
                    && let Some((other, _)) = state
                        .held
                        .borrow()
                        .others
                        .iter()
                        .find(|(_, held)| held.contains(repo))
                {
                    return Err(text::repository_taken(repo, other));
                }
            }
            p.repos = repos;
            Ok(())
        },
    );
    fields.area(
        doc,
        code,
        (
            "project-checks",
            text::CHECKS.get(),
            text::CHECKS_HINT.get(),
        ),
        "cargo test",
        |p| p.checks.join("\n"),
        |p, value| {
            p.checks = form::lines(value);
            Ok(())
        },
    );
    fields.area(
        doc,
        code,
        (
            "project-folders",
            text::FOLDERS.get(),
            text::FOLDERS_HINT.get(),
        ),
        "mac-studio=~/code/app",
        |p| form::join_pairs(&p.folders),
        |p, value| {
            p.folders = form::pairs(value)?;
            Ok(())
        },
    );
    let hosts = form::note(doc, code, "");

    let work = form::group(doc, parent, text::PROJECT_WORK.get(), "");
    let member = fields.select(
        doc,
        work,
        (
            "project-member",
            text::PROJECT_MEMBER.get(),
            text::PROJECT_MEMBER_HINT.get(),
        ),
        |p| p.member.clone().unwrap_or_default(),
        |p, value| {
            p.member = (!value.is_empty()).then(|| value.to_owned());
            Ok(())
        },
    );
    let runtimes = fields.custom(
        doc,
        work,
        (
            "project-runtimes",
            "Runtime",
            text::PROJECT_RUNTIMES_HINT.get(),
        ),
        |doc, slot| {
            Order::new(
                doc,
                slot,
                "project-runtime-order",
                text::ORDER_FOLLOWS.get(),
                |_, _| {},
            )
        },
        |p| p.runtimes.join("\n"),
        |p, value| {
            p.runtimes = form::lines(value);
            Ok(())
        },
    );
    fields.text(
        doc,
        work,
        (
            "project-parallel",
            text::PROJECT_PARALLEL.get(),
            text::PROJECT_PARALLEL_HINT.get(),
        ),
        text::NO_LIMIT.get(),
        |p| form::number_text(p.max_parallel),
        |p, value| {
            p.max_parallel = form::optional_whole(value, 1)?;
            Ok(())
        },
    );

    let hooks = form::group(doc, parent, "Webhook", text::PROJECT_WEBHOOK_HINT.get());
    let switch = form::switch(
        doc,
        hooks,
        "project-webhooks",
        text::PROJECT_WEBHOOK.get(),
        "",
        webhooks,
    );
    let events = element(doc, hooks, Tag::Div, "frm-nested");
    fields.custom(
        doc,
        events,
        ("project-events", text::PROJECT_EVENTS.get(), ""),
        |doc, slot| {
            let checks = Checks::new(doc, slot, "project-event", |_| {});
            let items = EVENTS
                .iter()
                .map(|&(id, label, ..)| (id.to_owned(), label.get().to_owned()))
                .collect();
            checks.items(doc, items);
            checks
        },
        |p| {
            form::join_lines(
                &EVENTS
                    .iter()
                    .filter(|(_, _, on, _)| on(&p.webhooks))
                    .map(|&(id, ..)| id.to_owned())
                    .collect::<Vec<_>>(),
            )
        },
        |p, value| {
            for (id, _, _, set) in EVENTS {
                set(&mut p.webhooks, value.lines().any(|line| line == id));
            }
            Ok(())
        },
    );
    fields.area(
        doc,
        events,
        (
            "project-labels",
            text::LABELS.get(),
            text::LABELS_HINT.get(),
        ),
        "",
        |p| p.webhooks.labels.join("\n"),
        |p, value| {
            p.webhooks.labels = form::lines(value);
            Ok(())
        },
    );
    fields.segmented(
        doc,
        events,
        (
            "project-public",
            text::PUBLIC.get(),
            text::PUBLIC_HINT.get(),
        ),
        &[
            ("ignore", text::PUBLIC_IGNORE.get()),
            ("propose", text::PUBLIC_PROPOSE.get()),
            ("run", text::PUBLIC_RUN.get()),
        ],
        |p| {
            match p.webhooks.public {
                PublicPolicy::Ignore => "ignore",
                PublicPolicy::Propose => "propose",
                PublicPolicy::Run => "run",
            }
            .to_owned()
        },
        |p, value| {
            p.webhooks.public = match value {
                "ignore" => PublicPolicy::Ignore,
                "run" => PublicPolicy::Run,
                _ => PublicPolicy::Propose,
            };
            Ok(())
        },
    );
    Mounted {
        fields,
        member,
        runtimes,
        hosts,
        webhooks: switch,
        events,
        footer: element(doc, parent, Tag::Div, "frm-save"),
    }
}

impl ProjectSettings {
    pub fn mount(doc: &mut Document, bar: NodeId, view: NodeId, link: &Link, slug: &str) -> Self {
        let header = page_header(doc, bar, text::PROJECT_SETTINGS.get());
        let root = element(doc, view, Tag::Div, "settings");
        let loading = element(doc, root, Tag::Div, "frm-loading");
        let status = StateView::mount(doc, loading);
        let body = element(doc, root, Tag::Div, "frm-page");
        doc.set_attr(body, "hidden", true);
        let state = Rc::new(State {
            slug: slug.to_owned(),
            link: link.clone(),
            held: RefCell::default(),
            deleting: Cell::new(false),
        });

        let weak = Rc::downgrade(&state);
        let Mounted {
            mut fields,
            member,
            runtimes,
            hosts,
            webhooks,
            events,
            footer,
        } = mount_form(doc, body, &state, move |doc, on| {
            if let Some(state) = weak.upgrade() {
                state.change(doc, |p| p.webhooks.enabled = on);
            }
        });
        let save = fields.footer(doc, footer, "project-save", text::SAVE.get());
        let form = Rc::new(RefCell::new(fields));
        {
            let (weak, form) = (Rc::downgrade(&state), Rc::clone(&form));
            doc.on(save, EventKind::Click, move |doc, _| {
                if let Some(state) = weak.upgrade() {
                    state.submit(doc, &form);
                }
            });
        }

        let card = form::group(doc, body, text::SECTION_REST.get(), "");
        let weak = Rc::downgrade(&state);
        let own_rest = form::switch(
            doc,
            card,
            "project-rest",
            text::PROJECT_OWN_REST.get(),
            text::PROJECT_OWN_REST_HINT.get(),
            move |doc, on| {
                if let Some(state) = weak.upgrade() {
                    let own = on.then(|| RestSettings {
                        enabled: true,
                        manual: None,
                        ..state.held.borrow().settings.rest.clone()
                    });
                    state.change(doc, |p| p.rest = own);
                }
            },
        );
        let rest = element(doc, card, Tag::Div, "frm-nested");
        let rest_preview = text_element(doc, rest, Tag::P, "frm-preview", "");
        doc.set_attr(rest_preview, "id", "project-rest-preview");
        doc.set_attr(rest_preview, "role", "status");
        let mut hours = Form::<Project>::default();
        let weak = Rc::downgrade(&state);
        let rest_editor = hours.custom(
            doc,
            rest,
            ("project-hours", "", ""),
            |doc, slot| {
                RestEditor::mount(doc, slot, "project-rest", move |doc, editor| {
                    if let Some(state) = weak.upgrade() {
                        show_preview(doc, &state, editor, rest_preview);
                    }
                })
            },
            |p| {
                let rest = p.rest.clone().unwrap_or_default();
                encode(&rest.windows, &rest.except)
            },
            |p, value| {
                let (windows, except) = decode(value)?;
                p.rest = Some(RestSettings {
                    windows,
                    except,
                    ..p.rest.take().unwrap_or_default()
                });
                Ok(())
            },
        );
        let save = hours.footer(doc, rest, "project-rest-save", text::SAVE.get());
        let rest_form = Rc::new(RefCell::new(hours));
        {
            let (weak, form, editor) = (
                Rc::downgrade(&state),
                Rc::clone(&rest_form),
                rest_editor.clone(),
            );
            doc.on(save, EventKind::Click, move |doc, _| {
                if !editor.check(doc) {
                    form.borrow_mut()
                        .status(doc, Some(text::FORM_INVALID.get()));
                    return;
                }
                if let Some(state) = weak.upgrade() {
                    state.submit(doc, &form);
                }
            });
        }

        let end = form::group(doc, body, text::PROJECT_END.get(), "");
        let weak = Rc::downgrade(&state);
        let archived = form::switch(
            doc,
            end,
            "project-archived",
            text::PROJECT_ARCHIVED.get(),
            text::PROJECT_ARCHIVED_HINT.get(),
            move |doc, on| {
                if let Some(state) = weak.upgrade() {
                    state.change(doc, |p| p.archived = on);
                }
            },
        );
        let delete = element(doc, end, Tag::Div, "frm-bar");
        let weak = Rc::downgrade(&state);
        form::button(
            doc,
            delete,
            "project-delete",
            text::DELETE_PROJECT.get(),
            move |doc| {
                let Some(state) = weak.upgrade() else {
                    return;
                };
                let Some(project) = state.project() else {
                    return;
                };
                let weak = weak.clone();
                form::confirm(
                    doc,
                    &text::delete_title(&project.name),
                    &text::project_delete_body(&project.name),
                    text::DELETE_PROJECT.get(),
                    move |doc| {
                        if let Some(state) = weak.upgrade() {
                            state.deleting.set(true);
                            let slug = state.slug.clone();
                            state.send(doc, Command::DeleteProject { slug });
                        }
                    },
                );
            },
        );
        let busy = form::note(doc, end, "");
        doc.set_attr(busy, "id", "project-busy");

        Self {
            state,
            painted: false,
            parts: Parts {
                header,
                loading,
                status,
                body,
                form,
                member,
                runtimes,
                hosts,
                webhooks,
                events,
                own_rest,
                rest,
                rest_preview,
                rest_editor,
                rest_form,
                archived,
                delete,
                busy,
            },
        }
    }
}

impl View for ProjectSettings {
    fn update(&mut self, doc: &mut Document, ctx: &Ctx, mut changes: Changes) {
        let parts = &mut self.parts;
        if !ctx.store.loaded(Changes::PROJECTS) {
            parts.status.show(doc, Shown::Loading);
            return;
        }
        let Some(project) = ctx.store.project(&self.state.slug) else {
            if self.state.deleting.replace(false) {
                self.state.link.send(doc, Intent::Visit(None));
                return;
            }
            form::show(doc, parts.body, false);
            form::show(doc, parts.loading, true);
            parts.status.show(
                doc,
                Shown::Message {
                    icon: Icon::Search,
                    title: text::NO_PROJECT.get().to_owned(),
                    body: text::NO_PROJECT_HINT.get().to_owned(),
                },
            );
            return;
        };
        // A page opened later is first updated with no changes.
        if !std::mem::replace(&mut self.painted, true) {
            changes |= Changes::PROJECTS | Changes::SETTINGS | Changes::STATUS;
        }
        let relevant = Changes::PROJECTS | Changes::SETTINGS | Changes::STATUS | Changes::CLOCK;
        if !changes.any(relevant) {
            return;
        }
        form::show(doc, parts.loading, false);
        form::show(doc, parts.body, true);
        {
            let mut held = self.state.held.borrow_mut();
            held.now = ctx.now;
            if changes.any(Changes::SETTINGS) {
                held.settings.clone_from(&ctx.store.settings);
            }
            held.project = Some(project.clone());
            held.others = ctx
                .store
                .projects
                .iter()
                .filter(|other| other.slug != self.state.slug)
                .map(|other| (other.name.clone(), other.repos.clone()))
                .collect();
        }

        doc.set_text(parts.header.meta, &project.name);

        let status = &ctx.store.status;
        let members: Vec<(String, String)> =
            std::iter::once((String::new(), text::PROJECT_MEMBER_DEFAULT.get().to_owned()))
                .chain(
                    status
                        .members
                        .iter()
                        .map(|m| (m.id.clone(), m.name.clone())),
                )
                .collect();
        form::set_options(doc, parts.member, &members);
        parts.runtimes.items(
            doc,
            status
                .runtimes
                .iter()
                .map(|r| (r.id.clone(), r.name.clone()))
                .collect(),
        );
        let machines: Vec<&str> = status.hosts.iter().map(|h| h.name.as_str()).collect();
        form::show(doc, parts.hosts, !machines.is_empty());
        doc.set_text(parts.hosts, &text::machines(&text::list(&machines)));

        {
            let mut fields = parts.form.borrow_mut();
            fields.merge(doc, project);
            if changes.any(Changes::PROJECTS) {
                fields.confirm_saved(doc);
            }
        }
        {
            let mut hours = parts.rest_form.borrow_mut();
            hours.merge(doc, project);
            if changes.any(Changes::PROJECTS) {
                hours.confirm_saved(doc);
            }
        }
        parts.webhooks.set_checked(doc, project.webhooks.enabled);
        form::show(doc, parts.events, project.webhooks.enabled);
        parts.own_rest.set_checked(doc, project.rest.is_some());
        form::show(doc, parts.rest, project.rest.is_some());
        show_preview(doc, &self.state, &parts.rest_editor, parts.rest_preview);
        parts.archived.set_checked(doc, project.archived);

        let open = status
            .tasks
            .iter()
            .filter(|task| {
                task.project.as_deref() == Some(project.slug.as_str()) && !task.state.closed()
            })
            .count();
        form::show(doc, parts.delete, open == 0);
        form::show(doc, parts.busy, open > 0);
        doc.set_text(parts.busy, &text::project_busy(open));
    }
}
