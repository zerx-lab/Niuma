//! The GitHub tab: the webhook's address and secret, and which projects listen
//! to which repositories.

use brayer::{
    icons::Icon,
    kit::Button,
    ui::{Document, EventKind, NodeId, Tag},
};
use niuma_core::Project;

use super::{Env, ProjectTag, attr_text, confirm, copy_button, set_copy};
use crate::{
    pages::{Ctx, Page},
    shell::{Intent, Link},
    state::{Changes, Command},
    text,
    ui::{Keyed, Shown, StateView, element, text_element},
};

pub(super) struct Github {
    state_box: NodeId,
    state: StateView,
    content: NodeId,
    status: NodeId,
    url: NodeId,
    copy_url: NodeId,
    secret_line: NodeId,
    secret: NodeId,
    copy_secret: NodeId,
    repos: NodeId,
    no_repos: NodeId,
    rows: Keyed<RepoRow>,
    link: Link,
    /// The secret the store held last. One that was there when the page
    /// opened has been shown before and is not shown again.
    seen: Option<(String, String)>,
}

struct RepoRow {
    project: ProjectTag,
    off: NodeId,
    settings: NodeId,
}

/// A line of the card with its name.
fn line(doc: &mut Document, card: NodeId, label: &str) -> NodeId {
    let line = element(doc, card, Tag::Div, "auto-line");
    text_element(doc, line, Tag::Span, "auto-key", label);
    line
}

fn setup_command(repo: &str) -> String {
    format!("niumad webhook setup {repo}")
}

impl Github {
    pub(super) fn mount(doc: &mut Document, panel: NodeId, env: &Env) -> Self {
        let state_box = element(doc, panel, Tag::Div, "auto-state");
        let state = StateView::mount(doc, state_box);
        let content = element(doc, panel, Tag::Div, "auto-stack");
        let card = element(doc, content, Tag::Div, "auto-card");

        let row = line(doc, card, text::GITHUB_STATE.get());
        let status = element(doc, row, Tag::Span, "auto-value");
        doc.set_attr(status, "id", "github-status");

        let row = line(doc, card, text::GITHUB_URL.get());
        let url = element(doc, row, Tag::Code, "auto-value");
        doc.set_attr(url, "id", "github-url");
        let copy_url = copy_button(doc, row, text::AUTO_COPY_URL.get());

        let row = line(doc, card, text::GITHUB_SECRET.get());
        let generate = doc.mount_component::<Button>(
            row,
            Button::default()
                .label(text::GITHUB_NEW_SECRET.get())
                .sm(true),
        );
        doc.patch_attr(generate, "id", "github-new-secret");
        let handler = env.clone();
        doc.on(generate, EventKind::Click, move |doc, _| {
            new_secret(doc, &handler);
        });

        let secret_line = element(doc, card, Tag::Div, "auto-line");
        doc.set_attr(secret_line, "id", "github-secret");
        doc.set_attr(secret_line, "hidden", true);
        element(doc, secret_line, Tag::Span, "auto-key");
        let secret = element(doc, secret_line, Tag::Code, "auto-value");
        doc.set_attr(secret, "id", "github-secret-value");
        let copy_secret = copy_button(doc, secret_line, text::AUTO_COPY_SECRET.get());
        text_element(
            doc,
            secret_line,
            Tag::P,
            "auto-note",
            text::GITHUB_SECRET_ONCE.get(),
        );

        let row = line(doc, card, text::GITHUB_SETUP.get());
        let command = text_element(
            doc,
            row,
            Tag::Code,
            "auto-value",
            text::GITHUB_SETUP_COMMAND.get(),
        );
        doc.set_attr(command, "id", "github-command");
        let copy_command = copy_button(doc, row, text::AUTO_COPY_COMMAND.get());
        set_copy(doc, copy_command, text::GITHUB_SETUP_COMMAND.get());
        text_element(doc, row, Tag::P, "auto-hint", text::GITHUB_SETUP_HINT.get());

        text_element(
            doc,
            content,
            Tag::H2,
            "auto-title",
            text::GITHUB_REPOS.get(),
        );
        let repos = element(doc, content, Tag::Div, "auto-list");
        doc.set_attr(repos, "id", "github-repos");
        let no_repos = text_element(
            doc,
            content,
            Tag::P,
            "auto-empty",
            text::GITHUB_NO_REPOS.get(),
        );

        Self {
            state_box,
            state,
            content,
            status,
            url,
            copy_url,
            secret_line,
            secret,
            copy_secret,
            repos,
            no_repos,
            rows: Keyed::default(),
            link: env.link.clone(),
            seen: None,
        }
    }

