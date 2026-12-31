//! A repository's pull requests, issues and Actions runs drawn natively,
//! each with its list.
//!
//! The pane shows one page ([`Target`]): its toolbar ([`head`]: Back,
//! Forward, where it is, Reload and ↗, which opens the page through the
//! app) over the page's view: the lists ([`list`]), a pull request
//! ([`pull`]: its conversation and the [`commits`], [`checks`] and [`files`]
//! tabs), an issue ([`issue`]), a run ([`run`]) or a [`commit`]. Pull requests and issues
//! share their conversation ([`timeline`]), the facts beside it ([`rail`])
//! and the comment form ([`compose`]). What a page shows comes from the
//! cache of `gh` answers ([`crate::github`]): the page's main answer gates
//! it (while it loads or when `gh` is missing, signed out or failing, a
//! state card stands in its place, [`note_sync`]), the rest each page asks
//! for itself.
//!
//! Links inside the pane (its Markdown, its rows' `data-href`) to a page it
//! shows move it along its history; ⌥ with the click, and every other link,
//! hand the address to the app.

mod checks;
mod commit;
mod commits;
mod compose;
mod files;
mod fmt;
mod head;
mod issue;
mod list;
mod more;
mod parts;
mod patch;
mod pull;
mod rail;
mod run;
mod timeline;

use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_markdown_view::MarkdownAction;
use stencil_ui::{
    Document, Event, EventKind, Key, Modifiers, NodeId, PointerButton, ScrollBlock, Sheet, Tag,
    sheet, ui,
};

use tern_icons::Icon;

use crate::{
    github::{Act, Fail, Page, Query, Repo, Slot, model, target::Target},
    host::{Host, defer},
    menus,
};

/// The toolbar, the state card and what every page shares.
const PANE: Sheet = sheet!("../../styles/github.css");
/// The lists.
const LIST: Sheet = sheet!("../../styles/github-list.css");
/// Pull request and issue pages.
const PULL: Sheet = sheet!("../../styles/github-pull.css");
/// Run pages.
const RUN: Sheet = sheet!("../../styles/github-run.css");
/// A pull request's Commits, Checks and Files changed tabs.
const TABS: Sheet = sheet!("../../styles/github-tabs.css");

/// How long a list's answer stands before a visit asks again (ms).
pub(super) const FRESH_LIST: f64 = 60_000.0;
/// How long a page's answer stands (ms).
pub(super) const FRESH_PAGE: f64 = 30_000.0;
/// How often a page with something running asks again (ms): a run in
/// progress, checks pending.
pub(super) const FRESH_LIVE: f64 = 8_000.0;
/// How long a repository's facts stand (ms).
const FRESH_REPO: f64 = 600_000.0;

/// The mounted pane.
pub(crate) struct GitHubView {
    /// The pane's root (`.gh`), which takes its keys.
    root: NodeId,
    /// The toolbar's host.
    head: NodeId,
    /// The state card's host.
    note: NodeId,
    /// The page's host.
    page: NodeId,
    /// The page drawn in `page`.
    shown: Option<Page>,
    /// The timer that draws a live page again.
    tick: Option<stencil_ui::TimerId>,
    /// The lists' own state.
    list: list::State,
    /// A pull request page's own state.
    pull: pull::State,
    /// An issue page's own state.
    issue: issue::State,
    /// A run page's own state.
    run: run::State,
    /// A pull request's Commits tab's own state.
    commits: commits::State,
    /// A pull request's Files changed tab's own state.
    files: files::State,
}

impl GitHubView {
    /// The pane's root element.
    pub const fn root(&self) -> NodeId {
        self.root
    }

    /// Empties the pane and forgets each page's state.
    pub fn clear(&mut self, ui: &mut Document) {
        if let Some(timer) = self.tick.take() {
            ui.cancel_timer_for(self.root, timer);
        }
        if ui.contains(self.root) {
            for host in [self.head, self.note, self.page] {
                remove_children(ui, host);
            }
        }
        *self = Self::empty([self.root, self.head, self.note, self.page]);
    }

    /// A view of the skeleton `[root, head, note, page]` showing nothing.
    fn empty([root, head, note, page]: [NodeId; 4]) -> Self {
        Self {
            root,
            head,
            note,
            page,
            shown: None,
            tick: None,
            list: list::State::default(),
            pull: pull::State::default(),
            issue: issue::State::default(),
            run: run::State::default(),
            commits: commits::State::default(),
            files: files::State::default(),
        }
    }
}

