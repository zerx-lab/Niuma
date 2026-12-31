//! Markdown as Tern draws it: highlighted code, diffs, diagrams, math, tables,
//! callouts and the other rich blocks. What a page got from outside stays
//! harmless: scripts and frames are text, images are not loaded, and a link
//! only asks the shell, which opens nothing but web and mail addresses. A
//! commit's hash is a link too: [`CommitLink`].

use brayer::{
    base::LinkOpen,
    kit,
    ui::{Document, EventKind, Key, NodeId, Plugin, Tag},
};
use niuma_github::{Repo, draw_prose, end_addresses};
use stencil_markdown::Options;
use stencil_markdown_view::{MarkdownAction, MarkdownView, SHEETS};

use crate::{shell::Browse, text};

/// Prepares `doc` for Markdown: once, after the kit and before the app's own
/// sheets.
pub fn install(doc: &mut Document) {
    <stencil_markdown_view::Markdown as Plugin>::register();
    <stencil_markdown_view::Markdown as Plugin>::install(doc);
    kit::add_sheets(doc, SHEETS);
}

/// Asks for the commit a text names by its hash alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitLink {
    /// Where it is written, by which the shell finds the work it is about.
    pub node: NodeId,
    pub sha: String,
    /// The repositories linked in the same paragraph, list or table, the
    /// closest first.
    pub near: Vec<Repo>,
    /// Those linked elsewhere in the text.
    pub far: Vec<Repo>,
}

/// Rendered Markdown in one element of class `md`.
pub struct Markdown {
    host: NodeId,
    /// The view without its source. Its clones share the callbacks, by which
    /// a patch sees that only the source changed.
    view: MarkdownView,
    source: String,
    streaming: bool,
}

impl Markdown {
    pub fn mount(doc: &mut Document, parent: NodeId) -> Self {
        let view = MarkdownView::default()
            .options(Options {
                breaks: true,
                recover_svg: true,
                ..Options::default()
            })
            .code_icons(true)
            .sources(true)
            .on_copy(|doc, text| doc.copy(text.to_owned()))
            .on_prose(|doc, el, text| {
                draw_prose(doc, el, text, &|doc, el, text| {
                    doc.append_text(el, text);
                });
            });
        let host = doc.mount_component::<MarkdownView>(parent, view.clone());
        doc.on_action::<MarkdownAction>(host, move |doc, action| {
            let MarkdownAction::Commit(sha) = action else {
                return false;
            };
            if let Some(link) = commit_link(doc, host, sha) {
                doc.emit(link.node, link);
            }
            true
        });
        doc.on(host, EventKind::Click, move |doc, ev| {
            if let Some(open) = link_at(doc, host, ev.target) {
                ev.prevent();
                if ev.mods.alt {
                    doc.emit(open.target, Browse(open.href));
                } else {
                    doc.emit(open.target, open);
                }
            }
        });
        doc.on(host, EventKind::KeyDown, move |doc, ev| {
            if ev.key == Some(Key::Enter)
                && let Some(open) = link_at(doc, host, ev.target)
            {
                ev.prevent();
                doc.emit(open.target, open);
            }
        });
        Self {
            host,
            view,
            source: String::new(),
            streaming: false,
        }
    }

    /// Shows the whole of `source`.
    pub fn set(&mut self, doc: &mut Document, source: &str) {
        self.show(doc, source, false);
    }

    /// Shows `source`, which more follows while `streaming`: what was closed
    /// before keeps its elements, and a diagram is drawn once it is complete.
    pub fn show(&mut self, doc: &mut Document, source: &str, streaming: bool) {
        if self.source == source && self.streaming == streaming {
            return;
        }
        source.clone_into(&mut self.source);
        self.streaming = streaming;
        let view = self
            .view
            .clone()
            .source(end_addresses(source).as_ref())
            .streaming(streaming);
        stencil_i18n::with_locale(text::locale(), || {
            doc.patch_component::<MarkdownView>(self.host, view);
        });
    }
}