    pub(super) fn update(&mut self, doc: &mut Document, ctx: &Ctx, first: bool) {
        let store = ctx.store;
        if first {
            self.seen.clone_from(&store.github_secret);
        } else if store.github_secret != self.seen {
            self.seen.clone_from(&store.github_secret);
            if let Some((_, secret)) = &self.seen {
                doc.set_text(self.secret, secret);
                set_copy(doc, self.copy_secret, secret);
                doc.set_attr(self.secret_line, "hidden", false);
            }
        }

        let loaded = store.loaded(Changes::HOOKS);
        doc.set_attr(self.state_box, "hidden", loaded);
        doc.set_attr(self.content, "hidden", !loaded);
        if !loaded {
            self.state.show(doc, Shown::Loading);
            return;
        }
        let configured = store.github.configured;
        doc.set_text(
            self.status,
            if configured {
                text::GITHUB_CONFIGURED.get()
            } else {
                text::GITHUB_UNCONFIGURED.get()
            },
        );
        doc.set_text(self.url, &store.github.url);
        set_copy(doc, self.copy_url, &store.github.url);

        let mut projects: Vec<&Project> = store.projects.iter().filter(|p| !p.archived).collect();
        projects.sort_by(|a, b| (a.order, &a.name).cmp(&(b.order, &b.name)));
        let items: Vec<(&Project, &str)> = projects
            .iter()
            .flat_map(|&project| project.repos.iter().map(move |r| (project, r.as_str())))
            .collect();
        doc.set_attr(self.repos, "hidden", items.is_empty());
        doc.set_attr(self.no_repos, "hidden", !items.is_empty());
        let link = &self.link;
        self.rows.sync(
            doc,
            self.repos,
            &items,
            |item| item.1,
            |doc, item| build(doc, link, item.1),
            |doc, _, row, &(project, _)| {
                row.project.set(doc, store, Some(&project.slug));
                doc.set_attr(row.off, "hidden", project.webhooks.enabled);
                doc.set_attr(row.settings, "data-project", project.slug.clone());
            },
        );
    }
}

fn build(doc: &mut Document, link: &Link, repo: &str) -> (NodeId, RepoRow) {
    let node = doc.create(Tag::Div);
    doc.add_class(node, "auto-item");
    doc.set_attr(node, "id", format!("github-repo-{repo}"));
    let main = element(doc, node, Tag::Div, "auto-main");
    let head = element(doc, main, Tag::Div, "auto-head");
    let project = ProjectTag::mount(doc, head);
    text_element(doc, head, Tag::Code, "auto-code", repo);
    let off = text_element(doc, head, Tag::Span, "auto-note", text::GITHUB_OFF.get());

    let actions = element(doc, node, Tag::Div, "auto-acts");
    let copy = copy_button(doc, actions, &text::github_copy_command(repo));
    set_copy(doc, copy, &setup_command(repo));
    let settings = doc.mount_component::<Button>(
        actions,
        Button::default()
            .label(text::GITHUB_PROJECT_SETTINGS.get())
            .icon(Some(Icon::Gear))
            .quiet(true)
            .sm(true),
    );
    let link = link.clone();
    doc.on(settings, EventKind::Click, move |doc, _| {
        if let Some(slug) = attr_text(doc, settings, "data-project") {
            link.send(doc, Intent::Open(Page::ProjectSettings(slug)));
        }
    });
    let row = RepoRow {
        project,
        off,
        settings,
    };
    (node, row)
}

/// Asks first when a secret is in use: the new one ends it.
fn new_secret(doc: &mut Document, env: &Env) {
    let data = env.data.borrow();
    if !data.hooks_ready {
        return;
    }
    let configured = data.github_configured;
    drop(data);
    let generate = {
        let env = env.clone();
        move |doc: &mut Document| {
            env.send(doc, Command::NewGithubSecret);
            // Whether GitHub is configured comes with the hooks.
            env.send(doc, Command::LoadHooks);
        }
    };
    if configured {
        confirm(
            doc,
            text::GITHUB_NEW_SECRET_TITLE.get(),
            text::GITHUB_NEW_SECRET_BODY.get(),
            text::GITHUB_NEW_SECRET.get(),
            generate,
        );
    } else {
        generate(doc);
    }
}