/// Removes every child of `node`.
fn remove_children(ui: &mut Document, node: NodeId) {
    for child in ui.children(node).to_vec() {
        ui.remove(child);
    }
}

/// Mounts pane `id`'s skeleton under `parent`.
pub(crate) fn mount(ui: &mut Document, parent: NodeId, id: u64) -> GitHubView {
    let (mut head, mut note, mut page) = (None, None, None);
    let root = ui!(retain ui, parent =>
        <div class="gh" tabindex="-1">
            <div class="gh-head" ref={&mut head}/>
            <div class="gh-note" ref={&mut note}/>
            <div class="gh-page" ref={&mut page}/>
        </div>
    );
    ui.attach_component_sheets(
        root,
        "niuma-github",
        &[
            PANE,
            LIST,
            PULL,
            crate::diff::SHEET,
            TABS,
            RUN,
            menus::SHEET,
        ],
    );
    ui.on(root, EventKind::KeyDown, move |doc, ev| keys(doc, id, ev));
    links(ui, root, id);
    GitHubView::empty([
        root,
        head.expect("mounted"),
        note.expect("mounted"),
        page.expect("mounted"),
    ])
}

/// Says in a toast how change `act` went.
pub(crate) fn report(doc: &mut Document, act: &Act, result: Result<(), Fail>) {
    match result {
        Ok(()) => stencil_kit::toast_level(doc, ToastLevel::Success, &done(act), ""),
        Err(fail) => {
            let why = match &fail {
                Fail::Gh(why) => why.trim().to_owned(),
                other => failure(other).0.into_owned(),
            };
            stencil_kit::toast_level(doc, ToastLevel::Error, &failed(act), &why);
        }
    }
}

/// What a toast says once `act` is done.
fn done(act: &Act) -> String {
    use crate::github::query::{MergeMethod, Verdict};
    let n = act.number().or_else(|| act.run()).unwrap_or_default();
    match act {
        Act::Comment { .. } => tr!("github.act.commented", number = n),
        Act::Review {
            verdict: Verdict::Approve,
            ..
        } => tr!("github.act.approved", number = n),
        Act::Review {
            verdict: Verdict::RequestChanges,
            ..
        } => {
            tr!("github.act.requested_changes", number = n)
        }
        Act::Merge { auto: true, .. } => tr!("github.act.auto_merge", number = n),
        Act::Merge {
            method: MergeMethod::Squash,
            ..
        } => tr!("github.act.squashed", number = n),
        Act::Merge {
            method: MergeMethod::Rebase,
            ..
        } => tr!("github.act.rebased", number = n),
        Act::Merge { .. } => tr!("github.act.merged", number = n),
        Act::DisableAutoMerge { .. } => tr!("github.act.auto_merge_off", number = n),
        Act::SetOpen { open: true, .. } => tr!("github.act.reopened", number = n),
        Act::SetOpen { .. } => tr!("github.act.closed", number = n),
        Act::Draft { draft: true, .. } => tr!("github.act.drafted", number = n),
        Act::Draft { .. } => tr!("github.act.ready", number = n),
        Act::Edit { .. } => tr!("github.act.edited", number = n),
        Act::Rerun { .. } | Act::RerunJob { .. } => tr!("github.act.rerun").into_owned(),
        Act::Cancel { .. } => tr!("github.act.cancelled").into_owned(),
    }
}

/// What a toast says when `act` failed.
fn failed(act: &Act) -> String {
    let n = act.number().unwrap_or_default();
    match act {
        Act::Comment { .. } | Act::Review { .. } => tr!("github.act.cannot_comment", number = n),
        Act::Merge { .. } | Act::DisableAutoMerge { .. } => {
            tr!("github.act.cannot_merge", number = n)
        }
        Act::Rerun { .. } | Act::RerunJob { .. } | Act::Cancel { .. } => {
            tr!("github.act.cannot_run").into_owned()
        }
        _ => tr!("github.act.cannot_change", number = n),
    }
}

/// The query a page cannot show without: its state card stands in for it
/// until answered.
fn primary(target: &Target) -> Query {
    match target {
        Target::Pulls { repo, state, query } | Target::Issues { repo, state, query } => {
            Query::Search {
                repo: repo.clone(),
                pulls: target.page() == Page::Pulls,
                state: *state,
                query: query.clone(),
                after: None,
            }
        }
        Target::Runs { repo, filter } => Query::Runs(repo.clone(), filter.clone(), 1),
        Target::Pull { repo, number, .. } => Query::Pull(repo.clone(), *number),
        Target::Issue { repo, number } => Query::Issue(repo.clone(), *number),
        Target::Run { repo, id, .. } => Query::Run(repo.clone(), *id),
        Target::Commit { repo, sha, .. } => Query::Commit(repo.clone(), sha.clone()),
    }
}