/// The link of the Markdown in `host` that holds `node`.
fn link_at(doc: &Document, host: NodeId, node: NodeId) -> Option<LinkOpen> {
    let link = doc
        .inclusive_ancestors(node)
        .take_while(|&at| at != host)
        .find(|&at| doc.node(at).tag() == Some(Tag::A))?;
    let href = doc.attr(link, "href")?.text()?.into_owned();
    Some(LinkOpen { target: link, href })
}

/// Commit `sha` as the Markdown in `host` names it, with the repositories
/// linked around it.
fn commit_link(doc: &Document, host: NodeId, sha: &str) -> Option<CommitLink> {
    let node = doc
        .query_all_in(host, "a.md-commit")
        .ok()?
        .into_iter()
        .find(|&chip| {
            doc.attr(chip, "data-commit")
                .and_then(|held| held.text().map(|held| held == sha))
                == Some(true)
        })?;
    let linked = |at: NodeId| {
        let links = doc.query_all_in(at, "a[href]").unwrap_or_default();
        links
            .into_iter()
            .filter_map(|link| Repo::of_url(&doc.attr(link, "href")?.text()?))
            .collect::<Vec<_>>()
    };
    let near = doc
        .ancestors(node)
        .take_while(|&at| at != host)
        .flat_map(linked)
        .collect();
    Some(CommitLink {
        node,
        sha: sha.to_owned(),
        near,
        far: linked(host),
    })
}

