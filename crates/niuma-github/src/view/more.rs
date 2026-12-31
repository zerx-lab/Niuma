//! A pull request's or issue's own actions beside its title: Edit title
//! (the implicit field row, [`menus::rename`]), and ⋯ with Convert to
//! draft and Copy link.

use crate::host::{Host, defer};
use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::{Document, Event, NodeId, ui};
use tern_icons::Icon;

use crate::{
    github::{Act, Repo},
    menus,
};

/// What the title's tools act on and offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tools {
    /// The repository.
    pub repo: Repo,
    /// The pull request's or issue's number.
    pub number: u64,
    /// A pull request (else an issue).
    pub pull: bool,
    /// Its title now.
    pub title: String,
    /// Its page.
    pub url: String,
    /// The viewer may retitle it (triage access, or it is theirs).
    pub edit: bool,
    /// The viewer may turn it into a draft (an open pull request they may
    /// write to or wrote).
    pub draftable: bool,
}

/// Draws the title's tools for pane `id` into `host`.
pub(super) fn sync(app: &mut Host<'_>, id: u64, host: NodeId, tools: &Tools) {
    let (edit, more) = (tools.clone(), tools.clone());
    ui!(retain app.ui, host =>
        <div class="gh-pv-tools">
            <button class="icon-btn gh-tb-b" class:gone={!tools.edit} type="button"
                aria-label={tr!("github.more.edit_title")} title={tr!("github.more.edit_title")}
                on:click={move |doc: &mut Document, ev: &mut Event| {
                    let (anchor, tools) = (ev.current, edit.clone());
                    defer(doc, id, move |app| retitle(app, anchor, &tools));
                }}><i:pen/></button>
            <button class="icon-btn gh-tb-b" type="button" aria-haspopup="menu"
                aria-label={tr!("github.more.more")} title={tr!("github.more.more")}
                on:click={move |doc: &mut Document, ev: &mut Event| {
                    let (anchor, tools) = (ev.current, more.clone());
                    defer(doc, id, move |app| menu(app, id, anchor, &tools));
                }}><i:more/></button>
        </div>
    );
}

/// Opens the title field under the title row holding `anchor`.
fn retitle(app: &mut Host<'_>, anchor: NodeId, tools: &Tools) {
    let row = app.ui.closest(anchor, ".gh-pv-top").unwrap_or(anchor);
    menus::rename(
        app,
        row,
        &tools.title,
        tools.repo.clone(),
        tools.number,
        tools.pull,
    );
}

/// The ⋯ menu under `anchor`: Convert to draft (when the viewer may) and
/// Copy link.
fn menu(app: &mut Host<'_>, id: u64, anchor: NodeId, tools: &Tools) {
    let mut items = Vec::new();
    if tools.draftable {
        let (repo, number) = (tools.repo.clone(), tools.number);
        items.push(
            MenuItem::new(tr!("github.more.convert_to_draft"))
                .lead(Icon::PullRequestDraft)
                .on_click(move |doc| {
                    let repo = repo.clone();
                    defer(doc, id, move |app| {
                        super::act(
                            app,
                            Act::Draft {
                                repo,
                                number,
                                draft: true,
                            },
                        );
                    });
                }),
        );
    }
    let url = tools.url.clone();
    items.push(
        MenuItem::new(tr!("github.more.copy_link"))
            .lead(Icon::Link)
            .on_click(move |doc| doc.copy(url.clone())),
    );
    menus::toggle_below(app, anchor, items);
}