/// Where a commit named by its hash alone is.
enum Place {
    /// In this repository.
    In(Repo),
    /// A repository is still being asked.
    Asking,
    /// Not where it was looked for, or the first repository did not answer.
    Unknown,
}

/// Looks for commit `sha` in `repos`, one after the other: the first that has
/// it.
fn locate<'a>(app: &mut Host<'_>, sha: &str, repos: impl Iterator<Item = &'a Repo>) -> Place {
    let now = app.ui.now;
    for repo in repos {
        let query = Query::Commit(repo.clone(), sha.to_owned());
        app.github.want(&query, now, FRESH_PAGE);
        match app.github.slot(&query) {
            Some(Slot { data: Some(_), .. }) => return Place::In(repo.clone()),
            Some(Slot {
                fail: Some(fail), ..
            }) if fail.is_missing() => {}
            Some(Slot { fail: Some(_), .. }) => return Place::Unknown,
            _ => return Place::Asking,
        }
    }
    Place::Unknown
}

/// Draws the pane: its toolbar, then its page once the page's main answer
/// is in, else the state card.
pub(crate) fn sync(app: &mut Host<'_>) {
    let id = app.id;
    let target = app.block.target.clone();
    let now = app.ui.now;
    app.github
        .want(&Query::Repo(target.repo().clone()), now, FRESH_REPO);
    let main = primary(&target);
    let fresh = if target.page().is_list() {
        FRESH_LIST
    } else {
        FRESH_PAGE
    };
    app.github.want(&main, now, fresh);
    let mut asking = false;
    if let Target::Commit { repo, sha, others } = &target
        && !others.is_empty()
    {
        match locate(app, sha, std::iter::once(repo).chain(others)) {
            Place::In(repo) => {
                app.block.target = Target::Commit {
                    repo,
                    sha: sha.clone(),
                    others: Vec::new(),
                };
                return sync(app);
            }
            Place::Asking => asking = true,
            Place::Unknown => {}
        }
    }
    // An issue number that is a pull request's shows as one.
    if let Target::Issue { repo, number } = &target
        && app
            .github
            .get::<model::Issue>(&main)
            .is_some_and(model::Issue::is_pull)
    {
        app.block.target = Target::Pull {
            repo: repo.clone(),
            number: *number,
            tab: crate::github::target::PullTab::default(),
        };
        return sync(app);
    }
    let (head, note, page) = (app.view.head, app.view.note, app.view.page);
    if app.view.shown != Some(target.page()) {
        app.view.shown = Some(target.page());
        remove_children(app.ui, page);
    }
    if let Some(title) = title(app, &target)
        && title != app.block.title
    {
        app.block.title = title;
    }
    head::sync(app, id, head);
    let mut slot = app.github.slot(&main).cloned().unwrap_or_default();
    if asking {
        // Not in the first repository says nothing yet.
        slot.fail = None;
    }
    let ready = slot.data.is_some();
    note_sync(app, note, &target, &slot, ready);
    app.ui.toggle_class(page, "gone", !ready);
    if ready {
        match target.page() {
            Page::Pulls | Page::Issues | Page::Runs => list::sync(app, id, page, &target),
            Page::Pull => pull::sync(app, id, page, &target),
            Page::Issue => issue::sync(app, id, page, &target),
            Page::Run => run::sync(app, id, page, &target),
            Page::Commit => commit::sync(app, id, page, &target),
        }
    }
}

impl Page {
    /// Whether it is one of the lists.
    pub(super) const fn is_list(self) -> bool {
        matches!(self, Self::Pulls | Self::Issues | Self::Runs)
    }
}

/// What the pane calls `target` once its answer is in:
/// `#91 Fix the flaky tests`, a run's title, or the list's name.
fn title(app: &Host<'_>, target: &Target) -> Option<String> {
    let main = primary(target);
    Some(match target {
        Target::Pulls { .. } => tr!("github.section.pulls").into_owned(),
        Target::Issues { .. } => tr!("github.section.issues").into_owned(),
        Target::Runs { .. } => tr!("github.section.runs").into_owned(),
        Target::Pull { .. } => {
            let pull = app.github.get::<model::Pull>(&main)?;
            format!("#{} {}", pull.number, pull.title)
        }
        Target::Issue { .. } => {
            let issue = app.github.get::<model::Issue>(&main)?;
            format!("#{} {}", issue.number, issue.title)
        }
        Target::Run { .. } => app
            .github
            .get::<model::RunDetail>(&main)?
            .run
            .display_title
            .clone(),
        Target::Commit { sha, .. } => {
            let detail = app.github.get::<model::CommitDetail>(&main)?;
            format!("{} {}", commit::short(sha), detail.commit.message_headline)
        }
    })
}

