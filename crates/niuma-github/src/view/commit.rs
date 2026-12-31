//! A commit's page (`Target::Commit`): its message, who committed it when, its
//! hash to copy, and under them the files it changes ([`super::files`]).

use stencil_i18n::tr;
use stencil_ui::{Document, Event, NodeId, ui};
use tern_icons::Icon;

use super::{commits, files, parts};
use crate::{
    avatar::AuthorAvatar,
    github::{Answer, Query, Target, model::CommitDetail},
    host::Host,
};

/// Commit hash `sha` as GitHub shortens it.
pub(super) fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// Draws commit `target` into `host` for pane `id`.
pub(super) fn sync(app: &mut Host<'_>, id: u64, host: NodeId, target: &Target) {
    let Target::Commit { repo, sha, .. } = target else {
        return;
    };
    let query = Query::Commit(repo.clone(), sha.clone());
    let Some(data) = app.github.slot(&query).and_then(|s| s.data.clone()) else {
        return;
    };
    let Some(CommitDetail { commit, files }) = CommitDetail::of(&data) else {
        return;
    };
    let author = commit.authors.first();
    let who = author.map_or("", commits::author_name).to_owned();
    let avatar: Option<AuthorAvatar> = author.map(|a| commits::avatar(app, a, "sm"));
    let when = tr!(
        "github_tabs.commits.committed",
        when = parts::ago(&commit.committed_date)
    );
    let (mut scroll_el, mut bar_host) = (NodeId::default(), NodeId::default());
    let mut files_host = None;
    ui!(retain app.ui, host =>
        <div class="gh-pv">
            <header class="gh-pv-head flat">
                <div class="gh-pv-top">
                    <h1 class="gh-pv-title">{commit.message_headline.clone()}</h1>
                </div>
                <div class="gh-pv-meta">
                    if let Some(avatar) = avatar {
                        <AuthorAvatar props={avatar}/>
                    }
                    <span class="gh-pv-by">
                        <span class="gh-pv-who">{who}</span>
                        <span class="gh-pv-when" title={parts::date(&commit.committed_date)}>{when}</span>
                    </span>
                    <span class="ghc-end">
                        <span class="gh-sha" title={commit.oid.clone()}>{short(&commit.oid).to_owned()}</span>
                        <button class="icon-btn ghc-copy" type="button"
                            aria-label={tr!("github_tabs.commits.copy")}
                            title={tr!("github_tabs.commits.copy")}
                            data-copy={commit.oid.clone()}
                            on:click={|doc: &mut Document, ev: &mut Event| commits::copied(doc, ev.current)}>
                            <i:{Icon::Copy}/><i:{Icon::Check}/>
                            <span class="ghc-copied">{tr!("github_tabs.commits.copied")}</span>
                        </button>
                    </span>
                </div>
                <pre class="ghc-body gh-cv-body" class:gone={commit.message_body.is_empty()}>
                    {commit.message_body.clone()}</pre>
            </header>
            <div ref={&mut scroll_el} class="gh-pv-scroll">
                <div class="gh-pv-tab-host" ref={&mut files_host}/>
            </div>
            <div ref={&mut bar_host} class="kit-bar-host"/>
        </div>
    );
    let _ = stencil_kit::Scrollbar::attach(app.ui, bar_host, scroll_el);
    if let Some(files_host) = files_host {
        files::sync(
            app,
            id,
            files_host,
            &files::Changes {
                repo,
                files,
                head: &commit.oid,
                notes: None,
            },
        );
    }
}