/// `text` in a code fence of `lang`, longer than any run of backticks in it.
pub fn fenced(lang: &str, text: &str) -> String {
    let (mut longest, mut run) = (0, 0);
    for byte in text.bytes() {
        run = if byte == b'`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    let end = if text.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{lang}\n{text}{end}{fence}")
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use brayer::theme;

    use super::*;

    fn document() -> Document {
        let mut doc = Document::new();
        kit::install(&mut doc, &[&theme::GEIST]);
        install(&mut doc);
        doc
    }

    fn mounted(source: &str) -> (Document, Markdown) {
        let mut doc = document();
        let body = doc.body();
        let mut markdown = Markdown::mount(&mut doc, body);
        markdown.set(&mut doc, source);
        (doc, markdown)
    }

    fn find(doc: &Document, root: NodeId, wanted: &dyn Fn(NodeId) -> bool) -> Option<NodeId> {
        if wanted(root) {
            return Some(root);
        }
        doc.children(root)
            .iter()
            .find_map(|&child| find(doc, child, wanted))
    }

    fn tagged(doc: &Document, root: NodeId, tag: Tag) -> Option<NodeId> {
        find(doc, root, &|node| doc.node(node).tag() == Some(tag))
    }

    fn classed(doc: &Document, root: NodeId, class: &str) -> Option<NodeId> {
        find(doc, root, &|node| doc.has_class(node, class))
    }

    #[test]
    fn a_link_asks_the_shell_and_a_script_is_no_link() {
        let (mut doc, markdown) =
            mounted("见 [文档](https://a.dev/x)，[点我](javascript:alert(1)) <script>x</script>");
        let opened = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&opened);
        let body = doc.body();
        doc.on_action::<LinkOpen>(body, move |_, open| {
            seen.borrow_mut().push(open.href.clone());
            true
        });
        let link = tagged(&doc, markdown.host, Tag::A).expect("a link");
        assert_eq!(doc.text_content(link), "文档");
        assert!(doc.click(link));
        assert_eq!(*opened.borrow(), ["https://a.dev/x"]);
        let script = find(&doc, markdown.host, &|node| {
            doc.node(node).tag() == Some(Tag::A) && node != link
        });
        assert_eq!(script, None);
        let all = doc.text_content(markdown.host);
        assert!(all.contains("点我"), "{all}");
        assert!(all.contains("<script>x</script>"), "{all}");
    }

    /// Every link of `source`: what it shows and where it leads.
    fn links(source: &str) -> Vec<(String, String)> {
        let (doc, markdown) = mounted(source);
        doc.query_all_in(markdown.host, "a[href]")
            .expect("a selector")
            .into_iter()
            .map(|link| {
                let href = doc.attr(link, "href").expect("an address");
                (
                    doc.text_content(link),
                    href.text().expect("a text").into_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn an_address_among_chinese_words_is_a_link_and_the_words_are_not() {
        const PULL: &str = "https://github.com/zerx-lab/flux_down_x/pull/1539";
        let link = || (PULL.to_owned(), PULL.to_owned());
        for source in [
            format!("PR：{PULL}，head"),
            format!("PR： {PULL}，head"),
            format!("**{PULL}，head**"),
            format!("- 见{PULL}。"),
            format!("| 甲 |\n|---|\n| 见：{PULL}；乙 |"),
        ] {
            assert_eq!(links(&source), [link()], "{source}");
        }
        assert_eq!(links(&format!("见 {PULL}，和{PULL}。")), [link(), link()]);
        let (doc, markdown) = mounted(&format!("PR： {PULL}，head *甲*"));
        assert_eq!(
            doc.text_content(markdown.host).trim(),
            format!("PR： {PULL}，head 甲")
        );
        // What someone wrote as a link's text stays theirs.
        assert_eq!(
            links(&format!("[见：{PULL}](https://a.dev/)")),
            [(format!("见：{PULL}"), "https://a.dev/".to_owned())]
        );
        assert_eq!(links(&format!("`{PULL}`")), []);
    }

    #[test]
    fn a_commit_is_asked_for_with_the_repositories_linked_around_it() {
        let (mut doc, _markdown) = mounted(
            "https://github.com/o/far\n\n\
             - https://github.com/o/one/pull/1，`46aed54`\n\
             - https://github.com/o/two/pull/2，`213b888`",
        );
        let asked = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&asked);
        let body = doc.body();
        doc.on_action::<CommitLink>(body, move |_, link| {
            seen.borrow_mut().push(link.clone());
            true
        });
        let chips = doc.query_all("a.md-commit").expect("a selector");
        assert!(doc.click(chips[1]));
        let asked = asked.borrow();
        let [link] = &asked[..] else {
            panic!("asked {asked:?}");
        };
        assert_eq!((link.node, link.sha.as_str()), (chips[1], "213b888"));
        assert_eq!(link.near[0], Repo::new("o", "two"));
        assert!(!link.near.contains(&Repo::new("o", "far")));
        assert!(link.far.contains(&Repo::new("o", "far")));
    }

    #[test]
    fn notes_of_the_daemon_do_not_show() {
        let (doc, markdown) = mounted("<!-- delivery:d-3 -->\n甲\n\n<!-- 一\n二 -->\n\n乙");
        let shown = doc.text_content(markdown.host);
        assert!(shown.contains('甲') && shown.contains('乙'), "{shown}");
        assert!(
            !shown.contains("delivery") && !shown.contains('二'),
            "{shown}"
        );
    }

    #[test]
    fn a_streamed_text_keeps_its_earlier_blocks_and_draws_a_diagram_when_it_closes() {
        let mut doc = document();
        let body = doc.body();
        let mut markdown = Markdown::mount(&mut doc, body);
        let half = "第一段\n\n```mermaid\nflowchart LR\n  a --> b";
        markdown.show(&mut doc, half, true);
        let first = doc.children(markdown.host)[0];
        assert!(classed(&doc, markdown.host, "mfig").is_none());

        markdown.show(&mut doc, &format!("{half}\n```\n\n第二段"), true);
        assert_eq!(doc.children(markdown.host)[0], first);
        assert!(classed(&doc, markdown.host, "mfig").is_some());
        assert!(doc.text_content(markdown.host).contains("第二段"));
    }

    #[test]
    fn a_fence_outlasts_the_backticks_in_it() {
        assert_eq!(fenced("sh", "ls"), "```sh\nls\n```");
        assert_eq!(fenced("", "a\n```\nb\n"), "````\na\n```\nb\n````");
    }
}