/// The state card while `target`'s main answer (`slot`) is not in: a
/// skeleton while it loads, else why it is not (no `gh`, signed out, no
/// GitHub here, `gh`'s own error) and what fixes it. Nothing once `ready`;
/// a failed refresh of a shown page stays quiet (its older answer shows).
fn note_sync(app: &mut Host<'_>, host: NodeId, target: &Target, slot: &Slot, ready: bool) {
    let id = app.id;
    let fail = slot.fail.clone().filter(|_| !ready);
    let loading = !ready && fail.is_none();
    let list = target.page().is_list();
    let (title, sub) = fail.as_ref().map_or_default(failure);
    let (title, sub) = (title.into_owned(), sub.into_owned());
    let detail = match &fail {
        Some(Fail::Gh(why)) => why.trim().to_owned(),
        _ => String::new(),
    };
    let signed_out = fail == Some(Fail::SignedOut);
    let retry = fail.is_some();
    let url = target.url();
    ui!(retain app.ui, host =>
        <div class="gh-state-wrap" class:gone={ready}>
            <div class="gh-skel" class:gone={!loading} class:list={list} aria-busy="true">
                for row in 0..6u8, key = row {
                    <div class="gh-skel-row">
                        <span class="gh-skel-dot"/>
                        <span class="gh-skel-bar" style:--w={SKELETON[usize::from(row)]}/>
                    </div>
                }
            </div>
            <div class="gh-state" class:gone={fail.is_none()} role="alert">
                <span class="gh-state-ico" aria-hidden="true"><i:warn/></span>
                <div class="gh-state-title">{title}</div>
                <div class="gh-state-sub">{sub}</div>
                <pre class="gh-state-err" class:gone={detail.is_empty()}>{detail}</pre>
                if signed_out {
                    <div class="gh-state-cmd">
                        <code>{SIGN_IN}</code>
                        <button class="icon-btn gh-tb-b" type="button" aria-label={tr!("core.menus.copy")}
                            title={tr!("core.menus.copy")}
                            on:click={|doc: &mut Document, _: &mut Event| doc.copy(SIGN_IN.to_owned())}>
                            <i:copy/></button>
                    </div>
                }
                <div class="gh-state-acts">
                    <button class="btn sm" class:gone={!retry} type="button"
                        on:click={move |doc: &mut Document, _: &mut Event| {
                            defer(doc, id, reload);
                        }}>{tr!("github.note.retry")}</button>
                    <button class="btn sm quiet" type="button" data-href={url.clone()}>
                        {tr!("github.head.open_on_github")}</button>
                </div>
            </div>
        </div>
    );
}

/// What signs `gh` in; the app has no terminal to run it in.
const SIGN_IN: &str = "gh auth login --hostname github.com --web";

/// The skeleton rows' widths while a page loads.
const SKELETON: [&str; 6] = ["72%", "58%", "66%", "44%", "61%", "50%"];

/// A failure's title and what fixes it.
fn failure(
    fail: &Fail,
) -> (
    std::borrow::Cow<'static, str>,
    std::borrow::Cow<'static, str>,
) {
    match fail {
        Fail::NoGh => (tr!("github.note.no_gh"), tr!("github.note.no_gh_sub")),
        Fail::SignedOut => (
            tr!("github.note.signed_out"),
            tr!("github.note.signed_out_sub"),
        ),
        Fail::Gh(_) => (tr!("github.note.failed"), tr!("github.note.failed_sub")),
    }
}

/// Shows `target`, history kept.
pub(crate) fn navigate(app: &mut Host<'_>, target: Target) {
    app.menus.close(app.ui);
    if app.block.navigate(target) {
        app.render();
    }
}

/// Back in the history.
pub(super) fn back(app: &mut Host<'_>) {
    app.menus.close(app.ui);
    if app.block.back() {
        app.render();
    }
}

/// Forward in the history.
pub(super) fn forward(app: &mut Host<'_>) {
    app.menus.close(app.ui);
    if app.block.forward() {
        app.render();
    }
}

/// Asks the page and everything it shows again.
pub(super) fn reload(app: &mut Host<'_>) {
    let target = &app.block.target;
    let repo = target.repo().clone();
    let number = match target {
        Target::Pull { number, .. } | Target::Issue { number, .. } => Some(*number),
        _ => None,
    };
    let run = match target {
        Target::Run { id, .. } => Some(*id),
        _ => None,
    };
    let sha = match target {
        Target::Commit { sha, .. } => Some(sha),
        _ => None,
    };
    let page = target.page();
    app.github.invalidate(|q| {
        // A commit may have been looked for in several repositories.
        if let Query::Commit(_, s) | Query::CommitDiff(_, s) = q {
            return Some(s) == sha;
        }
        q.repo() == &repo
            && match q {
                Query::Repo(_) => false,
                Query::Search { pulls, .. } => page.is_list() && *pulls == (page == Page::Pulls),
                Query::Runs(..) | Query::Workflows(_) => page == Page::Runs,
                Query::Pull(_, n)
                | Query::Issue(_, n)
                | Query::Timeline(_, n)
                | Query::ReviewComments(_, n)
                | Query::Diff(_, n) => Some(*n) == number,
                Query::File { .. } | Query::Commit(..) | Query::CommitDiff(..) => false,
                Query::Run(_, r) | Query::Log { run: r, .. } => Some(*r) == run,
            }
    });
    let main = primary(target);
    app.github.reload(&main);
    app.render();
}

/// Opens the page shown outside the pane (the toolbar's ↗).
pub(super) fn external(app: &mut Host<'_>) {
    let url = app.block.target.url();
    app.open_outside(url);
}

/// Runs `act`; a toast says how it went.
pub(super) fn act(app: &mut Host<'_>, act: Act) {
    app.github.act(act);
    app.render();
}

/// Draws the pane again in `ms` of app time (a page with something running
/// asks again then); one timer per pane.
pub(super) fn again_in(app: &mut Host<'_>, ms: f64) {
    let (id, root) = (app.id, app.view.root);
    if let Some(timer) = app.view.tick.take() {
        app.ui.cancel_timer_for(root, timer);
    }
    app.view.tick = Some(
        app.ui
            .after_for(root, ms, move |doc| defer(doc, id, |_| {})),
    );
}

/// The pane's keys: ⌘[ and ⌘] go back and forward, ⌘R reloads, ⌘C copies
/// the text selected in it.
fn keys(doc: &mut Document, id: u64, ev: &mut Event) {
    let Some(key) = ev.key else {
        return;
    };
    let Modifiers {
        primary,
        shift,
        alt,
        ..
    } = ev.mods;
    if !primary || shift || alt {
        return;
    }
    let run: fn(&mut Host<'_>) = match key {
        Key::Char('[') => back,
        Key::Char(']') => forward,
        Key::Char('r') => reload,
        Key::Char('c') => {
            // A text field copies its own selection.
            let field = doc
                .focused()
                .is_some_and(|f| doc.node(f).tag().is_some_and(Tag::is_text_field));
            if !field && let Some(text) = selection(doc, ev.current) {
                ev.prevent();
                ev.stop();
                doc.copy(text);
            }
            return;
        }
        _ => return,
    };
    ev.prevent();
    ev.stop();
    defer(doc, id, run);
}

/// Makes links inside the pane (Markdown links, references, rows'
/// `data-href`) open through [`open_url`]; a secondary press opens the
/// link's menu, or off a link Copy over a selection. A click on a button
/// inside a link is the button's, and a click that ended a text selection
/// opens nothing.
fn links(ui: &mut Document, root: NodeId, id: u64) {
    // A hash in a text of the page is a commit of its repository.
    ui.on_action::<MarkdownAction>(root, move |doc, action| {
        let MarkdownAction::Commit(sha) = action else {
            return false;
        };
        let sha = sha.clone();
        defer(doc, id, move |app| {
            let repo = app.block.target.repo().clone();
            navigate(
                app,
                Target::Commit {
                    repo,
                    sha,
                    others: Vec::new(),
                },
            );
        });
        true
    });
    ui.on(root, EventKind::Click, move |doc, ev| {
        let Some(url) = link(doc, ev.target) else {
            return;
        };
        if !stencil_ui::input::selection_text(doc).is_empty() {
            return;
        }
        ev.prevent();
        ev.stop();
        let outside = ev.mods.alt;
        defer(doc, id, move |app| open_url(app, &url, outside));
    });
    ui.on(root, EventKind::PointerDown, move |doc, ev| {
        let ctrl_click = cfg!(target_os = "macos") && ev.mods.secondary;
        if ev.button != PointerButton::Secondary && !ctrl_click {
            return;
        }
        // A text field's press is its own (its menu, its caret).
        if doc.closest(ev.target, "input,textarea").is_some() {
            return;
        }
        ev.prevent();
        ev.stop();
        let (x, y) = (ev.x, ev.y);
        if let Some(url) = link(doc, ev.target) {
            defer(doc, id, move |app| {
                let url = absolute(&app.block.target, &url);
                menus::link_menu(app, x, y, url);
            });
        } else if let Some(text) = selection(doc, ev.current) {
            defer(doc, id, move |app| menus::copy_menu(app, x, y, text));
        }
    });
}

/// The text selected inside the pane rooted at `root`, when there is some.
fn selection(doc: &Document, root: NodeId) -> Option<String> {
    let sel = doc.input().selection()?;
    let inside = sel.anchor != sel.focus
        && doc.contains(sel.anchor.node)
        && doc.ancestors(sel.anchor.node).any(|a| a == root);
    inside
        .then(|| stencil_ui::input::selection_text(doc))
        .filter(|text| !text.is_empty())
}

/// The link the element `node` is part of, unless a button between them
/// takes the click: the nearest `data-href`, Markdown link or file path.
fn link(doc: &Document, node: NodeId) -> Option<String> {
    let el = doc.closest(
        node,
        "[data-href],a[href],.ilink[data-go],code.md-loc[data-go]",
    )?;
    let button = doc.closest(node, "button");
    if button.is_some_and(|b| b != el && doc.ancestors(b).any(|a| a == el)) {
        return None;
    }
    doc.attr(el, "data-href")
        .or_else(|| doc.attr(el, "href"))
        .or_else(|| doc.attr(el, "data-go"))?
        .text()
        .map(std::borrow::Cow::into_owned)
}

/// `url` as written on the page `target`, as a whole address: a path is the
/// repository's file, a rooted one github.com's.
fn absolute(target: &Target, url: &str) -> String {
    let scheme = url
        .split_once(':')
        .is_some_and(|(scheme, _)| !scheme.is_empty() && !scheme.contains(['/', '?', '#']));
    if scheme || url.starts_with('#') {
        url.to_owned()
    } else if let Some(rooted) = url.strip_prefix('/') {
        format!("https://github.com/{rooted}")
    } else {
        format!("{}/blob/HEAD/{url}", target.repo().url())
    }
}

/// Follows link `url`: a page the pane shows moves it along its history
/// (unless `outside`, ⌥ with the click), a `#fragment` scrolls to the
/// heading it names, anything else goes to the app.
pub(crate) fn open_url(app: &mut Host<'_>, url: &str, outside: bool) {
    if url.starts_with('#') {
        reveal_heading(app.ui, app.view.root, url);
        return;
    }
    let url = absolute(&app.block.target, url);
    match Target::parse(&url) {
        Some(target) if !outside => navigate(app, target),
        _ => app.open_outside(url),
    }
}

/// Scrolls to the heading under `root` link fragment `fragment` names,
/// anchored as GitHub anchors headings ([`stencil_markdown::anchor`]: each
/// view's repeated headings numbered `-1`, `-2`, …): the first that matches,
/// in document order.
fn reveal_heading(doc: &mut Document, root: NodeId, fragment: &str) {
    use stencil_markdown::anchor::{self, Slugger};
    let want = anchor::fragment(fragment);
    let Ok(headings) = doc.query_all(".md [data-anchor]") else {
        return;
    };
    // Each view numbers its own repeats.
    let mut views: Vec<(NodeId, Slugger)> = Vec::new();
    let found = headings.into_iter().find(|&h| {
        if !doc.inclusive_ancestors(h).any(|n| n == root) {
            return false;
        }
        let Some(slug) = doc
            .attr(h, "data-anchor")
            .and_then(|v| v.text())
            .map(std::borrow::Cow::into_owned)
        else {
            return false;
        };
        let Some(view) = doc.closest(h, ".md") else {
            return false;
        };
        let at = if let Some(at) = views.iter().position(|(v, _)| *v == view) {
            at
        } else {
            views.push((view, Slugger::default()));
            views.len() - 1
        };
        views[at].1.unique(&slug) == want
    });
    if let Some(heading) = found {
        doc.scroll_into_view(heading, ScrollBlock::Start);
    }
}
